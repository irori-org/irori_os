//! Bringing a Home Assistant automation over as a flow (issue #198).
//!
//! The Home Assistant extension reads Home Assistant for this one (its manifest names this
//! extension in `answers`): the automations, and one automation's setup as Home Assistant keeps
//! it. Here that setup is translated into a flow: each trigger a trigger node, the conditions
//! gates one after another, the actions in order. The flow arrives switched off, remembering its
//! twin (`Flow::home_assistant`), and Home Assistant's automation goes on running.
//!
//! **All or nothing.** When anything in the automation can't be said as a flow yet, nothing is
//! brought over, and every such part is listed, so the owner sees why. Half an automation in
//! Irori would run differently from the whole one in Home Assistant.
//!
//! Nothing here asks Home Assistant to change anything, and only the home's owner may ask.

use std::collections::BTreeMap;
use std::time::Duration;

use irori_flow_types::Flow;
use irori_protocol::engine::{AppRequest, EngineClient};
use irori_rules::{CallData, MapRegistry, RuleService};
use irori_types::{Entity, ExtensionId, RuleId, ValueShape};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

mod template;

/// The extension that reads Home Assistant.
const BRIDGE: &str = "homeassistant";
/// The page's questions.
pub const AUTOMATIONS: &str = "home_assistant.automations";
pub const BRING_OVER: &str = "home_assistant.bring_over";
/// Translates one as bringing it over would, and writes nothing: for the report of what would
/// come over, what would not and why, and which entities match.
pub const CHECK: &str = "home_assistant.check";
/// Switch back on one of Home Assistant's automations Irori switched off, turning its flow off.
pub const RESTORE: &str = "home_assistant.restore";
/// Take one off the list of what Irori switched off, without touching Home Assistant.
pub const FORGET: &str = "home_assistant.forget";

/// Whether the page's question is one of these.
pub fn asks(method: &str) -> bool {
    matches!(method, AUTOMATIONS | BRING_OVER | CHECK | RESTORE | FORGET)
}

/// What came back from Home Assistant, for the service's own loop to finish with: the reading
/// happens beside it, so flows keep running while Home Assistant answers.
#[derive(Debug)]
pub enum Fetched {
    List {
        request: AppRequest,
        list: Result<Value, String>,
        /// What Irori switched off there (issue #199), as the Home Assistant extension keeps it.
        twins: Value,
    },
    Setup {
        request: AppRequest,
        list: Value,
        automation: Listed,
        setup: Result<Value, String>,
        /// When the page's request came in: past [`SAVE_WITHIN`], the page has given up, so
        /// nothing is made.
        asked: tokio::time::Instant,
    },
    /// The twin of a flow being turned on was switched off, or wasn't ([`crate::twin`]).
    HandedOver {
        request: AppRequest,
        flow: RuleId,
        entity_id: String,
        answer: Result<Value, String>,
    },
    /// A twin was asked back, or forgotten: the page is answered `done`, with what Home
    /// Assistant is still waited for.
    GaveBack {
        request: Option<AppRequest>,
        done: Value,
        answer: Result<Value, String>,
    },
    /// What Home Assistant's automations act on ([`crate::conflicts`]), and which of the home's
    /// devices are copies.
    Acting {
        acting: Result<Value, String>,
        copies: Option<Vec<irori_protocol::engine::EntityCopy>>,
        /// How often Irori had switched one off or on when it was asked.
        changes: u64,
    },
    /// What Irori switched off, read to put right ([`crate::twin::reconcile`]), or to see
    /// whether the Home Assistant extension is here at all (`looking`, [`crate::twin::look`]).
    Twins {
        twins: Result<Value, String>,
        looking: bool,
    },
}

/// One of Home Assistant's automations, as the Home Assistant extension lists it.
#[derive(Debug, Clone, Deserialize)]
pub struct Listed {
    pub entity_id: String,
    pub name: String,
    #[serde(default)]
    pub on: bool,
    /// Where its setup is kept; absent for one written in YAML without an `id`.
    #[serde(default)]
    pub id: Option<String>,
}

/// Starts answering one of the page's questions about Home Assistant: the reading goes on
/// beside the service's loop and comes back through `fetched`.
pub fn start(
    request: AppRequest,
    client: &EngineClient,
    bridged: bool,
    fetched: &mpsc::UnboundedSender<Fetched>,
) {
    if !request.caller.owner {
        request.answer(Err(
            "only the home's owner can import Home Assistant's automations".to_owned(),
        ));
        return;
    }
    // Asked only of a home with the Home Assistant extension (or its devices): anywhere else
    // there is nobody to ask, and a core older than it wouldn't know the question.
    if !bridged {
        request.answer(Err("this home has no Home Assistant".to_owned()));
        return;
    }
    let client = client.clone();
    let fetched = fetched.clone();
    let asked = tokio::time::Instant::now();
    tokio::spawn(async move {
        let bridge = ExtensionId::try_from(BRIDGE).expect("a valid id");
        let deadline = asked + WITHIN;
        let late = || "Home Assistant did not respond in time; nothing was imported".to_owned();
        let list = tokio::time::timeout_at(
            deadline,
            client.ask_extension(bridge.clone(), "automations.list", json!({})),
        )
        .await
        .map_err(|_| late())
        .and_then(|answer| answer.map_err(|e| e.to_string()));
        if request.method == AUTOMATIONS {
            // Read too, for the list and to switch back on any whose flow is gone.
            let twins = match &list {
                Ok(_) => client
                    .ask_extension(bridge.clone(), "twins.list", json!({}))
                    .await
                    .unwrap_or_else(|_| json!({})),
                Err(_) => json!({}),
            };
            let _ = fetched.send(Fetched::List {
                request,
                list,
                twins,
            });
            return;
        }
        let list = match list {
            Ok(list) => list,
            Err(why) => {
                request.answer(Err(why));
                return;
            }
        };
        let wanted = request.params["entity_id"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let automation = listed(&list)
            .into_iter()
            .find(|automation| automation.entity_id == wanted);
        let Some(automation) = automation else {
            request.answer(Err(format!("Home Assistant has no automation `{wanted}`")));
            return;
        };
        let setup = match &automation.id {
            Some(id) => tokio::time::timeout_at(
                deadline,
                client.ask_extension(bridge, "automation.setup", json!({ "id": id })),
            )
            .await
            .map_err(|_| late())
            .and_then(|answer| answer.map_err(|e| e.to_string())),
            None => Err(NO_ID.to_owned()),
        };
        let _ = fetched.send(Fetched::Setup {
            request,
            list,
            automation,
            setup,
            asked,
        });
    });
}

/// What a device action may say besides which entity and what to do.
const DEVICE_ACTION_KEYS: &[&str] = &[
    "device_id",
    "domain",
    "type",
    "entity_id",
    "alias",
    "enabled",
    "continue_on_error",
    "metadata",
];

/// What a service call may say.
const CALL_KEYS: &[&str] = &[
    "action",
    "service",
    "target",
    "data",
    "service_data",
    "data_template",
    "entity_id",
    "alias",
    "enabled",
    "continue_on_error",
    "metadata",
    "response_variable",
];

/// The first key of `item` not in `known`.
fn unknown_key<'v>(item: &'v Value, known: &[&str]) -> Option<&'v str> {
    item.as_object()?
        .keys()
        .map(String::as_str)
        .find(|key| !known.contains(key))
}

/// How long both questions to Home Assistant may take together: less than the page waits for an
/// answer, so a flow is never made after the page was told it wasn't.
pub const WITHIN: Duration = Duration::from_secs(25);

/// How long after the page asked a flow may still be made: the service's loop may be busy with
/// other questions before it gets to it, and the page waits 30 seconds.
pub const SAVE_WITHIN: Duration = Duration::from_secs(28);

/// Where the steps after triggers that could not be read are wired: never in a flow, since one
/// is made only when every part could be read.
const UNREAD: &str = "unread";

/// Why one without an id can't come over.
const NO_ID: &str = "it is defined in Home Assistant's YAML without an `id`, so Home Assistant \
 has no stored configuration to read";

/// The automations in the Home Assistant extension's list.
pub fn listed(list: &Value) -> Vec<Listed> {
    list["automations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|automation| Listed::deserialize(automation).ok())
        .collect()
}

/// Home Assistant's `entity_id`s brought over, with their `unique_id`s in Irori.
pub fn brought(list: &Value) -> BTreeMap<String, String> {
    list["entities"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(ha, unique)| Some((ha.clone(), unique.as_str()?.to_owned())))
        .collect()
}

/// The flow brought over from `twin`, if there is one.
pub fn twin_of<'a>(
    flows: impl IntoIterator<Item = &'a Flow>,
    automation: &Listed,
) -> Option<RuleId> {
    flows
        .into_iter()
        .find(|flow| {
            flow.home_assistant.as_ref().is_some_and(|twin| {
                automation.id.as_deref() == Some(twin.id.as_str())
                    || twin.entity_id == automation.entity_id
            })
        })
        .map(|flow| flow.id.clone())
}

/// A free flow id for `entity_id`'s automation: its object id, made a slug.
pub fn free_id(entity_id: &str, taken: impl Fn(&RuleId) -> bool) -> Result<RuleId, String> {
    let object = entity_id.strip_prefix("automation.").unwrap_or(entity_id);
    let mut base: String = object
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while base.contains("__") {
        base = base.replace("__", "_");
    }
    let base = base.trim_matches('_');
    let base: String = if base.is_empty() {
        "home_assistant"
    } else {
        base
    }
    .chars()
    .take(56)
    .collect();
    let base = base.trim_end_matches('_');
    for n in 1..100 {
        let candidate = if n == 1 {
            base.to_owned()
        } else {
            format!("{base}_{n}")
        };
        if let Ok(id) = RuleId::try_from(candidate.as_str())
            && !taken(&id)
        {
            return Ok(id);
        }
    }
    Err(format!("no free name for a flow from `{entity_id}`"))
}

/// The Irori entities Home Assistant's are, by their `entity_id` and by their registry `id`
/// (which device triggers name).
#[derive(Debug)]
pub struct Home<'a> {
    by_ha: BTreeMap<String, String>,
    by_unique: BTreeMap<&'a str, &'a Entity>,
}

impl<'a> Home<'a> {
    pub fn new(registry: &'a MapRegistry, brought: BTreeMap<String, String>) -> Self {
        let by_unique = registry
            .entities
            .values()
            .filter(|entity| entity.protocol.as_str() == BRIDGE)
            .map(|entity| (entity.unique_id.as_str(), entity))
            .collect();
        Self {
            by_ha: brought,
            by_unique,
        }
    }

    /// The `unique_id` of Home Assistant's `ha` when the Home Assistant extension brought it
    /// over but its device isn't in the home: held, waiting to be added.
    fn held(&self, ha: &str) -> Option<&str> {
        let unique = self.by_ha.get(ha)?;
        (!self.by_unique.contains_key(unique.as_str())).then_some(unique.as_str())
    }

    /// The Irori entity for Home Assistant's `ha` (an `entity_id`, or a registry `id`).
    fn entity(&self, ha: &str) -> Result<&'a Entity, String> {
        let unique = self.by_ha.get(ha).map_or(ha, String::as_str);
        if let Some(entity) = self.by_unique.get(unique) {
            return Ok(entity);
        }
        if self.by_ha.contains_key(ha) {
            Err(format!(
                "`{ha}` is not in this home yet: add its device on the Devices page first"
            ))
        } else {
            Err(format!("`{ha}` is not imported from Home Assistant"))
        }
    }
}

/// Why an automation wasn't translated.
#[derive(Debug, Clone, PartialEq)]
pub enum NotTranslated {
    /// Each part that can't be said as a flow yet, for the owner.
    Untranslatable(Vec<String>),
    /// Everything else could be: only the devices of these entities (the Home Assistant
    /// extension's `unique_id`s) aren't in the home yet. Once they're added, it can be.
    NeedsDevices(Vec<String>),
}

/// Work under way elsewhere in Irori that a part of an automation waits for. Such a part is not
/// refused for good: it comes over once that work is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Waits {
    /// A flow that calls another flow, and repeated steps (issue #151): Home Assistant's
    /// scripts and `repeat`.
    ReusableFlows,
    /// A switch given the light kind (issue #153): Home Assistant's light commands to a wall
    /// switch or plug that drives a lamp.
    SwitchAsLight,
}

impl Waits {
    /// The name the page is given.
    pub fn key(self) -> &'static str {
        match self {
            Waits::ReusableFlows => "reusable_flows",
            Waits::SwitchAsLight => "switch_as_light",
        }
    }
}

/// What one of Home Assistant's entities an automation names is in Irori.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    /// This Irori entity.
    Matched(String),
    /// The Home Assistant extension brought it over, but its device is not added yet.
    NeedsDevice,
    /// The Home Assistant extension did not bring it over.
    NotImported,
    /// It is something Irori does not have yet (a script, say).
    Waiting(Waits),
}

impl Match {
    pub fn key(&self) -> &'static str {
        match self {
            Match::Matched(_) => "matched",
            Match::NeedsDevice => "needs_device",
            Match::NotImported => "not_imported",
            Match::Waiting(_) => "waiting",
        }
    }
}

/// One reason an automation does not come over, and whether it only waits for work under way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    pub why: String,
    pub waits: Option<Waits>,
    /// It only needs a device added.
    pub device: bool,
}

/// What translating an automation found, whether or not a flow was made: the entities it names,
/// each with what it matched, and every reason it does not come over.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub entities: BTreeMap<String, Match>,
    pub reasons: Vec<Reason>,
}

impl Report {
    /// Whether every reason only waits for something: a device to be added, or work under way.
    pub fn only_waiting(&self) -> bool {
        !self.reasons.is_empty()
            && self
                .reasons
                .iter()
                .all(|reason| reason.device || reason.waits.is_some())
    }

    /// The entities as the page is given them.
    pub fn entities_json(&self) -> Vec<Value> {
        self.entities
            .iter()
            .map(|(ha, found)| {
                let mut row = json!({ "home_assistant": ha, "match": found.key() });
                match found {
                    Match::Matched(id) => row["entity"] = json!(id),
                    Match::Waiting(waits) => row["waiting"] = json!(waits.key()),
                    _ => {}
                }
                row
            })
            .collect()
    }

    /// The reasons as the page is given them.
    pub fn reasons_json(&self) -> Vec<Value> {
        self.reasons
            .iter()
            .map(|reason| {
                let mut row = json!({ "why": reason.why });
                if let Some(waits) = reason.waits {
                    row["waiting"] = json!(waits.key());
                }
                if reason.device {
                    row["device"] = json!(true);
                }
                row
            })
            .collect()
    }
}

/// Translates one automation's setup into a flow, switched off and remembering its twin. Every
/// part that can't be translated is listed instead, and then no flow is made.
pub fn translate(
    setup: &Value,
    automation: &Listed,
    id: RuleId,
    home: &Home<'_>,
) -> Result<Flow, NotTranslated> {
    translate_reporting(setup, automation, id, home).0
}

/// [`translate`], with what it found on the way.
pub fn translate_reporting(
    setup: &Value,
    automation: &Listed,
    id: RuleId,
    home: &Home<'_>,
) -> (Result<Flow, NotTranslated>, Report) {
    let refused = |why: &str| {
        let report = Report {
            entities: BTreeMap::new(),
            reasons: vec![Reason {
                why: why.to_owned(),
                waits: None,
                device: false,
            }],
        };
        (
            Err(NotTranslated::Untranslatable(vec![why.to_owned()])),
            report,
        )
    };
    let Some(twin_id) = automation.id.clone() else {
        return refused(NO_ID);
    };
    // Made from a blueprint: its triggers and actions are in the blueprint, not here.
    if setup.get("use_blueprint").is_some() {
        return refused("it uses a blueprint, which this import does not support yet");
    }
    let mut build = Build {
        home,
        nodes: Map::new(),
        wires: Vec::new(),
        missing: Vec::new(),
        held: BTreeMap::new(),
        count: BTreeMap::new(),
        parallel: 0,
        exits: None,
        templated_variables: std::collections::BTreeSet::new(),
        fixed_variables: BTreeMap::new(),
        entities: BTreeMap::new(),
        waiting: BTreeMap::new(),
    };
    let result = build_flow(&mut build, setup, automation, id, twin_id);
    let said_for_held: std::collections::BTreeSet<&String> = build.held.values().collect();
    let report = Report {
        reasons: build
            .missing
            .iter()
            .map(|why| Reason {
                why: why.clone(),
                waits: build.waiting.get(why).copied(),
                device: said_for_held.contains(why),
            })
            .collect(),
        entities: build.entities.clone(),
    };
    (result, report)
}

fn build_flow(
    build: &mut Build<'_, '_>,
    setup: &Value,
    automation: &Listed,
    id: RuleId,
    twin_id: String,
) -> Result<Flow, NotTranslated> {
    // Triggers: each one starts the chain.
    let mut tails: Vec<String> = Vec::new();
    for trigger in items(setup, &["triggers", "trigger"]) {
        if build.skips(trigger) {
            continue;
        }
        for node in build.trigger(trigger) {
            let id = build.add("when", node);
            tails.push(id);
        }
    }
    if tails.is_empty() && build.missing.is_empty() {
        build
            .missing
            .push("it has no trigger, so nothing would start it".to_owned());
    }
    // No trigger could be read, so no flow is made: the rest is still read, so that every
    // reason and every entity it names is said.
    if tails.is_empty() {
        tails = vec![UNREAD.to_owned()];
    }
    // Its variables, worked out before its conditions are checked, as in Home Assistant.
    if let Some(variables) = setup.get("variables").filter(|v| !v.is_null()) {
        tails = build.variables(variables, tails, true);
    }
    // Conditions: gates, one after another.
    for condition in items(setup, &["conditions", "condition"]) {
        if build.skips(condition) {
            continue;
        }
        if let Some(condition) = build.condition(condition) {
            let gate = build.add("check", json!({ "type": "gate", "condition": condition }));
            build.wire(&tails, &gate);
            tails = vec![format!("{gate}:yes")];
        }
    }
    // Actions, in order.
    let actions = items(setup, &["actions", "action"]);
    if actions.iter().all(|action| enabled(action) == Some(false)) {
        build
            .missing
            .push("it has no actions, so it would do nothing".to_owned());
    }
    build.sequence(actions, tails);

    let mode = build.mode(setup);
    if !build.missing.is_empty() {
        // Each reason once, in the order they came.
        let mut seen = std::collections::BTreeSet::new();
        build.missing.retain(|why| seen.insert(why.clone()));
        // Nothing in the way but devices waiting to be added: say which.
        let said_for_held: std::collections::BTreeSet<&String> = build.held.values().collect();
        if build.missing.iter().all(|why| said_for_held.contains(why)) {
            return Err(NotTranslated::NeedsDevices(
                build.held.keys().cloned().collect(),
            ));
        }
        return Err(NotTranslated::Untranslatable(build.missing.clone()));
    }
    let name = setup["alias"]
        .as_str()
        .filter(|alias| !alias.trim().is_empty())
        .unwrap_or(&automation.name);
    let mut flow = json!({
        "id": id,
        "name": clip(name, 80),
        "enabled": false,
        "nodes": std::mem::take(&mut build.nodes),
        "wires": std::mem::take(&mut build.wires),
        "home_assistant": { "entity_id": automation.entity_id, "id": twin_id },
    });
    if let Some(mode) = mode {
        flow["mode"] = mode;
    }
    if let Some(description) = setup["description"]
        .as_str()
        .filter(|d| !d.trim().is_empty())
    {
        flow["description"] = json!(clip(description, 500));
    }
    serde_json::from_value::<Flow>(flow).map_err(|why| {
        NotTranslated::Untranslatable(vec![format!("Irori could not make a flow of it: {why}")])
    })
}

fn clip(text: &str, most: usize) -> String {
    text.trim().chars().take(most).collect()
}

/// A list under the first of `keys` that's there: one item on its own is a list of one.
fn items<'v>(value: &'v Value, keys: &[&str]) -> Vec<&'v Value> {
    for key in keys {
        match value.get(*key) {
            Some(Value::Array(all)) => return all.iter().collect(),
            Some(Value::Null) | None => {}
            Some(one) => return vec![one],
        }
    }
    Vec::new()
}

/// Whether a part is switched on in Home Assistant, which also takes a boolean written as text
/// or a number. `None` when it can't be told: a template decides it.
fn enabled(item: &Value) -> Option<bool> {
    match item.get("enabled") {
        None | Some(Value::Null) => Some(true),
        Some(Value::Bool(on)) => Some(*on),
        Some(Value::Number(n)) => n.as_f64().map(|n| n != 0.0),
        Some(Value::String(text)) => match text.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "enable" => Some(true),
            "0" | "false" | "no" | "off" | "disable" => Some(false),
            _ => None,
        },
        Some(_) => None,
    }
}

/// Whether anything in `value` is a template, which Irori doesn't run.
fn templated(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains("{{") || text.contains("{%"),
        Value::Array(all) => all.iter().any(templated),
        Value::Object(map) => map.values().any(templated),
        _ => false,
    }
}

/// One text or a list of them.
fn texts(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::String(one) => Some(vec![one.clone()]),
        Value::Array(all) => all.iter().map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => None,
    }
}

/// A number, written as one or as text.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
    .filter(|n: &f64| n.is_finite())
}

/// Home Assistant's duration (`"00:05:00"`, `{"minutes": 5}`, or seconds) as a compact one
/// (`5m`). `None` for none at all.
fn duration(value: &Value) -> Result<Option<String>, String> {
    let bad = || format!("the duration {value} is not one Irori can read");
    let millis: i64 = match value {
        Value::Null => return Ok(None),
        Value::Number(n) => (n.as_f64().ok_or_else(bad)? * 1000.0).round() as i64,
        Value::String(text) => {
            if text.contains("{{") {
                return Err("a duration worked out by a template".to_owned());
            }
            let (sign, rest) = match text.trim().strip_prefix('-') {
                Some(rest) => (-1, rest),
                None => (1, text.trim().trim_start_matches('+')),
            };
            let parts: Vec<&str> = rest.split(':').collect();
            let part = |p: &str| p.parse::<f64>().ok().filter(|n| *n >= 0.0);
            let seconds = match parts.as_slice() {
                [s] => part(s).ok_or_else(bad)?,
                [h, m] => part(h).ok_or_else(bad)? * 3600.0 + part(m).ok_or_else(bad)? * 60.0,
                [h, m, s] => {
                    part(h).ok_or_else(bad)? * 3600.0
                        + part(m).ok_or_else(bad)? * 60.0
                        + part(s).ok_or_else(bad)?
                }
                _ => return Err(bad()),
            };
            sign * (seconds * 1000.0).round() as i64
        }
        Value::Object(map) => {
            let mut total = 0.0;
            for (key, amount) in map {
                let per = match key.as_str() {
                    "days" => 86_400_000.0,
                    "hours" => 3_600_000.0,
                    "minutes" => 60_000.0,
                    "seconds" => 1000.0,
                    "milliseconds" => 1.0,
                    _ => return Err(bad()),
                };
                total += number(amount).ok_or_else(bad)? * per;
            }
            total.round() as i64
        }
        _ => return Err(bad()),
    };
    if millis == 0 {
        return Ok(None);
    }
    Ok(Some(compact(millis)))
}

/// Milliseconds as `1h5m`, `-30m`, `500ms`.
fn compact(millis: i64) -> String {
    let mut out = String::new();
    if millis < 0 {
        out.push('-');
    }
    let mut left = millis.unsigned_abs();
    for (unit, size) in [
        ("d", 86_400_000),
        ("h", 3_600_000),
        ("m", 60_000),
        ("s", 1000),
        ("ms", 1),
    ] {
        if left >= size {
            out.push_str(&format!("{}{unit}", left / size));
            left %= size;
        }
    }
    out
}

/// `HH:MM` or `HH:MM:SS`, as a time of day.
fn time_of_day(text: &str) -> Option<String> {
    let parts: Vec<&str> = text.split(':').collect();
    let two = |p: &str, most: u32| {
        p.parse::<u32>()
            .ok()
            .filter(|n| *n <= most)
            .map(|n| format!("{n:02}"))
    };
    match parts.as_slice() {
        [h, m] => Some(format!("{}:{}", two(h, 23)?, two(m, 59)?)),
        [h, m, s] => {
            let s = two(s, 59)?;
            let hm = format!("{}:{}", two(h, 23)?, two(m, 59)?);
            Some(if s == "00" { hm } else { format!("{hm}:{s}") })
        }
        _ => None,
    }
}

/// Home Assistant's weekdays, as Irori writes them.
fn weekdays(value: &Value) -> Result<Option<Value>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let days = texts(value).ok_or("its weekdays are not readable")?;
    for day in &days {
        if !["mon", "tue", "wed", "thu", "fri", "sat", "sun"].contains(&day.as_str()) {
            return Err(format!("the weekday `{day}`"));
        }
    }
    Ok(Some(json!(days)))
}

/// What a flow is made of, as it's built.
struct Build<'h, 'a> {
    home: &'h Home<'a>,
    nodes: Map<String, Value>,
    wires: Vec<Value>,
    /// Each part that can't be translated, said for the owner.
    missing: Vec<String>,
    /// Entities whose devices are held (their `unique_id`), each with what was said of it.
    held: BTreeMap<String, String>,
    count: BTreeMap<&'static str, usize>,
    /// How many `parallel` steps the action being read is inside.
    parallel: usize,
    /// Where a condition step that does not hold leaves the block of steps being read (a
    /// choice's branch, a `sequence`). `None` outside one: there it ends the run.
    exits: Option<Vec<String>>,
    /// The variables set to a fixed value, which a template may read.
    fixed_variables: BTreeMap<String, Value>,
    /// The automation's variables worked out by a template, left out: one read later is said.
    templated_variables: std::collections::BTreeSet<String>,
    /// Every Home Assistant entity it names, with what it matched.
    entities: BTreeMap<String, Match>,
    /// The reasons that only wait for work under way, with what they wait for.
    waiting: BTreeMap<String, Waits>,
}

impl Build<'_, '_> {
    /// Adds a node named `<prefix>_<n>` and answers its id.
    fn add(&mut self, prefix: &'static str, node: Value) -> String {
        let n = self.count.entry(prefix).or_insert(0);
        *n += 1;
        let id = format!("{prefix}_{n}");
        self.nodes.insert(id.clone(), node);
        id
    }

    /// Wires every one of `from` (`node` or `node:port`) to `to`.
    fn wire(&mut self, from: &[String], to: &str) {
        for from in from {
            self.wires.push(json!([from, to]));
        }
    }

    fn miss(&mut self, what: impl Into<String>) {
        self.missing.push(what.into());
    }

    /// Whether `item` is left out: a part switched off in Home Assistant does nothing there. One
    /// that a template switches is refused, and still read for the report.
    fn skips(&mut self, item: &Value) -> bool {
        match enabled(item) {
            Some(on) => !on,
            None => {
                self.miss(format!(
                    "a part switched on or off by `enabled: {}`: Irori supports only a fixed true or false there",
                    clip(&texts(&item["enabled"]).map_or_else(
                        || item["enabled"].to_string(),
                        |text| text.join(", "),
                    ), 120)
                ));
                false
            }
        }
    }

    /// A part that comes over once `on` is done.
    fn wait(&mut self, on: Waits, what: impl Into<String>) {
        let what = what.into();
        self.waiting.insert(what.clone(), on);
        self.missing.push(what);
    }

    /// The Irori entity for `ha`, or why not (said once).
    fn entity(&mut self, ha: &str) -> Option<&Entity> {
        match self.home.entity(ha) {
            Ok(entity) => {
                self.entities
                    .entry(ha.to_owned())
                    .or_insert_with(|| Match::Matched(entity.id.to_string()));
                Some(entity)
            }
            Err(why) => {
                if let Some(unique) = self.home.held(ha) {
                    self.held.insert(unique.to_owned(), why.clone());
                    self.entities.insert(ha.to_owned(), Match::NeedsDevice);
                } else {
                    self.entities.insert(ha.to_owned(), Match::NotImported);
                }
                self.miss(why);
                None
            }
        }
    }

    /// One of Home Assistant's states as the value `entity` has in Irori.
    fn value(&mut self, entity: &Entity, ha_state: &str) -> Option<Value> {
        // `not_home` is outside every one of Home Assistant's zones; Irori's away is anywhere but
        // home, zones included, so it would match more than Home Assistant does.
        if ha_state == "not_home" {
            self.miss(format!(
                "it checks for `{}` to be `not_home`: Irori supports only home or away, not Home \
                 Assistant's zones",
                entity.id
            ));
            return None;
        }
        let shape = entity.capabilities.primary_shape();
        let found = match (shape, ha_state) {
            (_, "unavailable" | "unknown") => None,
            (Some(ValueShape::Bool), "on" | "home") => Some(json!(true)),
            (Some(ValueShape::Bool), "off") => Some(json!(false)),
            (Some(ValueShape::Number), text) => number(&json!(text)).map(|n| json!(n)),
            (Some(ValueShape::Text), text) => match entity.capabilities.text_options() {
                Some(options) if !options.iter().any(|o| o == text) => None,
                _ => Some(json!(text)),
            },
            _ => None,
        };
        if found.is_none() {
            self.miss(format!(
                "it checks for `{}` to be `{ha_state}`, which Irori cannot detect",
                entity.id
            ));
        }
        found
    }

    /// Values for a trigger's `to` or `from`: one, any of several, or none (any change).
    fn values(&mut self, entity: &Entity, value: Option<&Value>) -> Option<Option<Value>> {
        let Some(value) = value.filter(|v| !v.is_null()) else {
            return Some(None);
        };
        let Some(wanted) = texts(value) else {
            self.miss(format!("a state of `{}` written as {value}", entity.id));
            return None;
        };
        let mut out = Vec::new();
        for text in wanted {
            out.push(self.value(entity, &text)?);
        }
        out.dedup();
        Some(Some(if out.len() == 1 {
            out.remove(0)
        } else {
            Value::Array(out)
        }))
    }

    /// One trigger, as one trigger node per entity it watches.
    fn trigger(&mut self, trigger: &Value) -> Vec<Value> {
        let kind = trigger
            .get("trigger")
            .or_else(|| trigger.get("platform"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if templated(trigger) {
            self.miss(format!(
                "its `{kind}` trigger uses a template, which Irori does not run"
            ));
            return Vec::new();
        }
        // A button or a doorbell: Home Assistant's event entity, whose state is when it last
        // happened and whose `event_type` is what happened. In Irori its value is what
        // happened, and each report is a new one.
        let events = kind == "state" && on_event_entities(trigger);
        for key in [
            "variables",
            "attribute",
            "value_template",
            "not_to",
            "not_from",
        ] {
            let allowed = events
                && match key {
                    "attribute" => trigger[key] == "event_type",
                    // Irori's trigger fires only while the entity is available.
                    "not_to" | "not_from" => only_unavailable(&trigger[key]),
                    _ => false,
                };
            if !allowed && trigger.get(key).is_some_and(|v| !v.is_null()) {
                self.miss(format!("its `{kind}` trigger's `{key}`"));
                return Vec::new();
            }
        }
        let hold = match duration(trigger.get("for").unwrap_or(&Value::Null)) {
            Ok(hold) => hold,
            Err(why) => {
                self.miss(format!("its `{kind}` trigger waits for {why}"));
                return Vec::new();
            }
        };
        match kind {
            "state" | "numeric_state" => {
                let Some(entity_ids) = texts(trigger.get("entity_id").unwrap_or(&Value::Null))
                else {
                    self.miss(format!("a `{kind}` trigger without an entity"));
                    return Vec::new();
                };
                let mut nodes = Vec::new();
                for ha in entity_ids {
                    let Some(entity) = self.entity(&ha) else {
                        continue;
                    };
                    let entity = entity.clone();
                    let mut node = json!({ "type": "state", "entity": entity.id });
                    if events && trigger.get("attribute").is_none_or(Value::is_null) {
                        // Its state is a time: a `to` or `from` on it is never the same twice.
                        for side in ["to", "from"] {
                            if trigger.get(side).is_some_and(|v| !v.is_null()) {
                                self.miss(format!(
                                    "a trigger on `{ha}` changing {side} a time: use its `event_type`"
                                ));
                                return Vec::new();
                            }
                        }
                    } else if kind == "state" {
                        let Some(to) = self.values(&entity, trigger.get("to")) else {
                            continue;
                        };
                        let Some(from) = self.values(&entity, trigger.get("from")) else {
                            continue;
                        };
                        if let Some(to) = to {
                            node["to"] = to;
                        }
                        if let Some(from) = from {
                            node["from"] = from;
                        }
                    } else {
                        for side in ["above", "below"] {
                            match trigger.get(side).filter(|v| !v.is_null()) {
                                None => {}
                                Some(level) => match number(level) {
                                    Some(level) => node[side] = json!(level),
                                    None => {
                                        self.miss(format!(
                                            "a `numeric_state` trigger compared with {level}"
                                        ));
                                        continue;
                                    }
                                },
                            }
                        }
                    }
                    if let Some(hold) = &hold {
                        node["for"] = json!(hold);
                    }
                    nodes.push(json!({ "type": "trigger", "trigger": node }));
                }
                nodes
            }
            "time" => {
                let at = texts(trigger.get("at").unwrap_or(&Value::Null));
                let weekday = match weekdays(trigger.get("weekday").unwrap_or(&Value::Null)) {
                    Ok(weekday) => weekday,
                    Err(why) => {
                        self.miss(format!("a time trigger on {why}"));
                        return Vec::new();
                    }
                };
                let Some(at) = at else {
                    self.miss("a time trigger at a time Irori cannot read");
                    return Vec::new();
                };
                let mut nodes = Vec::new();
                for at in at {
                    match time_of_day(&at) {
                        Some(at) => {
                            let mut node = json!({ "type": "time", "at": at });
                            if let Some(weekday) = &weekday {
                                node["weekday"] = weekday.clone();
                            }
                            nodes.push(json!({ "type": "trigger", "trigger": node }));
                        }
                        None => self.miss(format!(
                            "a time trigger at `{at}`: Irori does not support a time stored in an entity yet"
                        )),
                    }
                }
                nodes
            }
            "sun" => {
                let event = trigger["event"].as_str().unwrap_or("");
                if !["sunrise", "sunset"].contains(&event) {
                    self.miss(format!("a sun trigger at `{event}`"));
                    return Vec::new();
                }
                let mut node = json!({ "type": "sun", "event": event });
                match duration(trigger.get("offset").unwrap_or(&Value::Null)) {
                    Ok(Some(offset)) => node["offset"] = json!(offset),
                    Ok(None) => {}
                    Err(why) => {
                        self.miss(format!("a sun trigger moved by {why}"));
                        return Vec::new();
                    }
                }
                vec![json!({ "type": "trigger", "trigger": node })]
            }
            "homeassistant" if trigger["event"] == "start" => {
                vec![json!({ "type": "trigger", "trigger": { "type": "startup" } })]
            }
            "time_pattern" => match cron(trigger) {
                Ok(cron) => {
                    vec![json!({ "type": "trigger", "trigger": { "type": "time", "cron": cron } })]
                }
                Err(why) => {
                    self.miss(format!("a time pattern trigger {why}"));
                    Vec::new()
                }
            },
            "device" => {
                let domain = trigger["domain"].as_str().unwrap_or("");
                let event = trigger["type"].as_str().unwrap_or("");
                let Some(ha) = trigger["entity_id"].as_str() else {
                    self.miss(format!(
                        "a `{domain}` device trigger `{event}` on the whole device"
                    ));
                    return Vec::new();
                };
                let Some(entity) = self.entity(ha) else {
                    return Vec::new();
                };
                let entity = entity.clone();
                let to = match switched_trigger(domain, event) {
                    Some(Some(on)) => Some(json!(on)),
                    Some(None) => None,
                    None => {
                        self.miss(format!(
                            "Home Assistant's `{domain}` device trigger `{event}`"
                        ));
                        return Vec::new();
                    }
                };
                if to.is_some() && entity.capabilities.primary_shape() != Some(ValueShape::Bool) {
                    self.miss(format!(
                        "Home Assistant's `{domain}` device trigger `{event}`"
                    ));
                    return Vec::new();
                }
                let mut node = json!({ "type": "state", "entity": entity.id });
                if let Some(to) = to {
                    node["to"] = to;
                }
                if let Some(hold) = &hold {
                    node["for"] = json!(hold);
                }
                vec![json!({ "type": "trigger", "trigger": node })]
            }
            "" => {
                self.miss("a trigger Irori cannot read");
                Vec::new()
            }
            other => {
                self.miss(format!(
                    "Home Assistant's `{other}` trigger, which Irori flows do not have"
                ));
                Vec::new()
            }
        }
    }

    /// One condition, as Irori's.
    fn condition(&mut self, condition: &Value) -> Option<Value> {
        // A condition left out would make the flow do more than Home Assistant's automation
        // does, so one that can't come over always says why.
        let said = self.missing.len();
        let out = self.condition_of(condition);
        if out.is_none() && self.missing.len() == said {
            self.miss(format!(
                "a `{}` condition Irori cannot read",
                condition["condition"].as_str().unwrap_or("?")
            ));
        }
        out
    }

    fn condition_of(&mut self, condition: &Value) -> Option<Value> {
        // A template condition, written out or as a text on its own.
        let written = match condition {
            Value::String(text) => Some(text.as_str()),
            _ if condition["condition"] == "template" => condition["value_template"].as_str(),
            // A condition step written as a template on its own.
            _ => match condition["condition"].as_str() {
                Some(text) if templated(&condition["condition"]) => Some(text),
                _ => None,
            },
        };
        if let Some(text) = written {
            if condition.is_object()
                && unknown_key(
                    condition,
                    &["condition", "value_template", "alias", "enabled"],
                )
                .is_some()
            {
                self.miss("a template condition with more than its template");
                return None;
            }
            return self
                .template(text)
                .map(|expr| json!({ "type": "expr", "expr": expr }));
        }
        if templated(condition) {
            self.miss("a condition that is a template, which Irori does not run");
            return None;
        }
        let kind = condition["condition"].as_str().unwrap_or("");
        for key in ["attribute", "value_template", "for", "match"] {
            if condition.get(key).is_some_and(|v| !v.is_null())
                && !(key == "match" && condition[key] == "all")
            {
                self.miss(format!("a `{kind}` condition's `{key}`"));
                return None;
            }
        }
        match kind {
            "state" => {
                let entity_ids = texts(&condition["entity_id"]);
                let states = texts(&condition["state"]);
                let (Some(entity_ids), Some(states)) = (entity_ids, states) else {
                    self.miss("a state condition Irori cannot read");
                    return None;
                };
                let mut all = Vec::new();
                let mut read = true;
                for ha in entity_ids {
                    let Some(entity) = self.entity(&ha).cloned() else {
                        read = false;
                        continue;
                    };
                    let mut any = Vec::new();
                    for state in &states {
                        match self.value(&entity, state) {
                            Some(is) => {
                                any.push(json!({ "type": "state", "entity": entity.id, "is": is }))
                            }
                            None => read = false,
                        }
                    }
                    all.push(one_or(any, "any"));
                }
                read.then(|| one_or(all, "all"))
            }
            "numeric_state" => {
                let Some(entity_ids) = texts(&condition["entity_id"]).filter(|ids| !ids.is_empty())
                else {
                    self.miss("a `numeric_state` condition on no entity Irori can read");
                    return None;
                };
                let mut all = Vec::new();
                let mut read = true;
                for ha in entity_ids {
                    let Some(entity) = self.entity(&ha).cloned() else {
                        read = false;
                        continue;
                    };
                    let mut parts = Vec::new();
                    for (side, op) in [("above", ">"), ("below", "<")] {
                        if let Some(level) = condition.get(side).filter(|v| !v.is_null()) {
                            let Some(level) = number(level) else {
                                self.miss(format!(
                                    "a `numeric_state` condition compared with {level}"
                                ));
                                return None;
                            };
                            parts.push(format!("num('{}') {op} {level}", entity.id));
                        }
                    }
                    if parts.is_empty() {
                        self.miss("a `numeric_state` condition with no level");
                        return None;
                    }
                    all.push(json!({ "type": "expr", "expr": parts.join(" && ") }));
                }
                read.then(|| one_or(all, "all"))
            }
            "time" => {
                let mut out = json!({ "type": "time" });
                for side in ["after", "before"] {
                    if let Some(at) = condition.get(side).and_then(Value::as_str) {
                        let Some(at) = time_of_day(at) else {
                            self.miss(format!(
                                "a time condition {side} `{at}`: Irori does not support a time stored in an entity yet"
                            ));
                            return None;
                        };
                        out[side] = json!(at);
                    }
                }
                match weekdays(condition.get("weekday").unwrap_or(&Value::Null)) {
                    Ok(Some(days)) => out["weekday"] = days,
                    Ok(None) => {}
                    Err(why) => {
                        self.miss(format!("a time condition on {why}"));
                        return None;
                    }
                }
                Some(out)
            }
            "sun" => {
                // In Home Assistant both sides must hold, each on the same day: `after: sunset,
                // before: sunrise` is never true. One Irori sun condition with both is a window
                // that may wrap past midnight, so each side is its own condition.
                let mut sides = Vec::new();
                for side in ["after", "before"] {
                    let mut out = json!({ "type": "sun" });
                    if let Some(event) = condition.get(side).and_then(Value::as_str) {
                        if !["sunrise", "sunset"].contains(&event) {
                            self.miss(format!("a sun condition {side} `{event}`"));
                            return None;
                        }
                        out[side] = json!(event);
                    }
                    let key = format!("{side}_offset");
                    match duration(condition.get(&key).unwrap_or(&Value::Null)) {
                        Ok(Some(offset)) => out[&key] = json!(offset),
                        Ok(None) => {}
                        Err(why) => {
                            self.miss(format!("a sun condition moved by {why}"));
                            return None;
                        }
                    }
                    if out.get(side).is_some() {
                        sides.push(out);
                    } else if out.get(&key).is_some() {
                        self.miss(format!("a sun condition with `{key}` but no `{side}`"));
                        return None;
                    }
                }
                if sides.is_empty() {
                    self.miss("a sun condition with neither `after` nor `before`");
                    return None;
                }
                Some(one_or(sides, "all"))
            }
            "and" | "or" | "not" => {
                let inner = self.every(items(condition, &["conditions"]))?;
                if inner.is_empty() {
                    self.miss(format!("an empty `{kind}` condition"));
                    return None;
                }
                Some(match kind {
                    "and" => one_or(inner, "all"),
                    "or" => one_or(inner, "any"),
                    // None of them holds.
                    _ => json!({ "type": "not", "condition": one_or(inner, "any") }),
                })
            }
            "device" => {
                let domain = condition["domain"].as_str().unwrap_or("");
                let event = condition["type"].as_str().unwrap_or("");
                let on = switched_condition(domain, event);
                let (Some(Some(on)), Some(ha)) = (on, condition["entity_id"].as_str()) else {
                    self.miss(format!(
                        "Home Assistant's `{domain}` device condition `{event}`"
                    ));
                    return None;
                };
                let entity = self.entity(ha)?.clone();
                if entity.capabilities.primary_shape() != Some(ValueShape::Bool) {
                    self.miss(format!(
                        "Home Assistant's `{domain}` device condition `{event}`"
                    ));
                    return None;
                }
                Some(json!({ "type": "state", "entity": entity.id, "is": on }))
            }
            other => {
                self.miss(format!(
                    "Home Assistant's `{other}` condition, which Irori flows do not have"
                ));
                None
            }
        }
    }

    /// Actions in order, after `tails`: answers where the next one goes. Parts switched off are
    /// left out, and nothing after a stop is read.
    fn sequence(&mut self, actions: Vec<&Value>, mut tails: Vec<String>) -> Vec<String> {
        for action in actions {
            if self.skips(action) {
                continue;
            }
            if tails.is_empty() {
                // After a stop: Home Assistant never gets here either.
                break;
            }
            tails = self.action(action, tails);
        }
        tails
    }

    /// Steps that a condition step inside them ends without ending the run, as each of Home
    /// Assistant's nested sequences: that condition's `no` goes on with what follows them.
    fn block(&mut self, steps: Vec<&Value>, tails: Vec<String>) -> Vec<String> {
        let outer = self.exits.replace(Vec::new());
        let mut out = self.sequence(steps, tails);
        out.extend(std::mem::replace(&mut self.exits, outer).unwrap_or_default());
        out
    }

    /// Each condition that is switched on, or `None` when one can't come over: the rest are
    /// still read, so that every reason is said.
    fn every(&mut self, conditions: Vec<&Value>) -> Option<Vec<Value>> {
        let mut all = Some(Vec::new());
        for condition in conditions {
            if self.skips(condition) {
                continue;
            }
            match self.condition(condition) {
                Some(condition) => {
                    if let Some(all) = &mut all {
                        all.push(condition);
                    }
                }
                None => all = None,
            }
        }
        all
    }

    /// Conditions that must all hold (a `choose` option's, an `if`'s), as one.
    fn all_of(&mut self, conditions: Vec<&Value>) -> Option<Value> {
        let all = self.every(conditions)?;
        if all.is_empty() {
            self.miss("a choice with no conditions");
            return None;
        }
        Some(one_or(all, "all"))
    }

    /// `choose`: a switch, each option a case, its `default` the `else`. The options' paths
    /// meet again after it; one without a `default` goes straight on.
    fn choose(&mut self, action: &Value, tails: Vec<String>) -> Vec<String> {
        let mut options = items(action, &["choose"]);
        options.retain(|option| !self.skips(option));
        if options.is_empty() || options.len() > 16 {
            self.miss(format!(
                "a `choose` with {} options: Irori supports 1 to 16",
                options.len()
            ));
        }
        // An option whose conditions can't come over was said, so no flow is made: its steps,
        // and the other options, are still read for the report.
        let cases: Vec<Option<Value>> = options
            .iter()
            .map(|option| self.all_of(items(option, &["conditions"])))
            .collect();
        let switch = self.add("choose", json!({ "type": "switch", "cases": cases }));
        self.wire(&tails, &switch);
        let mut out = Vec::new();
        for (n, option) in options.iter().enumerate() {
            let port = vec![format!("{switch}:case_{}", n + 1)];
            out.extend(self.block(items(option, &["sequence"]), port));
        }
        let otherwise = vec![format!("{switch}:else")];
        match action.get("default").filter(|v| !v.is_null()) {
            Some(_) => out.extend(self.block(items(action, &["default"]), otherwise)),
            None => out.extend(otherwise),
        }
        out
    }

    /// `if`/`then`/`else`: a gate, `then` after its yes and `else` after its no.
    fn if_then(&mut self, action: &Value, tails: Vec<String>) -> Vec<String> {
        // One that can't come over was said, so no flow is made: both branches are still read.
        let condition = self.all_of(items(action, &["if"]));
        let gate = self.add("check", json!({ "type": "gate", "condition": condition }));
        self.wire(&tails, &gate);
        let mut out = self.block(items(action, &["then"]), vec![format!("{gate}:yes")]);
        let no = vec![format!("{gate}:no")];
        match action.get("else").filter(|v| !v.is_null()) {
            Some(_) => out.extend(self.block(items(action, &["else"]), no)),
            None => out.extend(no),
        }
        out
    }

    /// `parallel`: each branch starts at once, and the steps after it wait for all of them.
    fn parallel(&mut self, action: &Value, tails: Vec<String>) -> Vec<String> {
        let mut branches = items(action, &["parallel"]);
        branches.retain(|branch| !self.skips(branch));
        self.parallel += 1;
        let mut ends = Vec::new();
        for branch in branches {
            let steps = match branch.get("sequence") {
                Some(_) => items(branch, &["sequence"]),
                None => vec![branch],
            };
            let end = self.sequence(steps, tails.clone());
            // A branch whose paths split (a choice in it) meets itself again first, so the
            // join below counts it once.
            let end = if end.len() > 1 {
                let merged = self.add("merge", json!({ "type": "join", "mode": "first" }));
                self.wire(&end, &merged);
                vec![merged]
            } else {
                end
            };
            ends.extend(end);
        }
        self.parallel -= 1;
        if ends.len() < 2 {
            return ends;
        }
        // A branch that ends the automation (a wait with `continue_on_timeout: false` that times
        // out, a call that fails) never reaches the join, which then gives up through `timeout`.
        // That port is left unwired, so the run ends there, as Home Assistant's does once the
        // other branches are done. It is also where a branch longer than 7 days, the most a join
        // waits, ends the run.
        let join = self.add(
            "together",
            json!({ "type": "join", "mode": "all", "timeout": "7d" }),
        );
        self.wire(&ends, &join);
        vec![join]
    }

    /// Variables with fixed values, each a `set` step. One worked out by a template is refused
    /// in an action; the automation's own (`top`) are left out, and said only when read.
    fn variables(&mut self, variables: &Value, mut tails: Vec<String>, top: bool) -> Vec<String> {
        let Some(variables) = variables.as_object() else {
            self.miss(format!("variables written as {variables}"));
            return tails;
        };
        for (name, value) in variables {
            if templated(value) {
                if top {
                    self.templated_variables.insert(name.clone());
                } else {
                    self.miss(format!(
                        "the variable `{name}` is worked out by a template, which Irori does not run"
                    ));
                }
                continue;
            }
            if irori_types::ObjectId::try_from(name.as_str()).is_err() {
                self.miss(format!(
                    "the variable `{name}`: Irori supports only lowercase letters, digits and `_` in its name"
                ));
                continue;
            }
            let Some(expr) = literal(value) else {
                self.miss(format!(
                    "the variable `{name}` holds {value}: Irori supports a number, true or false, or text"
                ));
                continue;
            };
            self.fixed_variables.insert(name.clone(), value.clone());
            let id = self.add("var", json!({ "type": "set", "name": name, "expr": expr }));
            self.wire(&tails, &id);
            tails = vec![id];
        }
        tails
    }

    /// `wait_template`: a wait for its template to hold, as Home Assistant's goes on at once when
    /// it holds already. Without a `timeout` it waits 7 days, the most a wait can.
    fn wait_template(&mut self, action: &Value, tails: Vec<String>) -> Vec<String> {
        let keys = [
            "wait_template",
            "timeout",
            "continue_on_timeout",
            "alias",
            "enabled",
        ];
        if let Some(extra) = unknown_key(action, &keys) {
            self.miss(format!("a `wait_template` with `{extra}`"));
            return tails;
        }
        let Some(expr) = action["wait_template"]
            .as_str()
            .and_then(|text| self.template(text))
        else {
            if !action["wait_template"].is_string() {
                self.miss("a `wait_template` Irori cannot read");
            }
            return tails;
        };
        let timeout = match duration(action.get("timeout").unwrap_or(&Value::Null)) {
            Ok(Some(timeout)) if !timeout.starts_with('-') => timeout,
            Ok(_) => "7d".to_owned(),
            Err(why) => {
                self.miss(format!("a `wait_template` that times out after {why}"));
                return tails;
            }
        };
        let id = self.add(
            "until",
            json!({ "type": "wait", "until": { "type": "expr", "expr": expr }, "timeout": timeout }),
        );
        self.wire(&tails, &id);
        if action.get("continue_on_timeout") == Some(&Value::Bool(false)) {
            // Home Assistant stops there.
            vec![format!("{id}:matched")]
        } else {
            vec![format!("{id}:matched"), format!("{id}:timeout")]
        }
    }

    /// One action, after `tails`: answers where the next one goes.
    fn action(&mut self, action: &Value, tails: Vec<String>) -> Vec<String> {
        // A script waits for flows that call flows, whatever it is given.
        if let Some((service, name)) = action
            .get("action")
            .or_else(|| action.get("service"))
            .and_then(Value::as_str)
            .and_then(|service| Some((service, service.strip_prefix("script.")?)))
        {
            self.script(action, service, name);
            return tails;
        }
        // Steps that hold other steps: each part is read on its own.
        if action.get("choose").is_some() {
            return self.choose(action, tails);
        }
        if action.get("if").is_some() {
            return self.if_then(action, tails);
        }
        if action.get("parallel").is_some() {
            return self.parallel(action, tails);
        }
        if action.get("sequence").is_some() {
            return self.block(items(action, &["sequence"]), tails);
        }
        if let Some(variables) = action.get("variables") {
            return self.variables(variables, tails, false);
        }
        if action.get("wait_template").is_some() {
            return self.wait_template(action, tails);
        }
        // A condition step and a `wait_template` read their templates themselves.
        if templated(action)
            && action.get("condition").is_none()
            && action.get("wait_template").is_none()
        {
            self.miss("an action that uses a template, which Irori does not run");
            return tails;
        }
        if let Some(service) = action
            .get("action")
            .or_else(|| action.get("service"))
            .and_then(Value::as_str)
        {
            return self.call(action, service, tails);
        }
        if let Some(scene) = action.get("scene").and_then(Value::as_str) {
            let call = json!({ "action": "scene.turn_on", "target": { "entity_id": scene } });
            return self.call(&call, "scene.turn_on", tails);
        }
        if action.get("device_id").is_some() && action.get("domain").is_some() {
            let domain = action["domain"].as_str().unwrap_or("");
            let event = action["type"].as_str().unwrap_or("");
            let Some(ha) = action["entity_id"].as_str() else {
                self.miss(format!(
                    "a `{domain}` device action `{event}` on the whole device"
                ));
                return tails;
            };
            if !["turn_on", "turn_off", "toggle"].contains(&event) {
                self.miss(format!(
                    "Home Assistant's `{domain}` device action `{event}`"
                ));
                return tails;
            }
            // A setting beside it (a brightness, a colour) would be lost.
            if let Some(extra) = unknown_key(action, DEVICE_ACTION_KEYS) {
                self.miss(format!(
                    "the `{domain}` device action `{event}` with `{extra}`, which this import does not support yet"
                ));
                return tails;
            }
            let call = json!({ "target": { "entity_id": ha } });
            return self.call(&call, &format!("homeassistant.{event}"), tails);
        }
        if let Some(wait) = action.get("delay") {
            return match duration(wait) {
                Ok(Some(hold)) if !hold.starts_with('-') => {
                    let id = self.add("wait", json!({ "type": "delay", "for": hold }));
                    self.wire(&tails, &id);
                    vec![id]
                }
                Ok(_) => tails,
                Err(why) => {
                    self.miss(format!("a delay of {why}"));
                    tails
                }
            };
        }
        if self.parallel > 0 && (action.get("condition").is_some() || action.get("stop").is_some())
        {
            self.miss(
                "a `condition` or `stop` step inside `parallel`, which this import does not support yet",
            );
            return tails;
        }
        if action.get("condition").is_some() {
            let Some(condition) = self.condition(action) else {
                return tails;
            };
            let gate = self.add("check", json!({ "type": "gate", "condition": condition }));
            self.wire(&tails, &gate);
            if let Some(exits) = &mut self.exits {
                exits.push(format!("{gate}:no"));
            }
            return vec![format!("{gate}:yes")];
        }
        if let Some(stop) = action.get("stop") {
            let mut node = json!({ "type": "stop" });
            if let Some(reason) = stop.as_str().filter(|r| !r.trim().is_empty()) {
                node["reason"] = json!(clip(reason, 200));
            }
            let id = self.add("end", node);
            self.wire(&tails, &id);
            return Vec::new();
        }
        let what = action
            .as_object()
            .and_then(|map| {
                map.keys()
                    .find(|key| !["alias", "enabled", "continue_on_error"].contains(&key.as_str()))
            })
            .map_or("an action", String::as_str);
        if what == "repeat" {
            self.wait(
                Waits::ReusableFlows,
                "a repeat: it can be imported once flows can repeat steps",
            );
            // What it checks and does is read for the report only.
            let repeat = &action["repeat"];
            for key in ["while", "until"] {
                self.every(items(repeat, &[key]));
            }
            self.block(items(repeat, &["sequence"]), tails.clone());
            return tails;
        }
        self.miss(match what {
            "wait_for_trigger" => {
                format!("a `{what}`, which this import does not support yet")
            }
            other => format!("Home Assistant's `{other}` action, which Irori flows do not have"),
        });
        tails
    }

    /// A call to one of Home Assistant's scripts: `script.turn_on` on some, or `script.<name>`.
    /// Scripts come over as flows that other flows call, which Irori does not have yet.
    fn script(&mut self, action: &Value, service: &str, name: &str) {
        let scripts = if ["turn_on", "turn_off", "toggle"].contains(&name) {
            action
                .get("target")
                .and_then(|target| target.get("entity_id"))
                .or_else(|| action.get("entity_id"))
                .or_else(|| action.get("data").and_then(|data| data.get("entity_id")))
                .and_then(texts)
                .unwrap_or_default()
        } else {
            vec![service.to_owned()]
        };
        for script in &scripts {
            self.entities
                .insert(script.clone(), Match::Waiting(Waits::ReusableFlows));
        }
        let which: Vec<String> = scripts.iter().map(|s| format!("`{s}`")).collect();
        self.wait(
            Waits::ReusableFlows,
            if which.is_empty() {
                format!("`{service}`: scripts can be imported once a flow can call another flow")
            } else {
                format!(
                    "it runs the script {}: scripts can be imported once a flow can call another flow",
                    which.join(", ")
                )
            },
        );
    }

    /// A service call on each entity it targets, one after another.
    fn call(&mut self, action: &Value, service: &str, tails: Vec<String>) -> Vec<String> {
        let Some((domain, name)) = service.split_once('.') else {
            self.miss(format!("the action `{service}`"));
            return tails;
        };
        if let Some(extra) = unknown_key(action, CALL_KEYS) {
            self.miss(format!(
                "`{service}` with `{extra}`, which this import does not support yet"
            ));
            return tails;
        }
        if action.get("response_variable").is_some() {
            self.miss(format!("`{service}` keeps its answer in a variable"));
            return tails;
        }
        let target = action.get("target").cloned().unwrap_or(Value::Null);
        for key in ["device_id", "area_id", "floor_id", "label_id"] {
            if target.get(key).is_some_and(|v| !v.is_null()) {
                self.miss(format!(
                    "`{service}` on a whole {}: say which entities in Home Assistant first",
                    key.trim_end_matches("_id")
                ));
                return tails;
            }
        }
        // Home Assistant merges these; one name said twice would be one of them dropped.
        let mut data: Map<String, Value> = Map::new();
        for key in ["data", "service_data", "data_template"] {
            let Some(part) = action.get(key).filter(|v| !v.is_null()) else {
                continue;
            };
            let Some(part) = part.as_object() else {
                self.miss(format!("`{service}` with `{key}` written as {part}"));
                return tails;
            };
            for (name, value) in part {
                if data.insert(name.clone(), value.clone()).is_some() {
                    self.miss(format!("`{service}` that sets `{name}` twice"));
                    return tails;
                }
            }
        }
        let named = target
            .get("entity_id")
            .or_else(|| action.get("entity_id"))
            .cloned()
            .or_else(|| data.remove("entity_id"));
        data.remove("entity_id");
        let Some(entity_ids) = named.as_ref().and_then(texts).filter(|ids| !ids.is_empty()) else {
            self.miss(format!("`{service}` on no entity in particular"));
            return tails;
        };
        if entity_ids.iter().any(|id| id == "all") {
            self.miss(format!("`{service}` on every entity at once"));
            return tails;
        }
        let keeps_going = action.get("continue_on_error") == Some(&Value::Bool(true));
        let mut tails = tails;
        for ha in entity_ids {
            let Some(entity) = self.entity(&ha) else {
                continue;
            };
            let entity = entity.clone();
            let kind = entity.capabilities.kind();
            if domain == "light" && kind.domain() == "switch" {
                self.entities
                    .insert(ha.clone(), Match::Waiting(Waits::SwitchAsLight));
                self.wait(
                    Waits::SwitchAsLight,
                    format!(
                        "`{service}` on `{ha}`, which Irori has as a switch: it can be imported once a switch can be shown as a light"
                    ),
                );
                continue;
            }
            if domain != "homeassistant" && domain != kind.domain() {
                self.miss(format!(
                    "`{service}` on `{ha}`, which Irori has as a {}",
                    kind.domain()
                ));
                continue;
            }
            let Some(rule_service) = RuleService::of(kind, name) else {
                self.miss(format!(
                    "`{service}`: Irori cannot ask a {} to `{name}`",
                    kind.domain()
                ));
                continue;
            };
            let call_data = (!data.is_empty()).then(|| CallData(data.clone()));
            if let Err(why) = rule_service.validate_data(call_data.as_ref()) {
                self.miss(format!("`{service}`'s settings on `{ha}`: {why}"));
                continue;
            }
            let mut node = json!({ "type": "call", "service": rule_service, "entity": entity.id });
            if !data.is_empty() {
                node["data"] = Value::Object(data.clone());
            }
            let id = self.add("do", node);
            self.wire(&tails, &id);
            tails = if keeps_going {
                vec![id.clone(), format!("{id}:error")]
            } else {
                vec![id]
            };
        }
        tails
    }

    /// The automation's mode, as a flow's. `None` for the usual one, which says nothing.
    fn mode(&mut self, setup: &Value) -> Option<Value> {
        let most = setup.get("max").map_or(Some(10.0), number);
        match setup["mode"].as_str().unwrap_or("single") {
            "single" => None,
            "restart" => Some(json!("restart")),
            kind @ ("queued" | "parallel") => match most {
                Some(most) if (1.0..=32.0).contains(&most) => {
                    Some(json!({ "type": kind, "max": most as u8 }))
                }
                Some(most) if most > 32.0 => {
                    self.miss(format!("its `{kind}` mode with more than 32 runs at once"));
                    None
                }
                _ => {
                    self.miss(format!(
                        "its `{kind}` mode with a `max` of {}",
                        setup["max"]
                    ));
                    None
                }
            },
            other => {
                self.miss(format!("its `{other}` mode"));
                None
            }
        }
    }
}

/// Whether every entity `item` names is one of Home Assistant's event entities.
fn on_event_entities(item: &Value) -> bool {
    texts(item.get("entity_id").unwrap_or(&Value::Null))
        .is_some_and(|ids| !ids.is_empty() && ids.iter().all(|id| id.starts_with("event.")))
}

/// Whether a `not_to` or `not_from` names only `unavailable` and `unknown`.
fn only_unavailable(value: &Value) -> bool {
    texts(value).is_some_and(|states| {
        states
            .iter()
            .all(|state| state == "unavailable" || state == "unknown")
    })
}

/// A fixed value as an expression: a number, true or false, or text.
fn literal(value: &Value) -> Option<String> {
    match value {
        Value::Bool(on) => Some(on.to_string()),
        Value::Number(n) => n.as_f64().filter(|n| n.is_finite()).map(|n| n.to_string()),
        Value::String(text) => Some(format!(
            "'{}'",
            text.replace('\\', "\\\\").replace('\'', "\\'")
        )),
        _ => None,
    }
}

/// `items` as one condition: the one, or all/any of them.
fn one_or(mut items: Vec<Value>, combine: &str) -> Value {
    if items.len() == 1 {
        items.remove(0)
    } else {
        json!({ "type": combine, "conditions": items })
    }
}

/// A binary sensor's device trigger types, each class's turned-on type then its turned-off one,
/// as Home Assistant pairs them (`binary_sensor/device_trigger.py`, `ENTITY_TRIGGERS`). Not
/// guessed from the names: a lock sensor is on when it's *unlocked*, so `not_locked` is its
/// turned-on type.
const BINARY_SENSOR_TRIGGERS: &[(&str, &str)] = &[
    ("bat_low", "not_bat_low"),
    ("charging", "not_charging"),
    ("co", "no_co"),
    ("cold", "not_cold"),
    ("connected", "not_connected"),
    ("opened", "not_opened"),
    ("gas", "no_gas"),
    ("glass_break", "no_glass_break"),
    ("hot", "not_hot"),
    ("light", "no_light"),
    ("not_locked", "locked"),
    ("moist", "not_moist"),
    ("motion", "no_motion"),
    ("moving", "not_moving"),
    ("occupied", "not_occupied"),
    ("plugged_in", "not_plugged_in"),
    ("powered", "not_powered"),
    ("present", "not_present"),
    ("problem", "no_problem"),
    ("running", "not_running"),
    ("unsafe", "not_unsafe"),
    ("smoke", "no_smoke"),
    ("sound", "no_sound"),
    ("update", "no_update"),
    ("tampered", "not_tampered"),
    ("vibration", "no_vibration"),
    ("turned_on", "turned_off"),
];

/// A binary sensor's device condition types that hold while it's on, and those that hold while
/// it's off (`binary_sensor/device_condition.py`, `IS_ON` and `IS_OFF`).
const BINARY_SENSOR_IS_ON: &[&str] = &[
    "is_bat_low",
    "is_charging",
    "is_co",
    "is_cold",
    "is_connected",
    "is_gas",
    "is_glass_break",
    "is_hot",
    "is_light",
    "is_not_locked",
    "is_moist",
    "is_motion",
    "is_moving",
    "is_occupied",
    "is_open",
    "is_plugged_in",
    "is_powered",
    "is_present",
    "is_problem",
    "is_running",
    "is_smoke",
    "is_sound",
    "is_tampered",
    "is_update",
    "is_unsafe",
    "is_vibration",
    "is_on",
];
const BINARY_SENSOR_IS_OFF: &[&str] = &[
    "is_not_bat_low",
    "is_not_charging",
    "is_not_cold",
    "is_not_connected",
    "is_not_hot",
    "is_locked",
    "is_not_moist",
    "is_not_moving",
    "is_not_occupied",
    "is_not_open",
    "is_not_plugged_in",
    "is_not_powered",
    "is_not_present",
    "is_not_tampered",
    "is_not_unsafe",
    "is_no_co",
    "is_no_gas",
    "is_no_glass_break",
    "is_no_light",
    "is_no_motion",
    "is_no_problem",
    "is_not_running",
    "is_no_smoke",
    "is_no_sound",
    "is_no_update",
    "is_no_vibration",
    "is_off",
];

/// What a device trigger watches for: turning on (`Some(true)`), off (`Some(false)`), or any
/// change (`None`). `None` outside for a type Home Assistant doesn't have, which is refused.
fn switched_trigger(domain: &str, event: &str) -> Option<Option<bool>> {
    if event == "changed_states" {
        return Some(None);
    }
    if domain == "binary_sensor" {
        return BINARY_SENSOR_TRIGGERS.iter().find_map(|(on, off)| {
            (event == *on)
                .then_some(Some(true))
                .or_else(|| (event == *off).then_some(Some(false)))
        });
    }
    match event {
        "turned_on" => Some(Some(true)),
        "turned_off" => Some(Some(false)),
        _ => None,
    }
}

/// Whether a device condition holds while its entity is on (`Some(true)`) or off, or `None` for
/// a type Home Assistant doesn't have, which is refused.
fn switched_condition(domain: &str, event: &str) -> Option<Option<bool>> {
    let (on, off): (&[&str], &[&str]) = if domain == "binary_sensor" {
        (BINARY_SENSOR_IS_ON, BINARY_SENSOR_IS_OFF)
    } else {
        (&["is_on"], &["is_off"])
    };
    if on.contains(&event) {
        Some(Some(true))
    } else if off.contains(&event) {
        Some(Some(false))
    } else {
        None
    }
}

/// A `time_pattern` trigger as a cron, when it fires on whole minutes.
fn cron(trigger: &Value) -> Result<String, String> {
    let field = |key: &str| -> Result<Option<String>, String> {
        match trigger.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(n)) => Ok(Some(n.to_string())),
            Some(Value::String(text)) => {
                let text = text.trim();
                if text == "*" {
                    Ok(Some("*".to_owned()))
                } else if let Some(every) = text.strip_prefix('/') {
                    every
                        .parse::<u32>()
                        .map(|n| Some(format!("*/{n}")))
                        .map_err(|_| format!("with {key} `{text}`"))
                } else {
                    text.parse::<u32>()
                        .map(|n| Some(n.to_string()))
                        .map_err(|_| format!("with {key} `{text}`"))
                }
            }
            Some(other) => Err(format!("with {key} {other}")),
        }
    };
    let hours = field("hours")?;
    let mut minutes = field("minutes")?;
    let mut seconds = field("seconds")?;
    // Home Assistant's own rule: a larger unit given puts the smaller ones at zero.
    if minutes.is_none() && hours.is_some() {
        minutes = Some("0".to_owned());
    }
    if seconds.is_none() && minutes.is_some() {
        seconds = Some("0".to_owned());
    }
    if seconds.as_deref() != Some("0") {
        return Err("that fires on seconds, which Irori's time triggers do not".to_owned());
    }
    Ok(format!(
        "{} {} * * *",
        minutes.as_deref().unwrap_or("*"),
        hours.as_deref().unwrap_or("*")
    ))
}

#[cfg(test)]
mod tests;
