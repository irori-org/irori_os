//! A login to a station, and the encrypted packets after it.
//!
//! Both sides make a key pair and share a secret. With it the station sends a random number and a
//! place in the key table (`key.rs`), which make the key of the connection. Then Irori proves
//! that it knows the account the station is bound to.

use std::collections::VecDeque;
use std::time::Duration;

use md5::{Digest as _, Md5};
use tokio::time::{Instant, timeout_at};

use crate::curve::{PUBLIC, Pair};
use crate::key::KeyTable;
use crate::link::Link;
use crate::settings::{Serial, UserId};
use crate::wire::{APP, Cipher, Frame, FrameKind, Frames, Packet, RADIO};

/// Each answer of the login.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

const LOGIN: u8 = 0x35;
const LOGIN_STATE: u8 = 0x89;
const LOGIN_ACCOUNT: u8 = 0x86;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginError {
    /// The connection failed.
    Link(String),
    /// The station didn't answer the packets sent with the key of the connection, so the key is
    /// probably wrong.
    Key,
    /// The station refused the account.
    Refused(Refusal),
}

/// Why a station refuses a login, by its number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    WrongUser,
    BoundToAnother,
    NotBound,
    TooMany,
    Other(u8),
}

impl Refusal {
    fn of(code: u8) -> Self {
        match code {
            3 => Refusal::BoundToAnother,
            4 => Refusal::NotBound,
            6 => Refusal::WrongUser,
            7 => Refusal::TooMany,
            other => Refusal::Other(other),
        }
    }

    /// Whether it stays refused until the settings or the station's account change.
    pub fn lasts(self) -> bool {
        matches!(
            self,
            Refusal::WrongUser | Refusal::BoundToAnother | Refusal::NotBound
        )
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::WrongUser => f.write_str(
                "it does not accept the user ID. Check the user ID in the EcoFlow settings",
            ),
            Refusal::BoundToAnother => f.write_str("it is bound to another EcoFlow account"),
            Refusal::NotBound => f.write_str(
                "it is not bound to an EcoFlow account. Add it in the EcoFlow app, then save the EcoFlow settings again",
            ),
            Refusal::TooMany => f.write_str("it already has the maximum number of users"),
            Refusal::Other(code) => write!(f, "it refused the login (code {code})"),
        }
    }
}

impl std::fmt::Display for LoginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoginError::Link(why) => f.write_str(why),
            LoginError::Key => {
                f.write_str("it does not respond to the login; its firmware may use a login that Irori does not support")
            }
            LoginError::Refused(refusal) => refusal.fmt(f),
        }
    }
}

/// A login that a station accepted.
#[derive(Debug)]
pub struct Session {
    link: Link,
    cipher: Cipher,
    frames: Frames,
    /// Frames received and not yet read.
    waiting: VecDeque<Frame>,
    /// A reading that came as the answer to the login, for [`Session::receive`].
    early: Option<Packet>,
}

/// What the account proves itself with: a digest of the user ID and the serial number.
fn proof(user: &UserId, serial: &Serial) -> Vec<u8> {
    Md5::new()
        .chain_update(user.expose())
        .chain_update(serial.as_str())
        .finalize()
        .iter()
        .flat_map(|byte| format!("{byte:02X}").into_bytes())
        .collect()
}

/// Before there's a key.
struct Opening<'a> {
    link: &'a mut Link,
    frames: Frames,
}

impl Opening<'_> {
    /// Sends one step of the login and waits for its answer, which starts with the same byte.
    async fn ask(&mut self, step: &[u8], at_least: usize) -> Result<Vec<u8>, String> {
        self.link
            .send(&Frame::encode(FrameKind::Login, step))
            .await?;
        let deadline = Instant::now() + ANSWER_WITHIN;
        loop {
            let data = timeout_at(deadline, self.link.receive())
                .await
                .map_err(|_| "the power station did not answer the login")??;
            let answer = self.frames.push(&data).into_iter().find(|frame| {
                frame.kind == FrameKind::Login
                    && frame.payload.first() == step.first()
                    && frame.payload.len() >= at_least
            });
            if let Some(answer) = answer {
                return Ok(answer.payload);
            }
        }
    }
}

impl Session {
    /// Logs in to `serial` over `link`, which is closed when that fails.
    pub async fn open(
        mut link: Link,
        table: KeyTable,
        user: &UserId,
        serial: &Serial,
    ) -> Result<Self, LoginError> {
        let cipher = match exchange(&mut link, table).await {
            Ok(cipher) => cipher,
            Err(why) => {
                link.close().await;
                return Err(LoginError::Link(why));
            }
        };
        let mut session = Session {
            link,
            cipher,
            frames: Frames::default(),
            waiting: VecDeque::new(),
            early: None,
        };
        match session.log_in(user, serial).await {
            Ok(()) => Ok(session),
            Err(error) => {
                session.close().await;
                Err(error)
            }
        }
    }

    async fn log_in(&mut self, user: &UserId, serial: &Serial) -> Result<(), LoginError> {
        self.ask(LOGIN_STATE, Vec::new()).await?;
        let answer = self.ask(LOGIN_ACCOUNT, proof(user, serial)).await?;
        match answer {
            // The station started sending its readings, which it does only for its account.
            None => Ok(()),
            Some(answer) => match answer.first() {
                None | Some(0) => Ok(()),
                Some(code) => Err(LoginError::Refused(Refusal::of(*code))),
            },
        }
    }

    /// Asks the login something. `None` when the station sent something else instead.
    async fn ask(&mut self, id: u8, payload: Vec<u8>) -> Result<Option<Vec<u8>>, LoginError> {
        let packet = Packet::new(APP, RADIO, LOGIN, id, payload);
        self.send(&packet.plain()).await.map_err(LoginError::Link)?;
        let deadline = Instant::now() + ANSWER_WITHIN;
        loop {
            let packet = timeout_at(deadline, self.receive())
                .await
                .map_err(|_| LoginError::Key)?
                .map_err(LoginError::Link)?;
            if packet.is(RADIO, LOGIN, id) {
                return Ok(Some(packet.payload));
            }
            if id == LOGIN_ACCOUNT && packet.is(crate::wire::MAIN, 0xFE, 0x15) {
                self.early = Some(packet);
                return Ok(None);
            }
        }
    }

    /// Sends an encoded packet.
    pub async fn send(&mut self, packet: &[u8]) -> Result<(), String> {
        let frame = Frame::encode(FrameKind::Packet, &self.cipher.encrypt(packet));
        self.link.send(&frame).await
    }

    /// The next packet. One that can't be read is left out. Dropping the future loses nothing.
    pub async fn receive(&mut self) -> Result<Packet, String> {
        if let Some(packet) = self.early.take() {
            return Ok(packet);
        }
        loop {
            while let Some(frame) = self.waiting.pop_front() {
                if frame.kind != FrameKind::Packet {
                    continue;
                }
                if let Some(packet) = Packet::decode(&self.cipher.decrypt(&frame.payload)) {
                    return Ok(packet);
                }
                tracing::debug!("a packet of {} bytes can't be read", frame.payload.len());
            }
            let data = self.link.receive().await?;
            self.waiting.extend(self.frames.push(&data));
        }
    }

    pub async fn close(&mut self) {
        self.link.close().await;
    }
}

/// Agrees on the key of the connection.
async fn exchange(link: &mut Link, table: KeyTable) -> Result<Cipher, String> {
    let mut random = [0; 20];
    getrandom::fill(&mut random).map_err(|error| format!("no random numbers: {error}"))?;
    let pair = Pair::new(random).ok_or("no random numbers")?;
    let mut opening = Opening {
        link,
        frames: Frames::default(),
    };

    let mut hello = vec![0x01, 0x00];
    hello.extend(pair.public);
    let answer = opening.ask(&hello, 3 + PUBLIC).await?;
    // The byte before the key says which curve it's on; only this one is known to be used.
    let theirs: &[u8; PUBLIC] = answer[3..]
        .first_chunk()
        .ok_or("the power station sent a key that is too short")?;
    let shared = pair
        .shared(theirs)
        .ok_or("the power station sent a key that is not valid")?;

    let first: [u8; 16] = *shared.first_chunk().ok_or("no shared secret")?;
    let iv: [u8; 16] = Md5::digest(shared).into();
    let sealed = opening.ask(&[0x02], 33).await?;
    let plain = Cipher::new(first, iv).decrypt(&sealed[1..]);
    let (Some(number), Some(seed)) = (
        plain.first_chunk::<16>(),
        plain
            .get(16..18)
            .and_then(|seed| <[u8; 2]>::try_from(seed).ok()),
    ) else {
        return Err("the power station sent a login that is too short".to_owned());
    };
    let key = table
        .session_key(seed, *number)
        .ok_or("the power station asked for a key that is not in the key table")?;
    Ok(Cipher::new(key, iv))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `md5("1234567890" + "R651TEST00000001")`, worked out with another program (`md5 -s`).
    #[test]
    fn the_proof_is_a_digest_in_upper_case() {
        let settings: crate::settings::Settings = serde_json::from_value(serde_json::json!({
            "user_id": "1234567890", "stations": ["R651TEST00000001"],
        }))
        .expect("loads");
        let user = settings.user_id.expect("a user");
        assert_eq!(
            proof(&user, &settings.stations[0]),
            b"5B3553DC78081DA12F5EB4052E2B51D0"
        );
    }
}
