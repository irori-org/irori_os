//! A fake Tuya device on loopback, for the tests: it speaks 3.3, 3.4 or 3.5 with its own local
//! key, answers queries, takes commands, and pushes changes. Nothing here touches the network.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;

use crate::session::Dps;
use crate::wire::{self, From, Version, WireError, cmd};

pub const ID: &str = "bf00000000000000fake";
pub const KEY: [u8; 16] = *b"fake-local-key-1";

#[derive(Debug, Default)]
struct State {
    dps: Dps,
    /// Every set of data points a command asked for.
    writes: Vec<Dps>,
    connections: u32,
    /// Refuse commands with this return code.
    refuse: Option<u32>,
    /// Take commands without acknowledging them, and report only.
    silent_ack: bool,
    /// Close every connection right after answering its first query, as a device whose one
    /// connection another client keeps taking.
    hang_up: bool,
    /// Answer a frame it can't read with a complaint in its own version, as some firmware does,
    /// instead of hanging up.
    complain: bool,
    /// Answer 3.3 queries with the reading unencrypted, as an impostor without the key would.
    in_clear: bool,
    /// After answering a query properly, push one reading in clear text.
    push_in_clear: bool,
}

pub struct Fake {
    pub address: SocketAddr,
    state: Arc<Mutex<State>>,
    pushes: broadcast::Sender<Dps>,
    /// Closes every open connection when sent.
    drop_all: broadcast::Sender<()>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.handle.abort();
        let _ = self.drop_all.send(());
    }
}

pub fn dps(value: Value) -> Dps {
    value
        .as_object()
        .expect("an object")
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

impl Fake {
    pub async fn start(version: Version, key: [u8; 16], initial: Value) -> Fake {
        Self::start_at("127.0.0.1:0", version, key, initial).await
    }

    /// At a given address: `127.0.0.1:6668` stands in for a device for a scratch Irori.
    pub async fn start_at(at: &str, version: Version, key: [u8; 16], initial: Value) -> Fake {
        let listener = TcpListener::bind(at).await.expect("a port");
        let address = listener.local_addr().expect("an address");
        let state = Arc::new(Mutex::new(State {
            dps: dps(initial),
            ..State::default()
        }));
        let (pushes, _) = broadcast::channel(16);
        let (drop_all, _) = broadcast::channel(4);
        let handle = {
            let state = Arc::clone(&state);
            let pushes = pushes.clone();
            let drop_all = drop_all.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    state.lock().expect("state").connections += 1;
                    tokio::spawn(serve(
                        stream,
                        version,
                        key,
                        Arc::clone(&state),
                        pushes.subscribe(),
                        drop_all.subscribe(),
                    ));
                }
            })
        };
        Fake {
            address,
            state,
            pushes,
            drop_all,
            handle,
        }
    }

    /// The device changes on its own (someone walks in) and says so.
    pub fn change(&self, changed: Value) {
        let changed = dps(changed);
        self.state
            .lock()
            .expect("state")
            .dps
            .extend(changed.clone());
        let _ = self.pushes.send(changed);
    }

    pub fn writes(&self) -> Vec<Dps> {
        self.state.lock().expect("state").writes.clone()
    }

    pub fn dp(&self, dp: &str) -> Option<Value> {
        self.state.lock().expect("state").dps.get(dp).cloned()
    }

    pub fn connections(&self) -> u32 {
        self.state.lock().expect("state").connections
    }

    pub fn refuse_commands(&self, code: u32) {
        self.state.lock().expect("state").refuse = Some(code);
    }

    pub fn skip_acknowledgements(&self) {
        self.state.lock().expect("state").silent_ack = true;
    }

    pub fn complain_about_frames_it_cant_read(&self) {
        self.state.lock().expect("state").complain = true;
    }

    pub fn push_in_clear_after_answering(&self) {
        self.state.lock().expect("state").push_in_clear = true;
    }

    pub fn answer_in_clear(&self) {
        self.state.lock().expect("state").in_clear = true;
    }

    pub fn hang_up_after_answering(&self) {
        self.state.lock().expect("state").hang_up = true;
    }

    pub fn drop_connections(&self) {
        let _ = self.drop_all.send(());
    }
}

struct Conn {
    stream: TcpStream,
    version: Version,
    local_key: [u8; 16],
    key: [u8; 16],
    seq: u32,
}

impl Conn {
    async fn send(&mut self, command: u32, retcode: Option<u32>, payload: &[u8]) -> bool {
        self.seq += 1;
        let bytes = wire::encode(self.version, &self.key, self.seq, command, retcode, payload);
        self.stream.write_all(&bytes).await.is_ok()
    }

    /// A 3.3 frame whose body is a return code and `text` unencrypted.
    async fn send_clear(&mut self, command: u32, text: &[u8]) -> bool {
        self.seq += 1;
        let mut body = 0u32.to_be_bytes().to_vec();
        body.extend_from_slice(text);
        let mut out = wire::PREFIX_55AA.to_vec();
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&command.to_be_bytes());
        out.extend_from_slice(&u32::try_from(body.len() + 8).expect("small").to_be_bytes());
        out.extend_from_slice(&body);
        let crc = wire::crc32(&out);
        out.extend_from_slice(&crc.to_be_bytes());
        out.extend_from_slice(&wire::SUFFIX_55AA);
        self.stream.write_all(&out).await.is_ok()
    }

    fn dps_payload(&self, dps: &Dps) -> Vec<u8> {
        match self.version {
            Version::V33 => json!({ "devId": ID, "dps": dps }),
            _ => json!({ "protocol": 4, "t": 1, "data": { "dps": dps } }),
        }
        .to_string()
        .into_bytes()
    }
}

async fn serve(
    stream: TcpStream,
    version: Version,
    local_key: [u8; 16],
    state: Arc<Mutex<State>>,
    mut pushes: broadcast::Receiver<Dps>,
    mut drop_all: broadcast::Receiver<()>,
) {
    let mut conn = Conn {
        stream,
        version,
        local_key,
        key: local_key,
        seq: 0,
    };
    let mut buffer = Vec::new();
    let mut device_nonce = [0u8; 16];
    let mut app_nonce = [0u8; 16];
    let mut ready = !version.negotiates();
    loop {
        // Whole frames first.
        loop {
            let decoded = wire::decode(version, &conn.key, From::App, &buffer);
            let frame = match decoded {
                Ok(Some((frame, used))) => {
                    buffer.drain(..used);
                    frame
                }
                Ok(None) => break,
                Err(WireError::Key) => {
                    // Not our key: answer under ours, as a device does, and let the app see.
                    let _ = conn
                        .send(
                            if version.negotiates() {
                                cmd::SESS_KEY_NEG_RESP
                            } else {
                                cmd::DP_QUERY
                            },
                            Some(0),
                            &[0x5a; 48],
                        )
                        .await;
                    return;
                }
                // Another version's frame: a real device hangs up, or complains first.
                Err(WireError::Garbled(_)) => {
                    if state.lock().expect("state").complain {
                        let _ = conn
                            .send(cmd::DP_QUERY, Some(1), b"data format error")
                            .await;
                    }
                    return;
                }
            };
            match frame.command {
                cmd::SESS_KEY_NEG_START if version.negotiates() => {
                    if frame.payload.len() != 16 {
                        return;
                    }
                    app_nonce.copy_from_slice(&frame.payload);
                    device_nonce = wire::random_bytes();
                    let mut answer = device_nonce.to_vec();
                    answer.extend_from_slice(&wire::hmac(&conn.local_key, &app_nonce));
                    if !conn.send(cmd::SESS_KEY_NEG_RESP, Some(0), &answer).await {
                        return;
                    }
                }
                cmd::SESS_KEY_NEG_FINISH if version.negotiates() => {
                    if frame.payload != wire::hmac(&conn.local_key, &device_nonce) {
                        return;
                    }
                    conn.key =
                        wire::session_key(version, &conn.local_key, &app_nonce, &device_nonce);
                    ready = true;
                }
                _ if !ready => return,
                cmd::DP_QUERY | cmd::DP_QUERY_NEW => {
                    let expected = if version == Version::V33 {
                        cmd::DP_QUERY
                    } else {
                        cmd::DP_QUERY_NEW
                    };
                    if frame.command != expected {
                        let _ = conn
                            .send(frame.command, Some(1), b"data format error")
                            .await;
                        continue;
                    }
                    let (dps, hang_up, in_clear, push_in_clear) = {
                        let state = state.lock().expect("state");
                        (
                            state.dps.clone(),
                            state.hang_up,
                            state.in_clear,
                            state.push_in_clear,
                        )
                    };
                    let payload = conn.dps_payload(&dps);
                    if in_clear {
                        if !conn.send_clear(frame.command, &payload).await {
                            return;
                        }
                        continue;
                    }
                    if !conn.send(frame.command, Some(0), &payload).await || hang_up {
                        return;
                    }
                    if push_in_clear && !conn.send_clear(cmd::STATUS, &payload).await {
                        return;
                    }
                }
                cmd::CONTROL | cmd::CONTROL_NEW => {
                    let body: Value = serde_json::from_slice(&frame.payload).unwrap_or_default();
                    let asked = body
                        .get("dps")
                        .or_else(|| body.get("data").and_then(|d| d.get("dps")))
                        .and_then(Value::as_object)
                        .map(|m| {
                            m.iter()
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect::<Dps>()
                        })
                        .unwrap_or_default();
                    let (refuse, silent) = {
                        let mut state = state.lock().expect("state");
                        state.writes.push(asked.clone());
                        (state.refuse, state.silent_ack)
                    };
                    if let Some(code) = refuse {
                        let _ = conn.send(frame.command, Some(code), b"").await;
                        continue;
                    }
                    state.lock().expect("state").dps.extend(asked.clone());
                    if !silent && !conn.send(frame.command, Some(0), b"").await {
                        return;
                    }
                    let payload = conn.dps_payload(&asked);
                    if !conn.send(cmd::STATUS, Some(0), &payload).await {
                        return;
                    }
                }
                cmd::HEART_BEAT if !conn.send(cmd::HEART_BEAT, Some(0), b"").await => {
                    return;
                }
                _ => {}
            }
        }
        let mut chunk = [0u8; 2048];
        tokio::select! {
            read = conn.stream.read(&mut chunk) => match read {
                Ok(0) | Err(_) => return,
                Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            },
            push = pushes.recv(), if ready => {
                let Ok(changed) = push else { continue };
                let payload = conn.dps_payload(&changed);
                if !conn.send(cmd::STATUS, Some(0), &payload).await {
                    return;
                }
            }
            _ = drop_all.recv() => return,
        }
    }
}
