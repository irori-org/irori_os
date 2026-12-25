//! What travels over the Bluetooth connection, as far as a River 3 uses it: frames, the packets
//! encrypted in them, and the few protobuf fields read and written.
//!
//! The layout was worked out by the authors of `ha-ef-ble` and `ef-ble-reverse` (README.md).

use aes::Aes128;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};

/// CRC-8 (polynomial 0x07), over a packet's header.
pub fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, |crc, byte| {
        (0..8).fold(crc ^ byte, |crc, _| {
            if crc & 0x80 == 0 {
                crc << 1
            } else {
                crc << 1 ^ 0x07
            }
        })
    })
}

/// CRC-16/ARC, over a frame and over a packet.
pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0, |crc, byte| {
        (0..8).fold(crc ^ u16::from(*byte), |crc, _| {
            if crc & 1 == 0 {
                crc >> 1
            } else {
                crc >> 1 ^ 0xA001
            }
        })
    })
}

const BLOCK: usize = 16;

/// AES-128-CBC with one key and one initial vector for the whole connection.
#[derive(Clone)]
pub struct Cipher {
    aes: Aes128,
    iv: [u8; BLOCK],
}

impl std::fmt::Debug for Cipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cipher(…)")
    }
}

impl Cipher {
    pub fn new(key: [u8; BLOCK], iv: [u8; BLOCK]) -> Self {
        Self {
            aes: Aes128::new(&key.into()),
            iv,
        }
    }

    /// Pads as PKCS#7 does, then encrypts.
    pub fn encrypt(&self, plain: &[u8]) -> Vec<u8> {
        let pad = BLOCK - plain.len() % BLOCK;
        let mut data = plain.to_vec();
        data.extend(std::iter::repeat_n(u8::try_from(pad).unwrap_or(0), pad));
        let mut before = self.iv;
        for block in data.as_chunks_mut::<BLOCK>().0 {
            for (byte, mask) in block.iter_mut().zip(before) {
                *byte ^= mask;
            }
            self.aes.encrypt_block(GenericArray::from_mut_slice(block));
            before.copy_from_slice(block);
        }
        data
    }

    /// Decrypts whole blocks, leaving out any bytes after the last, and takes the padding off if
    /// there is any: the station doesn't always add it.
    pub fn decrypt(&self, data: &[u8]) -> Vec<u8> {
        let mut plain = Vec::with_capacity(data.len());
        let mut before = self.iv;
        for block in data.as_chunks::<BLOCK>().0 {
            let mut out = GenericArray::clone_from_slice(block);
            self.aes.decrypt_block(&mut out);
            plain.extend(out.iter().zip(before).map(|(byte, mask)| byte ^ mask));
            before.copy_from_slice(block);
        }
        let pad = plain.last().map_or(0, |last| usize::from(*last));
        if (1..=BLOCK).contains(&pad)
            && plain.len() >= pad
            && plain[plain.len() - pad..]
                .iter()
                .all(|b| usize::from(*b) == pad)
        {
            plain.truncate(plain.len() - pad);
        }
        plain
    }
}

/// A frame: `5A 5A`, what it carries, `01`, the length of the rest, the payload and a CRC-16.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// A step of the login, in the clear.
    Login,
    /// An encrypted packet.
    Packet,
}

const START: [u8; 2] = [0x5A, 0x5A];
const FRAME_HEADER: usize = 6;
/// Longer than any frame: a length above it is a start read in the middle of something else.
const MAX_FRAME: usize = 10_000;

impl Frame {
    pub fn encode(kind: FrameKind, payload: &[u8]) -> Vec<u8> {
        let mut out = START.to_vec();
        out.push(match kind {
            FrameKind::Login => 0x00,
            FrameKind::Packet => 0x10,
        });
        out.push(0x01);
        let length = u16::try_from(payload.len() + 2).unwrap_or(u16::MAX);
        out.extend(length.to_le_bytes());
        out.extend(payload);
        out.extend(crc16(&out).to_le_bytes());
        out
    }
}

/// Puts frames back together from notifications, which cut them anywhere.
#[derive(Debug, Default)]
pub struct Frames {
    buffer: Vec<u8>,
}

impl Frames {
    pub fn push(&mut self, data: &[u8]) -> Vec<Frame> {
        self.buffer.extend(data);
        let mut frames = Vec::new();
        loop {
            let from = self.buffer.windows(2).position(|pair| pair == START);
            let Some(from) = from else {
                // The first half of a start may be waiting for the second.
                let keep = usize::from(self.buffer.last() == Some(&START[0]));
                self.buffer.drain(..self.buffer.len() - keep);
                return frames;
            };
            self.buffer.drain(..from);
            if self.buffer.len() < FRAME_HEADER {
                return frames;
            }
            let length = usize::from(u16::from_le_bytes([self.buffer[4], self.buffer[5]]));
            let end = FRAME_HEADER + length;
            if !(2..=MAX_FRAME).contains(&length) {
                self.buffer.drain(..START.len());
                continue;
            }
            if self.buffer.len() < end {
                return frames;
            }
            let (body, crc) = self.buffer[..end].split_at(end - 2);
            if crc16(body).to_le_bytes() != *crc {
                self.buffer.drain(..START.len());
                continue;
            }
            frames.push(Frame {
                kind: if body[2] >> 4 == 0 {
                    FrameKind::Login
                } else {
                    FrameKind::Packet
                },
                payload: body[FRAME_HEADER..].to_vec(),
            });
            self.buffer.drain(..end);
        }
    }
}

/// The parts of a station that talk to the app, by address.
pub const APP: u8 = 0x21;
pub const APP_SETTINGS: u8 = 0x20;
pub const MAIN: u8 = 0x02;
pub const RADIO: u8 = 0x35;
pub const CLOCK: u8 = 0x0B;

/// Plain packets have their payload in the clear, with a CRC-16 after it. The others obscure it,
/// and what follows it is a CRC-16 or `BB BB`.
const PLAIN: u8 = 0x03;
const OBSCURED: u8 = 0x13;
const PACKET_HEADER: usize = 18;
const CLOSE: [u8; 2] = [0xBB, 0xBB];

/// A message between two parts of the station, or to and from the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub from: u8,
    pub to: u8,
    pub set: u8,
    pub id: u8,
    pub payload: Vec<u8>,
}

impl Packet {
    pub fn new(from: u8, to: u8, set: u8, id: u8, payload: Vec<u8>) -> Self {
        Self {
            from,
            to,
            set,
            id,
            payload,
        }
    }

    pub fn is(&self, from: u8, set: u8, id: u8) -> bool {
        (self.from, self.set, self.id) == (from, set, id)
    }

    /// As a login packet and the clock are sent.
    pub fn plain(&self) -> Vec<u8> {
        self.encode(PLAIN)
    }

    /// As protobuf messages are sent. The app sends these with a CRC-16 as well, and with a zero
    /// sequence number, which leaves the payload readable.
    pub fn protobuf(&self) -> Vec<u8> {
        self.encode(OBSCURED)
    }

    fn encode(&self, version: u8) -> Vec<u8> {
        let mut out = vec![0xAA, version];
        out.extend(
            u16::try_from(self.payload.len())
                .unwrap_or(u16::MAX)
                .to_le_bytes(),
        );
        out.push(crc8(&out));
        // A product byte, the sequence number and two unused bytes.
        out.extend([0x0D, 0, 0, 0, 0, 0, 0]);
        out.extend([self.from, self.to, 1, 1, self.set, self.id]);
        out.extend(&self.payload);
        out.extend(crc16(&out).to_le_bytes());
        out
    }

    /// Reads a decrypted packet. `None` for one that is damaged or of a layout a River 3 doesn't
    /// use.
    pub fn decode(data: &[u8]) -> Option<Self> {
        let header = data.get(..PACKET_HEADER)?;
        let version = header[1];
        if header[0] != 0xAA || version & 0x0F != PLAIN || crc8(&header[..4]) != header[4] {
            return None;
        }
        let end = PACKET_HEADER + usize::from(u16::from_le_bytes([header[2], header[3]]));
        let mut payload = data.get(PACKET_HEADER..end)?.to_vec();
        if version & 0x10 == 0 && data.get(end..end + 2)? != crc16(&data[..end]).to_le_bytes() {
            return None;
        }
        let mask = header[6];
        for byte in &mut payload {
            *byte ^= mask;
        }
        if version & 0x10 != 0 && payload.ends_with(&CLOSE) {
            payload.truncate(payload.len() - CLOSE.len());
        }
        Some(Self::new(
            header[12], header[13], header[16], header[17], payload,
        ))
    }
}

/// The value of a protobuf field, as far as they're read here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value {
    Whole(u64),
    Float(f32),
    /// A kind of field that isn't read.
    Other,
}

/// The fields of a protobuf message, in order, up to the first that can't be read.
pub fn fields(mut data: &[u8]) -> Vec<(u32, Value)> {
    fn varint(data: &mut &[u8]) -> Option<u64> {
        let mut number = 0;
        for shift in (0..64).step_by(7) {
            let (byte, rest) = data.split_first()?;
            *data = rest;
            number |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(number);
            }
        }
        None
    }
    fn field(data: &mut &[u8]) -> Option<(u32, Value)> {
        let tag = varint(data)?;
        let value = match tag & 7 {
            0 => Value::Whole(varint(data)?),
            5 => {
                let (bytes, rest) = data.split_first_chunk::<4>()?;
                *data = rest;
                Value::Float(f32::from_le_bytes(*bytes))
            }
            kind @ (1 | 2) => {
                let length = if kind == 1 { 8 } else { varint(data)? };
                *data = data.get(usize::try_from(length).ok()?..)?;
                Value::Other
            }
            _ => return None,
        };
        Some((u32::try_from(tag >> 3).ok()?, value))
    }
    let mut out = Vec::new();
    while let Some(read) = field(&mut data) {
        out.push(read);
    }
    out
}

/// One whole-number field. A zero is written out: these messages mark a field that is present,
/// and "off" is a zero.
pub fn whole(field: u32, value: u32) -> Vec<u8> {
    fn varint(mut number: u64, out: &mut Vec<u8>) {
        while number > 0x7F {
            out.push((number & 0x7F) as u8 | 0x80);
            number >>= 7;
        }
        out.push(number as u8);
    }
    let mut out = Vec::new();
    varint(u64::from(field) << 3, &mut out);
    varint(u64::from(value), &mut out);
    out
}

#[cfg(test)]
pub fn float(field: u32, value: f32) -> Vec<u8> {
    let mut out = whole(field, 0);
    out.pop();
    out[0] |= 5;
    out.extend(value.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The published check values of both checksums, and the header of a packet captured from a
    /// real station (in the README of `ef-ble-reverse`).
    #[test]
    fn checksums_match_their_published_check_values() {
        assert_eq!(crc8(b"123456789"), 0xF4);
        assert_eq!(crc16(b"123456789"), 0xBB3D);
        assert_eq!(crc8(&[0xAA, 0x13, 0xC2, 0x00]), 0xBB);
    }

    /// NIST SP 800-38A, F.2.1: AES-128-CBC, first two blocks.
    #[test]
    fn the_cipher_matches_the_published_example() {
        let cipher = Cipher::new(
            0x2b7e_1516_28ae_d2a6_abf7_1588_09cf_4f3c_u128.to_be_bytes(),
            0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f_u128.to_be_bytes(),
        );
        let mut plain = 0x6bc1_bee2_2e40_9f96_e93d_7e11_7393_172a_u128
            .to_be_bytes()
            .to_vec();
        plain.extend(0xae2d_8a57_1e03_ac9c_9eb7_6fac_45af_8e51_u128.to_be_bytes());
        let sealed = cipher.encrypt(&plain);
        assert_eq!(
            sealed[..16],
            0x7649_abac_8119_b246_cee9_8e9b_12e9_197d_u128.to_be_bytes()
        );
        assert_eq!(
            sealed[16..32],
            0x5086_cb9b_5072_19ee_95db_113a_9176_78b2_u128.to_be_bytes()
        );
        assert_eq!(sealed.len(), 48, "a whole block of padding");
        assert_eq!(cipher.decrypt(&sealed), plain);
        assert_eq!(cipher.decrypt(&sealed[..32]), plain, "no padding");
        assert_eq!(cipher.decrypt(&sealed[..40]), plain, "half a block more");
        assert!(cipher.decrypt(&[]).is_empty());
    }

    #[test]
    fn frames_are_put_back_together_from_any_pieces() {
        let first = Frame::encode(FrameKind::Login, &[1, 0, 9]);
        assert_eq!(first[..9], [0x5A, 0x5A, 0x00, 0x01, 5, 0, 1, 0, 9]);
        // A payload that itself looks like a start.
        let second = Frame::encode(FrameKind::Packet, &[0x5A, 0x5A, 0, 1, 0xFF, 0xFF]);
        let mut stream = vec![0x00, 0x5A, 0x11];
        stream.extend(&first);
        stream.extend(&second);
        for size in 1..stream.len() {
            let mut frames = Frames::default();
            let got: Vec<Frame> = stream.chunks(size).flat_map(|c| frames.push(c)).collect();
            assert_eq!(got.len(), 2, "in pieces of {size}");
            assert_eq!(
                (got[0].kind, got[0].payload.as_slice()),
                (FrameKind::Login, &[1, 0, 9][..])
            );
            assert_eq!(got[1].kind, FrameKind::Packet);
            assert!(frames.buffer.is_empty());
        }
    }

    #[test]
    fn a_damaged_frame_costs_only_itself() {
        let mut broken = Frame::encode(FrameKind::Login, &[1, 2, 3]);
        broken[7] ^= 1;
        broken.extend(Frame::encode(FrameKind::Login, &[4]));
        let got = Frames::default().push(&broken);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].payload, [4]);
    }

    /// The layout byte by byte, so a mistake shared by the two directions shows.
    #[test]
    fn a_packet_is_laid_out_as_the_app_does() {
        let packet = Packet::new(APP_SETTINGS, MAIN, 0xFE, 0x11, whole(76, 0));
        let sent = packet.protobuf();
        let header = [0xAA, 0x13, 3, 0, crc8(&[0xAA, 0x13, 3, 0])];
        assert_eq!(sent[..5], header);
        assert_eq!(
            sent[5..18],
            [0x0D, 0, 0, 0, 0, 0, 0, 0x20, 0x02, 1, 1, 0xFE, 0x11]
        );
        assert_eq!(
            sent[18..21],
            [0xE0, 0x04, 0x00],
            "field 76, present and zero"
        );
        assert_eq!(sent[21..], crc16(&sent[..21]).to_le_bytes());
        let plain = Packet::new(APP, RADIO, 0x35, 0x89, Vec::new()).plain();
        assert_eq!((plain[1], plain.len()), (3, 20));
        assert_eq!(
            Packet::decode(&plain),
            Some(Packet::new(APP, RADIO, 0x35, 0x89, Vec::new()))
        );
    }

    /// A packet a real station sent, decrypted, as published in the README of `ef-ble-reverse`.
    /// Not made by this codec, so it holds the layout to what stations do.
    #[test]
    fn a_packet_from_a_real_station_is_read() {
        let hex = "aa134500662c14a1c602011d0221010102041e011c150c363114141494391414d4512caf2b54704c\
                   331e011c160c393114141494391414d4512cfe4154704c311e011c170c3f3114141494391414d451\
                   2cbb4454704c37f209";
        let data: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex"))
            .collect();
        let packet = Packet::decode(&data).expect("reads");
        assert!(packet.is(MAIN, 0x02, 0x04));
        assert_eq!((packet.to, packet.payload.len()), (APP, 69));
        assert_eq!(packet.payload[..4], [0x0A, 0x15, 0x08, 0x01], "protobuf");
        let end = data.len() - 2;
        assert_eq!(data[end..], crc16(&data[..end]).to_le_bytes());
    }

    /// Obscured with the first byte of the sequence number, and closed with `BB BB`, after the
    /// payload or as the end of it.
    #[test]
    fn an_obscured_packet_is_read() {
        let mut data = vec![0xAA, 0x13, 2, 0];
        data.push(crc8(&data));
        data.extend([
            0x0D,
            0x5C,
            1,
            0,
            0,
            0,
            0,
            MAIN,
            APP_SETTINGS,
            1,
            1,
            0xFE,
            0x15,
        ]);
        data.extend([0x08, 0x05].map(|byte| byte ^ 0x5C));
        data.extend(CLOSE);
        let packet = Packet::decode(&data).expect("reads");
        assert!(packet.is(MAIN, 0xFE, 0x15));
        assert_eq!(packet.payload, [0x08, 0x05]);
        let mut inside = data[..20].to_vec();
        inside.extend(CLOSE.map(|byte| byte ^ 0x5C));
        inside[2] = 4;
        inside[4] = crc8(&inside[..4]);
        assert_eq!(Packet::decode(&inside), Some(packet));
        assert_eq!(Packet::decode(&data[..19]), None, "cut short");
        data[2] = 5;
        assert_eq!(Packet::decode(&data), None, "a damaged header");
        let mut plain = Packet::new(1, 2, 3, 4, vec![5]).plain();
        plain[18] ^= 1;
        assert_eq!(Packet::decode(&plain), None, "a damaged payload");
    }

    #[test]
    fn protobuf_fields_are_read_and_the_rest_stepped_over() {
        let mut data = whole(270, 90);
        data.extend([0x12, 0x03, 1, 2, 3]); // field 2, three bytes
        data.extend([0x09, 0, 0, 0, 0, 0, 0, 0, 0]); // field 1, eight bytes
        data.extend(float(262, 73.5));
        assert_eq!(
            fields(&data),
            [
                (270, Value::Whole(90)),
                (2, Value::Other),
                (1, Value::Other),
                (262, Value::Float(73.5)),
            ]
        );
        // Cut anywhere, or with a length past the end, it stops and doesn't panic.
        for end in 0..data.len() {
            fields(&data[..end]);
        }
        assert!(fields(&[0x12, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F]).is_empty());
        assert!(fields(&[0xFF; 20]).is_empty());
    }
}
