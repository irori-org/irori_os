//! The Automations extension (`docs/specs/flows.md`): the flow engine as a process, with its
//! flows on disk and a page to build, test and debug them.
//!
//! One task owns everything: the engine, the store, and what it knows of the home. It wakes for
//! the core's pushes (state changes, registry changes, the page's questions), for the engine's
//! next timer, for a call's answer, and every couple of seconds to notice edited flow files.

pub mod brief;
pub mod conflicts;
pub mod home_assistant;
pub mod people;
pub mod rpc;
pub mod store;
pub mod twin;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::time::Duration;

use irori_flow_types::Flow;
use irori_flows::{Arm, Effect, Engine, IdGen, ulid, validate};
use irori_protocol::WireCommand;
use irori_protocol::engine::{EngineClient, Incoming, Registry};
use irori_rules::clock::Place;
use irori_rules::{CallData, MapRegistry, RuleService};
use irori_types::{ContextId, RuleId, Timestamp, UserId};
use tokio::sync::mpsc;

use crate::people::{Standing, View};
use crate::store::Store;

/// How often flow files are checked for edits made outside the page.
const POLL: Duration = Duration::from_secs(2);
/// How many polls apart the Home Assistant extension is looked for: about every 30 seconds.
const LOOK_EVERY: u32 = 15;

/// The wall clock. The engine itself never reads it (it's handed "now"); this process does.
pub fn now() -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::now())
}

/// ULIDs from the clock and the operating system's randomness.
#[derive(Debug, Default)]
pub struct RandomIds;

impl IdGen for RandomIds {
    fn run_id(&mut self, now: Timestamp) -> ContextId {
        let mut bytes = [0u8; 16];
        let _ = getrandom::fill(&mut bytes);
        let millis = u64::try_from(now.as_jiff().as_millisecond()).unwrap_or(0);
        ulid(millis, u128::from_le_bytes(bytes))
    }
}

/// The running extension.
pub struct Service {
    pub client: EngineClient,
    pub engine: Engine,
    pub store: Store,
    pub registry: MapRegistry,
    /// Which reading of the home `registry` is: a person's standing is built on one.
    home_was: u64,
    /// Where each person who has a flow, or has asked, stands now (`docs/specs/access.md` §4).
    pub people: BTreeMap<UserId, Standing>,
    /// Whether the flows have been armed once already: before that, what each flow was doing is
    /// not known, and a change made while Irori was stopped is the one to find.
    started: bool,
    /// What the turned-on flows that can't arm watch. A change to one of these can't be taken
    /// on an old reading of the home: what they are missing may just have arrived.
    waiting: BTreeSet<irori_types::EntityId>,
    calls: mpsc::UnboundedSender<(u64, Result<(), String>)>,
    /// The engine's [`Engine::progress`] when the runs in progress were last kept on disk:
    /// `None` until they first are.
    kept: Option<u64>,
    /// Whether the runs kept at the last stop have been taken back. Nothing is kept before:
    /// that would replace the file still to be read.
    taken_back: bool,
    /// The runs in progress that have been kept waiting: what a restart could resume, so what
    /// has to reach the disk before their next call goes out.
    kept_waiting: BTreeSet<ContextId>,
    /// Home Assistant's automations as last listed, used again for a moment.
    recent_list: home_assistant::Recent,
    /// What Home Assistant answered about its automations, read beside the loop
    /// ([`home_assistant`]); the loop finishes with it.
    fetched_tx: mpsc::UnboundedSender<home_assistant::Fetched>,
    fetched: Option<mpsc::UnboundedReceiver<home_assistant::Fetched>>,
    /// Flows whose Home Assistant twin is being switched off right now ([`twin`]).
    pub twins_underway: BTreeSet<RuleId>,
    /// Whether what Irori switched off in Home Assistant was put right since starting
    /// ([`twin::reconcile`]), once the Home Assistant extension is seen.
    pub twins_reconciled: bool,
    /// Whether the Home Assistant extension answered when last looked for ([`twin::look`]):
    /// its automations can be brought over before any of its devices are in the home.
    pub home_assistant_here: bool,
    /// What Home Assistant's own automations act on, for warning about a flow that acts on the
    /// same device ([`conflicts`]).
    pub automations_there: conflicts::Automations,
}

impl Service {
    /// Waits for one of Home Assistant's answers about its automations and finishes with it, as
    /// the service's loop does. For tests, which have no loop; false when there will be none.
    #[doc(hidden)]
    pub async fn finish_one_fetched(&mut self) -> bool {
        let Some(mut fetched) = self.fetched.take() else {
            return false;
        };
        let got = fetched.recv().await;
        self.fetched = Some(fetched);
        match got {
            Some(answered) => {
                rpc::finish_fetched(self, answered);
                true
            }
            None => false,
        }
    }

    /// What a flow of `owner`'s is checked against: the home itself for the home's own, else
    /// the home as that person has it. Why not, when it can't be told.
    pub fn view(&self, owner: Option<&UserId>) -> Result<View<'_>, String> {
        let Some(user) = owner else {
            return Ok(View {
                owner: true,
                registry: &self.registry,
                seen: None,
            });
        };
        match self.people.get(user) {
            Some(standing) if standing.here => Ok(View {
                owner: standing.owner,
                registry: &standing.registry,
                seen: standing.seen.as_ref(),
            }),
            Some(_) => Err(format!(
                "{user} no longer exists, so the entities that their flow can access cannot be determined"
            )),
            None => Err(
                "the entities that the owner of this flow can access are not known yet".to_owned(),
            ),
        }
    }

    /// Everything wrong with `flow`, errors first: what the checker finds, and a warning
    /// wherever it compares a number with a sensor Irori converts to °C. Checked as its owner:
    /// against the rooms they have and what they may send (`docs/specs/access.md` §4).
    pub fn problems(&self, flow: &irori_flow_types::Flow) -> Vec<irori_flow_types::api::Problem> {
        let seen = RefCell::new(Checking::of(&flow.id));
        self.problems_seen(flow, std::slice::from_ref(flow), &seen)
    }

    /// As [`Service::problems`], with `beside` in place of the saved flows of their ids: flows
    /// about to be saved together, which may run each other.
    pub fn problems_beside(
        &self,
        flow: &irori_flow_types::Flow,
        beside: &[Flow],
    ) -> Vec<irori_flow_types::api::Problem> {
        let seen = RefCell::new(Checking::of(&flow.id));
        self.problems_seen(flow, beside, &seen)
    }

    /// As [`Service::problems`]. `drafts` stand in for the saved flows of their ids wherever a
    /// flow runs them; `seen` are the flows being checked further up, where a ring stops.
    fn problems_seen(
        &self,
        flow: &irori_flow_types::Flow,
        drafts: &[Flow],
        seen: &RefCell<Checking>,
    ) -> Vec<irori_flow_types::api::Problem> {
        let view = match self.view(flow.owner.as_ref()) {
            Ok(view) => view,
            Err(why) => {
                return vec![irori_flow_types::api::Problem {
                    severity: irori_flow_types::api::Severity::Error,
                    node: None,
                    wire: None,
                    field: None,
                    message: why,
                }];
            }
        };
        let native: BTreeMap<_, _> = self
            .engine
            .states()
            .into_iter()
            .filter(|state| view.sees(&state.entity_id))
            .filter_map(|state| {
                let unit = state
                    .attributes
                    .iter()
                    .find(|(key, _)| key.as_str() == irori_types::units::Conversion::NATIVE_UNIT)
                    .and_then(|(_, unit)| unit.as_str().map(str::to_owned))?;
                Some((state.entity_id, unit))
            })
            .collect();
        let callees = Callees {
            service: self,
            owner: flow.owner.as_ref(),
            drafts,
            seen,
        };
        let mut problems = validate::check_with(flow, view.registry, view.owner, &callees);
        problems.extend(validate::converted(flow, view.registry, &native));
        if flow.owner.is_some() {
            // A person's flow is checked against their rooms, and says so: what is outside them
            // reads as no entity at all, which is the same thing whether it is hidden or gone.
            for problem in &mut problems {
                if problem.message.contains("no such entity") {
                    problem.message = problem.message.replace(
                        " — check the entity id",
                        " in your rooms — check the entity id",
                    );
                }
            }
        }
        problems
    }
}

/// The flows a flow of `owner`'s may run (`docs/specs/flows.md` §4): a person's flow runs only
/// their own, so another person's or the home's reads as no flow at all; the home's flow runs
/// any. Each is checked as its own owner has the home, so a called flow never reaches more
/// than the flow that runs it.
#[derive(Debug)]
pub struct Callees<'a> {
    pub service: &'a Service,
    pub owner: Option<&'a UserId>,
    /// The flows being checked, in place of the saved ones of their ids.
    pub drafts: &'a [Flow],
    pub seen: &'a RefCell<Checking>,
}

/// One check of a flow and the flows it runs: those being checked further up, where a ring
/// stops, and what each flow it runs came to, so a flow run from several steps, or from
/// several flows below, is checked once.
#[derive(Debug, Default)]
pub struct Checking {
    seen: BTreeSet<RuleId>,
    broken: BTreeMap<RuleId, Option<String>>,
}

impl Checking {
    /// A check that starts at the flow `id`.
    pub fn of(id: &RuleId) -> Self {
        Self {
            seen: BTreeSet::from([id.clone()]),
            broken: BTreeMap::new(),
        }
    }
}

impl validate::Flows for Callees<'_> {
    fn flow(&self, id: &RuleId) -> Option<&Flow> {
        let flow = match self.drafts.iter().find(|draft| &draft.id == id) {
            Some(draft) => draft,
            None => self.service.store.flow(id)?,
        };
        match self.owner {
            Some(user) if flow.owner.as_ref() != Some(user) => None,
            _ => Some(flow),
        }
    }

    fn broken(&self, id: &RuleId) -> Option<String> {
        let flow = self.flow(id)?;
        if let Some(known) = self.seen.borrow().broken.get(id) {
            return known.clone();
        }
        // A flow further up: a ring, which is said where it's found.
        if !self.seen.borrow_mut().seen.insert(id.clone()) {
            return None;
        }
        let problems = self.service.problems_seen(flow, self.drafts, self.seen);
        let why = problems
            .into_iter()
            .find(irori_flow_types::api::Problem::is_error)
            .map(|problem| match problem.node {
                Some(node) => format!("{node}: {}", problem.message),
                None => problem.message,
            });
        let mut checking = self.seen.borrow_mut();
        checking.seen.remove(id);
        checking.broken.insert(id.clone(), why.clone());
        why
    }
}

impl Service {
    /// The flows a dry run or a backtest of `flow` needs beside it: those its `run` steps reach,
    /// as its owner may run them.
    pub fn callees_of(&self, flow: &Flow) -> Vec<Flow> {
        let seen = RefCell::new(Checking::default());
        validate::called_flows(
            flow,
            &Callees {
                service: self,
                owner: flow.owner.as_ref(),
                drafts: std::slice::from_ref(flow),
                seen: &seen,
            },
        )
    }
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service")
            .field("engine", &self.engine)
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

/// Where flows live: `flows/` in the config directory when the core says where that is, else in
/// the extension's own data (and it says so).
pub fn flows_dir() -> (PathBuf, PathBuf) {
    let data = std::env::var_os("IRORI_EXTENSION_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let flows = match std::env::var_os("IRORI_CONFIG_DIR") {
        Some(config) => PathBuf::from(config).join("flows"),
        None => {
            tracing::warn!(
                "the core did not say where the config directory is; keeping flows in this \
                 extension's own data instead"
            );
            data.join("flows")
        }
    };
    (flows, data)
}

/// Where the home is, as the core said it, if it said a time zone this engine knows.
fn place_of(registry: &Registry) -> Option<Place> {
    let said = registry.place.as_ref()?;
    let zone = said.time_zone.as_deref()?;
    match Place::new(zone, said.latitude.zip(said.longitude)) {
        Ok(place) => Some(place),
        Err(error) => {
            tracing::warn!(%error, "the home's time zone cannot be used; time triggers stay off");
            None
        }
    }
}

/// The home as the checks read it, and where it is. What the checks are told about time comes
/// from the place this engine could actually build, so a flow is never armed on a zone it
/// can't tell the time in.
fn registry_view(registry: Registry) -> (MapRegistry, Option<Place>) {
    let place = place_of(&registry);
    let view = MapRegistry {
        entities: registry
            .entities
            .into_iter()
            .map(|entity| (entity.id.clone(), entity))
            .collect(),
        timezone: place.is_some(),
        location: place.as_ref().is_some_and(Place::has_location),
    };
    (view, place)
}

impl Service {
    /// Connects to the core, loads the home and the flows, and arms them.
    pub async fn start(
        client: EngineClient,
        store: Store,
    ) -> Result<(Self, mpsc::UnboundedReceiver<(u64, Result<(), String>)>), String> {
        Self::start_with_codes(client, store, BTreeMap::new()).await
    }

    /// Connects to the core with `codes` already in place before any resumed or startup call runs.
    pub async fn start_with_codes(
        client: EngineClient,
        store: Store,
        codes: BTreeMap<String, String>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<(u64, Result<(), String>)>), String> {
        let (calls, answers) = mpsc::unbounded_channel();
        let (fetched_tx, fetched) = mpsc::unbounded_channel();
        let mut engine = Engine::new(Box::new(RandomIds));
        engine.set_codes(codes);
        // Subscribed before reading, so nothing that happens in between is missed.
        client
            .subscribe(true, true)
            .await
            .map_err(|e| e.to_string())?;
        engine.load_states(client.get_states().await.map_err(|e| e.to_string())?);
        let mut home = client.get_registry().await.map_err(|e| e.to_string())?;
        let copies = std::mem::take(&mut home.copies);
        let (registry, place) = registry_view(home);
        engine.set_place(place, now());
        let mut service = Self {
            client,
            engine,
            store,
            registry,
            home_was: 0,
            people: BTreeMap::new(),
            started: false,
            waiting: BTreeSet::new(),
            calls,
            kept: None,
            taken_back: false,
            kept_waiting: BTreeSet::new(),
            twins_underway: BTreeSet::new(),
            twins_reconciled: false,
            home_assistant_here: false,
            recent_list: home_assistant::Recent::default(),
            automations_there: conflicts::Automations::default(),
            fetched_tx,
            fetched: Some(fetched),
        };
        service.automations_there.copied(copies);
        // The runs going when Irori last stopped. Read, not taken: nothing is kept until they
        // are taken back (`taken_back`), so a stop in between loses none of them.
        // One already on the record ended after it was last kept (a stop between the two
        // writes): it isn't taken back a second time.
        let kept: Vec<_> = service
            .store
            .running()
            .into_iter()
            .filter(|run| {
                !service
                    .store
                    .runs(&run.record.flow_id)
                    .iter()
                    .any(|done| done.run_id == run.record.run_id)
            })
            .collect();
        service.refresh_people().await;
        service.arm();
        service.started = true;
        // After arming, to check each against its flow; before `start`, so a `single` flow's
        // startup trigger sees the run that's going on (`docs/specs/flows.md` §6.1).
        if !kept.is_empty() {
            let resumable = kept.iter().filter(|run| run.resumable()).count();
            tracing::info!(
                runs = kept.len(),
                resumable,
                "taking back the runs in progress at the last stop"
            );
        }
        service.engine.resume(kept, now());
        service.taken_back = true;
        service.engine.start(now());
        service.apply_effects();
        Ok((service, answers))
    }

    /// Asks the core where each person who owns a flow stands now, and takes into account the
    /// people it has not been asked about. Called whenever the home or the people changed, before
    /// the flows are checked again. A flow whose owner is no longer in the home is kept, turned
    /// off, and handed to the owner of the home.
    pub async fn refresh_people(&mut self) {
        let owners: BTreeSet<UserId> = self
            .store
            .flows()
            .filter_map(|flow| flow.owner.clone())
            .chain(self.people.keys().cloned())
            .collect();
        for user in owners {
            self.learn(&user).await;
        }
        self.hand_over_the_gone();
    }

    /// Asks the core where this person stands, and keeps the answer. When the core can't say,
    /// nothing is known of them: what they could reach before might be more than they can now,
    /// so their flows wait to be checked until the core answers.
    pub async fn learn(&mut self, user: &UserId) {
        match self.client.get_reach(user.clone()).await {
            Ok(reach) => {
                // The same answer about the same home is what is already known.
                if self
                    .people
                    .get(user)
                    .is_some_and(|known| known.told == reach && known.home_was == self.home_was)
                {
                    return;
                }
                let standing = Standing::of(reach, &self.registry, self.home_was);
                self.people.insert(user.clone(), standing);
            }
            Err(error) => {
                tracing::warn!(%user, %error, "could not ask what this person can reach");
                self.people.remove(user);
            }
        }
    }

    /// A removed person's flows are kept, turned off, and the home's own: nothing they made is
    /// lost, and nothing keeps running on a person who is not there to answer for it.
    fn hand_over_the_gone(&mut self) {
        let gone: Vec<(RuleId, UserId)> = self
            .store
            .flows()
            .filter_map(|flow| {
                let owner = flow.owner.as_ref()?;
                let standing = self.people.get(owner)?;
                (!standing.here).then(|| (flow.id.clone(), owner.clone()))
            })
            .collect();
        for (id, owner) in gone {
            let Some(mut flow) = self.store.flow(&id).cloned() else {
                continue;
            };
            flow.owner = None;
            flow.enabled = false;
            match self.store.save(&flow, now(), None) {
                Ok(()) => self.client.note(
                    "flow_handed_over",
                    id.as_str(),
                    &format!("{owner} was removed; it is kept, turned off, and the home's own"),
                ),
                Err(error) => {
                    tracing::warn!(flow = %id, %error, "could not hand over a removed person's flow");
                }
            }
        }
    }

    /// Checks every flow against the home and hands them to the engine. A definition not seen
    /// before — a hand edit, say — is kept as a version, so its runs can be drawn on it.
    ///
    /// A person's flow that is running and has lost what it needs of their rooms or their role
    /// is turned off, for good: it does not start again by itself when the room comes back
    /// (`docs/specs/access.md` §4). The reason is said once, to the activity log. Done here and
    /// not only when a flow was seen running, so a change made while Irori was stopped counts.
    /// A flow whose owner could not be asked about is left as it is, until they can be.
    pub fn arm(&mut self) {
        let at = now();
        for flow in self.store.flows() {
            if let Err(error) = self.store.keep_version(flow, at, None) {
                tracing::warn!(flow = %flow.id, %error, "could not keep this version");
            }
        }
        let before = self.engine.armed();
        self.turn_off_what_lost_access(at, &before);
        let arms: Vec<Arm> = self
            .store
            .flows()
            .map(|flow| Arm {
                flow: flow.clone(),
                problems: self.problems(flow),
            })
            .collect();
        self.engine.set_flows(arms, now());
        self.apply_effects();
        // Every change to the flows or the home comes through here, so this is never behind.
        // Asked of the engine, not worked out from what a flow names: an expression naming an
        // entity the home doesn't have can't be read, so that entity isn't among the named.
        let armed = self.engine.armed();
        self.waiting = self
            .store
            .flows()
            .filter(|flow| {
                matches!(
                    armed.get(&flow.id),
                    Some((irori_flow_types::api::Armed::Unarmed { .. }, _))
                )
            })
            .flat_map(|flow| validate::watched(flow, &self.registry))
            .collect();
    }

    /// Turns off the flows of people that are on and can't be, for want of what their owner
    /// has now: what is wrong with them would not be, were the owner the home's. A flow that is
    /// wrong for its own reasons (an entity the home doesn't have) is left to arm again when
    /// the home does.
    fn turn_off_what_lost_access(
        &mut self,
        at: Timestamp,
        before: &BTreeMap<RuleId, (irori_flow_types::api::Armed, String)>,
    ) {
        let lost: Vec<(Flow, String)> = self
            .store
            .flows()
            .filter(|flow| flow.enabled && flow.owner.is_some())
            // One that was running, or any at all when starting: a flow just written that can't
            // run never did, and is told so by the save.
            .filter(|flow| {
                !self.started
                    || matches!(
                        before.get(&flow.id),
                        Some((irori_flow_types::api::Armed::Armed, _))
                    )
            })
            .filter_map(|flow| {
                // Only when they could be asked: a person not told yet is not a person who lost.
                self.view(flow.owner.as_ref()).ok()?;
                let reason = self
                    .problems(flow)
                    .into_iter()
                    .find(|problem| problem.is_error())?
                    .message;
                let seen = RefCell::new(Checking::of(&flow.id));
                let callees = Callees {
                    service: self,
                    owner: None,
                    drafts: &[],
                    seen: &seen,
                };
                let wrong_anyway = validate::check_with(flow, &self.registry, true, &callees)
                    .iter()
                    .any(irori_flow_types::api::Problem::is_error);
                (!wrong_anyway).then(|| (flow.clone(), reason))
            })
            .collect();
        for (mut flow, reason) in lost {
            flow.enabled = false;
            match self.store.save(&flow, at, None) {
                Ok(()) => self
                    .client
                    .note("flow_turned_off", flow.id.as_str(), &reason),
                Err(error) => {
                    tracing::warn!(flow = %flow.id, %error, "could not turn off a flow that cannot run");
                }
            }
        }
    }

    /// Does what the engine asked: keeps its records, keeps the runs in progress, then makes
    /// its calls. In that order: a run is on disk as calling before its call goes out, so a stop
    /// right after can't have it resumed from before the call and make it twice.
    pub fn apply_effects(&mut self) {
        let mut calls = Vec::new();
        for effect in self.engine.take_effects() {
            match effect {
                Effect::Call {
                    call_id,
                    run_id,
                    run_name,
                    parent_id,
                    entity,
                    service,
                    data,
                } => calls.push((call_id, run_id, run_name, parent_id, entity, service, data)),
                Effect::Finished(record) => {
                    tracing::info!(
                        flow = %record.flow_id,
                        run = %record.run_id,
                        outcome = %record.summary().outcome,
                        "run finished"
                    );
                    self.store.add_run(&record);
                }
                Effect::NearMiss(miss) => {
                    tracing::info!(flow = %miss.flow_id, "near-miss: {}", miss.message);
                    self.store.add_near_miss(&miss);
                }
            }
        }
        // Kept on each step a run takes, not each time a wait reads the home again.
        let progress = self.engine.progress();
        let mut held = Vec::new();
        if self.taken_back && self.kept != Some(progress) {
            let saved = self.engine.saved();
            // Synced only when it protects something: a run that is waiting (the power going
            // mustn't lose it), or one that waited and is now calling (an older copy would make
            // the call again). A home whose flows never wait never syncs. A run and the runs it
            // called count as one, by the run a trigger started: a restart takes them back
            // together.
            let roots: BTreeSet<ContextId> = saved
                .iter()
                .map(|run| self.engine.root_of(&run.record.run_id))
                .collect();
            self.kept_waiting.retain(|id| roots.contains(id));
            let sync = saved.iter().any(|run| {
                run.waiting()
                    || self
                        .kept_waiting
                        .contains(&self.engine.root_of(&run.record.run_id))
            });
            let waiting: Vec<ContextId> = saved
                .iter()
                .filter(|run| run.waiting())
                .map(|run| self.engine.root_of(&run.record.run_id))
                .collect();
            self.kept_waiting.extend(waiting);
            if self.store.keep_running(&saved, sync) {
                self.kept = Some(progress);
            } else {
                // Not kept: the file may still show a run that has been kept waiting as it was,
                // so its call must not go out, or a restart would make it again. It fails
                // instead, and the write is tried again at the next step.
                let (stale, sent): (Vec<_>, Vec<_>) = calls
                    .into_iter()
                    .partition(|call| self.kept_waiting.contains(&self.engine.root_of(&call.1)));
                held = stale;
                calls = sent;
            }
        }
        for (call_id, ..) in &held {
            self.engine.call_finished(
                *call_id,
                Err(
                    "Irori could not save the run's progress to disk, so the call was not sent."
                        .to_owned(),
                ),
                now(),
            );
        }
        for (call_id, run_id, run_name, parent_id, entity, service, data) in calls {
            let client = self.client.clone();
            let answers = self.calls.clone();
            let (command, data) = command(service, data.as_ref());
            tokio::spawn(async move {
                let result = client
                    .call_service(entity, command, data, run_id, Some(run_name), parent_id)
                    .await
                    .map_err(|e| e.to_string());
                let _ = answers.send((call_id, result));
            });
        }
        if !held.is_empty() {
            self.apply_effects();
        }
    }

    /// Everything the core pushes.
    pub async fn incoming(&mut self, message: Incoming) -> bool {
        match message {
            Incoming::StateChanged {
                old_state,
                new_state,
                ..
            } => {
                self.engine
                    .state_changed(old_state.map(|s| *s), *new_state, now());
                self.apply_effects();
            }
            Incoming::Missed { events } => {
                // Said before the `RegistryChanged` that reads the home again: the triggers
                // that may have missed a change say so first.
                self.engine.missed(events, now());
                self.apply_effects();
            }
            Incoming::RegistryChanged => self.read_again().await,
            // Bringing a Home Assistant automation over: Home Assistant is read beside the
            // loop, and `finish_fetched` takes it from there.
            // A flow brought over from Home Assistant turned on or off, or deleted: its twin
            // there is switched too (`twin`).
            Incoming::App(request) if twin::takes(self, &request) => twin::start(self, request),
            Incoming::App(request)
                if request.caller.owner
                    && (request.method == home_assistant::RESTORE
                        || request.method == home_assistant::FORGET) =>
            {
                rpc::restore_or_forget(self, request);
            }
            Incoming::App(request) if home_assistant::asks(&request.method) => {
                home_assistant::start(
                    request,
                    &self.client,
                    rpc::home_assistant(self),
                    &self.recent_list,
                    &self.fetched_tx,
                );
            }
            Incoming::App(request) => {
                let result = rpc::handle(
                    self,
                    &request.caller,
                    &request.method,
                    request.params.clone(),
                )
                .await;
                request.answer(result);
            }
            Incoming::Stop => return false,
        }
        true
    }

    /// Reads the registry, the people and the states again, and arms the flows on what it
    /// finds: what a `RegistryChanged` asks for. [`serve`] folds a burst of them into one.
    async fn read_again(&mut self) {
        // The registry changed, or this engine missed events: read both again.
        match self.client.get_registry().await {
            Ok(mut registry) => {
                self.automations_there
                    .copied(std::mem::take(&mut registry.copies));
                let (registry, place) = registry_view(registry);
                self.registry = registry;
                self.home_was += 1;
                self.engine.set_place(place, now());
                // The people may have changed with the home: their rooms, their role, whether
                // they are still here.
                self.refresh_people().await;
                self.arm();
                // A time that was due as the home changed has just fired.
                self.apply_effects();
            }
            Err(error) => tracing::warn!(%error, "could not read the registry again"),
        }
        match self.client.get_states().await {
            Ok(states) => {
                self.engine.resync(states, now());
                self.apply_effects();
            }
            Err(error) => tracing::warn!(%error, "could not read the states again"),
        }
    }

    /// Whether a change to `entity` matters to a flow that can't arm yet: read the home first,
    /// or that flow would lose the change.
    fn waits_for(&self, entity: &irori_types::EntityId) -> bool {
        self.waiting.contains(entity)
    }

    /// The saved flow `id`, or the draft sent along with a request.
    pub fn flow_or_draft(
        &self,
        id: &irori_types::RuleId,
        draft: Option<Flow>,
    ) -> Result<Flow, String> {
        match draft {
            Some(flow) => Ok(flow),
            None => self
                .store
                .flow(id)
                .cloned()
                .ok_or_else(|| format!("there is no flow `{id}`")),
        }
    }
}

/// A rule's service as the core's command: the action after the dot, with `brightness_pct`
/// turned into `brightness`. Toggle takes no data.
pub fn command(
    service: RuleService,
    data: Option<&CallData>,
) -> (
    WireCommand,
    Option<serde_json::Map<String, serde_json::Value>>,
) {
    // As the core takes it: a light's `brightness_pct` worked into `brightness`. A toggle goes
    // without any, as it always has: what it becomes is the core's to decide.
    let data = service
        .service(data)
        .ok()
        .flatten()
        .and_then(|service| service.data());
    (service.action().to_owned(), data)
}

/// The lock and alarm codes a flow can name, from this extension's table in `secrets.toml`:
/// `[automations.codes]`, a name and its code on each line. One that isn't text is left out and
/// said by its name only. A change to the table restarts the extension, which reads it again.
fn codes(settings: &serde_json::Value) -> BTreeMap<String, String> {
    let Some(table) = settings.get("codes").and_then(serde_json::Value::as_object) else {
        return BTreeMap::new();
    };
    table
        .iter()
        .filter_map(|(name, code)| match code.as_str() {
            Some(code) => Some((name.clone(), code.to_owned())),
            None => {
                tracing::warn!(%name, "a code in [automations.codes] isn't text; it's left out");
                None
            }
        })
        .collect()
}

/// Runs the extension until the core says stop.
#[cfg(not(target_family = "wasm"))]
pub async fn run() -> Result<(), String> {
    run_over(tokio::io::stdin(), tokio::io::stdout()).await
}

/// [`run`] with the core at the other end of any pair of streams.
pub async fn run_over<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (settings, client, incoming) = irori_protocol::engine::connect(reader, writer)
        .await
        .map_err(|e| e.to_string())?;
    let codes = codes(&settings);
    let (flows, data) = flows_dir();
    let store = Store::open(flows, data);
    for problem in store.problems() {
        tracing::warn!(file = %problem.file, "{}", problem.reason);
    }
    let (service, answers) = Service::start_with_codes(client, store, codes).await?;
    tracing::info!(flows = service.store.flows().count(), "automations started");
    serve(service, incoming, answers).await;
    Ok(())
}

/// How long the home must go without another registry change before it is read again. An
/// extension describing its devices sends one change per device and per entity, thousands at
/// once on a big network: they are read as one.
pub const SETTLE: Duration = Duration::from_millis(250);

/// The longest a registry change waits to be read while more keep coming, so a flow on a device
/// that was just added arms even while another extension is still describing its own.
pub const SETTLE_AT_MOST: Duration = Duration::from_secs(1);

/// The least time between two readings of the home when one is asked for early. A flow that
/// names a device gone for good is always "waiting", so its busy sensor can't turn a burst back
/// into a reading per change.
const READ_EARLY_EVERY: Duration = Duration::from_millis(100);

/// A registry change not read yet: when the first and the last of them came.
#[derive(Debug, Clone, Copy)]
struct Unread {
    first: tokio::time::Instant,
    last: tokio::time::Instant,
}

impl Unread {
    fn due(self) -> tokio::time::Instant {
        (self.last + SETTLE).min(self.first + SETTLE_AT_MOST)
    }
}

/// What [`serve`] keeps about reading the home again.
#[derive(Debug, Default)]
struct Reading {
    unread: Option<Unread>,
    /// Messages taken off the queue ahead of a reading, still to handle, in order.
    held: VecDeque<Incoming>,
    last: Option<tokio::time::Instant>,
}

impl Reading {
    /// The next message, those held back first. Cancel-safe.
    async fn next(&mut self, incoming: &mut mpsc::UnboundedReceiver<Incoming>) -> Option<Incoming> {
        match self.held.pop_front() {
            Some(message) => Some(message),
            None => incoming.recv().await,
        }
    }

    /// Reads the home now. Registry changes already queued are answered by this reading, so
    /// they are dropped; everything else stays queued, in order.
    async fn read(
        &mut self,
        service: &mut Service,
        incoming: &mut mpsc::UnboundedReceiver<Incoming>,
    ) {
        if let Some(last) = self.last {
            tokio::time::sleep_until(last + READ_EARLY_EVERY).await;
        }
        self.unread = None;
        self.held
            .retain(|message| !matches!(message, Incoming::RegistryChanged));
        for _ in 0..incoming.len() {
            match incoming.try_recv() {
                Ok(Incoming::RegistryChanged) => {}
                Ok(message) => self.held.push_back(message),
                Err(_) => break,
            }
        }
        self.last = Some(tokio::time::Instant::now());
        service.read_again().await;
    }
}

/// Serves what the core sends until it says stop, then stops the runs.
///
/// State changes, the page's questions, call answers and timers are taken as they come, in
/// order. Registry changes are not read one by one: each re-read is the whole home, so a burst
/// of them is read once, [`SETTLE`] after the last or [`SETTLE_AT_MOST`] after the first.
///
/// The home is read at once when an old reading would give a wrong answer: for a page's
/// question, for a state a flow that can't arm yet watches, and after events were missed,
/// since what flows would read is then known to be out of date.
pub async fn serve(
    mut service: Service,
    mut incoming: mpsc::UnboundedReceiver<Incoming>,
    mut answers: mpsc::UnboundedReceiver<(u64, Result<(), String>)>,
) {
    let mut poll = tokio::time::interval(POLL);
    let mut ticks: u32 = 0;
    let mut reading = Reading::default();
    let mut fetched = service
        .fetched
        .take()
        .expect("served once, with what Home Assistant answers");
    loop {
        let wake = service.engine.next_deadline().map(|at| {
            let wait = at.as_jiff().duration_since(now().as_jiff());
            tokio::time::Instant::now() + Duration::try_from(wait).unwrap_or(Duration::ZERO)
        });
        let due = reading.unread.map(Unread::due);
        tokio::select! {
            message = reading.next(&mut incoming) => {
                let Some(message) = message else { break };
                match message {
                    Incoming::RegistryChanged => {
                        let at = tokio::time::Instant::now();
                        reading.unread = Some(match reading.unread {
                            Some(unread) => Unread { last: at, ..unread },
                            None => Unread { first: at, last: at },
                        });
                    }
                    // Said first, as ever: the triggers that may have missed a change.
                    message @ Incoming::Missed { .. } => {
                        service.incoming(message).await;
                        reading.read(&mut service, &mut incoming).await;
                    }
                    message => {
                        let first = reading.unread.is_some()
                            && match &message {
                                Incoming::App(_) => true,
                                Incoming::StateChanged { entity_id, .. } => {
                                    service.waits_for(entity_id)
                                }
                                _ => false,
                            };
                        if first {
                            reading.read(&mut service, &mut incoming).await;
                        }
                        if !service.incoming(message).await {
                            break;
                        }
                    }
                }
            }
            Some(answered) = fetched.recv() => {
                rpc::finish_fetched(&mut service, answered);
            }
            Some((call_id, result)) = answers.recv() => {
                service.engine.call_finished(call_id, result, now());
                service.apply_effects();
            }
            () = sleep_until(wake) => {
                service.engine.advance(now());
                service.apply_effects();
            }
            () = sleep_until(due) => {
                reading.read(&mut service, &mut incoming).await;
            }
            _ = poll.tick() => {
                // Whether the Home Assistant extension is here is looked at now and then, not
                // on every question the page asks.
                if ticks.is_multiple_of(LOOK_EVERY) {
                    twin::look(&service);
                }
                ticks = ticks.wrapping_add(1);
                if service.store.poll() {
                    for problem in service.store.problems() {
                        tracing::warn!(file = %problem.file, "{}", problem.reason);
                    }
                    service.refresh_people().await;
                    service.arm();
                }
            }
        }
    }
    service.engine.shutdown(now());
    service.apply_effects();
}

async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// History the core keeps per entity; a backtest over a chattier entity covers less than a day.
pub const HISTORY_CAP: usize = 2_000;

/// A day, the window backtests and the timeline look back over.
pub fn a_day_before(now: Timestamp) -> Timestamp {
    Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24))
            .unwrap_or(now.as_jiff()),
    )
}

/// Only for [`rpc`]: the history the flow watches since `since`.
pub(crate) async fn history(
    service: &Service,
    flow: &Flow,
    callees: &[Flow],
    since: Timestamp,
) -> Result<BTreeMap<irori_types::EntityId, Vec<irori_types::EntityState>>, String> {
    // What a person's flow reads is what they have: the history of anything else is not theirs
    // to ask for, whatever a draft says. The flows it runs read with it.
    let view = service.view(flow.owner.as_ref())?;
    let entities: Vec<_> = std::iter::once(flow)
        .chain(callees)
        .flat_map(|flow| validate::watched(flow, view.registry))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|entity| view.sees(entity))
        .collect();
    if entities.is_empty() {
        return Ok(BTreeMap::new());
    }
    service
        .client
        .get_history(entities, since)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_read_from_the_codes_table_and_anything_but_text_is_left_out() {
        let settings = serde_json::json!({
            "codes": { "front_door": "4321", "alarm": 1234, "garage": "0007" },
            "other": "kept for something else"
        });
        assert_eq!(
            codes(&settings),
            BTreeMap::from([
                ("front_door".to_owned(), "4321".to_owned()),
                ("garage".to_owned(), "0007".to_owned()),
            ])
        );
        assert!(codes(&serde_json::json!({})).is_empty());
        assert!(codes(&serde_json::json!({ "codes": "not a table" })).is_empty());
    }
}
