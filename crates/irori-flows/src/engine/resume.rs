//! Runs that carry on across a restart (`docs/specs/flows.md` §6.1, issue #93).
//!
//! A run in progress is plain data: where each path is, until when, and its record so far.
//! Whoever drives the engine keeps [`Engine::saved`] whenever [`Engine::progress`] moves, and
//! hands it back to [`Engine::resume`] at the next start: after an update, a restart, or the
//! supervisor bringing a crashed engine back. Deadlines are wall-clock times, so a delay of two
//! hours still ends two hours after it began, however long Irori was stopped in between.
//!
//! The rules, in the order they're looked at:
//!
//! 1. The flow is the one the run started from: still there, still on, the same version, and
//!    armed. Otherwise the run isn't resumed, and its record says which it was.
//! 2. No path was in the middle of a call. Whether it happened can't be known, and a step that
//!    ran is never run again, so the run isn't resumed.
//! 3. Nothing it waits for fell due more than [`LATE_AT_MOST`] before it came back. A run that
//!    would act that late is `aborted` as `overdue`, saying what was due and when.
//!
//! A run a `run` step started is kept beside the run that called it, and the two go on or end
//! together: if any run of the tree can't go on, none does, and each record says why.
//!
//! 4. The rest are resumed. A `for` on a wait counts again from now: whether it held while
//!    Irori was stopped can't be known. What fell due while Irori was stopped waits for the
//!    entities the flow uses to come back, at most [`SETTLE_AT_MOST`]: Irori brings the home
//!    back unavailable, and the extensions come back one by one. Then a wait looks at the home
//!    once more before its timeout counts, and what was due goes on.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;

use irori_flow_types::trace::{AbortReason, Outcome, RunRecord};
use irori_flow_types::{Condition, Flow, Node, NodeId, Repeat, Trigger, WaitUntil, Wire};
use irori_rules::clock;
use irori_types::RuleId;
use irori_types::{Availability, ContextId, EntityId, Timestamp};
use serde::{Deserialize, Serialize};

use super::{Armed, Doing, Engine, JoinState, Parent, Run, Timer, Token, millis, plus};

/// How late a resumed run may still act: one hour after what it waited for fell due. Longer
/// than an update or a reboot, so "heater on, wait 2 h, heater off" still turns it off; short
/// enough that a run doesn't wake hours later, after a long power cut, and do something nobody
/// expects any more.
pub const LATE_AT_MOST: jiff::SignedDuration = jiff::SignedDuration::from_hours(1);

/// How long a resumed run waits, at most, for the entities its flow uses to come back before
/// what fell due while Irori was stopped goes on.
pub const SETTLE_AT_MOST: jiff::SignedDuration = jiff::SignedDuration::from_mins(2);

/// A run in progress as it's kept between starts. Its record, flattened, so a file kept before
/// runs could be resumed (a list of records) still reads: those runs come back without
/// `resume`, and are recorded as `interrupted`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedRun {
    #[serde(flatten)]
    pub record: RunRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resume: Option<Progress>,
}

impl SavedRun {
    /// A run kept with its record only: it can't be resumed.
    pub fn record_only(record: RunRecord) -> Self {
        Self {
            record,
            resume: None,
        }
    }

    /// Whether it carries what it needs to go on.
    pub fn resumable(&self) -> bool {
        self.resume.is_some()
    }

    /// Whether a path of it is waiting at a delay, a wait or a join: what a restart would
    /// resume. A path waiting for a run it called isn't: that run is kept beside it.
    pub fn waiting(&self) -> bool {
        self.resume
            .as_ref()
            .is_some_and(|p| p.tokens.iter().any(|t| t.doing.waits()))
    }

    /// For a run a `run` step started: the run that called it.
    pub fn parent(&self) -> Option<&ContextId> {
        self.resume
            .as_ref()
            .and_then(|p| p.parent.as_ref())
            .map(|parent| &parent.run)
    }

    /// The runs its paths wait for, each with the step it's waiting at.
    fn calls(&self) -> Vec<(ContextId, Option<usize>)> {
        self.resume
            .iter()
            .flat_map(|p| &p.tokens)
            .filter_map(|t| match &t.doing {
                Doing::Called { run, .. } => Some((run.clone(), t.step)),
                _ => None,
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Progress {
    tokens: Vec<SavedToken>,
    next_token: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    vars: BTreeMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    joins: Vec<SavedJoin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<(NodeId, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stopped: Option<(NodeId, Option<String>)>,
    /// The paths that were taken back after a restart before.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    resumed: BTreeSet<u32>,
    /// For a run a `run` step started: whose it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<Parent>,
    #[serde(default, skip_serializing_if = "is_zero")]
    depth: usize,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    tree_steps: u32,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// A kept run's caller, and the runs it called with the step each was called from.
type Links = (Option<ContextId>, Vec<(ContextId, Option<usize>)>);

/// A kept run that can go on, ready to be taken back (rule 4).
struct Judged {
    run: Run,
    timers: Vec<(Timestamp, Timer)>,
    unavailable: BTreeSet<EntityId>,
    unarmed: bool,
}

/// A kept run that can't go on: why, and on which step.
struct Refused {
    record: RunRecord,
    reason: AbortReason,
    step: Option<usize>,
    why: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedToken {
    id: u32,
    node: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    via: Option<Wire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    step: Option<usize>,
    #[serde(flatten)]
    doing: Doing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedJoin {
    node: NodeId,
    /// The wires tokens came in on, and the token parked for each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    arrived: Vec<(Wire, u32)>,
    #[serde(default)]
    passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deadline: Option<Timestamp>,
}

/// A resumed run waiting for the home to come back (rule 4).
#[derive(Debug)]
pub(super) struct Settle {
    /// Entities its flow uses that aren't available yet.
    unavailable: BTreeSet<EntityId>,
    /// Its flow is the same version but can't arm yet (an owner's access or the registry not
    /// read yet): it waits for the flow to arm, as for an entity to come back.
    unarmed: bool,
    /// What fell due, or falls due, before it's done settling.
    timers: Vec<(Timestamp, Timer)>,
}

impl Settle {
    /// Whether it waits for its flow to arm.
    pub(super) fn unarmed(&self) -> bool {
        self.unarmed
    }

    fn done(&self) -> bool {
        self.unavailable.is_empty() && !self.unarmed
    }
}

impl Doing {
    /// Whether a path doing this can carry on after a restart: only one that is waiting, for
    /// time, the home, other paths or a run it called.
    pub(super) fn can_resume(&self) -> bool {
        self.waits() || matches!(self, Doing::Called { .. })
    }

    /// Whether it waits at a delay, a wait or a join.
    pub(super) fn waits(&self) -> bool {
        matches!(
            self,
            Doing::Delay { .. } | Doing::Wait { .. } | Doing::Joined
        )
    }
}

/// What a resumed path's step says, after whatever else it says.
const RESUMED: &str = "resumed after a restart";

/// `note`, with `more` after it.
pub(super) fn with_note(note: Option<&str>, more: &str) -> String {
    match note {
        Some(note) if !note.is_empty() => format!("{note} · {more}"),
        _ => more.to_owned(),
    }
}

/// A length of time as a person says it: "45s", "12m", "2h 10m".
fn span(d: jiff::SignedDuration) -> String {
    let secs = d.as_secs().max(0);
    match (secs / 3600, (secs % 3600) / 60) {
        (0, 0) => format!("{secs}s"),
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// Every entity a flow names: what it watches, checks, waits for and calls. Values worked
/// out from an expression aren't followed.
fn entities_of(flow: &Flow) -> BTreeSet<EntityId> {
    fn condition(c: &Condition, out: &mut BTreeSet<EntityId>) {
        match c {
            Condition::State { entity, .. } => {
                out.insert(entity.clone());
            }
            Condition::All { conditions } | Condition::Any { conditions } => {
                for c in conditions {
                    condition(c, out);
                }
            }
            Condition::Not { condition: c } => condition(c, out),
            Condition::Expr { .. } | Condition::Time { .. } | Condition::Sun { .. } => {}
        }
    }
    let mut out = BTreeSet::new();
    for node in flow.nodes.values() {
        match node {
            Node::Trigger {
                trigger: Trigger::State { entity, .. },
            }
            | Node::Call { entity, .. }
            | Node::Wait {
                until: WaitUntil::State { entity, .. },
                ..
            } => {
                out.insert(entity.clone());
            }
            Node::Gate { condition: c }
            | Node::Run {
                repeat: Some(Repeat::Until { until: c, .. }),
                ..
            } => condition(c, &mut out),
            Node::Switch { cases } => {
                for c in cases {
                    condition(c, &mut out);
                }
            }
            _ => {}
        }
    }
    out
}

impl Engine {
    /// " · resumed after a restart" for a path that was, to go after its step's note.
    pub(super) fn resumed_mark(&self, run: &ContextId, token: u32) -> String {
        if self
            .runs
            .get(run)
            .is_some_and(|run| run.resumed.contains(&token))
        {
            format!(" · {RESUMED}")
        } else {
            String::new()
        }
    }

    /// The runs in progress, as [`Engine::resume`] takes them back.
    pub fn saved(&self) -> Vec<SavedRun> {
        self.runs
            .values()
            .map(|run| SavedRun {
                record: run.record.clone(),
                resume: Some(Progress {
                    tokens: run
                        .tokens
                        .iter()
                        .map(|(id, token)| SavedToken {
                            id: *id,
                            node: token.node.clone(),
                            via: token.via.clone(),
                            step: token.step,
                            doing: token.doing.clone(),
                        })
                        .collect(),
                    next_token: run.next_token,
                    vars: run.vars.clone(),
                    joins: run
                        .joins
                        .iter()
                        .map(|(node, join)| SavedJoin {
                            node: node.clone(),
                            arrived: join
                                .arrived
                                .iter()
                                .map(|(wire, token)| (wire.clone(), *token))
                                .collect(),
                            passed: join.passed,
                            deadline: join.deadline,
                        })
                        .collect(),
                    error: run.error.clone(),
                    stopped: run.stopped.clone(),
                    resumed: run.resumed.clone(),
                    parent: run.parent.clone(),
                    depth: run.depth,
                    tree_steps: run.tree_steps,
                }),
            })
            .collect()
    }

    /// Moves whenever a run starts, ends, takes a step, or a path starts or stops waiting, and
    /// not when a wait only reads the home again: keep [`Engine::saved`] when it does.
    pub fn progress(&self) -> u64 {
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        for (id, run) in &self.runs {
            id.hash(&mut hash);
            run.record.steps.len().hash(&mut hash);
            run.record.ended_at.len().hash(&mut hash);
            for (token_id, token) in &run.tokens {
                token_id.hash(&mut hash);
                token.node.hash(&mut hash);
                match &token.doing {
                    Doing::Ready => 0u8.hash(&mut hash),
                    Doing::Delay { until } => {
                        1u8.hash(&mut hash);
                        millis(*until).hash(&mut hash);
                    }
                    Doing::Wait { timeout, .. } => {
                        2u8.hash(&mut hash);
                        millis(*timeout).hash(&mut hash);
                    }
                    Doing::Call { call_id } => {
                        3u8.hash(&mut hash);
                        call_id.hash(&mut hash);
                    }
                    Doing::Joined => 4u8.hash(&mut hash),
                    Doing::Called { run, round } => {
                        5u8.hash(&mut hash);
                        run.hash(&mut hash);
                        round.hash(&mut hash);
                    }
                }
            }
            for (node, join) in &run.joins {
                node.hash(&mut hash);
                join.passed.hash(&mut hash);
                join.arrived.len().hash(&mut hash);
                join.deadline.map(millis).hash(&mut hash);
            }
            run.vars.len().hash(&mut hash);
        }
        hash.finish()
    }

    /// Takes back the runs kept at the last stop (the module's rules). Call it after
    /// [`Engine::set_flows`], so the flows are there to check against, and before
    /// [`Engine::start`], so a `single` flow's `startup` trigger sees a run that's going on.
    pub fn resume(&mut self, saved: Vec<SavedRun>, now: Timestamp) {
        // Runs another flow called, by their caller: each goes on or ends with it.
        let mut called: BTreeMap<ContextId, Vec<SavedRun>> = BTreeMap::new();
        let mut roots = Vec::new();
        for kept in saved {
            if self.runs.contains_key(&kept.record.run_id) {
                continue;
            }
            match kept.parent().cloned() {
                Some(parent) => called.entry(parent).or_default().push(kept),
                None => roots.push(kept),
            }
        }
        for root in roots {
            self.resume_tree(root, &mut called, now);
        }
        // A called run whose caller wasn't kept has nowhere to go: its caller ended before the
        // file was last written, and so did it.
        // What fell due while Irori was stopped, of the runs that are done settling.
        self.advance(now);
        self.drive(now);
    }

    /// Takes back `root` and the runs it called, all of them, or none.
    fn resume_tree(
        &mut self,
        root: SavedRun,
        called: &mut BTreeMap<ContextId, Vec<SavedRun>>,
        now: Timestamp,
    ) {
        // Callers before the runs they called.
        let mut tree = vec![root];
        let mut i = 0;
        while i < tree.len() {
            if let Some(mut more) = called.remove(&tree[i].record.run_id) {
                tree.append(&mut more);
            }
            i += 1;
        }
        let links: Vec<Links> = tree
            .iter()
            .map(|kept| (kept.parent().cloned(), kept.calls()))
            .collect();
        let kept: BTreeSet<ContextId> =
            tree.iter().map(|kept| kept.record.run_id.clone()).collect();
        let mut judged: Vec<Result<Judged, Box<Refused>>> =
            tree.into_iter().map(|kept| self.judge(kept, now)).collect();
        // A path waiting for a run that wasn't kept would wait for ever: nothing can end it.
        for (i, (_, calls)) in links.iter().enumerate() {
            let Some((_, step)) = calls.iter().find(|(run, _)| !kept.contains(run)) else {
                continue;
            };
            if let Ok(Judged { run, .. }) = &judged[i] {
                judged[i] = Err(Box::new(Refused {
                    record: run.record.clone(),
                    reason: AbortReason::Interrupted,
                    step: *step,
                    why: "Not resumed: the run this step was waiting for wasn't kept, so \
                          nothing could tell it when that run ended."
                        .into(),
                }));
            }
        }
        let refusal = judged.iter().find_map(|judged| match judged {
            Err(refused) => Some((refused.reason, refused.record.flow_id.clone())),
            Ok(_) => None,
        });
        let Some((reason, flow)) = refusal else {
            let mut root = None;
            for judged in judged.into_iter().flatten() {
                let id = self.take_back(judged);
                root.get_or_insert(id);
            }
            // The tree settles as one: no run of it goes on before every run of it may.
            if let Some(root) = root {
                if self.tree_settled(&root) {
                    self.release_tree(&root, now);
                } else {
                    let until = plus(
                        now,
                        SETTLE_AT_MOST.as_millis().try_into().unwrap_or(i64::MAX),
                    );
                    self.schedule(until, Timer::Settle { run: root });
                }
            }
            return;
        };
        // Not resumed, as a whole: each record ends, the called ones inside their callers' steps.
        let mut records: Vec<RunRecord> = judged
            .into_iter()
            .map(|judged| match judged {
                Err(refused) => {
                    let Refused {
                        record,
                        reason,
                        step,
                        why,
                    } = *refused;
                    ended(record, reason, step, &why, now)
                }
                Ok(Judged { run, .. }) => {
                    let why = format!(
                        "Not resumed: the run of {flow} that this run is part of could not go on."
                    );
                    ended(run.record, reason, None, &why, now)
                }
            })
            .collect();
        for i in (1..records.len()).rev() {
            let Some(parent) = links[i].0.as_ref() else {
                continue;
            };
            let Some(at) = records[..i]
                .iter()
                .position(|record| &record.run_id == parent)
            else {
                continue;
            };
            let child = records.remove(i);
            let step = links[at]
                .1
                .iter()
                .find(|(run, _)| *run == child.run_id)
                .and_then(|(_, step)| *step);
            if let Some(step) = step.and_then(|step| records[at].steps.get_mut(step)) {
                step.called.push(child);
            }
        }
        for record in records {
            self.effects.push(super::Effect::Finished(Box::new(record)));
        }
    }

    /// Whether a kept run can go on (rules 1 to 3), and if so, the run to take back.
    fn judge(&self, kept: SavedRun, now: Timestamp) -> Result<Judged, Box<Refused>> {
        let SavedRun { record, resume } = kept;
        let refuse = |record: RunRecord, reason, step, why: String| {
            Box::new(Refused {
                record,
                reason,
                step,
                why,
            })
        };
        let Some(progress) = resume else {
            return Err(refuse(
                record,
                AbortReason::Interrupted,
                None,
                "Irori stopped while this run was in progress.".into(),
            ));
        };
        let loaded = self.flows.get(&record.flow_id);
        let refused = match loaded.map(|loaded| (&loaded.armed, &loaded.version)) {
            None => Some((
                AbortReason::Removed,
                "the flow was deleted while Irori was stopped".to_owned(),
            )),
            Some((Armed::Disabled, _)) => Some((
                AbortReason::Disabled,
                "the flow was disabled while Irori was stopped".to_owned(),
            )),
            Some((_, version)) if *version != record.version => Some((
                AbortReason::Changed,
                "the flow was edited while Irori was stopped".to_owned(),
            )),
            // Not final: it may arm in a moment. The run waits for it in settle.
            Some((Armed::Unarmed { .. } | Armed::Armed, _)) => None,
        };
        let unarmed = loaded.is_some_and(|loaded| loaded.armed != Armed::Armed);
        if let Some((reason, why)) = refused {
            return Err(refuse(record, reason, None, format!("Not resumed: {why}.")));
        }
        let Some(flow) = loaded.map(|loaded| Arc::clone(&loaded.flow)) else {
            return Err(refuse(
                record,
                AbortReason::Removed,
                None,
                "Not resumed: the flow was deleted while Irori was stopped.".into(),
            ));
        };
        // Rule 2: a call under way, or anything else that isn't waiting.
        if let Some(token) = progress.tokens.iter().find(|t| !t.doing.can_resume()) {
            return Err(refuse(
                record,
                AbortReason::Interrupted,
                token.step,
                "Not resumed: Irori stopped while this step was in progress. Steps are not \
                 repeated."
                    .into(),
            ));
        }
        // Rule 3: what fell due, the earliest first.
        let mut due: Vec<(Timestamp, Option<usize>, String)> = Vec::new();
        for token in &progress.tokens {
            match &token.doing {
                Doing::Delay { until } => {
                    due.push((*until, token.step, "the delay ended".into()));
                }
                Doing::Wait { timeout, .. } => {
                    due.push((*timeout, token.step, "the wait timed out".into()));
                }
                _ => {}
            }
        }
        for join in &progress.joins {
            if let (false, Some(deadline)) = (join.passed, join.deadline) {
                let step = join
                    .arrived
                    .last()
                    .and_then(|(_, id)| progress.tokens.iter().find(|t| t.id == *id))
                    .and_then(|t| t.step);
                due.push((deadline, step, "the join timed out".into()));
            }
        }
        due.sort_by_key(|(at, _, _)| *at);
        let late_by = |at: Timestamp| now.as_jiff().duration_since(at.as_jiff());
        if let Some((at, step, what)) = due.first().filter(|(at, _, _)| late_by(*at) > LATE_AT_MOST)
        {
            let when = self.when(*at);
            let note = format!(
                "Not resumed: {what} {when}, while Irori was stopped, {} before it \
                 restarted. The limit for a late run is {}.",
                span(late_by(*at)),
                span(LATE_AT_MOST)
            );
            return Err(refuse(record, AbortReason::Overdue, *step, note));
        }

        // Rule 4: it can go on.
        let mut run = Run {
            flow: Arc::clone(&flow),
            record,
            tokens: BTreeMap::new(),
            next_token: progress.next_token,
            vars: progress.vars,
            joins: progress
                .joins
                .into_iter()
                .map(|join| {
                    (
                        join.node,
                        JoinState {
                            arrived: join.arrived.into_iter().collect(),
                            passed: join.passed,
                            deadline: join.deadline,
                        },
                    )
                })
                .collect(),
            error: progress.error,
            stopped: progress.stopped,
            settle: None,
            resumed: progress.resumed,
            parent: progress.parent,
            depth: progress.depth,
            tree_steps: progress.tree_steps,
        };
        let mut timers: Vec<(Timestamp, Timer)> = Vec::new();
        for token in progress.tokens {
            let doing = match token.doing {
                // Whether it held while Irori was stopped can't be known: it counts again.
                Doing::Wait {
                    since,
                    timeout,
                    watch,
                    ..
                } => Doing::Wait {
                    since,
                    timeout,
                    holding_since: None,
                    watch,
                },
                doing => doing,
            };
            match &doing {
                Doing::Delay { until } => timers.push((
                    *until,
                    Timer::Token {
                        run: run.record.run_id.clone(),
                        token: token.id,
                    },
                )),
                Doing::Wait { timeout, .. } => timers.push((
                    *timeout,
                    Timer::Token {
                        run: run.record.run_id.clone(),
                        token: token.id,
                    },
                )),
                _ => {}
            }
            run.tokens.insert(
                token.id,
                Token {
                    node: token.node,
                    via: token.via,
                    step: token.step,
                    doing,
                },
            );
        }
        for (node, join) in &run.joins {
            if let (false, Some(deadline)) = (join.passed, join.deadline) {
                timers.push((
                    deadline,
                    Timer::Join {
                        run: run.record.run_id.clone(),
                        node: node.clone(),
                    },
                ));
            }
        }
        let unavailable: BTreeSet<EntityId> = entities_of(&flow)
            .into_iter()
            .filter(|entity| {
                self.states
                    .get(entity)
                    .is_none_or(|state| state.availability != Availability::Available)
            })
            .collect();
        Ok(Judged {
            run,
            timers,
            unavailable,
            unarmed,
        })
    }

    /// Puts a kept run back: each path's step says it was resumed, and it settles (rule 4) with
    /// the rest of its tree. Answers its id.
    fn take_back(&mut self, judged: Judged) -> ContextId {
        let Judged {
            mut run,
            timers,
            unavailable,
            unarmed,
        } = judged;
        let ids: Vec<(u32, Option<usize>)> = run
            .tokens
            .iter()
            .map(|(id, token)| (*id, token.step))
            .collect();
        for (id, step) in ids {
            if run.resumed.insert(id)
                && let Some(step) = step.and_then(|i| run.record.steps.get_mut(i))
            {
                step.note = Some(with_note(step.note.as_deref(), RESUMED));
            }
        }
        let run_id = run.record.run_id.clone();
        run.settle = Some(Settle {
            unavailable,
            unarmed,
            timers,
        });
        self.runs.insert(run_id.clone(), run);
        run_id
    }

    /// The runs of the tree whose root is `root`: it and the runs it called, near or far.
    fn tree(&self, root: &ContextId) -> Vec<ContextId> {
        self.runs
            .keys()
            .filter(|id| self.root_of(id) == *root)
            .cloned()
            .collect()
    }

    /// Whether every run of `root`'s tree is done settling.
    fn tree_settled(&self, root: &ContextId) -> bool {
        self.tree(root).iter().all(|id| {
            self.runs
                .get(id)
                .and_then(|run| run.settle.as_ref())
                .is_none_or(Settle::done)
        })
    }

    /// Every run of `root`'s tree is done settling: each goes on, the settling of all of them
    /// ended first, so none goes on while another of its tree still settles.
    fn release_tree(&mut self, root: &ContextId, now: Timestamp) {
        let settles: Vec<(ContextId, Settle)> = self
            .tree(root)
            .into_iter()
            .filter_map(|id| {
                let settle = self.runs.get_mut(&id)?.settle.take()?;
                Some((id, settle))
            })
            .collect();
        for (run_id, settle) in settles {
            self.release(&run_id, settle, now);
        }
        // Paths sent on meanwhile were held back (`drive`).
        for id in self.tree(root) {
            if let Some(run) = self.runs.get(&id) {
                self.ready.extend(
                    run.tokens
                        .iter()
                        .filter(|(_, token)| token.doing == Doing::Ready)
                        .map(|(token, _)| (id.clone(), *token)),
                );
            }
        }
    }

    /// The runs still settling.
    pub(super) fn settling(&self) -> Vec<ContextId> {
        self.runs
            .iter()
            .filter(|(_, run)| run.settle.is_some())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Whether any run of the tree `run` is part of is still settling: none of it goes on.
    pub(super) fn tree_settling(&self, run: &ContextId) -> bool {
        let settling = self.settling();
        if settling.is_empty() {
            return false;
        }
        let root = self.root_of(run);
        settling.iter().any(|id| self.root_of(id) == root)
    }

    /// A resumed run is done settling: what it waits for counts again, and what fell due goes
    /// on now.
    fn release(&mut self, run_id: &ContextId, settle: Settle, now: Timestamp) {
        for (at, timer) in settle.timers {
            // Late is now, not when it was due: the trace says when it really went on.
            self.schedule(if at < now { now } else { at }, timer);
        }
        let waiting: Vec<u32> = self
            .runs
            .get(run_id)
            .map(|run| {
                run.tokens
                    .iter()
                    .filter(|(_, token)| matches!(token.doing, Doing::Wait { .. }))
                    .map(|(id, _)| *id)
                    .collect()
            })
            .unwrap_or_default();
        // A wait looks at the home once more before a timeout that fell due counts.
        for token in waiting {
            self.check_wait(run_id, token, now);
        }
    }

    /// Releases the trees of `done`, runs that have just finished settling, whose every run
    /// has too.
    pub(super) fn release_settled(&mut self, done: Vec<ContextId>, now: Timestamp) {
        let roots: BTreeSet<ContextId> = done.iter().map(|id| self.root_of(id)).collect();
        let mut released = false;
        for root in roots {
            if self.tree_settled(&root) {
                self.release_tree(&root, now);
                released = true;
            }
        }
        if released {
            self.advance(now);
        }
    }

    /// `entity` was heard from: a resumed run waiting for it may be done settling.
    pub(super) fn settle_heard(&mut self, entity: &EntityId, now: Timestamp) {
        if !self
            .states
            .get(entity)
            .is_some_and(|state| state.availability == Availability::Available)
        {
            return;
        }
        let done: Vec<ContextId> = self
            .runs
            .iter_mut()
            .filter_map(|(id, run)| {
                let settle = run.settle.as_mut()?;
                settle.unavailable.remove(entity);
                settle.done().then(|| id.clone())
            })
            .collect();
        self.release_settled(done, now);
    }

    /// `flow` has just armed: a resumed run waiting for it may be done settling.
    pub(super) fn flow_armed(&mut self, flow: &RuleId, now: Timestamp) {
        let done: Vec<ContextId> = self
            .runs
            .iter_mut()
            .filter(|(_, run)| &run.record.flow_id == flow)
            .filter_map(|(id, run)| {
                let settle = run.settle.as_mut()?;
                settle.unarmed = false;
                settle.done().then(|| id.clone())
            })
            .collect();
        self.release_settled(done, now);
    }

    /// A resumed run has settled as long as it may. One whose flow still can't arm ends here;
    /// any other goes on without the entities that aren't back.
    /// The tree settles as one, so if any run of it still can't arm, the whole tree ends.
    pub(super) fn settle_over(&mut self, run_id: &ContextId, now: Timestamp) {
        let root = self.root_of(run_id);
        let unarmed: Vec<ContextId> = self
            .tree(&root)
            .into_iter()
            .filter(|id| {
                self.runs
                    .get(id)
                    .and_then(|run| run.settle.as_ref())
                    .is_some_and(Settle::unarmed)
            })
            .collect();
        if unarmed.is_empty() {
            self.release_tree(&root, now);
            return;
        }
        for id in &unarmed {
            let Some(run) = self.runs.get(id) else {
                continue;
            };
            let reason = match self.flows.get(&run.record.flow_id).map(|l| &l.armed) {
                Some(Armed::Unarmed { reason }) => reason.clone(),
                _ => "it is not armed".to_owned(),
            };
            let why = format!(
                "Not resumed: the flow could not run within {} of the restart ({reason}).",
                span(SETTLE_AT_MOST)
            );
            let tokens: Vec<u32> = run.tokens.keys().copied().collect();
            for token in tokens {
                self.with_step(id, token, |step| {
                    step.note = Some(with_note(step.note.as_deref(), &why));
                    step.finished_at.get_or_insert(now);
                });
            }
        }
        self.finish(
            &root,
            Some(Outcome::Aborted {
                reason: AbortReason::Interrupted,
            }),
            now,
        );
    }

    /// Whether a resumed run of `flow` is in progress: a firing that only the restart caused
    /// doesn't start another (option B, `docs/specs/flows.md` §6.1).
    pub(super) fn has_resumed_run(&self, flow: &RuleId) -> bool {
        self.runs.values().any(|run| {
            run.parent.is_none() && &run.record.flow_id == flow && !run.resumed.is_empty()
        })
    }

    /// A step of a resumed run falls due at `now` for what was due `at`. If that's later than
    /// [`LATE_AT_MOST`] (the clock was set after the start, or it settled too long), the run
    /// ends `overdue` here. Checked again here, not only at the start, because a board with no
    /// battery clock can start with the wrong time.
    pub(super) fn overdue_at(
        &mut self,
        run_id: &ContextId,
        token: Option<u32>,
        at: Timestamp,
        what: &str,
        now: Timestamp,
    ) -> bool {
        let late = now.as_jiff().duration_since(at.as_jiff());
        let resumed = self
            .runs
            .get(run_id)
            .is_some_and(|run| !run.resumed.is_empty());
        if !resumed || late <= LATE_AT_MOST {
            return false;
        }
        let why = format!(
            "Overdue: {what} {}, {} before it could be handled. The limit for a late run is {}.",
            self.when(at),
            span(late),
            span(LATE_AT_MOST)
        );
        if let Some(token) = token {
            self.with_step(run_id, token, |step| {
                step.note = Some(with_note(step.note.as_deref(), &why));
                step.finished_at.get_or_insert(now);
            });
        }
        self.finish(
            run_id,
            Some(Outcome::Aborted {
                reason: AbortReason::Overdue,
            }),
            now,
        );
        true
    }

    /// Whether `run` was resumed and something due `at` is later than it may act at `now`.
    pub(super) fn resumed_and_late(&self, run: &ContextId, at: Timestamp, now: Timestamp) -> bool {
        self.runs
            .get(run)
            .is_some_and(|run| !run.resumed.is_empty())
            && now.as_jiff().duration_since(at.as_jiff()) > LATE_AT_MOST
    }

    /// A moment in a trace note: the time at home, if the place is known.
    fn when(&self, at: Timestamp) -> String {
        match self.eval.place() {
            Some(place) => format!("at {}", clock::wall(place, at)),
            None => format!("at {at}"),
        }
    }
}

/// A kept run that doesn't go on: its record ends here, saying why on `step` (or the last open
/// one).
fn ended(
    mut record: RunRecord,
    reason: AbortReason,
    step: Option<usize>,
    why: &str,
    now: Timestamp,
) -> RunRecord {
    let step = step
        .filter(|i| *i < record.steps.len())
        .or_else(|| record.steps.iter().rposition(|s| s.finished_at.is_none()))
        .unwrap_or(record.steps.len().saturating_sub(1));
    for (i, s) in record.steps.iter_mut().enumerate() {
        if i == step {
            s.note = Some(with_note(s.note.as_deref(), why));
            s.finished_at.get_or_insert(now);
        } else if s.finished_at.is_none() {
            s.finished_at = Some(now);
            s.note = Some(with_note(s.note.as_deref(), "cut short"));
        }
    }
    record.finished_at = Some(now);
    record.outcome = Some(Outcome::Aborted { reason });
    record
}
