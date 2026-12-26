//! Commands to SwitchBot devices over Bluetooth: the frames, and the locks' encryption.
//!
//! Ported from pySwitchbot (MIT), which is what Home Assistant uses. A frame starts with `0x57`,
//! and the device answers each one with a status byte, 1 when it did it.
//!
//! A lock takes only encrypted frames. Its key and the key's one-byte id come from the SwitchBot
//! account and stay the same until the lock is paired again. Each connection starts by asking the
//! lock for an IV, which also says the cipher mode. Then a frame is `0x57`, the key id, two check
//! bytes, and the command encrypted without its `0x57`. In CTR mode every message is encrypted
//! from the same IV, and the check bytes are the start of the IV. In GCM mode the check bytes are
//! the start of the tag, and the IV goes up by one after each command.

use std::fmt;
use std::time::Duration;

use aes::Aes128;
use aes_gcm::Aes128Gcm;
use aes_gcm::aead::{Aead as _, KeyInit as _};
use ctr::cipher::{KeyIvInit as _, StreamCipher as _};
use tokio::time::Instant;

use super::advert;
use super::link::{Connector, Link};
use crate::model::Reading;

/// The statuses a device answers a command with when it did it. They mean different things by
/// device: 6 is done with a low battery for a lock, and 5 is already there for a Bot, but
/// "not supported" for the others.
const LOCK_DONE: &[u8] = &[1, 6];
const BOT_DONE: &[u8] = &[1, 5];
const CURTAIN_DONE: &[u8] = &[1];
/// The first byte of a lock's message about itself, sent without being asked.
const UNASKED: u8 = 0x0f;

/// A lock's key, and the id the lock knows it by.
#[derive(Clone, PartialEq, Eq)]
pub struct LockKey {
    id: u8,
    key: [u8; 16],
}

impl fmt::Debug for LockKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LockKey(…)")
    }
}

impl std::str::FromStr for LockKey {
    type Err = String;

    /// Reads `key id:key`, two and thirty-two hexadecimal digits. An error never repeats it.
    fn from_str(text: &str) -> Result<Self, String> {
        const FORM: &str = "A lock key must be the 2-digit key ID, a colon, and the 32-digit \
                            encryption key, in hexadecimal.";
        let (id, key) = text.trim().split_once(':').ok_or(FORM)?;
        let id: [u8; 1] = hex(id.trim()).ok_or(FORM)?;
        let key = hex(key.trim()).ok_or(FORM)?;
        Ok(LockKey { id: id[0], key })
    }
}

fn hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0; N];
    for (at, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[at * 2..at * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// What a lock is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockAction {
    Lock,
    /// Turns the bolt back and leaves the latch alone, so the door stays shut.
    Unlock,
    /// Turns the bolt back and, on a lock set up to do so, pulls the latch too: the door opens.
    Open,
}

/// The locks, by how their frames differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockModel {
    Lock,
    Lite,
    Pro,
    Ultra,
    Vision,
    VisionPro,
    ProWifi,
}

impl LockModel {
    /// From the type SwitchBot's cloud gives.
    pub fn of(device_type: &str) -> Option<Self> {
        Some(match device_type {
            "Smart Lock" => LockModel::Lock,
            "Smart Lock Lite" | "Lock Lite" => LockModel::Lite,
            "Smart Lock Pro" => LockModel::Pro,
            "Smart Lock Ultra" => LockModel::Ultra,
            "Lock Vision" => LockModel::Vision,
            "Lock Vision Pro" => LockModel::VisionPro,
            "Smart Lock Pro Wifi" => LockModel::ProWifi,
            _ => return None,
        })
    }

    /// The byte that names the model in a request for its state.
    fn code(self) -> u8 {
        match self {
            LockModel::Lock | LockModel::Lite => 0x01,
            LockModel::Vision | LockModel::VisionPro => 0x02,
            LockModel::Pro => 0x04,
            LockModel::Ultra => 0x07,
            LockModel::ProWifi => 0x0a,
        }
    }

    fn command(self, action: LockAction) -> Vec<u8> {
        let mut frame = vec![0x57, 0x0f, 0x4e, 0x01, 0x01];
        if matches!(self, LockModel::Lock | LockModel::Lite) {
            frame.push(0x10);
        } else {
            frame.extend([0x00, 0x00]);
        }
        frame.push(match action {
            LockAction::Lock => 0x00,
            LockAction::Unlock => 0xa0,
            LockAction::Open => 0x80,
        });
        frame
    }

    /// Turns on the lock's own messages. The app and pySwitchbot send it before every command.
    fn listen(self) -> Vec<u8> {
        vec![0x57, 0x0e, 0x01, 0x00, 0x1e, 0x00, 0x00, 0x81, self.code()]
    }

    fn ask(self) -> Vec<u8> {
        vec![0x57, 0x0f, 0x4f, 0x81, self.code()]
    }

    /// What the lock says about its bolt and its door.
    fn read(self, info: &[u8]) -> Option<Reading> {
        let first = *info.first()?;
        let mut reading = Reading {
            calibrated: Some(first & 0x80 != 0),
            ..Reading::default()
        };
        match self {
            LockModel::Lock | LockModel::VisionPro => {
                reading.bolt = advert::bolt((first & 0x70) >> 4);
                reading.door_open = Some(first & 0x04 != 0);
            }
            LockModel::Lite | LockModel::Vision => {
                reading.bolt = advert::bolt((first & 0x70) >> 4);
            }
            LockModel::Pro | LockModel::Ultra | LockModel::ProWifi => {
                reading.bolt = advert::bolt((first & 0x78) >> 3);
                reading.door_open = Some(info.get(1)? & 0x10 != 0);
            }
        }
        Some(reading)
    }
}

/// What to do over Bluetooth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Order {
    Lock {
        model: LockModel,
        key: LockKey,
        action: LockAction,
    },
    /// Frames for a device that needs no key. Curtains take one of two forms, by their age: all
    /// are sent, and it worked when one was accepted.
    Plain {
        frames: Vec<Vec<u8>>,
        /// The statuses that say it did it.
        done: &'static [u8],
    },
}

impl Order {
    /// A Bot's arm: `0x00` press, `0x01` on, `0x02` off.
    pub fn bot(arm: u8) -> Self {
        Order::Plain {
            frames: vec![vec![0x57, 0x01, arm]],
            done: BOT_DONE,
        }
    }

    /// A curtain to `closed` percent, 0 being open.
    pub fn curtain(closed: u8) -> Self {
        Self::to_curtain(vec![
            vec![0x57, 0x0f, 0x45, 0x01, 0x01, 0x01, closed],
            // At its normal speed.
            vec![0x57, 0x0f, 0x45, 0x01, 0x05, 0xff, closed],
        ])
    }

    pub fn curtain_stop() -> Self {
        Self::to_curtain(vec![
            vec![0x57, 0x0f, 0x45, 0x01, 0x00, 0x01],
            vec![0x57, 0x0f, 0x45, 0x01, 0x00, 0xff],
        ])
    }

    fn to_curtain(frames: Vec<Vec<u8>>) -> Self {
        Order::Plain {
            frames,
            done: CURTAIN_DONE,
        }
    }
}

/// Why an order wasn't carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// The device did nothing: it wasn't reached in time, or it refused. Another way may be
    /// tried.
    NotDone(String),
    /// The command was sent and the answer never came. It may have been carried out, so it must
    /// not be sent again, by this way or another.
    Unknown,
}

/// How long the parts of an order may take, from when it's started.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Until the command itself is sent. Past it, nothing is sent.
    pub send_by: Instant,
    /// How long the device has to answer the command, all its forms together.
    pub answer: Duration,
}

/// Carries out `order` on the device `mac`. `Ok` once the device accepted it, with the open
/// session of a lock, to follow its bolt with.
pub async fn carry_out(
    connector: &dyn Connector,
    mac: &str,
    order: Order,
    limits: Limits,
) -> Result<Option<Session>, Fault> {
    let late = |_| Fault::NotDone("it did not respond over Bluetooth in time".into());
    let connecting = connector.connect(mac);
    let link = tokio::time::timeout_at(limits.send_by, connecting)
        .await
        .map_err(late)?
        .map_err(Fault::NotDone)?;
    match order {
        Order::Lock { model, key, action } => {
            let session = async {
                let mut session = Session::open(link, model, key).await?;
                // Only turns on messages: whatever it answers, the command can be sent.
                session.exchange(&model.listen()).await?;
                Ok(session)
            };
            let mut session = tokio::time::timeout_at(limits.send_by, session)
                .await
                .map_err(late)?
                .map_err(Fault::NotDone)?;
            let command = model.command(action);
            let sent = session.exchange(&command);
            // From here on the lock may have the command, whatever happens to the connection.
            let answer = tokio::time::timeout(limits.answer, sent)
                .await
                .map_err(|_| Fault::Unknown)?
                .map_err(|_| Fault::Unknown)?;
            accepted(&answer, LOCK_DONE)?;
            Ok(Some(session))
        }
        Order::Plain {
            frames,
            done: says_done,
        } => {
            let mut link = link;
            let mut refused = None;
            let mut done = false;
            let until = Instant::now() + limits.answer;
            for frame in frames {
                let sent = exchange(link.as_mut(), frame);
                match tokio::time::timeout_at(until, sent).await {
                    Ok(Ok(answer)) => match accepted(&answer, says_done) {
                        Ok(()) => done = true,
                        Err(why) => refused = Some(why),
                    },
                    // One form was accepted, so the order is carried out.
                    _ if done => break,
                    _ => return Err(Fault::Unknown),
                }
            }
            match refused {
                Some(why) if !done => Err(why),
                _ => Ok(None),
            }
        }
    }
}

fn accepted(answer: &[u8], done: &[u8]) -> Result<(), Fault> {
    match answer.first() {
        Some(status) if done.contains(status) => Ok(()),
        // Low battery, from a device that isn't known to go on after saying so.
        Some(6) => Err(Fault::Unknown),
        Some(7 | 9) => Err(Fault::NotDone(
            "it is protected by a password in the SwitchBot app".into(),
        )),
        Some(status) => Err(Fault::NotDone(format!(
            "it refused the command over Bluetooth (status {status})"
        ))),
        None => Err(Fault::Unknown),
    }
}

/// Sends a frame and waits for its answer, leaving out what the device says without being asked.
async fn exchange(link: &mut dyn Link, frame: Vec<u8>) -> Result<Vec<u8>, String> {
    link.write(frame).await?;
    loop {
        match link.answer().await {
            Some(answer) if answer.first() == Some(&UNASKED) => {}
            Some(answer) => return Ok(answer),
            None => return Err("the Bluetooth connection was lost".into()),
        }
    }
}

/// An encrypted connection to a lock.
pub struct Session {
    link: Box<dyn Link>,
    model: LockModel,
    cipher: Cipher,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Session({:?})", self.model)
    }
}

impl Session {
    async fn open(mut link: Box<dyn Link>, model: LockModel, key: LockKey) -> Result<Self, String> {
        let hello = vec![0x57, 0x00, 0x00, 0x00, 0x0f, 0x21, 0x03, key.id];
        let answer = exchange(link.as_mut(), hello).await?;
        let cipher = Cipher::from_answer(key, &answer)?;
        Ok(Self {
            link,
            model,
            cipher,
        })
    }

    async fn exchange(&mut self, frame: &[u8]) -> Result<Vec<u8>, String> {
        let sealed = self.cipher.seal(frame)?;
        let answer = exchange(self.link.as_mut(), sealed).await?;
        Ok(self.cipher.open(&answer))
    }

    /// Asks the lock where its bolt and door are.
    pub async fn read(&mut self) -> Result<Reading, String> {
        let answer = self.exchange(&self.model.ask()).await?;
        match answer.split_first() {
            Some((status, info)) if LOCK_DONE.contains(status) => self
                .model
                .read(info)
                .ok_or_else(|| "the lock's answer was too short".to_owned()),
            _ => Err("the lock did not give its state".into()),
        }
    }
}

enum Mode {
    Ctr([u8; 16]),
    Gcm([u8; 12]),
}

struct Cipher {
    key: LockKey,
    mode: Mode,
}

impl Cipher {
    /// From the lock's answer to the request for an IV: a status, a byte, the mode, a byte, and
    /// the IV, which in GCM mode has four more bytes after it.
    fn from_answer(key: LockKey, answer: &[u8]) -> Result<Self, String> {
        if answer.first() != Some(&1) {
            return Err(
                "the lock did not accept the key ID. Check the lock's key in this extension's \
                 settings"
                    .into(),
            );
        }
        let rest = answer.get(4..).unwrap_or_default();
        let mode = match answer.get(2) {
            Some(0) => rest.try_into().ok().map(Mode::Ctr),
            Some(1) => rest
                .len()
                .checked_sub(4)
                .and_then(|end| rest[..end].try_into().ok())
                .map(Mode::Gcm),
            _ => None,
        };
        mode.map(|mode| Self { key, mode })
            .ok_or_else(|| "the lock uses an encryption Irori does not know".into())
    }

    fn seal(&self, frame: &[u8]) -> Result<Vec<u8>, String> {
        let mut plain = frame[1..].to_vec();
        let check = match &self.mode {
            Mode::Ctr(iv) => {
                self.stream(iv, &mut plain);
                [iv[0], iv[1]]
            }
            Mode::Gcm(iv) => {
                let sealed = Aes128Gcm::new(&self.key.key.into())
                    .encrypt(&(*iv).into(), plain.as_slice())
                    .map_err(|_| "the command could not be encrypted".to_owned())?;
                let (text, tag) = sealed.split_at(plain.len());
                plain = text.to_vec();
                [tag[0], tag[1]]
            }
        };
        let mut out = vec![frame[0], self.key.id, check[0], check[1]];
        out.extend(plain);
        Ok(out)
    }

    /// The answer's status and its decrypted body. A lock sends only two bytes of GCM's tag, too
    /// few to check with, so the body is decrypted without checking, as SwitchBot's app does.
    fn open(&mut self, answer: &[u8]) -> Vec<u8> {
        let mut body = answer.get(4..).unwrap_or_default().to_vec();
        match &mut self.mode {
            Mode::Ctr(iv) => {
                let iv = *iv;
                self.stream(&iv, &mut body);
            }
            Mode::Gcm(iv) => {
                // GCM encrypts in CTR mode, counting from 2 after the IV.
                let mut counter = [0; 16];
                counter[..12].copy_from_slice(iv);
                counter[15] = 2;
                for byte in iv.iter_mut().rev() {
                    *byte = byte.wrapping_add(1);
                    if *byte != 0 {
                        break;
                    }
                }
                self.stream(&counter, &mut body);
            }
        }
        let mut out = answer.get(..1).unwrap_or_default().to_vec();
        out.extend(body);
        out
    }

    fn stream(&self, iv: &[u8; 16], data: &mut [u8]) {
        ctr::Ctr128BE::<Aes128>::new(&self.key.key.into(), iv.into()).apply_keystream(data);
    }
}

#[cfg(test)]
pub(crate) mod tests;
