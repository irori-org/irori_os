//! EcoFlow River 3 and River 3 Plus power stations, over Bluetooth, without EcoFlow's cloud
//! but for one sign-in (`signin`).
//!
//! One device is one power station, keyed by its serial number. Irori connects to those the owner
//! added to the home, with this machine's adapter or through an ESPHome Bluetooth proxy (whichever hears the
//! station best), logs in, and stays connected: the station then sends what changes, about once a
//! second.
//!
//! A station takes one connection at a time, so one that's found and not in the home is described
//! and left alone. Removing it from the home ends its connection.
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
mod signin;
mod station;
mod wire;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use irori_protocol::bluetooth::{Advert, Adverts, Proxy};
use irori_protocol::{
    ActionAnswer, Asker, AvailabilityTarget, Health, Incoming, IncomingAction, IncomingCall,
    Protocol, ProtocolContext, ProtocolError, ServiceError,
};
use irori_types::{
    Availability, Capabilities, Connection, ConnectionKind, ContextId, DeviceDescription,
    EntityDescription, Name, ProtocolId, StateReport, UniqueId,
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
use crate::settings::{Serial, Settings, UserId};
use crate::signin::SignIn;
use crate::station::{Command, Heard, Login, Said, Station};

/// The EcoFlow protocol.
#[derive(Debug)]
pub struct EcoFlow;

impl Protocol for EcoFlow {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let sign_in = SignIn::new()
            .map_err(|error| ProtocolError::new(format!("cannot use HTTPS: {error}")))?;
        drive(settings, ctx, KeyTable::ECOFLOW, Timing::REAL, sign_in).await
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
    /// How long a command may wait for earlier ones to be sent.
    pub fresh: Duration,
    /// Between answers to a station that asks for the time.
    pub clock: Duration,
    /// For a station to report a change, from when the command arrived.
    pub confirm: Duration,
    /// After something was sent, for reading what the station sent meanwhile.
    pub catch_up: Duration,
    /// A station that sends nothing for this long is gone.
    pub silent: Duration,
    /// How long a station may be looked for before it's reported as missing, and how often the
    /// rest is looked over.
    pub check: Duration,
    /// Between looking which stations are in the home, while one was found lately that isn't.
    pub look: Duration,
    /// The same otherwise.
    pub look_idle: Duration,
    /// How long after it was found a station counts as found lately, and how long after it was
    /// last heard it's no longer offered.
    pub offered: Duration,
    /// The time. Tests fix it.
    pub now: fn() -> Timestamp,
}

impl Timing {
    pub(crate) const REAL: Timing = Timing {
        poll: Duration::from_secs(2),
        idle: Duration::from_secs(10),
        heard: Duration::from_secs(60),
        retry: Duration::from_secs(5),
        longest_retry: Duration::from_secs(300),
        steady: Duration::from_secs(120),
        fresh: Duration::from_secs(5),
        clock: Duration::from_secs(30),
        // The core waits 10 seconds for a command.
        confirm: Duration::from_secs(8),
        catch_up: Duration::from_secs(1),
        silent: Duration::from_secs(90),
        check: Duration::from_secs(30),
        look: Duration::from_secs(2),
        look_idle: Duration::from_secs(15),
        offered: Duration::from_secs(600),
        now: Timestamp::now,
    };
}

/// For the stations to close their connections when the extension stops. The core gives 5.
const STOP_WITHIN: Duration = Duration::from_secs(4);
/// Stations offered as found. Anyone near can advertise any serial number, so there's a limit.
const MAX_FOUND: usize = 32;
/// Commands waiting for one station.
const COMMANDS: usize = 8;

const SIGN_IN: &str = "sign_in";
const SIGN_OUT: &str = "sign_out";
/// Where the user ID of the account is kept once signed in.
const ACCOUNT: &str = "account";
/// Where the serial numbers of the stations in the home are kept: they are described again when
/// the extension starts, heard or not.
const ADDED: &str = "stations";
/// The entity that says whether its station is in the home.
const BATTERY: &str = "battery";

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

/// A station heard, or in the home.
#[derive(Debug)]
struct Known {
    /// The ways it was heard, by proxy (`None` is this machine's adapter).
    ways: BTreeMap<Option<String>, Heard>,
    /// When it was first and last heard. The start of the extension for one not heard yet.
    found: Instant,
    heard: Instant,
    /// Only for a station in the home, while there's an account to log in with.
    link: Option<Running>,
    readings: Readings,
    /// The entities the core knows, as they were last described.
    described: BTreeMap<&'static str, Capabilities>,
    available: bool,
}

/// The task that connects to a station. It ends, and closes the connection, when this is dropped.
#[derive(Debug)]
struct Running {
    routes: watch::Sender<Vec<Heard>>,
    commands: mpsc::Sender<Command>,
    task: tokio::task::JoinHandle<()>,
    since: Instant,
    standing: Standing,
    /// The way of the last connection. The outer `None` is no connection yet.
    connected_by: Option<Option<String>>,
}

impl Known {
    fn new() -> Self {
        Self {
            ways: BTreeMap::new(),
            found: Instant::now(),
            heard: Instant::now(),
            link: None,
            readings: Readings::default(),
            described: BTreeMap::new(),
            available: false,
        }
    }

    /// The ways it was heard, best first.
    fn ways(&self) -> Vec<Heard> {
        let mut ways: Vec<Heard> = self.ways.values().cloned().collect();
        ways.sort_by_key(|way| std::cmp::Reverse(way.rssi.unwrap_or(i32::MIN)));
        ways
    }
}

struct World {
    ctx: ProtocolContext,
    settings: Settings,
    table: KeyTable,
    timing: Timing,
    protocol: ProtocolId,
    /// The user ID of the account signed in to.
    signed_in: Option<UserId>,
    sign_in: SignIn,
    /// A sign-in going on. One at a time.
    signing: Option<tokio::task::JoinHandle<()>>,
    signed: mpsc::Sender<(IncomingAction, Result<UserId, String>)>,
    /// What listens for stations. Nothing does until there's an account: an extension just
    /// installed leaves the adapter alone.
    listeners: tokio::task::JoinSet<()>,
    air: mpsc::Sender<Air>,
    began: Instant,
    stations: BTreeMap<Serial, Known>,
    /// Those in the home.
    added: BTreeSet<Serial>,
    /// Tasks of stations that left the home, closing their connection.
    ending: Vec<tokio::task::JoinHandle<()>>,
    proxies: Vec<Proxy>,
    /// The first letters of serial numbers heard of EcoFlow devices of other models.
    unsupported: BTreeSet<String>,
    /// Why the adapter can't be used, once it said so.
    radio_failed: Option<String>,
    proxies_failed: Option<String>,
    health: Option<Health>,
    offered: Option<Vec<String>>,
    said: mpsc::Sender<(Serial, Said)>,
}

pub(crate) async fn drive(
    settings: Settings,
    ctx: ProtocolContext,
    table: KeyTable,
    timing: Timing,
    sign_in: SignIn,
) -> Result<(), ProtocolError> {
    let (said, mut hears) = mpsc::channel(64);
    let (air, mut heard) = mpsc::channel(64);
    let (signed, mut signs) = mpsc::channel(1);
    let protocol = ProtocolId::try_from("ecoflow")
        .map_err(|_| ProtocolError::new("the extension's id is not valid"))?;
    let mut world = World {
        ctx,
        settings,
        table,
        timing,
        protocol,
        signed_in: None,
        sign_in,
        signing: None,
        signed,
        listeners: tokio::task::JoinSet::new(),
        air,
        began: Instant::now(),
        stations: BTreeMap::new(),
        added: BTreeSet::new(),
        ending: Vec::new(),
        proxies: Vec::new(),
        unsupported: BTreeSet::new(),
        radio_failed: None,
        proxies_failed: None,
        health: None,
        offered: None,
        said,
    };
    world.remember().await;
    world.look().await;
    world.start_listening();
    let mut check = tokio::time::interval(timing.check);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut looked = Instant::now();
    loop {
        world.report_health().await;
        world.offer_actions().await;
        let look = looked + world.look_every();
        tokio::select! {
            incoming = world.ctx.next() => {
                match incoming {
                    None => break,
                    Some(Incoming::Call(call)) => world.command(call),
                    Some(Incoming::Action(action)) => world.act(action).await,
                    // The manifest asks for nothing else. What's dropped is answered as failed.
                    Some(_) => {}
                }
            }
            Some((serial, said)) = hears.recv() => world.hear(&serial, said).await,
            Some(news) = heard.recv() => world.listen(news).await,
            Some((action, user)) = signs.recv() => world.signed_in(action, user).await,
            () = tokio::time::sleep_until(look) => {
                world.look().await;
                looked = Instant::now();
            }
            // Stations not heard for a while are reported above.
            _ = check.tick() => {}
        }
    }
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
    /// Reads what was kept: the account, and the stations in the home, which are described again.
    async fn remember(&mut self) {
        match self.ctx.load(ACCOUNT).await {
            Ok(kept) => {
                self.signed_in = kept
                    .as_ref()
                    .and_then(|kept| kept["user_id"].as_str())
                    .and_then(UserId::new);
            }
            Err(error) => tracing::warn!("the EcoFlow sign-in cannot be read: {error}"),
        }
        let kept = match self.ctx.load(ADDED).await {
            Ok(kept) => kept.and_then(|kept| serde_json::from_value::<Vec<String>>(kept).ok()),
            Err(error) => {
                tracing::warn!("the power stations cannot be read: {error}");
                None
            }
        };
        for serial in kept.unwrap_or_default() {
            if let Ok(serial) = serial.parse::<Serial>() {
                self.stations.insert(serial.clone(), Known::new());
                self.describe(&serial, &Readings::default()).await;
                self.added.insert(serial);
            }
        }
    }

    /// The account to log in with: the one signed in to, or else the one in the settings.
    fn user(&self) -> Option<&UserId> {
        self.signed_in.as_ref().or(self.settings.user_id.as_ref())
    }

    fn start_listening(&mut self) {
        if self.user().is_none() || !self.listeners.is_empty() {
            return;
        }
        if self.settings.bluetooth {
            let number = usize::from(self.settings.bluetooth_adapter);
            let (radio, mut from) = mpsc::channel(64);
            let added = self.added.iter().cloned().collect();
            self.listeners
                .spawn(radio::keep_listening(number, added, radio));
            let air = self.air.clone();
            self.listeners.spawn(async move {
                while let Some(news) = from.recv().await {
                    if air.send(Air::Radio(news)).await.is_err() {
                        return;
                    }
                }
            });
        }
        if self.settings.bluetooth_proxies {
            let asking = ask_proxies(self.ctx.asker(), self.air.clone(), self.timing);
            self.listeners.spawn(asking);
        }
    }

    /// How long until the next [`look`](Self::look): soon while someone may be adding a station.
    fn look_every(&self) -> Duration {
        let lately = self.stations.iter().any(|(serial, known)| {
            !self.added.contains(serial) && known.found.elapsed() < self.timing.offered
        });
        if lately {
            self.timing.look
        } else {
            self.timing.look_idle
        }
    }

    /// Looks which stations are in the home, and connects to those and no others.
    async fn look(&mut self) {
        // Every station is described before this, so one that isn't in the answer isn't in the
        // home.
        let home = match self.ctx.in_home(&self.protocol).await {
            Ok(home) => home,
            Err(error) => {
                tracing::warn!("cannot read which power stations are in the home: {error}");
                return;
            }
        };
        let added: BTreeSet<Serial> = self
            .stations
            .keys()
            .filter(|serial| entity_id(serial, BATTERY).is_some_and(|id| home.contains(&id)))
            .cloned()
            .collect();
        if added != self.added {
            let kept: Vec<&str> = added.iter().map(Serial::as_str).collect();
            if let Err(error) = self.ctx.store(ADDED, serde_json::json!(kept)).await {
                tracing::warn!("the power stations cannot be saved: {error}");
            }
            for gone in self.added.difference(&added) {
                if let Some(known) = self.stations.get_mut(gone) {
                    tracing::info!("power station …{} was removed", gone.short());
                    self.ending.extend(known.link.take().map(|link| link.task));
                    known.available = false;
                }
            }
            self.added = added;
            self.draw().await;
        }
        self.ending.retain(|task| !task.is_finished());
        self.connect().await;
        let stale: Vec<Serial> = self
            .stations
            .iter()
            .filter(|(serial, known)| {
                !self.added.contains(serial) && known.heard.elapsed() >= self.timing.offered
            })
            .map(|(serial, _)| serial.clone())
            .collect();
        for serial in stale {
            self.stations.remove(&serial);
            if let Some(id) = serial.unique_id() {
                let _ = self.ctx.remove_device(id).await;
            }
        }
    }

    /// Starts a task for each station in the home that has none, when there's an account.
    async fn connect(&mut self) {
        let Some(user) = self.user().cloned() else {
            return;
        };
        let waiting: Vec<Serial> = self
            .added
            .iter()
            .filter(|serial| self.stations.get(serial).is_some_and(|k| k.link.is_none()))
            .cloned()
            .collect();
        if waiting.is_empty() {
            return;
        }
        let zone = self
            .ctx
            .place()
            .await
            .ok()
            .and_then(|home| home.time_zone)
            .and_then(|zone| TimeZone::get(zone.as_str()).ok())
            .unwrap_or(TimeZone::UTC);
        let login = Arc::new(Login {
            table: self.table,
            user,
        });
        for serial in waiting {
            let Some(known) = self.stations.get_mut(&serial) else {
                continue;
            };
            let (routes, routes_rx) = watch::channel(known.ways());
            let (commands, commands_rx) = mpsc::channel(COMMANDS);
            let station = Station {
                serial,
                login: login.clone(),
                asker: self.ctx.asker(),
                zone: zone.clone(),
                timing: self.timing,
                routes: routes_rx,
                commands: commands_rx,
                out: self.said.clone(),
            };
            known.link = Some(Running {
                routes,
                commands,
                task: tokio::spawn(station.run()),
                since: Instant::now(),
                standing: Standing::Looking,
                connected_by: None,
            });
        }
    }

    /// Ends every connection, to start again with another account or none.
    async fn disconnect(&mut self) {
        let (mut closed, mut tasks) = (Vec::new(), Vec::new());
        for (serial, known) in &mut self.stations {
            if let Some(link) = known.link.take() {
                tasks.push(link.task);
                closed.push(serial.clone());
            }
        }
        // A station takes one connection, so the next login waits for these to close.
        finished(tasks).await;
        for serial in closed {
            self.unavailable(&serial).await;
        }
        self.draw().await;
    }

    async fn act(&mut self, action: IncomingAction) {
        match action.action_id.as_str() {
            SIGN_IN => {
                if self
                    .signing
                    .as_ref()
                    .is_some_and(|task| !task.is_finished())
                {
                    return action.reply(Err("Irori is already signing in".to_owned()));
                }
                let typed = |field| action.field(field).unwrap_or_default().to_owned();
                let (email, password) = (typed("email"), typed("password"));
                let (sign_in, signed) = (self.sign_in.clone(), self.signed.clone());
                // Of its own, so the stations go on meanwhile.
                self.signing = Some(tokio::spawn(async move {
                    let user = sign_in.with_password(&email, &password).await;
                    let _ = signed.send((action, user)).await;
                }));
            }
            SIGN_OUT => {
                if let Err(error) = self.ctx.forget(ACCOUNT).await {
                    return action.reply(Err(format!("the sign-in cannot be removed: {error}")));
                }
                self.change_account(None).await;
                action.reply(Ok(()));
            }
            other => {
                let why = format!("there is no action `{other}`");
                action.reply(Err(why));
            }
        }
    }

    async fn signed_in(&mut self, action: IncomingAction, user: Result<UserId, String>) {
        let user = match user {
            Ok(user) => user,
            Err(why) => return action.reply(Err(why)),
        };
        let kept = serde_json::json!({ "user_id": user.expose() });
        if let Err(error) = self.ctx.store(ACCOUNT, kept).await {
            return action.reply(Err(format!("the sign-in cannot be saved: {error}")));
        }
        tracing::info!("signed in to EcoFlow");
        self.change_account(Some(user)).await;
        action.answer(Ok(ActionAnswer::said(
            "Signed in. Power stations nearby are listed under \"+ Add device\".",
        )));
    }

    async fn change_account(&mut self, user: Option<UserId>) {
        self.signed_in = user;
        self.disconnect().await;
        if self.user().is_none() {
            self.listeners.abort_all();
            self.listeners = tokio::task::JoinSet::new();
        } else {
            self.began = Instant::now();
            self.start_listening();
            self.connect().await;
        }
    }

    /// Signing in is offered while it would help, and signing out once signed in.
    async fn offer_actions(&mut self) {
        let refused = self
            .stations
            .values()
            .filter_map(|known| known.link.as_ref())
            .any(|link| matches!(link.standing, Standing::Refused(_)));
        let mut offered = Vec::new();
        if self.signed_in.is_none() || refused {
            offered.push(SIGN_IN.to_owned());
        }
        if self.signed_in.is_some() {
            offered.push(SIGN_OUT.to_owned());
        }
        if self.offered.as_ref() != Some(&offered) {
            self.ctx.set_available_actions(offered.clone()).await;
            self.offered = Some(offered);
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
            let start: String = serial.chars().take(4).collect();
            if start.len() == 4
                && start.bytes().all(|byte| byte.is_ascii_alphanumeric())
                && self.unsupported.len() < MAX_FOUND
                && self.unsupported.insert(start.clone())
            {
                tracing::info!(
                    "found an EcoFlow device of a model that is not supported: its serial number starts with {start}"
                );
            }
            return;
        };
        if !self.stations.contains_key(&serial) {
            if self.stations.len() - self.added.len() >= MAX_FOUND {
                return;
            }
            // Offered under "+ Add device", and not connected to until it's added.
            tracing::info!("found power station …{}", serial.short());
            self.stations.insert(serial.clone(), Known::new());
            self.describe(&serial, &Readings::default()).await;
        }
        let Some(known) = self.stations.get_mut(&serial) else {
            return;
        };
        known.heard = Instant::now();
        known
            .ways
            .insert(heard.route.proxy().map(str::to_owned), heard);
        let ways = known.ways();
        if let Some(link) = &known.link {
            link.routes.send_replace(ways);
        }
    }

    async fn hear(&mut self, serial: &Serial, said: Said) {
        // One that was removed may have had something left to say.
        let Some(link) = self.stations.get_mut(serial).and_then(|k| k.link.as_mut()) else {
            return;
        };
        match said {
            Said::Connected { proxy } => {
                tracing::info!("connected to power station …{}", serial.short());
                link.standing = Standing::Connected;
                link.connected_by = Some(proxy);
                self.draw().await;
            }
            Said::Readings {
                readings,
                caused_by,
            } => self.report(serial, readings, caused_by).await,
            Said::Lost(why) => {
                link.standing = Standing::Lost(why);
                self.unavailable(serial).await;
            }
            Said::Refused(refusal) => {
                tracing::warn!("power station …{}: {refusal}", serial.short());
                link.standing = Standing::Refused(refusal);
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

    /// Describes what the core doesn't know yet of a station. Whether there was something.
    async fn describe(&mut self, serial: &Serial, new: &Readings) -> bool {
        let (Some(known), Some(device_id)) = (self.stations.get_mut(serial), serial.unique_id())
        else {
            return false;
        };
        let model = serial.model().name();
        let first = known.described.is_empty();
        if first {
            // Its label ends the same way, which tells two of a model apart.
            let Ok(name) = Name::try_from(format!("{model} ({})", serial.short())) else {
                return false;
            };
            let device = DeviceDescription::new(device_id.clone(), name)
                .with_manufacturer(Some("EcoFlow".into()))
                .with_model(Some(model.to_owned()))
                .with_serial_number(Some(serial.as_str().to_owned()))
                // What Home Assistant knows it by too, so the two are matched.
                .with_connections(
                    Connection::new(ConnectionKind::Serial, serial.as_str())
                        .into_iter()
                        .collect(),
                );
            if self.ctx.describe_device(device).await.is_err() {
                tracing::warn!("power station …{} couldn't be added", serial.short());
                return false;
            }
        }
        let mut fresh = false;
        for entity in map::entities(new) {
            let Some(unique_id) = entity_id(serial, entity.key) else {
                continue;
            };
            // The range of the charging power follows what the station says.
            if known.described.get(entity.key) == Some(&entity.capabilities) {
                continue;
            }
            let description = EntityDescription::new(unique_id, entity.capabilities.clone())
                .with_name(Name::try_from(entity.name).ok())
                .with_device_unique_id(Some(device_id.clone()))
                .with_entity_category(entity.category);
            if self.ctx.describe_entity(description).await.is_ok() {
                known.described.insert(entity.key, entity.capabilities);
                fresh = true;
            } else {
                tracing::warn!("the entity `{}` couldn't be added", entity.key);
            }
        }
        if first {
            let target = AvailabilityTarget::Device(device_id);
            let _ = self
                .ctx
                .set_availability(target, Availability::Unavailable)
                .await;
        }
        fresh
    }

    /// Describes what's new in the station, and reports what changed.
    async fn report(&mut self, serial: &Serial, new: Readings, caused_by: Option<ContextId>) {
        let described = self.describe(serial, &new).await;
        let (Some(known), Some(device_id)) = (self.stations.get_mut(serial), serial.unique_id())
        else {
            return;
        };
        let fresh = described || !known.available;
        if !known.available {
            known.available = true;
            let target = AvailabilityTarget::Device(device_id);
            let _ = self
                .ctx
                .set_availability(target, Availability::Available)
                .await;
        }
        for key in known.described.keys() {
            let Some(state) = map::state(key, &new) else {
                continue;
            };
            if !fresh && map::state(key, &known.readings).as_ref() == Some(&state) {
                continue;
            }
            let Some(unique_id) = entity_id(serial, key) else {
                continue;
            };
            self.ctx
                .report_state(StateReport::new(unique_id, state).with_caused_by(caused_by.clone()));
        }
        known.readings = new;
    }

    /// Hands a call to its station, which answers it.
    fn command(&self, call: IncomingCall) {
        let id = call.call.unique_id.to_string();
        let found = id.split_once(':').and_then(|(serial, key)| {
            let serial = serial.parse::<Serial>().ok()?;
            Some((self.stations.get(&serial)?.link.as_ref()?, key))
        });
        let Some((link, key)) = found else {
            return call.reply(Err(ServiceError::unavailable(
                "not connected to the power station",
            )));
        };
        let change = match map::change(key, &call.call.service) {
            Ok(change) => change,
            Err(why) => return call.reply(Err(ServiceError::failed(why))),
        };
        let command = Command {
            change,
            call,
            at: Instant::now(),
        };
        match link.commands.try_send(command) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(command)) => {
                command.call.reply(Err(ServiceError::unavailable(
                    "too many commands are waiting for the power station",
                )));
            }
            Err(mpsc::error::TrySendError::Closed(command)) => {
                command.call.reply(Err(ServiceError::unavailable(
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
                let way = known.link.as_ref()?.connected_by.as_ref()?;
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
        if self.user().is_none() {
            return Some("Sign in to EcoFlow".to_owned());
        }
        if self.stations.is_empty() {
            return (self.began.elapsed() >= self.timing.check)
                .then(|| format!("Power stations: {}", self.not_found()));
        }
        let missing = |link: &Running| match &link.standing {
            Standing::Connected => None,
            Standing::Looking if link.since.elapsed() < self.timing.check => None,
            Standing::Looking => Some(self.not_found()),
            Standing::Lost(why) => Some(why.clone()),
            Standing::Refused(refusal) => Some(refusal.to_string()),
        };
        let missing: Vec<String> = self
            .stations
            .iter()
            .filter_map(|(serial, known)| {
                let why = missing(known.link.as_ref()?)?;
                Some(format!(
                    "{} …{}: {why}",
                    serial.model().name(),
                    serial.short()
                ))
            })
            .collect();
        (!missing.is_empty()).then(|| missing.join(". "))
    }

    /// Why a station wasn't heard. Every way that doesn't work is named: which one the owner
    /// meant to use isn't known.
    fn not_found(&self) -> String {
        let mut why = Vec::new();
        if !self.unsupported.is_empty() {
            let starts: Vec<&str> = self.unsupported.iter().map(String::as_str).collect();
            why.push(format!(
                "an EcoFlow device nearby is a model that is not supported (serial number {}…)",
                starts.join("…, ")
            ));
        }
        let able = self.proxies.iter().any(|p| p.online && p.connects);
        let radio = self.settings.bluetooth && self.radio_failed.is_none();
        if radio || able {
            why.push("not found over Bluetooth. Another app may be connected to it".to_owned());
        }
        why.extend(self.radio_failed.clone());
        if !able && self.proxies.iter().any(|proxy| proxy.online) {
            why.push("the ESPHome Bluetooth proxies do not allow connections. Update the ESPHome extension, and set `active: true` in the proxy's configuration".to_owned());
        }
        if let Some(failed) = &self.proxies_failed {
            why.push(format!(
                "ESPHome Bluetooth proxies are unavailable: {failed}. To use them, install the ESPHome extension 0.9.0 or later, or update it"
            ));
        }
        if why.is_empty() {
            why.push("there is no Bluetooth adapter or proxy to connect with".to_owned());
        }
        why.join(". ")
    }

    async fn report_health(&mut self) {
        let health = self.trouble().map_or(Health::Running, Health::Degraded);
        if self.health.as_ref() != Some(&health) {
            self.ctx.set_health(health.clone()).await;
            self.health = Some(health);
        }
    }

    /// Has every station close its connection, so other apps can use it.
    async fn stop(mut self) {
        self.listeners.abort_all();
        if let Some(signing) = self.signing.take() {
            signing.abort();
        }
        drop(self.said);
        let mut tasks = self.ending;
        // Its other end closes with the rest of the station, which is what tells it to stop.
        let links = self.stations.into_values().filter_map(|known| known.link);
        tasks.extend(links.map(|link| link.task));
        finished(tasks).await;
    }
}

/// Waits for stations to close their connections, but not for long.
async fn finished(tasks: Vec<tokio::task::JoinHandle<()>>) {
    let all = async {
        for task in tasks {
            let _ = task.await;
        }
    };
    let _ = tokio::time::timeout(STOP_WITHIN, all).await;
}

fn entity_id(serial: &Serial, key: &str) -> Option<UniqueId> {
    UniqueId::try_from(format!("{}:{key}", serial.as_str())).ok()
}
