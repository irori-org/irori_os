//! A trigger's form: what's watched, and what it has to do — change from one of some values, to
//! one of some values, or both; or, for a sensor with numbers, go below or above a level — and
//! for how long. Irori itself is one of the things to watch: its own entities, and "starts up".
//! So is the clock: a time of day, and the sun (`clock_forms.rs`).

use irori_types::{EntityId, ValueShape};
use leptos::prelude::*;
use serde_json::{Value, json};

use crate::Home;
use crate::checks::TextValue;
use crate::inspector::{EntityPicker, ValueInput, watchable};
use crate::widgets::Choice;

type Edit = Box<dyn FnOnce(&mut Value)>;

/// What the picker says for the trigger that fires when Irori starts.
pub const STARTS_UP: &str = "irori:starts_up";

/// And for the two that fire by the clock: a time of day, and the sun.
pub const A_TIME: &str = "irori:time";
pub const THE_SUN: &str = "irori:sun";

/// How a numeric trigger watches its sensor.
#[derive(Clone, Copy, PartialEq)]
enum Watch {
    Change,
    Below,
    Above,
    Between,
}

impl Watch {
    fn of(trigger: &Value) -> Self {
        match (
            trigger.get("above").is_some(),
            trigger.get("below").is_some(),
        ) {
            (true, true) => Self::Between,
            (false, true) => Self::Below,
            (true, false) => Self::Above,
            (false, false) => Self::Change,
        }
    }
}

/// The values in a trigger's `from` or `to`: none, one, or a list.
fn values_of(values: &Value) -> Vec<Value> {
    match values {
        Value::Null => Vec::new(),
        Value::Array(values) => values.clone(),
        one => vec![one.clone()],
    }
}

/// `field` (`from` or `to`) as it's written: nothing, one value, or a list.
fn write_values(trigger: &mut Value, field: &'static str, values: Vec<Value>) {
    let Some(object) = trigger.as_object_mut() else {
        return;
    };
    match values.len() {
        0 => {
            object.remove(field);
        }
        1 => {
            object.insert(field.into(), values.into_iter().next().unwrap_or_default());
        }
        _ => {
            object.insert(field.into(), Value::Array(values));
        }
    }
}

/// The trigger's form. `trigger` is the node's `trigger`; `edit` changes it.
#[component]
pub fn TriggerForm(
    trigger: Value,
    edit: impl Fn(Edit) + Clone + Send + Sync + 'static,
) -> impl IntoView {
    let home = expect_context::<Home>();
    let kind = trigger["type"].as_str().unwrap_or("state").to_owned();
    // Started by another flow: nothing to pick here.
    if kind == "called" {
        return view! { <crate::calls::CalledTrigger /> }.into_any();
    }
    let entity = trigger["entity"].as_str().unwrap_or_default().to_owned();
    let picked = match kind.as_str() {
        "startup" => STARTS_UP.to_owned(),
        "time" => A_TIME.to_owned(),
        "sun" => THE_SUN.to_owned(),
        _ => entity.clone(),
    };
    let edit_what = edit.clone();
    let what = view! {
        <label>"What"</label>
        <EntityPicker value=picked kinds=watchable()
            extra=vec![
                Choice::new(A_TIME, "A time of day").detail("the clock at home"),
                Choice::new(THE_SUN, "The sun").detail("sunrise, sunset, dawn, dusk…"),
                Choice::new(STARTS_UP, "Irori starts up").detail("Irori"),
            ]
            pick=move |id: String| {
                let home = home;
                edit_what(Box::new(move |t: &mut Value| {
                    if id == STARTS_UP {
                        *t = json!({ "type": "startup" });
                        return;
                    }
                    // Picked again, it keeps what it had: the picker isn't a reset.
                    if id == A_TIME {
                        if t["type"] != "time" {
                            *t = json!({ "type": "time", "at": "07:00" });
                        }
                        return;
                    }
                    if id == THE_SUN {
                        if t["type"] != "sun" {
                            *t = json!({ "type": "sun", "event": "sunset" });
                        }
                        return;
                    }
                    let hold = t.get("for").cloned();
                    let fresh = match home.value_shape(&id) {
                        ValueShape::Number => json!({ "type": "state", "entity": id }),
                        ValueShape::Text => {
                            let now = id.parse::<EntityId>().ok()
                                .and_then(|id| home.texts(&id).into_iter().next());
                            match now {
                                Some(text) => json!({ "type": "state", "entity": id, "to": text }),
                                None => json!({ "type": "state", "entity": id }),
                            }
                        }
                        ValueShape::Bool => json!({ "type": "state", "entity": id, "to": true }),
                    };
                    *t = fresh;
                    // A press happens and is over: there's nothing for it to stay as.
                    if let Some(hold) = hold
                        && !happens(&id)
                    {
                        t["for"] = hold;
                    }
                }));
            } />
    };
    let body = match kind.as_str() {
        "startup" => view! {
            <p class="muted" style="font-size:.8rem">
                "Fires once each time Irori starts, when this flow is ready to run."
            </p>
        }
        .into_any(),
        "state" => state_form(&trigger, &entity, edit, home),
        "time" => crate::clock_forms::time_form(&trigger, edit),
        "sun" => crate::clock_forms::sun_form(&trigger, edit),
        _ => view! { <p class="muted">"This kind of trigger is edited as JSON below."</p> }
            .into_any(),
    };
    view! { {what} {body} }.into_any()
}

/// Whether an entity reports things happening (a button's presses) rather than a value that
/// lasts. Every one of those starts the flow, the same one twice included.
fn happens(entity: &str) -> bool {
    entity
        .parse::<EntityId>()
        .is_ok_and(|id| id.kind().counts_every_report())
}

fn state_form(
    trigger: &Value,
    entity: &str,
    edit: impl Fn(Edit) + Clone + Send + Sync + 'static,
    home: Home,
) -> AnyView {
    if happens(entity) {
        return view! {
            {text_values_form(trigger, entity, edit)}
            <p class="muted" style="font-size:.8rem">
                "Starts the flow every time it occurs, including repeated values."
            </p>
        }
        .into_any();
    }
    let hold = trigger["for"].as_str().unwrap_or_default().to_owned();
    let edit_hold = edit.clone();
    let field = trigger["field"].as_str().map(str::to_owned);
    let which = which_value(entity, field.as_deref(), edit.clone(), home);
    let middle = match (home.watched_shape(entity, field.as_deref()), &field) {
        (ValueShape::Number, _) => level_form(trigger, entity, edit),
        (ValueShape::Text, None) => text_values_form(trigger, entity, edit),
        // One of its other values: nothing lists what it can say, so it's typed.
        (ValueShape::Text, Some(_)) => {
            let to = trigger["to"].as_str().unwrap_or_default().to_owned();
            view! {
                <label>"Changes to (leave empty for any change)"</label>
                <input type="text" placeholder="any change" prop:value=to
                    on:change=move |e| {
                        let text = event_target_value(&e).trim().to_owned();
                        edit(Box::new(move |t: &mut Value| {
                            write_values(t, "to", if text.is_empty() { Vec::new() } else { vec![json!(text)] });
                        }));
                    } />
            }
            .into_any()
        }
        (ValueShape::Bool, Some(_)) => {
            let to = trigger["to"].as_bool();
            view! {
                <label>"Changes to"</label>
                <select on:change=move |e| {
                    let picked = event_target_value(&e);
                    edit(Box::new(move |t: &mut Value| {
                        write_values(t, "to", match picked.as_str() {
                            "on" => vec![json!(true)],
                            "off" => vec![json!(false)],
                            _ => Vec::new(),
                        });
                    }));
                }>
                    <option value="" selected=to.is_none()>"any change"</option>
                    <option value="on" selected=to == Some(true)>"on"</option>
                    <option value="off" selected=to == Some(false)>"off"</option>
                </select>
            }
            .into_any()
        }
        (ValueShape::Bool, None) => {
            let to = trigger["to"].clone();
            view! {
                <label>"Changes to"</label>
                <ValueInput entity=entity.to_owned() value=to allow_any=true
                    pick=move |value: Value| edit(Box::new(move |t: &mut Value| {
                        write_values(t, "to", if value.is_null() { Vec::new() } else { vec![value] });
                    })) />
            }
            .into_any()
        }
    };
    view! {
        {which}
        {middle}
        <label>"And stays that way for (optional, like 5s or 2m)"</label>
        <input type="text" placeholder="no need" prop:value=hold
            on:change=move |e| {
                let text = event_target_value(&e).trim().to_owned();
                edit_hold(Box::new(move |t: &mut Value| {
                    if text.is_empty() {
                        t.as_object_mut().map(|o| o.remove("for"));
                    } else {
                        t["for"] = json!(text);
                    }
                }));
            } />
    }
    .into_any()
}

/// Which of the entity's values the trigger watches: its main one, or another by name (a
/// blind's position). Nothing to choose for an entity with only the one.
fn which_value(
    entity: &str,
    field: Option<&str>,
    edit: impl Fn(Edit) + Clone + Send + Sync + 'static,
    home: Home,
) -> Option<AnyView> {
    let fields = home.fields(entity);
    if fields.is_empty() {
        return None;
    }
    let entity = entity.to_owned();
    let options = fields
        .iter()
        .map(|f| {
            let name = f.name;
            view! {
                <option value=name selected=field == Some(name)>{name.replace('_', " ")}</option>
            }
        })
        .collect_view();
    Some(
        view! {
            <label>"Which of its values"</label>
            <select on:change=move |e| {
                let picked = event_target_value(&e);
                let entity = entity.clone();
                edit(Box::new(move |t: &mut Value| {
                    let Some(o) = t.as_object_mut() else { return };
                    // What it changed to or crossed was about the other value.
                    for key in ["from", "to", "above", "below"] {
                        o.remove(key);
                    }
                    if picked.is_empty() {
                        o.remove("field");
                        if home.value_shape(&entity) == ValueShape::Bool {
                            o.insert("to".into(), json!(true));
                        }
                    } else {
                        o.insert("field".into(), json!(picked));
                    }
                }));
            }>
                <option value="" selected=field.is_none()>"its main value"</option>
                {options}
            </select>
        }
        .into_any(),
    )
}

/// Something with words for values: any change, or a change from one of the values picked, to
/// one of the values picked, or both. A happening has no value to have changed from.
fn text_values_form(
    trigger: &Value,
    entity: &str,
    edit: impl Fn(Edit) + Clone + Send + Sync + 'static,
) -> AnyView {
    let (from, to) = (
        values_of(&trigger["from"]).is_empty(),
        values_of(&trigger["to"]).is_empty(),
    );
    if happens(entity) {
        let label = if to {
            "When it reports (anything, until you pick which)"
        } else {
            "When it reports any of"
        };
        return values_field(trigger, entity, "to", label, edit);
    }
    let from_label = if from {
        "Changes from (anything, until you pick values)"
    } else {
        "Changes from any of"
    };
    let to_label = match (to, from) {
        (true, true) => "Changes to (any change, until you pick values)",
        (true, false) => "Changes to (anything else, until you pick values)",
        (false, _) => "Changes to any of",
    };
    view! {
        {values_field(trigger, entity, "from", from_label, edit.clone())}
        {values_field(trigger, entity, "to", to_label, edit)}
    }
    .into_any()
}

/// The values picked for `field` (`from` or `to`), each to take out, and a place to add one.
fn values_field(
    trigger: &Value,
    entity: &str,
    field: &'static str,
    label: &'static str,
    edit: impl Fn(Edit) + Clone + Send + Sync + 'static,
) -> AnyView {
    let values = values_of(&trigger[field]);
    let chips = values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            let edit = edit.clone();
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            view! {
                <span class="value-chip">
                    {text}
                    <button type="button" title="Take this value out"
                        on:click=move |_| edit(Box::new(move |t: &mut Value| {
                            let mut values = values_of(&t[field]);
                            if i < values.len() { values.remove(i); }
                            write_values(t, field, values);
                        }))>"×"</button>
                </span>
            }
        })
        .collect_view();
    view! {
        <label>{label}</label>
        <div class="value-chips">{chips}</div>
        <TextValue entity=entity.to_owned() value=String::new()
            pick=move |text: String| {
                if text.is_empty() { return; }
                edit(Box::new(move |t: &mut Value| {
                    let mut values = values_of(&t[field]);
                    let text = json!(text);
                    if !values.contains(&text) { values.push(text); }
                    write_values(t, field, values);
                }));
            } />
    }
    .into_any()
}

/// A sensor with numbers: any new reading, or going below, above or between levels.
fn level_form(
    trigger: &Value,
    entity: &str,
    edit: impl Fn(Edit) + Clone + Send + Sync + 'static,
) -> AnyView {
    let watch = Watch::of(trigger);
    let above = trigger["above"].as_f64();
    let below = trigger["below"].as_f64();
    let field = trigger["field"].as_str().map(str::to_owned);
    let now = entity.parse::<EntityId>().ok().and_then(|id| {
        expect_context::<Home>().states.with_untracked(|states| {
            let state = states.get(&id)?.state.as_ref()?;
            let value = match &field {
                Some(field) => state.field(field)?,
                None => state.primary(),
            };
            match value {
                irori_types::Typed::Number(n) => Some(n),
                _ => None,
            }
        })
    });
    let start = now.map_or(30.0, f64::round);
    let edit_watch = edit.clone();
    let level = |field: &'static str, value: Option<f64>, edit: Box<dyn Fn(Edit) + Send + Sync>| {
        view! {
            <input type="number" step="any" prop:value=value.map(|v| v.to_string()).unwrap_or_default()
                on:change=move |e| {
                    let Ok(n) = event_target_value(&e).trim().parse::<f64>() else { return };
                    edit(Box::new(move |t: &mut Value| t[field] = json!(n)));
                } />
        }
    };
    let (e_above, e_below) = (edit.clone(), edit);
    view! {
        <label>"Fires when it"</label>
        <div class="row test">
            <select on:change=move |e| {
                let picked = event_target_value(&e);
                edit_watch(Box::new(move |t: &mut Value| {
                    let Some(o) = t.as_object_mut() else { return };
                    o.remove("to");
                    o.remove("from");
                    let (a, b) = (o.remove("above"), o.remove("below"));
                    let keep = |v: Option<Value>| v.unwrap_or_else(|| json!(start));
                    match picked.as_str() {
                        "below" => { o.insert("below".into(), keep(b.or(a))); }
                        "above" => { o.insert("above".into(), keep(a.or(b))); }
                        "between" => {
                            let low = a.and_then(|v| v.as_f64()).unwrap_or(start);
                            let high = b.and_then(|v| v.as_f64()).filter(|h| *h > low).unwrap_or(low + 10.0);
                            o.insert("above".into(), json!(low));
                            o.insert("below".into(), json!(high));
                        }
                        _ => {}
                    }
                }));
            }>
                <option value="change" selected=watch == Watch::Change>"has a new reading"</option>
                <option value="below" selected=watch == Watch::Below>"goes below"</option>
                <option value="above" selected=watch == Watch::Above>"goes above"</option>
                <option value="between" selected=watch == Watch::Between>"goes between"</option>
            </select>
            {matches!(watch, Watch::Above | Watch::Between)
                .then(|| level("above", above, Box::new(e_above)))}
            {(watch == Watch::Between).then(|| view! { <span class="muted">"and"</span> })}
            {matches!(watch, Watch::Below | Watch::Between)
                .then(|| level("below", below, Box::new(e_below)))}
        </div>
        {(watch != Watch::Change).then(|| view! {
            <p class="muted" style="font-size:.8rem">
                "Only when it crosses the level, not while it is already there."
                {now.map(|n| format!(" It reads {n} now."))}
            </p>
        })}
    }
    .into_any()
}
