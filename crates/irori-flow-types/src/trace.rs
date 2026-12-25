//! What a run leaves behind (`docs/specs/flows.md` §6): its record, step by step, and the
//! near-misses of firings that didn't become runs.

use std::collections::BTreeMap;

use irori_types::{Availability, ContextId, EntityId, ObjectId, RuleId, Timestamp, UserId};
use serde::{Deserialize, Serialize};

use crate::{NodeId, Port, Wire};

/// One entity as a step read it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Read {
    pub entity_id: EntityId,
    /// Absent when there was no such entity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability: Option<Availability>,
    /// Which of its values was read, when not the main one: `position`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<ObjectId>,
    /// Its value, `null` if unknown.
    #[serde(default)]
    pub value: serde_json::Value,
}

/// How a run was started by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestKind {
    /// For real, from the saved flow.
    Live,
    /// Calls recorded, not sent; time fast-forwarded; nothing changes meanwhile.
    Dry,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// Every path ran to its end.
    Completed,
    /// A path ended at a failure nothing was wired to.
    Error { node: NodeId, message: String },
    /// A `stop` node ended it.
    Stopped {
        node: NodeId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// A new firing started over (`restart`).
    Superseded,
    /// Cut short from outside.
    Aborted { reason: AbortReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbortReason {
    Disabled,
    Changed,
    Removed,
    Cancelled,
    Shutdown,
    /// Irori or the extension stopped without the chance to say so (a crash, a kill, the power
    /// going), or the run couldn't go on when Irori came back: found still in progress at the
    /// next start (issue #93). Its record says why.
    Interrupted,
    /// What the run waited for fell due while Irori was stopped, longer ago than a resumed run
    /// may still act (`docs/specs/flows.md` §6.1).
    Overdue,
}

/// Where a path ended: the node, and the port it left by (none for a `stop`, or a path that
/// ended inside a node).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ending {
    pub node: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<Port>,
}

/// One node running for one token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub seq: u32,
    pub node: NodeId,
    /// Which path of the run: paths fork into new tokens.
    pub token: u32,
    /// The wire it came in on; absent for the trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Wire>,
    pub at: Timestamp,
    /// Absent while it's still going (a wait, a call).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    /// The port it left by; absent while going, or when the path ended here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<Port>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<Read>,
    /// What the node did, in words: "num('sensor.lux') < 30 → false (lux 42)".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// For a call: what was asked and what it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<CallDetail>,
    /// For a `run` step: the runs of the flow it called, one per round, as far as each got.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub called: Vec<RunRecord>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallDetail {
    pub service: String,
    pub entity_id: EntityId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    /// `None` while waiting for the answer; `Some(Ok)`, or the error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Result<(), String>>,
    /// Recorded instead of sent (a dry run or a backtest).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub simulated: bool,
}

/// A whole run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: ContextId,
    pub flow_id: RuleId,
    pub version: String,
    pub trigger: NodeId,
    /// The context of the change that fired it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<ContextId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<TestKind>,
    /// Who started it by hand (a test or a dry run), when a regular user did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<UserId>,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    /// Absent while it's going.
    #[serde(default, skip_serializing_if = "Option::is_none", flatten)]
    pub outcome: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ended_at: Vec<Ending>,
    #[serde(default)]
    pub steps: Vec<Step>,
    /// Said when a dry run had to assume something, e.g. that nothing changed during a wait.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// For a run of a callable flow: the inputs it was given, defaults filled in.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, serde_json::Value>,
    /// For a run started by a `run` step that repeats: which round it is, from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u32>,
}

impl RunRecord {
    /// Every record in it: itself, then the runs its steps called, depth first.
    pub fn nested(&self) -> Vec<&RunRecord> {
        let mut out = vec![self];
        for step in &self.steps {
            for called in &step.called {
                out.extend(called.nested());
            }
        }
        out
    }
}

/// Why a firing didn't become a run, or a trigger couldn't fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NearMissKind {
    /// The mode refused it.
    Dropped,
    /// A `for` was counting and the value changed back.
    HoldReset,
    /// A watched entity became unavailable or unknown.
    Unavailable,
    /// Reported again with the value it already had.
    SameValue,
    /// Irori fell behind and the engine wasn't sent some of the home's events, so the flow's
    /// triggers may have missed a change. One per flow each time (issue #97).
    Missed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NearMiss {
    pub at: Timestamp,
    pub flow_id: RuleId,
    pub version: String,
    pub node: NodeId,
    pub kind: NearMissKind,
    /// In words: "motion went on, but a run was already going and the mode is single".
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<Read>,
}
