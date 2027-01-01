//! A stand-in for an ESPHome Bluetooth proxy with one River 3 near it, for tests: it answers what
//! the extension asks ESPHome, and behind that it is the station's side of the login and of the
//! packets.
//!
//! It shares this crate's codec, so it can't show that the codec is right. The tests of `wire.rs`,
//! `curve.rs` and `session.rs` hold that to published values.

use std::sync::{Arc, Mutex, PoisonError};

use md5::{Digest as _, Md5};
use serde_json::{Value, json};

use crate::curve::Pair;
use crate::key::KeyTable;
use crate::link::PROFILES;
use crate::wire::{
    APP, APP_SETTINGS, Cipher, Frame, FrameKind, Frames, MAIN, Packet, RADIO, float, whole,
};

pub const SERIAL: &str = "R651TEST00000001";
pub const USER: &str = "1234567890";
pub const PROXY: &str = "02:00:00:00:00:AA";
const ADDRESS: &str = "02:00:00:00:00:01";

#[derive(Debug, Default)]
pub struct State {
    /// The station is out of range.
    pub away: bool,
    /// Other stations the proxy hears.
    pub others: Vec<String>,
    /// How long the station takes to confirm a write.
    pub slow: std::time::Duration,
    /// ESPHome refuses every question.
    pub too_old: bool,
    /// Questions for notifications.
    pub polls: usize,
    /// The proxy says it can open connections.
    pub connects: bool,
    /// The station reports the changes it's asked for.
    pub confirms: bool,
    /// ESPHome doesn't answer when a connection is to be closed.
    pub never_closes: bool,
    /// What it answers a login with instead of checking it.
    pub refuses: Option<u8>,
    /// Every `ConfigWrite` it got.
    pub changes: Vec<Vec<u8>>,
    /// Packets that told it the time.
    pub clock: Vec<Packet>,
    pub asked: usize,
    pub connections: usize,
    pub disconnections: usize,
    open: Option<Open>,
}

#[derive(Debug, Default)]
struct Open {
    id: String,
    frames: Frames,
    pair: Option<([u8; 20], [u8; 16])>,
    cipher: Option<Cipher>,
    logged_in: bool,
    sent: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct Fake(Arc<Mutex<State>>);

/// The first update: everything Irori shows, and some it doesn't.
fn everything() -> Vec<u8> {
    [
        whole(1, 0),
        float(3, 120.4),
        float(4, 45.0),
        float(54, 120.4),
        float(262, 73.4),
        float(361, 0.0),
        float(368, -45.0),
        whole(202, 1),
        whole(209, 100),
        whole(270, 90),
        whole(271, 10),
        whole(367, 2),
        whole(458, 305),
    ]
    .concat()
}

impl Fake {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(State {
            connects: true,
            confirms: true,
            ..State::default()
        })))
    }

    pub fn with<T>(&self, look: impl FnOnce(&mut State) -> T) -> T {
        look(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The station goes away.
    pub fn drop_connection(&self) {
        self.with(|state| state.open = None);
    }

    /// The station sends an update.
    pub fn update(&self, message: Vec<u8>) {
        self.with(|state| {
            if let Some(open) = &mut state.open {
                open.report(message);
            }
        });
    }

    /// Answers a question for ESPHome.
    pub async fn answer(&self, method: &str, params: &Value) -> Result<Value, String> {
        if self.with(|state| state.too_old) {
            return Err("`esphome` does not accept requests from `ecoflow`".to_owned());
        }
        if method == "bluetooth.write" {
            tokio::time::sleep(self.with(|state| state.slow)).await;
        }
        if method == "bluetooth.notifications" {
            self.with(|state| state.polls += 1);
            let wait = std::time::Duration::from_millis(params["wait_ms"].as_u64().unwrap_or(0));
            let until = tokio::time::Instant::now() + wait;
            while self.with(|state| state.nothing_after(params))
                && tokio::time::Instant::now() < until
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        if method == "bluetooth.disconnect" && self.with(|state| state.never_closes) {
            std::future::pending::<()>().await;
        }
        self.with(|state| {
            state.asked += 1;
            state.answer(method, params)
        })
    }
}

impl State {
    fn nothing_after(&self, params: &Value) -> bool {
        let since = params["since"].as_u64().unwrap_or(0) as usize;
        self.open
            .as_ref()
            .is_some_and(|open| open.sent.len() <= since)
    }

    fn answer(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        let [profile, _] = PROFILES;
        match method {
            "bluetooth.adverts" => {
                let advert = |serial: &str| {
                    let mut data = vec![0x13];
                    data.extend(serial.as_bytes());
                    data.extend([0x80, 0, 0, 0, 0, 0x38]);
                    json!({
                        "address": ADDRESS, "proxy": PROXY, "rssi": -60, "age_ms": 0,
                        "manufacturer": { "46517": hex(&data) }, "service": {},
                    })
                };
                // Connected to, a station stops advertising.
                let own = (self.open.is_none() && !self.away).then(|| advert(SERIAL));
                let others = self.others.iter().map(|serial| advert(serial));
                let adverts: Vec<Value> = own.into_iter().chain(others).collect();
                let proxy = json!({
                    "device": PROXY, "name": "Hall proxy", "host": "hall-proxy.local",
                    "online": true, "connects": self.connects,
                });
                return Ok(
                    json!({ "run": 1, "cursor": 1, "proxies": [proxy], "adverts": adverts }),
                );
            }
            "bluetooth.connect" => {
                assert_eq!(params["address"], ADDRESS);
                self.connections += 1;
                let id = format!("{PROXY}/1/{}", self.connections);
                self.open = Some(Open {
                    id: id.clone(),
                    ..Open::default()
                });
                return Ok(json!({
                    "connection": id, "proxy": PROXY, "address": ADDRESS, "mtu": 247,
                    "characteristics": [
                        { "uuid": profile.write, "handle": 1, "properties": 8 },
                        { "uuid": profile.notify, "handle": 2, "properties": 16 },
                    ],
                }));
            }
            _ => {}
        }
        if method == "bluetooth.disconnect" && params["address"] == ADDRESS {
            assert_eq!(params["proxy"], PROXY);
            self.disconnections += 1;
            self.open = None;
            return Ok(json!({}));
        }
        let closed = "the Bluetooth connection is closed";
        let open = self
            .open
            .as_mut()
            .filter(|open| params["connection"] == open.id)
            .ok_or(closed)?;
        match method {
            "bluetooth.notifications" => {
                assert_eq!(params["characteristic"], profile.notify);
                let since = params["since"].as_u64().unwrap_or(0) as usize;
                let values: Vec<String> = open.sent.iter().skip(since).map(|v| hex(v)).collect();
                Ok(json!({ "cursor": open.sent.len(), "values": values }))
            }
            "bluetooth.write" => {
                assert_eq!(params["characteristic"], profile.write);
                let text = params["data"].as_str().expect("text");
                let data: Vec<u8> = (0..text.len())
                    .step_by(2)
                    .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
                    .collect();
                for frame in open.frames.push(&data) {
                    match frame.kind {
                        FrameKind::Login => open.exchange(&frame.payload),
                        FrameKind::Packet => {
                            let cipher = open.cipher.clone().expect("a key");
                            // With another key table, it can't read what it gets.
                            let Some(packet) = Packet::decode(&cipher.decrypt(&frame.payload))
                            else {
                                continue;
                            };
                            if packet.to == RADIO && packet.set == 0x35 {
                                open.log_in(&packet, self.refuses);
                            } else if open.logged_in && packet.is(APP_SETTINGS, 0xFE, 0x11) {
                                self.changes.push(packet.payload.clone());
                                if self.confirms {
                                    open.report(reported(&packet.payload));
                                }
                            } else if open.logged_in && packet.is(APP, 0x01, packet.id) {
                                self.clock.push(packet);
                            }
                        }
                    }
                }
                Ok(json!({}))
            }
            "bluetooth.disconnect" => {
                self.disconnections += 1;
                self.open = None;
                Ok(json!({}))
            }
            other => Err(format!("ESPHome does not support `{other}`")),
        }
    }
}

/// How the station reports a change, by the field it was asked with.
fn reported(change: &[u8]) -> Vec<u8> {
    let (field, value) = crate::wire::fields(change)[0];
    let crate::wire::Value::Whole(value) = value else {
        panic!("a whole number");
    };
    let value = u32::try_from(value).expect("small");
    match field {
        33 => whole(270, value),
        34 => whole(271, value),
        54 => whole(209, value),
        76 => whole(367, value * 2),
        other => panic!("field {other} is not one Irori sets"),
    }
}

impl Open {
    /// Sends in pieces, as Bluetooth does.
    fn send(&mut self, frame: &[u8]) {
        self.sent.extend(frame.chunks(20).map(<[u8]>::to_vec));
    }

    fn seal(&mut self, packet: &[u8]) {
        let cipher = self.cipher.clone().expect("a key");
        let frame = Frame::encode(FrameKind::Packet, &cipher.encrypt(packet));
        self.send(&frame);
    }

    fn report(&mut self, message: Vec<u8>) {
        self.seal(&Packet::new(MAIN, APP_SETTINGS, 0xFE, 0x15, message).protobuf());
    }

    fn exchange(&mut self, step: &[u8]) {
        match step[0] {
            0x01 => {
                let theirs = step[2..].first_chunk().expect("a public key");
                let pair = Pair::new([0x42; 20]).expect("a pair");
                let shared = pair.shared(theirs).expect("on the curve");
                self.pair = Some((shared, Md5::digest(shared).into()));
                let mut answer = vec![0x01, 0x00, 0x00];
                answer.extend(pair.public);
                self.send(&Frame::encode(FrameKind::Login, &answer));
            }
            0x02 => {
                let (shared, iv) = self.pair.expect("a shared secret");
                let (random, seed) = ([0x37; 16], [0x21, 0x05]);
                let mut plain = random.to_vec();
                plain.extend(seed);
                let first = *shared.first_chunk().expect("long enough");
                let mut answer = vec![0x02];
                answer.extend(Cipher::new(first, iv).encrypt(&plain));
                self.send(&Frame::encode(FrameKind::Login, &answer));
                let key = KeyTable::ECOFLOW
                    .session_key(seed, random)
                    .expect("in the table");
                self.cipher = Some(Cipher::new(key, iv));
            }
            other => panic!("login step {other}"),
        }
    }

    fn log_in(&mut self, packet: &Packet, refuses: Option<u8>) {
        let answer = match packet.id {
            0x89 => vec![0],
            0x86 => {
                let digest = Md5::digest(format!("{USER}{SERIAL}"));
                let proof: String = digest.iter().map(|b| format!("{b:02X}")).collect();
                let code = refuses.unwrap_or(if packet.payload == proof.as_bytes() {
                    0
                } else {
                    6
                });
                self.logged_in = code == 0;
                vec![code]
            }
            other => panic!("login packet {other}"),
        };
        self.seal(&Packet::new(RADIO, APP, 0x35, packet.id, answer).plain());
        if self.logged_in {
            // It asks for the time, and sends everything.
            self.seal(&Packet::new(RADIO, APP, 0x01, 0x52, Vec::new()).plain());
            self.report(everything());
        }
    }
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}
