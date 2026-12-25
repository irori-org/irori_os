//! EcoFlow River 3 and River 3 Plus power stations, over Bluetooth, without EcoFlow's cloud.
//!
//! One device is one power station, keyed by its serial number. Irori connects to those the owner
//! lists, with this machine's adapter or through an ESPHome Bluetooth proxy (whichever hears the
//! station best), logs in, and stays connected: the station then sends what changes, about once a
//! second.
//!
//! A station takes one connection at a time. One that's found and not listed is left alone, and
//! shown as waiting for its owner.
//!
//! A command is sent once and never repeated. It succeeds when the station reports the new value.

mod curve;
mod key;
mod link;
mod map;
mod model;
mod network;
mod radio;
mod session;
pub mod settings;
mod station;
mod wire;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use irori_protocol::bluetooth::{Advert, Adverts, Proxy};
use irori_protocol::{
    Asker, AvailabilityTarget, Health, IncomingCall, Protocol, ProtocolContext, ProtocolError,
    ServiceError,
};
use irori_types::{
    Availability, Connection, ConnectionKind, ContextId, DeviceDescription, EntityDescription,
    Name, StateReport, UniqueId, Waiting,
};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::key::KeyTable;
use crate::link::Route;
use crate::model::{COMPANY, Readings};
use crate::radio::Radio;
use crate::session::Refusal;
use crate::settings::{Serial, Settings};
use crate::station::{Command, Heard, Login, Said, Station};

/// The EcoFlow protocol.
#[derive(Debug)]
pub struct EcoFlow;

impl Protocol for EcoFlow {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let config = std::env::var_os("IRORI_CONFIG_DIR").map(PathBuf::from);
        drive(settings, ctx, config, Timing::REAL).await
    }
}

/// How long things take. Tests shorten them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// Between asking what the proxies heard, while there are any.
    pub poll: Duration,
    /// The same while there are none.
    pub idle: Duration,
    /// A way to a station is used while it was heard within this.
    pub heard: Duration,
    /// Until the first try after a connection was lost; doubled each time, up to the longest.
    pub retry: Duration,
    pub longest_retry: Duration,
    /// A connection that lasted this long starts the retries over.
    pub steady: Duration,
    pub tick: Duration,
    /// Between answers to a station that asks for the time.
    pub clock: Duration,
    /// For a station to report a change that was asked for.
    pub confirm: Duration,
    /// A station that sends nothing for this long is gone.
    pub silent: Duration,
    /// How long a station may be looked for before it's reported as missing, and how often the
    /// rest is looked over.
    pub check: Duration,
    /// The time. Tests fix it.
    pub now: fn() -> Timestamp,
}

impl Timing {
    const REAL: Timing = Timing {
        poll: Duration::from_secs(2),
        idle: Duration::from_secs(60),
        heard: Duration::from_secs(60),
        retry: Duration::from_secs(5),
        longest_retry: Duration::from_secs(300),
        steady: Duration::from_secs(120),
        tick: Duration::from_millis(500),
        clock: Duration::from_secs(30),
        // The core waits 10 seconds for a command.
        confirm: Duration::from_secs(8),
        silent: Duration::from_secs(90),
        check: Duration::from_secs(30),
        now: Timestamp::now,
    };
}

/// For the stations to close their connections when the extension stops. The core gives 5.
const STOP_WITHIN: Duration = Duration::from_secs(4);
/// Stations shown as found. Anyone near can advertise any serial number, so there's a limit.
const MAX_FOUND: usize = 32;
/// Commands waiting for one station.
const COMMANDS: usize = 8;

/// What is heard around the home.
#[derive(Debug)]
enum Air {
    Radio(Radio),
    Proxies(Result<(Vec<Proxy>, Vec<Advert>), String>),
}

/// Where a station's connection stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Standing {
    /// Not heard yet, or not connected yet.
    Looking,
    Connected,
    Lost(String),
    Refused(Refusal),
}

#[derive(Debug)]
struct Known {
    /// The ways it was heard, by proxy (`None` is this machine's adapter).
    ways: BTreeMap<Option<String>, Heard>,
    routes: watch::Sender<Vec<Heard>>,
    commands: mpsc::Sender<Command>,
    task: tokio::task::JoinHandle<()>,
    standing: Standing,
    /// The way of the last connection. The outer `None` is no connection yet.
    connected_by: Option<Option<String>>,
    readings: Readings,
    /// The entities the core knows.
    described: BTreeSet<&'static str>,
    available: bool,
}

struct World {
    ctx: ProtocolContext,
    settings: Settings,
    config: Option<PathBuf>,
    timing: Timing,
    began: Instant,
    /// Why no login is possible.
    no_login: Option<String>,
    stations: BTreeMap<Serial, Known>,
    /// Stations heard and not listed.
    found: BTreeSet<Serial>,
    proxies: Vec<Proxy>,
    /// Why the adapter can't be used, once it said so.
    radio_failed: Option<String>,
    proxies_failed: Option<String>,
    health: Option<Health>,
    said: mpsc::Sender<(Serial, Said)>,
}

pub(crate) async fn drive(
    settings: Settings,
    ctx: ProtocolContext,
    config: Option<PathBuf>,
    timing: Timing,
) -> Result<(), ProtocolError> {
    let (said, mut hears) = mpsc::channel(64);
    let (air, mut heard) = mpsc::channel(64);
    // Nothing is listened for until there's an account: an extension just installed leaves the
    // adapter alone.
    let mut listeners = tokio::task::JoinSet::new();
    if settings.user_id.is_some() {
        if settings.bluetooth {
            let number = usize::from(settings.bluetooth_adapter);
            let (radio, mut from) = mpsc::channel(64);
            listeners.spawn(radio::keep_listening(number, radio));
            let air = air.clone();
            listeners.spawn(async move {
                while let Some(news) = from.recv().await {
                    if air.send(Air::Radio(news)).await.is_err() {
                        return;
                    }
                }
            });
        }
        if settings.bluetooth_proxies {
            listeners.spawn(ask_proxies(ctx.asker(), air, timing));
        }
    }
    let mut world = World {
        ctx,
        settings,
        config,
        timing,
        began: Instant::now(),
        no_login: None,
        stations: BTreeMap::new(),
        found: BTreeSet::new(),
        proxies: Vec::new(),
        radio_failed: None,
        proxies_failed: None,
        health: None,
        said,
    };
    let mut check = tokio::time::interval(timing.check);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            call = world.ctx.next_call() => {
                let Some(call) = call else { break };
                world.command(call);
            }
            Some((serial, said)) = hears.recv() => world.hear(&serial, said).await,
            Some(news) = heard.recv() => world.listen(news).await,
            // The first tick is now.
            _ = check.tick() => world.start_stations().await,
        }
        world.report_health().await;
    }
    listeners.abort_all();
    // A station with something left to say stops at once.
    drop(hears);
    world.stop().await;
    Ok(())
}

/// Asks ESPHome what its proxies hear, until `air` closes.
async fn ask_proxies(asker: Asker, air: mpsc::Sender<Air>, timing: Timing) {
    let mut adverts = Adverts::new(asker, &[COMPANY], &[]);
    loop {
        let news = adverts.next().await;
        let wait = match &news {
            Ok((proxies, _)) if proxies.iter().any(|proxy| proxy.online) => timing.poll,
            _ => timing.idle,
        };
        if air.send(Air::Proxies(news)).await.is_err() {
            return;
        }
        tokio::time::sleep(wait).await;
    }
}

impl World {
    /// Starts a task for each station listed, once there's all a login needs. The key table may
    /// be put in place later, so this is tried again.
    async fn start_stations(&mut self) {
        let Some(user) = self.settings.user_id.clone() else {
            return;
        };
        if !self.stations.is_empty() || self.settings.stations.is_empty() {
            return;
        }
        let table = match &self.config {
            Some(config) => {
                let file = key::path(config);
                tokio::task::spawn_blocking(move || KeyTable::read(&file))
                    .await
                    .unwrap_or_else(|error| Err(error.to_string()))
            }
            None => Err("Irori did not provide its configuration directory".to_owned()),
        };
        let table = match table {
            Ok(table) => table,
            Err(why) => {
                self.no_login = Some(why);
                return;
            }
        };
        if !table.known {
            tracing::warn!("the key table is not the one known power stations use");
        }
        self.no_login = None;
        self.began = Instant::now();
        let zone = self
            .ctx
            .place()
            .await
            .ok()
            .and_then(|home| home.time_zone)
            .and_then(|zone| TimeZone::get(zone.as_str()).ok())
            .unwrap_or(TimeZone::UTC);
        let login = Arc::new(Login { table, user });
        for serial in self.settings.stations.clone() {
            let (routes, routes_rx) = watch::channel(Vec::new());
            let (commands, commands_rx) = mpsc::channel(COMMANDS);
            let station = Station {
                serial: serial.clone(),
                login: login.clone(),
                asker: self.ctx.asker(),
                zone: zone.clone(),
                timing: self.timing,
                routes: routes_rx,
                commands: commands_rx,
                out: self.said.clone(),
            };
            let known = Known {
                ways: BTreeMap::new(),
                routes,
                commands,
                task: tokio::spawn(station.run()),
                standing: Standing::Looking,
                connected_by: None,
                readings: Readings::default(),
                described: BTreeSet::new(),
                available: false,
            };
            self.stations.insert(serial, known);
        }
    }

    async fn listen(&mut self, news: Air) {
        match news {
            Air::Radio(Radio::Listening) => self.radio_failed = None,
            Air::Radio(Radio::Failed(why)) => {
                if self.radio_failed.as_ref() != Some(&why) {
                    tracing::info!("{why}");
                }
                self.radio_failed = Some(why);
            }
            Air::Radio(Radio::Heard {
                serial,
                nearby,
                rssi,
            }) => {
                let heard = Heard {
                    route: Route::Radio(nearby),
                    rssi: rssi.map(i32::from),
                    at: Instant::now(),
                };
                self.heard_station(&serial, heard).await;
            }
            Air::Proxies(Ok((proxies, adverts))) => {
                self.proxies_failed = None;
                let changed = self.proxies != proxies;
                self.proxies = proxies;
                for advert in adverts {
                    let serial = advert.manufacturer.get(&COMPANY);
                    let Some(serial) = serial.and_then(|data| model::serial_of(data)) else {
                        continue;
                    };
                    let able = self
                        .proxies
                        .iter()
                        .any(|p| p.device == advert.proxy && p.online && p.connects);
                    let heard = Heard {
                        route: Route::Proxy {
                            proxy: advert.proxy.clone(),
                            address: advert.address.clone(),
                        },
                        rssi: Some(advert.rssi),
                        at: Instant::now()
                            .checked_sub(advert.age)
                            .unwrap_or_else(Instant::now),
                    };
                    if able {
                        self.heard_station(serial, heard).await;
                    }
                }
                if changed {
                    self.draw().await;
                }
            }
            Air::Proxies(Err(why)) => {
                if self.proxies_failed.as_ref() != Some(&why) {
                    // Expected when ESPHome isn't installed: not a warning.
                    tracing::info!("ESPHome Bluetooth proxies are unavailable: {why}");
                }
                self.proxies_failed = Some(why);
            }
        }
    }

    async fn heard_station(&mut self, serial: &str, heard: Heard) {
        let Ok(serial) = serial.parse::<Serial>() else {
            return;
        };
        if let Some(known) = self.stations.get_mut(&serial) {
            let way = heard.route.proxy().map(str::to_owned);
            known.ways.insert(way, heard);
            let mut ways: Vec<Heard> = known.ways.values().cloned().collect();
            ways.sort_by_key(|way| std::cmp::Reverse(way.rssi.unwrap_or(i32::MIN)));
            known.routes.send_replace(ways);
        } else if !self.settings.stations.contains(&serial)
            && self.found.len() < MAX_FOUND
            && self.found.insert(serial)
        {
            let waiting = self.found.iter().filter_map(|serial| {
                Some(Waiting {
                    unique_id: serial.unique_id()?,
                    name: Name::try_from(serial.model().name()).ok()?,
                    reason: format!(
                        "To connect, add serial number {} to Power stations in the EcoFlow settings. While Irori is connected, the EcoFlow app and Home Assistant cannot use Bluetooth with it",
                        serial.as_str()
                    ),
                    secret: None,
                })
            });
            self.ctx.set_waiting(waiting.collect()).await;
        }
    }

    async fn hear(&mut self, serial: &Serial, said: Said) {
        let Some(known) = self.stations.get_mut(serial) else {
            return;
        };
        match said {
            Said::Connected { proxy } => {
                tracing::info!("connected to power station …{}", serial.short());
                known.standing = Standing::Connected;
                known.connected_by = Some(proxy);
                self.draw().await;
            }
            Said::Readings {
                readings,
                caused_by,
            } => self.report(serial, readings, caused_by).await,
            Said::Lost(why) => {
                known.standing = Standing::Lost(why);
                self.unavailable(serial).await;
            }
            Said::Refused(refusal) => {
                tracing::warn!("power station …{}: {refusal}", serial.short());
                known.standing = Standing::Refused(refusal);
                self.unavailable(serial).await;
            }
        }
    }

    async fn unavailable(&mut self, serial: &Serial) {
        let Some(known) = self.stations.get_mut(serial) else {
            return;
        };
        if std::mem::take(&mut known.available)
            && let Some(id) = serial.unique_id()
        {
            let target = AvailabilityTarget::Device(id);
            let _ = self
                .ctx
                .set_availability(target, Availability::Unavailable)
                .await;
        }
    }

    /// Describes what's new in the station, and reports what changed.
    async fn report(&mut self, serial: &Serial, new: Readings, caused_by: Option<ContextId>) {
        let (Some(known), Some(device_id)) = (self.stations.get_mut(serial), serial.unique_id())
        else {
            return;
        };
        let model = serial.model().name();
        let entities = map::entities(&new);
        if known.described.is_empty() {
            let Ok(name) = Name::try_from(model) else {
                return;
            };
            let device = DeviceDescription {
                unique_id: device_id.clone(),
                name,
                manufacturer: Some("EcoFlow".into()),
                model: Some(model.to_owned()),
                sw_version: None,
                hw_version: None,
                serial_number: Some(serial.as_str().to_owned()),
                suggested_area: None,
                via_device_unique_id: None,
                // What Home Assistant knows it by too, so the two are matched.
                connections: Connection::new(ConnectionKind::Serial, serial.as_str())
                    .into_iter()
                    .collect(),
            };
            if self.ctx.describe_device(device).await.is_err() {
                tracing::warn!("power station …{} couldn't be added", serial.short());
                return;
            }
        }
        let mut fresh = !known.available;
        for entity in &entities {
            let Some(unique_id) = entity_id(serial, entity.key) else {
                continue;
            };
            if known.described.contains(entity.key) {
                continue;
            }
            let description = EntityDescription {
                room_of: None,
                unique_id,
                name: Name::try_from(entity.name).ok(),
                device_unique_id: Some(device_id.clone()),
                suggested_object_id: None,
                capabilities: entity.capabilities.clone(),
                entity_category: entity.category,
                description: None,
                table: None,
            };
            if self.ctx.describe_entity(description).await.is_ok() {
                known.described.insert(entity.key);
                fresh = true;
            } else {
                tracing::warn!("the entity `{}` couldn't be added", entity.key);
            }
        }
        if !known.available {
            known.available = true;
            let target = AvailabilityTarget::Device(device_id);
            let _ = self
                .ctx
                .set_availability(target, Availability::Available)
                .await;
        }
        for entity in entities {
            let state = map::state(entity.key, &new);
            if state.is_none() || (!fresh && state == map::state(entity.key, &known.readings)) {
                continue;
            }
            let Some(unique_id) = entity_id(serial, entity.key) else {
                continue;
            };
            self.ctx.report_state(StateReport {
                unique_id,
                state,
                attributes: BTreeMap::new(),
                caused_by: caused_by.clone(),
                replayed: false,
            });
        }
        known.readings = new;
    }

    /// Hands a call to its station, which answers it.
    fn command(&self, call: IncomingCall) {
        let id = call.call.unique_id.to_string();
        let found = id.split_once(':').and_then(|(serial, key)| {
            let serial = serial.parse::<Serial>().ok()?;
            Some((self.stations.get(&serial)?, key))
        });
        let Some((known, key)) = found else {
            return call.reply(Err(ServiceError::unavailable(
                "this power station is not in the EcoFlow settings",
            )));
        };
        let change = match map::change(key, &call.call.service) {
            Ok(change) => change,
            Err(why) => return call.reply(Err(ServiceError::failed(why))),
        };
        match known.commands.try_send((change, call)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full((_, call))) => {
                call.reply(Err(ServiceError::unavailable(
                    "too many commands are waiting for the power station",
                )));
            }
            Err(mpsc::error::TrySendError::Closed((_, call))) => {
                call.reply(Err(ServiceError::unavailable(
                    "not connected to the power station",
                )));
            }
        }
    }

    async fn draw(&self) {
        let drawn: Vec<network::Drawn<'_>> = self
            .stations
            .iter()
            .filter_map(|(serial, known)| {
                let way = known.connected_by.as_ref()?;
                Some(network::Drawn {
                    serial,
                    proxy: way.as_deref(),
                    rssi: known.ways.get(way).and_then(|heard| heard.rssi),
                })
            })
            .collect();
        let maps = if drawn.is_empty() {
            Vec::new()
        } else {
            vec![network::draw(&drawn, &self.proxies)]
        };
        self.ctx.set_networks(maps).await;
    }

    /// What keeps the extension from working as it should, most basic first.
    fn trouble(&self) -> Option<String> {
        if self.settings.user_id.is_none() {
            return Some("Enter the user ID of the EcoFlow account in the settings".to_owned());
        }
        if self.settings.stations.is_empty() {
            return Some(
                "Add the serial number of a power station to Power stations in the settings"
                    .to_owned(),
            );
        }
        if let Some(why) = &self.no_login {
            return Some(why.clone());
        }
        let missing = |known: &Known| match &known.standing {
            Standing::Connected => None,
            Standing::Looking if self.began.elapsed() < self.timing.check => None,
            Standing::Looking => Some(self.not_found()),
            Standing::Lost(why) => Some(why.clone()),
            Standing::Refused(refusal) => Some(refusal.to_string()),
        };
        let missing: Vec<String> = self
            .stations
            .iter()
            .filter_map(|(serial, known)| {
                let why = missing(known)?;
                Some(format!(
                    "{} …{}: {why}",
                    serial.model().name(),
                    serial.short()
                ))
            })
            .collect();
        (!missing.is_empty()).then(|| missing.join(". "))
    }

    /// Why a station wasn't heard: usually there's nothing to hear it with.
    fn not_found(&self) -> String {
        let able = |proxy: &&Proxy| proxy.online && proxy.connects;
        let radio = self.settings.bluetooth && self.radio_failed.is_none();
        if radio || self.proxies.iter().any(|proxy| able(&proxy)) {
            return "not found over Bluetooth. Another app may be connected to it".to_owned();
        }
        if self.proxies.iter().any(|proxy| proxy.online) {
            return "the ESPHome Bluetooth proxies do not allow connections. Update the ESPHome extension, and set `active: true` in the proxy's configuration".to_owned();
        }
        match (&self.radio_failed, &self.proxies_failed) {
            (Some(why), _) => why.clone(),
            (None, Some(why)) => format!("ESPHome Bluetooth proxies are unavailable: {why}"),
            (None, None) => "there is no Bluetooth adapter or proxy to connect with".to_owned(),
        }
    }

    async fn report_health(&mut self) {
        let health = self.trouble().map_or(Health::Running, Health::Degraded);
        if self.health.as_ref() != Some(&health) {
            self.ctx.set_health(health.clone()).await;
            self.health = Some(health);
        }
    }

    /// Has every station close its connection, so other apps can use it.
    async fn stop(self) {
        drop(self.said);
        let tasks: Vec<_> = self
            .stations
            .into_values()
            .map(|known| known.task)
            .collect();
        let stopped = async {
            for task in tasks {
                let _ = task.await;
            }
        };
        let _ = tokio::time::timeout(STOP_WITHIN, stopped).await;
    }
}

fn entity_id(serial: &Serial, key: &str) -> Option<UniqueId> {
    UniqueId::try_from(format!("{}:{key}", serial.as_str())).ok()
}
