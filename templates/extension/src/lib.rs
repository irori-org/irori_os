//! An example Irori extension: AirGradient air monitors on the local network.
//!
//! - `settings.rs`: what a person can set.
//! - `monitor.rs`: the device's own API. Nothing about Irori.
//! - `map.rs`: a reading as an Irori device, its entities and their states.
//! - this file: when to read, what to report, and how to answer a command.

pub mod fake;
mod map;
mod monitor;
mod settings;

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use irori_protocol::{
    AvailabilityTarget, Health, IncomingCall, Protocol, ProtocolContext, ProtocolError,
    ServiceError,
};
use irori_types::{Availability, ContextId, Service, UniqueId};
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;

use crate::map::Described;
use crate::monitor::{Monitor, Reading};
pub use crate::settings::Settings;

/// Failed readings in a row before a monitor is shown as unavailable: one lost reading is common
/// on Wi-Fi.
const MISSES: u32 = 2;
const NO_MONITORS: &str = "no monitors listed: add the address of each monitor to `monitors` in this extension's settings";

#[derive(Debug)]
pub struct AirMonitor;

impl Protocol for AirMonitor {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        drive(ctx, &settings, settings.poll()).await
    }
}

/// A monitor in the settings, and what was last heard from it.
struct Known {
    monitor: Arc<Monitor>,
    misses: u32,
    /// Its device is known to answer at this address.
    online: bool,
    /// Irori refused its device or one of its entities, so its readings are not shown.
    refused: bool,
    serial: Option<String>,
    /// The device Irori has for it, also when Irori refused one of the entities.
    device: Option<UniqueId>,
    /// What Irori took, once it has taken all of it.
    described: Option<Described>,
    /// Every reading it has given since the extension started. A reading that is missing later
    /// becomes unknown; its entity stays.
    seen: BTreeSet<&'static str>,
}

/// The end of a task that asked a monitor something.
struct Done {
    index: usize,
    /// `None` when there is nothing new to report.
    reading: Option<Result<Reading, String>>,
    /// The entity a command changed, and the command's context.
    answers: Option<(UniqueId, ContextId)>,
}

/// Runs until Irori says stop. `poll` is a parameter so that tests do not wait for real polls.
async fn drive(
    mut ctx: ProtocolContext,
    settings: &Settings,
    poll: Duration,
) -> Result<(), ProtocolError> {
    let mut known = Vec::new();
    for address in &settings.monitors {
        known.push(Known {
            monitor: Arc::new(Monitor::new(*address)?),
            misses: 0,
            online: false,
            refused: false,
            serial: None,
            device: None,
            described: None,
            seen: BTreeSet::new(),
        });
    }
    let mut health = health(&known);
    ctx.set_health(health.clone()).await;

    let mut timer = tokio::time::interval(poll);
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Network requests run as tasks, so a slow monitor delays neither the others nor a stop.
    // Dropping the set at the end stops the tasks.
    let mut tasks: JoinSet<Done> = JoinSet::new();
    loop {
        tokio::select! {
            call = ctx.next_call() => {
                let Some(call) = call else { return Ok(()) };
                command(call, &known, &mut tasks);
            }
            _ = timer.tick() => {
                for (index, one) in known.iter().enumerate() {
                    let monitor = Arc::clone(&one.monitor);
                    tasks.spawn(async move {
                        let reading = Some(monitor.read().await);
                        Done { index, reading, answers: None }
                    });
                }
            }
            Some(done) = tasks.join_next() => {
                let done = done?;
                match done.reading {
                    Some(Ok(reading)) => {
                        heard(&ctx, &mut known, done.index, reading, done.answers).await;
                    }
                    Some(Err(why)) => missed(&ctx, &mut known, done.index, &why).await,
                    None => {}
                }
                let now = self::health(&known);
                if now != health {
                    ctx.set_health(now.clone()).await;
                    health = now;
                }
            }
        }
    }
}

fn health(known: &[Known]) -> Health {
    if known.is_empty() {
        return Health::Degraded(NO_MONITORS.to_owned());
    }
    let all = known.len();
    let silent = known.iter().filter(|one| one.misses >= MISSES).count();
    let refused = known.iter().filter(|one| one.refused).count();
    if silent > 0 {
        Health::Degraded(format!("{silent} of {all} monitors do not respond"))
    } else if refused > 0 {
        Health::Degraded(format!(
            "{refused} of {all} monitors cannot be shown: the log has the reason"
        ))
    } else {
        Health::Running
    }
}

/// A monitor answered: describe it if it is new or has changed, then report its states.
async fn heard(
    ctx: &ProtocolContext,
    all: &mut [Known],
    index: usize,
    reading: Reading,
    answers: Option<(UniqueId, ContextId)>,
) {
    all[index].misses = 0;
    if all[index]
        .serial
        .as_ref()
        .is_some_and(|serial| *serial != reading.serial)
    {
        // Another monitor has this address now. The one that had it is no longer heard.
        unavailable(ctx, all, index).await;
        all[index].device = None;
        all[index].described = None;
        all[index].seen.clear();
    }
    let known = &mut all[index];
    known.serial = Some(reading.serial.clone());
    known.seen.extend(reading.values.keys().copied());

    let described = match map::describe(&reading, &known.seen) {
        Ok(described) => described,
        Err(error) => {
            tracing::warn!("a monitor could not be described: {error}");
            known.refused = true;
            return;
        }
    };
    if known.described.as_ref() != Some(&described) {
        // The device goes first: an entity names the device it belongs to.
        if let Err(error) = ctx.describe_device(described.device.clone()).await {
            tracing::warn!("Irori refused a monitor: {error}");
            known.refused = true;
            return;
        }
        known.device = Some(described.device.unique_id.clone());
        // Said also here: for a device that nobody has added yet, describing it again does not
        // change whether it is available.
        if !std::mem::replace(&mut known.online, true) {
            available(ctx, &described).await;
        }
        for entity in &described.entities {
            if let Err(error) = ctx.describe_entity(entity.clone()).await {
                tracing::warn!("Irori refused an entity of a monitor: {error}");
                known.refused = true;
                return;
            }
        }
        known.described = Some(described);
    } else if !known.online {
        available(ctx, &described).await;
        known.online = true;
    }
    known.refused = false;

    match map::reports(&reading, &known.seen, answers.as_ref()) {
        Ok(reports) => {
            for report in reports {
                ctx.report_state(report);
            }
        }
        Err(error) => tracing::warn!("a reading could not be used: {error}"),
    }
}

async fn available(ctx: &ProtocolContext, described: &Described) {
    let device = AvailabilityTarget::Device(described.device.unique_id.clone());
    let _ = ctx.set_availability(device, Availability::Available).await;
}

/// A monitor did not answer, or its answer was not a reading.
async fn missed(ctx: &ProtocolContext, all: &mut [Known], index: usize, why: &str) {
    let known = &mut all[index];
    known.misses = known.misses.saturating_add(1);
    if known.misses == MISSES {
        tracing::warn!(
            "the monitor at {} does not respond: {why}",
            known.monitor.address()
        );
        unavailable(ctx, all, index).await;
    }
}

/// The monitor no longer answers at this address. Its device becomes unavailable, unless it
/// answers at another address in the settings: a router can give a monitor a new address.
async fn unavailable(ctx: &ProtocolContext, all: &mut [Known], index: usize) {
    let was_online = std::mem::replace(&mut all[index].online, false);
    let known = &all[index];
    let elsewhere = all
        .iter()
        .any(|other| other.online && other.serial == known.serial);
    if let Some(device) = known.device.clone().filter(|_| was_online && !elsewhere) {
        let device = AvailabilityTarget::Device(device);
        let _ = ctx
            .set_availability(device, Availability::Unavailable)
            .await;
    }
}

/// Starts a command, or refuses it. Every call has to be answered: Irori waits for up to ten
/// seconds, and the person sees the text of a refusal.
fn command(call: IncomingCall, known: &[Known], tasks: &mut JoinSet<Done>) {
    // After a change of address two entries can have the same serial number: use the one that
    // answers.
    let found = known
        .iter()
        .enumerate()
        .filter(|(_, one)| {
            one.serial
                .as_deref()
                .is_some_and(|serial| map::is_switch(&call.call.unique_id, serial))
        })
        .max_by_key(|(_, one)| one.online);
    let Some((index, one)) = found else {
        return call.reply(Err(ServiceError::failed("no monitor has that switch")));
    };
    let on = match call.call.service {
        Service::SwitchTurnOn => true,
        Service::SwitchTurnOff => false,
        _ => return call.reply(Err(ServiceError::failed("a switch only turns on or off"))),
    };
    if !one.online {
        return call.reply(Err(ServiceError::unavailable(
            "the monitor does not respond; nothing was sent to it",
        )));
    }
    let monitor = Arc::clone(&one.monitor);
    tasks.spawn(async move {
        let answers = (call.call.unique_id.clone(), call.call.context.id.clone());
        match monitor.send_data(on).await {
            Ok(()) => call.reply(Ok(())),
            Err(error) => {
                call.reply(Err(error));
                return Done {
                    index,
                    reading: None,
                    answers: None,
                };
            }
        }
        // Report what the monitor says now, not the value that was asked for.
        Done {
            index,
            reading: Some(monitor.read().await),
            answers: Some(answers),
        }
    });
}
