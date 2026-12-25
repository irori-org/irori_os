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
    /// Irori currently shows its device as available.
    online: bool,
    serial: Option<String>,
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
            serial: None,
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
                        heard(&ctx, &mut known[done.index], reading, done.answers).await;
                    }
                    Some(Err(why)) => missed(&ctx, &mut known[done.index], &why).await,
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
    match known.iter().filter(|one| one.misses >= MISSES).count() {
        0 => Health::Running,
        silent => Health::Degraded(format!(
            "{silent} of {} monitors do not respond",
            known.len()
        )),
    }
}

/// A monitor answered: describe it if it is new or has changed, then report its states.
async fn heard(
    ctx: &ProtocolContext,
    known: &mut Known,
    reading: Reading,
    answers: Option<(UniqueId, ContextId)>,
) {
    known.misses = 0;
    if known
        .serial
        .as_ref()
        .is_some_and(|serial| *serial != reading.serial)
    {
        // Another monitor has this address now. The one that had it is no longer heard.
        unavailable(ctx, known).await;
        known.described = None;
        known.seen.clear();
    }
    known.serial = Some(reading.serial.clone());
    known.seen.extend(reading.values.keys().copied());

    let described = match map::describe(&reading, &known.seen) {
        Ok(described) => described,
        Err(error) => {
            tracing::warn!("a monitor could not be described: {error}");
            return;
        }
    };
    if known.described.as_ref() != Some(&described) {
        // The device goes first: an entity names the device it belongs to.
        if let Err(error) = ctx.describe_device(described.device.clone()).await {
            tracing::warn!("Irori refused a monitor: {error}");
            return;
        }
        for entity in &described.entities {
            if let Err(error) = ctx.describe_entity(entity.clone()).await {
                tracing::warn!("Irori refused an entity of a monitor: {error}");
                return;
            }
        }
        known.described = Some(described);
        // Describing an entity also marks it available.
        known.online = true;
    } else if !known.online {
        let device = AvailabilityTarget::Device(described.device.unique_id.clone());
        let _ = ctx.set_availability(device, Availability::Available).await;
        known.online = true;
    }

    match map::reports(&reading, &known.seen, answers.as_ref()) {
        Ok(reports) => {
            for report in reports {
                ctx.report_state(report);
            }
        }
        Err(error) => tracing::warn!("a reading could not be used: {error}"),
    }
}

/// A monitor did not answer, or its answer was not a reading.
async fn missed(ctx: &ProtocolContext, known: &mut Known, why: &str) {
    known.misses = known.misses.saturating_add(1);
    if known.misses == MISSES {
        tracing::warn!(
            "the monitor at {} does not respond: {why}",
            known.monitor.address()
        );
        unavailable(ctx, known).await;
    }
}

async fn unavailable(ctx: &ProtocolContext, known: &mut Known) {
    if let Some(described) = known.described.as_ref().filter(|_| known.online) {
        let device = AvailabilityTarget::Device(described.device.unique_id.clone());
        let _ = ctx
            .set_availability(device, Availability::Unavailable)
            .await;
    }
    known.online = false;
}

/// Starts a command, or refuses it. Every call has to be answered: Irori waits for up to ten
/// seconds, and the person sees the text of a refusal.
fn command(call: IncomingCall, known: &[Known], tasks: &mut JoinSet<Done>) {
    let found = known.iter().enumerate().find(|(_, one)| {
        one.serial
            .as_deref()
            .is_some_and(|serial| map::is_switch(&call.call.unique_id, serial))
    });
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
