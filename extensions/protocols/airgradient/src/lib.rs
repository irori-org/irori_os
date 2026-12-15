//! AirGradient air monitors on the local network.
//!
//! Each monitor listed in the settings is asked for its current readings and its settings over
//! its own local HTTP API, and shows as one device with a sensor per reading it gives. Nothing
//! talks to AirGradient's cloud.
//!
//! Four of a monitor's settings can be changed: the LED bar's mode and brightness, the display's
//! brightness, and posting to AirGradient. Nothing else is ever sent to a monitor: no
//! calibration, no test, no other setting.

mod config;
mod http;
mod map;
mod measures;
mod monitor;
pub mod settings;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use irori_protocol::{
    AvailabilityTarget, Health, IncomingCall, Protocol, ProtocolContext, ProtocolError,
    ServiceError,
};
use irori_types::{Availability, ContextId, State, StateReport, UniqueId};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::config::Config;
use crate::map::Described;
use crate::measures::Reading;
use crate::monitor::{Command, Event, Target};
use crate::settings::Settings;

/// The AirGradient protocol.
#[derive(Debug)]
pub struct AirGradient;

impl Protocol for AirGradient {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let targets = settings
            .known_hosts
            .iter()
            .map(|host| Target {
                host: host.clone(),
                port: monitor::PORT,
            })
            .collect();
        drive(settings.poll(), ctx, targets).await
    }
}

const EVENTS: usize = 64;
/// Changes waiting for one monitor at most. More are refused rather than queued.
const COMMANDS: usize = 4;
/// How long a change may take, waiting included: less than the core waits for an answer.
const COMMAND_BUDGET: Duration = Duration::from_secs(8);
/// A reading is a sensor: it takes no commands.
const NOT_A_SETTING: &str =
    "an AirGradient reading can't be changed; only the monitor's settings can";
const NO_SUCH_SETTING: &str = "no AirGradient monitor here has that setting";
const SILENT: &str = "the AirGradient monitor isn't answering; nothing was sent to it";
const CLOUD_ONLY: &str = "this AirGradient monitor takes its settings only from AirGradient's cloud, so it refuses a change made here; nothing was sent to it. Allow local changes in AirGradient's dashboard first";
const BUSY: &str = "the AirGradient monitor has too many changes waiting; nothing was sent to it";

/// Shown while the settings list no monitor: there is no search to wait for.
const NO_HOSTS: &str =
    "no monitors listed: add each monitor's address to `known_hosts` in this extension's settings";

/// The most monitors described in one run. Each known host is one monitor, but what it calls
/// itself is its own word: one that gave a new serial number at every reading would otherwise add
/// a device each time.
const MAX_MONITORS: usize = settings::MAX_HOSTS;

/// One entry of `known_hosts`.
#[derive(Debug, Default)]
struct Host {
    /// The serial number its last answer gave.
    serial: Option<String>,
    /// Missed two readings in a row and hasn't answered since.
    silent: bool,
}

/// One monitor, by the serial number it reports.
#[derive(Debug)]
struct Monitor {
    /// The host its latest reading came through. Two known hosts can be one monitor (its name
    /// and its address, say): it is one device, and it is only gone when the host that last
    /// reached it goes quiet.
    host: usize,
    online: bool,
    /// Every reading and setting it has given since the extension started.
    seen: BTreeSet<&'static str>,
    /// Its settings, as it last gave them.
    config: Option<Config>,
    described: Option<Described>,
    states: BTreeMap<UniqueId, Option<State>>,
}

#[derive(Debug, Default)]
struct Monitors {
    hosts: Vec<Host>,
    by_serial: BTreeMap<String, Monitor>,
    /// Said once: a monitor was passed over because there are already `MAX_MONITORS`.
    full: bool,
}

impl Monitors {
    fn health(&self) -> Health {
        if self.hosts.is_empty() {
            return Health::Degraded(NO_HOSTS.to_owned());
        }
        match self.hosts.iter().filter(|host| host.silent).count() {
            0 => Health::Running,
            1 => Health::Degraded("1 AirGradient monitor is not responding".to_owned()),
            n => Health::Degraded(format!("{n} AirGradient monitors are not responding")),
        }
    }
}

/// Runs the protocol against the given targets, reading each one every `poll`. Tests pass a fake
/// monitor's loopback port and a short poll, so nothing reaches the real network.
pub(crate) async fn drive(
    poll: Duration,
    mut ctx: ProtocolContext,
    targets: Vec<Target>,
) -> Result<(), ProtocolError> {
    let (events_tx, mut events) = mpsc::channel(EVENTS);
    let mut monitors = Monitors::default();
    let mut commands = Vec::new();
    let handles: Vec<_> = targets
        .into_iter()
        .take(settings::MAX_HOSTS)
        .enumerate()
        .map(|(host, target)| {
            monitors.hosts.push(Host::default());
            let (commands_tx, commands_rx) = mpsc::channel(COMMANDS);
            commands.push(commands_tx);
            monitor::spawn(host, target, poll, events_tx.clone(), commands_rx)
        })
        .collect();
    let mut health = monitors.health();
    ctx.set_health(health.clone()).await;

    let outcome = loop {
        tokio::select! {
            call = ctx.next_call() => {
                let Some(call) = call else { break Ok(()) };
                command(call, &monitors, &commands);
            }
            event = events.recv() => match event {
                Some(event) => apply(&ctx, &mut monitors, event).await,
                None => break Err(ProtocolError::new("stopped reading AirGradient monitors")),
            },
        }
        if !events.is_empty() {
            continue;
        }
        let now = monitors.health();
        if now != health {
            ctx.set_health(now.clone()).await;
            health = now;
        }
    };

    for handle in handles {
        handle.abort();
    }
    outcome
}

/// Passes a change to the task of the monitor it's for, or refuses it here when it can't be sent.
fn command(call: IncomingCall, monitors: &Monitors, commands: &[mpsc::Sender<Command>]) {
    let refuse = |call: IncomingCall, error: ServiceError| call.reply(Err(error));
    let Some((serial, setting)) = map::setting_of(&call.call.unique_id) else {
        return refuse(call, ServiceError::failed(NOT_A_SETTING));
    };
    let serial = serial.to_owned();
    let Some(monitor) = monitors
        .by_serial
        .get(&serial)
        .filter(|monitor| monitor.seen.contains(setting.suffix))
    else {
        return refuse(call, ServiceError::failed(NO_SUCH_SETTING));
    };
    if !monitor.online {
        return refuse(call, ServiceError::unavailable(SILENT));
    }
    if monitor
        .config
        .as_ref()
        .is_some_and(|config| config.cloud_only)
    {
        return refuse(call, ServiceError::failed(CLOUD_ONLY));
    }
    let change = match config::change(setting, &call.call.service) {
        Ok(change) => change,
        Err(why) => return refuse(call, ServiceError::failed(why)),
    };
    let Some(sender) = commands.get(monitor.host) else {
        return refuse(call, ServiceError::unavailable(SILENT));
    };
    let command = Command {
        call,
        change,
        serial,
        deadline: tokio::time::Instant::now() + COMMAND_BUDGET,
    };
    if let Err(TrySendError::Full(command) | TrySendError::Closed(command)) =
        sender.try_send(command)
    {
        command.call.reply(Err(ServiceError::unavailable(BUSY)));
    }
}

async fn apply(ctx: &ProtocolContext, monitors: &mut Monitors, event: Event) {
    match event {
        Event::Read {
            host,
            reading,
            config,
        } => read(ctx, monitors, host, &reading, config).await,
        Event::Changed {
            serial,
            config,
            answers,
        } => changed(ctx, monitors, &serial, config, answers),
        Event::Silent { host } => {
            let Some(entry) = monitors.hosts.get_mut(host) else {
                return;
            };
            entry.silent = true;
            let serial = entry.serial.clone();
            leave(ctx, monitors, host, serial.as_deref()).await;
        }
    }
}

/// Marks the monitor last read through `host` unavailable. One that another host has reached
/// since is still there, and is left alone.
async fn leave(ctx: &ProtocolContext, monitors: &mut Monitors, host: usize, serial: Option<&str>) {
    let Some(monitor) = serial.and_then(|serial| monitors.by_serial.get_mut(serial)) else {
        return;
    };
    if monitor.host != host {
        return;
    }
    monitor.online = false;
    // The next reading reports every value again, so nothing stale is kept back.
    monitor.states.clear();
    if let Some(described) = &monitor.described {
        let target = AvailabilityTarget::Device(described.device.unique_id.clone());
        let _ = ctx
            .set_availability(target, Availability::Unavailable)
            .await;
    }
}

async fn read(
    ctx: &ProtocolContext,
    monitors: &mut Monitors,
    host: usize,
    reading: &Reading,
    config: Option<Config>,
) {
    let Some(entry) = monitors.hosts.get_mut(host) else {
        return;
    };
    entry.silent = false;
    let before = entry.serial.replace(reading.serial.clone());
    // A different monitor now answers at this address: the one that did is no longer heard, and
    // none of this reading goes to its sensors.
    if before
        .as_deref()
        .is_some_and(|serial| serial != reading.serial)
    {
        leave(ctx, monitors, host, before.as_deref()).await;
    }

    if !monitors.by_serial.contains_key(&reading.serial) && monitors.by_serial.len() >= MAX_MONITORS
    {
        if !monitors.full {
            monitors.full = true;
            tracing::warn!(
                "more than {MAX_MONITORS} AirGradient serial numbers have answered; any further one is passed over until the extension restarts"
            );
        }
        return;
    }
    let monitor = monitors
        .by_serial
        .entry(reading.serial.clone())
        .or_insert_with(|| Monitor {
            host,
            online: false,
            seen: BTreeSet::new(),
            config: None,
            described: None,
            states: BTreeMap::new(),
        });
    monitor.host = host;
    monitor.seen.extend(reading.values.keys().copied());
    if let Some(config) = &config {
        monitor
            .seen
            .extend(map::offered(config, reading.model.as_deref()));
    }

    let described = match map::describe(reading, &monitor.seen) {
        Ok(described) => described,
        Err(error) => {
            tracing::warn!("an AirGradient monitor could not be described: {error}");
            return;
        }
    };
    if monitor.described.as_ref() != Some(&described) {
        if !describe(ctx, &described).await {
            return;
        }
        // Describing marks everything available.
        monitor.online = true;
        monitor.described = Some(described);
    } else if !monitor.online {
        let target = AvailabilityTarget::Device(described.device.unique_id.clone());
        let _ = ctx.set_availability(target, Availability::Available).await;
        monitor.online = true;
    }

    let states = match map::states(reading, &monitor.seen) {
        Ok(states) => states,
        Err(error) => {
            tracing::warn!("an AirGradient reading could not be used: {error}");
            return;
        }
    };
    report(ctx, monitor, states, None);
    // Settings the monitor didn't give this time keep the state they had.
    if let Some(config) = config {
        settings_read(ctx, monitor, &reading.serial, config, None);
    }
}

/// What a monitor said its settings were after it took a change. The changed setting is reported
/// even when it didn't change: that is the answer to the call.
fn changed(
    ctx: &ProtocolContext,
    monitors: &mut Monitors,
    serial: &str,
    config: Config,
    answers: (UniqueId, ContextId),
) {
    let Some(monitor) = monitors.by_serial.get_mut(serial) else {
        return;
    };
    if monitor.described.is_none() {
        return;
    }
    settings_read(ctx, monitor, serial, config, Some(answers));
}

fn settings_read(
    ctx: &ProtocolContext,
    monitor: &mut Monitor,
    serial: &str,
    config: Config,
    answers: Option<(UniqueId, ContextId)>,
) {
    match map::setting_states(serial, &config, &monitor.seen) {
        Ok(states) => report(ctx, monitor, states, answers),
        Err(error) => tracing::warn!("an AirGradient monitor's settings couldn't be used: {error}"),
    }
    monitor.config = Some(config);
}

/// Reports each state that changed, and the one a call is waiting on.
fn report(
    ctx: &ProtocolContext,
    monitor: &mut Monitor,
    states: BTreeMap<UniqueId, Option<State>>,
    answers: Option<(UniqueId, ContextId)>,
) {
    for (unique_id, state) in states {
        let caused_by = answers
            .as_ref()
            .filter(|(answered, _)| *answered == unique_id)
            .map(|(_, call)| call.clone());
        if caused_by.is_none() && monitor.states.get(&unique_id) == Some(&state) {
            continue;
        }
        ctx.report_state(StateReport {
            unique_id: unique_id.clone(),
            state: state.clone(),
            attributes: BTreeMap::new(),
            caused_by,
            replayed: false,
        });
        monitor.states.insert(unique_id, state);
    }
}

async fn describe(ctx: &ProtocolContext, described: &Described) -> bool {
    if let Err(error) = ctx.describe_device(described.device.clone()).await {
        tracing::warn!("an AirGradient monitor could not be added: {}", error.0);
        return false;
    }
    for entity in &described.entities {
        if let Err(error) = ctx.describe_entity(entity.clone()).await {
            tracing::warn!("an AirGradient sensor could not be added: {}", error.0);
            return false;
        }
    }
    true
}
