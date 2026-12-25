//! The flow engine's documents (`docs/specs/flows.md` §2): a flow is nodes joined by wires, drawn
//! freely on a canvas.
//!
//! Layer 1 (JSON Schema) and layer 2 (these types' own rules) live here; the graph and the home
//! are layer 3, in `irori-flows`. No CEL: the extension's page compiles this to wasm.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use irori_types::{Description, EntityId, InvariantError, Name, ObjectId, RuleId, UserId};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Reading a cron into what it stands for: plain Rust, so a page can check one as it's typed.
pub use irori_rules::cron;
pub use irori_rules::{
    AvailabilityWanted, CallData, CompactDuration, Condition, ExprString, LimitedMode, Mode,
    NamedMode, NumberField, RuleService, StopReason, SunEvent, Trigger, TypedValue, Values,
    WaitUntil, Weekday,
};

/// Most nodes in a flow.
pub const MAX_NODES: usize = 128;
/// Most wires in a flow.
pub const MAX_WIRES: usize = 512;
/// Most cases in a switch.
pub const MAX_CASES: usize = 16;
/// Most inputs a callable flow declares.
pub const MAX_INPUTS: usize = 16;
/// How deep flows may call one another: a run started by a trigger may call a flow, which may
/// call another, and so on, at most this many flows below it (`docs/specs/flows.md` §9).
pub const MAX_CALL_DEPTH: usize = 5;
/// The variable every called run has: which round of a repeat it is, from 1 (1 without a
/// repeat). No input or `set` may take its name.
pub const ROUND: &str = "round";
/// Most rounds a repeating `run` step runs: its `times`, or its `at_most`.
pub const MAX_ROUNDS: u32 = 100;

/// A node's name inside its flow, e.g. `motion`. Stable: traces point at it.
pub type NodeId = ObjectId;

/// One flow, as stored in `flows/<id>.json`.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    pub id: RuleId,
    pub name: Name,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Description>,
    /// Whose it is: a regular user's flow is checked against their rooms and what they may send
    /// (`docs/specs/access.md` §4). Absent means the home's own. Not part of the version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<UserId>,
    /// Off keeps the file and its history, but nothing runs. Not part of the version.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// What happens when a trigger fires while a run is going.
    #[serde(default, skip_serializing_if = "is_single")]
    pub mode: Mode,
    #[schemars(extend("minProperties" = 1, "maxProperties" = 128))]
    pub nodes: BTreeMap<NodeId, Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 512))]
    pub wires: Vec<Wire>,
    /// Where each node sits on the canvas. Not part of the version.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub layout: BTreeMap<NodeId, [f64; 2]>,
    /// Names given to the canvas's branches, by the node each one starts at: a branch by its
    /// first trigger, a part of one by its first node. Not part of the version.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<NodeId, Name>,
    /// The Home Assistant automation this flow was brought over from: its twin, which goes on
    /// running in Home Assistant until the owner says otherwise. Or the script, which only runs
    /// when something runs it, there as here. Absent for a flow made in Irori. Not part of the
    /// version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_assistant: Option<HomeAssistantTwin>,
    /// Other flows may run this one from a `run` step, giving it these inputs. It then has one
    /// `called` trigger, where such a run starts. Part of the version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callable: Option<Callable>,
}

/// What a flow that other flows may run takes from them (`docs/specs/flows.md` §2.1).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Callable {
    /// By name: each read in the called flow with `var('name')`, as a `set` value is.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(extend("maxProperties" = 16))]
    pub inputs: BTreeMap<ObjectId, Input>,
}

/// What kind of value an input is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    Text,
    Number,
    Bool,
}

impl InputKind {
    /// Whether `value` is one of these.
    pub fn fits(self, value: &serde_json::Value) -> bool {
        match self {
            Self::Text => value.is_string(),
            Self::Number => value.as_f64().is_some_and(f64::is_finite),
            Self::Bool => value.is_boolean(),
        }
    }

    /// In words: "text", "a number", "true or false".
    pub fn words(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Number => "a number",
            Self::Bool => "true or false",
        }
    }
}

/// One input: its kind alone (`"text"`), which every caller has to give, or its kind with a
/// value used when a caller leaves it out (`{ "type": "number", "default": 3 }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Input {
    Kind(InputKind),
    Full(InputSpec),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputSpec {
    #[serde(rename = "type")]
    pub kind: InputKind,
    /// Used when a caller leaves the input out. Without it, every caller has to give it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
}

impl Input {
    pub fn kind(&self) -> InputKind {
        match self {
            Self::Kind(kind) => *kind,
            Self::Full(spec) => spec.kind,
        }
    }

    pub fn default(&self) -> Option<&serde_json::Value> {
        match self {
            Self::Kind(_) => None,
            Self::Full(spec) => spec.default.as_ref(),
        }
    }
}

impl Callable {
    fn validate(&self) -> Result<(), InvariantError> {
        if self.inputs.len() > MAX_INPUTS {
            return Err(inv(format!("a flow takes at most {MAX_INPUTS} inputs")));
        }
        for (name, input) in &self.inputs {
            if name.as_str() == ROUND {
                return Err(inv(format!(
                    "inputs/{ROUND}: `{ROUND}` is the number of the round a called run is, and can't be an input"
                )));
            }
            if let Some(default) = input.default()
                && !input.kind().fits(default)
            {
                return Err(inv(format!(
                    "inputs/{name}: its default has to be {}",
                    input.kind().words()
                )));
            }
        }
        Ok(())
    }

    /// The inputs a run starts with: each `given` one, checked against its kind, and the
    /// default of each left out. Why not, if one is missing, unknown or of the wrong kind.
    pub fn fill(
        &self,
        given: BTreeMap<String, serde_json::Value>,
    ) -> Result<BTreeMap<String, serde_json::Value>, String> {
        if let Some(unknown) = given
            .keys()
            .find(|name| !self.inputs.keys().any(|input| input.as_str() == *name))
        {
            return Err(format!("there is no input called {unknown}"));
        }
        let mut filled = BTreeMap::new();
        for (name, input) in &self.inputs {
            let value = match given.get(name.as_str()) {
                Some(value) => value.clone(),
                None => input
                    .default()
                    .cloned()
                    .ok_or_else(|| format!("the input {name} has no value"))?,
            };
            if !input.kind().fits(&value) {
                return Err(format!(
                    "the input {name} has to be {}, not {value}",
                    input.kind().words()
                ));
            }
            filled.insert(name.as_str().to_owned(), value);
        }
        Ok(filled)
    }
}

/// An input a `run` step gives: written down (text, a number, or true/false), or worked out
/// from an expression when the step runs (`{ "expr": "var('room')" }`).
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum Given {
    Worked(Worked),
    Fixed(serde_json::Value),
}

impl<'de> Deserialize<'de> for Given {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.get("expr").is_some() {
            return serde_json::from_value(value)
                .map(Self::Worked)
                .map_err(serde::de::Error::custom);
        }
        match value {
            serde_json::Value::String(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::Bool(_) => Ok(Self::Fixed(value)),
            other => Err(serde::de::Error::custom(format!(
                "an input is text, a number, true/false or {{\"expr\": …}}, not {other}"
            ))),
        }
    }
}

/// Which Home Assistant automation or script a flow was brought over from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HomeAssistantTwin {
    /// Its entity in Home Assistant, e.g. `automation.hall_light_at_dusk`.
    #[schemars(length(min = 1, max = 255))]
    pub entity_id: String,
    /// The id Home Assistant keeps its setup under (its `id`), e.g. `1700000000001`.
    #[schemars(length(min = 1, max = 128))]
    pub id: String,
}

impl HomeAssistantTwin {
    /// Whether it is an automation, which runs by itself in Home Assistant: turning its flow on
    /// switches it off there. A script doesn't, so there is nothing to hand over.
    pub fn is_automation(&self) -> bool {
        self.entity_id.starts_with("automation.")
    }
}

impl Flow {
    /// The Home Assistant automation this flow takes over from when it is turned on.
    pub fn automation_twin(&self) -> Option<&HomeAssistantTwin> {
        self.home_assistant
            .as_ref()
            .filter(|twin| twin.is_automation())
    }
}

fn yes() -> bool {
    true
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
fn is_true(b: &bool) -> bool {
    *b
}

fn is_single(mode: &Mode) -> bool {
    mode.is_single()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFlow {
    id: RuleId,
    name: Name,
    #[serde(default)]
    description: Option<Description>,
    #[serde(default)]
    owner: Option<UserId>,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    mode: Mode,
    nodes: BTreeMap<NodeId, Node>,
    #[serde(default)]
    wires: Vec<Wire>,
    #[serde(default)]
    layout: BTreeMap<NodeId, [f64; 2]>,
    #[serde(default)]
    groups: BTreeMap<NodeId, Name>,
    #[serde(default)]
    home_assistant: Option<HomeAssistantTwin>,
    #[serde(default)]
    callable: Option<Callable>,
}

impl<'de> Deserialize<'de> for Flow {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawFlow::deserialize(deserializer)?;
        let flow = Flow {
            id: raw.id,
            name: raw.name,
            description: raw.description,
            owner: raw.owner,
            enabled: raw.enabled,
            mode: raw.mode,
            nodes: raw.nodes,
            wires: raw.wires,
            layout: raw.layout,
            groups: raw.groups,
            home_assistant: raw.home_assistant,
            callable: raw.callable,
        };
        flow.validate().map_err(serde::de::Error::custom)?;
        Ok(flow)
    }
}

fn inv(message: impl Into<String>) -> InvariantError {
    InvariantError::new(message)
}

impl Flow {
    /// Layer 2: what the types can check without the graph or the home. Deserialization runs
    /// this; call it yourself when building a flow in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        if self.nodes.is_empty() {
            return Err(inv("a flow needs at least one node"));
        }
        if self.nodes.len() > MAX_NODES {
            return Err(inv(format!("a flow has at most {MAX_NODES} nodes")));
        }
        if self.wires.len() > MAX_WIRES {
            return Err(inv(format!("a flow has at most {MAX_WIRES} wires")));
        }
        self.mode.validate()?;
        if let Some(callable) = &self.callable {
            callable
                .validate()
                .map_err(|e| inv(format!("callable/{e}")))?;
        }
        for (id, node) in &self.nodes {
            node.validate()
                .map_err(|e| inv(format!("nodes/{id}: {e}")))?;
        }
        for (id, [x, y]) in &self.layout {
            if !x.is_finite() || !y.is_finite() {
                return Err(inv(format!(
                    "layout/{id}: positions must be finite numbers"
                )));
            }
        }
        Ok(())
    }

    /// The canonical JSON the version is the hash of: no `owner`, `enabled`, `layout`, `groups`
    /// or `home_assistant`, keys sorted,
    /// wires sorted, no whitespace (`docs/specs/flows.md` §5).
    pub fn canonical_json(&self) -> String {
        let mut value = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        if let serde_json::Value::Object(map) = &mut value {
            map.remove("owner");
            map.remove("enabled");
            map.remove("layout");
            map.remove("groups");
            map.remove("home_assistant");
            if let Some(serde_json::Value::Array(wires)) = map.get_mut("wires") {
                wires.sort_by_key(|wire| wire.to_string());
            }
        }
        let mut out = String::new();
        write_canonical(&value, &mut out);
        out
    }

    /// Which definition this is: lowercase hex SHA-256 of [`Self::canonical_json`].
    pub fn version(&self) -> String {
        let digest = Sha256::digest(self.canonical_json().as_bytes());
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The wires leaving `node`'s `port`, in the order they're written.
    pub fn wires_from<'a>(
        &'a self,
        node: &'a NodeId,
        port: &'a Port,
    ) -> impl Iterator<Item = &'a Wire> + 'a {
        self.wires
            .iter()
            .filter(move |wire| &wire.from.node == node && &wire.from.port == port)
    }

    /// The `called` trigger, where a run started from another flow begins.
    pub fn called_trigger(&self) -> Option<&NodeId> {
        self.nodes.iter().find_map(|(id, node)| {
            matches!(
                node,
                Node::Trigger {
                    trigger: Trigger::Called {}
                }
            )
            .then_some(id)
        })
    }

    /// The flows its `run` steps call, by node.
    pub fn runs(&self) -> impl Iterator<Item = (&NodeId, &RuleId)> + '_ {
        self.nodes.iter().filter_map(|(id, node)| match node {
            Node::Run { flow, .. } => Some((id, flow)),
            _ => None,
        })
    }

    /// The wires arriving at `node`.
    pub fn wires_into<'a>(&'a self, node: &'a NodeId) -> impl Iterator<Item = &'a Wire> + 'a {
        self.wires.iter().filter(move |wire| &wire.to == node)
    }
}

/// JSON with object keys sorted and no whitespace, whatever order the map kept them in.
fn write_canonical(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::Value::String((*key).clone()).to_string());
                out.push(':');
                write_canonical(&map[*key], out);
            }
            out.push('}');
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// One step of a flow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Node {
    /// Starts a run.
    Trigger { trigger: Trigger },
    /// Checks once: `yes` or `no`.
    Gate { condition: Condition },
    /// The first case that holds, or `else`.
    Switch {
        #[schemars(length(min = 1, max = 16))]
        cases: Vec<Condition>,
    },
    /// Calls a service: `out`, or `error` if it failed.
    Call {
        service: RuleService,
        entity: EntityId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<FlowCallData>,
    },
    /// Sets a run variable, read with `var('name')`.
    Set { name: ObjectId, expr: ExprString },
    /// Waits this long.
    Delay {
        #[serde(rename = "for")]
        hold: CompactDuration,
    },
    /// Waits for a level to hold: `matched`, or `timeout`.
    Wait {
        until: WaitUntil,
        timeout: CompactDuration,
    },
    /// Brings paths of one run back together.
    Join {
        mode: JoinMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout: Option<CompactDuration>,
    },
    /// Ends the whole run.
    Stop {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<StopReason>,
    },
    /// Runs another flow, one marked callable, and waits for it: `out` when it ends, or
    /// `error` if it ended in an error or couldn't run.
    Run {
        flow: RuleId,
        /// The called flow's inputs, by name. One left out takes its default.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        #[schemars(extend("maxProperties" = 16))]
        inputs: BTreeMap<ObjectId, Given>,
        /// Runs the flow again, round after round: a number of times, or until a condition
        /// holds. Without it, the flow runs once.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repeat: Option<Repeat>,
    },
}

/// How a `run` step repeats. Each round starts when the one before ends without an error; a
/// round that ends in an error ends the repeat by `error`. In the step's inputs and `until`,
/// `var('round')` is the round: the one starting, or the one that just ended.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum Repeat {
    /// This many rounds, 1–100.
    Times {
        #[schemars(range(min = 1, max = 100))]
        times: u32,
    },
    /// Until `until` holds, checked in this flow after each round; an error if it still doesn't
    /// after `at_most` rounds (1–100).
    Until {
        until: Condition,
        #[schemars(range(min = 1, max = 100))]
        at_most: u32,
    },
}

impl Repeat {
    /// The most rounds it can run.
    pub fn most(&self) -> u32 {
        match self {
            Self::Times { times } => *times,
            Self::Until { at_most, .. } => *at_most,
        }
    }
}

impl<'de> Deserialize<'de> for Repeat {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            times: Option<u32>,
            until: Option<Condition>,
            at_most: Option<u32>,
        }
        let raw = Raw::deserialize(deserializer)?;
        match raw {
            Raw {
                times: Some(times),
                until: None,
                at_most: None,
            } => Ok(Self::Times { times }),
            Raw {
                times: None,
                until: Some(until),
                at_most: Some(at_most),
            } => Ok(Self::Until { until, at_most }),
            Raw {
                times: None,
                until: Some(_),
                at_most: None,
            } => Err(serde::de::Error::custom(
                "a repeat with `until` needs `at_most`: the most rounds to run",
            )),
            _ => Err(serde::de::Error::custom(
                "a repeat is {\"times\": n} or {\"until\": …, \"at_most\": n}",
            )),
        }
    }
}

/// A call's settings, by the service's own field names: each either written down, or (for a
/// number) worked out from an expression when the call runs (`{"expr": "var('level')"}`),
/// rounded and brought into the field's range.
///
/// Which fields there are is the service's to say: a light's `brightness_pct`, a blind's
/// `position`, a thermostat's `temperature`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct FlowCallData(pub BTreeMap<String, Amount>);

/// One setting of a call: fixed, worked out when the call runs, or a code named here and read
/// from `secrets.toml` when the call runs.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum Amount {
    Worked(Worked),
    Secret(Secret),
    Fixed(serde_json::Value),
}

impl<'de> Deserialize<'de> for Amount {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        // An object with `expr` is an expression and nothing else: one with more in it is a
        // mistake to say so about, not a setting's own value to pass along. The same for
        // `secret`.
        if value.get("expr").is_some() {
            return serde_json::from_value(value)
                .map(Self::Worked)
                .map_err(serde::de::Error::custom);
        }
        if value.get("secret").is_some() {
            return serde_json::from_value(value)
                .map(Self::Secret)
                .map_err(serde::de::Error::custom);
        }
        Ok(Self::Fixed(value))
    }
}

/// The only setting that can come from a secret: a lock's or an alarm panel's code.
pub const CODE: &str = "code";

/// What a secret stands in for when nothing is sent: in a dry run, and when a flow is checked.
/// Digits, so a panel that takes a code of digits takes it.
pub const STAND_IN_CODE: &str = "0000";

/// A code named here and kept in `secrets.toml`, under `[automations.codes]`, so it never sits
/// in the flow's file, its versions or its traces (`docs/specs/flows.md` §2.2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    pub secret: ObjectId,
}

/// An expression giving a number, e.g. `var('level')` or `round(num('sensor.lux') / 10)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Worked {
    pub expr: ExprString,
}

impl FlowCallData {
    pub fn get(&self, field: &str) -> Option<&Amount> {
        self.0.get(field)
    }

    /// The worked-out settings, by field name.
    pub fn exprs(&self) -> Vec<(&str, &ExprString)> {
        self.0
            .iter()
            .filter_map(|(field, amount)| match amount {
                Amount::Worked(w) => Some((field.as_str(), &w.expr)),
                Amount::Secret(_) | Amount::Fixed(_) => None,
            })
            .collect()
    }

    /// The settings read from `secrets.toml`, by field name, with the name of each secret.
    pub fn secrets(&self) -> Vec<(&str, &ObjectId)> {
        self.0
            .iter()
            .filter_map(|(field, amount)| match amount {
                Amount::Secret(s) => Some((field.as_str(), &s.secret)),
                Amount::Worked(_) | Amount::Fixed(_) => None,
            })
            .collect()
    }

    /// The settings as sent, with each one that came from a secret shown by the secret's name
    /// instead: what a trace keeps.
    pub fn shown(&self, sent: &CallData) -> CallData {
        let mut shown = sent.clone();
        for (field, name) in self.secrets() {
            shown.0.insert(
                field.to_owned(),
                serde_json::json!({ "secret": name.as_str() }),
            );
        }
        shown
    }

    /// The settings as the service sees them, with every worked-out number standing in as one
    /// from its field's range: enough to check what's asked before anything runs.
    ///
    /// Three of them, standing in low, in the middle and high. A service's own range can be
    /// wider than the entity's (any light's colour temperature against this lamp's), so a
    /// stand-in may be refused by the entity only for where it happens to be. That refusal
    /// names the number; one that is about what's asked at all ("isn't dimmable") reads the
    /// same for all three, and that is the one to believe.
    pub fn shapes(&self, service: RuleService) -> [CallData; 3] {
        [0.0, 0.5, 1.0].map(|along| {
            CallData(
                self.0
                    .iter()
                    .map(|(field, amount)| {
                        let value = match amount {
                            Amount::Fixed(value) => value.clone(),
                            Amount::Worked(_) => stand_in(service.number_field(field), along),
                            Amount::Secret(_) => serde_json::Value::from(STAND_IN_CODE),
                        };
                        (field.clone(), value)
                    })
                    .collect(),
            )
        })
    }

    /// The settings with every expression worked out by `eval`, rounded and brought into each
    /// field's range, and a note for each worked-out one ("brightness_pct 57.5 → 58"). A
    /// setting from a secret fails: see [`Self::resolve_with`].
    pub fn resolve(
        &self,
        service: RuleService,
        eval: impl FnMut(&ExprString) -> Result<f64, String>,
    ) -> Result<(CallData, Vec<String>), String> {
        self.resolve_with(service, eval, |name| {
            Err(format!("no code called {} can be read here", name.as_str()))
        })
    }

    /// As [`Self::resolve`], and each secret read by `secret`, with a note for each one read
    /// ("code from secret front_door"). A note never holds what a secret is.
    pub fn resolve_with(
        &self,
        service: RuleService,
        mut eval: impl FnMut(&ExprString) -> Result<f64, String>,
        mut secret: impl FnMut(&ObjectId) -> Result<String, String>,
    ) -> Result<(CallData, Vec<String>), String> {
        let mut notes = Vec::new();
        let mut data = serde_json::Map::new();
        for (field, amount) in &self.0 {
            let value = match amount {
                Amount::Fixed(value) => value.clone(),
                Amount::Secret(s) => {
                    let code = secret(&s.secret).map_err(|e| format!("{field}: {e}"))?;
                    notes.push(format!("{field} from secret {}", s.secret.as_str()));
                    serde_json::Value::from(code)
                }
                Amount::Worked(w) => {
                    let value = eval(&w.expr).map_err(|e| format!("{field}: {e}"))?;
                    if !value.is_finite() {
                        return Err(format!("{field}: `{}` is not a number", w.expr.as_str()));
                    }
                    let kept = bring_in(value, service.number_field(field));
                    notes.push(if kept == value {
                        format!("{field} {}", trim(kept))
                    } else {
                        format!("{field} {} → {}", trim(value), trim(kept))
                    });
                    number(kept)
                }
            };
            data.insert(field.clone(), value);
        }
        Ok((CallData(data), notes))
    }
}

/// A number as JSON: whole when it is, so a field that takes whole numbers reads it.
fn number(n: f64) -> serde_json::Value {
    #[allow(clippy::cast_possible_truncation)] // whole, and far inside an i64
    if n.fract() == 0.0 && n.abs() < 1e15 {
        serde_json::Value::from(n as i64)
    } else {
        serde_json::Value::from(n)
    }
}

/// `value` rounded if its field takes whole numbers, and brought into the field's range.
fn bring_in(value: f64, field: Option<NumberField>) -> f64 {
    let Some(field) = field else {
        return value;
    };
    let value = if field.integer { value.round() } else { value };
    let value = field.min.map_or(value, |min| value.max(min));
    field.max.map_or(value, |max| value.min(max))
}

/// A number from a field's range, `along` of the way from its low end to its high end. Where
/// the range has no far end to go towards, a different number for each `along` all the same:
/// whoever compares what the stand-ins were told relies on their differing.
fn stand_in(field: Option<NumberField>, along: f64) -> serde_json::Value {
    let (min, max) = field.map_or((None, None), |field| (field.min, field.max));
    let value = match (min, max) {
        (Some(min), Some(max)) if max > min => min + (max - min) * along,
        (Some(end), _) | (None, Some(end)) => end + along * 2.0,
        (None, None) => 1.0 + along * 2.0,
    };
    number(bring_in(value, field))
}

/// A number as a person writes it: `58`, `57.5`.
fn trim(n: f64) -> String {
    if n.fract() == 0.0 {
        format!("{n:.0}")
    } else {
        format!("{}", (n * 100.0).round() / 100.0)
    }
}

/// How a join brings paths together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JoinMode {
    /// Wait until every incoming wire has brought a token.
    All,
    /// Let the first through; the rest end here.
    First,
}

impl Node {
    fn validate(&self) -> Result<(), InvariantError> {
        match self {
            Self::Trigger { trigger } => trigger.validate(),
            Self::Gate { condition } => condition.validate(0),
            Self::Switch { cases } => {
                if cases.is_empty() || cases.len() > MAX_CASES {
                    return Err(inv(format!("a switch has 1 to {MAX_CASES} cases")));
                }
                cases.iter().try_for_each(|case| case.validate(0))
            }
            Self::Call { service, data, .. } => {
                if data.is_some() && !service.takes_data() {
                    return Err(inv(format!("{service} does not take data")));
                }
                for (field, expr) in data.iter().flat_map(FlowCallData::exprs) {
                    expr.validate().map_err(|e| inv(format!("{field}: {e}")))?;
                    // An expression gives a number, so only a field that takes one can be
                    // worked out.
                    if service.number_field(field).is_none() {
                        return Err(inv(format!(
                            "{field} cannot be worked out: {service} has no number called that"
                        )));
                    }
                }
                for (field, _) in data.iter().flat_map(FlowCallData::secrets) {
                    if field != CODE {
                        return Err(inv(format!(
                            "{field} can't come from a secret: only a code can"
                        )));
                    }
                    if !service.takes_code() {
                        return Err(inv(format!("{service} takes no code")));
                    }
                }
                match data {
                    // The same answer wherever a worked-out number stands in, as far as the
                    // service alone can tell; the middle is as good as any. A code from a
                    // secret is left out: only a code written down is refused here.
                    Some(data) => {
                        let mut shape = data.shapes(*service)[1].clone();
                        for (field, _) in data.secrets() {
                            shape.0.remove(field);
                        }
                        service.validate_data((!shape.0.is_empty()).then_some(&shape))
                    }
                    None => service.validate_data(None),
                }
            }
            Self::Set { expr, .. } => expr.validate(),
            Self::Delay { hold } => hold.require_positive("for"),
            Self::Wait { until, timeout } => {
                until.validate()?;
                timeout.require_positive("timeout")
            }
            Self::Join { mode, timeout } => {
                if let Some(timeout) = timeout {
                    timeout.require_positive("timeout")?;
                }
                if *mode == JoinMode::All && timeout.is_none() {
                    return Err(inv("a join that waits for all needs a timeout"));
                }
                Ok(())
            }
            Self::Stop { reason } => reason.as_ref().map_or(Ok(()), StopReason::validate),
            Self::Run { inputs, repeat, .. } => {
                if let Some(repeat) = repeat {
                    if !(1..=MAX_ROUNDS).contains(&repeat.most()) {
                        return Err(inv(format!(
                            "a repeat runs 1 to {MAX_ROUNDS} rounds, not {}",
                            repeat.most()
                        )));
                    }
                    if let Repeat::Until { until, .. } = repeat {
                        until.validate(0)?;
                    }
                }
                if inputs.len() > MAX_INPUTS {
                    return Err(inv(format!("a run gives at most {MAX_INPUTS} inputs")));
                }
                for (name, given) in inputs {
                    if let Given::Worked(worked) = given {
                        worked
                            .expr
                            .validate()
                            .map_err(|e| inv(format!("inputs/{name}: {e}")))?;
                    }
                }
                Ok(())
            }
        }
    }

    /// Its output ports, in the order they're drawn.
    pub fn ports(&self) -> Vec<Port> {
        match self {
            Self::Trigger { .. } | Self::Set { .. } | Self::Delay { .. } => vec![Port::Out],
            Self::Gate { .. } => vec![Port::Yes, Port::No],
            Self::Switch { cases } => (1..=cases.len())
                .filter_map(|n| u8::try_from(n).ok())
                .map(Port::Case)
                .chain([Port::Else])
                .collect(),
            Self::Call { .. } | Self::Run { .. } => vec![Port::Out, Port::Error],
            Self::Wait { .. } => vec![Port::Matched, Port::Timeout],
            Self::Join { mode, .. } => match mode {
                JoinMode::All => vec![Port::Out, Port::Timeout],
                JoinMode::First => vec![Port::Out],
            },
            Self::Stop { .. } => Vec::new(),
        }
    }

    /// Whether at most one of its ports carries a given token: paths that part at such a node
    /// never both run, so they may meet again without a join (`docs/specs/flows.md` F4).
    pub fn is_exclusive(&self) -> bool {
        !matches!(self, Self::Trigger { .. })
    }

    pub fn is_trigger(&self) -> bool {
        matches!(self, Self::Trigger { .. })
    }

    /// The kind, as written in `type`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Trigger { .. } => "trigger",
            Self::Gate { .. } => "gate",
            Self::Switch { .. } => "switch",
            Self::Call { .. } => "call",
            Self::Set { .. } => "set",
            Self::Delay { .. } => "delay",
            Self::Wait { .. } => "wait",
            Self::Join { .. } => "join",
            Self::Stop { .. } => "stop",
            Self::Run { .. } => "run",
        }
    }
}

/// An output port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Port {
    Out,
    Yes,
    No,
    Error,
    Matched,
    Timeout,
    /// A switch's case, from 1.
    Case(u8),
    Else,
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Out => f.write_str("out"),
            Self::Yes => f.write_str("yes"),
            Self::No => f.write_str("no"),
            Self::Error => f.write_str("error"),
            Self::Matched => f.write_str("matched"),
            Self::Timeout => f.write_str("timeout"),
            Self::Case(n) => write!(f, "case_{n}"),
            Self::Else => f.write_str("else"),
        }
    }
}

impl FromStr for Port {
    type Err = InvariantError;
    fn from_str(text: &str) -> Result<Self, InvariantError> {
        Ok(match text {
            "out" => Self::Out,
            "yes" => Self::Yes,
            "no" => Self::No,
            "error" => Self::Error,
            "matched" => Self::Matched,
            "timeout" => Self::Timeout,
            "else" => Self::Else,
            other => match other
                .strip_prefix("case_")
                .and_then(|n| n.parse::<u8>().ok())
            {
                Some(n) if n >= 1 => Self::Case(n),
                _ => return Err(inv(format!("`{text}` is not a port"))),
            },
        })
    }
}

impl Serialize for Port {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Port {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Where a wire starts: a node and one of its ports. Written `node` for `out`, else
/// `node:port`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortRef {
    pub node: NodeId,
    pub port: Port,
}

impl fmt::Display for PortRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.port == Port::Out {
            write!(f, "{}", self.node)
        } else {
            write!(f, "{}:{}", self.node, self.port)
        }
    }
}

impl FromStr for PortRef {
    type Err = InvariantError;
    fn from_str(text: &str) -> Result<Self, InvariantError> {
        let (node, port) = match text.split_once(':') {
            Some((node, port)) => (node, port.parse()?),
            None => (text, Port::Out),
        };
        Ok(Self {
            node: node
                .parse()
                .map_err(|e: irori_types::IdError| inv(e.to_string()))?,
            port,
        })
    }
}

/// A wire: from a node's port to a node. Written `["from", "to"]`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Wire {
    pub from: PortRef,
    pub to: NodeId,
}

impl fmt::Display for Wire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} → {}", self.from, self.to)
    }
}

impl Serialize for Wire {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (self.from.to_string(), self.to.as_str()).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Wire {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (from, to) = <(String, String)>::deserialize(deserializer)?;
        Ok(Self {
            from: from.parse().map_err(serde::de::Error::custom)?,
            to: to
                .parse()
                .map_err(|e: irori_types::IdError| serde::de::Error::custom(e))?,
        })
    }
}

impl JsonSchema for Wire {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Wire".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "array",
            "description": "From a node (`node` for its `out` port, or `node:port`) to a node.",
            "prefixItems": [
                {
                    "type": "string",
                    "pattern": r"^[a-z0-9]+(_[a-z0-9]+)*(:(out|yes|no|error|matched|timeout|else|case_[1-9][0-9]*))?$",
                },
                { "type": "string", "pattern": r"^[a-z0-9]+(_[a-z0-9]+)*$" },
            ],
            "minItems": 2,
            "maxItems": 2,
        })
    }
}

/// JSON Schema for flow documents (`schemas/flow.schema.json`).
pub fn schemas() -> Vec<irori_types::SchemaDoc> {
    vec![irori_types::SchemaDoc::for_type::<Flow>("flow")]
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const HALLWAY: &str = include_str!("../../../fixtures/types/flow/valid/hallway.json");

    /// A flow with one call: `service` on `entity`, with `data`.
    fn calling(service: &str, entity: &str, data: serde_json::Value) -> Result<Flow, String> {
        serde_json::from_value(serde_json::json!({
            "id": "calls", "name": "Calls",
            "nodes": {
                "go": { "type": "trigger", "trigger": { "type": "startup" } },
                "call": { "type": "call", "service": service, "entity": entity, "data": data }
            },
            "wires": [["go", "call"]]
        }))
        .map_err(|error| error.to_string())
    }

    #[test]
    fn a_code_is_named_from_secrets_and_written_back_as_its_name() {
        let data = serde_json::json!({ "code": { "secret": "front_door" } });
        let flow = calling("lock.unlock", "lock.front_door", data.clone()).expect("a flow");
        let Some(Node::Call {
            data: Some(settings),
            ..
        }) = flow.nodes.get(&"call".parse().unwrap())
        else {
            panic!("a call");
        };
        assert_eq!(settings.secrets().len(), 1);
        let written = serde_json::to_value(&flow).unwrap();
        assert_eq!(written["nodes"]["call"]["data"], data);
        // An alarm panel takes one the same way.
        calling(
            "alarm_control_panel.alarm_disarm",
            "alarm_control_panel.house",
            serde_json::json!({ "code": { "secret": "alarm" } }),
        )
        .expect("a flow");
    }

    #[test]
    fn only_a_lock_or_alarm_code_comes_from_a_secret_and_a_code_written_down_is_refused() {
        let refused = [
            (
                "light.turn_on",
                "light.hall",
                serde_json::json!({ "brightness_pct": { "secret": "x" } }),
            ),
            (
                "light.turn_on",
                "light.hall",
                serde_json::json!({ "code": { "secret": "x" } }),
            ),
            (
                "lock.unlock",
                "lock.front_door",
                serde_json::json!({ "other": { "secret": "x" } }),
            ),
            (
                "lock.unlock",
                "lock.front_door",
                serde_json::json!({ "code": { "secret": "x", "also": 1 } }),
            ),
            (
                "lock.unlock",
                "lock.front_door",
                serde_json::json!({ "code": { "secret": "Not A Name" } }),
            ),
            (
                "lock.unlock",
                "lock.front_door",
                serde_json::json!({ "code": "1234" }),
            ),
        ];
        for (service, entity, data) in refused {
            let error = calling(service, entity, data.clone()).expect_err("refused");
            assert!(!error.contains("1234"), "{error}");
        }
    }

    #[test]
    fn a_secret_is_read_when_the_call_runs_and_shown_by_its_name() {
        let mut data = FlowCallData::default();
        data.0.insert(
            CODE.to_owned(),
            Amount::Secret(Secret {
                secret: "front_door".parse().unwrap(),
            }),
        );
        let lock = RuleService::Named(irori_types::ServiceName::LockUnlock);
        let (sent, notes) = data
            .resolve_with(lock, |_| Ok(0.0), |_| Ok("4321".to_owned()))
            .unwrap();
        assert_eq!(sent.0["code"], "4321");
        assert_eq!(notes, ["code from secret front_door"]);
        assert_eq!(
            serde_json::to_value(data.shown(&sent)).unwrap(),
            serde_json::json!({ "code": { "secret": "front_door" } })
        );
        let missing = data
            .resolve_with(lock, |_| Ok(0.0), |_| Err("not there".into()))
            .expect_err("no code");
        assert!(missing.contains("not there"), "{missing}");
        // What can't read secrets refuses a call that needs one.
        assert!(data.resolve(lock, |_| Ok(0.0)).is_err());
    }

    #[test]
    fn the_version_ignores_layout_enabled_and_order() {
        let flow: Flow = serde_json::from_str(HALLWAY).unwrap();
        let mut moved = flow.clone();
        moved.layout.clear();
        moved.enabled = false;
        moved.groups.insert(
            "motion".parse().unwrap(),
            Name::try_from("Hallway").unwrap(),
        );
        moved.wires.reverse();
        // Whose it is makes no new version: handing a flow over, or a person being removed,
        // forks nothing (`docs/specs/access.md` §4).
        moved.owner = Some("leo".parse().unwrap());
        assert_eq!(flow.version(), moved.version());
        assert_eq!(flow.version().len(), 64);

        let mut changed = flow.clone();
        changed.name = Name::try_from("Hall light").unwrap();
        assert_ne!(flow.version(), changed.version());
    }

    #[test]
    fn an_owner_is_kept_in_the_file_and_nowhere_else() {
        let mut flow: Flow = serde_json::from_str(HALLWAY).unwrap();
        // The home's own flow says nothing of an owner: every file written before is one.
        assert!(flow.owner.is_none());
        assert!(!serde_json::to_string(&flow).unwrap().contains("owner"));
        flow.owner = Some("leo".parse().unwrap());
        let text = serde_json::to_string(&flow).unwrap();
        assert!(text.contains(r#""owner":"leo""#));
        let back: Flow = serde_json::from_str(&text).unwrap();
        assert_eq!(back, flow);
        assert!(!flow.canonical_json().contains("owner"));
    }

    #[test]
    fn a_fixed_number_is_written_as_it_always_was() {
        // Settings that may be worked out came later; a flow saved before keeps its version.
        let flow: Flow = serde_json::from_str(HALLWAY).unwrap();
        assert_eq!(
            flow.version(),
            "11423d5ea455c56d54763b624d5015cb8fb6d8dfca4608eac0489aaf30d88c09"
        );
    }

    #[test]
    fn a_setting_can_be_worked_out_when_the_call_runs() {
        let data: FlowCallData = serde_json::from_value(serde_json::json!({
            "brightness_pct": { "expr": "var('level')" }
        }))
        .unwrap();
        assert_eq!(data.exprs().len(), 1);
        let on: RuleService = "light.turn_on".parse().unwrap();
        let (resolved, notes) = data.resolve(on, |_| Ok(57.5)).unwrap();
        assert_eq!(resolved.0["brightness_pct"], 58);
        assert_eq!(notes, ["brightness_pct 57.5 → 58"]);
        // Out of range is brought into it, and says so.
        let (resolved, notes) = data.resolve(on, |_| Ok(140.0)).unwrap();
        assert_eq!(resolved.0["brightness_pct"], 100);
        assert_eq!(notes, ["brightness_pct 140 → 100"]);
        assert!(data.resolve(on, |_| Ok(f64::NAN)).is_err());

        // Any kind's number, each in its own range: a blind's position is 0 to 100, and a
        // thermostat's temperature isn't rounded.
        let position: FlowCallData =
            serde_json::from_value(serde_json::json!({ "position": { "expr": "1" } })).unwrap();
        let set: RuleService = "cover.set_position".parse().unwrap();
        let (resolved, _) = position.resolve(set, |_| Ok(-4.2)).unwrap();
        assert_eq!(resolved.0["position"], 0);
        let warm: FlowCallData =
            serde_json::from_value(serde_json::json!({ "temperature": { "expr": "1" } })).unwrap();
        let heat: RuleService = "climate.set_temperature".parse().unwrap();
        let (resolved, notes) = warm.resolve(heat, |_| Ok(20.5)).unwrap();
        assert_eq!(resolved.0["temperature"], 20.5);
        assert_eq!(notes, ["temperature 20.5"]);
        assert!(
            serde_json::from_value::<FlowCallData>(serde_json::json!({
                "brightness_pct": { "expr": "1", "extra": true }
            }))
            .is_err()
        );
    }

    #[test]
    fn ports_are_written_the_short_way() {
        let wire: Wire = serde_json::from_str(r#"["dark:yes", "on"]"#).unwrap();
        assert_eq!(wire.from.port, Port::Yes);
        let plain: Wire = serde_json::from_str(r#"["motion", "dark"]"#).unwrap();
        assert_eq!(plain.from.port, Port::Out);
        assert_eq!(
            serde_json::to_string(&plain).unwrap(),
            r#"["motion","dark"]"#
        );
        assert!(serde_json::from_str::<Wire>(r#"["dark:maybe", "on"]"#).is_err());
        assert_eq!("case_3".parse::<Port>().unwrap(), Port::Case(3));
    }
}

pub mod api;
pub mod trace;
