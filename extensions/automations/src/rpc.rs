//! What the page asks (`docs/specs/flows.md` §8).

use irori_flow_types::api::{
    Armed, Backtest, FlowDetail, FlowSummary, Holding, Live, Owner, Problem, Saved, Severity,
    TestRequest, Timeline,
};
use irori_flow_types::trace::{RunRecord, TestKind};
use std::collections::{BTreeMap, BTreeSet};

use irori_flow_types::{Flow, Node, NodeId, Trigger};
use irori_flows::engine::next_moment;
use irori_flows::{sim, validate};
use irori_protocol::engine::{AppRequest, Caller};
use irori_types::{ContextId, RuleId, Timestamp, UserId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{HISTORY_CAP, Service, a_day_before, brief, history, home_assistant, now};

/// Who is asking, as far as it matters to what they may touch: the home's own owner, or a
/// regular user and the flows that are theirs (`docs/specs/access.md` §4).
#[derive(Debug, Clone)]
pub struct Who {
    owner: bool,
    user: Option<UserId>,
}

impl Who {
    /// A regular user who is saving, or testing, is what flows and runs say they did.
    fn by(&self) -> Option<UserId> {
        if self.owner { None } else { self.user.clone() }
    }

    fn is(&self, owner: Option<&UserId>) -> bool {
        self.owner || (self.user.is_some() && self.user.as_ref() == owner)
    }
}

/// What a question is about, which is what decides how a person who isn't the owner may ask it.
/// Every question the engine takes has a row here; a test fails for one that does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum About {
    /// Nothing of anybody's: the clock.
    Nothing,
    /// Flows, any number of them: a person is given their own.
    Listing,
    /// The flow named by `id`: if it exists it has to be theirs, and answers as no flow if not.
    Flow,
    /// The flow in `flow`, which may be new: if its id is taken by somebody else's, it is taken.
    Draft,
    /// A suggestion, a dry run or a backtest for the flow named by `id`, or for a new one, with
    /// the flow itself in `flow`: both ids have to be theirs or nobody's. What a draft may read
    /// is what its owner can reach, and a draft takes the owner of the flow whose id it carries;
    /// one carrying somebody else's id would read as them.
    Proposal,
    /// Runs going now, of the flow named by `id` or of every flow: a person's own.
    Runs,
    /// The run named by `run_id`: it has to be a run of theirs.
    Run,
}

const QUESTIONS: &[(&str, About)] = &[
    ("flows.list", About::Listing),
    ("flow.brief", About::Flow),
    ("flows.get", About::Flow),
    ("flows.validate", About::Draft),
    ("flow.source", About::Flow),
    ("flows.propose", About::Proposal),
    ("flows.save", About::Draft),
    ("flows.enable", About::Flow),
    ("flows.delete", About::Flow),
    ("versions.list", About::Flow),
    ("versions.get", About::Flow),
    ("versions.restore", About::Flow),
    ("runs.list", About::Flow),
    ("runs.get", About::Flow),
    ("runs.active", About::Runs),
    ("runs.cancel", About::Run),
    ("tests.get", About::Flow),
    ("tests.save", About::Flow),
    ("live", About::Flow),
    ("nearmiss.list", About::Flow),
    ("timeline", About::Flow),
    ("test", About::Proposal),
    ("backtest", About::Proposal),
    ("clock.next", About::Nothing),
    ("clock.holds", About::Nothing),
];

fn about(method: &str) -> Option<About> {
    QUESTIONS
        .iter()
        .find(|(name, _)| *name == method)
        .map(|(_, about)| *about)
}

/// Works out who is asking, and where they stand if they are a regular user.
async fn who_asks(service: &mut Service, caller: &Caller) -> Result<Who, String> {
    if caller.owner {
        return Ok(Who {
            owner: true,
            user: caller.user.clone(),
        });
    }
    let Some(user) = caller.user.clone() else {
        return Err("sign in to use Automations".to_owned());
    };
    // Where they stand now, not where they stood when they last asked: their rooms may have
    // changed since (and the engine is told when they do, but this is the answer that counts).
    service.learn(&user).await;
    match service.people.get(&user) {
        Some(standing) if standing.here => Ok(Who {
            owner: false,
            user: Some(user),
        }),
        Some(_) => Err("you are not in the home any more".to_owned()),
        None => Err("what you can reach could not be told just now".to_owned()),
    }
}

/// Whether the flow named in `named` is the asker's. `taken` is for a flow that may be new: its
/// name is free unless anything of that name is kept, a file that doesn't read or what a deleted
/// flow left behind, and then it is taken. Otherwise the flow has to be there and be theirs: one
/// that is somebody else's, one that was deleted and one that never was all answer the same way.
fn theirs(service: &Service, who: &Who, named: Option<&Value>, taken: bool) -> Result<(), String> {
    let Some(id) = named
        .and_then(Value::as_str)
        .and_then(|id| RuleId::try_from(id).ok())
    else {
        // Not a flow id: the question fails by itself, reading it.
        return Ok(());
    };
    match service.store.flow(&id) {
        Some(flow) if who.is(flow.owner.as_ref()) => Ok(()),
        Some(_) => Err(not_free(&id, taken)),
        None if taken && !service.store.knows(&id) => Ok(()),
        None => Err(not_free(&id, taken)),
    }
}

fn not_free(id: &RuleId, taken: bool) -> String {
    if taken {
        format!("a flow named `{id}` already exists; use a different name")
    } else {
        format!("there is no flow `{id}`")
    }
}

/// A person gets to ask about their own flows and runs, and nothing else's.
fn allowed(service: &Service, who: &Who, method: &str, raw: &Value) -> Result<(), String> {
    let Some(about) = about(method) else {
        return Err(format!("the Automations engine has no `{method}`"));
    };
    if who.owner {
        return Ok(());
    }
    match about {
        About::Nothing | About::Listing => Ok(()),
        About::Flow | About::Runs => theirs(service, who, raw.get("id"), false),
        About::Draft => theirs(service, who, raw.pointer("/flow/id"), true),
        About::Proposal => {
            // A suggestion is about a flow that is there. A dry run or a backtest of a draft may
            // be about one that is not saved yet: the draft carries its name.
            let drafted =
                method != "flows.propose" && raw.get("flow").is_some_and(|flow| !flow.is_null());
            theirs(service, who, raw.get("id"), drafted)?;
            theirs(service, who, raw.pointer("/flow/id"), true)
        }
        About::Run => {
            let run = raw
                .get("run_id")
                .and_then(Value::as_str)
                .and_then(|run| ContextId::try_from(run).ok());
            let flow = run.and_then(|run| {
                service
                    .engine
                    .active(None)
                    .into_iter()
                    .find(|active| active.record.run_id == run)
                    .map(|active| active.record.flow_id)
            });
            match flow {
                Some(flow) => theirs(service, who, Some(&json!(flow)), false)
                    .map_err(|_| "that run is not going".to_owned()),
                None => Ok(()),
            }
        }
    }
}

/// Whose a flow is, once saved: a new one is the asker's, if they are a regular user; one that
/// is there keeps its owner, whoever saves it. Never what the page said. The same goes for the
/// Home Assistant automation it was brought over from: only bringing one over sets that.
fn stamped(service: &Service, who: &Who, flow: &mut Flow) {
    let existing = service.store.flow(&flow.id);
    flow.owner = match existing {
        Some(existing) => existing.owner.clone(),
        None => who.by(),
    };
    flow.home_assistant = existing.and_then(|existing| existing.home_assistant.clone());
    // One brought over is turned on only by handing its twin over (`twin`): a save, a version
    // put back or the assistant leave it as it was.
    if let Some(existing) = existing
        && existing.automation_twin().is_some()
    {
        flow.enabled = existing.enabled;
    }
}

fn params<T: DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|e| format!("the request did not make sense: {e}"))
}

fn answer(value: impl serde::Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

#[derive(Deserialize)]
struct ById {
    id: RuleId,
}

#[derive(Deserialize)]
struct WithFlow {
    flow: Value,
}

/// How far a new node sits from the one before it, the same spacing the canvas uses.
const NODE_ACROSS: f64 = 280.0;
/// And down, when several new nodes arrive together.
const NODE_DOWN: f64 = 170.0;

/// A suggestion that is not a flow, or not this flow. Nothing is written.
fn not_suggested(message: impl Into<String>) -> Value {
    json!({
        "ok": false,
        "problems": [{ "severity": "error", "message": message.into() }],
    })
}

/// Checks a suggestion for `id` and hands back the flow to draw, or why not.
///
/// The saved flow's on/off switch is kept, and so are the positions of nodes that
/// remain and the names of their groups. A node the suggestion adds is placed to
/// the right of the rightmost one. The file is not touched.
///
/// Without an `id` the flow is a new one the editor has not saved: there is nothing to keep, so
/// the nodes are laid out left to right along their wires, and the editor names it on Save.
fn propose(service: &Service, who: &Who, raw: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Suggested {
        id: Option<RuleId>,
        flow: Value,
    }
    let Suggested { id, flow } = params(raw)?;
    let saved = match &id {
        Some(id) => Some(
            service
                .store
                .flow(id)
                .cloned()
                .ok_or_else(|| format!("there is no flow `{id}`"))?,
        ),
        None => None,
    };
    let Value::Object(mut object) = flow else {
        return answer(not_suggested("a suggestion has to be a JSON object"));
    };
    object.remove("layout");
    object.remove("groups");
    object.remove("enabled");
    object.remove("owner");
    object.remove("home_assistant");
    match &id {
        Some(id) => {
            object.entry("id").or_insert_with(|| json!(id));
        }
        None => {
            object.entry("id").or_insert_with(|| json!("new_flow"));
        }
    }
    let parsed = match draft(Value::Object(object)) {
        Ok(flow) => flow,
        Err(problem) => return answer(json!({ "ok": false, "problems": [problem] })),
    };
    if let Some(id) = &id
        && parsed.id != *id
    {
        return answer(not_suggested(format!(
            "this chat is about `{id}`; keep that id"
        )));
    }
    let mut flow = parsed;
    match &saved {
        Some(saved) => lay(saved, &mut flow),
        None => arrange(&mut flow),
    }
    stamped(service, who, &mut flow);
    let problems = service.problems(&flow);
    let ok = problems.iter().all(|problem| !problem.is_error());
    if ok {
        answer(json!({ "ok": true, "flow": flow, "problems": problems }))
    } else {
        answer(json!({ "ok": false, "problems": problems }))
    }
}

/// Places a new flow's nodes in columns by how far along the wires they are, so a flow with
/// no saved layout reads left to right.
fn arrange(flow: &mut Flow) {
    let mut depth: BTreeMap<_, usize> = flow.nodes.keys().map(|id| (id.clone(), 0)).collect();
    // A wire back round a circle doesn't put the step it leads to further along.
    let back = wires_back(flow);
    // As many passes as there are nodes settle every chain; a loop stops there.
    for _ in 0..flow.nodes.len() {
        let mut moved = false;
        for (_, wire) in flow
            .wires
            .iter()
            .enumerate()
            .filter(|(n, _)| !back.contains(n))
        {
            let Some(from) = depth.get(&wire.from.node).copied() else {
                continue;
            };
            if let Some(to) = depth.get_mut(&wire.to)
                && *to <= from
                && from < flow.nodes.len()
            {
                *to = from + 1;
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    let mut rows: BTreeMap<usize, f64> = BTreeMap::new();
    flow.layout = depth
        .into_iter()
        .map(|(id, column)| {
            let row = rows.entry(column).or_insert(0.0);
            let at = [60.0 + column as f64 * NODE_ACROSS, 80.0 + *row];
            *row += NODE_DOWN;
            (id, at)
        })
        .collect();
}

/// The wires that lead back to a step already on the way to them, by their place in the list,
/// following each wire once from the steps nothing leads into.
fn wires_back(flow: &Flow) -> BTreeSet<usize> {
    let mut out: BTreeMap<&NodeId, Vec<(usize, &NodeId)>> = BTreeMap::new();
    let mut reached: BTreeSet<&NodeId> = BTreeSet::new();
    for (n, wire) in flow.wires.iter().enumerate() {
        out.entry(&wire.from.node).or_default().push((n, &wire.to));
        reached.insert(&wire.to);
    }
    let first = flow.nodes.keys().filter(|id| !reached.contains(id));
    let mut back = BTreeSet::new();
    let mut done: BTreeSet<&NodeId> = BTreeSet::new();
    for start in first.chain(flow.nodes.keys()) {
        if done.contains(start) {
            continue;
        }
        // The way here, each step with how many of its wires were followed.
        let mut way: Vec<(&NodeId, usize)> = vec![(start, 0)];
        while let Some((node, followed)) = way.last_mut() {
            let node = *node;
            let next = out
                .get(node)
                .and_then(|wires| wires.get(*followed))
                .copied();
            *followed += 1;
            match next {
                None => {
                    done.insert(node);
                    way.pop();
                }
                Some((n, to)) if way.iter().any(|(on, _)| *on == to) => {
                    back.insert(n);
                }
                Some((_, to)) if !done.contains(to) => way.push((to, 0)),
                Some(_) => {}
            }
        }
    }
    back
}

/// Copies the saved flow's switch, positions and group names onto a suggestion.
fn lay(saved: &Flow, flow: &mut Flow) {
    flow.enabled = saved.enabled;
    flow.groups = saved
        .groups
        .iter()
        .filter(|(id, _)| flow.nodes.contains_key(*id))
        .map(|(id, name)| (id.clone(), name.clone()))
        .collect();
    let mut layout = BTreeMap::new();
    let mut right = 0.0_f64;
    for (id, at) in &saved.layout {
        if flow.nodes.contains_key(id) {
            layout.insert(id.clone(), *at);
            right = right.max(at[0]);
        }
    }
    let mut down = 0.0_f64;
    for id in flow.nodes.keys() {
        if layout.contains_key(id) {
            continue;
        }
        layout.insert(id.clone(), [right + NODE_ACROSS, down]);
        down += NODE_DOWN;
    }
    flow.layout = layout;
}

/// A draft from the page: a flow, or the reason it isn't one yet, as a problem the page shows.
fn draft(value: Value) -> Result<Flow, Problem> {
    serde_json::from_value::<Flow>(value).map_err(|error| Problem {
        severity: Severity::Error,
        node: None,
        wire: None,
        field: None,
        message: error.to_string(),
    })
}

/// Answers one question from the page, for whoever the core says asked it.
pub async fn handle(
    service: &mut Service,
    caller: &Caller,
    method: &str,
    raw: Value,
) -> Result<Value, String> {
    let who = who_asks(service, caller).await?;
    allowed(service, &who, method, &raw)?;
    // The page is looking at flows: what it is told about Home Assistant's automations is
    // brought up to date beside this answer, for the next one.
    if who.owner && matches!(method, "flows.list" | "flows.get" | "flows.validate") {
        crate::conflicts::refresh(service);
    }
    ask(service, &who, method, raw).await
}

async fn ask(service: &mut Service, who: &Who, method: &str, raw: Value) -> Result<Value, String> {
    match method {
        "flows.list" => {
            let mut listing = json!({
                "flows": list(service, who),
                // Files that couldn't be read are the home's to look at.
                "file_problems": if who.owner {
                    service.store.problems().iter().map(|p| json!({
                        "file": p.file, "reason": p.reason,
                    })).collect::<Vec<_>>()
                } else {
                    Vec::new()
                },
            });
            // Said only in a home with the Home Assistant extension (or its devices), so the
            // page can offer its automations and tell whose flows these are. A home without it
            // is answered exactly as it was.
            if home_assistant(service) {
                listing["home_assistant"] = json!(true);
            }
            answer(listing)
        }
        // One flow written out for the assistant. The core never opens the flow file.
        "flow.brief" => {
            #[derive(Deserialize)]
            struct Brief {
                id: RuleId,
                /// How long it may be, in characters.
                #[serde(default)]
                budget: Option<usize>,
            }
            let Brief { id, budget } = params(raw)?;
            let flow = service
                .store
                .flow(&id)
                .cloned()
                .ok_or_else(|| format!("there is no flow `{id}`"))?;
            let problems = service.problems(&flow);
            let view = service.view(flow.owner.as_ref())?;
            let armed = service
                .engine
                .armed()
                .remove(&id)
                .map(|(armed, _)| armed)
                .unwrap_or(Armed::Disabled);
            let mut involved = validate::watched(&flow, view.registry);
            involved.extend(flow.nodes.values().filter_map(|node| match node {
                Node::Call { entity, .. } => Some(entity.clone()),
                _ => None,
            }));
            let going = service
                .engine
                .active(Some(&id))
                .into_iter()
                .next()
                .map(|run| run.record);
            let kept = service.store.runs(&id);
            let near_misses = service.store.near_misses(&id);
            let text = brief::write(
                &brief::Picture {
                    flow: &flow,
                    armed: &armed,
                    problems: &problems,
                    registry: view.registry,
                    states: &view.states(service.engine.states()),
                    involved: involved.into_iter().filter(|id| view.sees(id)).collect(),
                    going: going.as_ref(),
                    last: kept.iter().find(|run| run.test.is_none()),
                    ran_as_test: !kept.is_empty(),
                    near_misses: &near_misses,
                },
                budget.unwrap_or(brief::BUDGET),
            );
            answer(json!({
                "text": text,
                "name": flow.name,
                "enabled": flow.enabled,
                "problems": problems.len(),
            }))
        }
        "flows.get" => {
            let ById { id } = params(raw)?;
            let flow = service
                .store
                .flow(&id)
                .cloned()
                .ok_or_else(|| format!("there is no flow `{id}`"))?;
            let armed = service
                .engine
                .armed()
                .remove(&id)
                .map(|(armed, _)| armed)
                .unwrap_or(Armed::Disabled);
            answer(FlowDetail {
                version: flow.version(),
                problems: warned(service, who, &flow),
                armed,
                flow,
            })
        }
        "flows.validate" => {
            let WithFlow { flow } = params(raw)?;
            answer(match draft(flow) {
                Ok(mut flow) => {
                    stamped(service, who, &mut flow);
                    warned(service, who, &flow)
                }
                Err(problem) => vec![problem],
            })
        }
        // The saved flow, without where it is drawn, for the assistant to read and rewrite.
        // The core never opens the file.
        "flow.source" => {
            let ById { id } = params(raw)?;
            let flow = service
                .store
                .flow(&id)
                .cloned()
                .ok_or_else(|| format!("there is no flow `{id}`"))?;
            let mut value = serde_json::to_value(&flow).map_err(|error| error.to_string())?;
            if let Some(object) = value.as_object_mut() {
                object.remove("layout");
                object.remove("groups");
                object.remove("enabled");
                object.remove("owner");
            }
            answer(json!({ "flow": value }))
        }
        // A suggestion for the canvas. Checked the same way as a save, and not written.
        "flows.propose" => propose(service, who, raw),
        "flows.save" => {
            let WithFlow { flow } = params(raw)?;
            let mut flow = draft(flow).map_err(|problem| problem.message)?;
            stamped(service, who, &mut flow);
            service.store.save(&flow, now(), who.by().as_ref())?;
            service.arm();
            answer(Saved {
                version: flow.version(),
                problems: warned(service, who, &flow),
            })
        }
        "flows.enable" => {
            #[derive(Deserialize)]
            struct Enable {
                id: RuleId,
                enabled: bool,
            }
            let Enable { id, enabled } = params(raw)?;
            let mut flow = service
                .store
                .flow(&id)
                .cloned()
                .ok_or_else(|| format!("there is no flow `{id}`"))?;
            flow.enabled = enabled;
            service.store.save(&flow, now(), who.by().as_ref())?;
            service.arm();
            answer(Value::Null)
        }
        "flows.delete" => {
            let ById { id } = params(raw)?;
            service.store.delete(&id)?;
            service.arm();
            answer(Value::Null)
        }
        "versions.list" => {
            let ById { id } = params(raw)?;
            answer(service.store.versions(&id))
        }
        "versions.get" | "versions.restore" => {
            #[derive(Deserialize)]
            struct Which {
                id: RuleId,
                version: String,
            }
            let Which { id, version } = params(raw)?;
            let entry = service
                .store
                .version(&id, &version)
                .ok_or_else(|| format!("`{id}` has no version {version}"))?;
            if method == "versions.get" {
                return answer(entry);
            }
            let mut flow = entry
                .flow
                .ok_or_else(|| "that version's definition was not kept".to_owned())?;
            // What the old definition said of its owner is not what this one's is.
            stamped(service, who, &mut flow);
            service.store.save(&flow, now(), who.by().as_ref())?;
            service.arm();
            answer(Saved {
                version: flow.version(),
                problems: warned(service, who, &flow),
            })
        }
        "runs.list" => {
            let ById { id } = params(raw)?;
            let mut runs: Vec<_> = service
                .engine
                .active(Some(&id))
                .into_iter()
                .map(|run| run.record.summary())
                .collect();
            runs.extend(service.store.runs(&id).iter().map(RunRecord::summary));
            answer(runs)
        }
        "runs.get" => {
            #[derive(Deserialize)]
            struct Which {
                id: RuleId,
                run_id: ContextId,
            }
            let Which { id, run_id } = params(raw)?;
            answer(find_run(service, &id, &run_id).ok_or("that run is not kept any more")?)
        }
        "runs.active" => {
            #[derive(Deserialize)]
            struct Maybe {
                #[serde(default)]
                id: Option<RuleId>,
            }
            let Maybe { id } = params(raw)?;
            let mut running = service.engine.active(id.as_ref());
            if !who.owner {
                running.retain(|run| {
                    service
                        .store
                        .flow(&run.record.flow_id)
                        .is_some_and(|flow| who.is(flow.owner.as_ref()))
                });
            }
            answer(running)
        }
        "runs.cancel" => {
            #[derive(Deserialize)]
            struct Which {
                run_id: ContextId,
            }
            let Which { run_id } = params(raw)?;
            let cancelled = service.engine.cancel(&run_id, now());
            service.apply_effects();
            answer(cancelled)
        }
        "tests.get" => {
            let ById { id } = params(raw)?;
            answer(service.store.test_settings(&id))
        }
        "tests.save" => {
            #[derive(Deserialize)]
            struct Settings {
                id: RuleId,
                settings: Value,
            }
            let Settings { id, settings } = params(raw)?;
            // Only for a flow there is: nothing would ever clean up after one there isn't.
            if service.store.flow(&id).is_none() {
                return Err(format!("there is no flow `{id}`"));
            }
            service.store.keep_test_settings(&id, &settings)?;
            answer(json!({}))
        }
        "live" => {
            #[derive(Deserialize)]
            struct Since {
                id: RuleId,
                #[serde(default)]
                after: Option<Timestamp>,
            }
            /// Most runs one answer brings: the canvas plays them, and more would only queue up.
            const MOST: usize = 5;
            let Since { id, after } = params(raw)?;
            let now = now();
            let newer = |at: &Timestamp| after.is_none_or(|after| *at > after);
            // With nothing to go on, what already happened is history, not news.
            let (runs, near_misses) = if after.is_none() {
                (Vec::new(), Vec::new())
            } else {
                let mut runs: Vec<RunRecord> = service
                    .store
                    .runs(&id)
                    .into_iter()
                    .filter(|run| run.finished_at.as_ref().is_some_and(newer))
                    .take(MOST)
                    .collect();
                runs.reverse();
                let mut misses: Vec<_> = service
                    .store
                    .near_misses(&id)
                    .into_iter()
                    .filter(|miss| newer(&miss.at))
                    .take(MOST)
                    .collect();
                misses.reverse();
                (runs, misses)
            };
            let holding = service
                .engine
                .holding(&id)
                .into_iter()
                .map(|(node, until)| Holding { node, until })
                .collect();
            answer(Live {
                now,
                runs,
                near_misses,
                holding,
            })
        }
        "nearmiss.list" => {
            let ById { id } = params(raw)?;
            answer(service.store.near_misses(&id))
        }
        "timeline" => {
            #[derive(Deserialize)]
            struct Window {
                id: RuleId,
                from: Timestamp,
                to: Timestamp,
            }
            let Window { id, from, to } = params(raw)?;
            let flow = service.flow_or_draft(&id, None)?;
            let mut changes: Vec<_> = history(service, &flow, &[], from)
                .await?
                .into_values()
                .flatten()
                .filter(|state| state.last_updated <= to)
                .collect();
            changes.sort_by_key(|state| state.last_updated);
            let in_window = |at: Timestamp| at >= from && at <= to;
            answer(Timeline {
                from,
                to,
                changes,
                near_misses: service
                    .store
                    .near_misses(&id)
                    .into_iter()
                    .filter(|miss| in_window(miss.at))
                    .collect(),
                runs: service
                    .store
                    .runs(&id)
                    .iter()
                    .filter(|run| in_window(run.started_at))
                    .map(RunRecord::summary)
                    .collect(),
            })
        }
        "test" => {
            let request: TestRequest = params(raw)?;
            let at = now();
            if request.dry {
                let mut flow = service.flow_or_draft(&request.id, request.flow)?;
                stamped(service, who, &mut flow);
                // What it can read is what its owner has, however the draft was written.
                let states = service
                    .view(flow.owner.as_ref())?
                    .states(service.engine.states());
                // The flows it runs run dry with it.
                let callees = service.callees_of(&flow);
                answer(sim::dry_run_with(
                    &flow,
                    &request.trigger,
                    states,
                    &request.overrides,
                    service.engine.place().cloned(),
                    at,
                    sim::With {
                        callees: &callees,
                        inputs: request.inputs,
                    },
                )?)
            } else {
                let run_id = service
                    .engine
                    .fire_with(
                        &request.id,
                        &request.trigger,
                        Some(TestKind::Live),
                        who.by(),
                        request.inputs,
                        at,
                    )?
                    .ok_or("the flow's mode did not start a run: a run is already active")?;
                service.apply_effects();
                answer(find_run(service, &request.id, &run_id).ok_or("the run went missing")?)
            }
        }
        "backtest" => {
            #[derive(Deserialize)]
            struct Ask {
                id: RuleId,
                #[serde(default)]
                flow: Option<Value>,
            }
            let Ask { id, flow } = params(raw)?;
            let flow = match flow {
                Some(flow) => {
                    let mut flow = draft(flow).map_err(|problem| problem.message)?;
                    stamped(service, who, &mut flow);
                    flow
                }
                None => service.flow_or_draft(&id, None)?,
            };
            let to = now();
            let window = a_day_before(to);
            let callees = service.callees_of(&flow);
            let history = history(service, &flow, &callees, window).await?;
            let states = service
                .view(flow.owner.as_ref())?
                .states(service.engine.states());
            // An entity the core kept its most changes for may reach back less than a day; the
            // backtest only covers as far back as every entity does.
            // History only reaches back as far as the core has been keeping it, and an entity
            // the core kept its most changes for reaches back less than a day: the backtest
            // covers only what every entity covers.
            let capped = history
                .values()
                .filter(|states| states.len() >= HISTORY_CAP)
                .filter_map(|states| states.first().map(|state| state.last_updated))
                .max();
            let kept_since = history
                .values()
                .filter_map(|states| states.first().map(|state| state.last_updated))
                .min();
            let from = [Some(window), capped, kept_since]
                .into_iter()
                .flatten()
                .max()
                .unwrap_or(window);
            let (would, changes) = sim::backtest_with(
                &flow,
                &history,
                &states,
                service.engine.place().cloned(),
                to,
                &callees,
            );
            answer(Backtest {
                from,
                to,
                would: would
                    .into_iter()
                    .filter(|run| run.started_at >= from)
                    .collect(),
                did: service
                    .store
                    .runs(&id)
                    .iter()
                    .filter(|run| run.started_at >= from && run.test.is_none())
                    .map(RunRecord::summary)
                    .collect(),
                changes,
            })
        }
        "clock.next" => {
            #[derive(Deserialize)]
            struct Ask {
                trigger: Value,
            }
            let Ask { trigger } = params(raw)?;
            answer(clock_next(service, trigger))
        }
        "clock.holds" => {
            #[derive(Deserialize)]
            struct Ask {
                conditions: Vec<Value>,
            }
            let Ask { conditions } = params(raw)?;
            answer(clock_holds(service, conditions))
        }
        other => Err(format!("the Automations engine has no `{other}`")),
    }
}

/// Finishes a question about Home Assistant's automations once Home Assistant has answered
/// (`home_assistant::start` asked it): lists them with the flows brought over from them, or
/// brings one over, switched off. Nothing in Home Assistant changes either way.
pub fn finish_fetched(service: &mut Service, fetched: home_assistant::Fetched) {
    use home_assistant::Fetched;
    match fetched {
        Fetched::List {
            request,
            list,
            twins,
        } => {
            let switched_off = switched_off(service, &twins);
            let answer = list.map(|list| {
                let row = |automation: home_assistant::Listed| {
                    let flow = home_assistant::twin_of(service.store.flows(), &automation);
                    let mut row = json!({
                        "entity_id": automation.entity_id,
                        "name": automation.name,
                        "on": automation.on,
                        "readable": automation.id.is_some(),
                    });
                    if let Some(flow) = flow {
                        row["flow"] = json!(flow);
                    }
                    row
                };
                let automations: Vec<Value> =
                    home_assistant::listed(&list).into_iter().map(row).collect();
                let scripts: Vec<Value> = home_assistant::script::listed(&list)
                    .unwrap_or_default()
                    .into_iter()
                    .map(row)
                    .collect();
                json!({
                    "automations": automations,
                    "scripts": scripts,
                    "switched_off": switched_off,
                })
            });
            request.answer(answer);
        }
        Fetched::HandedOver {
            request,
            flow,
            entity_id,
            answer,
        } => crate::twin::handed_over(service, request, flow, entity_id, answer),
        Fetched::GaveBack {
            request,
            done,
            answer,
        } => {
            service.automations_there.changed();
            crate::twin::gave_back(request, done, answer);
        }
        Fetched::Acting {
            acting,
            copies,
            changes,
        } => crate::conflicts::learned(service, acting, copies, changes),
        Fetched::Twins { twins, looking } => {
            if looking {
                let was = service.home_assistant_here;
                service.home_assistant_here = twins.is_ok();
                match (was, service.home_assistant_here) {
                    // Read once it's seen, so the first page opened has the warnings.
                    (false, true) => crate::conflicts::refresh(service),
                    (true, false) => service.automations_there.forget(),
                    _ => {}
                }
            }
            match twins {
                // Looking only puts things right the first time it finds the extension.
                Ok(twins) if !looking || !service.twins_reconciled => {
                    service.twins_reconciled = true;
                    switched_off(service, &twins);
                }
                Ok(_) => {}
                Err(_) if looking => {}
                Err(why) => tracing::warn!(%why, "could not read what Irori switched off"),
            }
        }
        Fetched::Setup {
            request,
            list,
            automation,
            setup,
            scripts,
            asked,
        } => {
            let read = Read {
                list,
                subject: automation,
                setup,
                scripts,
            };
            let result = if request.method == home_assistant::CHECK {
                check(service, &read)
            } else {
                bring_over(service, &read, asked)
            };
            request.answer(Ok(result));
        }
    }
}

/// What Irori switched off in Home Assistant, each with the flow it's the twin of. One whose
/// flow is gone or off is asked back: its flow was deleted or turned off while the Home
/// Assistant extension couldn't be asked, or its file was edited by hand.
fn switched_off(service: &Service, twins: &Value) -> Vec<Value> {
    let underway: Vec<&str> = service
        .twins_underway
        .iter()
        .filter_map(|id| service.store.flow(id))
        .filter_map(|flow| flow.home_assistant.as_ref())
        .map(|twin| twin.entity_id.as_str())
        .collect();
    twins["twins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|held| {
            let entity_id = held["entity_id"].as_str()?;
            let flow = service.store.flows().find(|flow| {
                flow.enabled
                    && flow
                        .home_assistant
                        .as_ref()
                        .is_some_and(|twin| twin.entity_id == entity_id)
            });
            let releasing = held["releasing"].as_bool().unwrap_or(false);
            if flow.is_none() && !releasing && !underway.contains(&entity_id) {
                crate::twin::give_back(service, entity_id.to_owned(), None, Value::Null);
            }
            let mut row = json!({
                "entity_id": entity_id,
                "name": held["name"].as_str().unwrap_or(entity_id),
                "waiting": releasing || flow.is_none(),
            });
            if let Some(flow) = flow {
                row["flow"] = json!(flow.id);
            }
            Some(row)
        })
        .collect()
}

/// The owner's Restore or Forget beside one Irori switched off. Restore turns off the flows
/// that are its twin's first, so the two never both run, then asks for it back; Forget only
/// takes it off the list, for one they switched back on in Home Assistant themselves.
pub fn restore_or_forget(service: &mut Service, request: AppRequest) {
    let Some(entity_id) = request.params["entity_id"].as_str().map(str::to_owned) else {
        request.answer(Err("say which automation: `entity_id`".to_owned()));
        return;
    };
    if !home_assistant(service) {
        request.answer(Err("this home has no Home Assistant".to_owned()));
        return;
    }
    if request.method == home_assistant::FORGET {
        let client = service.client.clone();
        let fetched = service.fetched_tx.clone();
        tokio::spawn(async move {
            let bridge = irori_types::ExtensionId::try_from("homeassistant").expect("an id");
            let answer = client
                .ask_extension(bridge, "twin.forget", json!({ "entity_id": entity_id }))
                .await
                .map_err(|why| why.to_string());
            match answer {
                Ok(_) => {
                    let _ = fetched.send(home_assistant::Fetched::GaveBack {
                        request: Some(request),
                        done: Value::Null,
                        answer: Ok(json!({})),
                    });
                }
                Err(why) => request.answer(Err(why)),
            }
        });
        return;
    }
    let underway = service.twins_underway.iter().any(|id| {
        service
            .store
            .flow(id)
            .and_then(|flow| flow.home_assistant.as_ref())
            .is_some_and(|twin| twin.entity_id == entity_id)
    });
    if underway {
        request.answer(Err(
            "a request to Home Assistant about this automation is still in progress; try again shortly"
                .to_owned(),
        ));
        return;
    }
    let turned_off: Vec<Flow> = service
        .store
        .flows()
        .filter(|flow| {
            flow.enabled
                && flow
                    .home_assistant
                    .as_ref()
                    .is_some_and(|twin| twin.entity_id == entity_id)
        })
        .cloned()
        .map(|mut flow| {
            flow.enabled = false;
            flow
        })
        .collect();
    for flow in &turned_off {
        if let Err(why) = service.store.save(flow, now(), None) {
            request.answer(Err(why));
            return;
        }
    }
    if !turned_off.is_empty() {
        service.arm();
    }
    let done = json!({ "turned_off": turned_off.iter().map(|f| &f.id).collect::<Vec<_>>() });
    crate::twin::give_back(service, entity_id, Some(request), done);
}

/// What Home Assistant answered about one automation or script, to translate it from.
struct Read {
    list: Value,
    subject: home_assistant::Listed,
    setup: Result<Value, String>,
    /// The setups of the scripts it runs.
    scripts: home_assistant::script::Setups,
}

impl Read {
    /// Translates it, with the scripts it runs that aren't flows yet, and checks each flow
    /// against the home as one saved from the page is: one that couldn't run here isn't brought
    /// over. Answers the flows to save, its own last, and every reason there are none.
    fn translate(
        &self,
        service: &Service,
        setup: &Value,
    ) -> (
        Result<Vec<Flow>, home_assistant::NotTranslated>,
        home_assistant::Report,
    ) {
        let home =
            home_assistant::Home::new(&service.registry, home_assistant::brought(&self.list));
        let import = home_assistant::script::Import {
            home: &home,
            list: &self.list,
            setups: &self.scripts,
            saved: service.store.flows().collect(),
        };
        let (result, mut report) = import.translate(&self.subject, setup, |id| {
            service.store.flow(id).is_some() || service.store.knows(id)
        });
        let mut flows = match result {
            Ok(flows) => flows,
            Err(why) => return (Err(why), report),
        };
        flows.iter_mut().for_each(arrange);
        // Those it runs first, so what is wrong is said where it is.
        for flow in &flows {
            let errors: Vec<String> = service
                .problems_beside(flow, &flows)
                .into_iter()
                .filter(Problem::is_error)
                .map(|problem| match &flow.home_assistant {
                    Some(twin) if twin.entity_id != self.subject.entity_id => {
                        format!("the script `{}`: {}", twin.entity_id, problem.message)
                    }
                    _ => problem.message,
                })
                .collect();
            if !errors.is_empty() {
                report.reasons = errors
                    .iter()
                    .map(|why| home_assistant::Reason {
                        why: why.clone(),
                        device: false,
                    })
                    .collect();
                return (
                    Err(home_assistant::NotTranslated::Untranslatable(errors)),
                    report,
                );
            }
        }
        (Ok(flows), report)
    }
}

/// Translates one automation or script as bringing it over would, and writes nothing. The
/// answer says how it stands (`status`):
///
/// - `added`: a flow was brought over from it before (`flow`);
/// - `ready`: it would come over as it is;
/// - `needs_devices`: it would, once the devices it uses are added;
/// - `refused`: something in it can't be done by a flow yet;
/// - `unreadable`: Home Assistant keeps no setup of it, or it could not be read.
///
/// With every reason (`reasons`), what to know about one that is `ready` (`notes`), and every
/// Home Assistant entity it names, each with what it matched in Irori (`entities`).
fn check(service: &Service, read: &Read) -> Value {
    let subject = &read.subject;
    let added = home_assistant::twin_of(service.store.flows(), subject);
    let setup = match &read.setup {
        Ok(setup) => setup,
        Err(why) => {
            return json!({
                "entity_id": subject.entity_id,
                "status": "unreadable",
                "reasons": [{ "why": why }],
                "entities": [],
            });
        }
    };
    let (result, report) = read.translate(service, setup);
    let status = match result {
        Ok(_) => "ready",
        Err(home_assistant::NotTranslated::NeedsDevices(_)) => "needs_devices",
        Err(home_assistant::NotTranslated::Untranslatable(_)) => "refused",
    };
    let mut answer = json!({
        "entity_id": subject.entity_id,
        "status": status,
        "reasons": report.reasons_json(),
        "entities": report.entities_json(),
    });
    // Only once every step could be read: how many rounds fit depends on all of them.
    if status == "ready" && !report.notes.is_empty() {
        answer["notes"] = json!(report.notes);
    }
    if let Some(flow) = added {
        answer["status"] = json!("added");
        answer["flow"] = json!(flow);
    }
    answer
}

/// Brings one over with the scripts it runs, or says why not: `{ "flow": id }` (with `already`
/// when it was brought over before, `scripts` for the flows made of scripts, and `notes`), or
/// `{ "untranslatable": [why, …] }`, and then nothing is written. Nothing is written either once
/// the page has stopped waiting.
fn bring_over(service: &mut Service, read: &Read, asked: tokio::time::Instant) -> Value {
    if let Some(flow) = home_assistant::twin_of(service.store.flows(), &read.subject) {
        return json!({ "flow": flow, "already": true });
    }
    let setup = match &read.setup {
        Ok(setup) => setup,
        Err(why) => return json!({ "untranslatable": [why] }),
    };
    let (result, report) = read.translate(service, setup);
    let flows = match result {
        Ok(flows) => flows,
        Err(home_assistant::NotTranslated::Untranslatable(missing)) => {
            return json!({ "untranslatable": missing });
        }
        // The page asks the owner to add them, then asks again.
        Err(home_assistant::NotTranslated::NeedsDevices(entities)) => {
            return json!({ "needs_devices": { "protocol": "homeassistant", "entities": entities } });
        }
    };
    // Checked last, just before anything is written.
    if asked.elapsed() > home_assistant::SAVE_WITHIN {
        return json!({ "untranslatable": [
            "the request timed out, so nothing was imported; try again"
        ] });
    }
    for (n, flow) in flows.iter().enumerate() {
        if let Err(why) = service.store.save(flow, now(), None) {
            // All or nothing: those just made go again, and this one, whose file may be written
            // although its version was not kept.
            for made in &flows[..=n] {
                if let Err(why) = service.store.delete(&made.id) {
                    tracing::warn!(%why, flow = %made.id, "could not remove a half-made import");
                }
            }
            return json!({ "untranslatable": [why] });
        }
    }
    service.arm();
    let Some((own, scripts)) = flows.split_last() else {
        return json!({ "untranslatable": ["there was nothing to import"] });
    };
    let mut answer = json!({ "flow": own.id });
    if !scripts.is_empty() {
        answer["scripts"] = scripts.iter().map(|flow| json!(flow.id)).collect();
    }
    if !report.notes.is_empty() {
        answer["notes"] = json!(report.notes);
    }
    answer
}

/// Whether the home has Home Assistant: its extension answered when last looked for, or some
/// of its devices are in the home.
pub(crate) fn home_assistant(service: &Service) -> bool {
    service.home_assistant_here || bridged(&service.registry)
}

/// Whether any entity of the home came through the Home Assistant extension.
pub(crate) fn bridged(registry: &irori_rules::MapRegistry) -> bool {
    registry
        .entities
        .values()
        .any(|entity| entity.protocol.as_str() == "homeassistant")
}

/// What is wrong with `flow`, and for the home's owner, which of Home Assistant's automations
/// act on what it acts on. Only the owner is told: they name what is in the whole home.
fn warned(service: &Service, who: &Who, flow: &Flow) -> Vec<Problem> {
    let mut problems = service.problems(flow);
    if who.owner {
        problems.extend(crate::conflicts::Index::of(service).warnings(service, flow));
    }
    problems
}

fn list(service: &Service, who: &Who) -> Vec<FlowSummary> {
    let armed = service.engine.armed();
    let there = who.owner.then(|| crate::conflicts::Index::of(service));
    service
        .store
        .flows()
        // A person is shown their own. The owner is shown all, and whose each is.
        .filter(|flow| who.is(flow.owner.as_ref()))
        .map(|flow| {
            let problems = service.problems(flow);
            let last_run = service
                .engine
                .active(Some(&flow.id))
                .first()
                .map(|run| run.record.summary())
                .or_else(|| service.store.runs(&flow.id).first().map(RunRecord::summary));
            FlowSummary {
                id: flow.id.clone(),
                name: flow.name.clone(),
                enabled: flow.enabled,
                armed: armed
                    .get(&flow.id)
                    .map(|(armed, _)| armed.clone())
                    .unwrap_or(Armed::Disabled),
                problems: problems.len(),
                version: flow.version(),
                owner: flow
                    .owner
                    .as_ref()
                    .filter(|_| who.owner)
                    .map(|id| owner_of(service, id)),
                last_run,
                near_misses: service.store.near_misses(&flow.id).len(),
                active_runs: service.engine.running(&flow.id),
                triggers: flow.nodes.values().filter(|n| n.is_trigger()).count(),
                nodes: flow.nodes.len(),
                home_assistant: flow
                    .home_assistant
                    .as_ref()
                    .map(|twin| twin.entity_id.clone()),
                callable: flow.callable.clone(),
                also_controlled_by: there
                    .as_ref()
                    .map(|there| there.names(service, flow))
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// A person as the list says them: who they are now, or who they were if they are gone.
fn owner_of(service: &Service, id: &UserId) -> Owner {
    let name = service
        .people
        .get(id)
        .map(|standing| standing.name.clone())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| id.to_string());
    Owner {
        id: id.clone(),
        name,
    }
}

fn find_run(service: &Service, id: &RuleId, run_id: &ContextId) -> Option<RunRecord> {
    service
        .engine
        .active(Some(id))
        .into_iter()
        .map(|run| run.record)
        .chain(service.store.runs(id))
        .find(|run| &run.run_id == run_id)
}

/// What the page is told about a time or sun trigger: when it next fires, and today's sun.
#[derive(Debug, Serialize)]
struct ClockNext {
    /// The home's time zone, if it has been set.
    #[serde(skip_serializing_if = "Option::is_none")]
    time_zone: Option<String>,
    /// Whether the home's location has been set.
    location: bool,
    /// When the trigger next fires.
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<Timestamp>,
    /// The same, as a person says it: "tomorrow at 06:52".
    #[serde(skip_serializing_if = "Option::is_none")]
    spoken: Option<String>,
    /// Why there's no next time, when the trigger itself is what's wrong.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
    /// The time on the wall at home now, "14:05".
    #[serde(skip_serializing_if = "Option::is_none")]
    now: Option<String>,
    /// Today's sun at home, each as "HH:MM": only the events that happen today.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    sun: BTreeMap<&'static str, String>,
}

/// When `trigger` next fires. The page asks instead of working it out, so the zone and the sun
/// are only ever read in one place.
fn clock_next(service: &Service, trigger: Value) -> ClockNext {
    use irori_rules::clock;

    let at = now();
    let Some(place) = service.engine.place() else {
        return ClockNext {
            time_zone: None,
            location: false,
            next: None,
            spoken: None,
            problem: None,
            now: None,
            sun: BTreeMap::new(),
        };
    };
    let sun = sun_today(place, at);
    let (next, problem) = match serde_json::from_value::<Trigger>(trigger) {
        Ok(trigger) => match trigger.validate() {
            Ok(()) => (next_moment(place, &trigger, at), None),
            Err(error) => (None, Some(error.to_string())),
        },
        Err(error) => (None, Some(error.to_string())),
    };
    ClockNext {
        time_zone: Some(place.time_zone().to_owned()),
        location: place.has_location(),
        spoken: next.map(|next| clock::spoken(place, next, at)),
        next,
        problem,
        now: Some(clock::wall(place, at)),
        sun,
    }
}

/// Today's sun at home, each event that happens today as "HH:MM".
fn sun_today(place: &irori_rules::clock::Place, at: Timestamp) -> BTreeMap<&'static str, String> {
    use irori_rules::SunEvent;
    use irori_rules::clock;

    let mut sun = BTreeMap::new();
    for (name, event) in [
        ("dawn", SunEvent::Dawn),
        ("sunrise", SunEvent::Sunrise),
        ("noon", SunEvent::Noon),
        ("sunset", SunEvent::Sunset),
        ("dusk", SunEvent::Dusk),
        ("midnight", SunEvent::Midnight),
    ] {
        if let Ok(Some(when)) = clock::sun_today(place, event, at) {
            sun.insert(name, clock::wall(place, when));
        }
    }
    sun
}

/// What the page is told about time and sun windows: whether each holds right now.
#[derive(Debug, Serialize)]
struct ClockHolds {
    #[serde(skip_serializing_if = "Option::is_none")]
    time_zone: Option<String>,
    location: bool,
    /// The time on the wall at home now, "14:05".
    #[serde(skip_serializing_if = "Option::is_none")]
    now: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    sun: BTreeMap<&'static str, String>,
    /// One answer per condition asked about, in the order asked.
    holds: Vec<Holds>,
}

/// Whether one window holds now. Neither `holds` nor a reason means it can't be told yet.
#[derive(Debug, Default, Serialize)]
struct Holds {
    #[serde(skip_serializing_if = "Option::is_none")]
    holds: Option<bool>,
    /// Why it can't be told: no time zone, no location, no sunset at home today.
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
}

/// Whether each time or sun window holds right now. The page asks instead of working it out,
/// so a dot on the canvas and a run agree: both are the engine's own reading of the clock.
fn clock_holds(service: &Service, conditions: Vec<Value>) -> ClockHolds {
    use irori_rules::{CompactDuration, Condition, clock};

    let at = now();
    let place = service.engine.place();
    let holds = conditions
        .into_iter()
        .map(|condition| {
            let told = |result: Result<bool, String>| match result {
                Ok(holds) => Holds {
                    holds: Some(holds),
                    why: None,
                },
                Err(why) => Holds {
                    holds: None,
                    why: Some(why),
                },
            };
            let condition = match serde_json::from_value::<Condition>(condition) {
                Ok(condition) => condition,
                Err(error) => return told(Err(error.to_string())),
            };
            if let Err(error) = condition.validate(0) {
                return told(Err(error.to_string()));
            }
            let Some(place) = place else {
                return told(Err("the home has no time zone yet".to_owned()));
            };
            match &condition {
                Condition::Time {
                    after,
                    before,
                    weekday,
                } => told(Ok(clock::in_time_window(
                    place,
                    after.as_ref(),
                    before.as_ref(),
                    weekday.as_deref(),
                    at,
                ))),
                Condition::Sun {
                    after,
                    before,
                    offset,
                    after_offset,
                    before_offset,
                } => {
                    let millis = |own: &Option<CompactDuration>| {
                        own.as_ref()
                            .or(offset.as_ref())
                            .map_or(0, CompactDuration::millis)
                    };
                    told(clock::in_sun_window(
                        place,
                        *after,
                        *before,
                        millis(after_offset),
                        millis(before_offset),
                        at,
                    ))
                }
                _ => told(Err(
                    "only a time or a sun window is told by the clock".to_owned()
                )),
            }
        })
        .collect();
    ClockHolds {
        time_zone: place.map(|place| place.time_zone().to_owned()),
        location: place.is_some_and(clock::Place::has_location),
        now: place.map(|place| clock::wall(place, at)),
        sun: place.map(|place| sun_today(place, at)).unwrap_or_default(),
        holds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every question the engine takes says what it is about, so what a person who isn't the
    /// owner may ask of it is decided, not defaulted. Reads the arms out of `ask`.
    #[test]
    fn every_question_says_what_it_is_about() {
        let source = include_str!("rpc.rs");
        let body = source
            .split("async fn ask(")
            .nth(1)
            .and_then(|rest| rest.split("\nfn list(").next())
            .expect("the match in ask");
        let mut arms = Vec::new();
        for line in body.lines() {
            // An arm of the match, at its indent: `"flows.list" => …` or `"a" | "b" => {`.
            let Some(rest) = line.strip_prefix("        \"") else {
                continue;
            };
            let head = rest.split("=>").next().unwrap_or("");
            if !line.contains("=>") {
                continue;
            }
            for name in head.split('|') {
                arms.push(name.trim().trim_matches('"').to_owned());
            }
        }
        assert!(
            arms.len() >= 20,
            "read too little out of the match: {arms:?}"
        );
        for arm in &arms {
            assert!(
                about(arm).is_some(),
                "`{arm}` is answered and QUESTIONS does not say what it is about"
            );
        }
        for (name, _) in QUESTIONS {
            assert!(
                arms.iter().any(|arm| arm == name),
                "`{name}` is listed and not answered"
            );
        }
    }
}
