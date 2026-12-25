//! One task per ESPHome device: connect, learn what it has, stream its state, carry out
//! commands, and reconnect when it drops.
//!
//! The task never touches the core directly. It sends [`Event`]s to the protocol's run loop,
//! which owns the [`ProtocolContext`], because that context can't be shared (it holds the
//! receiving end of the call queue).

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::Duration;

use esphome_client::EspHomeClient;
use esphome_client::error::ClientError;
use esphome_client::types::{
    BluetoothLeRawAdvertisement, EspHomeMessage, ListEntitiesRequest, PingResponse,
    SubscribeBluetoothLeAdvertisementsRequest, SubscribeStatesRequest,
};
use irori_protocol::types::WaterHeaterMode;
use irori_protocol::types::units::{Conversion, TemperatureUnit};
use irori_protocol::types::{
    Capabilities, ContextId, DeviceDescription, EntityDescription, EntityKind, HvacMode, State,
    StateReport, UniqueId, Unmodeled,
};
use irori_protocol::{IncomingCall, ServiceError};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::bluetooth::{self, Wanted};
use crate::gatt::{self, Gatt};
use crate::map;
use crate::settings::Key;

/// Which connection something came from. Addresses are reused — by the same device after a
/// reconnect, by a different one after DHCP hands it on — so an address can't tell two
/// connections apart. This can: it's handed out once per task and never repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Connection {
    pub id: u64,
    pub address: SocketAddr,
}

impl std::fmt::Display for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.address)
    }
}

/// What a device task tells the run loop.
#[derive(Debug)]
pub enum Event {
    /// Connected, and this is everything it has. Sent again after every reconnect, because the
    /// device may have been reflashed with different entities while it was away.
    Arrived {
        /// Which connection this is, so the run loop can send it commands — and so anything
        /// from a connection it has already replaced can be recognised and ignored.
        connection: Connection,
        device: Box<DeviceDescription>,
        entities: Vec<EntityDescription>,
        /// What it has that Irori has no kind for yet, to be listed on it.
        unmodeled: Vec<Unmodeled>,
    },
    /// A new value for one of the device's entities. Carries the connection that heard it, so
    /// a report queued by a connection that has since been replaced can't overwrite the state
    /// the current one is reporting.
    Reported {
        connection: Connection,
        device: UniqueId,
        report: Box<StateReport>,
    },
    /// Lost: the entities stay in the registry, marked unavailable, until it comes back. The
    /// address says which connection this is, so a goodbye from one that has already been
    /// replaced can be told apart from the real thing.
    Left {
        connection: Connection,
        device: UniqueId,
        why: String,
    },
    /// The device is one of the Bluetooth proxies the owner named, and is listening for
    /// adverts now (`docs/specs/protocols.md` §5.7).
    Proxy {
        connection: Connection,
        device: UniqueId,
        proxy: bluetooth::Proxy,
    },
    /// Adverts a proxy heard, as it sent them.
    Adverts {
        connection: Connection,
        device: UniqueId,
        adverts: Vec<BluetoothLeRawAdvertisement>,
    },
    /// Couldn't connect at all, and this device was never introduced. Logged, not registered:
    /// there's nothing to show yet.
    Unreachable { connection: Connection, why: String },
    /// The device refused the encryption key it was given. The task has stopped, because trying
    /// again with the same key can't go differently; new settings restart the protocol.
    Locked { connection: Connection, why: String },
}

/// How long to wait before trying a device again, doubling up to [`MAX_RETRY`]. A device that's
/// simply switched off shouldn't be hammered.
const FIRST_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(60);

/// How long the whole opening exchange may take: connect, say hello, ask what the device is and
/// what it has, and subscribe. A host that accepts the connection and then says nothing must not
/// hold a task for ever — it has to reach the reconnect path like any other failure.
const SETUP_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a connection may be silent before Irori checks it's still there, and how long the
/// answer may take. A device with nothing to report is normal; one that has stopped answering
/// looks exactly the same from here until asked.
const PING_AFTER: Duration = Duration::from_secs(30);

/// How long a command's context stays attached to what the device reports next. ESPHome answers
/// a command with a state message rather than an acknowledgement, so the next report for that
/// entity is the result; after this long it's a change that happened on its own.
const CAUSED_BY_WINDOW: Duration = Duration::from_secs(10);

/// Runs one device until the protocol stops (its command channel closes), or until it turns
/// out to be locked. `key` is its encryption key, for a device that announced it wants one.
/// `jobs` are what other extensions ask of the Bluetooth devices near it.
pub async fn run(
    connection: Connection,
    key: Option<Key>,
    wanted: Wanted,
    events: mpsc::Sender<Event>,
    mut calls: mpsc::Receiver<IncomingCall>,
    mut jobs: mpsc::Receiver<gatt::Job>,
) {
    let address = connection.address;
    let mut retry = FIRST_RETRY;
    // Who this address turned out to be. Kept once learned, across every reconnect: a device
    // that has introduced itself and then gone quiet is a device the home knows about, not an
    // address that never answered, and saying otherwise would count it as two kinds of trouble
    // at once.
    let mut known: Option<UniqueId> = None;
    // The trust warning is about this connection, not this attempt; once is enough.
    let mut warned = false;
    loop {
        let mut connected = false;
        let mut links = Gatt::default();
        let ended = session(
            connection,
            key.as_ref(),
            &wanted,
            &events,
            &mut calls,
            &mut jobs,
            &mut links,
            &mut known,
            &mut warned,
            &mut connected,
        )
        .await;
        // The board closes its Bluetooth connections when it loses this one.
        links.end("the connection to the Bluetooth proxy was lost");
        match ended {
            // The run loop dropped our command channel: the protocol is stopping.
            Ok(Ended::Stopping) => break,
            Ok(Ended::Locked(why)) => {
                // A device that was here and has since been reflashed with a key is away now,
                // like any other device that stopped answering; say so before saying why.
                if let Some(device) = known.clone() {
                    let left = Event::Left {
                        connection,
                        device,
                        why: why.clone(),
                    };
                    if events.send(left).await.is_err() {
                        break;
                    }
                }
                let _ = events.send(Event::Locked { connection, why }).await;
                break;
            }
            Ok(Ended::Disconnected(why)) | Err(why) => {
                let event = match known.clone() {
                    Some(device) => Event::Left {
                        connection,
                        device,
                        why,
                    },
                    None => Event::Unreachable { connection, why },
                };
                if events.send(event).await.is_err() {
                    break;
                }
            }
        }
        // A device that worked and then dropped gets the short wait again; only repeated
        // failures back off.
        if connected {
            retry = FIRST_RETRY;
        }
        // Wait to retry. Commands that arrive meanwhile are refused rather than dropped:
        // dropping one reaches the caller as "the protocol dropped the call" instead of the
        // plain truth, which is that the device isn't there.
        let until = Instant::now() + retry;
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(until) => break,
                call = calls.recv() => match call {
                    // The protocol is stopping, or this connection has been replaced.
                    None => return refuse_pending(&mut calls, address).await,
                    Some(incoming) => {
                        let why = format!("{address} is not connected");
                        incoming.reply(Err(ServiceError::unavailable(why)));
                    }
                },
                Some(job) = jobs.recv() => job.refuse(NO_PROXY),
            }
        }
        retry = (retry * 2).min(MAX_RETRY);
    }
    refuse_pending(&mut calls, address).await;
}

const NO_PROXY: &str = "the Bluetooth proxy is not connected";

/// Answers whatever is still queued on the way out. A command that is simply dropped reaches
/// its caller as "the protocol dropped the call", which says nothing; this says what
/// happened. Called wherever this task stops: shutdown, or another connection taking over.
async fn refuse_pending(calls: &mut mpsc::Receiver<IncomingCall>, address: SocketAddr) {
    calls.close();
    while let Some(incoming) = calls.recv().await {
        let why = format!("the connection to {address} ended before this could be sent");
        incoming.reply(Err(ServiceError::unavailable(why)));
    }
}

/// Why a session ended.
enum Ended {
    /// The protocol is stopping; don't reconnect.
    Stopping,
    /// The device went away, with the reason to show.
    Disconnected(String),
    /// It won't talk without the right key.
    Locked(String),
}

/// Why opening a connection failed: locked, which retrying can't fix, or anything else.
enum Opening {
    Locked(String),
    Failed(String),
}

impl From<String> for Opening {
    fn from(why: String) -> Self {
        Opening::Failed(why)
    }
}

/// Tells a wrong key apart from every other way a connection can fail.
///
/// Only a wrong key. A device that wants encryption and gets a plaintext connection can't be
/// recognised here: `esphome-client` 0.2.1's reader discards the "unexpected encryption" error
/// and waits until the device hangs up, which looks like any other dropped connection. Firmware
/// announces `api_encryption` over mDNS, so such a device is listed as waiting before anyone
/// connects to it (`crate::arrive`); only firmware too old to announce it ends up unreachable.
fn opening_failed(address: SocketAddr, keyed: bool, error: ClientError) -> Opening {
    use esphome_client::error::ConnectionError;
    match (&error, keyed) {
        // The device refused the handshake, which with a pre-shared key means the key is wrong.
        (ClientError::Connection(ConnectionError::NoiseHandshake { .. }), true)
        | (ClientError::Authentication { .. }, true) => {
            Opening::Locked("the encryption key does not match the one on the device".to_owned())
        }
        _ => Opening::Failed(format!("cannot connect to {address}: {error}")),
    }
}

/// One connection, from TCP to disconnection.
#[allow(clippy::too_many_arguments)]
async fn session(
    connection: Connection,
    key: Option<&Key>,
    wanted: &Wanted,
    events: &mpsc::Sender<Event>,
    calls: &mut mpsc::Receiver<IncomingCall>,
    jobs: &mut mpsc::Receiver<gatt::Job>,
    links: &mut Gatt,
    known: &mut Option<UniqueId>,
    warned: &mut bool,
    connected: &mut bool,
) -> Result<Ended, String> {
    let address = connection.address;
    // Bounded from the first packet: everything up to "connected and listening" has to finish
    // or be given up on. An address that silently swallows packets — a device that has moved
    // on, a firewall — would otherwise hold this task for the operating system's own TCP
    // timeout, which is minutes, saying nothing the whole time.
    let opening = async {
        let mut builder = EspHomeClient::builder().address(&address.to_string());
        if let Some(key) = key {
            builder = builder.key(key.expose());
        }
        let mut client = builder
            .connect()
            .await
            .map_err(|e| opening_failed(address, key.is_some(), e))?;
        let device = handshake(&mut client).await?;
        let device_unique_id = map::device_id(&device).map_err(|e| e.to_string())?;
        let description = map::device(&device).map_err(|e| e.to_string())?;
        let (entities, unmodeled, units) = list_entities(&mut client, &device_unique_id).await?;
        Ok::<_, Opening>((
            client,
            device,
            device_unique_id,
            description,
            entities,
            unmodeled,
            units,
        ))
    };
    let (mut client, device, device_unique_id, description, entities, unmodeled, units) =
        match tokio::time::timeout(SETUP_TIMEOUT, opening).await {
            Ok(Ok(opened)) => opened,
            Ok(Err(Opening::Locked(why))) => return Ok(Ended::Locked(why)),
            Ok(Err(Opening::Failed(why))) => return Err(why),
            Err(_) => {
                return Err(format!(
                    "{address} did not respond as an ESPHome device within {}s",
                    SETUP_TIMEOUT.as_secs()
                ));
            }
        };
    // What each entity said it can do, so its reports are trimmed to that and its commands
    // checked against it: a light's colours, a cover's position.
    let mut learned = Known {
        capabilities: entities
            .iter()
            .map(|(key, entity)| (*key, entity.capabilities.clone()))
            .collect(),
        units,
        last_on: HashMap::new(),
        heater_last_on: HashMap::new(),
    };
    let by_key: HashMap<u32, UniqueId> = entities
        .iter()
        .map(|(key, entity)| (*key, entity.unique_id.clone()))
        .collect();
    let by_unique_id: HashMap<UniqueId, u32> =
        by_key.iter().map(|(key, id)| (id.clone(), *key)).collect();

    if !*warned && key.is_none() {
        *warned = true;
        // Said once per connection, not once per attempt: plain ESPHome has no authentication
        // of its own, so this is a trust decision, not a detail. An encrypted connection has
        // proved the device holds the key, so there's nothing to warn about.
        tracing::warn!(
            device = %device_unique_id,
            name = %description.name,
            %address,
            "connected without authentication; anything on this network that answers to this \
             address is believed"
        );
    }
    tracing::info!(
        device = %device_unique_id,
        name = %description.name,
        entities = entities.len(),
        esphome = %device.esphome_version,
        "connected"
    );
    *known = Some(device_unique_id.clone());
    *connected = true;
    let proxy_name = description.name.as_str().to_owned();
    let sent = events
        .send(Event::Arrived {
            connection,
            device: Box::new(description),
            entities: entities.into_iter().map(|(_, entity)| entity).collect(),
            unmodeled,
        })
        .await;
    if sent.is_err() {
        return Ok(Ended::Stopping);
    }

    client
        .try_write(SubscribeStatesRequest {})
        .await
        .map_err(|e| format!("cannot subscribe to state from {address}: {e}"))?;

    // One of the Bluetooth proxies the owner named: listen to what it hears. Subscribing takes
    // its adverts from whoever had them (Home Assistant), which is why only named ones are.
    if wanted.wants(&device.name, &device.mac_address) {
        if device.bluetooth_proxy_feature_flags & bluetooth::RAW_ADVERTISEMENTS == 0 {
            tracing::warn!(device = %device_unique_id, name = %proxy_name,
                "listed in bluetooth_proxies but does not support raw Bluetooth advertisements; \
                 requires `bluetooth_proxy:` in its configuration (raw advertisements: ESPHome 2025.8 or later)");
        } else {
            client
                .try_write(SubscribeBluetoothLeAdvertisementsRequest {
                    flags: bluetooth::SUBSCRIBE_RAW,
                })
                .await
                .map_err(|e| {
                    format!("failed to subscribe to Bluetooth advertisements from {address}: {e}")
                })?;
            tracing::info!(device = %device_unique_id, name = %proxy_name,
                "subscribed to Bluetooth advertisements from this proxy");
            let proxy = Event::Proxy {
                connection,
                device: device_unique_id.clone(),
                proxy: bluetooth::Proxy {
                    name: proxy_name,
                    host: irori_protocol::types::host_name(&format!("{}.local", device.name))
                        .filter(|_| !device.name.is_empty()),
                    online: true,
                    connects: gatt::connects(device.bluetooth_proxy_feature_flags),
                },
            };
            *links = Gatt::new(device.bluetooth_proxy_feature_flags);
            if events.send(proxy).await.is_err() {
                return Ok(Ended::Stopping);
            }
        }
    }

    // Which entity a command is still waiting on, so the state it produces can be traced back
    // to whoever asked for it.
    let mut commanded: HashMap<u32, VecDeque<(ContextId, Instant)>> = HashMap::new();

    // Silence is ambiguous: a device with nothing to say and one that has gone away look the
    // same down a TCP connection that nobody has closed. So after a quiet spell, ask.
    let mut quiet = tokio::time::interval_at(Instant::now() + PING_AFTER, PING_AFTER);
    let mut asked = false;

    loop {
        let due = links.due();
        tokio::select! {
            message = client.try_read() => {
                // Anything at all is proof it's still there.
                asked = false;
                let message = match message {
                    Ok(message) => message,
                    Err(e) => return Ok(Ended::Disconnected(format!("{address} stopped answering: {e}"))),
                };
                let message = match links.hear(message, Instant::now()) {
                    Ok(send) => {
                        pass_on(&mut client, send, address).await?;
                        continue;
                    }
                    Err(other) => *other,
                };
                match message {
                    EspHomeMessage::PingRequest(_) => {
                        client.try_write(PingResponse {}).await
                            .map_err(|e| format!("cannot answer {address}'s ping: {e}"))?;
                    }
                    EspHomeMessage::DisconnectRequest(_) => {
                        // A polite goodbye, e.g. the device is rebooting after an update.
                        return Ok(Ended::Disconnected(format!("{address} closed the connection")));
                    }
                    EspHomeMessage::BluetoothLeRawAdvertisementsResponse(batch) => {
                        // Adverts come again and again; when the run loop is behind, a batch
                        // is dropped rather than held up behind.
                        let event = Event::Adverts {
                            connection,
                            device: device_unique_id.clone(),
                            adverts: batch.advertisements,
                        };
                        if let Err(mpsc::error::TrySendError::Closed(_)) = events.try_send(event) {
                            return Ok(Ended::Stopping);
                        }
                    }
                    message => {
                        if let Some(report) = report(&message, &by_key, &mut learned, &mut commanded) {
                            let event = Event::Reported {
                                connection,
                                device: device_unique_id.clone(),
                                report: Box::new(report),
                            };
                            if events.send(event).await.is_err() {
                                return Ok(Ended::Stopping);
                            }
                        }
                    }
                }
            }
            call = calls.recv() => {
                let Some(incoming) = call else { return Ok(Ended::Stopping) };
                let key = by_unique_id.get(&incoming.call.unique_id).copied();
                command(&mut client, incoming, key, &learned, &mut commanded).await;
            }
            Some(job) = jobs.recv() => {
                let send = links.take(job, Instant::now());
                pass_on(&mut client, send, address).await?;
            }
            () = tokio::time::sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => {
                let send = links.tick(Instant::now());
                pass_on(&mut client, send, address).await?;
            }
            _ = quiet.tick() => {
                if asked {
                    return Ok(Ended::Disconnected(format!(
                        "{address} stopped responding (no reply to a ping in {}s)",
                        PING_AFTER.as_secs()
                    )));
                }
                client.try_write(esphome_client::types::PingRequest {}).await
                    .map_err(|e| format!("cannot check whether {address} is still connected: {e}"))?;
                asked = true;
            }
        }
    }
}

/// Sends the board what its Bluetooth connections need.
async fn pass_on(
    client: &mut EspHomeClient,
    messages: Vec<EspHomeMessage>,
    address: SocketAddr,
) -> Result<(), String> {
    for message in messages {
        client
            .try_write(message)
            .await
            .map_err(|e| format!("cannot send a Bluetooth request to {address}: {e}"))?;
    }
    Ok(())
}

/// Hello, then the device's own description. The client library sends `HelloRequest` and
/// `ConnectRequest` while connecting; this asks who answered.
async fn handshake(
    client: &mut EspHomeClient,
) -> Result<esphome_client::types::DeviceInfoResponse, String> {
    client
        .try_write(esphome_client::types::DeviceInfoRequest {})
        .await
        .map_err(|e| format!("cannot ask the device who it is: {e}"))?;
    loop {
        let message = client
            .try_read()
            .await
            .map_err(|e| format!("no answer to who-are-you: {e}"))?;
        match message {
            EspHomeMessage::DeviceInfoResponse(info) => return Ok(info),
            EspHomeMessage::PingRequest(_) => {
                client
                    .try_write(PingResponse {})
                    .await
                    .map_err(|e| format!("cannot answer a ping: {e}"))?;
            }
            EspHomeMessage::DisconnectRequest(_) => {
                return Err("the device hung up during the handshake".to_owned());
            }
            _ => {}
        }
    }
}

/// What a connection knows about each entity beyond its description.
struct Known {
    /// What each entity said it can do, so its reports are trimmed to that and its commands
    /// checked against it: a light's colours, a cover's position.
    capabilities: HashMap<u32, Capabilities>,
    units: Units,
    /// Each climate entity's last mode other than `off`, for `turn_on` to go back to.
    last_on: HashMap<u32, HvacMode>,
    /// The same for each water heater.
    heater_last_on: HashMap<u32, WaterHeaterMode>,
}

/// How each entity speaks, where Irori's model says otherwise: a thermostat in °F.
#[derive(Debug, Default)]
struct Units {
    temperature: HashMap<u32, TemperatureUnit>,
    climate_reads: HashMap<u32, map::climate::Reads>,
    /// Water heaters that report the water's temperature.
    reads_current: std::collections::HashSet<u32>,
    /// Temperature sensors and settings that aren't in °C, by key. A sensor and a number
    /// can share a key, so each kind has its own.
    sensors: HashMap<u32, Conversion>,
    numbers: HashMap<u32, Conversion>,
}

impl Units {
    fn temperature_of(&self, key: u32) -> TemperatureUnit {
        self.temperature
            .get(&key)
            .copied()
            .unwrap_or(TemperatureUnit::Celsius)
    }
}

/// Everything the device has, of the kinds Irori models. Kinds it doesn't (fan, cover, climate,
/// text sensors, …) are counted and mentioned once, not dropped silently.
async fn list_entities(
    client: &mut EspHomeClient,
    device: &UniqueId,
) -> Result<(Vec<(u32, EntityDescription)>, Vec<Unmodeled>, Units), String> {
    client
        .try_write(ListEntitiesRequest {})
        .await
        .map_err(|e| format!("cannot ask the device what it has: {e}"))?;

    let mut entities = Vec::new();
    let mut unmodeled = Vec::new();
    let mut units = Units::default();
    let mut skipped = 0_usize;
    loop {
        let message = client
            .try_read()
            .await
            .map_err(|e| format!("the device stopped listing what it has: {e}"))?;
        let described = match &message {
            EspHomeMessage::ListEntitiesDoneResponse(_) => {
                if !unmodeled.is_empty() || skipped > 0 {
                    tracing::info!(
                        device = %device,
                        unmodeled = unmodeled.len(),
                        skipped,
                        "listed what Irori has no entity kind for yet on the device"
                    );
                }
                return Ok((entities, unmodeled, units));
            }
            EspHomeMessage::ListEntitiesLightResponse(e) => (
                e.key,
                "light",
                e.name.clone(),
                map::light::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesSwitchResponse(e) => (
                e.key,
                "switch",
                e.name.clone(),
                map::switch::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesSensorResponse(e) => {
                if let Some(conversion) = map::sensor::conversion(e) {
                    units.sensors.insert(e.key, conversion);
                }
                (
                    e.key,
                    "sensor",
                    e.name.clone(),
                    map::sensor::describe(device, e),
                )
            }
            EspHomeMessage::ListEntitiesNumberResponse(e) => {
                if let Some(conversion) = map::number::conversion(e) {
                    units.numbers.insert(e.key, conversion);
                }
                (
                    e.key,
                    "number",
                    e.name.clone(),
                    map::number::describe(device, e),
                )
            }
            EspHomeMessage::ListEntitiesSelectResponse(e) => (
                e.key,
                "select",
                e.name.clone(),
                map::select::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesTextResponse(e) => (
                e.key,
                "text",
                e.name.clone(),
                map::text::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesButtonResponse(e) => (
                e.key,
                "button",
                e.name.clone(),
                map::button::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesEventResponse(e) => (
                e.key,
                "event",
                e.name.clone(),
                map::event::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesCoverResponse(e) => (
                e.key,
                "cover",
                e.name.clone(),
                map::cover::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesLockResponse(e) => (
                e.key,
                "lock",
                e.name.clone(),
                map::lock::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesMediaPlayerResponse(e) => (
                e.key,
                "media_player",
                e.name.clone(),
                map::media_player::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesDateResponse(e) => (
                e.key,
                "date",
                e.name.clone(),
                map::moment::describe_date(device, e),
            ),
            EspHomeMessage::ListEntitiesTimeResponse(e) => (
                e.key,
                "time",
                e.name.clone(),
                map::moment::describe_time(device, e),
            ),
            EspHomeMessage::ListEntitiesDateTimeResponse(e) => (
                e.key,
                "datetime",
                e.name.clone(),
                map::moment::describe_datetime(device, e),
            ),
            EspHomeMessage::ListEntitiesAlarmControlPanelResponse(e) => (
                e.key,
                "alarm_control_panel",
                e.name.clone(),
                map::alarm_control_panel::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesUpdateResponse(e) => (
                e.key,
                "update",
                e.name.clone(),
                map::update::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesFanResponse(e) => {
                (e.key, "fan", e.name.clone(), map::fan::describe(device, e))
            }
            EspHomeMessage::ListEntitiesValveResponse(e) => (
                e.key,
                "valve",
                e.name.clone(),
                map::valve::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesSirenResponse(e) => (
                e.key,
                "siren",
                e.name.clone(),
                map::siren::describe(device, e),
            ),
            EspHomeMessage::ListEntitiesClimateResponse(e) => {
                units
                    .temperature
                    .insert(e.key, map::temperature_unit(e.temperature_unit));
                units
                    .climate_reads
                    .insert(e.key, map::climate::Reads::of(e));
                (
                    e.key,
                    "climate",
                    e.name.clone(),
                    map::climate::describe(device, e),
                )
            }
            EspHomeMessage::ListEntitiesWaterHeaterResponse(e) => {
                units
                    .temperature
                    .insert(e.key, map::temperature_unit(e.temperature_unit));
                if map::water_heater::reads_current(e) {
                    units.reads_current.insert(e.key);
                }
                (
                    e.key,
                    "water_heater",
                    e.name.clone(),
                    map::water_heater::describe(device, e),
                )
            }
            EspHomeMessage::ListEntitiesTextSensorResponse(e) => (
                e.key,
                "text_sensor",
                e.name.clone(),
                map::sensor::describe_text(device, e),
            ),
            EspHomeMessage::ListEntitiesBinarySensorResponse(e) => (
                e.key,
                "binary_sensor",
                e.name.clone(),
                map::binary_sensor::describe(device, e),
            ),
            EspHomeMessage::PingRequest(_) => {
                client
                    .try_write(PingResponse {})
                    .await
                    .map_err(|e| format!("cannot answer a ping: {e}"))?;
                continue;
            }
            // Between the request and `Done` a device sends nothing but entity listings, so
            // anything else here is a kind this build doesn't model: listed on the device, or
            // only counted when it isn't an entity this build can name.
            other => {
                match map::unmodeled(device, other) {
                    Some(entry) => unmodeled.push(entry),
                    None => skipped += 1,
                }
                continue;
            }
        };
        match described {
            (key, _, _, Ok(entity)) => entities.push((key, entity)),
            // One unusable entity (an empty name, say) shouldn't cost us the whole device, and
            // shouldn't vanish either: it's listed on the device with why.
            (_, platform, name, Err(e)) => {
                tracing::warn!(device = %device, error = %e, "could not use an entity");
                if let Ok(platform) = irori_protocol::types::ObjectId::try_from(platform) {
                    unmodeled.push(Unmodeled {
                        device_unique_id: Some(device.clone()),
                        platform,
                        name: irori_protocol::types::Name::try_from(name.trim()).ok(),
                        reason: Some(e.to_string()),
                    });
                }
            }
        }
    }
}

/// A state message turned into a report, if it's for an entity we know.
fn report(
    message: &EspHomeMessage,
    by_key: &HashMap<u32, UniqueId>,
    known: &mut Known,
    commanded: &mut HashMap<u32, VecDeque<(ContextId, Instant)>>,
) -> Option<StateReport> {
    let capabilities = &known.capabilities;
    // How this entity's value was converted on the way in, when it was.
    let mut converted = None;
    let (key, state) = match message {
        EspHomeMessage::ClimateStateResponse(s) => {
            let Some(Capabilities::Climate(caps)) = capabilities.get(&s.key) else {
                return None;
            };
            let state = map::climate::state(
                s,
                caps,
                known.units.temperature_of(s.key),
                known
                    .units
                    .climate_reads
                    .get(&s.key)
                    .copied()
                    .unwrap_or_default(),
            );
            if let Some(State::Climate(climate)) = &state
                && climate.hvac_mode != HvacMode::Off
            {
                known.last_on.insert(s.key, climate.hvac_mode);
            }
            (s.key, state)
        }
        EspHomeMessage::WaterHeaterStateResponse(s) => {
            let Some(Capabilities::WaterHeater(caps)) = capabilities.get(&s.key) else {
                return None;
            };
            let state = map::water_heater::state(
                s,
                caps,
                known.units.temperature_of(s.key),
                known.units.reads_current.contains(&s.key),
            );
            if let Some(State::WaterHeater(heater)) = &state
                && heater.operation_mode != WaterHeaterMode::Off
            {
                known
                    .heater_last_on
                    .insert(s.key, heater.operation_mode.clone());
            }
            (s.key, state)
        }
        EspHomeMessage::LightStateResponse(s) => {
            let Some(Capabilities::Light(known)) = capabilities.get(&s.key) else {
                return None;
            };
            (s.key, Some(map::light::state(s, known)))
        }
        EspHomeMessage::LockStateResponse(s) => (s.key, map::lock::state(s)),
        EspHomeMessage::MediaPlayerStateResponse(s) => {
            let Some(Capabilities::MediaPlayer(known)) = capabilities.get(&s.key) else {
                return None;
            };
            (s.key, map::media_player::state(s, known))
        }
        EspHomeMessage::DateStateResponse(s) => (s.key, map::moment::date_state(s)),
        EspHomeMessage::TimeStateResponse(s) => (s.key, map::moment::time_state(s)),
        EspHomeMessage::DateTimeStateResponse(s) => (s.key, map::moment::datetime_state(s)),
        EspHomeMessage::AlarmControlPanelStateResponse(s) => {
            (s.key, map::alarm_control_panel::state(s))
        }
        EspHomeMessage::UpdateStateResponse(s) => (s.key, map::update::state(s)),
        EspHomeMessage::SirenStateResponse(s) => (s.key, Some(map::siren::state(s))),
        EspHomeMessage::ValveStateResponse(s) => {
            let Some(Capabilities::Valve(known)) = capabilities.get(&s.key) else {
                return None;
            };
            (s.key, Some(map::valve::state(s, known)))
        }
        EspHomeMessage::FanStateResponse(s) => {
            let Some(Capabilities::Fan(known)) = capabilities.get(&s.key) else {
                return None;
            };
            (s.key, Some(map::fan::state(s, known)))
        }
        EspHomeMessage::CoverStateResponse(s) => {
            let Some(Capabilities::Cover(known)) = capabilities.get(&s.key) else {
                return None;
            };
            (s.key, Some(map::cover::state(s, known)))
        }
        EspHomeMessage::SwitchStateResponse(s) => (s.key, Some(map::switch::state(s))),
        EspHomeMessage::BinarySensorStateResponse(s) => (s.key, Some(map::binary_sensor::state(s))),
        EspHomeMessage::SensorStateResponse(s) => {
            converted = known.units.sensors.get(&s.key).copied();
            (s.key, map::sensor::state(s, converted))
        }
        EspHomeMessage::TextSensorStateResponse(s) => (s.key, map::sensor::text_state(s)),
        EspHomeMessage::NumberStateResponse(s) => {
            converted = known.units.numbers.get(&s.key).copied();
            (s.key, map::number::state(s, converted))
        }
        EspHomeMessage::SelectStateResponse(s) => (s.key, map::select::state(s)),
        EspHomeMessage::TextStateResponse(s) => (s.key, map::text::state(s)),
        EspHomeMessage::EventResponse(e) => (e.key, Some(map::event::state(e))),
        _ => return None,
    };
    let unique_id = by_key.get(&key)?.clone();
    Some(StateReport {
        unique_id,
        state,
        // A temperature that isn't in °C on the device says which unit it is there.
        attributes: Conversion::attributes(converted),
        caused_by: caused_by(key, commanded),
        replayed: false,
    })
}

/// The context of the command this report answers, if it's recent enough to be its result.
///
/// A queue rather than a single slot: the core lets a second call go out as soon as the first
/// has been sent, so two can be in flight on one entity, and each report answers the oldest one
/// still waiting. Anything older than the window was answered by a report Irori never saw.
fn caused_by(
    key: u32,
    commanded: &mut HashMap<u32, VecDeque<(ContextId, Instant)>>,
) -> Option<ContextId> {
    let waiting = commanded.get_mut(&key)?;
    while let Some((context, at)) = waiting.pop_front() {
        if at.elapsed() < CAUSED_BY_WINDOW {
            return Some(context);
        }
    }
    commanded.remove(&key);
    None
}

/// Carries out a service call, and remembers who asked so the state it produces can say.
async fn command(
    client: &mut EspHomeClient,
    incoming: IncomingCall,
    key: Option<u32>,
    known: &Known,
    commanded: &mut HashMap<u32, VecDeque<(ContextId, Instant)>>,
) {
    let capabilities = &known.capabilities;
    let Some(key) = key else {
        // The core only sends calls for entities this device described, so this means the
        // device was reflashed between the two.
        let why = format!(
            "`{}` is not on this device any more",
            incoming.call.unique_id
        );
        incoming.reply(Err(ServiceError::unavailable(why)));
        return;
    };
    let context = incoming.call.context.id.clone();
    let service = &incoming.call.service;
    let kind = service.name().kind();
    // The core checks the entity is of the service's kind before it gets here; this is the last
    // guard, against a device reflashed in between.
    if capabilities.get(&key).map(Capabilities::kind) != Some(kind) {
        incoming.reply(Err(ServiceError::failed(format!(
            "this entity is not a {kind} on the device"
        ))));
        return;
    }
    let written = match kind {
        EntityKind::Light => write(client, map::light::command(key, service)).await,
        EntityKind::Switch => write(client, map::switch::command(key, service)).await,
        EntityKind::Number => {
            let conversion = known.units.numbers.get(&key).copied();
            write(client, map::number::command(key, service, conversion)).await
        }
        EntityKind::Select => write(client, map::select::command(key, service)).await,
        EntityKind::Text => write(client, map::text::command(key, service)).await,
        EntityKind::Button => write(client, map::button::command(key)).await,
        EntityKind::Cover => write(client, map::cover::command(key, service)).await,
        EntityKind::Valve => write(client, map::valve::command(key, service)).await,
        EntityKind::Siren => write(client, map::siren::command(key, service)).await,
        EntityKind::Lock => write(client, map::lock::command(key, service)).await,
        EntityKind::MediaPlayer => match map::media_player::command(key, service) {
            Ok(request) => write(client, request).await,
            Err(why) => Err(why),
        },
        EntityKind::Date => match map::moment::date_command(key, service) {
            Some(request) => write(client, request).await,
            None => Err("that is not a day it can be set to".to_owned()),
        },
        EntityKind::Time => match map::moment::time_command(key, service) {
            Some(request) => write(client, request).await,
            None => Err("that is not a time it can be set to".to_owned()),
        },
        EntityKind::Datetime => match map::moment::datetime_command(key, service) {
            Some(request) => write(client, request).await,
            None => Err("that is not a moment it can hold: it counts from 1970 to 2106".to_owned()),
        },
        EntityKind::AlarmControlPanel => match map::alarm_control_panel::command(key, service) {
            Some(request) => write(client, request).await,
            None => Err(format!(
                "`{}` is not something a panel does",
                service.name()
            )),
        },
        EntityKind::Update => write(client, map::update::command(key, service)).await,
        EntityKind::Fan => {
            let known = match capabilities.get(&key) {
                Some(Capabilities::Fan(fan)) => Some(fan),
                _ => None,
            };
            write(client, map::fan::command(key, service, known)).await
        }
        EntityKind::Climate => {
            let on_mode = match capabilities.get(&key) {
                Some(Capabilities::Climate(caps)) => {
                    caps.mode_to_turn_on(known.last_on.get(&key).copied())
                }
                _ => None,
            };
            let unit = known.units.temperature_of(key);
            write(client, map::climate::command(key, service, unit, on_mode)).await
        }
        EntityKind::WaterHeater => {
            let caps = match capabilities.get(&key) {
                Some(Capabilities::WaterHeater(caps)) => Some(caps),
                _ => None,
            };
            let on_mode =
                caps.and_then(|caps| caps.mode_to_turn_on(known.heater_last_on.get(&key).cloned()));
            let unit = known.units.temperature_of(key);
            write(
                client,
                map::water_heater::command(key, service, caps, unit, on_mode),
            )
            .await
        }
        // The core only sends these to an entity of the kind, and ESPHome has none.
        EntityKind::Humidifier
        | EntityKind::Vacuum
        | EntityKind::LawnMower
        | EntityKind::Scene
        | EntityKind::DeviceTracker
        | EntityKind::Timer
        | EntityKind::Schedule
        | EntityKind::Camera
        | EntityKind::Image
        | EntityKind::Notify
        | EntityKind::Remote
        | EntityKind::Weather
        | EntityKind::Calendar
        | EntityKind::Todo
        | EntityKind::Sensor
        | EntityKind::BinarySensor
        | EntityKind::Event => Err(format!("ESPHome has no {kind} services")),
    };
    match written {
        Ok(()) => {
            // ESPHome doesn't acknowledge a command; it reports the new state. The device has
            // the command, which is what a reply means here (spec §7.3).
            commanded
                .entry(key)
                .or_default()
                .push_back((context, Instant::now()));
            incoming.reply(Ok(()));
        }
        Err(why) => incoming.reply(Err(ServiceError::unavailable(format!(
            "could not send the command: {why}"
        )))),
    }
}

/// Sends one command to the device.
async fn write<M>(client: &mut EspHomeClient, request: M) -> Result<(), String>
where
    M: Into<EspHomeMessage> + std::fmt::Debug,
{
    client.try_write(request).await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use irori_protocol::host::incoming_call;
    use irori_protocol::types::{
        Capabilities, ColorTempRange, Context, ContextId, LightTurnOn, Origin, Service,
        ServiceCall, State, UniqueId, UserId,
    };

    use super::*;
    use crate::fake_device;

    type Answer = tokio::sync::oneshot::Receiver<Result<(), ServiceError>>;

    fn call(unique_id: &str, service: Service) -> (IncomingCall, ContextId, Answer) {
        let context = Context {
            id: ContextId::try_from("01K5B2Q9A1B2C3D4E5F6G7H8J9").expect("valid"),
            parent_id: None,
            origin: Origin::User {
                user_id: UserId::try_from("nico").expect("valid"),
            },
        };
        let id = context.id.clone();
        let (incoming, answer) = incoming_call(ServiceCall {
            unique_id: UniqueId::try_from(unique_id).expect("valid"),
            service,
            context,
        });
        (incoming, id, answer)
    }

    /// Not a test: an encrypted fake device for a person to try the whole flow against, with
    /// no hardware. Announce it the way firmware would, then paste `KEY` into the page:
    ///
    /// ```sh
    /// cargo test -p irori-protocol-esphome -- --ignored --nocapture an_encrypted_device_to_try
    /// dns-sd -P "Test lock" _esphomelib._tcp local <port> testlock.local 127.0.0.1 \
    ///     mac=aabbccddeeff friendly_name="Test lock" api_encryption=Noise_NNpsk0_25519_ChaChaPoly_SHA256
    /// ```
    #[tokio::test]
    #[ignore = "runs until stopped; for trying encrypted devices by hand"]
    async fn an_encrypted_device_to_try() {
        let (address, _) = fake_device::start_encrypted(KEY_BYTES).await;
        println!(
            "encrypted fake device on port {} with key {KEY}",
            address.port()
        );
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }

    /// A 32-byte key, and the base64 an ESPHome YAML would hold for it.
    const KEY_BYTES: [u8; 32] = [7; 32];
    const KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";
    const OTHER_KEY: &str = "CAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAg=";

    /// What a device task says first, and whether it then stops of its own accord.
    async fn first_word(key: Option<&str>) -> (Event, bool) {
        let (address, _) = fake_device::start_encrypted(KEY_BYTES).await;
        let (events_tx, mut events) = mpsc::channel(64);
        let (_calls_tx, calls_rx) = mpsc::channel(8);
        let key = key.map(|key| key.parse().expect("a valid key"));
        let task = tokio::spawn(run(
            Connection { id: 1, address },
            key,
            Wanted::default(),
            events_tx,
            calls_rx,
            mpsc::channel(1).1,
        ));
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("the task said something")
            .expect("an event");
        let stopped = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .is_ok();
        (event, stopped)
    }

    /// The right key is a device like any other, with every message encrypted on the way.
    #[tokio::test]
    async fn the_right_key_opens_an_encrypted_device() {
        let (event, _) = first_word(Some(KEY)).await;
        let Event::Arrived {
            device, entities, ..
        } = event
        else {
            panic!("expected the device to arrive, got {event:?}");
        };
        assert_eq!(device.unique_id.as_str(), fake_device::MAC);
        assert_eq!(entities.len(), 5);
    }

    /// The wrong key isn't "unreachable": the device answered, and retrying with the same key
    /// can only fail the same way. It says so and stops.
    #[tokio::test]
    async fn the_wrong_key_is_reported_as_locked_and_not_retried() {
        let (event, stopped) = first_word(Some(OTHER_KEY)).await;
        let Event::Locked { why, .. } = event else {
            panic!("expected locked, got {event:?}");
        };
        assert!(why.contains("does not match"), "{why}");
        assert!(
            stopped,
            "the task should stop rather than retry a key that cannot work"
        );
    }

    /// The whole conversation with a device, against a stand-in that speaks the real protocol:
    /// what it has, what it's doing, and doing what it's told.
    #[tokio::test]
    async fn a_device_introduces_itself_reports_and_obeys() {
        let (address, commanded) = fake_device::start().await;
        let (events_tx, mut events) = mpsc::channel(64);
        let (calls_tx, calls_rx) = mpsc::channel(8);
        let connection = Connection { id: 1, address };
        let task = tokio::spawn(run(
            connection,
            None,
            Wanted::default(),
            events_tx,
            calls_rx,
            mpsc::channel(1).1,
        ));

        // What it has. The fake device also offers a camera, which Irori has no kind for.
        let Some(Event::Arrived {
            device,
            entities,
            unmodeled,
            ..
        }) = events.recv().await
        else {
            panic!("the device never introduced itself");
        };
        assert_eq!(device.unique_id.as_str(), fake_device::MAC);
        assert_eq!(device.name.as_str(), "Fake device");
        assert_eq!(device.sw_version.as_deref(), Some("2026.8.2"));
        assert_eq!(
            entities.len(),
            5,
            "the camera should be left out: {entities:?}"
        );
        // ...and listed on the device instead, so it isn't simply gone.
        assert_eq!(unmodeled.len(), 1, "{unmodeled:?}");
        assert_eq!(unmodeled[0].platform.as_str(), "camera");
        assert_eq!(
            unmodeled[0].name.as_ref().map(|n| n.as_str()),
            Some("Porch camera")
        );
        assert_eq!(
            unmodeled[0].device_unique_id.as_ref().map(|d| d.as_str()),
            Some(fake_device::MAC)
        );

        let lamp = entities
            .iter()
            .find(|e| e.name.as_ref().is_some_and(|n| n.as_str() == "Desk lamp"))
            .expect("the lamp is described");
        assert_eq!(
            lamp.unique_id,
            map::entity_id(
                &device.unique_id,
                irori_protocol::types::EntityKind::Light,
                fake_device::LIGHT_KEY,
            )
            .expect("valid")
        );
        // 153-500 mireds is 2000-6536 K, and a colour-temperature light dims.
        assert_eq!(
            lamp.capabilities,
            Capabilities::Light(irori_protocol::types::LightCapabilities {
                brightness: true,
                color_temp_kelvin: Some(ColorTempRange {
                    min: 2000,
                    max: 6536
                }),
                rgb: false,
            })
        );

        // What it's doing.
        let mut reports = Vec::new();
        while reports.len() < 5 {
            match events.recv().await {
                Some(Event::Reported { report, .. }) => reports.push(*report),
                other => panic!("expected a state report, got {other:?}"),
            }
        }
        let lamp_state = reports
            .iter()
            .find(|r| r.unique_id == lamp.unique_id)
            .expect("the lamp reported");
        let Some(State::Light(light)) = &lamp_state.state else {
            panic!("the lamp reports a light state");
        };
        assert!(!light.on);
        assert_eq!(light.brightness, Some(128), "0.5 of 255");
        assert_eq!(light.color_temp_kelvin, Some(2703), "370 mireds");
        assert_eq!(
            lamp_state.caused_by, None,
            "nobody asked for it; the device just said so"
        );

        // Doing what it's told, and saying who asked.
        let (incoming, context, _answer) = call(
            lamp.unique_id.as_str(),
            Service::LightTurnOn(LightTurnOn {
                brightness: Some(255),
                ..Default::default()
            }),
        );
        calls_tx.send(incoming).await.expect("the task is running");

        let mut answered = None;
        for _ in 0..10 {
            match events.recv().await {
                Some(Event::Reported { report, .. }) if report.unique_id == lamp.unique_id => {
                    answered = Some(*report);
                    break;
                }
                Some(_) => continue,
                None => break,
            }
        }
        let answered = answered.expect("the lamp reported what the command did");
        assert_eq!(
            answered.caused_by,
            Some(context),
            "the change traces back to the command"
        );
        let Some(State::Light(light)) = &answered.state else {
            panic!("the lamp reports a light state");
        };
        assert!(light.on, "it was told to turn on");

        {
            let sent = commanded.lock().expect("not poisoned");
            assert_eq!(sent.lights.len(), 1);
            assert!(sent.lights[0].state, "the device was told to turn on");
            assert!(sent.lights[0].has_brightness);
            assert!(
                (sent.lights[0].brightness - 1.0).abs() < f32::EPSILON,
                "255 of 255"
            );
        }

        // A setting: the number is set, and its new value comes back as the answer.
        let timeout = entities
            .iter()
            .find(|e| matches!(e.capabilities, Capabilities::Number(_)))
            .expect("the timeout is described");
        assert_eq!(
            reports
                .iter()
                .find(|r| r.unique_id == timeout.unique_id)
                .and_then(|r| r.state.clone()),
            Some(State::Number(irori_protocol::types::NumberState {
                value: 60.0
            }))
        );
        let (incoming, context, _answer) = call(
            timeout.unique_id.as_str(),
            Service::NumberSetValue(irori_protocol::types::NumberSetValue { value: 120.0 }),
        );
        calls_tx.send(incoming).await.expect("the task is running");
        let mut answered = None;
        for _ in 0..10 {
            match events.recv().await {
                Some(Event::Reported { report, .. }) if report.unique_id == timeout.unique_id => {
                    answered = Some(*report);
                    break;
                }
                Some(_) => continue,
                None => break,
            }
        }
        let answered = answered.expect("the timeout reported its new value");
        assert_eq!(answered.caused_by, Some(context));
        assert_eq!(
            answered.state,
            Some(State::Number(irori_protocol::types::NumberState {
                value: 120.0
            }))
        );
        assert_eq!(
            commanded.lock().expect("not poisoned").numbers[0].state,
            120.0
        );

        // Stopping: dropping the command channel ends the task.
        drop(calls_tx);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the task stops when the protocol does")
            .expect("it stops without panicking");
    }

    /// A board the owner named as a Bluetooth proxy is listened through, and what it hears comes
    /// back as adverts; one nobody named isn't touched, so Home Assistant keeps it.
    #[tokio::test]
    async fn a_named_proxy_is_listened_through_and_an_unnamed_one_left_alone() {
        let (address, asked) = fake_device::start().await;
        let (events_tx, mut events) = mpsc::channel(64);
        let (_calls_tx, calls_rx) = mpsc::channel(8);
        let wanted = Wanted::new(&["fake".to_owned()]);
        let task = tokio::spawn(run(
            Connection { id: 1, address },
            None,
            wanted,
            events_tx,
            calls_rx,
            mpsc::channel(1).1,
        ));
        let mut proxy = None;
        let mut heard = None;
        while proxy.is_none() || heard.is_none() {
            match events.recv().await.expect("the device task is running") {
                Event::Proxy { proxy: said, .. } => proxy = Some(said),
                Event::Adverts { adverts, .. } => heard = Some(adverts),
                _ => {}
            }
        }
        let proxy = proxy.expect("said");
        assert_eq!(proxy.name, "Fake device");
        assert_eq!(proxy.host.as_deref(), Some("fake.local"));
        let heard = heard.expect("heard");
        assert_eq!(heard[0].address, fake_device::HEARD);
        assert_eq!(
            asked.lock().expect("not poisoned").bluetooth,
            [bluetooth::SUBSCRIBE_RAW]
        );
        task.abort();

        let (address, asked) = fake_device::start().await;
        let (events_tx, mut events) = mpsc::channel(64);
        let (_calls_tx, calls_rx) = mpsc::channel(8);
        let task = tokio::spawn(run(
            Connection { id: 2, address },
            None,
            Wanted::new(&["kitchen-proxy".to_owned()]),
            events_tx,
            calls_rx,
            mpsc::channel(1).1,
        ));
        assert!(matches!(events.recv().await, Some(Event::Arrived { .. })));
        // Its states come next; a subscription would have been sent before them.
        let _ = tokio::time::timeout(Duration::from_millis(200), events.recv()).await;
        assert!(asked.lock().expect("not poisoned").bluetooth.is_empty());
        task.abort();
    }

    /// A Bluetooth connection over a real socket: opened, written to, its notification heard,
    /// and closed, while the board's own events go on.
    #[tokio::test]
    async fn a_bluetooth_device_is_reached_through_the_board() {
        use irori_protocol::{Incoming, host};
        use serde_json::json;

        let (address, _) = fake_device::start().await;
        let (events_tx, mut events) = mpsc::channel(64);
        let (_calls_tx, calls_rx) = mpsc::channel(8);
        let (jobs, jobs_rx) = mpsc::channel(8);
        let task = tokio::spawn(run(
            Connection { id: 1, address },
            None,
            Wanted::new(&["fake".to_owned()]),
            events_tx,
            calls_rx,
            jobs_rx,
        ));
        while !matches!(events.recv().await, Some(Event::Proxy { .. })) {}
        let drain = tokio::spawn(async move { while events.recv().await.is_some() {} });

        let ask = async |method: &str, mut params: serde_json::Value| {
            let (mut ctx, host) = host::connect();
            if method != gatt::CONNECT {
                params["connection"] = json!("fake/1/1");
            }
            let (incoming, answer) = host::incoming_ask("ecoflow".into(), method.into(), params);
            host.actions.send(incoming).await.expect("sent");
            let Some(Incoming::Ask(ask)) = ctx.next().await else {
                panic!("an ask");
            };
            let job = if method == gatt::CONNECT {
                gatt::Job::Connect {
                    id: "fake/1/1".into(),
                    address: fake_device::HEARD,
                    address_type: 1,
                    ask,
                }
            } else {
                gatt::Job::Use(ask)
            };
            jobs.send(job).await.expect("the task is running");
            tokio::time::timeout(Duration::from_secs(5), answer)
                .await
                .expect("in time")
                .expect("answered")
        };
        let write = "00000002-0000-1000-8000-00805f9b34fb";
        let notify = "00000003-0000-1000-8000-00805f9b34fb";
        let opened = ask(gatt::CONNECT, json!({})).await.expect("connected");
        assert_eq!(opened["mtu"], 247);
        let heard = json!({ "characteristic": notify });
        let first = ask(gatt::NOTIFICATIONS, heard).await.expect("subscribed");
        assert_eq!(first, json!({ "cursor": 0, "values": [] }));
        let data = json!({ "characteristic": write, "data": "0102ff" });
        ask(gatt::WRITE, data).await.expect("written");
        let heard = json!({ "characteristic": notify, "since": 0, "wait_ms": 5000 });
        let heard = ask(gatt::NOTIFICATIONS, heard).await.expect("heard");
        assert_eq!(heard, json!({ "cursor": 1, "values": ["ff0201"] }));
        ask(gatt::DISCONNECT, json!({})).await.expect("closed");
        let data = json!({ "characteristic": write, "data": "01" });
        assert!(ask(gatt::WRITE, data).await.is_err(), "it is closed");
        task.abort();
        drain.abort();
    }

    /// A command for a device that isn't answering is refused with a reason. Dropping it would
    /// reach the caller as "the protocol dropped the call", which says nothing useful.
    #[tokio::test]
    async fn a_command_for_a_device_that_is_away_is_refused_not_dropped() {
        // Nothing listens on port 1, so the task stays in its retry loop.
        let address: SocketAddr = "127.0.0.1:1".parse().expect("a valid address");
        let (events_tx, mut events) = mpsc::channel(8);
        let (calls_tx, calls_rx) = mpsc::channel(8);
        let connection = Connection { id: 1, address };
        let task = tokio::spawn(run(
            connection,
            None,
            Wanted::default(),
            events_tx,
            calls_rx,
            mpsc::channel(1).1,
        ));

        match events.recv().await {
            Some(Event::Unreachable { connection: at, .. }) => assert_eq!(at.address, address),
            other => panic!("expected an unreachable device, got {other:?}"),
        }

        let (incoming, _, answer) = call("light.somewhere", Service::LightTurnOff);
        calls_tx.send(incoming).await.expect("the task is running");
        let answered = tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .expect("the call is answered rather than left hanging")
            .expect("the call is answered rather than dropped");
        let Err(error) = answered else {
            panic!("a device that is not there cannot have done it");
        };
        assert_eq!(error.code, irori_protocol::ServiceErrorCode::Unavailable);

        drop(calls_tx);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the task stops when the protocol does")
            .expect("it stops without panicking");
    }
}
