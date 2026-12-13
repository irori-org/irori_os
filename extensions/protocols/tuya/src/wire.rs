//! Tuya's local frames, as protocol versions 3.3, 3.4 and 3.5 put them on the wire.
//!
//! Written from the protocol as tinytuya (MIT) documents it; no code was copied.
//!
//! - **3.3**: `000055AA`, seq, command, length, [return code], payload, CRC-32, `0000AA55`. The
//!   payload is AES-128-ECB under the device's local key. Commands other than queries and
//!   heartbeats carry the clear header `3.3` and twelve zero bytes before it.
//! - **3.4**: the same frame, with an HMAC-SHA256 in place of the CRC. The version header goes
//!   inside the encryption, and the key is a session key agreed when connecting.
//! - **3.5**: `00006699`, two zero bytes, seq, command, length, then a 12-byte IV, AES-128-GCM
//!   ciphertext and its 16-byte tag, and `00009966`. The 14 bytes after the prefix are the
//!   additional data. A device's return code is the first four bytes of the plaintext.
//!
//! Integers are big-endian throughout. Nothing here holds a key longer than a call.

use aes::Aes128;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes128Gcm, Nonce};
use hmac::{Hmac, Mac as _};
use sha2::Sha256;

pub const PREFIX_55AA: [u8; 4] = [0x00, 0x00, 0x55, 0xAA];
pub const SUFFIX_55AA: [u8; 4] = [0x00, 0x00, 0xAA, 0x55];
pub const PREFIX_6699: [u8; 4] = [0x00, 0x00, 0x66, 0x99];
pub const SUFFIX_6699: [u8; 4] = [0x00, 0x00, 0x99, 0x66];

/// The key every device encrypts its UDP broadcast with: the MD5 of `yGAdlopoPVldABfn`.
pub const BROADCAST_KEY: [u8; 16] = [
    0x6c, 0x1e, 0xc8, 0xe2, 0xbb, 0x9b, 0xb5, 0x9a, 0xb5, 0x0b, 0x0d, 0xaf, 0x64, 0x9b, 0x41, 0x0a,
];

/// A frame longer than this is refused rather than buffered: devices send a few hundred bytes.
pub const MAX_FRAME: usize = 64 * 1024;

/// Commands, by Tuya's numbers.
pub mod cmd {
    pub const SESS_KEY_NEG_START: u32 = 3;
    pub const SESS_KEY_NEG_RESP: u32 = 4;
    pub const SESS_KEY_NEG_FINISH: u32 = 5;
    pub const CONTROL: u32 = 7;
    /// What a device pushes when something changes.
    pub const STATUS: u32 = 8;
    pub const HEART_BEAT: u32 = 9;
    pub const DP_QUERY: u32 = 10;
    pub const CONTROL_NEW: u32 = 13;
    pub const DP_QUERY_NEW: u32 = 16;
    pub const UPDATEDPS: u32 = 18;
    /// What devices broadcast with: 3.3 and 3.4, and 3.5.
    #[cfg(test)]
    pub const UDP_NEW: u32 = 19;
    #[cfg(test)]
    pub const BROADCAST_LPV34: u32 = 35;
}

/// The protocol versions this speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Version {
    V33,
    V34,
    V35,
}

impl Version {
    pub const ALL: [Version; 3] = [Version::V33, Version::V34, Version::V35];

    pub fn as_str(self) -> &'static str {
        match self {
            Version::V33 => "3.3",
            Version::V34 => "3.4",
            Version::V35 => "3.5",
        }
    }

    pub fn parse(text: &str) -> Option<Version> {
        match text.trim() {
            "3.3" => Some(Version::V33),
            "3.4" => Some(Version::V34),
            "3.5" => Some(Version::V35),
            _ => None,
        }
    }

    /// Whether connecting starts with agreeing a session key.
    pub fn negotiates(self) -> bool {
        self != Version::V33
    }

    /// `3.x` and twelve zero bytes.
    fn header(self) -> [u8; 15] {
        let mut header = [0u8; 15];
        header[..3].copy_from_slice(self.as_str().as_bytes());
        header
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a command goes without the version header.
fn bare(command: u32) -> bool {
    matches!(
        command,
        cmd::DP_QUERY
            | cmd::DP_QUERY_NEW
            | cmd::UPDATEDPS
            | cmd::HEART_BEAT
            | cmd::SESS_KEY_NEG_START
            | cmd::SESS_KEY_NEG_RESP
            | cmd::SESS_KEY_NEG_FINISH
    )
}

/// One frame, decrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub seq: u32,
    pub command: u32,
    /// The device's return code; only frames from a device have one. 0 is success.
    pub retcode: Option<u32>,
    pub payload: Vec<u8>,
}

/// Why bytes aren't a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    /// Framing is wrong: a lost byte, or not a Tuya device at all.
    Garbled(&'static str),
    /// The frame is whole and doesn't check or decrypt under this key: the key is wrong.
    Key,
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::Garbled(why) => write!(f, "not a Tuya frame: {why}"),
            WireError::Key => f.write_str("the frame doesn't check under this local key"),
        }
    }
}

/// Who sends a frame: a device's frames carry a return code, an app's don't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    App,
    Device,
}

/// A frame for `version`, encrypted under `key`. `retcode` is for a device's frames (the fake's).
pub fn encode(
    version: Version,
    key: &[u8; 16],
    seq: u32,
    command: u32,
    retcode: Option<u32>,
    payload: &[u8],
) -> Vec<u8> {
    match version {
        Version::V33 => {
            let mut body = Vec::new();
            if let Some(code) = retcode {
                body.extend_from_slice(&code.to_be_bytes());
            }
            if !bare(command) {
                body.extend_from_slice(&version.header());
            }
            body.extend_from_slice(&ecb_encrypt(key, payload));
            frame_55aa(seq, command, &body, |bytes| {
                crc32(bytes).to_be_bytes().to_vec()
            })
        }
        Version::V34 => {
            let mut plain = Vec::new();
            if !bare(command) {
                plain.extend_from_slice(&version.header());
            }
            plain.extend_from_slice(payload);
            let mut body = Vec::new();
            if let Some(code) = retcode {
                body.extend_from_slice(&code.to_be_bytes());
            }
            body.extend_from_slice(&ecb_encrypt(key, &plain));
            frame_55aa(seq, command, &body, |bytes| hmac(key, bytes).to_vec())
        }
        Version::V35 => {
            let mut plain = Vec::new();
            if let Some(code) = retcode {
                plain.extend_from_slice(&code.to_be_bytes());
            }
            if !bare(command) {
                plain.extend_from_slice(&version.header());
            }
            plain.extend_from_slice(payload);
            encode_6699(key, seq, command, &plain, random_iv())
        }
    }
}

fn frame_55aa(seq: u32, command: u32, body: &[u8], check: impl Fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
    let probe = check(&[]);
    let length = body.len() + probe.len() + 4;
    let mut out = Vec::with_capacity(16 + length);
    out.extend_from_slice(&PREFIX_55AA);
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&command.to_be_bytes());
    out.extend_from_slice(&u32::try_from(length).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(body);
    let sum = check(&out);
    out.extend_from_slice(&sum);
    out.extend_from_slice(&SUFFIX_55AA);
    out
}

/// A 3.5 frame of `plain`, encrypted with this IV. Also how a 3.5 broadcast is made.
pub fn encode_6699(key: &[u8; 16], seq: u32, command: u32, plain: &[u8], iv: [u8; 12]) -> Vec<u8> {
    let length = 12 + plain.len() + 16;
    let mut out = Vec::with_capacity(18 + length + 4);
    out.extend_from_slice(&PREFIX_6699);
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&command.to_be_bytes());
    out.extend_from_slice(&u32::try_from(length).unwrap_or(u32::MAX).to_be_bytes());
    let aad = out[4..18].to_vec();
    let sealed = gcm_encrypt(key, &iv, &aad, plain);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&sealed);
    out.extend_from_slice(&SUFFIX_6699);
    out
}

/// The first whole frame at the start of `buffer`, and how many bytes it took. `Ok(None)` when
/// more bytes are needed. A frame of the wrong version is garbled, never misread.
pub fn decode(
    version: Version,
    key: &[u8; 16],
    from: From,
    buffer: &[u8],
) -> Result<Option<(Frame, usize)>, WireError> {
    match version {
        Version::V33 | Version::V34 => decode_55aa(version, key, from, buffer),
        Version::V35 => decode_6699(key, from, buffer),
    }
}

fn decode_55aa(
    version: Version,
    key: &[u8; 16],
    from: From,
    buffer: &[u8],
) -> Result<Option<(Frame, usize)>, WireError> {
    if buffer.len() < 16 {
        return prefix_so_far(buffer, &PREFIX_55AA);
    }
    if buffer[..4] != PREFIX_55AA {
        return Err(WireError::Garbled("no 55AA prefix"));
    }
    let seq = be32(&buffer[4..8]);
    let command = be32(&buffer[8..12]);
    let length = be32(&buffer[12..16]) as usize;
    let check_len = if version == Version::V33 { 4 } else { 32 };
    if length < check_len + 4 || length > MAX_FRAME {
        return Err(WireError::Garbled("impossible length"));
    }
    let total = 16 + length;
    if buffer.len() < total {
        return Ok(None);
    }
    if buffer[total - 4..total] != SUFFIX_55AA {
        return Err(WireError::Garbled("no AA55 suffix"));
    }
    let body_end = total - 4 - check_len;
    let sum = &buffer[body_end..total - 4];
    let expected = if version == Version::V33 {
        crc32(&buffer[..body_end]).to_be_bytes().to_vec()
    } else {
        hmac(key, &buffer[..body_end]).to_vec()
    };
    if sum != expected.as_slice() {
        // A CRC is keyless: a bad one is a damaged frame. An HMAC is keyed.
        return Err(if version == Version::V33 {
            WireError::Garbled("bad CRC")
        } else {
            WireError::Key
        });
    }
    let body = &buffer[16..body_end];
    let (mut retcode, rest) = split_retcode(version, from, body);
    let mut rest = rest;
    if version == Version::V33 && rest.starts_with(b"3.3") && rest.len() >= 15 {
        rest = &rest[15..];
    }
    let mut payload = if rest.is_empty() {
        Vec::new()
    } else {
        match ecb_decrypt(key, rest) {
            Some(payload) => payload,
            // Some 3.3 firmware complains in clear text ("json obj data unvalid"): that's an
            // answer, not a sign of the wrong key. Only a complaint: a 3.3 frame's CRC needs no
            // key, so clear JSON could come from anyone and is never taken as a reading.
            None if version == Version::V33 && is_complaint(rest) => rest.to_vec(),
            None if version == Version::V33
                && rest.len() > 4
                && rest[..2] == [0, 0]
                && is_complaint(&rest[4..]) =>
            {
                retcode = Some(be32(&rest[..4]));
                rest[4..].to_vec()
            }
            None => return Err(WireError::Key),
        }
    };
    if version == Version::V34 && payload.starts_with(b"3.4") && payload.len() >= 15 {
        payload.drain(..15);
    }
    Ok(Some((
        Frame {
            seq,
            command,
            retcode,
            payload,
        },
        total,
    )))
}

/// Whether the body starts with a return code. A device's frames do, except some unsolicited
/// ones: the code is a small number, so its first two bytes are zero, and what follows it is
/// whole AES blocks (after the clear 3.3 header, if there is one). The two readings differ by
/// four bytes, so only one of them can be whole blocks.
/// Clear text that isn't JSON: an error message.
fn is_complaint(bytes: &[u8]) -> bool {
    bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ')
        && !bytes
            .iter()
            .find(|b| **b != b' ')
            .is_some_and(|b| matches!(b, b'{' | b'['))
}

fn split_retcode(version: Version, from: From, body: &[u8]) -> (Option<u32>, &[u8]) {
    if from == From::App {
        return (None, body);
    }
    let blocks = |rest: &[u8]| {
        let rest = if version == Version::V33 && rest.starts_with(b"3.3") && rest.len() >= 15 {
            &rest[15..]
        } else {
            rest
        };
        rest.len() % 16 == 0
    };
    if body.len() >= 4 && body[0] == 0 && body[1] == 0 && blocks(&body[4..]) {
        (Some(be32(&body[..4])), &body[4..])
    } else {
        (None, body)
    }
}

fn decode_6699(
    key: &[u8; 16],
    from: From,
    buffer: &[u8],
) -> Result<Option<(Frame, usize)>, WireError> {
    if buffer.len() < 18 {
        return prefix_so_far(buffer, &PREFIX_6699);
    }
    if buffer[..4] != PREFIX_6699 {
        return Err(WireError::Garbled("no 6699 prefix"));
    }
    let seq = be32(&buffer[6..10]);
    let command = be32(&buffer[10..14]);
    let length = be32(&buffer[14..18]) as usize;
    if !(28..=MAX_FRAME).contains(&length) {
        return Err(WireError::Garbled("impossible length"));
    }
    let total = 18 + length + 4;
    if buffer.len() < total {
        return Ok(None);
    }
    if buffer[total - 4..total] != SUFFIX_6699 {
        return Err(WireError::Garbled("no 9966 suffix"));
    }
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&buffer[18..30]);
    let plain =
        gcm_decrypt(key, &iv, &buffer[4..18], &buffer[30..18 + length]).ok_or(WireError::Key)?;
    let mut rest = plain.as_slice();
    let mut retcode = None;
    // A device's plaintext starts with its return code, unless it starts with the header or the
    // JSON itself.
    if from == From::Device && rest.len() >= 4 && !rest.starts_with(b"3.5") && rest[0] != b'{' {
        retcode = Some(be32(&rest[..4]));
        rest = &rest[4..];
    }
    if rest.starts_with(b"3.5") && rest.len() >= 15 {
        rest = &rest[15..];
    }
    Ok(Some((
        Frame {
            seq,
            command,
            retcode,
            payload: rest.to_vec(),
        },
        total,
    )))
}

/// A short buffer is fine while what's there could still be the prefix.
fn prefix_so_far(buffer: &[u8], prefix: &[u8; 4]) -> Result<Option<(Frame, usize)>, WireError> {
    let n = buffer.len().min(4);
    if buffer[..n] == prefix[..n] {
        Ok(None)
    } else {
        Err(WireError::Garbled("no prefix"))
    }
}

fn be32(bytes: &[u8]) -> u32 {
    let mut word = [0u8; 4];
    word.copy_from_slice(&bytes[..4]);
    u32::from_be_bytes(word)
}

pub fn ecb_encrypt(key: &[u8; 16], plain: &[u8]) -> Vec<u8> {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let pad = 16 - plain.len() % 16;
    let mut out = plain.to_vec();
    out.extend(std::iter::repeat_n(u8::try_from(pad).unwrap_or(16), pad));
    for block in out.chunks_mut(16) {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
    out
}

/// ECB with PKCS#7 padding taken off; `None` when it isn't whole blocks or the padding is wrong,
/// which is what a wrong key looks like.
pub fn ecb_decrypt(key: &[u8; 16], ciphertext: &[u8]) -> Option<Vec<u8>> {
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return None;
    }
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut out = ciphertext.to_vec();
    for block in out.chunks_mut(16) {
        cipher.decrypt_block(GenericArray::from_mut_slice(block));
    }
    let pad = usize::from(*out.last()?);
    if pad == 0
        || pad > 16
        || out[out.len() - pad..]
            .iter()
            .any(|&b| usize::from(b) != pad)
    {
        return None;
    }
    out.truncate(out.len() - pad);
    Some(out)
}

/// One AES block, no padding: how 3.4 turns the two nonces into the session key.
pub fn ecb_block(key: &[u8; 16], block: [u8; 16]) -> [u8; 16] {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut block = GenericArray::from(block);
    cipher.encrypt_block(&mut block);
    block.into()
}

/// Ciphertext and tag.
pub fn gcm_encrypt(key: &[u8; 16], iv: &[u8; 12], aad: &[u8], plain: &[u8]) -> Vec<u8> {
    let cipher = Aes128Gcm::new(GenericArray::from_slice(key));
    cipher
        .encrypt(Nonce::from_slice(iv), Payload { msg: plain, aad })
        // Only fails past GCM's length limit, which a frame is far below.
        .unwrap_or_default()
}

pub fn gcm_decrypt(key: &[u8; 16], iv: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    let cipher = Aes128Gcm::new(GenericArray::from_slice(key));
    cipher
        .decrypt(Nonce::from_slice(iv), Payload { msg: sealed, aad })
        .ok()
}

pub fn hmac(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut mac =
        <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    if getrandom::fill(&mut bytes).is_err() {
        // Only an IV or a nonce: unique matters more than secret. Time and a count stand in.
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mixed = hmac(
            &now.to_be_bytes(),
            &COUNT.fetch_add(1, Ordering::Relaxed).to_be_bytes(),
        );
        bytes.copy_from_slice(&mixed[..N]);
    }
    bytes
}

fn random_iv() -> [u8; 12] {
    random_bytes()
}

/// The session key both ends derive from the two nonces, under the device's local key.
pub fn session_key(
    version: Version,
    local_key: &[u8; 16],
    app_nonce: &[u8; 16],
    device_nonce: &[u8; 16],
) -> [u8; 16] {
    let mut mixed = [0u8; 16];
    for (out, (a, b)) in mixed.iter_mut().zip(app_nonce.iter().zip(device_nonce)) {
        *out = a ^ b;
    }
    match version {
        Version::V33 | Version::V34 => ecb_block(local_key, mixed),
        Version::V35 => {
            let mut iv = [0u8; 12];
            iv.copy_from_slice(&app_nonce[..12]);
            let sealed = gcm_encrypt(local_key, &iv, &[], &mixed);
            let mut key = [0u8; 16];
            key.copy_from_slice(&sealed[..16]);
            key
        }
    }
}

/// CRC-32 (IEEE), as zlib computes it.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 16] = *b"0123456789abcdef";

    #[test]
    fn crc32_is_zlibs() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn the_broadcast_key_is_the_md5_of_tuyas_string() {
        // `printf %s yGAdlopoPVldABfn | md5`, checked when this was written.
        assert_eq!(
            BROADCAST_KEY
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            "6c1ec8e2bb9bb59ab50b0daf649b410a"
        );
    }

    #[test]
    fn ecb_pads_a_whole_block_onto_aligned_input() {
        let sealed = ecb_encrypt(&KEY, &[7u8; 16]);
        assert_eq!(sealed.len(), 32);
        assert_eq!(ecb_decrypt(&KEY, &sealed), Some(vec![7u8; 16]));
        assert_eq!(ecb_decrypt(b"fedcba9876543210", &sealed), None);
    }

    #[test]
    fn every_version_reads_back_what_it_wrote() {
        for version in Version::ALL {
            for (command, from, retcode) in [
                (cmd::CONTROL, From::App, None),
                (cmd::DP_QUERY, From::App, None),
                (cmd::STATUS, From::Device, Some(0)),
                (cmd::DP_QUERY_NEW, From::Device, Some(1)),
            ] {
                let payload = br#"{"dps":{"1":true}}"#;
                let bytes = encode(version, &KEY, 42, command, retcode, payload);
                let (frame, used) = decode(version, &KEY, from, &bytes)
                    .expect("valid")
                    .expect("whole");
                assert_eq!(used, bytes.len(), "{version}");
                assert_eq!(frame.seq, 42);
                assert_eq!(frame.command, command);
                assert_eq!(frame.retcode, retcode, "{version} {command}");
                assert_eq!(frame.payload, payload, "{version} {command}");
            }
        }
    }

    #[test]
    fn a_frame_arrives_in_pieces() {
        for version in Version::ALL {
            let bytes = encode(version, &KEY, 1, cmd::STATUS, Some(0), b"{}");
            for cut in 0..bytes.len() {
                assert_eq!(
                    decode(version, &KEY, From::Device, &bytes[..cut]),
                    Ok(None),
                    "{version} cut at {cut}"
                );
            }
        }
    }

    #[test]
    fn a_wrong_key_is_told_apart_from_a_garbled_frame() {
        for version in Version::ALL {
            let bytes = encode(version, &KEY, 1, cmd::STATUS, Some(0), b"{\"dps\":{}}");
            assert_eq!(
                decode(version, b"fedcba9876543210", From::Device, &bytes),
                Err(WireError::Key),
                "{version}"
            );
            let mut damaged = bytes.clone();
            damaged[0] = 9;
            assert!(matches!(
                decode(version, &KEY, From::Device, &damaged),
                Err(WireError::Garbled(_))
            ));
        }
    }

    #[test]
    fn a_clear_text_complaint_in_3_3_is_an_answer_not_a_wrong_key() {
        let complaint = b"json obj data unvalid";
        let mut body = 1u32.to_be_bytes().to_vec();
        body.extend_from_slice(complaint);
        let mut frame = PREFIX_55AA.to_vec();
        frame.extend_from_slice(&1u32.to_be_bytes());
        frame.extend_from_slice(&cmd::DP_QUERY.to_be_bytes());
        frame.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
        frame.extend_from_slice(&body);
        let crc = crc32(&frame);
        frame.extend_from_slice(&crc.to_be_bytes());
        frame.extend_from_slice(&SUFFIX_55AA);
        let (decoded, used) = decode(Version::V33, &KEY, From::Device, &frame)
            .expect("an answer")
            .expect("whole");
        assert_eq!(used, frame.len());
        assert_eq!(decoded.payload, complaint);
        assert_eq!(decoded.retcode, Some(1));
    }

    /// Frames computed apart from this code, with `openssl enc -aes-128-ecb`, Python's `hmac`
    /// and `zlib.crc32`, and Apple's CryptoKit for AES-GCM, following the layout tinytuya
    /// documents. Key `0123456789abcdef`; the status payload is `{"dps":{"1":true}}`.
    mod known_answers {
        pub const V33_STATUS: &str = "000055aa00000007000000080000003b00000000332e3300000000000000000000\
            0000c27ee03f8be481e63320de7dc6eb429664215f365b0dad6b2ac8fab15b1d40bd21e2d7900000aa55";
        pub const V33_CONTROL_APP: &str = "000055aa000000020000000700000037332e330000000000000000\
            00000000c27ee03f8be481e63320de7dc6eb429664215f365b0dad6b2ac8fab15b1d40bd81908fde0000aa55";
        pub const V34_STATUS: &str = "000055aa000000070000000800000058000000004490b05d74be9368c2\
            4a038cbaeded8e41fb8ef70a70a27b93a7e74ffe75426303000aeb4ff51d29188f82e4a162a1f63ab8a9f7\
            ea669079659ee532327e5058b281fee3fa1ad421ca2c7c4509e3093c0000aa55";
        pub const V34_CONTROL_APP: &str = "000055aa000000020000000d000000644490b05d74be9368c24a03\
            8cbaeded8e89ea503e4be494dfe0c010bc6c463c75f75d083e1a57e0625aa130b2793cec5d0a10453c2989\
            e9d26066aad19639bb679bafb9ea098296d4912220f357529c5a400c20eb11dba15f6b9a68956710f620000\
            0aa55";
        pub const V35_STATUS: &str = "00006699000000000007000000080000004130313233343536373839616\
            262420dfb1d4e1889030377e484daa3f39688761348df357046a50a5246b0e1fa898ccb7afef669ae037a63\
            3889f1c1524fb0189f9b00009966";
        /// Nonces sixteen `A`s (the app's) and sixteen `B`s (the device's).
        pub const SESSION_V34: &str = "bc264f3f987bbc37422bdc899692f232";
        pub const SESSION_V35: &str = "a4e5b1bf119e7514e41874a5e4fa07e2";
    }

    fn unhex(text: &str) -> Vec<u8> {
        let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
            .collect()
    }

    const STATUS_JSON: &[u8] = br#"{"dps":{"1":true}}"#;

    #[test]
    fn a_clear_text_reading_in_3_3_is_never_believed() {
        for json in [&br#"{"dps":{"1":true}}"#[..], br#" {"dps":{}}"#, br#"[1]"#] {
            let mut body = 0u32.to_be_bytes().to_vec();
            body.extend_from_slice(json);
            let mut frame = PREFIX_55AA.to_vec();
            frame.extend_from_slice(&1u32.to_be_bytes());
            frame.extend_from_slice(&cmd::DP_QUERY.to_be_bytes());
            frame.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
            frame.extend_from_slice(&body);
            let crc = crc32(&frame);
            frame.extend_from_slice(&crc.to_be_bytes());
            frame.extend_from_slice(&SUFFIX_55AA);
            assert_eq!(
                decode(Version::V33, &KEY, From::Device, &frame),
                Err(WireError::Key),
                "{}",
                String::from_utf8_lossy(json)
            );
        }
    }

    #[test]
    fn frames_made_elsewhere_decode() {
        for (version, frame) in [
            (Version::V33, known_answers::V33_STATUS),
            (Version::V34, known_answers::V34_STATUS),
            (Version::V35, known_answers::V35_STATUS),
        ] {
            let bytes = unhex(frame);
            let (decoded, used) = decode(version, &KEY, From::Device, &bytes)
                .unwrap_or_else(|error| panic!("{version}: {error:?}"))
                .expect("whole");
            assert_eq!(used, bytes.len(), "{version}");
            assert_eq!(decoded.seq, 7, "{version}");
            assert_eq!(decoded.command, cmd::STATUS, "{version}");
            assert_eq!(decoded.retcode, Some(0), "{version}");
            assert_eq!(decoded.payload, STATUS_JSON, "{version}");
        }
    }

    #[test]
    fn frames_made_here_match_frames_made_elsewhere() {
        let control_33 = br#"{"dps":{"1":true}}"#;
        let control_34 = br#"{"protocol":5,"t":1,"data":{"dps":{"1":true}}}"#;
        assert_eq!(
            encode(Version::V33, &KEY, 2, cmd::CONTROL, None, control_33),
            unhex(known_answers::V33_CONTROL_APP)
        );
        assert_eq!(
            encode(Version::V34, &KEY, 2, cmd::CONTROL_NEW, None, control_34),
            unhex(known_answers::V34_CONTROL_APP)
        );
        assert_eq!(
            encode(Version::V33, &KEY, 7, cmd::STATUS, Some(0), STATUS_JSON),
            unhex(known_answers::V33_STATUS)
        );
        assert_eq!(
            encode(Version::V34, &KEY, 7, cmd::STATUS, Some(0), STATUS_JSON),
            unhex(known_answers::V34_STATUS)
        );
        let mut plain = 0u32.to_be_bytes().to_vec();
        plain.extend_from_slice(&Version::V35.header());
        plain.extend_from_slice(STATUS_JSON);
        assert_eq!(
            encode_6699(&KEY, 7, cmd::STATUS, &plain, *b"0123456789ab"),
            unhex(known_answers::V35_STATUS)
        );
    }

    #[test]
    fn session_keys_match_keys_derived_elsewhere() {
        let app = [b'A'; 16];
        let device = [b'B'; 16];
        assert_eq!(
            session_key(Version::V34, &KEY, &app, &device).to_vec(),
            unhex(known_answers::SESSION_V34)
        );
        assert_eq!(
            session_key(Version::V35, &KEY, &app, &device).to_vec(),
            unhex(known_answers::SESSION_V35)
        );
    }

    #[test]
    fn truncated_or_damaged_frames_never_panic() {
        let frames = [
            unhex(known_answers::V33_STATUS),
            unhex(known_answers::V34_STATUS),
            unhex(known_answers::V35_STATUS),
        ];
        for (version, frame) in Version::ALL.into_iter().zip(&frames) {
            for cut in 0..frame.len() {
                // Cut short: still waiting, or refused; never a frame.
                assert!(
                    !matches!(
                        decode(version, &KEY, From::Device, &frame[..cut]),
                        Ok(Some(_))
                    ),
                    "{version} cut at {cut}"
                );
            }
            for at in 0..frame.len() {
                for flip in [0x01, 0x80, 0xff] {
                    let mut damaged = frame.clone();
                    damaged[at] ^= flip;
                    let _ = decode(version, &KEY, From::Device, &damaged);
                }
            }
            // A length field claiming far more than the buffer holds.
            let mut long = frame.clone();
            let at = if version == Version::V35 { 14 } else { 12 };
            long[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
            assert!(
                decode(version, &KEY, From::Device, &long).is_err(),
                "{version}"
            );
        }
    }

    #[test]
    fn a_frame_of_another_version_is_never_misread() {
        let v35 = encode(Version::V35, &KEY, 1, cmd::STATUS, Some(0), b"{}");
        assert!(decode(Version::V33, &KEY, From::Device, &v35).is_err());
        let v33 = encode(Version::V33, &KEY, 1, cmd::STATUS, Some(0), b"{}");
        assert!(decode(Version::V35, &KEY, From::Device, &v33).is_err());
    }

    #[test]
    fn the_session_key_differs_by_version_and_both_ends_agree() {
        let app = *b"AAAAAAAAAAAAAAAA";
        let device = *b"BBBBBBBBBBBBBBBB";
        let k34 = session_key(Version::V34, &KEY, &app, &device);
        let k35 = session_key(Version::V35, &KEY, &app, &device);
        assert_ne!(k34, k35);
        assert_ne!(k34, KEY);
        assert_eq!(k34, session_key(Version::V34, &KEY, &app, &device));
    }
}
