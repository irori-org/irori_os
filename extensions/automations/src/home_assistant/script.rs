//! Home Assistant's scripts as flows other flows run (issue #149, `docs/specs/flows.md` §8).
//!
//! A script becomes a callable flow: it starts at a `called` trigger, and its fields are the
//! inputs. An automation that runs scripts is brought over with them, each script before
//! what runs it, all or nothing. A script brought over before is run as it is.

use std::collections::{BTreeMap, BTreeSet};

use irori_flow_types::{Flow, InputKind, ROUND};
use irori_types::{ObjectId, RuleId};
use serde_json::{Map, Value, json};

use super::template::Ty;
use super::{
    Build, CALL_KEYS, Home, Listed, Match, NotTranslated, Reason, Report, enabled, free_id, items,
    literal, templated, texts, translate_reporting, unknown_key,
};

/// What Home Assistant answered about each script asked for, by its `entity_id`.
pub type Setups = BTreeMap<String, Result<Value, String>>;

/// The scripts in the Home Assistant extension's list. `None` from one too old to list them.
pub fn listed(list: &Value) -> Option<Vec<Listed>> {
    use serde::Deserialize;
    Some(
        list["scripts"]
            .as_array()?
            .iter()
            .filter_map(|script| Listed::deserialize(script).ok())
            .collect(),
    )
}

/// The scripts a `script.…` action runs: the one its service is named after (by its key, which
/// a renamed script keeps), or those `script.turn_on` targets. Names no script has are left as
/// they are.
fn run_by(action: &Value, scripts: &[Listed]) -> Vec<Result<Listed, String>> {
    let Some(name) = service_of(action).and_then(|service| service.strip_prefix("script.")) else {
        return Vec::new();
    };
    if name == "turn_on" {
        return targets(action)
            .into_iter()
            .map(|id| {
                let found = scripts.iter().find(|script| script.entity_id == id);
                found.cloned().ok_or(id)
            })
            .collect();
    }
    let found = scripts
        .iter()
        .find(|script| script.id.as_deref() == Some(name))
        // One whose key could not be read: reading its setup says so.
        .or_else(|| {
            let named = format!("script.{name}");
            scripts
                .iter()
                .find(|script| script.id.is_none() && script.entity_id == named)
        });
    vec![found.cloned().ok_or_else(|| format!("script.{name}"))]
}

fn service_of(action: &Value) -> Option<&str> {
    action
        .get("action")
        .or_else(|| action.get("service"))
        .and_then(Value::as_str)
}

/// The entities `script.turn_on` names.
fn targets(action: &Value) -> Vec<String> {
    action
        .get("target")
        .and_then(|target| target.get("entity_id"))
        .or_else(|| action.get("entity_id"))
        .or_else(|| action.get("data").and_then(|data| data.get("entity_id")))
        .and_then(texts)
        .unwrap_or_default()
}

/// Every script a setup runs, wherever in it, each once. One in a part switched off is left out.
pub fn scripts_in(setup: &Value, scripts: &[Listed]) -> Vec<Listed> {
    fn walk(value: &Value, scripts: &[Listed], out: &mut Vec<Listed>) {
        match value {
            Value::Array(all) => all.iter().for_each(|one| walk(one, scripts, out)),
            Value::Object(map) => {
                if enabled(value) == Some(false) {
                    return;
                }
                for script in run_by(value, scripts).into_iter().flatten() {
                    if !out.iter().any(|s| s.entity_id == script.entity_id) {
                        out.push(script);
                    }
                }
                map.values().for_each(|one| walk(one, scripts, out));
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(setup, scripts, &mut out);
    out
}

/// A script something runs: the flow it is, or why it can't be one.
#[derive(Debug, Clone, Default)]
struct Callee {
    flow: Option<Flow>,
    /// Made now, so it has to be saved too.
    new: bool,
    /// The scripts it runs itself.
    uses: BTreeSet<String>,
    report: Report,
    /// The `unique_id`s of the held entities it uses.
    held: BTreeSet<String>,
}

impl Callee {
    fn refused(why: impl Into<String>) -> Self {
        Self {
            report: Report {
                reasons: vec![Reason {
                    why: why.into(),
                    device: false,
                }],
                ..Report::default()
            },
            ..Self::default()
        }
    }
}

/// The scripts what is being translated may run.
#[derive(Debug, Default)]
pub struct Scripts {
    /// Home Assistant's scripts; `None` when its extension is too old to list them.
    listed: Option<Vec<Listed>>,
    made: BTreeMap<String, Callee>,
}

/// What an automation or a script is brought over with.
#[derive(Debug)]
pub struct Import<'a> {
    pub home: &'a Home<'a>,
    /// The Home Assistant extension's list.
    pub list: &'a Value,
    /// The setups of the scripts it runs, near or far.
    pub setups: &'a Setups,
    /// The flows there are already.
    pub saved: Vec<&'a Flow>,
}

impl Import<'_> {
    /// Translates `subject`, and first every script it runs that isn't a flow yet. Answers the
    /// flows to save, each after those it runs and `subject`'s own last.
    pub fn translate(
        &self,
        subject: &Listed,
        setup: &Value,
        taken: impl Fn(&RuleId) -> bool,
    ) -> (Result<Vec<Flow>, NotTranslated>, Report) {
        let mut scripts = Scripts {
            listed: listed(self.list),
            made: BTreeMap::new(),
        };
        let mut ids = BTreeSet::new();
        let mut free = |entity_id: &str| {
            let id = free_id(entity_id, |id| taken(id) || ids.contains(id))?;
            ids.insert(id.clone());
            Ok::<_, String>(id)
        };
        let id = match free(&subject.entity_id) {
            Ok(id) => id,
            Err(why) => {
                let report = Callee::refused(why.clone()).report;
                return (Err(NotTranslated::Untranslatable(vec![why])), report);
            }
        };
        let mut path = vec![subject.entity_id.clone()];
        self.make_run_by(setup, &mut scripts, &mut path, &mut free);
        let (result, report) = translate_reporting(setup, subject, id, self.home, &scripts);
        let flows = result.map(|(flow, uses)| {
            let mut flows = Vec::new();
            gather(&uses, &scripts, &mut BTreeSet::new(), &mut flows);
            flows.push(flow);
            flows
        });
        (flows, report)
    }

    /// Makes every script `setup` runs. `path` is the scripts that led here.
    fn make_run_by(
        &self,
        setup: &Value,
        scripts: &mut Scripts,
        path: &mut Vec<String>,
        free: &mut dyn FnMut(&str) -> Result<RuleId, String>,
    ) {
        let run = scripts_in(setup, scripts.listed.as_deref().unwrap_or_default());
        for script in run {
            if scripts.made.contains_key(&script.entity_id) {
                continue;
            }
            // Refused in what runs it, and so in every script of the ring.
            if let Some(at) = path.iter().position(|id| *id == script.entity_id) {
                let ring = path[at..].join(" → ");
                scripts.made.insert(
                    script.entity_id.clone(),
                    Callee::refused(format!(
                        "scripts that run each other in a ring: {ring} → {}",
                        script.entity_id
                    )),
                );
                continue;
            }
            let callee = self.make(&script, scripts, path, free);
            scripts.made.insert(script.entity_id.clone(), callee);
        }
    }

    fn make(
        &self,
        script: &Listed,
        scripts: &mut Scripts,
        path: &mut Vec<String>,
        free: &mut dyn FnMut(&str) -> Result<RuleId, String>,
    ) -> Callee {
        let saved = super::twin_of(self.saved.iter().copied(), script);
        if let Some(flow) = saved.and_then(|id| self.saved.iter().find(|flow| flow.id == id)) {
            let mut callee = Callee {
                flow: Some((*flow).clone()),
                ..Callee::default()
            };
            if !flow.enabled {
                callee.report.notes.push(format!(
                    "its flow `{}` is off: turn it on, or the step that runs it fails",
                    flow.id
                ));
            }
            return callee;
        }
        let setup = match self.setups.get(&script.entity_id) {
            Some(Ok(setup)) => setup,
            Some(Err(why)) => return Callee::refused(why.clone()),
            None => return Callee::refused("its configuration was not read"),
        };
        path.push(script.entity_id.clone());
        self.make_run_by(setup, scripts, path, free);
        path.pop();
        let id = match free(&script.entity_id) {
            Ok(id) => id,
            Err(why) => return Callee::refused(why),
        };
        let (result, report) = translate_reporting(setup, script, id, self.home, scripts);
        let mut callee = Callee {
            new: true,
            held: report.held.clone(),
            report,
            ..Callee::default()
        };
        if let Ok((flow, uses)) = result {
            callee.flow = Some(flow);
            callee.uses = uses;
        }
        callee
    }
}

/// The flows made now for `uses` and what those run, each after what it runs.
fn gather(
    uses: &BTreeSet<String>,
    scripts: &Scripts,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<Flow>,
) {
    for id in uses {
        let Some(callee) = scripts.made.get(id) else {
            continue;
        };
        if !callee.new || !seen.insert(id.clone()) {
            continue;
        }
        gather(&callee.uses, scripts, seen, out);
        out.extend(callee.flow.clone());
    }
}

/// Something said about a script, with which one it is: the one it was first said about.
fn of_script(ha: &str, said: String) -> String {
    if said.starts_with("the script `") {
        said
    } else {
        format!("the script `{ha}`: {said}")
    }
}

/// Whether steps take time: a run of them can still be going when something else happens.
pub(super) fn takes_time(nodes: &Map<String, Value>) -> bool {
    nodes.values().any(|node| {
        matches!(
            node["type"].as_str(),
            Some("delay" | "wait" | "run" | "join")
        )
    })
}

/// Whether a run of these steps can still be going when the caller's next step runs. A call
/// waits for the device's answer, if only for a moment.
fn can_be_cut(nodes: &Map<String, Value>) -> bool {
    takes_time(nodes) || nodes.values().any(|node| node["type"] == "call")
}

/// A field's type, from the control Home Assistant shows for it, else from its default or its
/// example. Text when nothing says.
fn field_kind(field: &Value) -> InputKind {
    if let Some(selector) = field["selector"].as_object() {
        return if selector.contains_key("number") || selector.contains_key("color_temp") {
            InputKind::Number
        } else if selector.contains_key("boolean") {
            InputKind::Bool
        } else {
            InputKind::Text
        };
    }
    [&field["default"], &field["example"]]
        .into_iter()
        .find_map(kind_of)
        .unwrap_or(InputKind::Text)
}

fn kind_of(value: &Value) -> Option<InputKind> {
    [InputKind::Number, InputKind::Bool, InputKind::Text]
        .into_iter()
        .find(|kind| kind.fits(value))
}

fn blank(kind: InputKind) -> Value {
    match kind {
        InputKind::Text => json!(""),
        InputKind::Number => json!(0),
        InputKind::Bool => json!(false),
    }
}

impl Build<'_, '_> {
    /// A script's fields and its own variables, before its steps are read. A variable a field
    /// has too is only what the script falls back to when it isn't given one.
    pub(super) fn fields(&mut self, setup: &Value, tails: Vec<String>) -> Vec<String> {
        let mut variables = setup["variables"].as_object().cloned().unwrap_or_default();
        for (name, field) in setup["fields"].as_object().into_iter().flatten() {
            if name == ROUND || super::repeat::is_counter(name) {
                self.miss(format!(
                    "the field `{name}`: Irori uses this name itself, so rename it in Home Assistant first"
                ));
                continue;
            }
            if ObjectId::try_from(name.as_str()).is_err() {
                self.miss(format!(
                    "the field `{name}`: Irori supports only lowercase letters, digits and `_` in its name"
                ));
                continue;
            }
            let own = variables.remove(name);
            let kind = match &own {
                Some(own) if field.get("selector").is_none() => kind_of(own),
                _ => None,
            }
            .unwrap_or_else(|| field_kind(field));
            self.fixed_variables.insert(name.clone(), blank(kind));
            self.inputs.insert(name.clone(), (kind, own));
        }
        self.variables(&Value::Object(variables), tails, true)
    }

    /// The script's fields as a callable flow's inputs. A default is what the script itself
    /// falls back to. The `default` a field is given in Home Assistant is not one: it only fills
    /// in the form there, and a call that leaves the field out goes without it.
    pub(super) fn callable(&mut self) -> Value {
        let steps = Value::Object(self.nodes.clone()).to_string();
        let mut inputs = Map::new();
        for (name, (kind, own)) in std::mem::take(&mut self.inputs) {
            let read = steps.contains(&format!("var('{name}')"));
            let default = match own {
                Some(own) if literal(&own).is_some() && !templated(&own) => Some(own),
                // Nothing reads it, so whatever it is does nothing.
                _ if !read => Some(blank(kind)),
                Some(_) => None,
                None if self.read_bare.contains(&name) => None,
                None => match self.fallbacks.get(&name).map(Vec::as_slice) {
                    Some([first, rest @ ..]) if rest.iter().all(|other| other == first) => {
                        Some(first.clone())
                    }
                    _ => None,
                },
            };
            let input = match default {
                Some(default) => json!({ "type": kind, "default": default }),
                None => json!(kind),
            };
            inputs.insert(name, input);
        }
        json!({ "inputs": inputs })
    }

    /// `script.<name>`, which waits for the script to end, or `script.turn_on`, which doesn't: a
    /// `run` step of the flow the script is, in line or on a path of its own.
    pub(super) fn script(
        &mut self,
        action: &Value,
        service: &str,
        mut tails: Vec<String>,
    ) -> Vec<String> {
        if matches!(service, "script.turn_off" | "script.toggle") {
            self.miss(format!(
                "`{service}`: a flow cannot stop a run that something else started"
            ));
            return tails;
        }
        if service == "script.reload" {
            self.miss("`script.reload`, which reloads Home Assistant's own scripts");
            return tails;
        }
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
        let Some(mut data) = self.settings(action, service) else {
            return tails;
        };
        let waits = service != "script.turn_on";
        if waits {
            // Home Assistant hands a target to the script as one more variable.
            if action.get("target").is_some_and(|v| !v.is_null()) || !action["entity_id"].is_null()
            {
                self.miss(format!("`{service}` with a target"));
                return tails;
            }
        } else {
            if self.on_a_group(action, service) {
                return tails;
            }
            let extra = data
                .keys()
                .find(|key| !["variables", "entity_id"].contains(&key.as_str()))
                .cloned();
            data = match data.remove("variables") {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(variables)) => variables,
                Some(other) => {
                    self.miss(format!("`{service}` with `variables` written as {other}"));
                    return tails;
                }
            };
            if let Some(extra) = extra {
                self.miss(format!(
                    "`{service}` with `{extra}` directly in its data: Home Assistant takes a \
                     script's values only under `variables`"
                ));
                return tails;
            }
        }
        let Some(listed) = &self.scripts.listed else {
            for named in run_by(action, &[]).into_iter().filter_map(Result::err) {
                self.entities.insert(named, Match::NotImported);
            }
            self.miss(
                "it runs a script: update the Home Assistant extension, which does not read scripts yet",
            );
            return tails;
        };
        let run = run_by(action, listed);
        if run.is_empty() {
            self.miss(format!("`{service}` on no script in particular"));
        }
        let keeps_going = action.get("continue_on_error") == Some(&Value::Bool(true));
        for script in run {
            let script = match script {
                Ok(script) => script.entity_id,
                Err(named) => {
                    self.miss(format!("Home Assistant has no script `{named}`"));
                    self.entities.insert(named, Match::NotImported);
                    continue;
                }
            };
            let Some(flow) = self.callee(&script) else {
                continue;
            };
            let steps = serde_json::to_value(&flow).unwrap_or_default();
            let steps = steps["nodes"].as_object();
            let slow = steps.is_some_and(takes_time);
            if !waits && slow && self.script {
                self.miss(format!(
                    "a script that starts `{script}` with `script.turn_on` and goes on: in Irori, \
                     whatever runs this one would wait for both"
                ));
                continue;
            }
            let Some(inputs) = self.given(&script, &flow, &data) else {
                continue;
            };
            let mut node = json!({ "type": "run", "flow": flow.id });
            if !inputs.is_empty() {
                node["inputs"] = Value::Object(inputs);
            }
            let id = self.add("run", node);
            self.wire(&tails, &id);
            if waits {
                tails = vec![id.clone()];
                if keeps_going {
                    tails.push(format!("{id}:error"));
                }
            } else {
                self.aside |= steps.is_some_and(can_be_cut);
                if slow {
                    self.note(format!(
                        "it starts the script `{script}` and does not wait for it, but in Irori its run \
                         lasts until the script ends: a trigger in that time follows the flow's mode \
                         (`single` ignores it)"
                    ));
                }
            }
        }
        tails
    }

    /// The flow the script `ha` is, with what was found on the way said here too.
    fn callee(&mut self, ha: &str) -> Option<Flow> {
        let callee = self.scripts.made.get(ha)?.clone();
        for (entity, found) in callee.report.entities {
            self.entities.entry(entity).or_insert(found);
        }
        for note in callee.report.notes {
            self.note(of_script(ha, note));
        }
        let Some(flow) = callee.flow else {
            self.held.extend(callee.held);
            for reason in callee.report.reasons {
                let why = of_script(ha, reason.why);
                if reason.device {
                    self.said_for_held.insert(why.clone());
                }
                self.miss(why);
            }
            return None;
        };
        self.entities
            .insert(ha.to_owned(), Match::Matched(flow.id.to_string()));
        self.uses.insert(ha.to_owned());
        Some(flow)
    }

    /// What a script is given, as its flow's inputs. `None`, and why said, when a value can't
    /// come over, or the script would go without one it reads.
    fn given(
        &mut self,
        ha: &str,
        flow: &Flow,
        data: &Map<String, Value>,
    ) -> Option<Map<String, Value>> {
        let said = self.missing.len();
        let Some(callable) = &flow.callable else {
            self.miss(format!(
                "it runs the script `{ha}`, whose flow `{}` other flows can no longer run",
                flow.id
            ));
            return None;
        };
        let mut inputs = Map::new();
        for (name, value) in data {
            let Some(kind) = callable
                .inputs
                .iter()
                .find(|(input, _)| input.as_str() == name)
                .map(|(_, input)| input.kind())
            else {
                self.miss(format!(
                    "it gives the script `{ha}` `{name}`, which is not one of the script's fields"
                ));
                continue;
            };
            let input = match value {
                Value::String(text) if templated(value) => {
                    let Some((expr, ty)) = self.typed(text) else {
                        continue;
                    };
                    let fits = matches!(
                        (kind, ty),
                        (InputKind::Text, Ty::Text)
                            | (InputKind::Number, Ty::Num)
                            | (InputKind::Bool, Ty::Bool)
                    );
                    fits.then(|| json!({ "expr": expr }))
                }
                _ => kind.fits(value).then(|| value.clone()),
            };
            match input {
                Some(input) => {
                    inputs.insert(name.clone(), input);
                }
                None => self.miss(format!(
                    "it gives the script `{ha}` {value} as `{name}`, which has to be {}",
                    kind.words()
                )),
            }
        }
        for (name, input) in &callable.inputs {
            if input.default().is_none() && !data.contains_key(name.as_str()) {
                self.miss(format!(
                    "it runs the script `{ha}` without `{}`, which the script reads",
                    name.as_str()
                ));
            }
        }
        (self.missing.len() == said).then_some(inputs)
    }
}

/// A script's steps.
pub(super) fn steps(setup: &Value) -> Vec<&Value> {
    items(setup, &["sequence"])
}
