//! One open connection to a device on TCP 6668: the handshake, and frames in and out.
//!
//! A device takes few connections, often one, so each device has exactly one, kept open: what
//! the device pushes when something changes (someone walks in) arrives straight away, and
//! commands go down the same connection.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::wire::{self, Frame, From, Version, WireError, cmd};

/// The port every Tuya device listens on.
pub const PORT: u16 = 6668;

/// How long connecting, the handshake, and one answer may take.
pub const EXCHANGE: Duration = Duration::from_secs(5);

/// Data points by number, as the device reports them.
pub type Dps = BTreeMap<String, Value>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// Nothing answered, or the connection dropped.
    Unreachable(String),
    /// It answered and the local key doesn't match: a wrong key, or the device was paired
    /// again and has a new one.
    Key,
    /// It answered something that isn't this version of the protocol.
    Protocol(String),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::Unreachable(why) => write!(f, "is unreachable: {why}"),
            SessionError::Key => f.write_str("rejected its local key"),
            SessionError::Protocol(why) => write!(f, "sent an unexpected response: {why}"),
        }
    }
}

impl std::convert::From<WireError> for SessionError {
    fn from(error: WireError) -> Self {
        match error {
            WireError::Key => SessionError::Key,
            WireError::Garbled(why) => SessionError::Protocol(why.to_owned()),
        }
    }
}

/// What a device sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Incoming {
    pub command: u32,
    pub retcode: Option<u32>,
    /// The data points it carried, if any.
    pub dps: Option<Dps>,
    /// Its text, when it isn't JSON: a device's complaint ("data format error").
    pub text: Option<String>,
}

pub struct Session {
    stream: TcpStream,
    version: Version,
    id: String,
    /// The local key for 3.3, the session key for 3.4 and 3.5.
    key: [u8; 16],
    seq: u32,
    buffer: Vec<u8>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Connects and, for 3.4 and 3.5, agrees a session key.
    pub async fn open(
        address: SocketAddr,
        id: &str,
        local_key: &[u8; 16],
        version: Version,
    ) -> Result<Session, SessionError> {
        let stream = tokio::time::timeout(EXCHANGE, TcpStream::connect(address))
            .await
            .map_err(|_| SessionError::Unreachable("no answer".into()))?
            .map_err(|error| SessionError::Unreachable(error.kind().to_string()))?;
        let _ = stream.set_nodelay(true);
        let mut session = Session {
            stream,
            version,
            id: id.to_owned(),
            key: *local_key,
            seq: 0,
            buffer: Vec::new(),
        };
        if version.negotiates() {
            session.negotiate(local_key).await?;
        }
        Ok(session)
    }

    pub fn version(&self) -> Version {
        self.version
    }

    async fn negotiate(&mut self, local_key: &[u8; 16]) -> Result<(), SessionError> {
        let app_nonce: [u8; 16] = wire::random_bytes();
        self.send(cmd::SESS_KEY_NEG_START, &app_nonce).await?;
        let frame = tokio::time::timeout(EXCHANGE, self.next_frame())
            .await
            .map_err(|_| SessionError::Unreachable("no answer to the handshake".into()))??;
        if frame.command != cmd::SESS_KEY_NEG_RESP || frame.payload.len() < 48 {
            return Err(SessionError::Protocol(
                "the handshake wasn't answered".into(),
            ));
        }
        let mut device_nonce = [0u8; 16];
        device_nonce.copy_from_slice(&frame.payload[..16]);
        // The device proves it holds the same key by signing our nonce with it.
        if wire::hmac(local_key, &app_nonce) != frame.payload[16..48] {
            return Err(SessionError::Key);
        }
        let proof = wire::hmac(local_key, &device_nonce);
        self.send(cmd::SESS_KEY_NEG_FINISH, &proof).await?;
        self.key = wire::session_key(self.version, local_key, &app_nonce, &device_nonce);
        Ok(())
    }

    async fn send(&mut self, command: u32, payload: &[u8]) -> Result<(), SessionError> {
        self.seq = self.seq.wrapping_add(1);
        let bytes = wire::encode(self.version, &self.key, self.seq, command, None, payload);
        tokio::time::timeout(EXCHANGE, self.stream.write_all(&bytes))
            .await
            .map_err(|_| SessionError::Unreachable("writing stalled".into()))?
            .map_err(|error| SessionError::Unreachable(error.kind().to_string()))
    }

    /// The next whole frame. Cancel-safe: bytes read before a cancel stay in the buffer.
    async fn next_frame(&mut self) -> Result<Frame, SessionError> {
        loop {
            if let Some((frame, used)) =
                wire::decode(self.version, &self.key, From::Device, &self.buffer)?
            {
                self.buffer.drain(..used);
                return Ok(frame);
            }
            let mut chunk = [0u8; 2048];
            let read = self
                .stream
                .read(&mut chunk)
                .await
                .map_err(|error| SessionError::Unreachable(error.kind().to_string()))?;
            if read == 0 {
                return Err(SessionError::Unreachable(
                    "the device closed the connection".into(),
                ));
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    /// The next thing the device sends. Cancel-safe.
    pub async fn receive(&mut self) -> Result<Incoming, SessionError> {
        let frame = self.next_frame().await?;
        Ok(read_payload(frame))
    }

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    /// Asks for every data point. The answer comes through [`Session::receive`].
    pub async fn query(&mut self) -> Result<(), SessionError> {
        match self.version {
            Version::V33 => {
                let body = json!({
                    "gwId": self.id, "devId": self.id, "uid": self.id,
                    "t": Self::now().to_string(),
                });
                self.send(cmd::DP_QUERY, body.to_string().as_bytes()).await
            }
            Version::V34 | Version::V35 => self.send(cmd::DP_QUERY_NEW, b"{}").await,
        }
    }

    /// Sets data points. The device acknowledges, then reports what it now is.
    pub async fn set(&mut self, dps: &Dps) -> Result<(), SessionError> {
        match self.version {
            Version::V33 => {
                let body = json!({
                    "devId": self.id, "uid": self.id,
                    "t": Self::now().to_string(), "dps": dps,
                });
                self.send(cmd::CONTROL, body.to_string().as_bytes()).await
            }
            Version::V34 | Version::V35 => {
                let body = json!({
                    "protocol": 5, "t": Self::now(), "data": { "dps": dps },
                });
                self.send(cmd::CONTROL_NEW, body.to_string().as_bytes())
                    .await
            }
        }
    }

    /// Keeps the connection open: a device drops one it hasn't heard from in about 30 seconds.
    pub async fn heartbeat(&mut self) -> Result<(), SessionError> {
        let body = match self.version {
            Version::V33 => json!({ "gwId": self.id, "devId": self.id }).to_string(),
            Version::V34 | Version::V35 => "{}".to_owned(),
        };
        self.send(cmd::HEART_BEAT, body.as_bytes()).await
    }
}

/// The data points in a payload: `{"dps":{…}}`, or `{"data":{"dps":{…}}}` from 3.4 and 3.5.
fn read_payload(frame: Frame) -> Incoming {
    let text = String::from_utf8_lossy(&frame.payload).trim().to_owned();
    let parsed: Option<Value> = serde_json::from_str(&text).ok();
    let dps = parsed.as_ref().and_then(|value| {
        value
            .get("dps")
            .or_else(|| value.get("data").and_then(|data| data.get("dps")))
            .and_then(Value::as_object)
            .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
    });
    Incoming {
        command: frame.command,
        retcode: frame.retcode,
        dps,
        text: (parsed.is_none() && !text.is_empty()).then_some(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_points_are_found_where_either_generation_puts_them() {
        for payload in [
            r#"{"devId":"x","dps":{"1":true,"19":42}}"#,
            r#"{"protocol":4,"t":1,"data":{"dps":{"1":true,"19":42}}}"#,
        ] {
            let incoming = read_payload(Frame {
                seq: 1,
                command: cmd::STATUS,
                retcode: None,
                payload: payload.as_bytes().to_vec(),
            });
            let dps = incoming.dps.expect("dps");
            assert_eq!(dps["1"], json!(true));
            assert_eq!(dps["19"], json!(42));
        }
    }

    #[test]
    fn a_complaint_is_kept_as_text() {
        let incoming = read_payload(Frame {
            seq: 1,
            command: cmd::DP_QUERY,
            retcode: Some(1),
            payload: b"data format error".to_vec(),
        });
        assert_eq!(incoming.dps, None);
        assert_eq!(incoming.text.as_deref(), Some("data format error"));
    }
}
