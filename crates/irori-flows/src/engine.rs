//! Running flows (`docs/specs/flows.md` §2.3, §3, §6).
//!
//! Sans-IO (F7): the engine never awaits, sleeps or reads the clock. It's handed what happened
//! and when — a state change, a call's answer, time passing — and hands back the calls to make
//! and the runs and near-misses to keep ([`Effect`]). The same code runs live, in a dry run with
//! a virtual clock, and in a backtest over history.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use irori_flow_types::api::{ActiveRun, Armed, Problem, TokenAt};
use irori_flow_types::trace::{
    AbortReason, CallDetail, Ending, NearMiss, NearMissKind, Outcome, Read, RunRecord, Step,
    TestKind,
};
use irori_flow_types::{
    CallData, Condition, Flow, Given, JoinMode, LimitedMode, MAX_CALL_DEPTH, Mode, NamedMode, Node,
    NodeId, Port, ROUND, Repeat, RuleService, Trigger, TypedValue, Values, WaitUntil, Wire,
};
use irori_rules::clock::{self, Place};
use irori_rules::cron::CronSpec;
use irori_rules::eval::{self, Evaluator, Snapshot};
use irori_types::{Availability, ContextId, EntityId, EntityState, RuleId, Timestamp, UserId};
use serde::{Deserialize, Serialize};

mod resume;

pub use resume::{LATE_AT_MOST, SETTLE_AT_MOST, SavedRun};

/// The most steps one run may take: fan-out can't loop, but it can multiply.
pub const MAX_STEPS: u32 = 256;

/// The most steps a run and every run it calls may take together: flows that run flows, each
/// repeated, multiply too (`docs/specs/flows.md` §9).
pub const MAX_TREE_STEPS: u32 = 2048;

/// Where run ids come from. The extension mints ULIDs from the clock and randomness; a dry run
/// or a backtest counts, so the same input gives the same output.
pub trait IdGen: Send {
    fn run_id(&mut self, now: Timestamp) -> ContextId;
}

/// A ULID: 48 bits of milliseconds, then 80 of `random`.
pub fn ulid(millis: u64, random: u128) -> ContextId {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let value: u128 = (u128::from(millis & 0xFFFF_FFFF_FFFF) << 80) | (random & ((1 << 80) - 1));
    let text: String = (0..26)
        .rev()
        .map(|i| ALPHABET[((value >> (i * 5)) & 31) as usize] as char)
        .collect();
    ContextId::try_from(text).expect("a ULID is always a valid context id")
}

/// Counts, for runs that don't need to be unique outside one simulation.
#[derive(Debug, Default)]
pub struct CountingIds(u128);

impl IdGen for CountingIds {
    fn run_id(&mut self, now: Timestamp) -> ContextId {
        self.0 += 1;
        ulid(millis(now), self.0)
    }
}

fn millis(t: Timestamp) -> u64 {
    u64::try_from(t.as_jiff().as_millisecond()).unwrap_or(0)
}

fn plus(t: Timestamp, ms: i64) -> Timestamp {
    Timestamp::from_jiff(
        t.as_jiff()
            .checked_add(jiff::SignedDuration::from_millis(ms))
            .unwrap_or(t.as_jiff()),
    )
}

/// A flow to run, with what layer 3 found wrong with it.
#[derive(Debug, Clone)]
pub struct Arm {
    pub flow: Flow,
    pub problems: Vec<Problem>,
}

/// Something for whoever drives the engine to do or keep.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Call this service, then say how it went with [`Engine::call_finished`].
    Call {
        call_id: u64,
        run_id: ContextId,
        /// The name of the flow the run is of: for a flow another one called, its own. Said
        /// here because the run may have ended by the time the call is made: a stop on another
        /// path ends it in the same step.
        run_name: String,
        parent_id: Option<ContextId>,
        entity: EntityId,
        service: RuleService,
        data: Option<CallData>,
    },
    /// A run ended; keep its record.
    Finished(Box<RunRecord>),
    /// Keep this near-miss.
    NearMiss(NearMiss),
}

#[derive(Debug, Clone)]
struct Firing {
    trigger: NodeId,
    cause: Option<ContextId>,
    test: Option<TestKind>,
    /// The person who started it by hand, if one did. Carried with the firing, not read when it
    /// starts: one that waits its turn in a queue starts long after the call that made it.
    by: Option<UserId>,
    note: String,
    reads: Vec<Read>,
    /// For a `called` trigger fired by hand: the inputs, defaults filled in.
    inputs: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug)]
struct Loaded {
    flow: Arc<Flow>,
    version: String,
    armed: Armed,
    /// `for` counting on a trigger: until when.
    holds: BTreeMap<NodeId, Timestamp>,
    /// The holds above that started again only because their entity came back with the value
    /// it had (a restart, a device reconnecting), not because the value changed.
    back: BTreeSet<NodeId>,
    queue: VecDeque<Firing>,
    /// Only a `run` step starts it ([`Engine::only_when_called`]).
    called_only: bool,
}

impl Loaded {
    /// Whether its own triggers start runs.
    fn fires(&self) -> bool {
        self.armed == Armed::Armed && !self.called_only
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "doing", rename_all = "snake_case")]
enum Doing {
    Ready,
    Delay {
        until: Timestamp,
    },
    Wait {
        since: Timestamp,
        timeout: Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        holding_since: Option<Timestamp>,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        watch: BTreeSet<EntityId>,
    },
    Call {
        call_id: u64,
    },
    Joined,
    /// A `run` step waiting for the run it called (of round `round`) to end.
    Called {
        run: ContextId,
        round: u32,
    },
}

/// What follows a round of a repeating `run` step.
enum Next {
    /// The next round is running.
    Started,
    /// The repeat is over: why, in words.
    Done(String),
    /// It ends in an error.
    Failed(String),
}

/// Where a called run's outcome goes: the caller's run, and its path waiting at the `run` step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Parent {
    run: ContextId,
    token: u32,
}

#[derive(Debug)]
struct Token {
    node: NodeId,
    via: Option<Wire>,
    /// Its step in the record, once it has one.
    step: Option<usize>,
    doing: Doing,
}

#[derive(Debug, Default)]
struct JoinState {
    /// The wires tokens have come in on, and the tokens parked here.
    arrived: BTreeMap<Wire, u32>,
    passed: bool,
    deadline: Option<Timestamp>,
}

#[derive(Debug)]
struct Run {
    flow: Arc<Flow>,
    record: RunRecord,
    tokens: BTreeMap<u32, Token>,
    next_token: u32,
    vars: BTreeMap<String, serde_json::Value>,
    joins: BTreeMap<NodeId, JoinState>,
    error: Option<(NodeId, String)>,
    stopped: Option<(NodeId, Option<String>)>,
    /// Resumed after a restart and waiting for the home to come back before what fell due
    /// while Irori was stopped goes on (`resume.rs`).
    settle: Option<resume::Settle>,
    /// Paths taken back after a restart: their step keeps saying so as its note changes.
    resumed: BTreeSet<u32>,
    /// For a run a `run` step started: whose it is. Its record goes into that step when it ends.
    parent: Option<Parent>,
    /// How many runs deep it is: 0 for one a trigger started.
    depth: usize,
    /// For a run a trigger started: the steps it and every run it called have taken.
    tree_steps: u32,
}

impl Run {
    /// Nothing left to go on: no path, or every path parked at a join.
    fn idle(&self) -> bool {
        self.tokens
            .values()
            .all(|token| token.doing == Doing::Joined)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Timer {
    Hold {
        flow: RuleId,
        node: NodeId,
    },
    Token {
        run: ContextId,
        token: u32,
    },
    Join {
        run: ContextId,
        node: NodeId,
    },
    /// A time or sun trigger's next moment.
    Clock {
        flow: RuleId,
        node: NodeId,
    },
    /// A resumed run has waited long enough for the home to come back.
    Settle {
        run: ContextId,
    },
}

/// The flow engine.
pub struct Engine {
    flows: BTreeMap<RuleId, Loaded>,
    states: Arc<BTreeMap<EntityId, EntityState>>,
    runs: BTreeMap<ContextId, Run>,
    /// Who a test started by hand is for, while it is being started.
    by_hand: Option<UserId>,
    timers: BTreeSet<(Timestamp, u64, Timer)>,
    ready: VecDeque<(ContextId, u32)>,
    effects: Vec<Effect>,
    eval: Evaluator,
    ids: Box<dyn IdGen>,
    next_call: u64,
    next_timer: u64,
    /// Calls are recorded as done instead of asked for (dry runs, backtests).
    dry: bool,
    /// Flows that only a `run` step starts here, whatever other triggers they have: the ones
    /// a simulated flow calls ([`Engine::only_when_called`]).
    called_only: BTreeSet<RuleId>,
    /// Lock and alarm codes, by name, from `secrets.toml`. Only ever put into a call as it's
    /// sent: a trace, a saved run and a note keep the name.
    codes: BTreeMap<String, String>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("flows", &self.flows.len())
            .field("runs", &self.runs.len())
            .field("dry", &self.dry)
            .finish_non_exhaustive()
    }
}

impl Engine {
    pub fn new(ids: Box<dyn IdGen>) -> Self {
        Self {
            flows: BTreeMap::new(),
            states: Arc::default(),
            runs: BTreeMap::new(),
            by_hand: None,
            timers: BTreeSet::new(),
            ready: VecDeque::new(),
            effects: Vec::new(),
            eval: Evaluator::default(),
            ids,
            next_call: 0,
            next_timer: 0,
            dry: false,
            called_only: BTreeSet::new(),
            codes: BTreeMap::new(),
        }
    }

    /// The codes a call can name, from `secrets.toml` (`[automations.codes]`). A dry run never
    /// reads them: nothing it does is sent, so a code stands in.
    pub fn set_codes(&mut self, codes: BTreeMap<String, String>) {
        self.codes = codes;
    }

    /// Keeps the triggers of these flows from firing by themselves; a `run` step still starts
    /// them. The flows stay whole, so a join counts the same wires as in the live flow. Call it
    /// before [`Engine::set_flows`].
    pub fn only_when_called(&mut self, flows: impl IntoIterator<Item = RuleId>) {
        self.called_only = flows.into_iter().collect();
    }

    /// An engine whose calls are recorded instead of made.
    pub fn dry(ids: Box<dyn IdGen>) -> Self {
        Self {
            dry: true,
            ..Self::new(ids)
        }
    }

    /// Replaces what the engine knows of the home, without firing anything.
    pub fn load_states(&mut self, states: impl IntoIterator<Item = EntityState>) {
        self.states = Arc::new(
            states
                .into_iter()
                .map(|state| (state.entity_id.clone(), state))
                .collect(),
        );
    }

    pub fn state(&self, entity: &EntityId) -> Option<&EntityState> {
        self.states.get(entity)
    }

    /// Replaces what the engine knows of the home after it may have missed changes, and looks
    /// at every wait again against the fresh values. Triggers don't fire: a missed change can't
    /// be told apart from no change.
    pub fn resync(&mut self, states: impl IntoIterator<Item = EntityState>, now: Timestamp) {
        self.load_states(states);
        let waiting: Vec<(ContextId, u32)> = self
            .runs
            .iter()
            .filter(|(_, run)| run.settle.is_none())
            .flat_map(|(run_id, run)| {
                run.tokens
                    .iter()
                    .filter(|(_, token)| matches!(token.doing, Doing::Wait { .. }))
                    .map(move |(token_id, _)| (run_id.clone(), *token_id))
            })
            .collect();
        for (run, token) in waiting {
            self.check_wait(&run, token, now);
        }
        if self.runs.values().any(|run| run.settle.is_some()) {
            let entities: Vec<EntityId> = self.states.keys().cloned().collect();
            for entity in &entities {
                self.settle_heard(entity, now);
            }
        }
        self.drive(now);
    }

    /// The engine wasn't sent `events` of the home's events. An armed flow whose triggers watch
    /// entities may have missed a change and can't tell: it gets one near-miss saying so, at its
    /// first such trigger and naming every entity they watch, so "why didn't it fire?" has an
    /// answer without crowding out the near-misses that came before. Call [`Engine::resync`]
    /// after, with the fresh states.
    pub fn missed(&mut self, events: u64, now: Timestamp) {
        let watching: Vec<(RuleId, NodeId, Vec<EntityId>)> = self
            .flows
            .iter()
            .filter(|(_, loaded)| loaded.fires())
            .filter_map(|(id, loaded)| {
                let triggers: Vec<(&NodeId, &EntityId)> = loaded
                    .flow
                    .nodes
                    .iter()
                    .filter_map(|(node, n)| match n {
                        Node::Trigger { trigger } => trigger_entity(trigger).map(|e| (node, e)),
                        _ => None,
                    })
                    .collect();
                let (first, _) = triggers.first()?;
                let entities: BTreeSet<EntityId> = triggers
                    .iter()
                    .map(|(_, entity)| (*entity).clone())
                    .collect();
                Some((id.clone(), (*first).clone(), entities.into_iter().collect()))
            })
            .collect();
        let missed = if events == 1 {
            "1 event".to_owned()
        } else {
            format!("{events} events")
        };
        for (flow, node, entities) in watching {
            let reads = entities
                .iter()
                .map(|entity| to_read(eval::Read::of_field(entity, None, &self.states)))
                .collect();
            let names: Vec<String> = entities.iter().map(ToString::to_string).collect();
            self.near_miss(
                &flow,
                &node,
                NearMissKind::Missed,
                format!(
                    "Irori was overloaded and {missed} in the home were not delivered; a change \
                     to {} may have been missed",
                    names.join(" or ")
                ),
                reads,
                now,
            );
        }
    }

    /// Everything the engine knows of the home.
    pub fn states(&self) -> Vec<EntityState> {
        self.states.values().cloned().collect()
    }

    /// Says where the home is: its time zone, and its coordinates if it has them. Time and sun
    /// triggers are worked out again from here, and windows of time are read in this zone.
    pub fn set_place(&mut self, place: Option<Place>, now: Timestamp) {
        if self.eval.place() == place.as_ref() {
            return;
        }
        // What was due in the old zone happens first: a change of place mustn't swallow it.
        self.advance(now);
        self.eval.set_place(place);
        self.wind_clocks(now);
    }

    /// Where the home is, as last said.
    pub fn place(&self) -> Option<&Place> {
        self.eval.place()
    }

    /// When each time or sun trigger of `flow` next fires, by node.
    pub fn next_clock(&self, flow: &RuleId) -> BTreeMap<NodeId, Timestamp> {
        self.timers
            .iter()
            .filter_map(|(at, _, timer)| match timer {
                Timer::Clock { flow: of, node } if of == flow => Some((node.clone(), *at)),
                _ => None,
            })
            .collect()
    }

    /// Puts every armed flow's time and sun triggers on the clock again, from `now`.
    fn wind_clocks(&mut self, now: Timestamp) {
        self.timers
            .retain(|(_, _, timer)| !matches!(timer, Timer::Clock { .. }));
        let Some(place) = self.eval.place().cloned() else {
            return;
        };
        let due: Vec<(Timestamp, RuleId, NodeId)> = self
            .flows
            .iter()
            .filter(|(_, loaded)| loaded.fires())
            .flat_map(|(id, loaded)| {
                let place = &place;
                loaded.flow.nodes.iter().filter_map(move |(node, kind)| {
                    let Node::Trigger { trigger } = kind else {
                        return None;
                    };
                    next_moment(place, trigger, now).map(|at| (at, id.clone(), node.clone()))
                })
            })
            .collect();
        for (at, flow, node) in due {
            self.schedule(at, Timer::Clock { flow, node });
        }
    }

    /// The flows to run. A flow whose definition changed, that was turned off, or that now has
    /// problems has its runs aborted; one that's the same keeps them.
    pub fn set_flows(&mut self, arms: Vec<Arm>, now: Timestamp) {
        // A time trigger that was due under the old set fires before the set changes.
        self.advance(now);
        let mut next = BTreeMap::new();
        let mut armed_now = Vec::new();
        for Arm { flow, problems } in arms {
            let version = flow.version();
            let armed = if !flow.enabled {
                Armed::Disabled
            } else if let Some(problem) = problems.iter().find(|p| p.is_error()) {
                Armed::Unarmed {
                    reason: match &problem.node {
                        Some(node) => format!("{node}: {}", problem.message),
                        None => problem.message.clone(),
                    },
                }
            } else {
                Armed::Armed
            };
            let id = flow.id.clone();
            let old = self.flows.remove(&id);
            let same = old.as_ref().is_some_and(|old| old.version == version);
            let was_armed = old.as_ref().is_some_and(|old| old.armed == Armed::Armed);
            let (holds, back, queue) = match old {
                Some(old) if same && was_armed && armed == Armed::Armed => {
                    (old.holds, old.back, old.queue)
                }
                _ => {
                    let reason = if armed == Armed::Disabled {
                        AbortReason::Disabled
                    } else {
                        AbortReason::Changed
                    };
                    // A run taken back after a restart and waiting for this flow to arm stays
                    // while the flow is the same and not turned off (`resume.rs`).
                    let spare = same && armed != Armed::Disabled;
                    self.abort_flow_sparing(&id, reason, spare, now);
                    (BTreeMap::new(), BTreeSet::new(), VecDeque::new())
                }
            };
            if same && !was_armed && armed == Armed::Armed {
                armed_now.push(id.clone());
            }
            let called_only = self.called_only.contains(&id);
            next.insert(
                id,
                Loaded {
                    called_only,
                    flow: Arc::new(flow),
                    version,
                    armed,
                    holds,
                    back,
                    queue,
                },
            );
        }
        let removed: Vec<RuleId> = self.flows.keys().cloned().collect();
        for id in removed {
            self.abort_flow(&id, AbortReason::Removed, now);
        }
        self.flows = next;
        self.wind_clocks(now);
        for id in armed_now {
            self.flow_armed(&id, now);
        }
        // A called run aborted with its flow sends its caller on, by `error`.
        self.drive(now);
    }

    /// Whether no run is under way.
    pub fn idle(&self) -> bool {
        self.runs.is_empty()
    }

    /// Whether each flow is armed, and why not.
    pub fn armed(&self) -> BTreeMap<RuleId, (Armed, String)> {
        self.flows
            .iter()
            .map(|(id, loaded)| (id.clone(), (loaded.armed.clone(), loaded.version.clone())))
            .collect()
    }

    /// Fires every armed flow's `startup` triggers: the engine has just started.
    pub fn start(&mut self, now: Timestamp) {
        let startups: Vec<(RuleId, NodeId)> = self
            .flows
            .iter()
            .filter(|(_, loaded)| loaded.fires())
            .flat_map(|(id, loaded)| {
                loaded
                    .flow
                    .nodes
                    .iter()
                    .filter(|(_, node)| {
                        matches!(
                            node,
                            Node::Trigger {
                                trigger: Trigger::Startup {}
                            }
                        )
                    })
                    .map(move |(node, _)| (id.clone(), node.clone()))
            })
            .collect();
        for (flow, node) in startups {
            // Option B (issue #93): a run taken back after the restart is the one going on.
            if self.has_resumed_run(&flow) {
                self.near_miss(
                    &flow,
                    &node,
                    NearMissKind::Dropped,
                    "Irori started. A resumed run of this flow is in progress, so no new run \
                     was started."
                        .into(),
                    Vec::new(),
                    now,
                );
                continue;
            }
            self.fire_now(
                &flow,
                Firing {
                    trigger: node,
                    cause: None,
                    test: None,
                    by: None,
                    note: "Irori started".into(),
                    reads: Vec::new(),
                    inputs: BTreeMap::new(),
                },
                now,
            );
        }
        self.hold_what_already_holds(now);
        self.drive(now);
    }

    /// At start, a trigger with a `for` whose entity already has the value it wants counts
    /// from when that value last changed, as it would have had the engine been running then.
    /// After Irori restarts, a device can come back before the engine is listening; without
    /// this, "no motion for 15 minutes" wouldn't count until the motion sensor changed again.
    /// A value that already lasted the whole `for` before the engine started doesn't fire.
    fn hold_what_already_holds(&mut self, now: Timestamp) {
        let holding: Vec<(RuleId, NodeId, Trigger)> = self
            .flows
            .iter()
            .filter(|(_, loaded)| loaded.fires())
            .flat_map(|(id, loaded)| {
                loaded
                    .flow
                    .nodes
                    .iter()
                    .filter_map(move |(node, n)| match n {
                        Node::Trigger {
                            trigger: trigger @ Trigger::State { hold: Some(_), .. },
                        } if !loaded.holds.contains_key(node) => {
                            Some((id.clone(), node.clone(), trigger.clone()))
                        }
                        _ => None,
                    })
            })
            .collect();
        for (flow, node, trigger) in holding {
            let Trigger::State {
                entity,
                field,
                from,
                to,
                above,
                below,
                hold: Some(hold),
            } = &trigger
            else {
                continue;
            };
            if entity.kind().counts_every_report() {
                continue;
            }
            let Some(state) = self.states.get(entity) else {
                continue;
            };
            if state.availability != Availability::Available || state.state.is_none() {
                continue;
            }
            let value = eval::Read::of_field(entity, field.as_ref(), &self.states).value;
            if value.is_null() {
                continue;
            }
            let wanted = if above.is_some() || below.is_some() {
                value.as_f64().is_some_and(|n| {
                    above.is_none_or(|above| n > above) && below.is_none_or(|below| n < below)
                })
            } else {
                // As from not knowing: a `from` has to allow that.
                from.as_ref()
                    .is_none_or(|from| any_matches(from, &serde_json::Value::Null))
                    && to.as_ref().is_none_or(|to| any_matches(to, &value))
            };
            if !wanted {
                continue;
            }
            let until = plus(state.last_changed, hold.millis());
            if until <= now {
                continue;
            }
            if let Some(loaded) = self.flows.get_mut(&flow) {
                loaded.holds.insert(node.clone(), until);
                loaded.back.remove(&node);
            }
            self.schedule(until, Timer::Hold { flow, node });
        }
    }

    /// As [`Engine::fire`], for a test a regular user started: the run's record says who.
    pub fn fire_by(
        &mut self,
        flow: &RuleId,
        trigger: &NodeId,
        test: Option<TestKind>,
        by: Option<UserId>,
        now: Timestamp,
    ) -> Result<Option<ContextId>, String> {
        self.fire_with(flow, trigger, test, by, BTreeMap::new(), now)
    }

    /// As [`Engine::fire_by`], with the inputs for a callable flow's `called` trigger.
    pub fn fire_with(
        &mut self,
        flow: &RuleId,
        trigger: &NodeId,
        test: Option<TestKind>,
        by: Option<UserId>,
        inputs: BTreeMap<String, serde_json::Value>,
        now: Timestamp,
    ) -> Result<Option<ContextId>, String> {
        self.by_hand = by;
        let started = self.fire_inputs(flow, trigger, test, inputs, now);
        self.by_hand = None;
        started
    }

    /// Fires `trigger` by hand, as if it just happened. Answers the run's id, or why it can't.
    /// The flow's mode applies: a `single` flow already running refuses.
    pub fn fire(
        &mut self,
        flow: &RuleId,
        trigger: &NodeId,
        test: Option<TestKind>,
        now: Timestamp,
    ) -> Result<Option<ContextId>, String> {
        self.fire_inputs(flow, trigger, test, BTreeMap::new(), now)
    }

    fn fire_inputs(
        &mut self,
        flow: &RuleId,
        trigger: &NodeId,
        test: Option<TestKind>,
        given: BTreeMap<String, serde_json::Value>,
        now: Timestamp,
    ) -> Result<Option<ContextId>, String> {
        let loaded = self
            .flows
            .get(flow)
            .ok_or_else(|| format!("there is no flow `{flow}`"))?;
        let inputs = match loaded.flow.nodes.get(trigger) {
            Some(Node::Trigger {
                trigger: Trigger::Called {},
            }) => loaded
                .flow
                .callable
                .as_ref()
                .ok_or_else(|| format!("`{flow}` is not callable"))?
                .fill(given)?,
            Some(Node::Trigger { .. }) if given.is_empty() => BTreeMap::new(),
            Some(Node::Trigger { .. }) => {
                return Err(format!(
                    "`{trigger}` takes no inputs: only a `called` trigger does"
                ));
            }
            _ => return Err(format!("`{trigger}` is not a trigger of `{flow}`")),
        };
        match &loaded.armed {
            Armed::Armed => {}
            Armed::Disabled => return Err(format!("`{flow}` is turned off")),
            Armed::Unarmed { reason } => return Err(format!("`{flow}` cannot run: {reason}")),
        }
        let started = self.fire_now(
            flow,
            Firing {
                trigger: trigger.clone(),
                cause: None,
                test,
                by: self.by_hand.clone().filter(|_| test.is_some()),
                note: "fired by hand".into(),
                reads: Vec::new(),
                inputs,
            },
            now,
        );
        self.drive(now);
        Ok(started)
    }

    /// Cuts a run short. `false` if there's no such run going.
    pub fn cancel(&mut self, run: &ContextId, now: Timestamp) -> bool {
        // A run another flow called is cancelled with the run that called it.
        let found = self.runs.get(run).is_some_and(|run| run.parent.is_none());
        if !found {
            return false;
        }
        self.finish(
            run,
            Some(Outcome::Aborted {
                reason: AbortReason::Cancelled,
            }),
            now,
        );
        self.drive(now);
        found
    }

    /// The records of the runs in progress, as far as each has got.
    pub fn in_progress(&self) -> Vec<RunRecord> {
        self.runs
            .values()
            .filter(|run| run.parent.is_none())
            .map(|run| self.record_of(run))
            .collect()
    }

    /// A run's record so far, with the runs its `run` steps are waiting for inside those steps.
    fn record_of(&self, run: &Run) -> RunRecord {
        let mut record = run.record.clone();
        for token in run.tokens.values() {
            if let Doing::Called { run: child, .. } = &token.doing
                && let Some(child) = self.runs.get(child)
                && let Some(step) = token.step.and_then(|i| record.steps.get_mut(i))
            {
                step.called.push(self.record_of(child));
            }
        }
        record
    }

    /// The run a trigger started that `run` is part of: itself, or the caller of its caller…
    pub fn root_of(&self, run: &ContextId) -> ContextId {
        let mut at = run.clone();
        while let Some(parent) = self.runs.get(&at).and_then(|run| run.parent.as_ref()) {
            at = parent.run.clone();
        }
        at
    }

    /// The engine is going away. A run that is only waiting (a delay, a wait, a join) stays,
    /// for whoever drives the engine to keep with [`Engine::saved`] and hand back to
    /// [`Engine::resume`] at the next start. A run with a call under way ends here, `aborted`
    /// with `shutdown`: whether the call happened can't be known, and it mustn't be made twice.
    pub fn shutdown(&mut self, now: Timestamp) {
        let calling: Vec<(ContextId, Vec<u32>)> = self
            .runs
            .iter()
            .filter_map(|(id, run)| {
                let tokens: Vec<u32> = run
                    .tokens
                    .iter()
                    .filter(|(_, token)| !token.doing.can_resume())
                    .map(|(token_id, _)| *token_id)
                    .collect();
                (!tokens.is_empty()).then(|| (id.clone(), tokens))
            })
            .collect();
        // A run and the runs it called stop together: one of them calling ends them all.
        let mut roots = BTreeSet::new();
        for (run, tokens) in calling {
            for token in tokens {
                self.with_step(&run, token, |step| {
                    step.note = Some(resume::with_note(
                        step.note.as_deref(),
                        "Irori stopped while this step was in progress. It is not repeated.",
                    ));
                });
            }
            roots.insert(self.root_of(&run));
        }
        for root in roots {
            self.finish(
                &root,
                Some(Outcome::Aborted {
                    reason: AbortReason::Shutdown,
                }),
                now,
            );
        }
    }

    /// An entity changed somewhere in the home.
    pub fn state_changed(&mut self, old: Option<EntityState>, new: EntityState, now: Timestamp) {
        let entity = &new.entity_id.clone();
        Arc::make_mut(&mut self.states).insert(entity.clone(), new.clone());

        // Triggers watching it.
        let watching: Vec<(RuleId, NodeId, Trigger)> = self
            .flows
            .iter()
            .filter(|(_, loaded)| loaded.fires())
            .flat_map(|(id, loaded)| {
                loaded
                    .flow
                    .nodes
                    .iter()
                    .filter_map(move |(node, n)| match n {
                        Node::Trigger { trigger } if trigger_entity(trigger) == Some(entity) => {
                            Some((id.clone(), node.clone(), trigger.clone()))
                        }
                        _ => None,
                    })
            })
            .collect();
        for (flow, node, trigger) in watching {
            self.state_trigger(&flow, &node, &trigger, old.as_ref(), &new, now);
        }

        // Waits that read it last time they looked. A resumed run still settling looks at its
        // waits when it's done settling.
        let waiting: Vec<(ContextId, u32)> = self
            .runs
            .iter()
            .filter(|(_, run)| run.settle.is_none())
            .flat_map(|(run_id, run)| {
                run.tokens
                    .iter()
                    .filter_map(move |(token_id, token)| match &token.doing {
                        Doing::Wait { watch, .. } if watch.contains(entity) => {
                            Some((run_id.clone(), *token_id))
                        }
                        _ => None,
                    })
            })
            .collect();
        for (run, token) in waiting {
            self.check_wait(&run, token, now);
        }
        self.settle_heard(entity, now);
        self.drive(now);
    }

    /// How a call the engine asked for went.
    pub fn call_finished(&mut self, call_id: u64, result: Result<(), String>, now: Timestamp) {
        let found = self.runs.iter().find_map(|(run_id, run)| {
            run.tokens.iter().find_map(|(token_id, token)| {
                (token.doing == Doing::Call { call_id }).then(|| (run_id.clone(), *token_id))
            })
        });
        let Some((run_id, token_id)) = found else {
            return;
        };
        self.answer_call(&run_id, token_id, result, now);
        self.drive(now);
    }

    /// Time has passed: whatever was due by `now` happens, in order.
    pub fn advance(&mut self, now: Timestamp) {
        while let Some((at, _, _)) = self.timers.first() {
            if *at > now {
                break;
            }
            let Some((at, _, timer)) = self.timers.pop_first() else {
                break;
            };
            // A wait inside a run ended when it was due, however late this is looked at. A time
            // of day is different: it fires now, once, and its next moment is worked out from
            // now. Worked out from when it was due, a machine that slept through three days
            // would wake and fire every morning it missed, one after another.
            // A resumed run's step that is due later than a run may act is looked at now, so it
            // can tell it's overdue (the clock was set after the start, `resume.rs`).
            let at = match &timer {
                Timer::Clock { .. } => now,
                Timer::Token { run, .. } | Timer::Join { run, .. }
                    if self.resumed_and_late(run, at, now) =>
                {
                    now
                }
                _ => at,
            };
            self.timer(timer, at);
            self.drive(at);
        }
    }

    /// When something is next due, if anything is.
    pub fn next_deadline(&self) -> Option<Timestamp> {
        self.timers.first().map(|(at, _, _)| *at)
    }

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// The runs in progress, optionally of one flow: their records so far, and where each path
    /// is.
    pub fn active(&self, flow: Option<&RuleId>) -> Vec<ActiveRun> {
        self.runs
            .values()
            .filter(|run| run.parent.is_none())
            .filter(|run| flow.is_none_or(|flow| &run.record.flow_id == flow))
            .map(|run| ActiveRun {
                record: self.record_of(run),
                at: run
                    .tokens
                    .values()
                    .map(|token| {
                        let (doing, since, until, holding_since) = match &token.doing {
                            Doing::Ready => ("ready", None, None, None),
                            Doing::Delay { until } => ("delaying", None, Some(*until), None),
                            Doing::Wait {
                                since,
                                timeout,
                                holding_since,
                                ..
                            } => ("waiting", Some(*since), Some(*timeout), *holding_since),
                            Doing::Call { .. } => ("calling", None, None, None),
                            Doing::Called { .. } => ("running", None, None, None),
                            Doing::Joined => (
                                "joining",
                                None,
                                run.joins.get(&token.node).and_then(|join| join.deadline),
                                None,
                            ),
                        };
                        TokenAt {
                            node: token.node.clone(),
                            doing: doing.to_owned(),
                            since,
                            until,
                            holding_since,
                        }
                    })
                    .collect(),
            })
            .collect()
    }

    /// The triggers of `flow` holding a `for`: each one, and when it fires if it stays.
    pub fn holding(&self, flow: &RuleId) -> Vec<(NodeId, Timestamp)> {
        self.flows
            .get(flow)
            .map(|loaded| {
                loaded
                    .holds
                    .iter()
                    .map(|(node, until)| (node.clone(), *until))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// How many runs of `flow` are going.
    pub fn running(&self, flow: &RuleId) -> usize {
        self.runs
            .values()
            .filter(|run| run.parent.is_none() && &run.record.flow_id == flow)
            .count()
    }

    // --- Triggers --------------------------------------------------------------------------

    fn state_trigger(
        &mut self,
        flow: &RuleId,
        node: &NodeId,
        trigger: &Trigger,
        old: Option<&EntityState>,
        new: &EntityState,
        now: Timestamp,
    ) {
        let Trigger::State {
            entity,
            field,
            from,
            to,
            above,
            below,
            hold,
        } = trigger
        else {
            return;
        };
        let level = (above.is_some() || below.is_some()).then_some((*above, *below));
        let read = to_read(eval::Read::of_field(entity, field.as_ref(), &self.states));
        let old_value = old
            .and_then(|state| state.state.as_ref())
            .map(|state| eval::read_of(state, field.as_ref()))
            .unwrap_or(serde_json::Value::Null);
        // What the trigger watches, in a note: the entity, or one of its values by name.
        let watched = match field {
            Some(field) => format!("{entity}'s {field}"),
            None => entity.to_string(),
        };
        let new_value = read.value.clone();
        let was_available = old.is_some_and(|state| state.availability == Availability::Available);

        if new.availability == Availability::Unavailable || new.state.is_none() {
            let had_hold = self.cancel_hold(flow, node);
            if was_available || had_hold {
                let what = if new.availability == Availability::Unavailable {
                    "became unavailable"
                } else {
                    "has no known value"
                };
                self.near_miss(
                    flow,
                    node,
                    NearMissKind::Unavailable,
                    format!("{entity} {what}, so this trigger cannot fire until it is available"),
                    vec![read],
                    now,
                );
            }
            return;
        }
        // A value the entity has stopped saying (a blind that no longer knows its position)
        // is nothing to fire on, and nothing a hold can go on counting.
        if field.is_some() && new_value.is_null() {
            self.cancel_hold(flow, node);
            return;
        }
        // Something that happens rather than a value that lasts (a button's press): each one
        // counts, the same one twice included. The core says when it happened by moving
        // `last_changed`, and leaves it alone for what isn't one — the device coming back in
        // reach, or the protocol repeating its last press as it reconnects.
        let happening = entity.kind().counts_every_report();
        if happening && old.is_none_or(|old| old.last_changed == new.last_changed) {
            return;
        }
        // Back from unavailable with the value it had (a device reconnecting, or every entity
        // after Irori restarts, which brings them back unavailable with their last value): a
        // hold is about the value lasting, so it starts counting again, as it would from not
        // knowing. A trigger without a hold still doesn't fire: nothing changed.
        let back = !happening
            && hold.is_some()
            && old.is_some_and(|old| old.availability == Availability::Unavailable)
            && old_value == new_value
            && !self
                .flows
                .get(flow)
                .is_some_and(|loaded| loaded.holds.contains_key(node));
        let (old, old_value) = if back {
            (None, serde_json::Value::Null)
        } else {
            (old, old_value)
        };
        if !happening && old.is_some() && old_value == new_value {
            if was_available && to.as_ref().is_some_and(|to| any_matches(to, &new_value)) {
                self.near_miss(
                    flow,
                    node,
                    NearMissKind::SameValue,
                    format!(
                        "{watched} reported {} again without a change, so there was no change to \
                         {}",
                        words(&new_value),
                        words(&new_value)
                    ),
                    vec![read],
                    now,
                );
            }
            return;
        }
        let note = if happening {
            format!("{entity}: {}", words(&new_value))
        } else if back {
            format!("{watched} is available again: {}", words(&new_value))
        } else {
            format!(
                "{watched} went {} → {}",
                words(&old_value),
                words(&new_value)
            )
        };
        let (from_ok, to_ok) = match level {
            // A level: it has to come into the range from outside it (or from not knowing).
            // Moving about inside the range changes nothing, so a hold keeps going.
            Some(range) => {
                let inside = |value: &serde_json::Value| {
                    value.as_f64().is_some_and(|n| {
                        range.0.is_none_or(|above| n > above)
                            && range.1.is_none_or(|below| n < below)
                    })
                };
                if inside(&new_value) && inside(&old_value) && old.is_some() {
                    return;
                }
                (!inside(&old_value) || old.is_none(), inside(&new_value))
            }
            None => (
                from.as_ref()
                    .is_none_or(|from| any_matches(from, &old_value)),
                to.as_ref().is_none_or(|to| any_matches(to, &new_value)),
            ),
        };
        if from_ok && to_ok {
            match hold {
                Some(hold) => {
                    let until = plus(now, hold.millis());
                    if let Some(loaded) = self.flows.get_mut(flow) {
                        loaded.holds.insert(node.clone(), until);
                        if back {
                            loaded.back.insert(node.clone());
                        } else {
                            loaded.back.remove(node);
                        }
                    }
                    self.schedule(
                        until,
                        Timer::Hold {
                            flow: flow.clone(),
                            node: node.clone(),
                        },
                    );
                }
                None => {
                    self.fire_now(
                        flow,
                        Firing {
                            trigger: node.clone(),
                            cause: Some(new.context.id.clone()),
                            test: None,
                            by: None,
                            note,
                            reads: vec![read],
                            inputs: BTreeMap::new(),
                        },
                        now,
                    );
                }
            }
        } else if level.is_none()
            && to_ok
            && !from
                .as_ref()
                .is_some_and(|from| to.is_none() && any_matches(from, &new_value))
        {
            // It didn't come from where the trigger says, but it's still where the trigger
            // wants it (paused → idle, after playing → paused): a hold keeps going.
        } else if self.cancel_hold(flow, node) {
            let hold = hold
                .as_ref()
                .map(|hold| hold.as_str().to_owned())
                .unwrap_or_default();
            self.near_miss(
                flow,
                node,
                NearMissKind::HoldReset,
                format!("{note} before the {hold} it had to hold for was up"),
                vec![read],
                now,
            );
        }
    }

    fn cancel_hold(&mut self, flow: &RuleId, node: &NodeId) -> bool {
        self.flows.get_mut(flow).is_some_and(|loaded| {
            loaded.back.remove(node);
            loaded.holds.remove(node).is_some()
        })
    }

    fn near_miss(
        &mut self,
        flow: &RuleId,
        node: &NodeId,
        kind: NearMissKind,
        message: String,
        reads: Vec<Read>,
        now: Timestamp,
    ) {
        let version = self
            .flows
            .get(flow)
            .map(|loaded| loaded.version.clone())
            .unwrap_or_default();
        self.effects.push(Effect::NearMiss(NearMiss {
            at: now,
            flow_id: flow.clone(),
            version,
            node: node.clone(),
            kind,
            message,
            reads,
        }));
    }

    /// A trigger fired: the mode decides whether it becomes a run. Answers the run's id if one
    /// started now.
    fn fire_now(&mut self, flow: &RuleId, firing: Firing, now: Timestamp) -> Option<ContextId> {
        let loaded = self.flows.get(flow)?;
        let mode = loaded.flow.mode.clone();
        // Runs other flows called are theirs: a flow's mode is about its own triggers.
        let running: Vec<ContextId> = self
            .runs
            .iter()
            .filter(|(_, run)| run.parent.is_none() && &run.record.flow_id == flow)
            .map(|(id, _)| id.clone())
            .collect();
        let refuse = |why: &str| {
            format!(
                "{}, but {why}",
                if firing.note.is_empty() {
                    format!("{} fired", firing.trigger)
                } else {
                    firing.note.clone()
                }
            )
        };
        match mode {
            Mode::Named(NamedMode::Single) if !running.is_empty() => {
                let message = refuse("a run was already going and the mode is single");
                self.near_miss(
                    flow,
                    &firing.trigger,
                    NearMissKind::Dropped,
                    message,
                    firing.reads,
                    now,
                );
                None
            }
            Mode::Named(NamedMode::Restart) => {
                for run in running {
                    self.finish(&run, Some(Outcome::Superseded), now);
                }
                Some(self.start_run(flow, firing, now))
            }
            Mode::Limited(LimitedMode::Queued { max }) if !running.is_empty() => {
                let loaded = self.flows.get_mut(flow)?;
                if loaded.queue.len() < usize::from(max) {
                    loaded.queue.push_back(firing);
                } else {
                    let message = refuse(&format!("{max} runs were already waiting their turn"));
                    self.near_miss(
                        flow,
                        &firing.trigger,
                        NearMissKind::Dropped,
                        message,
                        firing.reads,
                        now,
                    );
                }
                None
            }
            Mode::Limited(LimitedMode::Parallel { max }) if running.len() >= usize::from(max) => {
                let message = refuse(&format!("{max} runs were already going at once"));
                self.near_miss(
                    flow,
                    &firing.trigger,
                    NearMissKind::Dropped,
                    message,
                    firing.reads,
                    now,
                );
                None
            }
            _ => Some(self.start_run(flow, firing, now)),
        }
    }

    fn start_run(&mut self, flow_id: &RuleId, firing: Firing, now: Timestamp) -> ContextId {
        let run_id = self.ids.run_id(now);
        let Some(loaded) = self.flows.get(flow_id) else {
            return run_id;
        };
        let flow = Arc::clone(&loaded.flow);
        // A callable flow fired by hand at its `called` trigger starts as a called run would.
        let called = matches!(
            flow.nodes.get(&firing.trigger),
            Some(Node::Trigger {
                trigger: Trigger::Called {}
            })
        );
        let mut vars = firing.inputs.clone();
        if called {
            vars.insert(ROUND.to_owned(), serde_json::Value::from(1));
        }
        let record = RunRecord {
            run_id: run_id.clone(),
            flow_id: flow_id.clone(),
            version: loaded.version.clone(),
            trigger: firing.trigger.clone(),
            cause: firing.cause,
            started_by: firing.by.clone(),
            test: firing.test,
            started_at: now,
            finished_at: None,
            outcome: None,
            ended_at: Vec::new(),
            steps: vec![trigger_step(
                &firing.trigger,
                firing.reads,
                firing.note,
                now,
            )],
            assumptions: Vec::new(),
            inputs: firing.inputs,
            round: None,
        };
        self.runs.insert(
            run_id.clone(),
            Run {
                flow,
                record,
                tokens: BTreeMap::new(),
                next_token: 1,
                vars,
                joins: BTreeMap::new(),
                error: None,
                stopped: None,
                settle: None,
                resumed: BTreeSet::new(),
                parent: None,
                depth: 0,
                tree_steps: 1,
            },
        );
        self.leave(&run_id, &firing.trigger, Port::Out);
        run_id
    }

    /// Starts round `round` of the flow a `run` step names, for the path `token_id` of `run_id`
    /// waiting there. Why not, if it can't run.
    fn start_round(
        &mut self,
        run_id: &ContextId,
        token_id: u32,
        round: u32,
        now: Timestamp,
    ) -> Result<(), String> {
        let run = self.runs.get(run_id).ok_or("the run is gone")?;
        let token = run.tokens.get(&token_id).ok_or("the path is gone")?;
        let Some(Node::Run {
            flow: target,
            inputs: given,
            repeat,
        }) = run.flow.nodes.get(&token.node).cloned()
        else {
            return Err("this is not a run step".into());
        };
        let repeats = repeat.is_some();
        let depth = run.depth + 1;
        let (cause, test, by) = (
            run.record.cause.clone(),
            run.record.test,
            run.record.started_by.clone(),
        );
        let caller = run.record.flow_id.clone();
        if depth > MAX_CALL_DEPTH {
            return Err(format!(
                "{MAX_CALL_DEPTH} flows are already running one inside another here, so \
                 `{target}` can't run inside them"
            ));
        }
        let loaded = self
            .flows
            .get(&target)
            .ok_or_else(|| format!("there is no flow `{target}`"))?;
        match &loaded.armed {
            Armed::Armed => {}
            Armed::Disabled => return Err(format!("`{target}` is turned off")),
            Armed::Unarmed { reason } => return Err(format!("`{target}` can't run: {reason}")),
        }
        let callable = loaded
            .flow
            .callable
            .clone()
            .ok_or_else(|| format!("`{target}` isn't callable"))?;
        let trigger = loaded
            .flow
            .called_trigger()
            .cloned()
            .ok_or_else(|| format!("`{target}` has no `called` trigger"))?;
        let (flow, version) = (Arc::clone(&loaded.flow), loaded.version.clone());
        let root = self.root_of(run_id);
        let spent = self.runs.get(&root).map_or(0, |run| run.tree_steps);
        if spent >= MAX_TREE_STEPS {
            return Err(too_many_steps());
        }

        // The inputs, worked out in the caller from the home as it is now; a repeat's round is
        // the one starting.
        let mut snapshot = self.snapshot(run_id, now);
        if repeats {
            snapshot
                .vars
                .insert(ROUND.to_owned(), serde_json::Value::from(round));
        }
        let mut read = Vec::new();
        let mut values = BTreeMap::new();
        let mut failed = None;
        for (name, given) in &given {
            let value = match given {
                Given::Fixed(value) => value.clone(),
                Given::Worked(worked) => {
                    let outcome = self.eval.value(worked.expr.as_str(), &snapshot);
                    read.extend(outcome.reads);
                    match outcome.result {
                        Ok(value) => value,
                        Err(error) => {
                            failed = Some(format!("could not work out {name}: {error}"));
                            break;
                        }
                    }
                }
            };
            values.insert(name.as_str().to_owned(), value);
        }
        self.with_step(run_id, token_id, |step| {
            for read in reads(read) {
                if !step.reads.contains(&read) {
                    step.reads.push(read);
                }
            }
        });
        if let Some(failed) = failed {
            return Err(failed);
        }
        let inputs = callable.fill(values)?;

        let child = self.ids.run_id(now);
        let mut vars = inputs.clone();
        vars.insert(ROUND.to_owned(), serde_json::Value::from(round));
        let note = if repeats {
            format!("run by {caller}, round {round}")
        } else {
            format!("run by {caller}")
        };
        let record = RunRecord {
            run_id: child.clone(),
            flow_id: target.clone(),
            version,
            trigger: trigger.clone(),
            cause,
            started_by: by,
            test,
            started_at: now,
            finished_at: None,
            outcome: None,
            ended_at: Vec::new(),
            steps: vec![trigger_step(&trigger, Vec::new(), note, now)],
            assumptions: Vec::new(),
            inputs: inputs.clone(),
            round: repeats.then_some(round),
        };
        self.runs.insert(
            child.clone(),
            Run {
                flow,
                record,
                tokens: BTreeMap::new(),
                next_token: 1,
                vars,
                joins: BTreeMap::new(),
                error: None,
                stopped: None,
                settle: None,
                resumed: BTreeSet::new(),
                parent: Some(Parent {
                    run: run_id.clone(),
                    token: token_id,
                }),
                depth,
                tree_steps: 0,
            },
        );
        if let Some(run) = self.runs.get_mut(&root) {
            run.tree_steps += 1;
        }
        if let Some(token) = self
            .runs
            .get_mut(run_id)
            .and_then(|run| run.tokens.get_mut(&token_id))
        {
            token.doing = Doing::Called {
                run: child.clone(),
                round,
            };
        }
        let given: Vec<String> = inputs
            .iter()
            .map(|(name, value)| format!("{name} {}", words(value)))
            .collect();
        let of = repeat
            .as_ref()
            .map(|repeat| match repeat {
                Repeat::Times { times } => format!(", round {round} of {times}"),
                Repeat::Until { at_most, .. } => format!(", round {round} of at most {at_most}"),
            })
            .unwrap_or_default();
        self.with_step(run_id, token_id, |step| {
            step.note = Some(if given.is_empty() {
                format!("running {target}{of}")
            } else {
                format!("running {target} ({}){of}", given.join(", "))
            });
        });
        self.leave(&child, &trigger, Port::Out);
        Ok(())
    }

    /// A run a `run` step started has ended. Its record goes into that step; with `answer`,
    /// the path waiting there goes on, by `out` or `error`. Without, the caller is ending too.
    fn called_ended(&mut self, parent: Parent, record: RunRecord, answer: bool, now: Timestamp) {
        let Parent { run, token } = parent;
        let Some((round, repeat)) = self.runs.get(&run).and_then(|r| {
            let t = r.tokens.get(&token)?;
            let Doing::Called { run: child, round } = &t.doing else {
                return None;
            };
            if *child != record.run_id {
                return None;
            }
            let repeat = match r.flow.nodes.get(&t.node) {
                Some(Node::Run { repeat, .. }) => repeat.clone(),
                _ => None,
            };
            Some((*round, repeat))
        }) else {
            return;
        };
        let flow = record.flow_id.clone();
        let result = match &record.outcome {
            Some(Outcome::Completed | Outcome::Stopped { .. }) => Ok(()),
            Some(Outcome::Error { node, message }) => {
                Err(format!("`{flow}` ended in an error at {node}: {message}"))
            }
            Some(Outcome::Superseded) => Err(format!("`{flow}` was started over")),
            Some(Outcome::Aborted { reason }) => {
                Err(format!("`{flow}` {}", aborted_words(*reason)))
            }
            None => Err(format!("`{flow}` did not finish")),
        };
        let ended = match &record.outcome {
            Some(Outcome::Stopped { node, .. }) => format!("{flow} stopped at {node}"),
            _ => format!("{flow} completed"),
        };
        self.with_step(&run, token, |step| step.called.push(record));
        if !answer {
            return;
        }
        let result = match (result, repeat) {
            (Err(error), Some(_)) => Err(format!("round {round}: {error}")),
            (Err(error), None) => Err(error),
            (Ok(()), None) => Ok(ended),
            (Ok(()), Some(repeat)) => match self.next_round(&run, token, round, &repeat, now) {
                Next::Started => return,
                Next::Done(words) => Ok(words),
                Next::Failed(error) => Err(error),
            },
        };
        let words = match &result {
            Ok(words) | Err(words) => words.clone(),
        };
        self.with_step(&run, token, |step| step.note = Some(words));
        self.leave_by(&run, token, result.map(drop), now);
    }

    /// A round of a repeating `run` step ended well: starts the next, or says why it's done or
    /// can't go on.
    fn next_round(
        &mut self,
        run: &ContextId,
        token: u32,
        round: u32,
        repeat: &Repeat,
        now: Timestamp,
    ) -> Next {
        match repeat {
            Repeat::Times { times } if round >= *times => {
                return Next::Done(format!(
                    "ran {times} {}",
                    if *times == 1 { "time" } else { "times" }
                ));
            }
            Repeat::Times { .. } => {}
            Repeat::Until { until, at_most } => {
                let mut snapshot = self.snapshot(run, now);
                snapshot
                    .vars
                    .insert(ROUND.to_owned(), serde_json::Value::from(round));
                let outcome = self.eval.condition(until, &snapshot);
                let what = self.marked(until, &snapshot);
                self.with_step(run, token, |step| {
                    for read in reads(outcome.reads) {
                        if !step.reads.contains(&read) {
                            step.reads.push(read);
                        }
                    }
                });
                match outcome.result {
                    Ok(true) => return Next::Done(format!("{what} held after round {round}")),
                    Err(error) => {
                        return Next::Failed(format!(
                            "could not check {what} after round {round}: {error}"
                        ));
                    }
                    Ok(false) if round >= *at_most => {
                        return Next::Failed(format!(
                            "{what} still did not hold after {at_most} {}",
                            if *at_most == 1 { "round" } else { "rounds" }
                        ));
                    }
                    Ok(false) => {}
                }
            }
        }
        match self.start_round(run, token, round + 1, now) {
            Ok(()) => Next::Started,
            Err(error) => Next::Failed(format!("round {}: {error}", round + 1)),
        }
    }

    // --- Running ---------------------------------------------------------------------------

    /// A token leaves `node` by `port`: one new token per wire, or the path ends there.
    fn leave(&mut self, run_id: &ContextId, node: &NodeId, port: Port) {
        let Some(run) = self.runs.get_mut(run_id) else {
            return;
        };
        let wires: Vec<Wire> = run.flow.wires_from(node, &port).cloned().collect();
        if wires.is_empty() {
            run.record.ended_at.push(Ending {
                node: node.clone(),
                port: Some(port),
            });
            return;
        }
        for wire in wires {
            let id = run.next_token;
            run.next_token += 1;
            run.tokens.insert(
                id,
                Token {
                    node: wire.to.clone(),
                    via: Some(wire),
                    step: None,
                    doing: Doing::Ready,
                },
            );
            self.ready.push_back((run_id.clone(), id));
        }
    }

    /// Runs every token that's ready, then ends the runs that have nothing left.
    fn drive(&mut self, now: Timestamp) {
        // The last run a tree was settling for may have ended (its flow turned off).
        self.release_settled(self.settling(), now);
        while let Some((run_id, token_id)) = self.ready.pop_front() {
            // A path sent on while its tree settles, by a called run that was ended, waits
            // with the rest of the tree: `release_tree` puts it back in the queue.
            if self.tree_settling(&run_id) {
                continue;
            }
            self.step(&run_id, token_id, now);
        }
        let idle: Vec<ContextId> = self
            .runs
            .iter()
            .filter(|(_, run)| run.idle())
            .map(|(id, _)| id.clone())
            .collect();
        for run_id in &idle {
            let run_id = run_id.clone();
            let parked = self
                .runs
                .get(&run_id)
                .is_some_and(|run| !run.tokens.is_empty());
            if parked {
                self.give_up_joins(&run_id, now);
                // Giving up may have been the end of it: a `timeout` with nothing wired.
                let emptied = self
                    .runs
                    .get(&run_id)
                    .is_some_and(|run| run.tokens.is_empty());
                if emptied && self.ready.is_empty() {
                    self.finish(&run_id, None, now);
                }
            } else {
                self.finish(&run_id, None, now);
            }
        }
        // A called run that ended may have sent its caller on, or ended its last path: a run
        // that wasn't idle a moment ago and is now is looked at again.
        let newly_idle = self
            .runs
            .iter()
            .any(|(id, run)| run.idle() && !idle.contains(id));
        if !self.ready.is_empty() || newly_idle {
            self.drive(now);
        }
    }

    fn snapshot(&self, run_id: &ContextId, now: Timestamp) -> Snapshot {
        Snapshot {
            states: Arc::clone(&self.states),
            vars: self
                .runs
                .get(run_id)
                .map(|run| run.vars.clone())
                .unwrap_or_default(),
            now,
        }
    }

    /// Opens a step for a token arriving at its node.
    fn open_step(&mut self, run_id: &ContextId, token_id: u32, now: Timestamp) -> Option<usize> {
        let run = self.runs.get_mut(run_id)?;
        let seq = u32::try_from(run.record.steps.len()).unwrap_or(u32::MAX);
        let token = run.tokens.get_mut(&token_id)?;
        run.record.steps.push(Step {
            seq,
            node: token.node.clone(),
            token: token_id,
            via: token.via.clone(),
            at: now,
            finished_at: None,
            port: None,
            reads: Vec::new(),
            note: None,
            call: None,
            called: Vec::new(),
        });
        let index = run.record.steps.len() - 1;
        token.step = Some(index);
        Some(index)
    }

    fn with_step(&mut self, run_id: &ContextId, token_id: u32, f: impl FnOnce(&mut Step)) {
        if let Some(run) = self.runs.get_mut(run_id)
            && let Some(index) = run.tokens.get(&token_id).and_then(|token| token.step)
            && let Some(step) = run.record.steps.get_mut(index)
        {
            f(step);
        }
    }

    /// The token's step is done and it leaves by `port`.
    fn pass(&mut self, run_id: &ContextId, token_id: u32, port: Port, now: Timestamp) {
        self.with_step(run_id, token_id, |step| {
            step.finished_at = Some(now);
            step.port = Some(port);
        });
        let Some(token) = self
            .runs
            .get_mut(run_id)
            .and_then(|run| run.tokens.remove(&token_id))
        else {
            return;
        };
        self.leave(run_id, &token.node, port);
    }

    /// A path that is cut off while it waits for a run it called: that run ends first, cut
    /// short, so its record goes into the step while the path is still there to take it.
    fn cut_called(&mut self, run_id: &ContextId, token_id: u32, now: Timestamp) {
        let child = self
            .runs
            .get(run_id)
            .and_then(|run| match &run.tokens.get(&token_id)?.doing {
                Doing::Called { run, .. } => Some(run.clone()),
                _ => None,
            });
        if let Some(child) = child {
            self.end_run(
                &child,
                Some(Outcome::Aborted {
                    reason: AbortReason::Cancelled,
                }),
                false,
                now,
            );
        }
    }

    /// The token's path ends inside its node.
    fn end_token(&mut self, run_id: &ContextId, token_id: u32, now: Timestamp) {
        self.cut_called(run_id, token_id, now);
        self.with_step(run_id, token_id, |step| step.finished_at = Some(now));
        if let Some(run) = self.runs.get_mut(run_id)
            && let Some(token) = run.tokens.remove(&token_id)
        {
            run.record.ended_at.push(Ending {
                node: token.node,
                port: None,
            });
        }
    }

    fn step(&mut self, run_id: &ContextId, token_id: u32, now: Timestamp) {
        let Some(run) = self.runs.get(run_id) else {
            return;
        };
        let Some(token) = run.tokens.get(&token_id) else {
            return;
        };
        if token.doing != Doing::Ready {
            return;
        }
        let Some(node) = run.flow.nodes.get(&token.node).cloned() else {
            self.end_token(run_id, token_id, now);
            return;
        };
        let node_id = token.node.clone();
        if run.record.steps.len() >= MAX_STEPS as usize {
            if let Some(run) = self.runs.get_mut(run_id) {
                run.error = Some((
                    node_id,
                    format!(
                        "the run took more than {MAX_STEPS} steps; paths multiply, or go round a circle, too many times"
                    ),
                ));
            }
            let tokens: Vec<u32> = self
                .runs
                .get(run_id)
                .map(|run| run.tokens.keys().copied().collect())
                .unwrap_or_default();
            for token in tokens {
                self.end_token(run_id, token, now);
            }
            return;
        }
        // Every step of a run and of the runs it called counts against one budget.
        let root = self.root_of(run_id);
        let spent = self.runs.get_mut(&root).map(|run| {
            run.tree_steps += 1;
            run.tree_steps
        });
        if spent.is_some_and(|spent| spent > MAX_TREE_STEPS) {
            if let Some(run) = self.runs.get_mut(run_id) {
                run.error = Some((node_id, too_many_steps()));
            }
            let tokens: Vec<u32> = self
                .runs
                .get(run_id)
                .map(|run| run.tokens.keys().copied().collect())
                .unwrap_or_default();
            for token in tokens {
                self.end_token(run_id, token, now);
            }
            return;
        }
        self.open_step(run_id, token_id, now);
        match node {
            Node::Run { .. } => {
                if let Err(error) = self.start_round(run_id, token_id, 1, now) {
                    self.with_step(run_id, token_id, |step| step.note = Some(error.clone()));
                    self.leave_by(run_id, token_id, Err(error), now);
                }
            }
            Node::Trigger { .. } => self.pass(run_id, token_id, Port::Out, now),
            Node::Gate { condition } => {
                let snapshot = self.snapshot(run_id, now);
                let outcome = self.eval.condition(&condition, &snapshot);
                let holds = outcome.result == Ok(true);
                let what = self.marked(&condition, &snapshot);
                let note = match &outcome.result {
                    Ok(holds) => format!("{what} → {}", yes_no(*holds)),
                    Err(error) => format!("{what} → no: {error}"),
                };
                self.with_step(run_id, token_id, |step| {
                    step.reads = reads(outcome.reads);
                    step.note = Some(note);
                });
                self.pass(
                    run_id,
                    token_id,
                    if holds { Port::Yes } else { Port::No },
                    now,
                );
            }
            Node::Switch { cases } => {
                let snapshot = self.snapshot(run_id, now);
                let mut all_reads = Vec::new();
                let mut chosen = Port::Else;
                let mut notes = Vec::new();
                for (i, case) in cases.iter().enumerate() {
                    let outcome = self.eval.condition(case, &snapshot);
                    let what = self.marked(case, &snapshot);
                    for read in outcome.reads {
                        if !all_reads
                            .iter()
                            .any(|r: &eval::Read| r.entity_id == read.entity_id)
                        {
                            all_reads.push(read);
                        }
                    }
                    match outcome.result {
                        Ok(true) => {
                            chosen = Port::Case(u8::try_from(i + 1).unwrap_or(u8::MAX));
                            notes.push(format!("case {}: {what} → yes", i + 1));
                            break;
                        }
                        Ok(false) => notes.push(format!("case {}: {what} → no", i + 1)),
                        Err(error) => notes.push(format!("case {}: {error}", i + 1)),
                    }
                }
                self.with_step(run_id, token_id, |step| {
                    step.reads = reads(all_reads);
                    step.note = Some(notes.join("; "));
                });
                self.pass(run_id, token_id, chosen, now);
            }
            Node::Call {
                service,
                entity,
                data,
            } => {
                let call_id = self.next_call;
                self.next_call += 1;
                let dry = self.dry;
                // Settings that are worked out are worked out now, from the home as it is.
                let mut read = Vec::new();
                let resolved = match &data {
                    None => Ok((None, Vec::new())),
                    Some(data) => {
                        let snapshot = self.snapshot(run_id, now);
                        let codes = &self.codes;
                        data.resolve_with(
                            service,
                            |expr| {
                                let outcome = self.eval.value(expr.as_str(), &snapshot);
                                read.extend(outcome.reads);
                                match outcome.result? {
                                    serde_json::Value::Number(n) => n.as_f64().ok_or_else(|| {
                                        format!("`{}` is not a number", expr.as_str())
                                    }),
                                    other => Err(format!(
                                        "`{}` gave {other}, not a number",
                                        expr.as_str()
                                    )),
                                }
                            },
                            |name| {
                                if dry {
                                    return Ok(irori_flow_types::STAND_IN_CODE.to_owned());
                                }
                                codes.get(name.as_str()).cloned().ok_or_else(|| {
                                    format!(
                                        "there's no code called {} in secrets.toml, under [automations.codes]",
                                        name.as_str()
                                    )
                                })
                            },
                        )
                        .map(|(data, notes)| (Some(data), notes))
                    }
                };
                // The call's settings as the flow gives them, before any is worked out or read.
                let asked = data;
                let (data, worked) = match resolved {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        self.with_step(run_id, token_id, |step| {
                            step.reads = reads(read);
                            step.note = Some(format!("could not evaluate the settings: {error}"));
                            step.call = Some(CallDetail {
                                service: service.to_string(),
                                entity_id: entity.clone(),
                                data: None,
                                result: None,
                                simulated: dry,
                            });
                        });
                        self.answer_call(run_id, token_id, Err(error), now);
                        return;
                    }
                };
                // A code from a secret is kept in the trace by its name, never as it is.
                let shown = match (&data, &asked) {
                    (Some(sent), Some(asked)) => Some(asked.shown(sent)),
                    (sent, _) => sent.clone(),
                };
                self.with_step(run_id, token_id, |step| {
                    step.reads = reads(read);
                    step.call = Some(CallDetail {
                        service: service.to_string(),
                        entity_id: entity.clone(),
                        data: shown
                            .as_ref()
                            .and_then(|data| serde_json::to_value(data).ok()),
                        result: None,
                        simulated: dry,
                    });
                    step.note = Some(if worked.is_empty() {
                        format!("{service} {entity}")
                    } else {
                        format!("{service} {entity} ({})", worked.join(", "))
                    });
                });
                if let Some(token) = self
                    .runs
                    .get_mut(run_id)
                    .and_then(|run| run.tokens.get_mut(&token_id))
                {
                    token.doing = Doing::Call { call_id };
                }
                if dry {
                    self.answer_call(run_id, token_id, Ok(()), now);
                } else {
                    let (run_name, parent_id) = self
                        .runs
                        .get(run_id)
                        .map(|run| (run.flow.name.to_string(), run.record.cause.clone()))
                        .unwrap_or_default();
                    self.effects.push(Effect::Call {
                        call_id,
                        run_id: run_id.clone(),
                        run_name,
                        parent_id,
                        entity,
                        service,
                        data,
                    });
                }
            }
            Node::Set { name, expr } => {
                let snapshot = self.snapshot(run_id, now);
                let outcome = self.eval.value(expr.as_str(), &snapshot);
                match outcome.result {
                    Ok(value) => {
                        let note = format!("{name} = {}", words(&value));
                        if let Some(run) = self.runs.get_mut(run_id) {
                            run.vars.insert(name.as_str().to_owned(), value);
                        }
                        self.with_step(run_id, token_id, |step| {
                            step.reads = reads(outcome.reads);
                            step.note = Some(note);
                        });
                        self.pass(run_id, token_id, Port::Out, now);
                    }
                    Err(error) => {
                        self.with_step(run_id, token_id, |step| {
                            step.reads = reads(outcome.reads);
                            step.note = Some(format!("could not evaluate {name}: {error}"));
                        });
                        if let Some(run) = self.runs.get_mut(run_id) {
                            run.error.get_or_insert((node_id, error));
                        }
                        self.end_token(run_id, token_id, now);
                    }
                }
            }
            Node::Delay { hold } => {
                let until = plus(now, hold.millis());
                if let Some(token) = self
                    .runs
                    .get_mut(run_id)
                    .and_then(|run| run.tokens.get_mut(&token_id))
                {
                    token.doing = Doing::Delay { until };
                }
                self.with_step(run_id, token_id, |step| {
                    step.note = Some(format!("waiting {}", hold.as_str()));
                });
                self.schedule(
                    until,
                    Timer::Token {
                        run: run_id.clone(),
                        token: token_id,
                    },
                );
            }
            Node::Wait { timeout, .. } => {
                let deadline = plus(now, timeout.millis());
                if let Some(token) = self
                    .runs
                    .get_mut(run_id)
                    .and_then(|run| run.tokens.get_mut(&token_id))
                {
                    token.doing = Doing::Wait {
                        since: now,
                        timeout: deadline,
                        holding_since: None,
                        watch: BTreeSet::new(),
                    };
                }
                self.schedule(
                    deadline,
                    Timer::Token {
                        run: run_id.clone(),
                        token: token_id,
                    },
                );
                self.check_wait(run_id, token_id, now);
            }
            Node::Join { mode, timeout } => self.arrive(
                run_id,
                token_id,
                &node_id,
                mode,
                timeout.map(|t| t.millis()),
                now,
            ),
            Node::Stop { reason } => {
                let reason = reason.map(|reason| reason.as_str().to_owned());
                self.with_step(run_id, token_id, |step| {
                    step.finished_at = Some(now);
                    step.note = Some(reason.clone().unwrap_or_else(|| "stop".into()));
                });
                if let Some(run) = self.runs.get_mut(run_id) {
                    run.stopped = Some((node_id.clone(), reason));
                    run.record.ended_at.push(Ending {
                        node: node_id,
                        port: None,
                    });
                }
                // The whole run ends: every other path with it.
                let others: Vec<u32> = self
                    .runs
                    .get(run_id)
                    .map(|run| run.tokens.keys().copied().collect())
                    .unwrap_or_default();
                for token in others {
                    if token != token_id {
                        self.cut_called(run_id, token, now);
                        self.with_step(run_id, token, |step| {
                            step.finished_at = Some(now);
                            step.note
                                .get_or_insert_with(|| "cut short by a stop".into());
                        });
                    }
                    if let Some(run) = self.runs.get_mut(run_id) {
                        run.tokens.remove(&token);
                    }
                }
            }
        }
    }

    /// A condition as a trace note. Several checks together are each marked with how they
    /// came out — "… is on ✗ and … is off ✓" — so a `no` says which one it was.
    fn marked(&mut self, condition: &Condition, snapshot: &Snapshot) -> String {
        let (children, joiner) = match condition {
            Condition::All { conditions } => (conditions, " and "),
            Condition::Any { conditions } => (conditions, " or "),
            _ => return describe(condition),
        };
        children
            .iter()
            .map(|child| {
                let mark = match self.eval.condition(child, snapshot).result {
                    Ok(true) => "✓".to_owned(),
                    Ok(false) => "✗".to_owned(),
                    Err(error) => format!("✗ ({error})"),
                };
                format!("{} {mark}", describe(child))
            })
            .collect::<Vec<_>>()
            .join(joiner)
    }

    fn answer_call(
        &mut self,
        run_id: &ContextId,
        token_id: u32,
        result: Result<(), String>,
        now: Timestamp,
    ) {
        self.with_step(run_id, token_id, |step| {
            if let Some(call) = &mut step.call {
                call.result = Some(result.clone());
            }
        });
        self.leave_by(run_id, token_id, result, now);
    }

    /// A call or a run step is done: `out`, or on a failure `error` if that's wired, else the
    /// path ends there and the run ends with the error.
    fn leave_by(
        &mut self,
        run_id: &ContextId,
        token_id: u32,
        result: Result<(), String>,
        now: Timestamp,
    ) {
        match result {
            Ok(()) => self.pass(run_id, token_id, Port::Out, now),
            Err(error) => {
                let Some(run) = self.runs.get(run_id) else {
                    return;
                };
                let Some(node) = run.tokens.get(&token_id).map(|token| token.node.clone()) else {
                    return;
                };
                if run.flow.wires_from(&node, &Port::Error).next().is_some() {
                    self.pass(run_id, token_id, Port::Error, now);
                } else {
                    self.with_step(run_id, token_id, |step| {
                        step.finished_at = Some(now);
                        step.port = Some(Port::Error);
                    });
                    if let Some(run) = self.runs.get_mut(run_id) {
                        run.tokens.remove(&token_id);
                        run.record.ended_at.push(Ending {
                            node: node.clone(),
                            port: Some(Port::Error),
                        });
                        run.error.get_or_insert((node, error));
                    }
                }
            }
        }
    }

    /// Looks at a waiting token's level again: matched (after its `for`), still waiting, or
    /// holding.
    fn check_wait(&mut self, run_id: &ContextId, token_id: u32, now: Timestamp) {
        let Some(run) = self.runs.get(run_id) else {
            return;
        };
        let Some(token) = run.tokens.get(&token_id) else {
            return;
        };
        let Some(Node::Wait { until, .. }) = run.flow.nodes.get(&token.node).cloned() else {
            return;
        };
        let Doing::Wait {
            since,
            timeout,
            holding_since,
            ..
        } = token.doing.clone()
        else {
            return;
        };
        let snapshot = self.snapshot(run_id, now);
        let outcome = self.eval.wait(&until, &snapshot);
        let mut watch: BTreeSet<EntityId> = outcome
            .reads
            .iter()
            .map(|read| read.entity_id.clone())
            .collect();
        if let WaitUntil::State { entity, .. } = &until {
            watch.insert(entity.clone());
        }
        let holds = outcome.result == Ok(true);
        let hold_ms = match &until {
            WaitUntil::State { hold, .. } | WaitUntil::Expr { hold, .. } => {
                hold.as_ref().map(|hold| hold.millis())
            }
        };
        let described = describe_wait(&until);
        let mark = self.resumed_mark(run_id, token_id);
        self.with_step(run_id, token_id, |step| {
            step.reads = reads(outcome.reads.clone());
        });
        match (holds, hold_ms) {
            (true, None) => {
                self.with_step(run_id, token_id, |step| {
                    step.note = Some(format!("{described} → matched{mark}"));
                });
                self.pass(run_id, token_id, Port::Matched, now);
            }
            (true, Some(ms)) => {
                let held_from = holding_since.unwrap_or(now);
                let done = plus(held_from, ms);
                if done <= now {
                    self.with_step(run_id, token_id, |step| {
                        step.note = Some(format!("{described} → matched{mark}"));
                    });
                    self.pass(run_id, token_id, Port::Matched, now);
                    return;
                }
                if let Some(token) = self
                    .runs
                    .get_mut(run_id)
                    .and_then(|run| run.tokens.get_mut(&token_id))
                {
                    token.doing = Doing::Wait {
                        since,
                        timeout,
                        holding_since: Some(held_from),
                        watch,
                    };
                }
                self.with_step(run_id, token_id, |step| {
                    step.note = Some(format!("{described}: holding{mark}"));
                });
                if holding_since.is_none() {
                    self.schedule(
                        done,
                        Timer::Token {
                            run: run_id.clone(),
                            token: token_id,
                        },
                    );
                }
            }
            (false, _) => {
                if let Some(token) = self
                    .runs
                    .get_mut(run_id)
                    .and_then(|run| run.tokens.get_mut(&token_id))
                {
                    token.doing = Doing::Wait {
                        since,
                        timeout,
                        holding_since: None,
                        watch,
                    };
                }
                let why = match &outcome.result {
                    Err(error) => format!(": {error}"),
                    _ => String::new(),
                };
                self.with_step(run_id, token_id, |step| {
                    step.note = Some(format!("{described}: waiting{why}{mark}"));
                });
            }
        }
    }

    fn arrive(
        &mut self,
        run_id: &ContextId,
        token_id: u32,
        node: &NodeId,
        mode: JoinMode,
        timeout_ms: Option<i64>,
        now: Timestamp,
    ) {
        let Some(run) = self.runs.get_mut(run_id) else {
            return;
        };
        let incoming: Vec<Wire> = run.flow.wires_into(node).cloned().collect();
        let via = run
            .tokens
            .get(&token_id)
            .and_then(|token| token.via.clone());
        let join = run.joins.entry(node.clone()).or_default();
        match mode {
            JoinMode::First => {
                if join.passed {
                    self.with_step(run_id, token_id, |step| {
                        step.note = Some("another branch reached this step first".into());
                    });
                    self.end_token(run_id, token_id, now);
                } else {
                    join.passed = true;
                    self.with_step(run_id, token_id, |step| {
                        step.note = Some("first here: goes on".into());
                    });
                    self.pass(run_id, token_id, Port::Out, now);
                }
            }
            JoinMode::All if join.passed => {
                // It already went on (everyone arrived, it timed out, or it gave up): a path
                // arriving now ends here, rather than sending the run on a second time.
                self.with_step(run_id, token_id, |step| {
                    step.note = Some("arrived after the join had already gone on".into());
                });
                self.end_token(run_id, token_id, now);
            }
            JoinMode::All
                if via
                    .as_ref()
                    .is_some_and(|via| join.arrived.contains_key(via)) =>
            {
                // A circle before the join sent a second path along the same wire. One is
                // enough, and only one can be parked for it.
                self.with_step(run_id, token_id, |step| {
                    step.note = Some("a path from the same step is already waiting here".into());
                });
                self.end_token(run_id, token_id, now);
            }
            JoinMode::All => {
                let first = join.arrived.is_empty();
                if let Some(via) = via {
                    join.arrived.insert(via, token_id);
                }
                let missing = incoming
                    .iter()
                    .filter(|wire| !join.arrived.contains_key(*wire))
                    .count();
                if first && let Some(ms) = timeout_ms {
                    let deadline = plus(now, ms);
                    join.deadline = Some(deadline);
                    self.schedule(
                        deadline,
                        Timer::Join {
                            run: run_id.clone(),
                            node: node.clone(),
                        },
                    );
                }
                if missing == 0 {
                    self.complete_join(
                        run_id,
                        token_id,
                        node,
                        Port::Out,
                        "every path is here".into(),
                        now,
                    );
                } else {
                    if let Some(token) = self
                        .runs
                        .get_mut(run_id)
                        .and_then(|run| run.tokens.get_mut(&token_id))
                    {
                        token.doing = Doing::Joined;
                    }
                    self.with_step(run_id, token_id, |step| {
                        step.note = Some(format!(
                            "waiting for {missing} more path{}",
                            if missing == 1 { "" } else { "s" }
                        ));
                    });
                }
            }
        }
    }

    /// A join lets one token through by `port`; the others parked there end.
    fn complete_join(
        &mut self,
        run_id: &ContextId,
        through: u32,
        node: &NodeId,
        port: Port,
        note: String,
        now: Timestamp,
    ) {
        let parked: Vec<u32> = self
            .runs
            .get_mut(run_id)
            .and_then(|run| run.joins.get_mut(node))
            .map(|join| {
                join.passed = true;
                join.deadline = None;
                join.arrived.values().copied().collect()
            })
            .unwrap_or_default();
        for token in parked {
            if token != through {
                self.with_step(run_id, token, |step| {
                    step.finished_at = Some(now);
                    step.note = Some("merged".into());
                });
                if let Some(run) = self.runs.get_mut(run_id) {
                    run.tokens.remove(&token);
                }
            }
        }
        if let Some(token) = self
            .runs
            .get_mut(run_id)
            .and_then(|run| run.tokens.get_mut(&through))
        {
            token.doing = Doing::Ready;
        }
        self.with_step(run_id, through, |step| step.note = Some(note));
        self.pass(run_id, through, port, now);
    }

    /// Every path left is parked at a join that will never complete: the paths it waits for
    /// ended elsewhere. Each gives up through its `timeout` now, saying which didn't come.
    fn give_up_joins(&mut self, run_id: &ContextId, now: Timestamp) {
        let Some(run) = self.runs.get(run_id) else {
            return;
        };
        let stuck: Vec<(NodeId, u32, Vec<String>)> = run
            .joins
            .iter()
            .filter(|(_, join)| !join.passed && !join.arrived.is_empty())
            .filter_map(|(node, join)| {
                let through = *join.arrived.values().next_back()?;
                let missing = run
                    .flow
                    .wires_into(node)
                    .filter(|wire| !join.arrived.contains_key(*wire))
                    .map(|wire| wire.from.node.to_string())
                    .collect();
                Some((node.clone(), through, missing))
            })
            .collect();
        for (node, through, missing) in stuck {
            let note = format!(
                "gave up: the path from {} ended before getting here",
                missing.join(", ")
            );
            self.complete_join(run_id, through, &node, Port::Timeout, note, now);
        }
    }

    fn schedule(&mut self, at: Timestamp, timer: Timer) {
        self.next_timer += 1;
        self.timers.insert((at, self.next_timer, timer));
    }

    fn timer(&mut self, timer: Timer, now: Timestamp) {
        match timer {
            Timer::Clock { flow, node } => {
                let Some(place) = self.eval.place().cloned() else {
                    return;
                };
                let trigger = self
                    .flows
                    .get(&flow)
                    .filter(|loaded| loaded.armed == Armed::Armed)
                    .and_then(|loaded| loaded.flow.nodes.get(&node))
                    .and_then(|node| match node {
                        Node::Trigger { trigger } => Some(trigger.clone()),
                        _ => None,
                    });
                let Some(trigger) = trigger else {
                    return;
                };
                // The next one first, so a run that goes wrong can't stop the clock.
                if let Some(at) = next_moment(&place, &trigger, now) {
                    self.schedule(
                        at,
                        Timer::Clock {
                            flow: flow.clone(),
                            node: node.clone(),
                        },
                    );
                }
                self.fire_now(
                    &flow,
                    Firing {
                        trigger: node,
                        cause: None,
                        test: None,
                        by: None,
                        note: clock_note(&place, &trigger, now),
                        reads: Vec::new(),
                        inputs: BTreeMap::new(),
                    },
                    now,
                );
            }
            Timer::Hold { flow, node } => {
                let due = self
                    .flows
                    .get(&flow)
                    .and_then(|loaded| loaded.holds.get(&node))
                    .is_some_and(|until| *until <= now);
                if !due {
                    return;
                }
                let back = self
                    .flows
                    .get(&flow)
                    .is_some_and(|loaded| loaded.back.contains(&node));
                self.cancel_hold(&flow, &node);
                let Some(Node::Trigger {
                    trigger: Trigger::State { entity, hold, .. },
                }) = self
                    .flows
                    .get(&flow)
                    .and_then(|loaded| loaded.flow.nodes.get(&node))
                    .cloned()
                else {
                    return;
                };
                let read = to_read(eval::Read::of(&entity, &self.states));
                let hold = hold
                    .map(|hold| hold.as_str().to_owned())
                    .unwrap_or_default();
                let cause = self
                    .states
                    .get(&entity)
                    .map(|state| state.context.id.clone());
                // Option B (issue #93): the value didn't change, only came back after a
                // restart, and the run it started before is still going.
                if back && self.has_resumed_run(&flow) {
                    self.near_miss(
                        &flow,
                        &node,
                        NearMissKind::Dropped,
                        format!(
                            "{entity} held {} for {hold}, but only because it came back after \
                             a restart. A resumed run of this flow is in progress, so no new \
                             run was started.",
                            words(&read.value)
                        ),
                        vec![read],
                        now,
                    );
                    return;
                }
                self.fire_now(
                    &flow,
                    Firing {
                        trigger: node,
                        cause,
                        test: None,
                        by: None,
                        note: format!("{entity} held {} for {hold}", words(&read.value)),
                        reads: vec![read],
                        inputs: BTreeMap::new(),
                    },
                    now,
                );
            }
            Timer::Token { run, token } => {
                let doing = self
                    .runs
                    .get(&run)
                    .and_then(|r| r.tokens.get(&token))
                    .map(|t| t.doing.clone());
                match doing {
                    Some(Doing::Delay { until }) if until <= now => {
                        if !self.overdue_at(&run, Some(token), until, "the delay ended", now) {
                            self.pass(&run, token, Port::Out, now);
                        }
                    }
                    Some(Doing::Wait { timeout, .. }) if timeout <= now => {
                        if self.overdue_at(&run, Some(token), timeout, "the wait timed out", now) {
                            return;
                        }
                        let Some(node) = self
                            .runs
                            .get(&run)
                            .and_then(|r| r.tokens.get(&token))
                            .map(|t| t.node.clone())
                        else {
                            return;
                        };
                        let timeout_text =
                            match self.runs.get(&run).and_then(|r| r.flow.nodes.get(&node)) {
                                Some(Node::Wait { timeout, .. }) => timeout.as_str().to_owned(),
                                _ => String::new(),
                            };
                        let mark = self.resumed_mark(&run, token);
                        self.with_step(&run, token, |step| {
                            step.note = Some(format!("gave up waiting after {timeout_text}{mark}"));
                        });
                        self.pass(&run, token, Port::Timeout, now);
                    }
                    Some(Doing::Wait { .. }) => self.check_wait(&run, token, now),
                    _ => {}
                }
            }
            Timer::Settle { run } => self.settle_over(&run, now),
            Timer::Join { run, node } => {
                let pending = self
                    .runs
                    .get(&run)
                    .and_then(|r| r.joins.get(&node))
                    .filter(|join| !join.passed && join.deadline.is_some_and(|d| d <= now))
                    .and_then(|join| {
                        Some((join.arrived.values().next_back().copied()?, join.deadline?))
                    });
                if let Some((through, deadline)) = pending
                    && !self.overdue_at(&run, Some(through), deadline, "the join timed out", now)
                {
                    self.complete_join(
                        &run,
                        through,
                        &node,
                        Port::Timeout,
                        "timed out waiting for the other paths".into(),
                        now,
                    );
                }
            }
        }
    }

    /// Ends a run: its outcome is `outcome` if given, else what its paths came to.
    fn finish(&mut self, run_id: &ContextId, outcome: Option<Outcome>, now: Timestamp) {
        self.end_run(run_id, outcome, true, now);
    }

    /// As [`Engine::finish`]. A run another flow called answers its caller only with `answer`:
    /// not when the caller is ending too.
    fn end_run(
        &mut self,
        run_id: &ContextId,
        outcome: Option<Outcome>,
        answer: bool,
        now: Timestamp,
    ) {
        // The runs it called end with it, cut short, and their records go into its steps.
        let called: Vec<ContextId> = self
            .runs
            .iter()
            .filter(|(_, run)| run.parent.as_ref().is_some_and(|p| &p.run == run_id))
            .map(|(id, _)| id.clone())
            .collect();
        let with_it = match &outcome {
            Some(Outcome::Superseded) => Outcome::Superseded,
            Some(Outcome::Aborted { reason }) => Outcome::Aborted { reason: *reason },
            _ => Outcome::Aborted {
                reason: AbortReason::Cancelled,
            },
        };
        for child in called {
            self.end_run(&child, Some(with_it.clone()), false, now);
        }
        let Some(mut run) = self.runs.remove(run_id) else {
            return;
        };
        let cut_short = outcome.is_some();
        let outcome = outcome.unwrap_or_else(|| match (&run.stopped, &run.error) {
            (Some((node, reason)), _) => Outcome::Stopped {
                node: node.clone(),
                reason: reason.clone(),
            },
            (None, Some((node, message))) => Outcome::Error {
                node: node.clone(),
                message: message.clone(),
            },
            (None, None) => Outcome::Completed,
        });
        if cut_short {
            for step in &mut run.record.steps {
                if step.finished_at.is_none() {
                    step.finished_at = Some(now);
                    step.note = Some(match &step.note {
                        Some(note) => format!("{note} (cut short)"),
                        None => "cut short".into(),
                    });
                }
            }
        }
        run.record.finished_at = Some(now);
        run.record.outcome = Some(outcome);
        self.ready.retain(|(id, _)| id != run_id);
        if let Some(parent) = run.parent.take() {
            self.called_ended(parent, run.record, answer, now);
            return;
        }
        let flow = run.record.flow_id.clone();
        let outcome_now = run.record.outcome.clone();
        self.effects.push(Effect::Finished(Box::new(run.record)));
        // A queued firing gets its turn — a cancelled run included — unless the flow itself was
        // turned off, changed or removed, or the engine is stopping (`abort_flow` has cleared
        // the queue for those).
        let flow_going = matches!(
            outcome_now,
            Some(Outcome::Aborted { reason })
                if reason != AbortReason::Cancelled
        );
        if !flow_going
            && let Some(next) = self
                .flows
                .get_mut(&flow)
                .and_then(|loaded| loaded.queue.pop_front())
        {
            self.start_run(&flow, next, now);
        }
    }

    fn abort_flow(&mut self, flow: &RuleId, reason: AbortReason, now: Timestamp) {
        self.abort_flow_sparing(flow, reason, false, now);
    }

    /// As [`Engine::abort_flow`]; with `spare`, a resumed run waiting for the flow to arm stays.
    fn abort_flow_sparing(
        &mut self,
        flow: &RuleId,
        reason: AbortReason,
        spare: bool,
        now: Timestamp,
    ) {
        let runs: Vec<ContextId> = self
            .runs
            .iter()
            .filter(|(_, run)| &run.record.flow_id == flow)
            .filter(|(_, run)| !(spare && run.settle.as_ref().is_some_and(resume::Settle::unarmed)))
            .map(|(id, _)| id.clone())
            .collect();
        for run in runs {
            self.finish(&run, Some(Outcome::Aborted { reason }), now);
        }
        if let Some(loaded) = self.flows.get_mut(flow) {
            loaded.queue.clear();
            loaded.holds.clear();
            loaded.back.clear();
        }
    }
}

/// Whether `value` is one of `wanted`.
fn any_matches(wanted: &Values, value: &serde_json::Value) -> bool {
    wanted.iter().any(|want| eval::matches(want, value))
}

fn trigger_entity(trigger: &Trigger) -> Option<&EntityId> {
    match trigger {
        Trigger::State { entity, .. } => Some(entity),
        _ => None,
    }
}

fn reads(reads: Vec<eval::Read>) -> Vec<Read> {
    reads.into_iter().map(to_read).collect()
}

/// The evaluator's read as the trace keeps it (the trace's type compiles without CEL, so the two
/// crates can't share one).
fn to_read(read: eval::Read) -> Read {
    Read {
        entity_id: read.entity_id,
        availability: read.availability,
        field: read.field,
        value: read.value,
    }
}

/// A trigger's step: the first of a run.
fn trigger_step(node: &NodeId, reads: Vec<Read>, note: String, now: Timestamp) -> Step {
    Step {
        seq: 0,
        node: node.clone(),
        token: 0,
        via: None,
        at: now,
        finished_at: Some(now),
        port: Some(Port::Out),
        reads,
        note: Some(note),
        call: None,
        called: Vec::new(),
    }
}

fn too_many_steps() -> String {
    format!(
        "this run and the flows it ran took more than {MAX_TREE_STEPS} steps together; flows \
         that run flows, or repeat, multiply too much"
    )
}

/// Why a called run ended early, after its flow's name: "was turned off while it ran".
fn aborted_words(reason: AbortReason) -> &'static str {
    match reason {
        AbortReason::Disabled => "was turned off while it ran",
        AbortReason::Changed => "was changed while it ran",
        AbortReason::Removed => "was deleted while it ran",
        AbortReason::Cancelled => "was cancelled",
        AbortReason::Shutdown => "was stopped as Irori stopped",
        AbortReason::Interrupted => "was interrupted",
        AbortReason::Overdue => "was overdue",
    }
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// A value the way a person says it: on, off, 42, "rinse", unknown.
/// When a time or sun trigger next fires after `after`. `None` for every other trigger, for
/// the sun without a location, and for a moment that never comes.
pub fn next_moment(place: &Place, trigger: &Trigger, after: Timestamp) -> Option<Timestamp> {
    match trigger {
        Trigger::Time {
            at: Some(at),
            weekday,
            ..
        } => clock::next_time(place, at, weekday.as_deref(), after),
        Trigger::Time {
            cron: Some(cron), ..
        } => clock::next_cron(place, &CronSpec::parse(cron.as_str()).ok()?, after),
        Trigger::Sun { event, offset } => clock::next_sun(
            place,
            *event,
            offset
                .as_ref()
                .map_or(0, irori_rules::CompactDuration::millis),
            after,
        ),
        _ => None,
    }
}

/// Why a time or sun trigger fired, as a person would say it: "it's 07:00 on Monday",
/// "30m before sunset (18:42)".
fn clock_note(place: &Place, trigger: &Trigger, now: Timestamp) -> String {
    const DAYS: [&str; 7] = [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ];
    let wall = clock::wall(place, now);
    match trigger {
        Trigger::Sun { event, offset } => {
            let event = clock::sun_word(*event);
            match offset
                .as_ref()
                .map(|offset| (offset.millis(), offset.as_str()))
            {
                Some((ms, text)) if ms < 0 => {
                    format!("{} before {event} ({wall})", text.trim_start_matches('-'))
                }
                Some((ms, text)) if ms > 0 => {
                    format!("{} after {event} ({wall})", text.trim_start_matches('+'))
                }
                _ => format!("{event} ({wall})"),
            }
        }
        _ => {
            let day = usize::try_from(place.civil(now).date().weekday().to_monday_zero_offset())
                .unwrap_or(0);
            format!("it is {wall} on {}", DAYS[day % 7])
        }
    }
}

pub fn words(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Bool(true) => "on".into(),
        serde_json::Value::Bool(false) => "off".into(),
        serde_json::Value::Null => "unknown".into(),
        serde_json::Value::String(text) => format!("\"{text}\""),
        // 180, not 180.0: a brightness or a position is a whole number to the person reading.
        serde_json::Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), |n| n.to_string()),
        other => other.to_string(),
    }
}

fn typed(value: &TypedValue) -> String {
    match value {
        TypedValue::Bool(true) => "on".into(),
        TypedValue::Bool(false) => "off".into(),
        TypedValue::Number(n) => n.to_string(),
        TypedValue::Text(text) => format!("\"{text}\""),
        TypedValue::Null => "unknown".into(),
    }
}

/// A condition in a few words, for a step's note.
pub fn describe(condition: &Condition) -> String {
    match condition {
        Condition::State {
            entity,
            field,
            is,
            availability,
        } => match (is, availability) {
            (Some(is), _) => match field {
                Some(field) => format!("{entity}'s {field} is {}", typed(is)),
                None => format!("{entity} is {}", typed(is)),
            },
            (None, Some(availability)) => format!("{entity} is {availability:?}").to_lowercase(),
            (None, None) => entity.to_string(),
        },
        Condition::Expr { expr } => expr.as_str().to_owned(),
        Condition::Time {
            after,
            before,
            weekday,
        } => {
            let hours = match (after, before) {
                (Some(after), Some(before)) => {
                    format!("between {} and {}", after.as_str(), before.as_str())
                }
                (Some(after), None) => format!("after {}", after.as_str()),
                (None, Some(before)) => format!("before {}", before.as_str()),
                (None, None) => "any time".to_owned(),
            };
            match weekday {
                Some(days) => {
                    let days: Vec<String> = days
                        .iter()
                        .map(|day| format!("{day:?}").to_lowercase())
                        .collect();
                    format!("{hours} on {}", days.join(", "))
                }
                None => hours,
            }
        }
        Condition::Sun {
            after,
            before,
            offset,
            after_offset,
            before_offset,
        } => {
            // "sunset -30m": the event, and how far its end of the window is moved.
            let end = |event: &irori_rules::SunEvent,
                       own: &Option<irori_rules::CompactDuration>| {
                match own.as_ref().or(offset.as_ref()) {
                    Some(moved) => format!("{} {}", clock::sun_word(*event), moved.as_str()),
                    None => clock::sun_word(*event).to_owned(),
                }
            };
            match (after, before) {
                (Some(after), Some(before)) => format!(
                    "between {} and {}",
                    end(after, after_offset),
                    end(before, before_offset)
                ),
                (Some(after), None) => format!("after {}", end(after, after_offset)),
                (None, Some(before)) => format!("before {}", end(before, before_offset)),
                (None, None) => "any time".to_owned(),
            }
        }
        Condition::All { conditions } => conditions
            .iter()
            .map(describe)
            .collect::<Vec<_>>()
            .join(" and "),
        Condition::Any { conditions } => conditions
            .iter()
            .map(describe)
            .collect::<Vec<_>>()
            .join(" or "),
        Condition::Not { condition } => format!("not ({})", describe(condition)),
    }
}

fn describe_wait(until: &WaitUntil) -> String {
    match until {
        WaitUntil::State {
            entity,
            field,
            is,
            hold,
            ..
        } => {
            let entity = match field {
                Some(field) => format!("{entity}'s {field}"),
                None => entity.to_string(),
            };
            let is = is.as_ref().map(typed).unwrap_or_else(|| "available".into());
            match hold {
                Some(hold) => format!("{entity} is {is} for {}", hold.as_str()),
                None => format!("{entity} is {is}"),
            }
        }
        WaitUntil::Expr { expr, hold } => match hold {
            Some(hold) => format!("{} for {}", expr.as_str(), hold.as_str()),
            None => expr.as_str().to_owned(),
        },
    }
}
