//! The connection to the Node.js half (`bridge/bridge.mjs`, which describes the frames).
//!
//! The extension listens on a free port of 127.0.0.1 and gives the port and a one-time token to
//! the script on its standard input. Another program on this machine that connects first is
//! refused, because it doesn't know the token.

use std::collections::BTreeMap;
use std::time::Duration;

use irori_cloud::Secret;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::h26x::{self, Codec};
use irori_protocol::live::MAX_FRAGMENT;

/// How long the script has to connect. Loading the library takes a few seconds on a Raspberry Pi.
const CONNECTING: Duration = Duration::from_secs(60);
/// Messages waiting for the loop. The script waits when it's full, and then drops video.
const QUEUE: usize = 256;
/// The largest frame accepted: one video frame, and a little around it.
const LARGEST_FRAME: usize = MAX_FRAGMENT + 1024;

const JSON_FRAME: u8 = 0;
const VIDEO_FRAME: u8 = 1;
const PICTURE_FRAME: u8 = 2;

/// What the script is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Prepares the account. Nothing is sent to Eufy yet.
    Start {
        email: String,
        #[serde(serialize_with = "exposed")]
        password: Secret,
        country: String,
        /// The device identity Eufy binds the session to: one for each installation.
        identity: String,
        /// Where the session and the push registration are kept.
        dir: String,
    },
    /// Signs in with the password.
    Login,
    /// Takes up the stored session.
    Resume,
    Code {
        code: String,
    },
    List,
    /// Reads these again: they were in the account, but did not answer.
    Read {
        serials: Vec<String>,
    },
    SetMode {
        id: u32,
        sn: String,
        mode: u8,
    },
    Picture {
        id: u32,
        sn: String,
    },
    Live {
        stream: u32,
        sn: String,
        limit_ms: u64,
    },
    Stop {
        stream: u32,
    },
}

fn exposed<S: serde::Serializer>(secret: &Secret, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(secret.expose())
}

/// What the script says.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Hello {
        token: String,
    },
    /// The account is prepared. `signed_in` when a stored session was found.
    Ready {
        signed_in: bool,
    },
    Login {
        #[serde(flatten)]
        result: Login,
    },
    /// The account's devices, all of them.
    Devices {
        devices: Vec<Listed>,
        /// The serial numbers of those that are in the account but could not be read.
        #[serde(default)]
        unread: Vec<String>,
        /// Eufy's cloud gave only a part of the list: one that is missing may still be there.
        #[serde(default)]
        partial: bool,
    },
    /// These still can't be read.
    Unread {
        serials: Vec<String>,
    },
    DevicesFailed {
        detail: String,
    },
    /// One that was added while running.
    Device {
        device: Listed,
    },
    Removed {
        sn: String,
    },
    Property {
        sn: String,
        name: String,
        value: serde_json::Value,
    },
    Event {
        sn: String,
        name: String,
        /// How long ago it happened, when Eufy says.
        age_ms: Option<f64>,
    },
    Availability {
        sn: String,
        available: bool,
    },
    /// Whether Eufy's push service, which carries the events, is connected.
    Events {
        connected: bool,
    },
    /// Eufy rejected the session. The script doesn't sign in again by itself.
    SignedOut,
    Reply {
        id: u32,
        error: Option<Failure>,
    },
    LiveEnd {
        stream: u32,
        error: Failure,
    },
    #[serde(skip)]
    Video(Video),
    #[serde(skip)]
    Picture {
        id: u32,
        jpeg: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Login {
    Ok,
    /// Eufy sent a verification code.
    Code {
        method: String,
    },
    Captcha,
    /// Eufy answered no: a wrong password, say.
    Refused {
        detail: String,
    },
    /// It did not finish.
    Unreachable {
        detail: String,
        /// Whether Eufy may have got it. Taken for yes when the script doesn't say.
        #[serde(default = "yes")]
        sent: bool,
    },
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Failure {
    pub code: String,
    /// The library's own words, without serial numbers or account details.
    #[serde(default)]
    pub detail: String,
}

/// A device as the account lists it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Listed {
    pub sn: String,
    pub name: Option<String>,
    pub model: String,
    #[serde(default)]
    pub category: String,
    pub station: Option<String>,
    /// Shared with the account as a guest, who can't change the guard mode.
    #[serde(default)]
    pub guest: bool,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The events it can send.
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub properties: BTreeMap<String, serde_json::Value>,
}

/// One frame of live video.
#[derive(Clone, PartialEq)]
pub struct Video {
    pub stream: u32,
    pub key: bool,
    /// `None` for one MP4 can't carry to a page here (AV1).
    pub codec: Option<Codec>,
    pub width: u16,
    pub height: u16,
    /// When it arrived, in milliseconds on the script's clock.
    pub at_ms: f64,
    /// One access unit, in Annex B.
    pub data: Vec<u8>,
}

impl std::fmt::Debug for Video {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Video(stream {}, key {}, {} bytes)",
            self.stream,
            self.key,
            self.data.len()
        )
    }
}

/// Both directions of a connection whose other end is known to be the script.
#[derive(Debug)]
pub struct Link {
    pub requests: mpsc::UnboundedSender<Request>,
    pub messages: mpsc::Receiver<Message>,
    tasks: [JoinHandle<()>; 2],
}

impl Drop for Link {
    fn drop(&mut self) {
        // The connection closes, and the script stops every stream when it does.
        for task in &self.tasks {
            task.abort();
        }
    }
}

#[cfg(test)]
impl Link {
    /// A link whose other end is the test.
    pub fn to_test() -> (
        Self,
        mpsc::UnboundedReceiver<Request>,
        mpsc::Sender<Message>,
    ) {
        let (requests, asked) = mpsc::unbounded_channel();
        let (say, messages) = mpsc::channel(QUEUE);
        let tasks = [tokio::spawn(async {}), tokio::spawn(async {})];
        (
            Self {
                requests,
                messages,
                tasks,
            },
            asked,
            say,
        )
    }
}

/// Waits for the script on `listener`.
pub async fn accept(listener: TcpListener, token: &str) -> Result<Link, String> {
    let connecting = async {
        loop {
            let (mut stream, _) = listener
                .accept()
                .await
                .map_err(|e| format!("could not listen for the Eufy library: {e}"))?;
            let hello = tokio::time::timeout(Duration::from_secs(5), read(&mut stream)).await;
            match hello {
                Ok(Ok(Some(Message::Hello { token: given }))) if given == token => {
                    let _ = stream.set_nodelay(true);
                    let (reader, writer) = stream.into_split();
                    return Ok(link(reader, writer));
                }
                _ => tracing::warn!("refused a connection that did not know the token"),
            }
        }
    };
    tokio::time::timeout(CONNECTING, connecting)
        .await
        .map_err(|_| {
            format!(
                "the Eufy library did not start within {} seconds",
                CONNECTING.as_secs()
            )
        })?
}

fn link(
    mut reader: impl AsyncRead + Send + Unpin + 'static,
    mut writer: impl AsyncWrite + Send + Unpin + 'static,
) -> Link {
    let (requests, mut outgoing) = mpsc::unbounded_channel::<Request>();
    let (incoming, messages) = mpsc::channel(QUEUE);
    let reading = tokio::spawn(async move {
        loop {
            match read(&mut reader).await {
                Ok(Some(message)) => {
                    if incoming.send(message).await.is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(why) => {
                    tracing::warn!("the connection to the Eufy library broke: {why}");
                    return;
                }
            }
        }
    });
    let writing = tokio::spawn(async move {
        while let Some(request) = outgoing.recv().await {
            let Ok(body) = serde_json::to_vec(&request) else {
                continue;
            };
            if write(&mut writer, JSON_FRAME, &body).await.is_err() {
                return;
            }
        }
    });
    Link {
        requests,
        messages,
        tasks: [reading, writing],
    }
}

async fn write(
    writer: &mut (impl AsyncWrite + Unpin),
    kind: u8,
    body: &[u8],
) -> std::io::Result<()> {
    let mut out = Vec::with_capacity(body.len() + 5);
    out.extend_from_slice(&(body.len() as u32 + 1).to_be_bytes());
    out.push(kind);
    out.extend_from_slice(body);
    writer.write_all(&out).await?;
    writer.flush().await
}

/// The next message, `None` once the connection has closed between two. A message this version
/// doesn't know is skipped.
async fn read(reader: &mut (impl AsyncRead + Unpin)) -> Result<Option<Message>, String> {
    loop {
        let mut head = [0u8; 5];
        match reader.read_exact(&mut head).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.to_string()),
        }
        let length = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if length == 0 || length > LARGEST_FRAME {
            return Err(format!("a frame of {length} bytes"));
        }
        let mut body = vec![0; length - 1];
        reader
            .read_exact(&mut body)
            .await
            .map_err(|e| e.to_string())?;
        let message = match head[4] {
            JSON_FRAME => match serde_json::from_slice(&body) {
                Ok(message) => Some(message),
                Err(e) => {
                    tracing::warn!("skipped a message from the Eufy library: {e}");
                    None
                }
            },
            VIDEO_FRAME => video(body),
            PICTURE_FRAME => body
                .split_first_chunk::<4>()
                .map(|(id, jpeg)| Message::Picture {
                    id: u32::from_be_bytes(*id),
                    jpeg: jpeg.to_vec(),
                }),
            _ => None,
        };
        if message.is_some() {
            return Ok(message);
        }
    }
}

/// The fields in front of a video frame's data.
const VIDEO_HEAD: usize = 17;

fn video(mut body: Vec<u8>) -> Option<Message> {
    let head: [u8; VIDEO_HEAD] = body.get(..VIDEO_HEAD)?.try_into().ok()?;
    body.drain(..VIDEO_HEAD);
    let codec = match head[4] >> 1 & 3 {
        0 => Some(Codec::H264),
        1 => Some(Codec::H265),
        _ => None,
    };
    Some(Message::Video(Video {
        stream: u32::from_be_bytes([head[0], head[1], head[2], head[3]]),
        // The library's own word counts only for a codec that isn't read here.
        key: codec.map_or(head[4] & 1 == 1, |codec| h26x::is_keyframe(codec, &body)),
        codec,
        width: u16::from_be_bytes([head[5], head[6]]),
        height: u16::from_be_bytes([head[7], head[8]]),
        at_ms: f64::from_be_bytes([
            head[9], head[10], head[11], head[12], head[13], head[14], head[15], head[16],
        ]),
        data: body,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    #[tokio::test]
    async fn only_the_script_with_the_token_gets_in() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let address = listener.local_addr().expect("bound");
        let accepting = tokio::spawn(async move { accept(listener, "right").await });
        let mut stranger = TcpStream::connect(address).await.expect("connects");
        write(&mut stranger, 0, br#"{"type":"hello","token":"wrong"}"#)
            .await
            .expect("written");
        let mut script = TcpStream::connect(address).await.expect("connects");
        write(&mut script, 0, br#"{"type":"hello","token":"right"}"#)
            .await
            .expect("written");
        write(&mut script, 0, br#"{"type":"from a later version"}"#)
            .await
            .expect("written");
        write(&mut script, 0, br#"{"type":"ready","signed_in":true}"#)
            .await
            .expect("written");
        let mut link = accepting.await.expect("runs").expect("connected");
        assert_eq!(
            link.messages.recv().await,
            Some(Message::Ready { signed_in: true })
        );
        // The stranger's connection is closed, with nothing said.
        let mut byte = [0];
        assert!(!matches!(stranger.read(&mut byte).await, Ok(1..)));
    }

    #[test]
    fn a_login_keeps_its_password_out_of_debug_text() {
        let request = Request::Start {
            email: "cam@example.com".into(),
            password: Secret::from("hunter2".to_owned()),
            country: "JP".into(),
            identity: "id".into(),
            dir: "/x".into(),
        };
        assert!(!format!("{request:?}").contains("hunter2"));
        let sent = serde_json::to_string(&request).expect("json");
        assert!(sent.contains("hunter2"), "the library needs it");
    }
}
