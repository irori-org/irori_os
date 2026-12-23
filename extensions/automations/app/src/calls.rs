//! Flows that run flows (`docs/specs/flows.md` §2.2.2): marking a flow callable with its
//! inputs, a `run` step's form, and a called run shown inside the step that ran it.

use irori_flow_types::api::FlowSummary;
use irori_flow_types::trace::RunRecord;
use irori_flow_types::{
    Callable, Flow, Input, InputKind, InputSpec, MAX_ROUNDS, Node, NodeId, Repeat, Trigger,
};
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};

use crate::editor::Editing;
use crate::inspector::ExprInput;
use crate::{api, canvas, model, time};

/// The words for an input's kind, as the form offers them.
const KINDS: [(InputKind, &str, &str); 3] = [
    (InputKind::Text, "text", "Text"),
    (InputKind::Number, "number", "Number"),
    (InputKind::Bool, "bool", "On or off"),
];

fn kind_key(kind: InputKind) -> &'static str {
    KINDS
        .iter()
        .find(|(k, _, _)| *k == kind)
        .map_or("text", |(_, key, _)| key)
}

fn kind_of(key: &str) -> InputKind {
    KINDS
        .iter()
        .find(|(_, k, _)| *k == key)
        .map_or(InputKind::Text, |(kind, _, _)| *kind)
}

/// `text` as a value of `kind`: a number, true/false, or the text itself.
pub fn typed(kind: InputKind, text: &str) -> Result<Value, String> {
    let text = text.trim();
    match kind {
        InputKind::Text => Ok(json!(text)),
        InputKind::Number => text
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(|n| json!(n))
            .ok_or_else(|| format!("{text} is not a number")),
        InputKind::Bool => match text {
            "true" | "on" => Ok(json!(true)),
            "false" | "off" => Ok(json!(false)),
            _ => Err("choose on or off".into()),
        },
    }
}

/// A value as the form writes it back.
fn shown(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "true".into(),
        Value::Bool(false) => "false".into(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Changes the draft with `f` if the flow it makes is still a flow; why not otherwise.
fn try_edit(ed: &Editing, f: impl FnOnce(&mut Flow)) -> Result<(), String> {
    let Some(mut flow) = ed.draft.get_untracked() else {
        return Err("no flow is open".into());
    };
    f(&mut flow);
    flow.validate().map_err(|e| e.to_string())?;
    ed.edit(|draft| *draft = flow);
    Ok(())
}

/// In the flow's settings: whether other flows can run it, and what it takes from them.
#[component]
pub fn CallableForm() -> impl IntoView {
    let ed = expect_context::<Editing>();
    let error = RwSignal::new(None::<String>);
    let callable = move || {
        ed.draft
            .with(|d| d.as_ref().and_then(|f| f.callable.clone()))
    };
    let toggle = move |on: bool| {
        let result = try_edit(&ed, |flow| {
            if !on {
                flow.callable = None;
                return;
            }
            flow.callable.get_or_insert_with(Callable::default);
            // Where a run from another flow starts.
            if flow.called_trigger().is_none() {
                let id = model::fresh_id(flow, "called");
                let at = canvas::free_spot(flow);
                flow.layout.insert(id.clone(), at);
                flow.nodes.insert(
                    id,
                    Node::Trigger {
                        trigger: Trigger::Called {},
                    },
                );
            }
        });
        error.set(result.err());
    };
    let new_name = RwSignal::new(String::new());
    let new_kind = RwSignal::new(InputKind::Text);
    let add = move || {
        let name = new_name.get_untracked();
        let Ok(id) = name.trim().parse::<irori_types::ObjectId>() else {
            error.set(Some(
                "an input's name is lowercase letters, digits and _".into(),
            ));
            return;
        };
        let kind = new_kind.get_untracked();
        let result = try_edit(&ed, |flow| {
            if let Some(callable) = &mut flow.callable {
                callable.inputs.insert(id, Input::Kind(kind));
            }
        });
        if result.is_ok() {
            new_name.set(String::new());
        }
        error.set(result.err());
    };
    view! {
        <label class="check" style="margin-top:.8rem">
            <input type="checkbox" prop:checked=move || callable().is_some()
                on:change=move |e| toggle(event_target_checked(&e)) />
            "Other flows can run this flow"
        </label>
        {move || callable().map(|callable| view! {
            <p class="muted" style="font-size:.85rem">
                "A “Run a flow” step in another flow runs it, starting at its “When another flow runs this” trigger. Each input is read here with var('name'), and var('round') is the round of a repeat."
            </p>
            <label>"Inputs"</label>
            {callable.inputs.into_iter().map(|(name, input)| {
                let key = name.clone();
                let key_default = name.clone();
                let key_remove = name.clone();
                let kind = input.kind();
                let default = input.default().map(shown).unwrap_or_default();
                view! {
                    <div class="row input-row">
                        <span class="mono grow">{name.to_string()}</span>
                        <select on:change=move |e| {
                            let kind = kind_of(&event_target_value(&e));
                            let key = key.clone();
                            let result = try_edit(&ed, |flow| {
                                if let Some(input) = flow.callable.as_mut().and_then(|c| c.inputs.get_mut(&key)) {
                                    *input = Input::Kind(kind);
                                }
                            });
                            error.set(result.err());
                        }>
                            {KINDS.into_iter().map(|(k, key, words)| view! {
                                <option value=key selected=k == kind>{words}</option>
                            }).collect_view()}
                        </select>
                        <input type="text" placeholder="needed" title="Used when a flow that runs this leaves the input out. Leave empty to make every flow give it."
                            prop:value=default on:change=move |e| {
                                let text = event_target_value(&e);
                                let key = key_default.clone();
                                let default = if text.trim().is_empty() { Ok(None) } else { typed(kind, &text).map(Some) };
                                let result = default.and_then(|default| try_edit(&ed, |flow| {
                                    if let Some(input) = flow.callable.as_mut().and_then(|c| c.inputs.get_mut(&key)) {
                                        *input = match default {
                                            Some(default) => Input::Full(InputSpec { kind, default: Some(default) }),
                                            None => Input::Kind(kind),
                                        };
                                    }
                                }));
                                error.set(result.err());
                            } />
                        <button class="btn small" title="Remove this input" on:click=move |_| {
                            let key = key_remove.clone();
                            let result = try_edit(&ed, |flow| {
                                if let Some(callable) = &mut flow.callable {
                                    callable.inputs.remove(&key);
                                }
                            });
                            error.set(result.err());
                        }>"×"</button>
                    </div>
                }
            }).collect_view()}
            <div class="row input-row">
                <input type="text" class="grow" placeholder="name, like room" prop:value=move || new_name.get()
                    on:input=move |e| new_name.set(event_target_value(&e)) />
                <select on:change=move |e| new_kind.set(kind_of(&event_target_value(&e)))>
                    {KINDS.into_iter().map(|(k, key, words)| view! {
                        <option value=key selected=move || new_kind.get() == k>{words}</option>
                    }).collect_view()}
                </select>
                <button class="btn small" on:click=move |_| add()>"Add input"</button>
            </div>
        })}
        {move || error.get().map(|e| view! { <div class="problem">{e}</div> })}
    }
}

/// The flows a `run` step can offer: the callable ones in the list, this one left out.
fn callable_flows(list: &[FlowSummary], this: &str) -> Vec<FlowSummary> {
    list.iter()
        .filter(|f| f.callable.is_some() && f.id.as_str() != this)
        .cloned()
        .collect()
}

thread_local! {
    /// The flows as last listed, for a `run` step's form.
    static LISTED: std::cell::RefCell<Option<Vec<FlowSummary>>> = const { std::cell::RefCell::new(None) };
}

/// A `run` step's form: which flow, and each of its inputs, written down or worked out.
#[component]
pub fn RunForm(
    value: Value,
    edit: impl Fn(Box<dyn FnOnce(&mut Value)>) + Clone + Send + Sync + 'static,
) -> impl IntoView {
    let ed = expect_context::<Editing>();
    // The form is drawn again on every edit: it starts from the list it had, so its fields
    // stay put while a fresh one is on its way.
    let listed = RwSignal::new(LISTED.with_borrow(Clone::clone));
    spawn_local(async move {
        if let Ok(list) = api::list().await {
            LISTED.with_borrow_mut(|kept| *kept = Some(list.flows.clone()));
            if listed.try_with_untracked(|now| now.as_ref() != Some(&list.flows)) == Some(true) {
                let _ = listed.try_set(Some(list.flows));
            }
        }
    });
    let target = value["flow"].as_str().unwrap_or_default().to_owned();
    let given = value["inputs"].clone();
    let this = ed.id();
    let edit_flow = edit.clone();
    let picked = target.clone();
    let choices = move || {
        let mut flows = listed
            .get()
            .map(|list| callable_flows(&list, &this))
            .unwrap_or_default();
        flows.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
        flows
    };
    let callee = {
        let target = target.clone();
        move || {
            listed.get().and_then(|list| {
                list.into_iter()
                    .find(|f| f.id.as_str() == target)
                    .and_then(|f| f.callable)
            })
        }
    };
    view! {
        <label>"Flow to run"</label>
        <select on:change=move |e| {
            let flow = event_target_value(&e);
            edit_flow(Box::new(move |v: &mut Value| {
                if v["flow"] != json!(flow) {
                    v["flow"] = json!(flow);
                    // Another flow takes other inputs.
                    if let Some(node) = v.as_object_mut() {
                        node.remove("inputs");
                    }
                }
            }));
        }>
            {move || {
                let flows = choices();
                let known = flows.iter().any(|f| f.id.as_str() == picked);
                view! {
                    {(!known).then(|| view! { <option value=picked.clone() selected=true>{picked.clone()}</option> })}
                    {flows.into_iter().map(|f| {
                        let selected = f.id.as_str() == picked;
                        view! { <option value=f.id.to_string() selected=selected>{f.name.to_string()}</option> }
                    }).collect_view()}
                }
            }}
        </select>
        {move || listed.get().is_some_and(|list| callable_flows(&list, &ed.id()).is_empty()).then(|| view! {
            <p class="muted" style="font-size:.8rem">"No other flow can be run yet. Open one, and in its settings turn on “Other flows can run this flow”."</p>
        })}
        {
            let given = given.clone();
            let edit = edit.clone();
            move || callee().map(|callable| {
                let given = given.clone();
                let edit = edit.clone();
                callable.inputs.into_iter().map(move |(name, input)| {
                    input_field(name.to_string(), input, given[name.as_str()].clone(), edit.clone())
                }).collect_view()
            })
        }
        <RepeatForm repeat=value["repeat"].clone() edit=edit.clone() />
        <p class="muted" style="font-size:.8rem">"Continues at “done” when that flow ends, or at “failed” if it ends in an error or can't run."</p>
    }
}

/// How often a `run` step runs its flow: once, a number of times, or until a condition holds.
#[component]
fn RepeatForm(
    repeat: Value,
    edit: impl Fn(Box<dyn FnOnce(&mut Value)>) + Clone + Send + Sync + 'static,
) -> impl IntoView {
    let how = if repeat.get("times").is_some() {
        "times"
    } else if repeat.get("until").is_some() {
        "until"
    } else {
        "once"
    };
    let put = {
        let edit = edit.clone();
        move |new: Value| {
            edit(Box::new(move |v: &mut Value| {
                if new.is_null() {
                    if let Some(node) = v.as_object_mut() {
                        node.remove("repeat");
                    }
                } else {
                    v["repeat"] = new;
                }
            }));
        }
    };
    let pick = {
        let put = put.clone();
        move |how: String| {
            put(match how.as_str() {
                "times" => json!({ "times": 2 }),
                "until" => {
                    json!({ "until": { "type": "expr", "expr": "var('round') >= 2" }, "at_most": 10 })
                }
                _ => Value::Null,
            });
        }
    };
    let count = |value: &Value, key: &str| value[key].as_u64().unwrap_or(1).to_string();
    let rounds = |text: &str| {
        text.trim()
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=MAX_ROUNDS).contains(n))
    };
    let error = RwSignal::new(None::<String>);
    let detail = match how {
        "times" => {
            let put = put.clone();
            view! {
                <label>"Times"</label>
                <input type="number" min="1" max=MAX_ROUNDS.to_string() prop:value=count(&repeat, "times")
                    on:change=move |e| match rounds(&event_target_value(&e)) {
                        Some(n) => { error.set(None); put(json!({ "times": n })); }
                        None => error.set(Some(format!("from 1 to {MAX_ROUNDS} times"))),
                    } />
            }
            .into_any()
        }
        "until" => {
            let until = repeat["until"].clone();
            let at_most = repeat["at_most"].clone();
            let condition = match until["expr"].as_str() {
                Some(expr) if until["type"] == "expr" => {
                    let put = put.clone();
                    let at_most = at_most.clone();
                    view! {
                        <ExprInput value=expr.to_owned() commit=move |text| put(json!({
                            "until": { "type": "expr", "expr": text }, "at_most": at_most.clone()
                        })) />
                    }
                    .into_any()
                }
                _ => view! { <p class="muted">"This condition is edited as JSON below."</p> }
                    .into_any(),
            };
            let put = put.clone();
            view! {
                <label>"Until"</label>
                {condition}
                <p class="muted" style="font-size:.8rem">"Checked after each round. var('round') is the round that just ended."</p>
                <label>"At most (rounds)"</label>
                <input type="number" min="1" max=MAX_ROUNDS.to_string() prop:value=count(&repeat, "at_most")
                    on:change=move |e| match rounds(&event_target_value(&e)) {
                        Some(n) => { error.set(None); put(json!({ "until": until.clone(), "at_most": n })); }
                        None => error.set(Some(format!("from 1 to {MAX_ROUNDS} rounds"))),
                    } />
                <p class="muted" style="font-size:.8rem">"If the condition still doesn't hold after this many rounds, the step continues at “failed”."</p>
            }
            .into_any()
        }
        _ => ().into_any(),
    };
    view! {
        <label>"Repeat"</label>
        <select on:change=move |e| pick(event_target_value(&e))>
            <option value="once" selected=how == "once">"Run once"</option>
            <option value="times" selected=how == "times">"A number of times"</option>
            <option value="until" selected=how == "until">"Until a condition holds"</option>
        </select>
        {detail}
        {(how != "once").then(|| view! {
            <p class="muted" style="font-size:.8rem">"Each round starts when the one before ends. A round that ends in an error stops the repeat. In this step's inputs, var('round') is the round starting."</p>
        })}
        {move || error.get().map(|e| view! { <div class="problem">{e}</div> })}
    }
}

/// One input of a `run` step: written down as its kind, or worked out from an expression.
fn input_field(
    name: String,
    input: Input,
    given: Value,
    edit: impl Fn(Box<dyn FnOnce(&mut Value)>) + Clone + Send + Sync + 'static,
) -> AnyView {
    let kind = input.kind();
    let worked = given.get("expr").and_then(Value::as_str).map(str::to_owned);
    let error = RwSignal::new(None::<String>);
    let needed = if input.default().is_some() {
        format!("{name} ({}, can be left out)", kind.words())
    } else {
        format!("{name} ({})", kind.words())
    };
    let put = {
        let name = name.clone();
        let edit = edit.clone();
        move |new: Value| {
            let name = name.clone();
            edit(Box::new(move |v: &mut Value| {
                if !v["inputs"].is_object() {
                    v["inputs"] = json!({});
                }
                if let Some(inputs) = v["inputs"].as_object_mut() {
                    if new.is_null() {
                        inputs.remove(&name);
                    } else {
                        inputs.insert(name, new);
                    }
                }
            }));
        }
    };
    let put_mode = put.clone();
    // An expression can't be empty: it starts as the value written down, or one of its kind.
    let starter = starter_expr(kind, &given);
    let put_expr = put.clone();
    let is_worked = worked.is_some();
    let value_field = match (&worked, kind) {
        (Some(expr), _) => view! {
            <ExprInput value=expr.clone() commit=move |text| put_expr(json!({ "expr": text })) />
        }
        .into_any(),
        (None, InputKind::Bool) => {
            let now = shown(&given);
            view! {
                <select on:change=move |e| {
                    let text = event_target_value(&e);
                    put(if text.is_empty() { Value::Null } else { json!(text == "true") });
                }>
                    <option value="" selected=now.is_empty()>"not given"</option>
                    <option value="true" selected=now == "true">"on"</option>
                    <option value="false" selected=now == "false">"off"</option>
                </select>
            }
            .into_any()
        }
        (None, kind) => view! {
            <input type="text" placeholder=if input.default().is_some() { "its default" } else { "needed" }
                prop:value=shown(&given) on:change=move |e| {
                    let text = event_target_value(&e);
                    if text.trim().is_empty() {
                        error.set(None);
                        put(Value::Null);
                        return;
                    }
                    match typed(kind, &text) {
                        Ok(value) => { error.set(None); put(value); }
                        Err(why) => error.set(Some(why)),
                    }
                } />
        }
        .into_any(),
    };
    view! {
        <label>{needed}</label>
        {value_field}
        <label class="check">
            <input type="checkbox" prop:checked=is_worked on:change=move |e| {
                put_mode(if event_target_checked(&e) { json!({ "expr": starter.clone() }) } else { Value::Null });
            } />
            "Work it out from an expression"
        </label>
        {move || error.get().map(|e| view! { <div class="problem">{e}</div> })}
    }
    .into_any()
}

/// The expression an input starts from when it's switched to one: `value` written as an
/// expression, or a plain value of `kind` when there's none (or it doesn't fit).
fn starter_expr(kind: InputKind, value: &Value) -> String {
    match (kind, value) {
        (InputKind::Number, Value::Number(n)) => n.to_string(),
        (InputKind::Bool, Value::Bool(b)) => b.to_string(),
        (InputKind::Text, Value::String(text)) => format!("'{}'", text.replace(['\'', '"'], "")),
        (InputKind::Number, _) => "0".into(),
        (InputKind::Bool, _) => "true".into(),
        (InputKind::Text, _) => "''".into(),
    }
}

/// A `run` step's sentence on the canvas.
pub fn sentence(
    flow: &irori_types::RuleId,
    inputs: &std::collections::BTreeMap<irori_types::ObjectId, irori_flow_types::Given>,
    repeat: Option<&Repeat>,
    home: &crate::Home,
) -> String {
    let mut text = format!("run the flow {flow}");
    let given: Vec<String> = inputs
        .iter()
        .map(|(name, given)| match given {
            irori_flow_types::Given::Fixed(value) => format!("{name} {}", shown(value)),
            irori_flow_types::Given::Worked(w) => format!("{name} = {}", w.expr.as_str()),
        })
        .collect();
    if !given.is_empty() {
        text.push_str(&format!(" ({})", given.join(", ")));
    }
    match repeat {
        Some(Repeat::Times { times }) => text.push_str(&format!(", {times} times")),
        Some(Repeat::Until { until, at_most }) => text.push_str(&format!(
            ", until {} (at most {at_most} rounds)",
            model::condition_words(until, home)
        )),
        None => {}
    }
    text
}

/// The `called` trigger's form: nothing to set on the trigger itself.
#[component]
pub fn CalledTrigger() -> impl IntoView {
    view! {
        <p class="starts">"When another flow runs this"</p>
        <p class="muted" style="font-size:.85rem">
            "A “Run a flow” step in another flow starts this flow here. Its inputs are set in this flow's settings: click the canvas background."
        </p>
    }
}

/// The runs a `run` step started, each opened in place: its inputs, then its steps, with the
/// runs those called inside them in turn.
pub fn called_runs(records: Vec<RunRecord>) -> AnyView {
    records
        .into_iter()
        .map(|record| {
            let summary = record.summary();
            let round = record.round.map(|r| format!(", round {r}")).unwrap_or_default();
            let inputs: Vec<String> = record
                .inputs
                .iter()
                .map(|(name, value)| format!("{name} {}", shown(value)))
                .collect();
            view! {
                <div class="called">
                    <div class="row">
                        <strong class="grow">{format!("{}{round}", record.flow_id)}</strong>
                        <span class="muted">{summary.outcome.clone()}</span>
                    </div>
                    {(!inputs.is_empty()).then(|| view! { <div class="muted">{format!("with {}", inputs.join(", "))}</div> })}
                    {record.steps.into_iter().map(|step| {
                        let port = step.port.map(|p| format!(" → {p}")).unwrap_or_default();
                        let note = step.note.clone().unwrap_or_default();
                        view! {
                            <div class="item">
                                <div class="row"><strong class="mono">{format!("{} ", step.seq)}</strong>
                                    <span class="grow">{format!("{}{port}", step.node)}</span>
                                    <span class="when">{time::clock(&step.at)}</span></div>
                                {(!note.is_empty()).then(|| view! { <div class="muted">{note}</div> })}
                                {(!step.called.is_empty()).then(|| called_runs(step.called.clone()))}
                            </div>
                        }
                    }).collect_view()}
                </div>
            }
        })
        .collect_view()
        .into_any()
}

/// The inputs a test gives a callable flow fired at its `called` trigger, from what's typed.
pub fn test_inputs(
    flow: &Flow,
    trigger: &NodeId,
    typed_in: &std::collections::BTreeMap<String, String>,
) -> Result<std::collections::BTreeMap<String, Value>, String> {
    let called = matches!(
        flow.nodes.get(trigger),
        Some(Node::Trigger {
            trigger: Trigger::Called {}
        })
    );
    let Some(callable) = flow.callable.as_ref().filter(|_| called) else {
        return Ok(std::collections::BTreeMap::new());
    };
    let mut inputs = std::collections::BTreeMap::new();
    for (name, input) in &callable.inputs {
        let text = typed_in
            .get(name.as_str())
            .map(String::as_str)
            .unwrap_or_default();
        if text.trim().is_empty() {
            continue;
        }
        let value = typed(input.kind(), text).map_err(|why| format!("{name}: {why}"))?;
        inputs.insert(name.to_string(), value);
    }
    Ok(inputs)
}

/// For a test from the `called` trigger: a field for each input.
#[component]
pub fn TestInputs(
    inputs: Vec<(String, InputKind, bool)>,
    typed_in: Signal<std::collections::BTreeMap<String, String>>,
    set: impl Fn(String, String) + Clone + Send + Sync + 'static,
) -> impl IntoView {
    view! {
        <label>"Inputs"</label>
        {inputs.into_iter().map(|(name, kind, optional)| {
            let set = set.clone();
            let key = name.clone();
            let placeholder = match (kind, optional) {
                (InputKind::Bool, _) => "true or false",
                (_, true) => "its default",
                (_, false) => "needed",
            };
            view! {
                <div class="row input-row">
                    <span class="mono grow">{format!("{name} ({})", kind_key(kind))}</span>
                    <input type="text" placeholder=placeholder
                        prop:value=move || typed_in.with(|t| t.get(&key).cloned().unwrap_or_default())
                        on:change=move |e| set(name.clone(), event_target_value(&e)) />
                </div>
            }
        }).collect_view()}
    }
}
