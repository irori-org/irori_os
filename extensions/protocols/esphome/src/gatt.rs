//! Bluetooth connections through a proxy (`docs/specs/protocols.md` §5.7): another extension asks
//! to connect to a device, write to it, read from it and hear its notifications, and the board
//! does it over the native API.
//!
//! [`Gatt`] belongs to the task of one board. It does no input or output of its own: it takes the
//! questions of the askers and the messages of the board, answers the questions, and returns the
//! messages to send. The task never waits for a device, so the board's states, adverts and
//! commands go on while a connection opens.
//!
//! A connection belongs to the extension that opened it. One that its owner leaves alone for
//! [`LEASE`] is closed, so an extension that stopped doesn't keep one of the board's few slots.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use esphome_client::types::{
    BluetoothDeviceConnectionResponse, BluetoothDeviceRequest, BluetoothDeviceRequestType,
    BluetoothGattCharacteristic, BluetoothGattGetServicesRequest, BluetoothGattNotifyRequest,
    BluetoothGattReadRequest, BluetoothGattWriteDescriptorRequest, BluetoothGattWriteRequest,
    EspHomeMessage,
};
use irori_protocol::IncomingAsk;
use irori_protocol::types::UniqueId;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::bluetooth::{address, bytes, hex, mac, short_uuid};

pub const CONNECT: &str = "bluetooth.connect";
pub const WRITE: &str = "bluetooth.write";
pub const READ: &str = "bluetooth.read";
pub const NOTIFICATIONS: &str = "bluetooth.notifications";
pub const DISCONNECT: &str = "bluetooth.disconnect";

/// Proxy features needed to connect: active connections, and leaving the services and the
/// subscription descriptors to the client (every version since ESPHome 2022.12).
const ACTIVE_CONNECTIONS: u32 = 1 << 1;
const REMOTE_CACHING: u32 = 1 << 2;

/// The descriptor that switches a characteristic's notifications on.
const CCCD: &str = "00002902-0000-1000-8000-00805f9b34fb";
/// Characteristic properties, as Bluetooth numbers them.
const NOTIFY: u32 = 0x10;
const INDICATE: u32 = 0x20;

/// From the question to a usable connection. The core stops waiting after 20 seconds.
const CONNECT_WITHIN: Duration = Duration::from_secs(17);
/// One write, read or subscription, from when it's sent to the board.
const OPERATION_WITHIN: Duration = Duration::from_secs(10);
/// How long one waits for its turn. With [`OPERATION_WITHIN`] it stays under the 20 seconds the core
/// waits, so nothing is sent to a device after its asker was told that it failed.
const SENT_WITHIN: Duration = Duration::from_secs(8);
/// The board's confirmation that a connection is closed.
const CLOSE_WITHIN: Duration = Duration::from_secs(5);
/// A connection nobody asks about is closed after this.
const LEASE: Duration = Duration::from_secs(60);
/// The longest one question waits for notifications.
const MAX_WAIT: Duration = Duration::from_secs(10);
/// The longest value a Bluetooth characteristic holds.
const MAX_VALUE: usize = 512;
/// Notifications kept for an asker that hasn't fetched them. Past this the connection is closed:
/// one that is missing would corrupt what the asker reads from the rest.
const MAX_KEPT: usize = 512;
/// Operations waiting for one connection.
const MAX_QUEUED: usize = 16;

/// Whether a board with these proxy features can connect to devices.
pub fn connects(features: u32) -> bool {
    features & (ACTIVE_CONNECTIONS | REMOTE_CACHING) == ACTIVE_CONNECTIONS | REMOTE_CACHING
}

/// A question for the board's task.
#[derive(Debug)]
pub enum Job {
    /// Open a connection, to be called `id`.
    Connect {
        id: String,
        address: u64,
        address_type: u32,
        ask: IncomingAsk,
    },
    /// Anything about a connection already open.
    Use(IncomingAsk),
}

impl Job {
    /// Answers that it can't be done.
    pub fn refuse(self, why: &str) {
        match self {
            Job::Connect { ask, .. } | Job::Use(ask) => ask.reply(Err(why.to_owned())),
        }
    }
}

/// The params of `bluetooth.connect`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connect {
    pub address: String,
    #[serde(default)]
    pub proxy: Option<String>,
}

/// The name of a connection. It starts with the proxy, so a question finds its board with no list
/// of connections to keep; `run` and `number` make sure a name is never used twice.
pub fn connection_id(proxy: &UniqueId, run: u64, number: u64) -> String {
    format!("{proxy}/{run}/{number}")
}

/// The proxy of the connection a question is about. One that names no connection, to end one that
/// is still being opened, names the proxy itself.
pub fn proxy_of(params: &Value) -> Result<&str, String> {
    if params.get("connection").is_none()
        && let Some(proxy) = params.get("proxy").and_then(Value::as_str)
    {
        return Ok(proxy);
    }
    params
        .get("connection")
        .and_then(Value::as_str)
        .ok_or("`connection` is required")?
        .split_once('/')
        .map(|(proxy, _)| proxy)
        .ok_or_else(|| "`connection` is not a connection of ESPHome".to_owned())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteAsked {
    connection: String,
    characteristic: String,
    data: String,
    #[serde(default = "yes")]
    response: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadAsked {
    connection: String,
    characteristic: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationsAsked {
    connection: String,
    characteristic: String,
    #[serde(default)]
    since: u64,
    #[serde(default)]
    wait_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DisconnectAsked {
    #[serde(default)]
    connection: Option<String>,
    /// In place of `connection`: the device, and the proxy ([`proxy_of`]).
    #[serde(default)]
    address: Option<String>,
    #[serde(default, rename = "proxy")]
    _proxy: Option<String>,
}

fn params<T: serde::de::DeserializeOwned>(ask: &IncomingAsk) -> Result<T, String> {
    serde_json::from_value(ask.params.clone())
        .map_err(|e| format!("invalid `{}` parameters: {e}", ask.method))
}

/// The connections of one board, by the address of the device.
#[derive(Debug, Default)]
pub struct Gatt {
    /// Whether the board can connect to devices ([`connects`]).
    able: bool,
    links: BTreeMap<u64, Link>,
}

#[derive(Debug)]
struct Link {
    id: String,
    /// The extension it belongs to.
    owner: String,
    phase: Phase,
    mtu: u32,
    characteristics: Vec<Characteristic>,
    /// What's asked of the device, one at a time: the first is with the board now.
    operations: VecDeque<Operation>,
    inboxes: BTreeMap<u32, Inbox>,
    /// When its owner last asked about it.
    used: Instant,
}

#[derive(Debug)]
enum Phase {
    /// Waiting for the device to accept, and then for the list of what it has.
    Opening {
        ask: IncomingAsk,
        until: Instant,
    },
    Open,
    /// The board was told to disconnect. The address stays taken until it says it did, so its
    /// answer isn't mistaken for news of a newer connection.
    Closing {
        ask: Option<IncomingAsk>,
        until: Instant,
    },
}

#[derive(Debug, Clone)]
struct Characteristic {
    uuid: String,
    handle: u32,
    properties: u32,
    cccd: Option<u32>,
}

#[derive(Debug)]
struct Operation {
    kind: Kind,
    /// To be sent by then, and once it's sent, to be answered by then.
    until: Instant,
    ask: Option<IncomingAsk>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Write {
        handle: u32,
        data: Vec<u8>,
        /// Without one, its asker is answered once it's sent.
        response: bool,
    },
    Read {
        handle: u32,
    },
    /// Tell the board to pass on a characteristic's notifications.
    Listen {
        handle: u32,
    },
    /// Then tell the device to send them.
    SwitchOn {
        handle: u32,
        cccd: u32,
        value: [u8; 2],
    },
}

impl Kind {
    /// The handle the board answers with.
    fn handle(&self) -> u32 {
        match self {
            Kind::Write { handle, .. } | Kind::Read { handle } | Kind::Listen { handle } => *handle,
            Kind::SwitchOn { cccd, .. } => *cccd,
        }
    }

    fn message(&self, address: u64) -> EspHomeMessage {
        match self {
            Kind::Write {
                handle,
                data,
                response,
            } => BluetoothGattWriteRequest {
                address,
                handle: *handle,
                response: *response,
                data: data.clone(),
            }
            .into(),
            Kind::Read { handle } => BluetoothGattReadRequest {
                address,
                handle: *handle,
            }
            .into(),
            Kind::Listen { handle } => BluetoothGattNotifyRequest {
                address,
                handle: *handle,
                enable: true,
            }
            .into(),
            Kind::SwitchOn { cccd, value, .. } => BluetoothGattWriteDescriptorRequest {
                address,
                handle: *cccd,
                data: value.to_vec(),
            }
            .into(),
        }
    }
}

/// What a characteristic sent and its asker hasn't confirmed yet.
#[derive(Debug, Default)]
struct Inbox {
    /// The device was told to send, and agreed.
    on: bool,
    /// Counts every notification of this characteristic, from 1.
    seq: u64,
    kept: VecDeque<(u64, Vec<u8>)>,
    waiting: Option<Waiting>,
}

#[derive(Debug)]
struct Waiting {
    ask: IncomingAsk,
    /// `None` for the question that subscribes: answered when the device agrees.
    until: Option<Instant>,
}

impl Inbox {
    fn answer(&self) -> Value {
        json!({
            "cursor": self.seq,
            "values": self.kept.iter().map(|(_, value)| hex(value)).collect::<Vec<_>>(),
        })
    }

    fn reply(&mut self) {
        let answer = self.answer();
        if let Some(waiting) = self.waiting.take() {
            waiting.ask.reply(Ok(answer));
        }
    }
}

impl Gatt {
    /// For a board with these proxy features.
    pub fn new(features: u32) -> Self {
        Self {
            able: connects(features),
            links: BTreeMap::new(),
        }
    }

    /// Takes a question. Returns what to send to the board.
    pub fn take(&mut self, job: Job, now: Instant) -> Vec<EspHomeMessage> {
        match job {
            Job::Connect {
                id,
                address,
                address_type,
                ask,
            } => self.connect(id, address, address_type, ask, now),
            Job::Use(ask) => match ask.method.as_str() {
                WRITE => self.write(ask, now),
                READ => self.read(ask, now),
                NOTIFICATIONS => self.notifications(ask, now),
                DISCONNECT => self.disconnect(ask, now),
                other => {
                    let why = format!("ESPHome does not support `{other}`");
                    ask.reply(Err(why));
                    Vec::new()
                }
            },
        }
    }

    fn connect(
        &mut self,
        id: String,
        address: u64,
        address_type: u32,
        ask: IncomingAsk,
        now: Instant,
    ) -> Vec<EspHomeMessage> {
        if !self.able {
            ask.reply(Err(
                "this Bluetooth proxy does not allow connections; set `active: true` in its \
                 `bluetooth_proxy:` configuration"
                    .to_owned(),
            ));
            return Vec::new();
        }
        if let Some(link) = self.links.get(&address) {
            let why = match link.phase {
                Phase::Closing { .. } => "the previous connection is still closing".to_owned(),
                _ if link.owner == ask.from => "already connected to this device".to_owned(),
                _ => format!("`{}` is connected to this device", link.owner),
            };
            ask.reply(Err(why));
            return Vec::new();
        }
        self.links.insert(
            address,
            Link {
                id,
                owner: ask.from.clone(),
                phase: Phase::Opening {
                    ask,
                    until: now + CONNECT_WITHIN,
                },
                mtu: 0,
                characteristics: Vec::new(),
                operations: VecDeque::new(),
                inboxes: BTreeMap::new(),
                used: now,
            },
        );
        vec![
            BluetoothDeviceRequest {
                address,
                request_type: BluetoothDeviceRequestType::ConnectV3WithoutCache.into(),
                has_address_type: true,
                address_type,
            }
            .into(),
        ]
    }

    /// The open connection `id`, if it is the asker's.
    fn open(&mut self, id: &str, asker: &str, now: Instant) -> Result<(u64, &mut Link), String> {
        let link = self
            .links
            .iter_mut()
            .find(|(_, link)| link.id == id && link.owner == asker)
            .filter(|(_, link)| matches!(link.phase, Phase::Open));
        let (address, link) = link.ok_or("the Bluetooth connection is closed")?;
        link.used = now;
        Ok((*address, link))
    }

    fn write(&mut self, ask: IncomingAsk, now: Instant) -> Vec<EspHomeMessage> {
        let begun = (|| {
            let asked: WriteAsked = params(&ask)?;
            let data = bytes(&asked.data).ok_or("`data` must be hexadecimal")?;
            if data.is_empty() || data.len() > MAX_VALUE {
                return Err(format!("`data` must be 1 to {MAX_VALUE} bytes"));
            }
            let (address, link) = self.open(&asked.connection, &ask.from, now)?;
            let handle = link.characteristic(&asked.characteristic)?.handle;
            link.has_room()?;
            Ok((address, handle, data, asked.response))
        })();
        match begun {
            Err(why) => {
                ask.reply(Err(why));
                Vec::new()
            }
            Ok((address, handle, data, response)) => {
                let write = Kind::Write {
                    handle,
                    data,
                    response,
                };
                self.queue(address, vec![write], Some(ask), now)
            }
        }
    }

    fn read(&mut self, ask: IncomingAsk, now: Instant) -> Vec<EspHomeMessage> {
        let begun = (|| {
            let asked: ReadAsked = params(&ask)?;
            let (address, link) = self.open(&asked.connection, &ask.from, now)?;
            let handle = link.characteristic(&asked.characteristic)?.handle;
            link.has_room()?;
            Ok((address, handle))
        })();
        match begun {
            Err(why) => {
                ask.reply(Err(why));
                Vec::new()
            }
            Ok((address, handle)) => {
                self.queue(address, vec![Kind::Read { handle }], Some(ask), now)
            }
        }
    }

    fn notifications(&mut self, ask: IncomingAsk, now: Instant) -> Vec<EspHomeMessage> {
        let begun = (|| {
            let asked: NotificationsAsked = params(&ask)?;
            let (address, link) = self.open(&asked.connection, &ask.from, now)?;
            let characteristic = link.characteristic(&asked.characteristic)?.clone();
            let value = match characteristic.properties {
                has if has & NOTIFY != 0 => [1, 0],
                has if has & INDICATE != 0 => [2, 0],
                _ => return Err("this characteristic does not send notifications".to_owned()),
            };
            if !link.inboxes.contains_key(&characteristic.handle) {
                let cccd = characteristic
                    .cccd
                    .ok_or("this characteristic has no descriptor to switch notifications on")?;
                link.has_room()?;
                return Ok((address, asked, characteristic.handle, Some((cccd, value))));
            }
            Ok((address, asked, characteristic.handle, None))
        })();
        let (address, asked, handle, subscribe) = match begun {
            Ok(begun) => begun,
            Err(why) => {
                ask.reply(Err(why));
                return Vec::new();
            }
        };
        let Some(link) = self.links.get_mut(&address) else {
            return Vec::new();
        };
        let inbox = link.inboxes.entry(handle).or_default();
        // One question at a time. A second one means the asker gave up on the first.
        if let Some(earlier) = inbox.waiting.take() {
            earlier.ask.reply(Err("replaced by a later request".into()));
        }
        // The asker has everything up to its cursor. Only then is it dropped here, so an answer
        // that got lost on the way is given again.
        inbox.kept.retain(|(seq, _)| *seq > asked.since);
        let wait = Duration::from_millis(asked.wait_ms).min(MAX_WAIT);
        inbox.waiting = Some(Waiting {
            ask,
            until: inbox.on.then(|| now + wait),
        });
        if inbox.on && (!inbox.kept.is_empty() || wait.is_zero()) {
            inbox.reply();
        }
        match subscribe {
            None => Vec::new(),
            Some((cccd, value)) => self.queue(
                address,
                vec![
                    Kind::Listen { handle },
                    Kind::SwitchOn {
                        handle,
                        cccd,
                        value,
                    },
                ],
                None,
                now,
            ),
        }
    }

    fn disconnect(&mut self, ask: IncomingAsk, now: Instant) -> Vec<EspHomeMessage> {
        let begun = params::<DisconnectAsked>(&ask).and_then(|asked| {
            match (asked.connection, asked.address) {
                (Some(id), None) => Ok(self.open(&id, &ask.from, now).map(|(at, _)| at)),
                (None, Some(at)) => {
                    let at =
                        address(&at).ok_or("`address` must be written as AA:BB:CC:DD:EE:FF")?;
                    let link = self.links.get(&at).filter(|link| {
                        link.owner == ask.from && !matches!(link.phase, Phase::Closing { .. })
                    });
                    Ok(link.map(|_| at).ok_or("there is no connection".to_owned()))
                }
                _ => Err("either `connection`, or `address` and `proxy`, is required".to_owned()),
            }
        });
        match begun {
            Err(why) => {
                ask.reply(Err(why));
                Vec::new()
            }
            // Closed already, which is what was asked for.
            Ok(Err(_)) => {
                ask.reply(Ok(json!({})));
                Vec::new()
            }
            Ok(Ok(address)) => self.close(address, "the connection was closed", Some(ask), now),
        }
    }

    /// Queues operations, the last of which answers `ask`. Returns what to send when nothing else
    /// is with the board.
    fn queue(
        &mut self,
        address: u64,
        kinds: Vec<Kind>,
        mut ask: Option<IncomingAsk>,
        now: Instant,
    ) -> Vec<EspHomeMessage> {
        let Some(link) = self.links.get_mut(&address) else {
            return Vec::new();
        };
        let idle = link.operations.is_empty();
        let last = kinds.len().saturating_sub(1);
        for (at, kind) in kinds.into_iter().enumerate() {
            link.operations.push_back(Operation {
                kind,
                until: now + SENT_WITHIN,
                ask: if at == last { ask.take() } else { None },
            });
        }
        if idle {
            link.next_message(address, now).into_iter().collect()
        } else {
            Vec::new()
        }
    }

    /// Takes a message of the board. Returns what to send back, or the message when it isn't
    /// about a connection.
    pub fn hear(
        &mut self,
        message: EspHomeMessage,
        now: Instant,
    ) -> Result<Vec<EspHomeMessage>, Box<EspHomeMessage>> {
        Ok(match message {
            EspHomeMessage::BluetoothDeviceConnectionResponse(said) => self.connection(said, now),
            EspHomeMessage::BluetoothGattGetServicesResponse(said) => {
                if let Some(link) = self.links.get_mut(&said.address) {
                    link.characteristics.extend(
                        said.services
                            .into_iter()
                            .flat_map(|service| service.characteristics)
                            .map(Characteristic::from),
                    );
                }
                Vec::new()
            }
            EspHomeMessage::BluetoothGattGetServicesDoneResponse(said) => {
                self.opened(said.address, now);
                Vec::new()
            }
            EspHomeMessage::BluetoothGattReadResponse(said) => {
                self.done(said.address, said.handle, Ok(Some(said.data)), now)
            }
            EspHomeMessage::BluetoothGattWriteResponse(said) => {
                self.done(said.address, said.handle, Ok(None), now)
            }
            EspHomeMessage::BluetoothGattNotifyResponse(said) => {
                self.done(said.address, said.handle, Ok(None), now)
            }
            EspHomeMessage::BluetoothGattErrorResponse(said) => {
                let opening = self
                    .links
                    .get(&said.address)
                    .is_some_and(|link| matches!(link.phase, Phase::Opening { .. }));
                if opening {
                    let why = format!(
                        "the services of the device could not be read (Bluetooth error {})",
                        said.error
                    );
                    self.close(said.address, &why, None, now)
                } else {
                    self.done(said.address, said.handle, Err(said.error), now)
                }
            }
            EspHomeMessage::BluetoothGattNotifyDataResponse(said) => {
                self.notified(said.address, said.handle, said.data, now)
            }
            other => return Err(Box::new(other)),
        })
    }

    fn connection(
        &mut self,
        said: BluetoothDeviceConnectionResponse,
        now: Instant,
    ) -> Vec<EspHomeMessage> {
        let Some(link) = self.links.get_mut(&said.address) else {
            return Vec::new();
        };
        if said.connected {
            return match link.phase {
                Phase::Opening { .. } => {
                    link.mtu = said.mtu;
                    link.used = now;
                    vec![
                        BluetoothGattGetServicesRequest {
                            address: said.address,
                        }
                        .into(),
                    ]
                }
                _ => Vec::new(),
            };
        }
        let why = match (&link.phase, said.error) {
            (Phase::Opening { .. }, 0) => "the device did not accept the connection".to_owned(),
            (Phase::Opening { .. }, error) => {
                format!("cannot connect to the device (Bluetooth error {error})")
            }
            (_, 0) => "the device closed the connection".to_owned(),
            (_, error) => format!("the connection was lost (Bluetooth error {error})"),
        };
        if let Some(link) = self.links.remove(&said.address) {
            link.end(&why);
        }
        Vec::new()
    }

    /// The list of what the device has is complete: the connection can be used.
    fn opened(&mut self, address: u64, now: Instant) {
        let Some(link) = self.links.get_mut(&address) else {
            return;
        };
        if !matches!(link.phase, Phase::Opening { .. }) {
            return;
        }
        let answer = json!({
            "connection": link.id,
            "proxy": link.id.split('/').next(),
            "address": mac(address),
            "mtu": link.mtu,
            "characteristics": link.characteristics.iter().map(|has| json!({
                "uuid": has.uuid,
                "handle": has.handle,
                "properties": has.properties,
            })).collect::<Vec<_>>(),
        });
        link.used = now;
        if let Phase::Opening { ask, .. } = std::mem::replace(&mut link.phase, Phase::Open) {
            ask.reply(Ok(answer));
        }
    }

    /// The board finished the operation it had, if this is about that one.
    fn done(
        &mut self,
        address: u64,
        handle: u32,
        result: Result<Option<Vec<u8>>, i32>,
        now: Instant,
    ) -> Vec<EspHomeMessage> {
        let Some(link) = self.links.get_mut(&address) else {
            return Vec::new();
        };
        if link
            .operations
            .front()
            .is_none_or(|with| with.kind.handle() != handle)
        {
            return Vec::new();
        }
        let Some(operation) = link.operations.pop_front() else {
            return Vec::new();
        };
        let failed =
            |error: i32| format!("the device refused the request (Bluetooth error {error})");
        match (&operation.kind, &result) {
            (Kind::Listen { handle } | Kind::SwitchOn { handle, .. }, Err(error)) => {
                // Not subscribed: a later question tries again from the start.
                if matches!(operation.kind, Kind::Listen { .. }) {
                    link.operations.pop_front();
                }
                if let Some(waiting) = link.inboxes.remove(handle).and_then(|had| had.waiting) {
                    waiting.ask.reply(Err(failed(*error)));
                }
            }
            (Kind::SwitchOn { handle, .. }, Ok(_)) => {
                if let Some(inbox) = link.inboxes.get_mut(handle) {
                    inbox.on = true;
                    inbox.reply();
                }
            }
            _ => {}
        }
        if let Some(ask) = operation.ask {
            ask.reply(match result {
                Ok(Some(data)) => Ok(json!({ "data": hex(&data) })),
                Ok(None) => Ok(json!({})),
                Err(error) => Err(failed(error)),
            });
        }
        link.next_message(address, now).into_iter().collect()
    }

    fn notified(
        &mut self,
        address: u64,
        handle: u32,
        data: Vec<u8>,
        now: Instant,
    ) -> Vec<EspHomeMessage> {
        let Some(inbox) = self
            .links
            .get_mut(&address)
            .and_then(|link| link.inboxes.get_mut(&handle))
        else {
            return Vec::new();
        };
        inbox.seq += 1;
        inbox.kept.push_back((inbox.seq, data));
        if inbox.kept.len() > MAX_KEPT {
            return self.close(
                address,
                "the notifications were not fetched in time",
                None,
                now,
            );
        }
        if inbox.on {
            inbox.reply();
        }
        Vec::new()
    }

    /// Closes a connection, answering what was still asked of it with `why`. `ask` is answered
    /// when the board confirms.
    fn close(
        &mut self,
        address: u64,
        why: &str,
        ask: Option<IncomingAsk>,
        now: Instant,
    ) -> Vec<EspHomeMessage> {
        let Some(link) = self.links.get_mut(&address) else {
            return Vec::new();
        };
        let phase = Phase::Closing {
            ask,
            until: now + CLOSE_WITHIN,
        };
        let closed = Link {
            id: link.id.clone(),
            owner: link.owner.clone(),
            phase,
            mtu: 0,
            characteristics: Vec::new(),
            operations: VecDeque::new(),
            inboxes: BTreeMap::new(),
            used: now,
        };
        std::mem::replace(link, closed).end(why);
        vec![
            BluetoothDeviceRequest {
                address,
                request_type: BluetoothDeviceRequestType::Disconnect.into(),
                ..Default::default()
            }
            .into(),
        ]
    }

    /// When [`Gatt::tick`] has something to do next.
    pub fn due(&self) -> Option<Instant> {
        self.links.values().map(Link::due).min()
    }

    /// Ends what has waited long enough. Returns what to send to the board.
    pub fn tick(&mut self, now: Instant) -> Vec<EspHomeMessage> {
        let mut send = Vec::new();
        let due: Vec<u64> = self
            .links
            .iter()
            .filter(|(_, link)| link.due() <= now)
            .map(|(address, _)| *address)
            .collect();
        for address in due {
            let Some(link) = self.links.get_mut(&address) else {
                continue;
            };
            let why = match &link.phase {
                Phase::Closing { .. } => {
                    // The board didn't confirm. The address is free to try again.
                    if let Some(link) = self.links.remove(&address) {
                        link.end("the connection was closed");
                    }
                    continue;
                }
                Phase::Opening { .. } => "the device did not accept the connection in time",
                Phase::Open => {
                    for inbox in link.inboxes.values_mut() {
                        let over = |waiting: &Waiting| waiting.until.is_some_and(|at| at <= now);
                        if inbox.waiting.as_ref().is_some_and(over) {
                            inbox.reply();
                            // Its owner was here until now: the lease starts from the answer.
                            link.used = now;
                        }
                    }
                    if link.due() > now {
                        continue;
                    }
                    if link
                        .operations
                        .front()
                        .is_some_and(|with| with.until <= now)
                    {
                        // Whether the device did it is not known, and a late answer would be
                        // taken for the next one's.
                        "the device did not answer in time"
                    } else {
                        "the connection was not used"
                    }
                }
            };
            tracing::debug!(device = %mac(address), why, "closing a Bluetooth connection");
            send.extend(self.close(address, why, None, now));
        }
        send
    }

    /// The board is gone, and every connection with it.
    pub fn end(&mut self, why: &str) {
        for link in std::mem::take(&mut self.links).into_values() {
            link.end(why);
        }
    }
}

impl Link {
    fn characteristic(&self, uuid: &str) -> Result<&Characteristic, String> {
        self.characteristics
            .iter()
            .find(|has| has.uuid.eq_ignore_ascii_case(uuid))
            .ok_or_else(|| format!("the device has no characteristic `{uuid}`"))
    }

    fn has_room(&self) -> Result<(), String> {
        if self.operations.len() >= MAX_QUEUED {
            return Err("too many requests are waiting for this device".to_owned());
        }
        Ok(())
    }

    /// What to send now that the board has nothing of this device: the operation whose turn it is.
    /// One that waited too long is not sent.
    fn next_message(&mut self, address: u64, now: Instant) -> Option<EspHomeMessage> {
        loop {
            let next = self.operations.front_mut()?;
            // The second half of a subscription goes with the first.
            if next.until > now || matches!(next.kind, Kind::SwitchOn { .. }) {
                next.until = now + OPERATION_WITHIN;
                // Its asker waits for nothing more, but it keeps its turn: the board tells of
                // these writes too, and that must not be taken for the answer to the next one.
                if matches!(
                    next.kind,
                    Kind::Write {
                        response: false,
                        ..
                    }
                ) && let Some(ask) = next.ask.take()
                {
                    ask.reply(Ok(json!({})));
                }
                return Some(next.kind.message(address));
            }
            let late = self.operations.pop_front()?;
            let why = "not sent: the device was busy with earlier requests";
            if let Kind::Listen { handle } = late.kind {
                self.operations.pop_front();
                if let Some(waiting) = self.inboxes.remove(&handle).and_then(|had| had.waiting) {
                    waiting.ask.reply(Err(why.to_owned()));
                }
            }
            if let Some(ask) = late.ask {
                ask.reply(Err(why.to_owned()));
            }
        }
    }

    fn due(&self) -> Instant {
        match &self.phase {
            Phase::Opening { until, .. } | Phase::Closing { until, .. } => *until,
            Phase::Open => {
                let waits = self
                    .inboxes
                    .values()
                    .filter_map(|inbox| inbox.waiting.as_ref()?.until);
                self.operations
                    .front()
                    .map(|with| with.until)
                    .into_iter()
                    .chain(waits)
                    .chain([self.used + LEASE])
                    .min()
                    .unwrap_or(self.used + LEASE)
            }
        }
    }

    /// Answers everything still asked of it.
    fn end(self, why: &str) {
        match self.phase {
            Phase::Opening { ask, .. } => ask.reply(Err(why.to_owned())),
            Phase::Closing { ask: Some(ask), .. } => ask.reply(Ok(json!({}))),
            Phase::Closing { ask: None, .. } | Phase::Open => {}
        }
        let waiting = self
            .inboxes
            .into_values()
            .filter_map(|inbox| inbox.waiting.map(|waiting| waiting.ask));
        for ask in self
            .operations
            .into_iter()
            .filter_map(|operation| operation.ask)
            .chain(waiting)
        {
            ask.reply(Err(why.to_owned()));
        }
    }
}

impl From<BluetoothGattCharacteristic> for Characteristic {
    fn from(has: BluetoothGattCharacteristic) -> Self {
        Self {
            uuid: uuid(&has.uuid, has.short_uuid),
            handle: has.handle,
            properties: has.properties,
            cccd: has
                .descriptors
                .iter()
                .find(|descriptor| uuid(&descriptor.uuid, descriptor.short_uuid) == CCCD)
                .map(|descriptor| descriptor.handle),
        }
    }
}

/// A UUID as the board sends it: two halves, or only its short form.
fn uuid(halves: &[u64], short: u32) -> String {
    let [high, low] = halves else {
        return short_uuid(short);
    };
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xFFFF,
        high & 0xFFFF,
        low >> 48,
        low & 0xFFFF_FFFF_FFFF
    )
}

#[cfg(test)]
mod tests {
    use esphome_client::types::{
        BluetoothGattDescriptor, BluetoothGattErrorResponse, BluetoothGattGetServicesDoneResponse,
        BluetoothGattGetServicesResponse, BluetoothGattNotifyDataResponse,
        BluetoothGattNotifyResponse, BluetoothGattReadResponse, BluetoothGattService,
        BluetoothGattWriteResponse,
    };
    use irori_protocol::{Incoming, host};
    use tokio::sync::oneshot;

    use super::*;

    const DEVICE: u64 = 0x0200_0000_0001;
    const FULL: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e";
    const SHORT: &str = "00000003-0000-1000-8000-00805f9b34fb";
    const ALL: u32 = ACTIVE_CONNECTIONS | REMOTE_CACHING;

    type Answer = oneshot::Receiver<Result<Value, String>>;

    /// A question from `from`, as the core hands it over.
    async fn ask(from: &str, method: &str, params: Value) -> (IncomingAsk, Answer) {
        let (mut ctx, host) = host::connect();
        let (incoming, answer) = host::incoming_ask(from.to_owned(), method.to_owned(), params);
        host.actions.send(incoming).await.expect("sent");
        match ctx.next().await {
            Some(Incoming::Ask(ask)) => (ask, answer),
            other => panic!("an ask, not {other:?}"),
        }
    }

    fn services() -> EspHomeMessage {
        BluetoothGattGetServicesResponse {
            address: DEVICE,
            services: vec![BluetoothGattService {
                characteristics: vec![
                    BluetoothGattCharacteristic {
                        uuid: vec![0x6e40_0002_b5a3_f393, 0xe0a9_e50e_24dc_ca9e],
                        handle: 10,
                        properties: 0x0A,
                        ..Default::default()
                    },
                    BluetoothGattCharacteristic {
                        // As the board sends a short one: `uuid` empty.
                        short_uuid: 3,
                        handle: 20,
                        properties: NOTIFY,
                        descriptors: vec![BluetoothGattDescriptor {
                            short_uuid: 0x2902,
                            handle: 21,
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
        }
        .into()
    }

    fn said(connected: bool, error: i32) -> EspHomeMessage {
        BluetoothDeviceConnectionResponse {
            address: DEVICE,
            connected,
            mtu: 517,
            error,
        }
        .into()
    }

    fn hear(gatt: &mut Gatt, message: EspHomeMessage, now: Instant) -> Vec<EspHomeMessage> {
        gatt.hear(message, now).expect("about a connection")
    }

    async fn connect(gatt: &mut Gatt, now: Instant) -> (Vec<EspHomeMessage>, Answer) {
        let (ask, answer) = ask("ecoflow", CONNECT, json!({})).await;
        let job = Job::Connect {
            id: "proxy/1/1".into(),
            address: DEVICE,
            address_type: 1,
            ask,
        };
        (gatt.take(job, now), answer)
    }

    async fn connected(now: Instant) -> Gatt {
        let mut gatt = Gatt::new(ALL);
        let (sent, answer) = connect(&mut gatt, now).await;
        let [EspHomeMessage::BluetoothDeviceRequest(request)] = sent.as_slice() else {
            panic!("a connection request, not {sent:?}");
        };
        assert_eq!((request.address_type, request.has_address_type), (1, true));
        assert_eq!(
            request.request_type,
            i32::from(BluetoothDeviceRequestType::ConnectV3WithoutCache)
        );
        let sent = hear(&mut gatt, said(true, 0), now);
        assert!(matches!(
            sent.as_slice(),
            [EspHomeMessage::BluetoothGattGetServicesRequest(_)]
        ));
        hear(&mut gatt, services(), now);
        hear(
            &mut gatt,
            BluetoothGattGetServicesDoneResponse { address: DEVICE }.into(),
            now,
        );
        let answer = answer.await.expect("answered").expect("connected");
        assert_eq!(answer["connection"], "proxy/1/1");
        assert_eq!(answer["proxy"], "proxy");
        assert_eq!(answer["mtu"], 517);
        assert_eq!(answer["characteristics"][0]["uuid"], FULL);
        assert_eq!(answer["characteristics"][1]["uuid"], SHORT);
        gatt
    }

    async fn send(
        gatt: &mut Gatt,
        from: &str,
        method: &str,
        mut params: Value,
        now: Instant,
    ) -> (Vec<EspHomeMessage>, Answer) {
        params["connection"] = json!("proxy/1/1");
        let (ask, answer) = ask(from, method, params).await;
        (gatt.take(Job::Use(ask), now), answer)
    }

    async fn subscribed(now: Instant) -> Gatt {
        let mut gatt = connected(now).await;
        let params = json!({ "characteristic": SHORT });
        let (sent, mut answer) = send(&mut gatt, "ecoflow", NOTIFICATIONS, params, now).await;
        assert!(matches!(
            sent.as_slice(),
            [EspHomeMessage::BluetoothGattNotifyRequest(request)] if request.enable
        ));
        let sent = hear(
            &mut gatt,
            BluetoothGattNotifyResponse {
                address: DEVICE,
                handle: 20,
            }
            .into(),
            now,
        );
        // The board leaves the descriptor to its client.
        let [EspHomeMessage::BluetoothGattWriteDescriptorRequest(write)] = sent.as_slice() else {
            panic!("a descriptor write, not {sent:?}");
        };
        assert_eq!((write.handle, write.data.as_slice()), (21, &[1, 0][..]));
        assert!(answer.try_recv().is_err(), "not subscribed yet");
        hear(
            &mut gatt,
            BluetoothGattWriteResponse {
                address: DEVICE,
                handle: 21,
            }
            .into(),
            now,
        );
        let answer = answer.await.expect("answered").expect("subscribed");
        assert_eq!(answer, json!({ "cursor": 0, "values": [] }));
        gatt
    }

    fn notify(gatt: &mut Gatt, data: &[u8], now: Instant) -> Vec<EspHomeMessage> {
        let said = BluetoothGattNotifyDataResponse {
            address: DEVICE,
            handle: 20,
            data: data.to_vec(),
        };
        hear(gatt, said.into(), now)
    }

    #[tokio::test]
    async fn a_board_that_only_listens_refuses_to_connect() {
        for features in [0, ACTIVE_CONNECTIONS, REMOTE_CACHING] {
            let mut gatt = Gatt::new(features);
            let (sent, answer) = connect(&mut gatt, Instant::now()).await;
            assert!(sent.is_empty());
            let why = answer.await.expect("answered").expect_err("refused");
            assert!(why.contains("active: true"), "{why}");
        }
    }

    #[tokio::test]
    async fn requests_go_one_at_a_time_and_each_gets_its_own_answer() {
        let now = Instant::now();
        let mut gatt = connected(now).await;
        let params = json!({ "characteristic": FULL, "data": "0102" });
        let (sent, write) = send(&mut gatt, "ecoflow", WRITE, params, now).await;
        let [EspHomeMessage::BluetoothGattWriteRequest(request)] = sent.as_slice() else {
            panic!("a write, not {sent:?}");
        };
        assert_eq!((request.handle, request.response), (10, true));
        assert_eq!(request.data, [1, 2]);

        let params = json!({ "characteristic": SHORT });
        let (sent, read) = send(&mut gatt, "ecoflow", READ, params, now).await;
        assert!(sent.is_empty(), "waits for the write");
        let done = BluetoothGattWriteResponse {
            address: DEVICE,
            handle: 10,
        };
        let sent = hear(&mut gatt, done.into(), now);
        assert!(matches!(
            sent.as_slice(),
            [EspHomeMessage::BluetoothGattReadRequest(request)] if request.handle == 20
        ));
        assert_eq!(write.await.expect("answered"), Ok(json!({})));
        let done = BluetoothGattReadResponse {
            address: DEVICE,
            handle: 20,
            data: vec![0xAB],
        };
        hear(&mut gatt, done.into(), now);
        assert_eq!(read.await.expect("answered"), Ok(json!({ "data": "ab" })));

        // Refused by the device, and the connection is still good.
        let params = json!({ "characteristic": FULL, "data": "03" });
        let (_, write) = send(&mut gatt, "ecoflow", WRITE, params, now).await;
        let refused = BluetoothGattErrorResponse {
            address: DEVICE,
            handle: 10,
            error: 3,
        };
        hear(&mut gatt, refused.into(), now);
        let why = write.await.expect("answered").expect_err("refused");
        assert!(why.contains("error 3"), "{why}");

        // Without a response there is nothing to wait for.
        let params = json!({ "characteristic": FULL, "data": "04", "response": false });
        let (sent, write) = send(&mut gatt, "ecoflow", WRITE, params, now).await;
        assert!(matches!(
            sent.as_slice(),
            [EspHomeMessage::BluetoothGattWriteRequest(request)] if !request.response
        ));
        assert_eq!(write.await.expect("answered"), Ok(json!({})));
    }

    #[tokio::test]
    async fn notifications_arrive_in_order_and_are_given_again_until_confirmed() {
        let now = Instant::now();
        let mut gatt = subscribed(now).await;
        notify(&mut gatt, &[1], now);
        notify(&mut gatt, &[2], now);
        let params =
            |since: u64| json!({ "characteristic": SHORT, "since": since, "wait_ms": 5000 });
        let (_, answer) = send(&mut gatt, "ecoflow", NOTIFICATIONS, params(0), now).await;
        let both = json!({ "cursor": 2, "values": ["01", "02"] });
        assert_eq!(answer.await.expect("answered"), Ok(both.clone()));
        // That answer got lost: the same question gets the same answer.
        let (_, answer) = send(&mut gatt, "ecoflow", NOTIFICATIONS, params(0), now).await;
        assert_eq!(answer.await.expect("answered"), Ok(both));
        // Confirmed: the next question waits, and the next notification answers it at once.
        let (_, answer) = send(&mut gatt, "ecoflow", NOTIFICATIONS, params(2), now).await;
        notify(&mut gatt, &[3], now);
        assert_eq!(
            answer.await.expect("answered"),
            Ok(json!({ "cursor": 3, "values": ["03"] }))
        );
        // Nothing comes: answered empty when the wait is over, and not before.
        let (_, mut answer) = send(&mut gatt, "ecoflow", NOTIFICATIONS, params(3), now).await;
        assert_eq!(gatt.due(), Some(now + Duration::from_secs(5)));
        gatt.tick(now + Duration::from_secs(4));
        assert!(answer.try_recv().is_err());
        assert!(gatt.tick(now + Duration::from_secs(5)).is_empty());
        assert_eq!(
            answer.await.expect("answered"),
            Ok(json!({ "cursor": 3, "values": [] }))
        );
    }

    #[tokio::test]
    async fn only_its_owner_can_use_a_connection() {
        let now = Instant::now();
        let mut gatt = connected(now).await;
        let params = json!({ "characteristic": FULL, "data": "01" });
        let (sent, answer) = send(&mut gatt, "switchbot", WRITE, params, now).await;
        assert!(sent.is_empty());
        assert!(answer.await.expect("answered").is_err());
        let (sent, _) = send(&mut gatt, "switchbot", DISCONNECT, json!({}), now).await;
        assert!(sent.is_empty(), "nor close it");
        let (sent, answer) = connect(&mut gatt, now).await;
        assert!(sent.is_empty(), "and a device has one connection");
        assert!(answer.await.expect("answered").is_err());
    }

    #[tokio::test]
    async fn a_lost_connection_answers_everything_that_waited() {
        let now = Instant::now();
        let mut gatt = subscribed(now).await;
        let params = json!({ "characteristic": SHORT, "wait_ms": 5000 });
        let (_, waits) = send(&mut gatt, "ecoflow", NOTIFICATIONS, params, now).await;
        let params = json!({ "characteristic": FULL, "data": "01" });
        let (_, write) = send(&mut gatt, "ecoflow", WRITE, params, now).await;
        hear(&mut gatt, said(false, 8), now);
        for answer in [waits, write] {
            let why = answer.await.expect("answered").expect_err("lost");
            assert!(why.contains("error 8"), "{why}");
        }
        assert_eq!(gatt.due(), None, "nothing is left of it");
    }

    #[tokio::test]
    async fn a_device_that_never_accepts_frees_the_slot() {
        let now = Instant::now();
        let mut gatt = Gatt::new(ALL);
        let (_, answer) = connect(&mut gatt, now).await;
        assert!(gatt.tick(now + Duration::from_secs(1)).is_empty());
        let late = now + CONNECT_WITHIN;
        let sent = gatt.tick(late);
        assert!(matches!(
            sent.as_slice(),
            [EspHomeMessage::BluetoothDeviceRequest(request)]
                if request.request_type == i32::from(BluetoothDeviceRequestType::Disconnect)
        ));
        assert!(answer.await.expect("answered").is_err());
        // Until the board confirms, its answer could be taken for a newer connection's.
        let (sent, answer) = connect(&mut gatt, late).await;
        assert!(sent.is_empty());
        assert!(answer.await.expect("answered").is_err());
        hear(&mut gatt, said(false, 0), late);
        assert_eq!(connect(&mut gatt, late).await.0.len(), 1);
    }

    #[tokio::test]
    async fn a_connection_left_alone_is_closed_and_one_in_use_is_not() {
        let now = Instant::now();
        let mut gatt = subscribed(now).await;
        let later = now + LEASE - Duration::from_secs(1);
        let params = json!({ "characteristic": SHORT });
        send(&mut gatt, "ecoflow", NOTIFICATIONS, params, later).await;
        assert!(gatt.tick(now + LEASE).is_empty());
        assert_eq!(gatt.tick(later + LEASE).len(), 1, "a disconnect");
    }

    #[tokio::test]
    async fn closing_is_answered_when_the_board_confirms() {
        let now = Instant::now();
        let mut gatt = connected(now).await;
        let (sent, mut answer) = send(&mut gatt, "ecoflow", DISCONNECT, json!({}), now).await;
        assert_eq!(sent.len(), 1);
        assert!(answer.try_recv().is_err());
        hear(&mut gatt, said(false, 0), now);
        assert_eq!(answer.await.expect("answered"), Ok(json!({})));
        let (_, answer) = send(&mut gatt, "ecoflow", DISCONNECT, json!({}), now).await;
        assert_eq!(answer.await.expect("answered"), Ok(json!({})), "already is");
    }

    #[tokio::test]
    async fn notifications_nobody_fetches_close_the_connection() {
        let now = Instant::now();
        let mut gatt = subscribed(now).await;
        for _ in 0..MAX_KEPT {
            assert!(notify(&mut gatt, &[1], now).is_empty());
        }
        assert_eq!(notify(&mut gatt, &[1], now).len(), 1, "a disconnect");
    }

    #[tokio::test]
    async fn a_refused_subscription_can_be_asked_for_again() {
        let now = Instant::now();
        let mut gatt = connected(now).await;
        let params = json!({ "characteristic": SHORT });
        let (_, answer) = send(&mut gatt, "ecoflow", NOTIFICATIONS, params.clone(), now).await;
        let refused = BluetoothGattErrorResponse {
            address: DEVICE,
            handle: 20,
            error: 5,
        };
        assert!(hear(&mut gatt, refused.into(), now).is_empty());
        assert!(answer.await.expect("answered").is_err());
        let (sent, _) = send(&mut gatt, "ecoflow", NOTIFICATIONS, params, now).await;
        assert_eq!(sent.len(), 1, "asks the board again");
        let params = json!({ "characteristic": FULL });
        let (_, answer) = send(&mut gatt, "ecoflow", NOTIFICATIONS, params, now).await;
        assert!(
            answer.await.expect("answered").is_err(),
            "it only takes writes"
        );
    }

    fn wrote(gatt: &mut Gatt, now: Instant) -> Vec<EspHomeMessage> {
        let done = BluetoothGattWriteResponse {
            address: DEVICE,
            handle: 10,
        };
        hear(gatt, done.into(), now)
    }

    /// The data of the writes in `sent`.
    fn written(sent: &[EspHomeMessage]) -> Vec<u8> {
        sent.iter()
            .flat_map(|message| match message {
                EspHomeMessage::BluetoothGattWriteRequest(request) => request.data.clone(),
                other => panic!("a write, not {other:?}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn writes_keep_their_order_with_and_without_a_response() {
        let now = Instant::now();
        let mut gatt = connected(now).await;
        let write = |data: &str, response: bool| json!({ "characteristic": FULL, "data": data, "response": response });
        let (sent, _first) = send(&mut gatt, "ecoflow", WRITE, write("01", true), now).await;
        assert_eq!(written(&sent), [1]);
        let mut waiting = Vec::new();
        for (data, response) in [("02", false), ("03", false), ("04", true), ("05", false)] {
            let (sent, answer) =
                send(&mut gatt, "ecoflow", WRITE, write(data, response), now).await;
            assert!(sent.is_empty(), "waits for the first");
            waiting.push(answer);
        }
        assert_eq!(written(&wrote(&mut gatt, now)), [2]);
        assert_eq!(written(&wrote(&mut gatt, now)), [3]);
        assert_eq!(written(&wrote(&mut gatt, now)), [4]);
        let [second, third, mut fourth, fifth] =
            <[Answer; 4]>::try_from(waiting).expect("four of them");
        for answer in [second, third] {
            assert_eq!(answer.await.expect("answered"), Ok(json!({})));
        }
        assert!(fourth.try_recv().is_err(), "the board spoke of the third");
        assert_eq!(written(&wrote(&mut gatt, now)), [5]);
        for answer in [fourth, fifth] {
            assert_eq!(answer.await.expect("answered"), Ok(json!({})));
        }
    }

    /// The time of a request starts when it's sent. One that waited too long isn't sent at all,
    /// and costs only itself.
    #[tokio::test]
    async fn a_slow_request_does_not_use_up_the_time_of_the_next() {
        let now = Instant::now();
        let mut gatt = connected(now).await;
        let write = |data: &str| json!({ "characteristic": FULL, "data": data });
        let (_, _first) = send(&mut gatt, "ecoflow", WRITE, write("01"), now).await;
        let (_, second) = send(&mut gatt, "ecoflow", WRITE, write("02"), now).await;
        let slow = now + Duration::from_secs(7);
        assert_eq!(written(&wrote(&mut gatt, slow)), [2]);
        assert!(gatt.tick(now + OPERATION_WITHIN).is_empty(), "still open");
        let (_, late) = send(&mut gatt, "ecoflow", WRITE, write("03"), slow).await;
        let subscribe = json!({ "characteristic": SHORT });
        let (_, unheard) = send(&mut gatt, "ecoflow", NOTIFICATIONS, subscribe, slow).await;
        assert!(wrote(&mut gatt, slow + SENT_WITHIN).is_empty());
        assert_eq!(second.await.expect("answered"), Ok(json!({})));
        for answer in [late, unheard] {
            let why = answer.await.expect("answered").expect_err("not sent");
            assert!(why.starts_with("not sent"), "{why}");
        }
        let after = slow + SENT_WITHIN;
        let (sent, _) = send(&mut gatt, "ecoflow", WRITE, write("04"), after).await;
        assert_eq!(written(&sent), [4], "the connection is still good");
    }

    /// An asker that gives up has no name for the connection yet, so it names the device.
    #[tokio::test]
    async fn a_connection_being_opened_can_be_given_up() {
        let now = Instant::now();
        let mut gatt = Gatt::new(ALL);
        let (_, opening) = connect(&mut gatt, now).await;
        let by_address = json!({ "proxy": "proxy", "address": "02:00:00:00:00:01" });
        let (other, answer) = ask("switchbot", DISCONNECT, by_address.clone()).await;
        assert!(gatt.take(Job::Use(other), now).is_empty(), "not its own");
        assert_eq!(answer.await.expect("answered"), Ok(json!({})));
        let (own, answer) = ask("ecoflow", DISCONNECT, by_address).await;
        let sent = gatt.take(Job::Use(own), now);
        assert!(matches!(
            sent.as_slice(),
            [EspHomeMessage::BluetoothDeviceRequest(request)]
                if request.request_type == i32::from(BluetoothDeviceRequestType::Disconnect)
        ));
        assert!(opening.await.expect("answered").is_err());
        hear(&mut gatt, said(false, 0), now);
        assert_eq!(answer.await.expect("answered"), Ok(json!({})));
        assert_eq!(connect(&mut gatt, now).await.0.len(), 1, "free again");
        let (neither, answer) = ask("ecoflow", DISCONNECT, json!({ "proxy": "proxy" })).await;
        gatt.take(Job::Use(neither), now);
        assert!(answer.await.expect("answered").is_err());
    }

    #[test]
    fn a_connection_names_its_proxy() {
        let proxy = UniqueId::try_from("11:22:33:44:55:66").expect("valid");
        let id = connection_id(&proxy, 7, 1);
        assert_eq!(
            proxy_of(&json!({ "connection": id })).expect("a proxy"),
            "11:22:33:44:55:66"
        );
        assert_eq!(proxy_of(&json!({ "proxy": "p" })), Ok("p"));
        assert!(proxy_of(&json!({})).is_err());
        assert!(proxy_of(&json!({ "connection": "x" })).is_err());
    }
}
