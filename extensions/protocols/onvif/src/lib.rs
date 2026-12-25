//! IP cameras on the local network, over ONVIF and RTSP.
//!
//! Cameras are found with WS-Discovery. Each one needs its own login before anything else can
//! be asked of it, so a camera first shows up on the Add device screen asking for one
//! ([`Waiting`]). Once it has one, it becomes a device with a camera entity, and a page can ask
//! it for a picture.
//!
//! **A refused login is never sent again.** Cameras lock an account after a few failures, and
//! giving any camera its login restarts this extension, so remembering for one run isn't
//! enough. A fingerprint of each refused login is kept in the extension's store, and a camera
//! whose login still matches it waits for a different one without being asked
//! ([`refused`]). Only the camera saying no to the login counts: a timeout or a camera that
//! can't be reached is safe to try again.

mod addresses;
mod discover;
mod events;
mod flac;
mod fmp4;
mod http;
mod live;
mod network;
mod onvif;
mod ptz;
mod refused;
mod relay;
mod reolink;
pub mod settings;
mod soap;
mod talk;
mod trust;

#[cfg(test)]
mod demo;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod fake_reolink;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use irori_protocol::{
    AvailabilityTarget, Health, Incoming, IncomingCall, Protocol, ProtocolContext, ProtocolError,
    ServiceError,
};
use irori_types::{
    Availability, BinarySensorCapabilities, BinarySensorClass, BinarySensorState,
    CameraCapabilities, CameraPreset, CameraState, CameraStatus, Capabilities, DeviceDescription,
    EntityCategory, EntityDescription, LightCapabilities, LightState, LiveQuality, Name,
    SecretRequest, Service, SirenCapabilities, SirenState, State, StateReport, SwitchCapabilities,
    SwitchState, UniqueId, UsernameRequest, Waiting,
};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::discover::Found;
use crate::events::Detects;
use crate::http::HttpError;
use crate::onvif::Info;
use crate::refused::Refusals;
use crate::settings::{Login, Settings};
use crate::soap::Soap;
use crate::trust::{Trust, Verdict};

/// The Cameras protocol.
#[derive(Debug)]
pub struct Cameras;

impl Protocol for Cameras {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let (found, incoming) = mpsc::channel(32);
        let remembered = addresses::Addresses::load(&ctx).await.all();
        let discovery = discover::start(&settings, remembered, found);
        let outcome = drive(settings, ctx, incoming).await;
        discovery.abort();
        outcome
    }
}

/// How long a camera that couldn't be reached is left before it's tried again, when it next
/// answers discovery.
const RETRY: Duration = Duration::from_secs(60);
/// The longest setting a camera up may take, all its questions together.
const SETTING_UP: Duration = Duration::from_secs(90);
const EVENTS: usize = 32;

/// Where one camera stands.
enum Stage {
    /// It has no login yet.
    NeedsLogin,
    /// Its login can't be read.
    BadLogin(String),
    /// It turned down the login it has. Waits for a different one.
    Refused,
    /// Being logged into now.
    Connecting,
    Ready(Arc<Ready>),
    /// It couldn't be reached, or answered strangely. Tried again after `retry`.
    Unreachable {
        why: String,
        retry: Instant,
    },
}

/// A camera that's logged into.
struct Ready {
    soap: Soap,
    info: Info,
}

struct Cam {
    found: Found,
    /// Bumped on each new login attempt, so an answer from an older one is ignored.
    generation: u64,
    stage: Stage,
    /// Whether it has been described to the core in this run.
    described: bool,
    /// How many of its streams are running: it's `streaming` while any are.
    watched: u32,
    /// What follows its events and turns it, while it's logged into. Stopped when that ends.
    tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Its moves go here, when it turns.
    ptz: Option<mpsc::Sender<IncomingCall>>,
    /// Its presets as last read, when it has any.
    presets: Option<Vec<CameraPreset>>,
    /// The sensors described for it.
    sensors: Vec<Detects>,
    /// Calls for its Reolink extras go here, once it has said what it has.
    extras: Option<mpsc::Sender<(reolink::Part, IncomingCall)>>,
    /// The extras described for it.
    parts: Vec<reolink::Part>,
    /// What the network map says of it, once it has been logged into.
    on_map: Option<network::Member>,
    /// Something answered as this camera and couldn't show it's the same one: where, and why.
    /// It got no login; it waits for the person to say the camera moved there.
    doubt: Option<Doubt>,
    /// An address being checked while the camera runs where it is, so it's checked once.
    checking: Option<String>,
    /// When it last answered discovery.
    seen: Instant,
}

/// Something that answered as a camera and couldn't show it's that camera.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Doubt {
    ip: std::net::IpAddr,
    why: String,
    /// Where the person's answer goes in `moved` ([`trust::moved_key`]).
    key: String,
}

impl Cam {
    /// A camera just found, with nothing known of it yet.
    fn new(found: Found) -> Self {
        Self {
            found,
            generation: 0,
            stage: Stage::NeedsLogin,
            described: false,
            watched: 0,
            tasks: Vec::new(),
            ptz: None,
            presets: None,
            sensors: Vec::new(),
            extras: None,
            parts: Vec::new(),
            on_map: None,
            doubt: None,
            checking: None,
            seen: Instant::now(),
        }
    }

    /// Stops what was running for the last login.
    fn stop_tasks(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
        self.ptz = None;
        // Its worker logs out once nothing can send it calls.
        self.extras = None;
    }
}

/// What a background task found out.
enum Event {
    Connected {
        id: String,
        generation: u64,
        ready: Box<Ready>,
        /// What it's known by from now on.
        pin: trust::Pin,
    },
    /// What answered couldn't show it's the camera; it was sent no login.
    Untrusted {
        id: String,
        generation: u64,
        doubt: Doubt,
    },
    /// What a running camera's claimed new address turned out to be.
    Claimed {
        id: String,
        found: Found,
        verdict: Verdict,
        key: String,
    },
    Refused {
        id: String,
        generation: u64,
    },
    Unreachable {
        id: String,
        generation: u64,
        why: String,
    },
    /// A stream started (`true`) or ended.
    Watched {
        id: String,
        started: bool,
    },
    /// One of its sensors changed.
    Detected {
        id: String,
        generation: u64,
        change: events::Change,
    },
    /// Its presets, as just read.
    Presets {
        id: String,
        generation: u64,
        presets: Vec<CameraPreset>,
    },
    /// What its Reolink extras have, or are doing.
    Extras {
        id: String,
        generation: u64,
        report: reolink::Report,
    },
}

/// Runs the protocol against an injected discovery stream. Tests use this so nothing probes the
/// real network.
pub(crate) async fn drive(
    settings: Settings,
    mut ctx: ProtocolContext,
    mut discovery: mpsc::Receiver<Found>,
) -> Result<(), ProtocolError> {
    let mut refusals = Refusals::load(&ctx).await;
    let mut addresses = addresses::Addresses::load(&ctx).await;
    let mut trust = Trust::load(&ctx).await;
    let (events_tx, mut events) = mpsc::channel(EVENTS);
    let mut cams: BTreeMap<String, Cam> = BTreeMap::new();
    let mut generations = 0u64;
    let mut reported_health = Health::Running;
    ctx.set_health(reported_health.clone()).await;
    let mut reported_waiting: Vec<Waiting> = Vec::new();
    let mut reported_map: Vec<network::Member> = Vec::new();

    loop {
        tokio::select! {
            incoming = ctx.next() => {
                let Some(incoming) = incoming else { break Ok(()) };
                handle(incoming, &cams, &events_tx);
            }
            found = discovery.recv() => {
                let Some(found) = found else { break Ok(()) };
                let (id, ip) = (found.id.clone(), found.ip);
                arrive(found, &settings, &refusals, &trust, &mut cams, &mut generations, &events_tx);
                // Only an address the camera was taken at is remembered, not one still checked.
                if cams.get(&id).is_some_and(|cam| cam.found.ip == ip) {
                    addresses.saw(&ctx, &id, ip).await;
                }
            }
            Some(event) = events.recv() => {
                if let Event::Claimed { id, found, verdict, key } = event {
                    let ip = found.ip;
                    claimed(id.clone(), found, (verdict, key), &settings, &refusals, &trust, &mut cams, &mut generations, &events_tx);
                    if cams.get(&id).is_some_and(|cam| cam.found.ip == ip) {
                        addresses.saw(&ctx, &id, ip).await;
                    }
                } else {
                    apply(event, &settings, &ctx, &mut refusals, &mut trust, &mut cams, &events_tx).await?;
                }
            }
        }
        let health = health(&cams);
        if health != reported_health {
            ctx.set_health(health.clone()).await;
            reported_health = health;
        }
        let waiting = waiting(&cams);
        if waiting != reported_waiting {
            ctx.set_waiting(waiting.clone()).await;
            reported_waiting = waiting;
        }
        let map = on_map(&cams);
        if map != reported_map {
            ctx.set_network(network::draw(&map)).await;
            reported_map = map;
        }
    }
}

/// The cameras added, as the network map draws them: connected while logged into.
fn on_map(cams: &BTreeMap<String, Cam>) -> Vec<network::Member> {
    cams.values()
        .filter(|cam| cam.described)
        .filter_map(|cam| {
            let mut member = cam.on_map.clone()?;
            member.online = matches!(cam.stage, Stage::Ready(_));
            Some(member)
        })
        .collect()
}

/// The most cameras the add-on keeps track of, so answers with made-up ids can't grow the
/// table without end.
const MAX_CAMERAS: usize = 128;

/// Whether a camera not seen before can be kept track of. One address stands for at most a
/// few cameras, and when the table is full, the camera that has gone longest without being
/// seen, of those that never got a login, makes way: so made-up ids can't keep real cameras
/// out.
fn room_for(found: &Found, settings: &Settings, cams: &mut BTreeMap<String, Cam>) -> bool {
    let there = cams.values().filter(|cam| cam.found.ip == found.ip).count();
    if there >= crate::discover::MAX_PER_ADDRESS {
        tracing::debug!(ip = %found.ip, "an address answered as more cameras than it can be; left out");
        return false;
    }
    if cams.len() < MAX_CAMERAS {
        return true;
    }
    let stale = cams
        .iter()
        .filter(|(id, cam)| {
            matches!(cam.stage, Stage::NeedsLogin)
                && !cam.described
                && !settings.cameras.contains_key(*id)
        })
        .min_by_key(|(_, cam)| cam.seen)
        .map(|(id, _)| id.clone());
    match stale {
        Some(id) => {
            tracing::info!(camera = %id, "a camera that never got a login was forgotten to make room");
            cams.remove(&id);
            true
        }
        None => {
            tracing::warn!(ip = %found.ip, "something answered as one camera too many; left out");
            false
        }
    }
}

/// A camera answered discovery.
fn arrive(
    found: Found,
    settings: &Settings,
    refusals: &Refusals,
    trust: &Trust,
    cams: &mut BTreeMap<String, Cam>,
    generations: &mut u64,
    events: &mpsc::Sender<Event>,
) {
    if !cams.contains_key(&found.id) && !room_for(&found, settings, cams) {
        return;
    }
    if !cams.contains_key(&found.id) {
        tracing::info!(camera = %found.id, ip = %found.ip, "found a camera");
    }
    let cam = cams
        .entry(found.id.clone())
        .or_insert_with(|| Cam::new(found.clone()));
    cam.seen = Instant::now();
    let moved = cam.found.ip != found.ip || cam.found.device_service != found.device_service;
    // A running camera answering from where it is: whatever answered as it from elsewhere
    // before is no longer worth asking the person about.
    if !moved && matches!(cam.stage, Stage::Ready(_)) && cam.doubt.is_some() {
        tracing::info!(camera = %found.id, "a camera answered from its own address again; the doubt is cleared");
        cam.doubt = None;
    }
    // A camera that's running stays where it is while whatever answered from somewhere else
    // is checked: anything can answer as it, and that mustn't take a working camera down.
    if moved && matches!(cam.stage, Stage::Ready(_)) {
        let address = trust::address_of(&found);
        if cam.checking.as_ref() != Some(&address) {
            cam.checking = Some(address);
            let pin = trust.get(&found.id).cloned();
            let port = settings.https_port.unwrap_or(reolink::PORT);
            let moved = settings.moved.clone();
            let events = events.clone();
            tokio::spawn(async move {
                let (verdict, key) = trust::check(pin.as_ref(), &found, port, &moved).await;
                let id = found.id.clone();
                let _ = events
                    .send(Event::Claimed {
                        id,
                        found,
                        verdict,
                        key,
                    })
                    .await;
            });
        }
        return;
    }
    cam.found = found;
    let start = match &cam.stage {
        // A first sighting, or one still without a usable login: see what the settings have.
        Stage::NeedsLogin | Stage::BadLogin(_) => true,
        // Waiting for a different login; this run's settings can't have one.
        Stage::Refused => false,
        // Already being logged into: one attempt at a time, however many probes it answers.
        Stage::Connecting => false,
        Stage::Ready(_) => moved,
        Stage::Unreachable { retry, .. } => Instant::now() >= *retry || moved,
    };
    if start {
        log_in(cam, settings, refusals, trust, generations, events);
    }
}

/// What a running camera's claimed new address turned out to be: the same camera, so it's
/// logged into there; or not, so it stays where it is and the person is told.
#[allow(clippy::too_many_arguments)]
fn claimed(
    id: String,
    found: Found,
    (verdict, key): (Verdict, String),
    settings: &Settings,
    refusals: &Refusals,
    trust: &Trust,
    cams: &mut BTreeMap<String, Cam>,
    generations: &mut u64,
    events: &mpsc::Sender<Event>,
) {
    let Some(cam) = cams.get_mut(&id) else {
        return;
    };
    cam.checking = None;
    match verdict {
        Verdict::Trusted(_) => {
            tracing::info!(camera = %id, ip = %found.ip, "a camera moved");
            cam.found = found;
            log_in(cam, settings, refusals, trust, generations, events);
        }
        Verdict::Untrusted(why) => {
            tracing::warn!(camera = %id, ip = %found.ip, "something answered as a camera and could not show it is that camera, so it got no login: {why}");
            cam.doubt = Some(Doubt {
                ip: found.ip,
                why,
                key,
            });
        }
        Verdict::NoAnswer => {}
    }
}

/// Starts logging into a camera at `cam.found`, if its settings have a login worth trying.
fn log_in(
    cam: &mut Cam,
    settings: &Settings,
    refusals: &Refusals,
    trust: &Trust,
    generations: &mut u64,
    events: &mpsc::Sender<Event>,
) {
    cam.stage = match settings.cameras.get(&cam.found.id).map(|given| &given.0) {
        None => Stage::NeedsLogin,
        Some(Err(why)) => Stage::BadLogin(why.clone()),
        Some(Ok(login)) if refusals.refused(&cam.found.id, login) => Stage::Refused,
        Some(Ok(login)) => {
            cam.stop_tasks();
            *generations += 1;
            cam.generation = *generations;
            tracing::info!(camera = %cam.found.id, ip = %cam.found.ip, "logging into a camera");
            connect(
                Attempt {
                    found: cam.found.clone(),
                    login: login.clone(),
                    generation: cam.generation,
                    pin: trust.get(&cam.found.id).cloned(),
                    https_port: settings.https_port.unwrap_or(reolink::PORT),
                    moved: settings.moved.clone(),
                },
                events.clone(),
            );
            Stage::Connecting
        }
    };
}

/// One login, and what's needed to decide whether it may go.
struct Attempt {
    found: Found,
    login: Login,
    generation: u64,
    pin: Option<trust::Pin>,
    https_port: u16,
    moved: BTreeMap<String, String>,
}

/// Logs into a camera in the background, once it has shown it's the camera the login is for.
fn connect(attempt: Attempt, events: mpsc::Sender<Event>) {
    tokio::spawn(async move {
        let Attempt {
            found,
            login,
            generation,
            pin,
            https_port,
            moved,
        } = attempt;
        let id = found.id.clone();
        let (verdict, key) = trust::check(pin.as_ref(), &found, https_port, &moved).await;
        let pin = match verdict {
            Verdict::Trusted(pin) => pin,
            Verdict::Untrusted(why) => {
                let doubt = Doubt {
                    ip: found.ip,
                    why,
                    key,
                };
                let _ = events
                    .send(Event::Untrusted {
                        id,
                        generation,
                        doubt,
                    })
                    .await;
                return;
            }
            Verdict::NoAnswer => {
                let why =
                    "its HTTPS did not answer, so it could not show it is the same camera".into();
                let _ = events
                    .send(Event::Unreachable {
                        id,
                        generation,
                        why,
                    })
                    .await;
                return;
            }
        };
        let certificate = pin.certificate.clone();
        let connected =
            tokio::time::timeout(SETTING_UP, onvif::connect(&found, &login, certificate)).await;
        let connected = connected.unwrap_or_else(|_| {
            Err(HttpError::Unreachable(
                "it took too long to answer while being set up".into(),
            ))
        });
        let event = match connected {
            Ok((soap, info)) => Event::Connected {
                id,
                generation,
                ready: Box::new(Ready { soap, info }),
                pin,
            },
            Err(HttpError::Refused) => Event::Refused { id, generation },
            Err(HttpError::Unreachable(why) | HttpError::Failed(why)) => Event::Unreachable {
                id,
                generation,
                why,
            },
        };
        let _ = events.send(event).await;
    });
}

async fn apply(
    event: Event,
    settings: &Settings,
    ctx: &ProtocolContext,
    refusals: &mut Refusals,
    trust: &mut Trust,
    cams: &mut BTreeMap<String, Cam>,
    events_tx: &mpsc::Sender<Event>,
) -> Result<(), ProtocolError> {
    let (id, generation) = match &event {
        Event::Connected { id, generation, .. }
        | Event::Untrusted { id, generation, .. }
        | Event::Refused { id, generation }
        | Event::Unreachable { id, generation, .. }
        | Event::Detected { id, generation, .. }
        | Event::Presets { id, generation, .. }
        | Event::Extras { id, generation, .. } => (id.clone(), *generation),
        // Handled in the loop, since it may start a login.
        Event::Claimed { .. } => return Ok(()),
        Event::Watched { id, started } => {
            if let Some(cam) = cams.get_mut(id) {
                let before = cam.watched;
                cam.watched = if *started {
                    cam.watched.saturating_add(1)
                } else {
                    cam.watched.saturating_sub(1)
                };
                if cam.described && (before == 0) != (cam.watched == 0) {
                    report(ctx, id, cam)?;
                }
            }
            return Ok(());
        }
    };
    let Some(cam) = cams.get_mut(&id) else {
        return Ok(());
    };
    if cam.generation != generation {
        return Ok(());
    }
    match event {
        Event::Connected { ready, pin, .. } => {
            let info = &ready.info;
            if let Some(Ok(login)) = settings.cameras.get(&id).map(|given| &given.0) {
                refusals.accepted(ctx, &id, login).await;
            }
            trust.pin(ctx, &id, pin).await;
            cam.doubt = None;
            tracing::info!(
                camera = %id,
                profiles = %info
                    .profiles
                    .iter()
                    .map(|profile| format!("{} {}x{}", profile.encoding, profile.width, profile.height))
                    .collect::<Vec<_>>()
                    .join(", "),
                pictures = info.snapshot.is_some(),
                talks = info.talk.is_some(),
                "logged into a camera"
            );
            let (device, entities) = describe(&cam.found, info)?;
            let mut added = ctx.describe_device(device).await.is_ok();
            for entity in entities {
                added = added && ctx.describe_entity(entity).await.is_ok();
            }
            if !added {
                tracing::warn!(camera = %id, "a camera could not be added");
                cam.stage = Stage::Unreachable {
                    why: "it could not be added".into(),
                    retry: Instant::now() + RETRY,
                };
                return Ok(());
            }
            cam.described = true;
            if let Ok(device) = UniqueId::try_from(id.as_str()) {
                cam.on_map = Some(network::Member {
                    device,
                    name: device_name(&cam.found, info).to_string(),
                    model: info.model.clone(),
                    online: true,
                    wired: info.wired,
                });
            }
            cam.sensors = info.detects.clone();
            cam.presets = info
                .turns
                .as_ref()
                .filter(|turning| turning.abilities.presets)
                .map(|_| Vec::new());
            available(ctx, &id, Availability::Available).await;
            report(ctx, &id, cam)?;
            let ready = Arc::new(*ready);
            start_tasks(cam, &id, generation, &ready, settings, events_tx);
            cam.stage = Stage::Ready(ready);
        }
        Event::Untrusted { doubt, .. } => {
            tracing::warn!(camera = %id, ip = %doubt.ip, "something answered as a camera and could not show it is that camera, so it got no login: {}", doubt.why);
            cam.stop_tasks();
            if cam.described {
                available(ctx, &id, Availability::Unavailable).await;
            }
            cam.stage = Stage::Unreachable {
                why: doubt.why.clone(),
                retry: Instant::now() + RETRY,
            };
            cam.doubt = Some(doubt);
        }
        Event::Claimed { .. } => {}
        Event::Refused { .. } => {
            tracing::warn!(camera = %id, "a camera refused its login; it will not be tried again until it is given a different one");
            if let Some(Ok(login)) = settings.cameras.get(&id).map(|given| &given.0) {
                refusals.refuse(ctx, &id, login).await;
            }
            cam.stop_tasks();
            if cam.described {
                available(ctx, &id, Availability::Unavailable).await;
            }
            cam.stage = Stage::Refused;
        }
        Event::Unreachable { why, .. } => {
            tracing::warn!(camera = %id, "a camera could not be set up: {why}");
            cam.stop_tasks();
            if cam.described {
                available(ctx, &id, Availability::Unavailable).await;
            }
            cam.stage = Stage::Unreachable {
                why,
                retry: Instant::now() + RETRY,
            };
        }
        Event::Detected { change, .. } => {
            if !cam.described || !matches!(cam.stage, Stage::Ready(_)) {
                return Ok(());
            }
            // A camera can notice something it didn't list: its sensor is added then.
            if !cam.sensors.contains(&change.detects) {
                if ctx
                    .describe_entity(sensor(&id, change.detects)?)
                    .await
                    .is_err()
                {
                    return Ok(());
                }
                cam.sensors.push(change.detects);
            }
            ctx.report_state(StateReport {
                unique_id: sensor_entity(&id, change.detects)?,
                state: Some(State::BinarySensor(BinarySensorState { on: change.on })),
                attributes: BTreeMap::new(),
                caused_by: None,
                replayed: false,
            });
        }
        Event::Presets { presets, .. } => {
            if cam.presets.is_some() && cam.presets.as_ref() != Some(&presets) {
                cam.presets = Some(presets);
                report(ctx, &id, cam)?;
            }
        }
        Event::Extras { report, .. } => {
            if !cam.described || !matches!(cam.stage, Stage::Ready(_)) {
                return Ok(());
            }
            match report {
                reolink::Report::Offers(offers) => {
                    if let (Some(member), Some(wired)) = (cam.on_map.as_mut(), offers.wired) {
                        member.wired = Some(wired);
                    }
                    for part in offers.parts {
                        if ctx
                            .describe_entity(extra(&id, part, offers.dimmable)?)
                            .await
                            .is_ok()
                        {
                            cam.parts.push(part);
                        }
                    }
                }
                reolink::Report::Now(part, now) => {
                    if cam.parts.contains(&part) {
                        ctx.report_state(StateReport {
                            unique_id: extra_entity(&id, part)?,
                            state: Some(extra_state(part, now)),
                            attributes: BTreeMap::new(),
                            caused_by: None,
                            replayed: false,
                        });
                    }
                }
            }
        }
        // Handled above, before the generation check.
        Event::Watched { .. } => {}
    }
    Ok(())
}

/// The camera's state: `streaming` while anyone watches, else `idle`, with its presets.
fn report(ctx: &ProtocolContext, id: &str, cam: &Cam) -> Result<(), ProtocolError> {
    ctx.report_state(StateReport {
        unique_id: camera_entity(id)?,
        state: Some(State::Camera(CameraState {
            state: if cam.watched > 0 {
                CameraStatus::Streaming
            } else {
                CameraStatus::Idle
            },
            motion_detection: None,
            presets: cam.presets.clone(),
        })),
        attributes: BTreeMap::new(),
        caused_by: None,
        replayed: false,
    });
    Ok(())
}

/// Follows a camera's events and starts its PTZ worker, for this login.
fn start_tasks(
    cam: &mut Cam,
    id: &str,
    generation: u64,
    ready: &Arc<Ready>,
    settings: &Settings,
    events_tx: &mpsc::Sender<Event>,
) {
    let reolink = ready
        .info
        .manufacturer
        .as_deref()
        .is_some_and(|maker| maker.to_ascii_lowercase().contains("reolink"));
    if reolink && let Some(login) = ready.soap.login.clone() {
        let port = settings.https_port.unwrap_or(reolink::PORT);
        let api = reolink::Api::new(ready.soap.camera.clone(), port, login);
        let (calls_tx, calls) = mpsc::channel(4);
        let (reports_tx, mut reports) = mpsc::channel(8);
        // Not aborted with the others: it ends when `calls` closes, logging out first.
        tokio::spawn(reolink::run(api, calls, reports_tx));
        let tx = events_tx.clone();
        let who = id.to_owned();
        cam.tasks.push(tokio::spawn(async move {
            while let Some(report) = reports.recv().await {
                let event = Event::Extras {
                    id: who.clone(),
                    generation,
                    report,
                };
                if tx.send(event).await.is_err() {
                    return;
                }
            }
        }));
        cam.extras = Some(calls_tx);
        cam.parts.clear();
    }
    if let Some(target) = ready.info.events.clone()
        && !ready.info.detects.is_empty()
    {
        let (changes_tx, mut changes) = mpsc::channel(32);
        let soap = ready.soap.clone();
        let detects = ready.info.detects.clone();
        let tx = events_tx.clone();
        let who = id.to_owned();
        let device = cam.found.device_service.clone();
        cam.tasks.push(tokio::spawn(async move {
            // Turned down, but the camera still takes the login: following starts again, after
            // a pause, rather than leaving the sensors quiet.
            while let Err(HttpError::Refused) =
                events::follow(&soap, &target, &detects, &changes_tx).await
            {
                if report_refusal(&tx, &soap, &device, who.clone(), generation).await {
                    return;
                }
                tokio::time::sleep(EVENTS_AGAIN).await;
            }
        }));
        let tx = events_tx.clone();
        let who = id.to_owned();
        cam.tasks.push(tokio::spawn(async move {
            while let Some(change) = changes.recv().await {
                let event = Event::Detected {
                    id: who.clone(),
                    generation,
                    change,
                };
                if tx.send(event).await.is_err() {
                    return;
                }
            }
        }));
    }
    if let (Some(turning), Some(service)) =
        (ready.info.turns.clone(), ready.info.ptz_service.clone())
    {
        let (calls_tx, calls) = mpsc::channel(4);
        let (reports_tx, mut reports) = mpsc::channel(4);
        let worker = ptz::Ptz {
            soap: ready.soap.clone(),
            service,
            token: turning.token,
        };
        cam.tasks.push(tokio::spawn(ptz::run(
            worker,
            turning.abilities.presets,
            calls,
            reports_tx,
        )));
        let tx = events_tx.clone();
        let who = id.to_owned();
        let soap = ready.soap.clone();
        let device = cam.found.device_service.clone();
        cam.tasks.push(tokio::spawn(async move {
            while let Some(report) = reports.recv().await {
                let event = match report {
                    ptz::Report::Presets(presets) => Event::Presets {
                        id: who.clone(),
                        generation,
                        presets,
                    },
                    ptz::Report::Refused => {
                        report_refusal(&tx, &soap, &device, who.clone(), generation).await;
                        continue;
                    }
                };
                if tx.send(event).await.is_err() {
                    return;
                }
            }
        }));
        cam.ptz = Some(calls_tx);
    }
}

async fn available(ctx: &ProtocolContext, id: &str, availability: Availability) {
    let Ok(device) = UniqueId::try_from(id) else {
        return;
    };
    if ctx
        .set_availability(AvailabilityTarget::Device(device), availability)
        .await
        .is_err()
    {
        tracing::warn!(camera = %id, "a camera's availability could not be set");
    }
}

/// Handles something from the core.
fn handle(incoming: Incoming, cams: &BTreeMap<String, Cam>, events: &mpsc::Sender<Event>) {
    match incoming {
        Incoming::Ask(ask) => ask.reply(Err("cameras answer no questions".into())),
        // Never sent: its manifest doesn't say `tidies_up`.
        Incoming::Removing(removing) => removing.reply(Ok(())),
        Incoming::Call(call) => {
            let extra = reolink::Part::ALL.into_iter().find_map(|part| {
                let id = call
                    .call
                    .unique_id
                    .as_str()
                    .strip_prefix(part.key())?
                    .strip_prefix(':')?;
                Some((part, cams.get(id)?))
            });
            if let Some((part, cam)) = extra {
                match cam.extras.as_ref().filter(|_| cam.parts.contains(&part)) {
                    Some(worker) => {
                        if let Err(error) = worker.try_send((part, call)) {
                            let (_, call) = match error {
                                mpsc::error::TrySendError::Full(pair)
                                | mpsc::error::TrySendError::Closed(pair) => pair,
                            };
                            call.reply(Err(ServiceError::unavailable(
                                "the camera is still busy with the last change",
                            )));
                        }
                    }
                    None => call.reply(Err(ServiceError::unavailable(
                        "the camera cannot be reached",
                    ))),
                }
                return;
            }
            let moves = matches!(
                call.call.service,
                Service::CameraMove(_) | Service::CameraStop | Service::CameraGoToPreset(_)
            );
            let worker = call
                .call
                .unique_id
                .as_str()
                .strip_prefix("camera:")
                .and_then(|id| cams.get(id))
                .and_then(|cam| cam.ptz.as_ref());
            match (moves, worker) {
                (true, Some(worker)) => {
                    if let Err(error) = worker.try_send(call) {
                        let call = match error {
                            mpsc::error::TrySendError::Full(call)
                            | mpsc::error::TrySendError::Closed(call) => call,
                        };
                        call.reply(Err(ServiceError::failed(
                            "the camera is still busy with the last move",
                        )));
                    }
                }
                (true, None) => call.reply(Err(ServiceError::unavailable(
                    "the camera cannot be reached",
                ))),
                (false, _) => call.reply(Err(ServiceError::failed("this camera cannot do that"))),
            }
        }
        Incoming::Action(action) => action.reply(Err("this extension has no actions".into())),
        Incoming::Unpair(unpair) => unpair.reply(Err("cameras are not paired".into())),
        Incoming::Page(page) => page.answer(Err("this extension has no page of its own".into())),
        Incoming::Picture(picture) => {
            let ready = ready_for(cams, picture.unique_id.as_str());
            let (id, ready) = match ready {
                Ok(pair) => pair,
                Err(why) => {
                    picture.reply(Err(why));
                    return;
                }
            };
            let Some(snapshot) = ready.info.snapshot.clone() else {
                picture.reply(Err("this camera only sends live video".into()));
                return;
            };
            let generation = cams.get(&id).map_or(0, |cam| cam.generation);
            let device = cams.get(&id).map(|cam| cam.found.device_service.clone());
            let events = events.clone();
            tokio::spawn(async move {
                match onvif::picture(&ready.soap, &snapshot).await {
                    Ok(taken) => picture.reply(Ok(taken)),
                    Err(HttpError::Refused) => {
                        picture.reply(Err("the camera refused its login".into()));
                        if let Some(device) = device {
                            report_refusal(&events, &ready.soap, &device, id, generation).await;
                        }
                    }
                    Err(error) => picture.reply(Err(error.to_string())),
                }
            });
        }
        Incoming::Live(live) => {
            let (id, ready) = match ready_for(cams, live.unique_id.as_str()) {
                Ok(pair) => pair,
                Err(why) => {
                    live.feed.end(Some(why));
                    return;
                }
            };
            let profile = match live.quality {
                LiveQuality::Low => ready.info.low().or_else(|| ready.info.high()),
                LiveQuality::High => ready.info.high(),
            };
            let (Some(stream), Some(login)) = (
                profile.and_then(|profile| profile.stream.clone()),
                ready.soap.login.clone(),
            ) else {
                live.feed
                    .end(Some("this camera has no video stream".into()));
                return;
            };
            if ready.soap.camera.turned_down.is_set() {
                live.feed.end(Some("the camera refused its login".into()));
                return;
            }
            let generation = cams.get(&id).map_or(0, |cam| cam.generation);
            let device = cams.get(&id).map(|cam| cam.found.device_service.clone());
            let ip = ready.soap.camera.ip;
            let events = events.clone();
            tokio::spawn(async move {
                let _ = events
                    .send(Event::Watched {
                        id: id.clone(),
                        started: true,
                    })
                    .await;
                let ended = live::run(&stream, ip, &login, live).await;
                let _ = events
                    .send(Event::Watched {
                        id: id.clone(),
                        started: false,
                    })
                    .await;
                if ended == live::Ended::Refused
                    && login_really_refused(&ready.soap, device.as_ref(), ip).await
                {
                    let _ = events.send(Event::Refused { id, generation }).await;
                }
            });
        }
        Incoming::Talk(talk) => {
            let (id, ready) = match ready_for(cams, talk.unique_id.as_str()) {
                Ok(pair) => pair,
                Err(why) => {
                    talk.line.end(Some(why));
                    return;
                }
            };
            let (Some(track), Some(login)) = (ready.info.talk.clone(), ready.soap.login.clone())
            else {
                talk.line.end(Some("this camera has no speaker".into()));
                return;
            };
            if ready.soap.camera.turned_down.is_set() {
                talk.line.end(Some("the camera refused its login".into()));
                return;
            }
            let generation = cams.get(&id).map_or(0, |cam| cam.generation);
            let device = cams.get(&id).map(|cam| cam.found.device_service.clone());
            let ip = ready.soap.camera.ip;
            let events = events.clone();
            tokio::spawn(async move {
                if talk::run(&track, ip, &login, talk).await == talk::Ended::Refused
                    && login_really_refused(&ready.soap, device.as_ref(), ip).await
                {
                    let _ = events.send(Event::Refused { id, generation }).await;
                }
            });
        }
        Incoming::History(history) => {
            history.reply(Err("cameras keep no history of their own".into()));
        }
    }
}

/// A call made after logging in was turned down. Cameras say the same when the login is wrong
/// and when it only lacks the right for that one call (a view-only account pressing an arrow),
/// so it counts as a refused login only when ONVIF turns it down too.
/// Whether it was refused.
async fn report_refusal(
    events: &mpsc::Sender<Event>,
    soap: &Soap,
    device: &crate::http::Target,
    id: String,
    generation: u64,
) -> bool {
    let refused = login_really_refused(soap, Some(device), soap.camera.ip).await;
    if refused {
        let _ = events.send(Event::Refused { id, generation }).await;
    }
    refused
}

/// How long events wait to be followed again after a call the login wasn't allowed.
const EVENTS_AGAIN: Duration = Duration::from_secs(30);

/// Whether a login a call turned down is really refused: asked once more over ONVIF, which is
/// what counts. RTSP also says no for a stale nonce or too many sessions, any call can be one
/// the account isn't allowed, and a refusal stops the camera until someone types a new password.
async fn login_really_refused(
    soap: &Soap,
    device: Option<&crate::http::Target>,
    ip: std::net::IpAddr,
) -> bool {
    let Some(device) = device else {
        return false;
    };
    match onvif::still_takes_login(soap, device).await {
        Err(HttpError::Refused) => true,
        Ok(()) => {
            tracing::info!(%ip, "a camera turned its login down for one call, but ONVIF still takes it; not counted");
            false
        }
        Err(error) => {
            tracing::info!(%ip, "a camera turned its login down for one call, and ONVIF could not be asked ({error}); not counted");
            false
        }
    }
}

/// The logged-in camera an entity belongs to, or why there isn't one.
fn ready_for(cams: &BTreeMap<String, Cam>, entity: &str) -> Result<(String, Arc<Ready>), String> {
    let id = entity
        .strip_prefix("camera:")
        .ok_or_else(|| "no camera has that entity".to_owned())?;
    let cam = cams
        .get(id)
        .ok_or_else(|| "no camera has that entity".to_owned())?;
    match &cam.stage {
        Stage::Ready(ready) => Ok((id.to_owned(), Arc::clone(ready))),
        Stage::Refused => Err("the camera refused its login".into()),
        _ => Err("the camera cannot be reached".into()),
    }
}

fn camera_entity(id: &str) -> Result<UniqueId, ProtocolError> {
    UniqueId::try_from(format!("camera:{id}"))
        .map_err(|error| ProtocolError::new(error.to_string()))
}

/// The device, its camera entity, and a sensor for each thing it notices.
fn describe(
    found: &Found,
    info: &Info,
) -> Result<(DeviceDescription, Vec<EntityDescription>), ProtocolError> {
    let device_id = UniqueId::try_from(found.id.as_str())
        .map_err(|error| ProtocolError::new(error.to_string()))?;
    let device = DeviceDescription {
        unique_id: device_id.clone(),
        name: device_name(found, info),
        manufacturer: info.manufacturer.clone(),
        model: info.model.clone().or_else(|| found.hardware.clone()),
        sw_version: info.firmware.clone(),
        hw_version: None,
        serial_number: info.serial.clone(),
        suggested_area: None,
        via_device_unique_id: None,
        connections: Vec::new(),
    };
    let entity = EntityDescription {
        room_of: None,
        table: None,
        description: None,
        unique_id: camera_entity(&found.id)?,
        name: None,
        device_unique_id: Some(device_id),
        suggested_object_id: None,
        capabilities: Capabilities::Camera(capabilities(info)),
        entity_category: None,
    };
    let mut entities = vec![entity];
    for detects in &info.detects {
        entities.push(sensor(&found.id, *detects)?);
    }
    Ok((device, entities))
}

fn sensor_entity(id: &str, detects: Detects) -> Result<UniqueId, ProtocolError> {
    UniqueId::try_from(format!("{}:{id}", detects.key()))
        .map_err(|error| ProtocolError::new(error.to_string()))
}

/// The binary sensor for one thing a camera notices.
fn sensor(id: &str, detects: Detects) -> Result<EntityDescription, ProtocolError> {
    let device = UniqueId::try_from(id).map_err(|error| ProtocolError::new(error.to_string()))?;
    Ok(EntityDescription {
        room_of: None,
        table: None,
        description: None,
        unique_id: sensor_entity(id, detects)?,
        name: Some(name_of(detects.name())),
        device_unique_id: Some(device),
        suggested_object_id: None,
        capabilities: Capabilities::BinarySensor(BinarySensorCapabilities {
            device_class: match detects {
                Detects::Motion => Some(BinarySensorClass::Motion),
                Detects::Person => Some(BinarySensorClass::Occupancy),
                Detects::Vehicle | Detects::Animal => None,
            },
        }),
        entity_category: None,
    })
}

fn extra_entity(id: &str, part: reolink::Part) -> Result<UniqueId, ProtocolError> {
    UniqueId::try_from(format!("{}:{id}", part.key()))
        .map_err(|error| ProtocolError::new(error.to_string()))
}

/// The entity for one of a Reolink's extras.
fn extra(
    id: &str,
    part: reolink::Part,
    dimmable: bool,
) -> Result<EntityDescription, ProtocolError> {
    use reolink::Part;
    let device = UniqueId::try_from(id).map_err(|error| ProtocolError::new(error.to_string()))?;
    let (capabilities, entity_category) = match part {
        Part::Spotlight => (
            Capabilities::Light(LightCapabilities {
                brightness: dimmable,
                ..LightCapabilities::default()
            }),
            None,
        ),
        Part::Siren => (
            Capabilities::Siren(SirenCapabilities {
                duration: true,
                ..SirenCapabilities::default()
            }),
            None,
        ),
        Part::Infrared | Part::StatusLight => (
            Capabilities::Switch(SwitchCapabilities::default()),
            Some(EntityCategory::Config),
        ),
    };
    Ok(EntityDescription {
        room_of: None,
        table: None,
        description: None,
        unique_id: extra_entity(id, part)?,
        name: Some(name_of(part.name())),
        device_unique_id: Some(device),
        suggested_object_id: None,
        capabilities,
        entity_category,
    })
}

fn extra_state(part: reolink::Part, now: reolink::Now) -> State {
    match (part, now) {
        (_, reolink::Now::Light { on, brightness }) => State::Light(LightState {
            on,
            brightness,
            color_mode: None,
            color_temp_kelvin: None,
            rgb: None,
        }),
        (reolink::Part::Siren, reolink::Now::On(on)) => State::Siren(SirenState { on }),
        (_, reolink::Now::On(on)) => State::Switch(SwitchState { on }),
    }
}

/// What it can do: live video at the qualities it has a stream for.
fn capabilities(info: &Info) -> CameraCapabilities {
    let streams = |profile: Option<&onvif::Profile>| profile.is_some_and(|p| p.stream.is_some());
    let mut qualities = Vec::new();
    if streams(info.low()) {
        qualities.push(LiveQuality::Low);
    }
    if streams(info.high()) {
        qualities.push(LiveQuality::High);
    }
    let abilities = info
        .turns
        .as_ref()
        .map(|turning| turning.abilities)
        .unwrap_or_default();
    CameraCapabilities {
        live: !qualities.is_empty(),
        qualities,
        pan_tilt: abilities.pan_tilt,
        zoom: abilities.zoom,
        presets: abilities.presets,
        talk: info.talk.is_some(),
        ..CameraCapabilities::default()
    }
}

/// What to call it: its maker and model, which is what cameras' own names rarely are
/// (a Reolink announces itself as `IPC-BO`).
fn device_name(found: &Found, info: &Info) -> Name {
    let maker = info.manufacturer.as_deref().unwrap_or_default().trim();
    let text = match info.model.as_deref().or(found.hardware.as_deref()) {
        Some(model)
            if !maker.is_empty()
                && !model
                    .to_ascii_lowercase()
                    .contains(&maker.to_ascii_lowercase()) =>
        {
            format!("{maker} {model}")
        }
        Some(model) => model.to_owned(),
        None => found.name.clone(),
    };
    name_of(&text)
}

fn name_of(text: &str) -> Name {
    let short: String = text.trim().chars().take(100).collect();
    Name::try_from(short.trim()).unwrap_or_else(|_| Name::try_from("Camera").expect("a name"))
}

/// What the Add device screen shows for cameras that need a login.
fn waiting(cams: &BTreeMap<String, Cam>) -> Vec<Waiting> {
    cams.values()
        .filter_map(|cam| {
            if let Some(doubt) = &cam.doubt {
                return Some(moved_here(cam, doubt));
            }
            let reason = match &cam.stage {
                Stage::NeedsLogin => "it needs the camera's login".to_owned(),
                Stage::BadLogin(why) => why.clone(),
                Stage::Refused => "the camera refused that login".to_owned(),
                _ => return None,
            };
            Some(Waiting {
                unique_id: UniqueId::try_from(cam.found.id.as_str()).ok()?,
                name: name_of(cam.found.hardware.as_deref().unwrap_or(&cam.found.name)),
                reason,
                secret: Some(SecretRequest {
                    path: vec!["cameras".to_owned(), cam.found.id.clone()],
                    label: "Password".to_owned(),
                    hint: Some(
                        "the camera's own login; for a Tapo camera, make one in the Tapo app, \
                         under the camera's Advanced settings, then Camera account"
                            .to_owned(),
                    ),
                    username: Some(UsernameRequest {
                        label: "Username".to_owned(),
                        placeholder: Some("admin".to_owned()),
                    }),
                }),
                link: None,
                copy: None,
            })
        })
        .collect()
}

fn health(cams: &BTreeMap<String, Cam>) -> Health {
    let unreachable: Vec<&str> = cams
        .values()
        .filter_map(|cam| match &cam.stage {
            Stage::Unreachable { why, .. } => Some(why.as_str()),
            _ => None,
        })
        .collect();
    match unreachable.as_slice() {
        [] => Health::Running,
        [why] => Health::Degraded(format!("a camera cannot be set up: {why}")),
        many => Health::Degraded(format!("{} cameras cannot be set up", many.len())),
    }
}

/// The waiting entry for a camera something else answered as: type the new address to say the
/// camera really moved there.
fn moved_here(cam: &Cam, doubt: &Doubt) -> Waiting {
    Waiting {
        unique_id: UniqueId::try_from(cam.found.id.as_str())
            .unwrap_or_else(|_| UniqueId::try_from("camera").expect("a valid id")),
        name: name_of(cam.found.hardware.as_deref().unwrap_or(&cam.found.name)),
        reason: format!(
            "something answered as this camera, but {}, so it was not sent the login. If you \
             moved the camera, or reset it, type its new address to trust it there",
            doubt.why
        ),
        secret: Some(SecretRequest {
            path: vec!["moved".to_owned(), doubt.key.clone()],
            label: "Its new address".to_owned(),
            hint: Some(format!(
                "{}, if that is your camera; otherwise leave this, and nothing gets the login",
                doubt.ip
            )),
            username: None,
        }),
        link: None,
        copy: None,
    }
}
