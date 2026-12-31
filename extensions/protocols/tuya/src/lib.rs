//! Tuya Wi-Fi devices on the local network: presence sensors and plugs.
//!
//! Each device is talked to directly, on TCP 6668, encrypted with its own local key, in
//! protocol 3.3, 3.4 or 3.5. Keys are given by hand. Nothing here talks to Tuya's cloud, so
//! the devices keep working with the internet down.
//!
//! Devices are heard from their broadcasts, or found at an address the settings give. A heard
//! device without a key waits on the Devices page with a box for it. Each device has one
//! connection, kept open: what it pushes arrives as it happens, and commands go down the same
//! connection. A plug's relay is the one thing switched; everything else is read.

mod device;
mod discover;
mod map;
mod session;
pub mod settings;
mod wire;

#[cfg(test)]
mod demo;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use irori_protocol::types::SecretRequest;
use irori_protocol::{
    AvailabilityTarget, Health, IncomingCall, Protocol, ProtocolContext, ProtocolError,
    ServiceError,
};
use irori_types::{Availability, Name, Service, State, StateReport, UniqueId, Unmodeled, Waiting};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::device::{Command, Event, Reader};
use crate::discover::{Discovery, Heard};
use crate::map::{Described, Kind};
use crate::session::Dps;
use crate::settings::{DeviceId, Known, Settings};
use crate::wire::Version;

/// The Tuya protocol.
#[derive(Debug)]
pub struct Tuya;

impl Protocol for Tuya {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let (heard, incoming) = mpsc::channel(64);
        let listeners = discover::start(heard);
        let outcome = drive(settings, ctx, incoming, session::PORT, COMMAND).await;
        for listener in listeners {
            listener.abort();
        }
        outcome
    }
}

const EVENTS: usize = 64;
/// How many unconfigured devices heard by broadcast are kept. Anyone on the network can send a
/// broadcast, so the lists are bounded; the oldest entry is dropped first.
const HEARD_LIMIT: usize = 256;
/// Commands one device can have waiting.
const COMMANDS: usize = 8;
/// How long a command has, from the call's arrival, to be sent to the device. The core stops
/// waiting after ten seconds, and the device then has up to five to acknowledge it.
const COMMAND: Duration = Duration::from_secs(4);
/// Where what was learned about each device (its address and version) is kept between runs,
/// so a device that only answers when asked is found again after a restart.
const MEMORY: &str = "devices";

const NOT_A_SWITCH: &str = "No Tuya plug provides this switch.";
const ONLY_ON_OFF: &str = "Tuya plugs support only turn on and turn off.";
const BUSY: &str = "Too many commands are queued for this Tuya device. The command was not sent.";

struct Device {
    generation: u64,
    host: String,
    /// The version the task was started with: `None` when it tries every version.
    asked: Option<Version>,
    handle: tokio::task::JoinHandle<()>,
    commands: mpsc::Sender<Command>,
    version: Option<Version>,
    /// Every data point it has reported, as last reported.
    dps: Dps,
    kind: Option<Kind>,
    described: Option<Described>,
    states: BTreeMap<UniqueId, Option<State>>,
    connected: bool,
    online: bool,
    offline: bool,
    refused: bool,
}

#[derive(Default)]
struct Devices {
    running: BTreeMap<DeviceId, Device>,
    /// Heard, with no usable key, and when (a running count).
    keyless: BTreeMap<DeviceId, (Heard, u64)>,
    /// Heard speaking a version this doesn't, and when. Logged once each.
    unsupported: BTreeMap<DeviceId, u64>,
    /// A running count of broadcasts, to tell the oldest entry.
    heard_count: u64,
    /// Whether a list has reached [`HEARD_LIMIT`]. Logged once.
    heard_full: bool,
    /// Broadcast ports another program has.
    deaf: BTreeSet<u16>,
    /// Where each device was last connected to, and in which version.
    memory: BTreeMap<DeviceId, (String, Version)>,
    generations: u64,
}

impl Devices {
    fn health(&self, known: &BTreeMap<DeviceId, Known>) -> Health {
        let mut problems = Vec::new();
        let offline = self.running.values().filter(|d| d.offline).count();
        let refused = self.running.values().filter(|d| d.refused).count();
        // A key with nowhere to use it: never heard, and no address given or remembered.
        let unheard = known
            .iter()
            .filter(|(id, k)| matches!(k.key, Some(Ok(_))) && !self.running.contains_key(*id))
            .count();
        let count = |n: usize, one: &str, many: &str| match n {
            0 => None,
            1 => Some(one.to_owned()),
            n => Some(many.replace("{n}", &n.to_string())),
        };
        problems.extend(count(
            offline,
            "1 Tuya device is unreachable",
            "{n} Tuya devices are unreachable",
        ));
        problems.extend(count(
            refused,
            "1 device rejected its local key",
            "{n} devices rejected their local keys",
        ));
        problems.extend(count(
            unheard,
            "1 device with a local key was not discovered; set its address",
            "{n} devices with local keys were not discovered; set their addresses",
        ));
        let misconfigured: Vec<&Known> =
            known.values().filter(|k| !k.problems.is_empty()).collect();
        match misconfigured.as_slice() {
            [] => {}
            [one] => problems.push(format!(
                "1 Tuya device has an invalid settings entry: {}",
                one.problems.join(" ")
            )),
            many => problems.push(format!(
                "{} Tuya devices have invalid settings entries, which were ignored",
                many.len()
            )),
        }
        if !self.deaf.is_empty() {
            let ports: Vec<String> = self.deaf.iter().map(u16::to_string).collect();
            problems.push(format!(
                "UDP port {} is in use by another program; devices are reachable only by configured address",
                ports.join(" and ")
            ));
        }
        if problems.is_empty() {
            Health::Running
        } else {
            Health::Degraded(problems.join("; "))
        }
    }

    fn waiting(&self, known: &BTreeMap<DeviceId, Known>) -> Vec<Waiting> {
        let mut out = Vec::new();
        let mut add = |id: &DeviceId, reason: String| {
            let (Ok(unique_id), Ok(name)) = (
                UniqueId::try_from(id.as_str()),
                Name::try_from(format!("Tuya device …{}", id.tail()).as_str()),
            ) else {
                return;
            };
            out.push(Waiting {
                unique_id,
                name,
                reason,
                secret: Some(SecretRequest {
                    path: vec!["keys".to_owned(), id.to_string()],
                    label: "Local key".to_owned(),
                    hint: Some(
                        "The 16-character `key` value for this device ID in tinytuya's devices.json."
                            .to_owned(),
                    ),
                    username: None,
                }),
                link: None,
                copy: None,
                step: None,
                action: None,
                later: None,
                alternative: false,
                unavailable: None,
            });
        };
        // Heard, or given an address, and without a usable key.
        let given = known
            .iter()
            .filter(|(_, k)| k.host.is_some())
            .map(|(id, _)| id);
        let keyless: BTreeSet<&DeviceId> = self.keyless.keys().chain(given).collect();
        for id in keyless {
            let reason = match known.get(id).and_then(|k| k.key.as_ref()) {
                Some(Ok(_)) => continue,
                Some(Err(why)) => why.clone(),
                None => "Local key required.".to_owned(),
            };
            add(id, reason);
        }
        for (id, device) in &self.running {
            if device.refused {
                add(
                    id,
                    "The device rejected its local key. Re-pairing a device in the Smart Life app assigns a new key."
                        .to_owned(),
                );
            }
        }
        out
    }

    fn unmodeled(&self) -> Vec<Unmodeled> {
        self.running
            .values()
            .filter_map(|device| device.described.as_ref())
            .flat_map(|described| described.unmodeled.iter().cloned())
            .collect()
    }
}

/// Runs the protocol against an injected discovery stream, with devices on `port`. Tests use
/// this so nothing listens on or sends to the real network.
pub(crate) async fn drive(
    settings: Settings,
    mut ctx: ProtocolContext,
    mut discovery: mpsc::Receiver<Discovery>,
    port: u16,
    budget: Duration,
) -> Result<(), ProtocolError> {
    let known = settings.known();
    let (events_tx, mut events) = mpsc::channel(EVENTS);
    let mut devices = Devices {
        memory: recall(&ctx).await,
        ..Devices::default()
    };
    let start = Start {
        known: &known,
        poll: settings.poll(),
        port,
        events: &events_tx,
    };

    // Devices with an address given or remembered start now; the rest when they're heard.
    for (id, given) in &known {
        if !matches!(given.key, Some(Ok(_))) {
            continue;
        }
        let remembered = devices.memory.get(id).cloned();
        let host = given
            .host
            .clone()
            .or(remembered.as_ref().map(|(h, _)| h.clone()));
        let Some(host) = host else { continue };
        let version = given.version.or(remembered.map(|(_, v)| v));
        start.device(&mut devices, id, host, None, version);
    }

    let mut listening = true;
    let mut health = devices.health(&known);
    let mut waiting = devices.waiting(&known);
    let mut unmodeled = Vec::new();
    ctx.set_health(health.clone()).await;
    if !waiting.is_empty() {
        ctx.set_waiting(waiting.clone()).await;
    }

    let outcome = loop {
        tokio::select! {
            call = ctx.next_call() => {
                let Some(call) = call else { break Ok(()) };
                command(call, &devices, budget);
            }
            found = discovery.recv(), if listening => match found {
                Some(Discovery::Heard(heard)) => hear(heard, &start, &mut devices),
                Some(Discovery::Deaf { port, why }) => {
                    tracing::warn!("can't listen for Tuya devices on UDP {port}: {why}");
                    devices.deaf.insert(port);
                }
                // Listening only ends if every listener has: keep going on addresses.
                None => listening = false,
            },
            event = events.recv() => match event {
                Some(event) => apply(&ctx, &mut devices, event).await,
                None => break Err(ProtocolError::new("stopped reading Tuya devices")),
            },
        }
        if !discovery.is_empty() || !events.is_empty() {
            continue;
        }
        let now = devices.health(&known);
        if now != health {
            ctx.set_health(now.clone()).await;
            health = now;
        }
        let now = devices.waiting(&known);
        if now != waiting {
            ctx.set_waiting(now.clone()).await;
            waiting = now;
        }
        let now = devices.unmodeled();
        if now != unmodeled {
            ctx.set_unmodeled(now.clone()).await;
            unmodeled = now;
        }
    };

    for device in devices.running.into_values() {
        device.handle.abort();
    }
    outcome
}

/// What starting a device's task needs.
struct Start<'a> {
    known: &'a BTreeMap<DeviceId, Known>,
    poll: Duration,
    port: u16,
    events: &'a mpsc::Sender<Event>,
}

impl Start<'_> {
    /// Starts reading a device at `host`, in place of any task reading it elsewhere. `fallback`
    /// is tried too when `host` fails: the address the device was found at before. `widen` lets
    /// the task try every version after repeated failures, for a version that wasn't configured.
    fn device(
        &self,
        devices: &mut Devices,
        id: &DeviceId,
        host: String,
        fallback: Option<String>,
        version: Option<Version>,
    ) {
        let Some(Some(Ok(key))) = self.known.get(id).map(|k| k.key.clone()) else {
            return;
        };
        let previous = devices.running.remove(id);
        if let Some(previous) = &previous {
            previous.handle.abort();
        }
        devices.generations += 1;
        let generation = devices.generations;
        let (commands, queued) = mpsc::channel(COMMANDS);
        let reader = Reader {
            id: id.clone(),
            key,
            hosts: std::iter::once(host.clone())
                .chain(fallback.filter(|other| *other != host))
                .collect(),
            port: self.port,
            versions: version.map_or_else(|| Version::ALL.to_vec(), |v| vec![v]),
            widen: self.known.get(id).is_none_or(|k| k.version.is_none()),
            poll: self.poll,
            generation,
        };
        let handle = device::spawn(reader, self.events.clone(), queued);
        let kept = previous.map(|p| (p.dps, p.kind, p.described, p.online, p.offline));
        let (dps, kind, described, online, offline) = kept.unwrap_or_default();
        devices.running.insert(
            id.clone(),
            Device {
                generation,
                host,
                asked: version,
                handle,
                commands,
                version,
                dps,
                kind,
                described,
                states: BTreeMap::new(),
                connected: false,
                online,
                offline,
                refused: false,
            },
        );
    }
}

/// A broadcast: a device to start, to try at a new address or version, or to wait for a key.
///
/// A broadcast proves nothing: anyone on the network can send one, and it carries the sender's
/// address. So it never moves a device that is connected, never overrides an address or version
/// set in the settings, and a device moved by one is still tried at its earlier address.
fn hear(heard: Heard, start: &Start<'_>, devices: &mut Devices) {
    devices.heard_count += 1;
    let count = devices.heard_count;
    let Some(heard_version) = heard.version else {
        if !devices.unsupported.contains_key(&heard.id) {
            tracing::info!(
                "a Tuya device uses protocol {}, which this extension does not support",
                heard.said_version.as_deref().unwrap_or("(not stated)")
            );
        }
        devices.unsupported.insert(heard.id.clone(), count);
        trim(&mut devices.unsupported, |n| *n, &mut devices.heard_full);
        return;
    };
    let given = start.known.get(&heard.id);
    if !matches!(given.and_then(|k| k.key.as_ref()), Some(Ok(_))) {
        devices.keyless.insert(heard.id.clone(), (heard, count));
        trim(&mut devices.keyless, |(_, n)| *n, &mut devices.heard_full);
        return;
    }
    let given_host = given.and_then(|k| k.host.clone());
    let version = given.and_then(|k| k.version).unwrap_or(heard_version);
    let host = given_host.clone().unwrap_or_else(|| heard.ip.to_string());
    let fallback = match devices.running.get(&heard.id) {
        Some(device) => {
            if device.connected || (device.host == host && device.asked == Some(version)) {
                return;
            }
            Some(device.host.clone())
        }
        None => devices.memory.get(&heard.id).map(|(host, _)| host.clone()),
    };
    let fallback = if given_host.is_some() { None } else { fallback };
    start.device(devices, &heard.id.clone(), host, fallback, Some(version));
}

/// Drops the oldest entries of a list of heard devices past [`HEARD_LIMIT`].
fn trim<V>(list: &mut BTreeMap<DeviceId, V>, when: impl Fn(&V) -> u64, full: &mut bool) {
    while list.len() > HEARD_LIMIT {
        let Some(oldest) = list
            .iter()
            .min_by_key(|(_, value)| when(value))
            .map(|(id, _)| id.clone())
        else {
            return;
        };
        list.remove(&oldest);
        if !*full {
            tracing::warn!(
                "more than {HEARD_LIMIT} unconfigured Tuya devices were heard; the oldest are dropped"
            );
            *full = true;
        }
    }
}

/// Hands a switch call to the task of the plug it's for.
fn command(call: IncomingCall, devices: &Devices, budget: Duration) {
    let on = match call.call.service {
        Service::SwitchTurnOn => true,
        Service::SwitchTurnOff => false,
        _ => {
            call.reply(Err(ServiceError::failed(ONLY_ON_OFF)));
            return;
        }
    };
    let plug = devices.running.iter().find(|(id, device)| {
        device.kind == Some(Kind::Plug)
            && map::switch_id(id).is_ok_and(|switch| switch == call.call.unique_id)
    });
    let Some((_, device)) = plug else {
        call.reply(Err(ServiceError::failed(NOT_A_SWITCH)));
        return;
    };
    let command = Command {
        call,
        on,
        deadline: tokio::time::Instant::now() + budget,
    };
    if let Err(error) = device.commands.try_send(command) {
        let (mpsc::error::TrySendError::Full(command) | mpsc::error::TrySendError::Closed(command)) =
            error;
        command.call.reply(Err(ServiceError::unavailable(BUSY)));
    }
}

async fn apply(ctx: &ProtocolContext, devices: &mut Devices, event: Event) {
    match event {
        Event::Connected {
            generation,
            id,
            host,
            version,
        } => {
            let Some(device) = current(devices, &id, generation) else {
                return;
            };
            device.connected = true;
            device.refused = false;
            device.version = Some(version);
            device.host = host.clone();
            devices.keyless.remove(&id);
            if devices.memory.get(&id) != Some(&(host.clone(), version)) {
                devices.memory.insert(id, (host, version));
                remember(ctx, &devices.memory).await;
            }
        }
        Event::Read {
            generation,
            id,
            dps,
            answers,
        } => {
            let Some(device) = current(devices, &id, generation) else {
                return;
            };
            read(ctx, &id, device, dps, &answers).await;
        }
        Event::Offline { generation, id } => {
            let Some(device) = current(devices, &id, generation) else {
                return;
            };
            device.connected = false;
            device.offline = true;
            mark_unavailable(ctx, &id, device).await;
        }
        Event::Refused { generation, id } => {
            let Some(device) = current(devices, &id, generation) else {
                return;
            };
            if !device.refused {
                tracing::warn!("a Tuya device rejected its local key");
            }
            device.connected = false;
            device.refused = true;
            mark_unavailable(ctx, &id, device).await;
        }
    }
}

fn current<'a>(devices: &'a mut Devices, id: &DeviceId, generation: u64) -> Option<&'a mut Device> {
    devices
        .running
        .get_mut(id)
        .filter(|device| device.generation == generation)
}

async fn read(
    ctx: &ProtocolContext,
    id: &DeviceId,
    device: &mut Device,
    dps: Dps,
    answers: &[(UniqueId, irori_types::ContextId)],
) {
    device.offline = false;
    device.refused = false;
    device.dps.extend(dps);
    let kind = *device.kind.get_or_insert_with(|| Kind::of(&device.dps));
    let version = device.version.unwrap_or(Version::V33);
    let described = match map::describe(id, kind, &device.dps) {
        Ok(described) => described,
        Err(error) => {
            tracing::warn!("a Tuya device couldn't be described: {error}");
            return;
        }
    };
    if device.described.as_ref() != Some(&described) {
        if !describe(ctx, &described).await {
            return;
        }
        if let Some(before) = &device.described {
            remove_gone(ctx, before, &described, &mut device.states).await;
        }
        device.online = true;
        device.described = Some(described);
    } else if !device.online {
        let _ = ctx
            .set_availability(
                AvailabilityTarget::Device(described.device.unique_id.clone()),
                Availability::Available,
            )
            .await;
        device.online = true;
    }
    let states = match map::states(id, kind, &device.dps, version) {
        Ok(states) => states,
        Err(error) => {
            tracing::warn!("a Tuya reading couldn't be used: {error}");
            return;
        }
    };
    for (unique_id, state) in states {
        // The switch a command was for is reported even when it didn't change: it is the
        // device's answer to the call.
        let caused_by = answers
            .iter()
            .rfind(|(switched, _)| *switched == unique_id)
            .map(|(_, call)| call.clone());
        if caused_by.is_none() && device.states.get(&unique_id) == Some(&state) {
            continue;
        }
        ctx.report_state(
            StateReport::new(unique_id.clone(), state.clone()).with_caused_by(caused_by),
        );
        device.states.insert(unique_id, state);
    }
}

async fn describe(ctx: &ProtocolContext, described: &Described) -> bool {
    if let Err(error) = ctx.describe_device(described.device.clone()).await {
        tracing::warn!("a Tuya device couldn't be added: {}", error.0);
        return false;
    }
    for entity in &described.entities {
        if let Err(error) = ctx.describe_entity(entity.clone()).await {
            tracing::warn!("a Tuya entity couldn't be added: {}", error.0);
            return false;
        }
    }
    true
}

/// Takes away entities an earlier description had and this one doesn't.
async fn remove_gone(
    ctx: &ProtocolContext,
    before: &Described,
    now: &Described,
    states: &mut BTreeMap<UniqueId, Option<State>>,
) {
    let kept: BTreeSet<&UniqueId> = now.entities.iter().map(|e| &e.unique_id).collect();
    for entity in &before.entities {
        if kept.contains(&entity.unique_id) {
            continue;
        }
        if let Err(error) = ctx.remove_entity(entity.unique_id.clone()).await {
            tracing::warn!("a Tuya entity couldn't be removed: {}", error.0);
        }
        states.remove(&entity.unique_id);
    }
}

async fn mark_unavailable(ctx: &ProtocolContext, id: &DeviceId, device: &mut Device) {
    if device.described.is_none() || !device.online {
        return;
    }
    if let Ok(unique_id) = UniqueId::try_from(id.as_str()) {
        let _ = ctx
            .set_availability(
                AvailabilityTarget::Device(unique_id),
                Availability::Unavailable,
            )
            .await;
    }
    device.online = false;
    // The next reading reports every value again, so nothing stale is kept back.
    device.states.clear();
}

async fn recall(ctx: &ProtocolContext) -> BTreeMap<DeviceId, (String, Version)> {
    let Ok(Some(Value::Object(stored))) = ctx.load(MEMORY).await else {
        return BTreeMap::new();
    };
    stored
        .into_iter()
        .filter_map(|(id, entry)| {
            let id: DeviceId = id.parse().ok()?;
            let host = entry.get("host")?.as_str()?.to_owned();
            let version = Version::parse(entry.get("version")?.as_str()?)?;
            Some((id, (host, version)))
        })
        .collect()
}

async fn remember(ctx: &ProtocolContext, memory: &BTreeMap<DeviceId, (String, Version)>) {
    let stored: serde_json::Map<String, Value> = memory
        .iter()
        .map(|(id, (host, version))| {
            (
                id.to_string(),
                json!({ "host": host, "version": version.as_str() }),
            )
        })
        .collect();
    if let Err(error) = ctx.store(MEMORY, Value::Object(stored)).await {
        tracing::warn!("where Tuya devices are couldn't be kept: {}", error.0);
    }
}
