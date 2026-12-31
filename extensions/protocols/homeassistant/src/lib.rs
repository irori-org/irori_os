//! The Home Assistant extension: a Home Assistant's devices, rooms and floors in Irori, while
//! Home Assistant keeps running them (milestone 11, issue #128).
//!
//! It signs in to Home Assistant's WebSocket API with a long-lived token, reads its floors, areas,
//! devices, entities and states, and follows their changes (`subscribe_entities`, and the
//! registries' own events). A command given in Irori becomes a `call_service`. It never changes
//! anything else in Home Assistant (see [`client`]).
//!
//! It goes easy on the core (see [`throttle`]): at most [`model::MAX_ENTITIES`] entities, each
//! sensor reporting at most once a second, about 150 reports a second in all, and nothing
//! reported that hasn't changed. Connection trouble is its own to handle: it reconnects with its
//! own backoff (a second, doubling to a minute) and marks what it brought over unavailable
//! meanwhile, so the host's restart is never needed.

pub mod acts_on;
pub mod automations;
pub mod client;
pub mod http;
pub mod live;
pub mod model;
pub mod network;
pub mod past;
pub mod settings;
pub mod throttle;
pub mod transport;
pub mod twins;

#[cfg(test)]
mod demo;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::time::Duration;

use futures_util::StreamExt as _;
use irori_protocol::{
    AvailabilityTarget, Health, Incoming, IncomingAsk, IncomingCall, IncomingHistory, IncomingLive,
    IncomingPicture, IncomingRemoving, Past, Picture, Protocol, ProtocolContext, ProtocolError,
    ServiceError,
};
use irori_types::{
    Availability, Capabilities, ContextId, DeviceDescription, EntityDescription, SecretRequest,
    State, StateReport, SuggestedLayout, UniqueId, Unmodeled, Waiting,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::client::{Client, ConnectError, Connection, Event, HaError, Outgoing, REGISTRY_EVENTS};
use crate::model::{Bridged, HaState, Plan, Reading, Registry};
use crate::settings::Settings;
use crate::throttle::Throttle;
use crate::transport::Transport;
use crate::twins::Held;

/// The extension, for [`irori_protocol::serve`].
#[derive(Debug)]
pub struct HomeAssistant;

impl Protocol for HomeAssistant {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    fn run(
        config: Settings,
        ctx: ProtocolContext,
    ) -> impl Future<Output = Result<(), ProtocolError>> + Send {
        drive(config, ctx, Timing::default())
    }
}

/// How long it waits for things. Tests make it quick.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// The first wait before connecting again.
    pub first_retry: Duration,
    /// The longest wait between tries.
    pub most_retry: Duration,
    /// The wait after Home Assistant refused the token, or it can't read the registries.
    pub refused_retry: Duration,
    /// How long registry changes settle before they're read again: a restart of an integration
    /// sends dozens at once. Each further change waits this long again, up to
    /// [`SETTLE_MOST`] times it in all.
    pub settle: Duration,
    /// How often it looks again while Home Assistant is starting.
    pub starting_retry: Duration,
    /// A connection that lasted this long starts the backoff over.
    pub steady: Duration,
    /// How often a batch of reports leaves ([`throttle::TICK`]).
    pub tick: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            first_retry: Duration::from_secs(1),
            most_retry: Duration::from_secs(60),
            refused_retry: Duration::from_secs(300),
            settle: Duration::from_secs(2),
            starting_retry: Duration::from_secs(5),
            steady: Duration::from_secs(60),
            tick: throttle::TICK,
        }
    }
}

/// The longest a burst of registry changes puts off reading them again, in [`Timing::settle`]s.
const SETTLE_MOST: u32 = 5;
/// How many events are handled before a person's request gets another look.
const BATCH: usize = 256;
/// How long a command's Home Assistant context is remembered, to tell which change it caused.
const CAUSE_KEPT: Duration = Duration::from_secs(30);
/// The waiting item while the token can't read the registries.
const NOT_ADMIN: &str = "homeassistant-not-admin";
/// What a request is told while Home Assistant isn't there.
const NOT_CONNECTED: &str = "Home Assistant is not connected right now";
/// The most a picture can be (`docs/specs/protocols.md` §5.2), and how long it can take.
const PICTURE_MOST: usize = 2_000_000;
const PICTURE_WITHIN: Duration = Duration::from_millis(4500);
/// How long reading an automation's or a script's setup may take.
const SETUP_WITHIN: Duration = Duration::from_secs(10);
/// The picture types Irori takes.
const PICTURE_TYPES: [&str; 4] = ["image/jpeg", "image/png", "image/webp", "image/svg+xml"];

/// Answers what this extension doesn't do: actions, unpairing and talking.
fn turn_away(incoming: Incoming) {
    match incoming {
        Incoming::Action(action) => action.reply(Err("Home Assistant has no actions here".into())),
        Incoming::Unpair(unpair) => {
            unpair.reply(Err(
                "remove it in Home Assistant; it leaves Irori too".into()
            ));
        }
        Incoming::Talk(talk) => talk.line.end(Some(
            "you cannot talk through a camera in Home Assistant from Irori".into(),
        )),
        // Answered by the session; here only when it isn't connected.
        Incoming::History(history) => history.reply(Err(NOT_CONNECTED.into())),
        Incoming::Ask(ask) => ask.reply(Err(NOT_CONNECTED.into())),
        Incoming::Removing(removing) => removing.reply(Err(NOT_CONNECTED.into())),
        // Never sent: its manifest doesn't say `webhook`.
        Incoming::Webhook(hook) => hook.reply(Err(NOT_CONNECTED.into())),
        Incoming::Call(_) | Incoming::Picture(_) | Incoming::Live(_) => {}
    }
}

/// Why Home Assistant can't be reached, for the extension's page. With no address given, it says
/// it looked on this machine, and that a Home Assistant anywhere else needs its address.
fn unreachable(settings: &Settings, why: String) -> String {
    if settings.on_this_machine() {
        format!(
            "could not reach the Home Assistant on this machine ({}): {why}. If it runs on another machine, or on another port, enter its address in this extension's settings",
            settings::ON_THIS_MACHINE
        )
    } else {
        why
    }
}

/// Runs until told to stop. Never fails: Home Assistant going away is waited out here.
pub async fn drive(
    settings: Settings,
    mut ctx: ProtocolContext,
    timing: Timing,
) -> Result<(), ProtocolError> {
    let mut bridge = Bridge::default();
    bridge.recall(&ctx).await;
    let transport = match Transport::of(&settings) {
        Ok(transport) => transport,
        Err(why) => {
            ctx.set_health(Health::Degraded(why)).await;
            while_waiting(&mut ctx, &mut bridge, std::future::pending::<()>()).await;
            return Ok(());
        }
    };
    let mut retry = timing.first_retry;
    loop {
        let Some(connected) = while_waiting(
            &mut ctx,
            &mut bridge,
            client::connect(&transport, settings.token.expose()),
        )
        .await
        else {
            return Ok(());
        };
        let wait = match connected {
            Ok(connection) => {
                let started = Instant::now();
                match session(
                    &settings,
                    &transport,
                    &mut ctx,
                    &mut bridge,
                    connection,
                    timing,
                )
                .await
                {
                    Ended::Stopped => return Ok(()),
                    Ended::NotAdmin => timing.refused_retry,
                    Ended::Lost(why) => {
                        tracing::warn!(%why, "lost Home Assistant");
                        bridge.lost(&ctx).await;
                        ctx.set_health(Health::Degraded(format!(
                            "lost Home Assistant ({why}); connecting again"
                        )))
                        .await;
                        if started.elapsed() >= timing.steady {
                            retry = timing.first_retry;
                        }
                        retry
                    }
                }
            }
            Err(ConnectError::Refused(why)) => {
                bridge.lost(&ctx).await;
                ctx.set_health(Health::Degraded(why)).await;
                timing.refused_retry
            }
            Err(ConnectError::Unreachable(why)) => {
                bridge.lost(&ctx).await;
                ctx.set_health(Health::Degraded(unreachable(&settings, why)))
                    .await;
                retry
            }
        };
        if while_waiting(&mut ctx, &mut bridge, tokio::time::sleep(wait))
            .await
            .is_none()
        {
            return Ok(());
        }
        if wait == retry {
            retry = (retry * 2).min(timing.most_retry);
        }
    }
}

/// Waits for `future`, answering commands meanwhile: Home Assistant isn't there to take them.
/// `None` once the extension should stop.
async fn while_waiting<T>(
    ctx: &mut ProtocolContext,
    bridge: &mut Bridge,
    future: impl Future<Output = T>,
) -> Option<T> {
    let future = std::pin::pin!(future);
    let mut future = future;
    loop {
        tokio::select! {
            biased;
            incoming = ctx.next() => match incoming {
                Some(Incoming::Call(call)) => call.reply(Err(ServiceError::unavailable(
                    NOT_CONNECTED,
                ))),
                Some(Incoming::Picture(picture)) => picture.reply(Err(NOT_CONNECTED.into())),
                Some(Incoming::Live(live)) => live.feed.end(Some(NOT_CONNECTED.into())),
                Some(Incoming::Ask(ask)) if twins::asks(&ask.method) => {
                    bridge.twin_offline(ctx, ask).await;
                }
                Some(Incoming::Removing(removing)) => bridge.removing_offline(removing),
                Some(other) => turn_away(other),
                None => return None,
            },
            out = &mut future => return Some(out),
        }
    }
}

#[derive(Debug)]
enum Ended {
    Stopped,
    /// The token can't read the registries: said as a waiting item.
    NotAdmin,
    Lost(String),
}

/// What the core has been told, kept across connections so a reconnect only sends what changed.
#[derive(Debug, Default)]
struct Bridge {
    devices: HashMap<UniqueId, DeviceDescription>,
    entities: HashMap<UniqueId, EntityDescription>,
    unmodeled: Option<Vec<Unmodeled>>,
    waiting: Option<Vec<Waiting>>,
    layout: Option<SuggestedLayout>,
    network: Option<irori_types::Network>,
    /// Each entity's availability as last told.
    told: HashMap<UniqueId, Availability>,
    /// What the last plan brought over, by `entity_id`: kept while Home Assistant has no state
    /// for one (see [`model::plan_keeping`]).
    brought: HashMap<String, Bridged>,
    /// What an earlier run brought over and this one hasn't yet: removed from the home once Home
    /// Assistant is read, unless it still comes over (or is still loading there).
    earlier_entities: BTreeSet<UniqueId>,
    earlier_devices: BTreeSet<UniqueId>,
    /// What's kept in the store, as last written.
    stored_entities: Vec<UniqueId>,
    stored_devices: Vec<UniqueId>,
    /// Home Assistant automations Irori switched off, to switch back on ([`twins`]).
    twins: Vec<Held>,
    /// Why the stored list couldn't be read: nothing is switched off or forgotten meanwhile,
    /// or the next write would lose what's on it.
    twins_unreadable: Option<String>,
}

/// Why the extension can't be removed yet: these automations are still off in Home Assistant.
fn cant_remove(held: &[Held], why: &str) -> String {
    format!(
        "Irori switched off Home Assistant automations ({}) and could not switch them back on: \
         {why}. Try again once Home Assistant is reachable. Uninstalling anyway leaves them off \
         in Home Assistant until you switch them on there yourself",
        twins::names(held)
    )
}

/// A step of switching a twin, back in the session's loop: the loop keeps the list.
#[derive(Debug)]
enum TwinStep {
    /// The automation's state was read for switching it off: whether it's on, and its name.
    Checked {
        ask: IncomingAsk,
        entity_id: String,
        /// When it was asked: one read too late isn't switched off.
        asked: Instant,
        found: Result<Option<(bool, String)>, String>,
    },
    /// Home Assistant answered a switch.
    Switched {
        ask: Option<IncomingAsk>,
        entity_id: String,
        on: bool,
        result: Result<(), HaError>,
    },
}

/// How long reading Home Assistant's automations may take before switching one off. With
/// [`client::CALL_TIMEOUT`] for the switch, the whole hand-over stays well inside the core's
/// 20 s for an answer to an ask, so the asker never gives up on a switch that then happens.
const TWIN_READ_TIMEOUT: Duration = Duration::from_secs(6);
/// The most the read may have taken, counting the wait for the loop, for the switch to be sent.
const TWIN_READ_BUDGET: Duration = Duration::from_secs(8);

/// Why a twin isn't switched off while "Let Irori control devices" is off.
const TWIN_READ_ONLY: &str = "read-only: \"Let Irori control devices\" is off in the Home Assistant extension's settings, so Irori does not switch Home Assistant's automation off; the flow stays off";

/// The answer to every command while "Let Irori control devices" is off.
const READ_ONLY: &str = "read-only: turn on \"Let Irori control devices\" in the Home Assistant extension's settings to control this from Irori";

/// Where the `unique_id`s brought over are kept across restarts: `<key>.0`, `<key>.1`, ….
const STORED_ENTITIES: &str = "brought.entities";
const STORED_DEVICES: &str = "brought.devices";
/// How much of [`irori_protocol::MAX_STORED_VALUE`] one part may use.
const STORED_PART: usize = 48 * 1024;
/// The most parts read back: far more than 2,000 ids need.
const MOST_PARTS: usize = 16;

/// Reads the ids kept under `key`.
async fn load_ids(ctx: &ProtocolContext, key: &str) -> (Vec<UniqueId>, usize) {
    let mut ids = Vec::new();
    let mut parts = 0;
    while parts < MOST_PARTS {
        match ctx.load(&format!("{key}.{parts}")).await {
            Ok(Some(value)) => {
                let part: Vec<String> = serde_json::from_value(value).unwrap_or_default();
                ids.extend(
                    part.iter()
                        .filter_map(|id| UniqueId::try_from(id.as_str()).ok()),
                );
                parts += 1;
            }
            Ok(None) => break,
            Err(why) => {
                tracing::warn!(key, %why, "could not read what was brought over before");
                break;
            }
        }
    }
    (ids, parts)
}

/// Keeps `ids` under `key`, in parts small enough for the store, and forgets parts left over
/// from a longer list.
async fn store_ids(ctx: &ProtocolContext, key: &str, ids: &[UniqueId]) {
    let mut parts: Vec<Vec<&str>> = vec![Vec::new()];
    let mut size = 2;
    for id in ids {
        let more = id.as_str().len() + 3;
        if size + more > STORED_PART {
            parts.push(Vec::new());
            size = 2;
        }
        size += more;
        parts.last_mut().expect("a part").push(id.as_str());
    }
    for (index, part) in parts.iter().enumerate() {
        if let Err(why) = ctx
            .store(&format!("{key}.{index}"), serde_json::json!(part))
            .await
        {
            tracing::warn!(key, %why, "could not keep what was brought over");
            return;
        }
    }
    for index in parts.len()..MOST_PARTS {
        let _ = ctx.forget(&format!("{key}.{index}")).await;
    }
}

impl Bridge {
    /// Reads what an earlier run brought over.
    async fn recall(&mut self, ctx: &ProtocolContext) {
        let (entities, _) = load_ids(ctx, STORED_ENTITIES).await;
        let (devices, _) = load_ids(ctx, STORED_DEVICES).await;
        self.earlier_entities = entities.iter().cloned().collect();
        self.earlier_devices = devices.iter().cloned().collect();
        self.stored_entities = entities;
        self.stored_devices = devices;
        match ctx.load(twins::STORED).await {
            Ok(stored) => match twins::read(stored) {
                Ok(held) => {
                    self.twins = held;
                    self.twins_unreadable = None;
                }
                Err(why) => self.twins_unreadable = Some(why),
            },
            Err(why) => self.twins_unreadable = Some(why.to_string()),
        }
        if let Some(why) = &self.twins_unreadable {
            tracing::warn!(%why, "could not read what Irori switched off");
        }
    }

    /// Keeps the list of what Irori switched off, as it is now.
    async fn keep_twins(&self, ctx: &ProtocolContext) -> Result<(), String> {
        if let Some(why) = &self.twins_unreadable {
            return Err(format!(
                "the list of what Irori switched off in Home Assistant could not be read ({why}), \
                 so it is not changed"
            ));
        }
        ctx.store(twins::STORED, json!(self.twins))
            .await
            .map_err(|why| format!("could not keep the list of what Irori switched off: {why}"))
    }

    fn twin(&mut self, entity_id: &str) -> Option<&mut Held> {
        self.twins
            .iter_mut()
            .find(|held| held.entity_id == entity_id)
    }

    /// Answers what needs no Home Assistant: who may ask, [`twins::LIST`], [`twins::FORGET`],
    /// and giving back one Irori never switched off. Hands the rest back, with the automation.
    async fn twin_said(
        &mut self,
        ctx: &ProtocolContext,
        ask: IncomingAsk,
    ) -> Option<(IncomingAsk, String)> {
        if ask.from != twins::ASKER {
            let why = format!("`{}` cannot ask this extension", ask.from);
            ask.reply(Err(why));
            return None;
        }
        if ask.method == twins::LIST {
            ask.reply(Ok(twins::listed(&self.twins)));
            return None;
        }
        let entity_id = match twins::asked_entity(&ask.params) {
            Ok(entity_id) => entity_id,
            Err(why) => {
                ask.reply(Err(why));
                return None;
            }
        };
        match ask.method.as_str() {
            twins::FORGET => {
                self.twins.retain(|held| held.entity_id != entity_id);
                let kept = self.keep_twins(ctx).await;
                ask.reply(kept.map(|()| json!({})));
                None
            }
            twins::GIVE_BACK if self.twin(&entity_id).is_none() => {
                ask.reply(Ok(json!({ "switched_on": false })));
                None
            }
            _ => Some((ask, entity_id)),
        }
    }

    /// Marks one to switch back on, and keeps that: it's tried at every connection until done.
    async fn release(&mut self, ctx: &ProtocolContext, entity_id: &str) -> Result<(), String> {
        if let Some(held) = self.twin(entity_id) {
            held.releasing = true;
        }
        self.keep_twins(ctx).await
    }

    /// A question about the twins while Home Assistant isn't connected: nothing is switched
    /// off, and one given back is switched on once it is.
    async fn twin_offline(&mut self, ctx: &ProtocolContext, ask: IncomingAsk) {
        let Some((ask, entity_id)) = self.twin_said(ctx, ask).await else {
            return;
        };
        let method = ask.method.clone();
        match method.as_str() {
            twins::GIVE_BACK => {
                let kept = self.release(ctx, &entity_id).await;
                ask.reply(kept.map(|()| json!({ "switched_on": false, "waiting": NOT_CONNECTED })));
            }
            _ => ask.reply(Err(NOT_CONNECTED.to_owned())),
        }
    }

    /// Why the extension can't go while the stored list can't be read: removing it would
    /// delete the list, and whatever is on it would stay off in Home Assistant.
    fn unreadable_list(&self) -> Option<String> {
        self.twins_unreadable.as_ref().map(|why| {
            format!(
                "the list of Home Assistant automations Irori switched off could not be read \
                 ({why}), so they cannot be switched back on. Uninstalling anyway leaves any it \
                 switched off as they are in Home Assistant"
            )
        })
    }

    /// The extension is being removed while Home Assistant isn't connected: fine with nothing
    /// switched off; otherwise it stays, or those automations would stay off for good.
    fn removing_offline(&self, removing: IncomingRemoving) {
        if let Some(why) = self.unreadable_list() {
            removing.reply(Err(why));
        } else if self.twins.is_empty() {
            removing.reply(Ok(()));
        } else {
            removing.reply(Err(cant_remove(&self.twins, NOT_CONNECTED)));
        }
    }

    /// The `unique_id`s of the entities brought over, in this run or an earlier one.
    fn before(&self) -> BTreeSet<String> {
        self.entities
            .keys()
            .chain(&self.earlier_entities)
            .map(|id| id.as_str().to_owned())
            .collect()
    }

    /// Tells the core what changed since it was last told.
    async fn apply(&mut self, ctx: &ProtocolContext, plan: &Plan) {
        for device in &plan.devices {
            if self.devices.get(&device.unique_id) != Some(device) {
                match ctx.describe_device(device.clone()).await {
                    Ok(()) => {
                        self.devices
                            .insert(device.unique_id.clone(), device.clone());
                    }
                    Err(why) => {
                        tracing::warn!(device = %device.unique_id, %why, "refused a device")
                    }
                }
            }
        }
        for bridged in &plan.entities {
            let entity = &bridged.description;
            if self.entities.get(&entity.unique_id) != Some(entity) {
                match ctx.describe_entity(entity.clone()).await {
                    Ok(()) => {
                        self.entities
                            .insert(entity.unique_id.clone(), entity.clone());
                    }
                    Err(why) => {
                        tracing::warn!(entity = %bridged.entity_id, %why, "refused an entity")
                    }
                }
            }
        }
        let keep: std::collections::HashSet<&UniqueId> = plan
            .entities
            .iter()
            .map(|b| &b.description.unique_id)
            .collect();
        // What an earlier run brought over goes too, unless it's still loading in Home Assistant.
        let gone: BTreeSet<UniqueId> = self
            .entities
            .keys()
            .chain(&self.earlier_entities)
            .filter(|id| !keep.contains(id) && !plan.unloaded_entities.contains(*id))
            .cloned()
            .collect();
        for id in gone {
            let _ = ctx.remove_entity(id.clone()).await;
            self.entities.remove(&id);
            self.told.remove(&id);
        }
        self.earlier_entities = std::mem::take(&mut self.earlier_entities)
            .into_iter()
            .filter(|id| plan.unloaded_entities.contains(id))
            .collect();
        let keep: std::collections::HashSet<&UniqueId> =
            plan.devices.iter().map(|d| &d.unique_id).collect();
        let gone: BTreeSet<UniqueId> = self
            .devices
            .keys()
            .chain(&self.earlier_devices)
            .filter(|id| !keep.contains(id) && !plan.unloaded_devices.contains(*id))
            .cloned()
            .collect();
        for id in gone {
            let _ = ctx.remove_device(id.clone()).await;
            self.devices.remove(&id);
        }
        self.earlier_devices = std::mem::take(&mut self.earlier_devices)
            .into_iter()
            .filter(|id| plan.unloaded_devices.contains(id))
            .collect();
        self.remember(ctx).await;
        if self.unmodeled.as_ref() != Some(&plan.unmodeled) {
            ctx.set_unmodeled(plan.unmodeled.clone()).await;
            self.unmodeled = Some(plan.unmodeled.clone());
        }
        self.set_waiting(ctx, plan.waiting.clone()).await;
        if self.layout.as_ref() != Some(&plan.layout) {
            ctx.suggest_layout(plan.layout.clone()).await;
            self.layout = Some(plan.layout.clone());
        }
        if self.network.as_ref() != Some(&plan.network) {
            ctx.set_networks(vec![plan.network.clone()]).await;
            self.network = Some(plan.network.clone());
        }
    }

    /// Keeps what's in the home from here, for the next run to tidy up after.
    async fn remember(&mut self, ctx: &ProtocolContext) {
        let entities: Vec<UniqueId> = self
            .entities
            .keys()
            .chain(&self.earlier_entities)
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if entities != self.stored_entities {
            store_ids(ctx, STORED_ENTITIES, &entities).await;
            self.stored_entities = entities;
        }
        let devices: Vec<UniqueId> = self
            .devices
            .keys()
            .chain(&self.earlier_devices)
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if devices != self.stored_devices {
            store_ids(ctx, STORED_DEVICES, &devices).await;
            self.stored_devices = devices;
        }
    }

    async fn set_waiting(&mut self, ctx: &ProtocolContext, waiting: Vec<Waiting>) {
        if self.waiting.as_ref() != Some(&waiting) {
            ctx.set_waiting(waiting.clone()).await;
            self.waiting = Some(waiting);
        }
    }

    /// Home Assistant is gone: everything brought over is unavailable until it's back. One
    /// message, however many entities.
    async fn lost(&mut self, ctx: &ProtocolContext) {
        let available: Vec<UniqueId> = self
            .entities
            .keys()
            .filter(|id| self.told.get(*id) != Some(&Availability::Unavailable))
            .cloned()
            .collect();
        if available.is_empty() {
            return;
        }
        let _ = ctx
            .set_availability(
                AvailabilityTarget::Entities(available.clone()),
                Availability::Unavailable,
            )
            .await;
        for id in available {
            self.told.insert(id, Availability::Unavailable);
        }
    }
}

/// A command Home Assistant carried out: which entity, and the context its change will carry.
#[derive(Debug)]
struct Done {
    unique_id: UniqueId,
    ha_context: String,
    irori_context: ContextId,
}

/// One connection's worth of following Home Assistant.
struct Session<'a> {
    client: Client,
    transport: Transport,
    /// Whether commands are passed on to Home Assistant: on unless the owner turned them off.
    commands: bool,
    bridge: &'a mut Bridge,
    entities: Vec<Bridged>,
    /// Which entities an automation's targets reach ([`acts_on`]), as last read.
    reach: std::sync::Arc<acts_on::Reach>,
    by_entity_id: BTreeMap<String, usize>,
    by_unique_id: HashMap<UniqueId, usize>,
    /// Each entity's state and attributes, as the compact changes build them up.
    cache: HashMap<String, (HaState, Option<String>)>,
    /// The value last reported per entity, so one that didn't change isn't reported again.
    reported: HashMap<UniqueId, Option<State>>,
    throttle: Throttle,
    availability: BTreeMap<UniqueId, Availability>,
    /// Home Assistant's context of a command Irori gave, to Irori's.
    causes: HashMap<String, (ContextId, Instant)>,
    entities_subscription: Option<u64>,
    /// Whether the entities subscription's first event has come: what it says is the state
    /// already there, not something happening now.
    heard_first: bool,
    registry_subscriptions: Vec<u64>,
    /// One history question to Home Assistant at a time: its recorder reads the disk.
    history_turn: std::sync::Arc<tokio::sync::Semaphore>,
    /// Steps of switching a twin, back to the loop.
    twin_tx: mpsc::Sender<TwinStep>,
}

/// How long reading what every automation acts on may take: inside the core's 20 s for an answer.
const ACTING_WITHIN: Duration = Duration::from_secs(15);

/// How long one automation's setup may take. It is read from memory, and one that never comes must
/// not take the others with it when [`ACTING_WITHIN`] runs out.
const ACTING_EACH_WITHIN: Duration = Duration::from_secs(3);

/// How many automations' setups are asked for at once.
const ACTING_AT_ONCE: usize = 8;

/// Answers [`automations::ACTING`]: every message sent is a read.
async fn acting(client: &Client, reach: &acts_on::Reach) -> Result<Value, String> {
    let states = client
        .request(Outgoing::GetStates, client::READ_TIMEOUT)
        .await
        .map_err(|why| format!("could not read Home Assistant's automations: {why}"))?;
    // Only the automations are used; the registry is for the scripts' keys.
    let on: Vec<Value> = automations::list(&states, &Value::Null, &[])["automations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|automation| automation["on"] == true)
        .cloned()
        .collect();
    let reach = &reach.with_states(&model::states(&states));
    drop(states);
    // Each automation's answer, or its `entity_id` when its setup did not come.
    let read: Vec<Result<Value, Value>> = futures_util::stream::iter(on)
        .map(|automation| async move {
            let entity_id = &automation["entity_id"];
            let asked = Outgoing::AutomationConfig {
                entity_id: entity_id.as_str().unwrap_or_default().to_owned(),
            };
            let setup = match client.request(asked, ACTING_EACH_WITHIN).await {
                Ok(setup) => setup,
                Err(why) => {
                    tracing::debug!(%entity_id, %why, "no setup for an automation");
                    // One removed just now acts on nothing. After any other error, or no answer,
                    // what it acts on is not known now.
                    return match why.code.as_deref() {
                        Some("not_found") => Ok(Value::Null),
                        _ => Err(entity_id.clone()),
                    };
                }
            };
            let acted = reach.acted_on(&setup["config"]);
            if acted == acts_on::Acted::default() {
                return Ok(Value::Null);
            }
            let mut one = json!({
                "entity_id": entity_id, "name": automation["name"], "acts_on": acted.on,
            });
            for (key, more) in [("beside", acted.beside), ("within", acted.within)] {
                if !more.is_empty() {
                    one[key] = json!(more);
                }
            }
            Ok(one)
        })
        .buffered(ACTING_AT_ONCE)
        .collect()
        .await;
    let (mut known, mut unread) = (Vec::new(), Vec::new());
    for one in read {
        match one {
            Ok(Value::Null) => {}
            Ok(one) => known.push(one),
            Err(entity_id) => unread.push(entity_id),
        }
    }
    let mut answer = json!({ "automations": known });
    if !unread.is_empty() {
        answer["unread"] = json!(unread);
    }
    Ok(answer)
}

/// How long one history question may take, its turn included. Irori stops waiting soon after.
const HISTORY_WITHIN: Duration = Duration::from_secs(7);

async fn session(
    settings: &Settings,
    transport: &Transport,
    ctx: &mut ProtocolContext,
    bridge: &mut Bridge,
    connection: Connection,
    timing: Timing,
) -> Ended {
    let Connection {
        client,
        version,
        mut events,
        reader,
    } = connection;
    // However the session ends: the reader stops, and a command still waiting for an answer
    // hears at once that it won't come.
    struct Abort(tokio::task::JoinHandle<()>, Client);
    impl Drop for Abort {
        fn drop(&mut self) {
            self.0.abort();
            self.1.give_up();
        }
    }
    let _reader = Abort(reader, client.clone());
    tracing::info!(
        version = version.as_deref().unwrap_or("unknown"),
        "connected to Home Assistant"
    );

    // Registry changes first, so one made while the registries are read isn't missed.
    let mut registry_subscriptions = Vec::new();
    for event_type in REGISTRY_EVENTS {
        let subscribed = while_waiting(
            ctx,
            bridge,
            client.subscribe(Outgoing::SubscribeEvents { event_type }),
        )
        .await;
        match subscribed {
            None => return Ended::Stopped,
            Some(Ok(id)) => registry_subscriptions.push(id),
            Some(Err(why)) if why.is_unauthorized() => {
                return not_admin(ctx, bridge).await;
            }
            Some(Err(why)) => return Ended::Lost(why.to_string()),
        }
    }
    let registry = loop {
        match while_waiting(ctx, bridge, read(client.clone())).await {
            None => return Ended::Stopped,
            Some(Ok(registry)) => break registry,
            Some(Err(why)) if why.is_unauthorized() => return not_admin(ctx, bridge).await,
            // Read now, the entities still loading would seem gone, and be removed.
            Some(Err(why)) if why.is_starting() => {
                ctx.set_health(Health::Degraded(format!("{why}; waiting for it")))
                    .await;
                if while_waiting(ctx, bridge, tokio::time::sleep(timing.starting_retry))
                    .await
                    .is_none()
                {
                    return Ended::Stopped;
                }
            }
            Some(Err(why)) => return Ended::Lost(why.to_string()),
        }
    };
    let (twin_tx, mut twin_steps) = mpsc::channel::<TwinStep>(64);
    let mut session = Session {
        client,
        transport: transport.clone(),
        commands: settings.commands,
        bridge,
        entities: Vec::new(),
        reach: std::sync::Arc::default(),
        by_entity_id: BTreeMap::new(),
        by_unique_id: HashMap::new(),
        cache: HashMap::new(),
        reported: HashMap::new(),
        throttle: Throttle::default(),
        availability: BTreeMap::new(),
        causes: HashMap::new(),
        entities_subscription: None,
        heard_first: false,
        registry_subscriptions,
        history_turn: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        twin_tx,
    };
    if let Err(why) = session.take(ctx, &registry, settings).await {
        return Ended::Lost(why.to_string());
    }
    ctx.set_health(Health::Running).await;
    // What was being switched back on when the last connection ended, or Irori stopped.
    session.retry_releases();

    let (done_tx, mut done) = mpsc::channel::<Done>(64);
    let mut tick = tokio::time::interval(timing.tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // When the registries are read again, and when the first change since the last read came.
    let mut settle_at: Option<Instant> = None;
    let mut first_change: Option<Instant> = None;
    // A read under way: commands are answered meanwhile.
    let mut reading: Option<RegistryRead> = None;
    loop {
        let flushing = !session.throttle.is_empty() || !session.availability.is_empty();
        let idle = reading.is_none();
        let settle = async {
            match settle_at {
                Some(at) if idle => tokio::time::sleep_until(at).await,
                _ => std::future::pending().await,
            }
        };
        let read_done = async {
            match reading.as_mut() {
                Some(read) => read.await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            // A person's command is answered even while events are waiting.
            biased;
            incoming = ctx.next() => match incoming {
                Some(Incoming::Call(call)) => session.call(call, &done_tx),
                Some(Incoming::Picture(picture)) => session.picture(picture, settings),
                Some(Incoming::Live(live)) => session.live(live, settings),
                Some(Incoming::History(history)) => session.history(history),
                Some(Incoming::Ask(ask)) if twins::asks(&ask.method) => {
                    session.twin_ask(ctx, ask).await;
                }
                Some(Incoming::Ask(ask)) => session.ask(ask, settings),
                Some(Incoming::Removing(removing)) => session.removing(ctx, removing).await,
                Some(other) => turn_away(other),
                None => return Ended::Stopped,
            },
            Some(finished) = done.recv() => session.done(finished),
            Some(step) = twin_steps.recv() => session.twin_step(ctx, step).await,
            event = events.recv() => match event {
                Some(event) => {
                    let mut arrived = vec![event];
                    while arrived.len() < BATCH
                        && let Ok(more) = events.try_recv()
                    {
                        arrived.push(more);
                    }
                    for event in arrived {
                        if session.heard(event) {
                            let now = Instant::now();
                            let first = *first_change.get_or_insert(now);
                            settle_at = Some((now + timing.settle).min(first + timing.settle * SETTLE_MOST));
                        }
                    }
                }
                None => return Ended::Lost("the connection closed".to_owned()),
            },
            _ = tick.tick(), if flushing => session.flush(ctx).await,
            () = settle => {
                settle_at = None;
                first_change = None;
                reading = Some(Box::pin(read(session.client.clone())));
            }
            read = read_done => {
                reading = None;
                match read {
                    Ok(registry) => {
                        if let Err(why) = session.take(ctx, &registry, settings).await {
                            return Ended::Lost(why.to_string());
                        }
                    }
                    // Stopping, most likely: what's there now isn't what it brought over.
                    Err(why) if why.is_starting() => {
                        settle_at.get_or_insert_with(|| Instant::now() + timing.starting_retry);
                    }
                    Err(why) => return Ended::Lost(why.to_string()),
                }
            }
        }
    }
}

async fn not_admin(ctx: &ProtocolContext, bridge: &mut Bridge) -> Ended {
    let reason = "This access token's user is not an administrator, so it cannot read Home Assistant's devices, areas and entities. Make a long-lived token as an administrator and enter it here.";
    let item = Waiting {
        unique_id: UniqueId::try_from(NOT_ADMIN).expect("a valid id"),
        name: model::name("Home Assistant").expect("a valid name"),
        reason: reason.to_owned(),
        secret: Some(SecretRequest {
            path: vec!["token".to_owned()],
            label: "Access token".to_owned(),
            hint: Some(
                "In Home Assistant, signed in as an administrator: your profile → Security → Long-lived access tokens → Create token".to_owned(),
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
    };
    bridge.set_waiting(ctx, vec![item]).await;
    ctx.set_health(Health::Degraded(reason.to_owned())).await;
    Ended::NotAdmin
}

/// Reads everything this extension needs from Home Assistant.
/// A read of the registries under way.
type RegistryRead = std::pin::Pin<Box<dyn Future<Output = Result<Registry, HaError>> + Send>>;

/// Refuses while Home Assistant isn't `RUNNING`: starting, its entities appear one integration
/// at a time; stopping, they go.
async fn read(client: Client) -> Result<Registry, HaError> {
    let ask = |message| client.request(message, client::READ_TIMEOUT);
    let config = ask(Outgoing::GetConfig).await?;
    tracing::debug!(
        location = config["location_name"].as_str().unwrap_or(""),
        "read Home Assistant's config"
    );
    if let Some(state) = config["state"].as_str()
        && state != "RUNNING"
    {
        return Err(HaError::starting(state));
    }
    let floors = ask(Outgoing::FloorRegistry).await?;
    let areas = ask(Outgoing::AreaRegistry).await?;
    let devices = ask(Outgoing::DeviceRegistry).await?;
    // Only the warning about automations uses it, so an answer that is an error (an older Home
    // Assistant doesn't know the question) leaves it out and stops nothing else.
    let splits = match ask(Outgoing::DeviceSplits).await {
        Ok(splits) => model::splits(&splits),
        Err(why) if why.code.is_some() => {
            tracing::debug!(%why, "no list of split devices");
            HashMap::new()
        }
        Err(why) => return Err(why),
    };
    let entities = ask(Outgoing::EntityRegistry).await?;
    let states = ask(Outgoing::GetStates).await?;
    Ok(Registry {
        floors: model::list(&floors),
        areas: model::list(&areas),
        devices: model::list(&devices),
        entities: model::list(&entities),
        states: model::states(&states),
        splits,
    })
}

impl Session<'_> {
    /// Brings over what `registry` says, and follows those entities' changes.
    async fn take(
        &mut self,
        ctx: &ProtocolContext,
        registry: &Registry,
        settings: &Settings,
    ) -> Result<(), HaError> {
        let before = self.bridge.before();
        let plan = model::plan_keeping(registry, settings, &self.bridge.brought, &before);
        self.bridge.apply(ctx, &plan).await;
        self.bridge.brought = plan
            .entities
            .iter()
            .map(|b| (b.entity_id.clone(), b.clone()))
            .collect();
        // Still loading in Home Assistant: in the home, but with no state to show yet.
        for id in plan.absent.iter().chain(&plan.unloaded_entities) {
            self.tell(id.clone(), Availability::Unavailable);
        }
        let before: Vec<&str> = self.entities.iter().map(|b| b.entity_id.as_str()).collect();
        let after: Vec<&str> = plan.entities.iter().map(|b| b.entity_id.as_str()).collect();
        let resubscribe = before != after || self.entities_subscription.is_none();
        let kept: std::collections::HashSet<&UniqueId> = plan
            .entities
            .iter()
            .map(|b| &b.description.unique_id)
            .collect();
        for gone in self
            .entities
            .iter()
            .filter(|b| !kept.contains(&b.description.unique_id))
        {
            self.throttle.forget(&gone.description.unique_id);
            self.reported.remove(&gone.description.unique_id);
        }
        self.entities = plan.entities;
        self.reach = std::sync::Arc::new(acts_on::Reach::new(registry, &self.entities));
        self.by_entity_id = model::by_entity_id(&self.entities);
        self.by_unique_id = self
            .entities
            .iter()
            .enumerate()
            .map(|(index, b)| (b.description.unique_id.clone(), index))
            .collect();
        // A capability that changed (a new color mode) can change how a value reads.
        self.reported
            .retain(|id, _| self.by_unique_id.contains_key(id));
        self.cache
            .retain(|entity_id, _| self.by_entity_id.contains_key(entity_id));
        if !resubscribe {
            return Ok(());
        }
        if let Some(old) = self.entities_subscription.take() {
            self.client
                .request(
                    Outgoing::Unsubscribe { subscription: old },
                    client::READ_TIMEOUT,
                )
                .await?;
        }
        if self.entities.is_empty() {
            return Ok(());
        }
        let entity_ids = self.entities.iter().map(|b| b.entity_id.clone()).collect();
        let id = self
            .client
            .subscribe(Outgoing::SubscribeEntities { entity_ids })
            .await?;
        self.entities_subscription = Some(id);
        self.heard_first = false;
        Ok(())
    }

    /// Handles one event. `true` when the registries changed and want reading again.
    fn heard(&mut self, event: Event) -> bool {
        if self.registry_subscriptions.contains(&event.subscription) {
            return true;
        }
        if Some(event.subscription) != self.entities_subscription {
            return false;
        }
        let replayed = !std::mem::replace(&mut self.heard_first, true);
        let now = Instant::now();
        if let Some(added) = event.event.get("a").and_then(Value::as_object) {
            for (entity_id, compact) in added {
                let state = HaState {
                    state: compact["s"].as_str().unwrap_or("unknown").to_owned(),
                    attributes: compact["a"].as_object().cloned().unwrap_or_default(),
                };
                let context = model::context_id(compact.get("c")).map(str::to_owned);
                self.cache.insert(entity_id.clone(), (state, context));
                self.read_out(entity_id, replayed, true, now);
            }
        }
        if let Some(changed) = event.event.get("c").and_then(Value::as_object) {
            for (entity_id, diff) in changed {
                let Some((state, context)) = self.cache.get_mut(entity_id) else {
                    continue;
                };
                let mut new_state = false;
                if let Some(plus) = diff.get("+") {
                    if let Some(s) = plus["s"].as_str() {
                        new_state = true;
                        s.clone_into(&mut state.state);
                    }
                    if let Some(attributes) = plus["a"].as_object() {
                        for (key, value) in attributes {
                            state.attributes.insert(key.clone(), value.clone());
                        }
                    }
                    if let Some(id) = model::context_id(plus.get("c")) {
                        *context = Some(id.to_owned());
                    }
                }
                if let Some(removed) = diff["-"]["a"].as_array() {
                    for key in removed.iter().filter_map(Value::as_str) {
                        state.attributes.remove(key);
                    }
                }
                self.read_out(entity_id, false, new_state, now);
            }
        }
        if let Some(removed) = event.event.get("r").and_then(Value::as_array) {
            for entity_id in removed.iter().filter_map(Value::as_str) {
                self.cache.remove(entity_id);
                if let Some(&index) = self.by_entity_id.get(entity_id) {
                    let id = self.entities[index].description.unique_id.clone();
                    self.tell(id, Availability::Unavailable);
                }
            }
        }
        false
    }

    /// Reports what the cached state of `entity_id` says, if it says something new.
    /// `new_state`: Home Assistant's state itself changed (an event's press is only that).
    fn read_out(&mut self, entity_id: &str, replayed: bool, new_state: bool, now: Instant) {
        let Some(&index) = self.by_entity_id.get(entity_id) else {
            return;
        };
        let Some((state, context)) = self.cache.get(entity_id) else {
            return;
        };
        let bridged = &self.entities[index];
        let id = bridged.description.unique_id.clone();
        let caps = &bridged.description.capabilities;
        let caused_by = context
            .as_ref()
            .and_then(|context| self.causes.get(context))
            .map(|(irori, _)| irori.clone());
        let reading = model::reading(caps, &state.state, &state.attributes);
        let event = matches!(caps, Capabilities::Event(_));
        let sensor = matches!(caps, Capabilities::Sensor(_));
        match reading {
            Reading::Unavailable => self.tell(id, Availability::Unavailable),
            Reading::Nothing => self.tell(id, Availability::Available),
            Reading::Value(value) => {
                self.tell(id.clone(), Availability::Available);
                if event && !new_state && !replayed {
                    // Only an attribute changed: nothing was pressed.
                    return;
                }
                let unchanged = self.reported.get(&id) == Some(&value);
                if unchanged && !event && caused_by.is_none() {
                    return;
                }
                self.reported.insert(id.clone(), value.clone());
                self.throttle.push(
                    StateReport::new(id, value)
                        .with_caused_by(caused_by)
                        .with_replayed(replayed),
                    sensor,
                    now,
                );
            }
        }
    }

    fn tell(&mut self, id: UniqueId, availability: Availability) {
        if self.bridge.told.get(&id) == Some(&availability) {
            self.availability.remove(&id);
        } else {
            self.availability.insert(id, availability);
        }
    }

    /// Sends what's due: availability first, then a batch of reports.
    async fn flush(&mut self, ctx: &ProtocolContext) {
        let mut available = Vec::new();
        let mut unavailable = Vec::new();
        for (id, availability) in std::mem::take(&mut self.availability) {
            self.bridge.told.insert(id.clone(), availability);
            match availability {
                Availability::Available => available.push(id),
                Availability::Unavailable => unavailable.push(id),
            }
        }
        for (ids, availability) in [
            (unavailable, Availability::Unavailable),
            (available, Availability::Available),
        ] {
            if !ids.is_empty() {
                let _ = ctx
                    .set_availability(AvailabilityTarget::Entities(ids), availability)
                    .await;
            }
        }
        let now = Instant::now();
        for report in self.throttle.take(throttle::PER_TICK, now) {
            ctx.report_state(report);
        }
        let replaced = self.throttle.take_replaced();
        if replaced > 0 {
            tracing::trace!(replaced, "values replaced before they were reported");
        }
        self.causes
            .retain(|_, (_, at)| now.duration_since(*at) < CAUSE_KEPT);
    }

    /// A command from Irori: carried out by Home Assistant, answered here once it has been.
    fn call(&mut self, call: IncomingCall, done: &mpsc::Sender<Done>) {
        if !self.commands {
            call.reply(Err(ServiceError::failed(READ_ONLY)));
            return;
        }
        let Some(&index) = self.by_unique_id.get(&call.call.unique_id) else {
            call.reply(Err(ServiceError::unavailable(
                "Home Assistant no longer has this entity",
            )));
            return;
        };
        let bridged = &self.entities[index];
        let (domain, service, data) = match model::command(bridged, &call.call.service) {
            Ok(found) => found,
            Err(why) => {
                call.reply(Err(why));
                return;
            }
        };
        let message = Outgoing::CallService {
            domain,
            service,
            entity_id: bridged.entity_id.clone(),
            data,
        };
        let client = self.client.clone();
        let done = done.clone();
        tokio::spawn(async move {
            match client.request(message, client::CALL_TIMEOUT).await {
                Ok(answer) => {
                    if let Some(ha_context) = model::context_id(answer.get("context")) {
                        let _ = done
                            .send(Done {
                                unique_id: call.call.unique_id.clone(),
                                ha_context: ha_context.to_owned(),
                                irori_context: call.call.context.id.clone(),
                            })
                            .await;
                    }
                    call.reply(Ok(()));
                }
                // No answer isn't a no: Home Assistant may still carry it out.
                Err(why) if why.code.is_none() => call.reply(Err(ServiceError::failed(format!(
                    "no answer from Home Assistant ({why}); it may still happen"
                )))),
                Err(why) => call.reply(Err(ServiceError::failed(format!(
                    "Home Assistant did not do it: {why}"
                )))),
            }
        });
    }

    /// A question about the twins ([`twins`]): switch one off, or back on.
    async fn twin_ask(&mut self, ctx: &ProtocolContext, ask: IncomingAsk) {
        let Some((ask, entity_id)) = self.bridge.twin_said(ctx, ask).await else {
            return;
        };
        let method = ask.method.clone();
        match method.as_str() {
            twins::HAND_OVER => {
                if !self.commands {
                    ask.reply(Err(TWIN_READ_ONLY.to_owned()));
                    return;
                }
                // Read first, even for one already on the list: one already off in Home
                // Assistant is left alone, and one switched back on there is switched off again.
                let client = self.client.clone();
                let steps = self.twin_tx.clone();
                let asked = Instant::now();
                tokio::spawn(async move {
                    let found = client
                        .request(Outgoing::GetStates, TWIN_READ_TIMEOUT)
                        .await
                        .map(|states| twins::state_of(&states, &entity_id))
                        .map_err(|why| why.to_string());
                    let _ = steps
                        .send(TwinStep::Checked {
                            ask,
                            entity_id,
                            asked,
                            found,
                        })
                        .await;
                });
            }
            twins::GIVE_BACK => {
                if let Err(why) = self.bridge.release(ctx, &entity_id).await {
                    ask.reply(Err(why));
                    return;
                }
                self.switch(Some(ask), entity_id, true);
            }
            other => ask.reply(Err(format!("this extension does not answer `{other}`"))),
        }
    }

    /// Sends the switch, the list already kept; the answer comes back as a [`TwinStep`].
    fn switch(&self, ask: Option<IncomingAsk>, entity_id: String, on: bool) {
        let message = match Outgoing::twin_switch(&entity_id, on) {
            Ok(message) => message,
            Err(why) => {
                if let Some(ask) = ask {
                    ask.reply(Err(why));
                }
                return;
            }
        };
        let client = self.client.clone();
        let steps = self.twin_tx.clone();
        tokio::spawn(async move {
            let result = client
                .request(message, client::CALL_TIMEOUT)
                .await
                .map(|_| ());
            let _ = steps
                .send(TwinStep::Switched {
                    ask,
                    entity_id,
                    on,
                    result,
                })
                .await;
        });
    }

    /// Switches back on what was waiting to be.
    fn retry_releases(&self) {
        for held in self.bridge.twins.iter().filter(|held| held.releasing) {
            self.switch(None, held.entity_id.clone(), true);
        }
    }

    async fn twin_step(&mut self, ctx: &ProtocolContext, step: TwinStep) {
        match step {
            TwinStep::Checked {
                ask,
                entity_id,
                asked,
                found,
            } => match found {
                // The asker would give up before Home Assistant answered the switch, and keep
                // the flow off: so it isn't switched off at all.
                _ if asked.elapsed() > TWIN_READ_BUDGET => ask.reply(Err(
                    "Home Assistant was slow to answer; nothing was switched off".to_owned(),
                )),
                Err(why) => ask.reply(Err(format!(
                    "could not read Home Assistant's automations: {why}; nothing was switched off"
                ))),
                Ok(None) => ask.reply(Err(format!(
                    "Home Assistant has no automation `{entity_id}`; nothing was switched off"
                ))),
                Ok(Some((false, _))) => {
                    // Off already. One Irori switched off stays on the list; one the owner
                    // switched off isn't put on it, so Irori never switches it on.
                    let ours = match self.bridge.twin(&entity_id) {
                        Some(held) => {
                            held.releasing = false;
                            true
                        }
                        None => false,
                    };
                    if ours && let Err(why) = self.bridge.keep_twins(ctx).await {
                        ask.reply(Err(why));
                        return;
                    }
                    ask.reply(Ok(json!({ "switched_off": ours, "already_off": !ours })));
                }
                Ok(Some((true, name))) => {
                    match self.bridge.twin(&entity_id) {
                        Some(held) => held.releasing = false,
                        None => self.bridge.twins.push(Held {
                            entity_id: entity_id.clone(),
                            name,
                            releasing: false,
                        }),
                    }
                    // On the list before it's switched off, so it's never off unlisted.
                    if let Err(why) = self.bridge.keep_twins(ctx).await {
                        self.bridge.twins.retain(|held| held.entity_id != entity_id);
                        ask.reply(Err(format!("{why}; nothing was switched off")));
                        return;
                    }
                    self.switch(Some(ask), entity_id, false);
                }
            },
            TwinStep::Switched {
                ask,
                entity_id,
                on: false,
                result,
            } => {
                let Some(ask) = ask else {
                    if let Err(why) = result {
                        tracing::warn!(%why, %entity_id, "could not switch the automation off again");
                    }
                    return;
                };
                match result {
                    Ok(()) => ask.reply(Ok(json!({ "switched_off": true }))),
                    // Refused: it's still on, so it's not Irori's to switch back on.
                    Err(why) if why.code.is_some() => {
                        self.bridge.twins.retain(|held| held.entity_id != entity_id);
                        let kept = self.bridge.keep_twins(ctx).await;
                        if let Err(also) = kept {
                            tracing::warn!(%also, "could not keep the list");
                        }
                        ask.reply(Err(format!("Home Assistant did not switch it off: {why}")));
                    }
                    // No answer: it may have happened. The flow stays off, so it's switched
                    // back on, now and at each connection until done.
                    Err(why) => {
                        if let Err(also) = self.bridge.release(ctx, &entity_id).await {
                            tracing::warn!(%also, "could not keep the list");
                        }
                        self.switch(None, entity_id, true);
                        ask.reply(Err(format!(
                            "no answer from Home Assistant ({why}); the flow stays off, and \
                             Irori switches the automation back on in case it did go off"
                        )));
                    }
                }
            }
            TwinStep::Switched {
                ask,
                entity_id,
                on: true,
                result,
            } => match result {
                Ok(()) => {
                    // Handed over again while this was on its way: its flow is on, so it goes
                    // off again, or both would run.
                    if self
                        .bridge
                        .twin(&entity_id)
                        .is_some_and(|held| !held.releasing)
                    {
                        self.switch(None, entity_id, false);
                        if let Some(ask) = ask {
                            ask.reply(Ok(json!({ "switched_on": false })));
                        }
                        return;
                    }
                    let before = self.bridge.twins.len();
                    self.bridge
                        .twins
                        .retain(|held| held.entity_id != entity_id || !held.releasing);
                    if self.bridge.twins.len() != before
                        && let Err(why) = self.bridge.keep_twins(ctx).await
                    {
                        tracing::warn!(%why, "could not keep the list");
                    }
                    if let Some(ask) = ask {
                        ask.reply(Ok(json!({ "switched_on": true })));
                    }
                }
                Err(why) => {
                    tracing::warn!(%why, %entity_id, "could not switch the automation back on yet");
                    if let Some(ask) = ask {
                        ask.reply(Ok(
                            json!({ "switched_on": false, "waiting": why.to_string() }),
                        ));
                    }
                }
            },
        }
    }

    /// The extension is being removed: everything Irori switched off is switched back on
    /// first. If one can't be, the extension stays.
    async fn removing(&mut self, ctx: &ProtocolContext, removing: IncomingRemoving) {
        if let Some(why) = self.bridge.unreadable_list() {
            removing.reply(Err(why));
            return;
        }
        if self.bridge.twins.is_empty() {
            removing.reply(Ok(()));
            return;
        }
        let switches = self.bridge.twins.iter().map(|held| {
            let client = self.client.clone();
            let entity_id = held.entity_id.clone();
            async move {
                let sent = match Outgoing::twin_switch(&entity_id, true) {
                    Ok(message) => client
                        .request(message, client::CALL_TIMEOUT)
                        .await
                        .map(|_| ())
                        .map_err(|why| why.to_string()),
                    Err(why) => Err(why),
                };
                (entity_id, sent)
            }
        });
        let results = futures_util::future::join_all(switches).await;
        let why = results
            .iter()
            .find_map(|(_, sent)| sent.as_ref().err().cloned());
        let Some(why) = why else {
            // All back on: the extension can go.
            self.bridge.twins.clear();
            if let Err(also) = self.bridge.keep_twins(ctx).await {
                tracing::warn!(%also, "could not keep the list");
            }
            removing.reply(Ok(()));
            return;
        };
        // The extension stays, and so do the flows that are on: what was switched back on for
        // a flow still on goes off again, so the two never both run. One whose flow was already
        // off (being given back) can stay on, and leaves the list.
        let mut off_again = Vec::new();
        for (entity_id, sent) in results {
            let Some(index) = self
                .bridge
                .twins
                .iter()
                .position(|held| held.entity_id == entity_id)
            else {
                continue;
            };
            match (sent.is_ok(), self.bridge.twins[index].releasing) {
                (true, true) => {
                    self.bridge.twins.remove(index);
                }
                (true, false) => off_again.push(entity_id),
                (false, _) => {}
            }
        }
        if let Err(also) = self.bridge.keep_twins(ctx).await {
            tracing::warn!(%also, "could not keep the list");
        }
        for entity_id in off_again {
            self.switch(None, entity_id, false);
        }
        removing.reply(Err(cant_remove(&self.bridge.twins, &why)));
    }

    /// A camera's picture as it is now, from Home Assistant's camera proxy. Its token stays in
    /// Home Assistant: the request signs in with the extension's own.
    fn picture(&self, picture: IncomingPicture, settings: &Settings) {
        let bridged = self
            .by_unique_id
            .get(&picture.unique_id)
            .map(|&index| &self.entities[index]);
        // A camera's is what it sees now; an image's is the one it keeps.
        let proxy = match bridged.map(|bridged| &bridged.description.capabilities) {
            Some(Capabilities::Camera(_)) => "camera_proxy",
            Some(Capabilities::Image(_)) => "image_proxy",
            _ => {
                picture.reply(Err(
                    "that is not one of Home Assistant's cameras or images".into()
                ));
                return;
            }
        };
        let Some(bridged) = bridged else { return };
        let path = format!("/api/{proxy}/{}", bridged.entity_id);
        let transport = self.transport.clone();
        let token = settings.token.expose().to_owned();
        tokio::spawn(async move {
            let answer = http::get(&transport, &path, &token, PICTURE_MOST, PICTURE_WITHIN).await;
            picture.reply(answer.and_then(|answer| {
                if PICTURE_TYPES.contains(&answer.content_type.as_str()) {
                    Ok(Picture {
                        content_type: answer.content_type,
                        bytes: answer.body,
                    })
                } else {
                    Err(format!(
                        "Home Assistant sent a {} rather than a picture",
                        if answer.content_type.is_empty() {
                            "reply"
                        } else {
                            answer.content_type.as_str()
                        }
                    ))
                }
            }));
        });
    }

    /// An entity's history from before Irori recorded it, read from Home Assistant's recorder.
    /// Asked only when a page or a backtest wants it, never on connecting; one at a time.
    fn history(&self, asked: IncomingHistory) {
        let Some(bridged) = self
            .by_unique_id
            .get(&asked.unique_id)
            .map(|&index| &self.entities[index])
        else {
            asked.reply(Err("that is not one of Home Assistant's entities".into()));
            return;
        };
        let entity_id = bridged.entity_id.clone();
        let caps = bridged.description.capabilities.clone();
        let (since, until) = (asked.since, asked.until);
        // The statistic an hour is drawn from, when hours are what's asked for.
        let hourly = if asked.hourly {
            let Some(value) = past::hourly_value(&caps) else {
                // Home Assistant keeps no statistics for it either.
                asked.reply(Ok(Past::default()));
                return;
            };
            Some(value)
        } else {
            None
        };
        let message = if let Some(value) = hourly {
            Outgoing::StatisticsDuringPeriod {
                statistic_id: entity_id.clone(),
                start_time: since.to_string(),
                end_time: until.to_string(),
                types: if value == "mean" {
                    vec!["mean", "min", "max"]
                } else {
                    vec![value]
                },
            }
        } else {
            Outgoing::HistoryDuringPeriod {
                entity_id: entity_id.clone(),
                start_time: since.to_string(),
                end_time: until.to_string(),
                minimal: !past::reads_attributes(&caps),
            }
        };
        let client = self.client.clone();
        let turn = self.history_turn.clone();
        tokio::spawn(async move {
            let answer = tokio::time::timeout(HISTORY_WITHIN, async {
                let _turn = turn
                    .acquire_owned()
                    .await
                    .map_err(|_| "stopping".to_owned())?;
                client
                    .request(message, HISTORY_WITHIN)
                    .await
                    .map_err(|why| format!("Home Assistant did not say: {why}"))
            })
            .await
            .unwrap_or_else(|_| Err("Home Assistant took too long".into()));
            asked.reply(answer.map(|answer| match hourly {
                Some(value) => Past {
                    changes: Vec::new(),
                    hours: past::hours(&answer, &entity_id, value, since, until),
                },
                None => Past {
                    changes: past::changes(&answer, &entity_id, &caps, since, until),
                    hours: Vec::new(),
                },
            }));
        });
    }

    /// The Automations extension asking about Home Assistant's own automations and scripts, to
    /// bring one over or to warn about one (see [`automations`]). Every answer is a read.
    fn ask(&self, ask: IncomingAsk, settings: &Settings) {
        if ask.from != automations::ASKER {
            let why = format!("`{}` cannot ask this extension", ask.from);
            ask.reply(Err(why));
            return;
        }
        let method = ask.method.clone();
        match method.as_str() {
            automations::LIST => {
                let client = self.client.clone();
                let brought = self.entities.clone();
                tokio::spawn(async move {
                    let (states, registry) = tokio::join!(
                        client.request(Outgoing::GetStates, client::READ_TIMEOUT),
                        client.request(Outgoing::EntityRegistry, client::READ_TIMEOUT),
                    );
                    // Without the registry no script's key is known; the automations still are.
                    let registry = registry.unwrap_or_else(|why| {
                        tracing::warn!(%why, "could not read which configuration each script has");
                        Value::Null
                    });
                    let answer = states
                        .map(|states| automations::list(&states, &registry, &brought))
                        .map_err(|why| {
                            format!("could not read Home Assistant's automations: {why}")
                        });
                    ask.reply(answer);
                });
            }
            automations::SETUP | automations::SCRIPT_SETUP => {
                let script = method == automations::SCRIPT_SETUP;
                let what = if script { "script" } else { "automation" };
                let path = automations::asked_id(&ask.params).and_then(|id| {
                    if script {
                        automations::script_path(&id)
                    } else {
                        automations::setup_path(&id)
                    }
                });
                let path = match path {
                    Ok(path) => path,
                    Err(why) => {
                        ask.reply(Err(why));
                        return;
                    }
                };
                let transport = self.transport.clone();
                let token = settings.token.expose().to_owned();
                tokio::spawn(async move {
                    let answer = http::get(
                        &transport,
                        &path,
                        &token,
                        automations::SETUP_MOST,
                        SETUP_WITHIN,
                    )
                    .await
                    .map_err(|why| match why.as_str() {
                        "Home Assistant returned not found for this address" => {
                            format!(
                                "Home Assistant keeps no setup for this {what} that can be read"
                            )
                        }
                        _ => why,
                    })
                    .and_then(|answer| {
                        serde_json::from_slice::<Value>(&answer.body).map_err(|_| {
                            format!("Home Assistant's answer about this {what} is not readable")
                        })
                    });
                    ask.reply(answer);
                });
            }
            automations::ACTING => {
                let client = self.client.clone();
                let reach = self.reach.clone();
                tokio::spawn(async move {
                    let answer = tokio::time::timeout(ACTING_WITHIN, acting(&client, &reach))
                        .await
                        .unwrap_or_else(
                            |_| Err("Home Assistant did not answer in time".to_owned()),
                        );
                    ask.reply(answer);
                });
            }
            other => ask.reply(Err(format!("this extension does not answer `{other}`"))),
        }
    }

    /// A camera watched live, through Home Assistant's own stream of it.
    fn live(&self, live: IncomingLive, settings: &Settings) {
        let camera = self
            .by_unique_id
            .get(&live.unique_id)
            .map(|&index| &self.entities[index])
            .filter(|bridged| {
                matches!(&bridged.description.capabilities, Capabilities::Camera(camera) if camera.live)
            });
        let Some(camera) = camera else {
            live.feed.end(Some(
                "that is not one of Home Assistant's cameras that stream".into(),
            ));
            return;
        };
        tokio::spawn(live::watch(
            self.client.clone(),
            self.transport.clone(),
            settings.token.expose().to_owned(),
            camera.entity_id.clone(),
            live,
        ));
    }

    /// A command was carried out. Its change may already have arrived, before the answer did:
    /// then it's reported again, now saying what caused it.
    fn done(&mut self, done: Done) {
        let now = Instant::now();
        self.causes
            .insert(done.ha_context.clone(), (done.irori_context, now));
        let Some(&index) = self.by_unique_id.get(&done.unique_id) else {
            return;
        };
        let entity_id = self.entities[index].entity_id.clone();
        let arrived = self
            .cache
            .get(&entity_id)
            .is_some_and(|(_, context)| context.as_deref() == Some(done.ha_context.as_str()));
        if arrived {
            self.read_out(&entity_id, false, true, now);
        }
    }
}
