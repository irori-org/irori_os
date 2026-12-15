//! A condition to fill in rather than write: things checked against values, and windows of the
//! day ("after 14:00", "from sunset until sunrise"), joined by "and" or "or". It's written as
//! the condition it stands for — `state` for on/off and text, an expression for numbers,
//! `time` and `sun` for windows, `all`/`any` around several — so a run's trace shows every
//! value it read, and an unavailable device counts the way a condition on it always has. A
//! condition that isn't one of these is edited as an expression, or as JSON.

use irori_types::{EntityId, ValueShape};
use leptos::prelude::*;
use serde_json::{Value, json};

use crate::inspector::{EntityPicker, lasting};
use crate::widgets::{Choice, Combo};
use crate::windows::Windows;
use crate::{Home, clock_forms, model};

/// How one thing is checked.
#[derive(Debug, Clone, PartialEq)]
pub enum Test {
    /// A number: `num('…') < 30`.
    Num { op: &'static str, value: f64 },
    /// On or off, open or closed…
    Flag(bool),
    /// A text, or not that text.
    Text { equal: bool, value: String },
}

/// One thing in the home, and how it's checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Thing {
    pub entity: String,
    /// Which of its values is checked, when not the main one: a blind's `position`.
    pub field: Option<String>,
    pub test: Test,
}

/// One check: a thing in the home, or a window of the day.
#[derive(Debug, Clone, PartialEq)]
pub enum Clause {
    Thing(Thing),
    /// A `time` or `sun` condition, kept as it's written: its form edits it in place.
    Window(Value),
}

/// A window to start from: through the night by the clock, or by the sun.
pub fn fresh_window(sun: bool) -> Value {
    if sun {
        json!({ "type": "sun", "after": "sunset", "before": "sunrise" })
    } else {
        json!({ "type": "time", "after": "22:00", "before": "06:00" })
    }
}

/// Every check, and whether any one holding is enough.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Checks {
    pub clauses: Vec<Clause>,
    pub any: bool,
}

pub const NUM_OPS: [(&str, &str); 6] = [
    ("<", "is below"),
    ("<=", "is at most"),
    ("==", "is exactly"),
    ("!=", "is not"),
    (">=", "is at least"),
    (">", "is above"),
];

/// A quoted name at the start of `text` (an entity id, a field), and what follows it.
fn name(text: &str) -> Option<(&str, &str)> {
    let quote = text.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let rest = &text[1..];
    let end = rest.find(quote)?;
    let name = &rest[..end];
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        .then_some((name, rest[end + 1..].trim_start()))
}

/// What's read by `f('…')` or `f('…', 'field')` at the start of `text`, and what follows it.
fn call<'a>(text: &'a str, f: &str) -> Option<(Read<'a>, &'a str)> {
    let rest = text.strip_prefix(f)?.strip_prefix('(')?.trim_start();
    let (id, rest) = name(rest)?;
    let (field, rest) = match rest.strip_prefix(',') {
        Some(rest) => {
            let (field, rest) = name(rest.trim_start())?;
            (Some(field), rest)
        }
        None => (None, rest),
    };
    Some(((id, field), rest.strip_prefix(')')?.trim()))
}

/// An entity id, and the name of one of its values when it isn't the main one.
type Read<'a> = (&'a str, Option<&'a str>);

/// `'id'` or `'id', 'field'`: what goes between a function's brackets.
fn read_args(entity: &str, field: Option<&str>) -> String {
    match field {
        Some(field) => format!("'{entity}', '{field}'"),
        None => format!("'{entity}'"),
    }
}

fn quoted(text: &str) -> Option<String> {
    let quote = text.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let inner = text[1..].strip_suffix(quote)?;
    (!inner.contains(['\'', '"', '\\'])).then(|| inner.to_owned())
}

impl Thing {
    /// One check written as an expression: `num('…') < 30`, `on('…')`, `!on('…')`,
    /// `text('…') == 'x'`.
    fn parse_expr(text: &str) -> Option<Self> {
        let text = text.trim();
        let clause = |(id, field): Read, test| {
            Some(Self {
                entity: id.into(),
                field: field.map(str::to_owned),
                test,
            })
        };
        if let Some(rest) = text.strip_prefix('!')
            && let Some((id, "")) = call(rest.trim_start(), "on")
        {
            return clause(id, Test::Flag(false));
        }
        if let Some((id, "")) = call(text, "on") {
            return clause(id, Test::Flag(true));
        }
        if let Some((id, rest)) = call(text, "num") {
            // Longest first, so `<=` isn't read as `<`.
            let op = ["<=", ">=", "==", "!=", "<", ">"]
                .into_iter()
                .find(|op| rest.starts_with(op))?;
            let value: f64 = rest[op.len()..].trim().parse().ok()?;
            let op = NUM_OPS.iter().find(|(o, _)| *o == op)?.0;
            return clause(id, Test::Num { op, value });
        }
        if let Some((id, rest)) = call(text, "text") {
            let (equal, value) = match rest.strip_prefix("==") {
                Some(value) => (true, value),
                None => (false, rest.strip_prefix("!=")?),
            };
            return clause(
                id,
                Test::Text {
                    equal,
                    value: quoted(value.trim())?,
                },
            );
        }
        None
    }

    /// One check from a condition: a `state` without availability, the `not` of one, or an
    /// expression that's one check.
    fn from_condition(condition: &Value) -> Option<Self> {
        match condition["type"].as_str()? {
            "state" if condition.get("availability").is_none() => {
                let entity = condition["entity"].as_str()?.to_owned();
                let field = condition["field"].as_str().map(str::to_owned);
                let test = match &condition["is"] {
                    Value::Bool(on) => Test::Flag(*on),
                    Value::String(text) => Test::Text {
                        equal: true,
                        value: text.clone(),
                    },
                    Value::Number(n) => Test::Num {
                        op: "==",
                        value: n.as_f64()?,
                    },
                    _ => return None,
                };
                Some(Self {
                    entity,
                    field,
                    test,
                })
            }
            "not" => {
                let inner = Self::from_condition(&condition["condition"])?;
                let test = match inner.test {
                    Test::Flag(on) => Test::Flag(!on),
                    Test::Text { equal, value } => Test::Text {
                        equal: !equal,
                        value,
                    },
                    // `not num < 30` isn't `num >= 30` when the sensor can't be read.
                    Test::Num { .. } => return None,
                };
                Some(Self {
                    entity: inner.entity,
                    field: inner.field,
                    test,
                })
            }
            "expr" => Self::parse_expr(condition["expr"].as_str()?),
            _ => None,
        }
    }

    /// The condition this check is.
    fn render(&self) -> Value {
        let entity = &self.entity;
        let state = |is: Value| {
            let mut state = json!({ "type": "state", "entity": entity });
            if let Some(field) = &self.field {
                state["field"] = json!(field);
            }
            state["is"] = is;
            state
        };
        match &self.test {
            Test::Flag(on) => state(json!(on)),
            Test::Text { equal: true, value } => state(json!(value)),
            Test::Text {
                equal: false,
                value,
            } => json!({ "type": "not", "condition": state(json!(value)) }),
            Test::Num { op, value } => {
                let read = read_args(entity, self.field.as_deref());
                json!({ "type": "expr", "expr": format!("num({read}) {op} {value}") })
            }
        }
    }

    /// A first check for `entity`, fitting what kind of thing it is.
    pub fn fresh(entity: &str, home: &Home) -> Self {
        Self::fresh_for(entity, None, home)
    }

    /// A first check for one of `entity`'s values: its main one, or `field`.
    pub fn fresh_for(entity: &str, field: Option<&str>, home: &Home) -> Self {
        let test = match home.watched_shape(entity, field) {
            ValueShape::Number => Test::Num {
                op: "<",
                value: 30.0,
            },
            ValueShape::Text => Test::Text {
                equal: true,
                value: entity
                    .parse::<EntityId>()
                    .ok()
                    .filter(|_| field.is_none())
                    .and_then(|id| home.texts(&id).into_iter().next())
                    .unwrap_or_default(),
            },
            ValueShape::Bool => Test::Flag(true),
        };
        Self {
            entity: entity.to_owned(),
            field: field.map(str::to_owned),
            test,
        }
    }

    /// Whether this check holds right now, or `None` if the thing can't be read (unavailable,
    /// unknown, not there). Reads the home's states, so a view using it follows them.
    pub fn holds_now(&self, home: &Home) -> Option<bool> {
        let id = self.entity.parse::<EntityId>().ok()?;
        home.states.with(|states| {
            let state = states.get(&id)?;
            if state.availability != irori_types::Availability::Available {
                return None;
            }
            let value = match &self.field {
                Some(field) => state.state.as_ref()?.field(field)?.to_json(),
                None => irori_rules_value(state.state.as_ref()?),
            };
            match (&self.test, value) {
                (Test::Flag(on), Value::Bool(now)) => Some(*on == now),
                (Test::Text { equal, value }, Value::String(now)) => {
                    Some((value == &now) == *equal)
                }
                (Test::Num { op, value }, Value::Number(now)) => {
                    let now = now.as_f64()?;
                    Some(match *op {
                        "<" => now < *value,
                        "<=" => now <= *value,
                        "==" => (now - value).abs() < f64::EPSILON,
                        "!=" => (now - value).abs() >= f64::EPSILON,
                        ">=" => now >= *value,
                        _ => now > *value,
                    })
                }
                _ => None,
            }
        })
    }

    fn words(&self, home: &Home) -> String {
        let id = self.entity.parse::<EntityId>().ok();
        let name = id
            .as_ref()
            .map_or_else(|| self.entity.clone(), |id| home.name(id));
        let name = match &self.field {
            Some(field) => format!("{name}'s {}", field.replace('_', " ")),
            None => name,
        };
        match &self.test {
            Test::Flag(on) => {
                let (yes, no) = id
                    .as_ref()
                    .filter(|_| self.field.is_none())
                    .map_or(("on", "off"), |id| home.flag_words(id));
                format!("{name} {}", if *on { yes } else { no })
            }
            Test::Num { op, value } => {
                let op = match *op {
                    "<" => "below",
                    "<=" => "at most",
                    "==" => "is",
                    "!=" => "is not",
                    ">=" => "at least",
                    _ => "above",
                };
                format!("{name} {op} {value}")
            }
            Test::Text { equal, value } => {
                format!("{name} {} “{value}”", if *equal { "is" } else { "is not" })
            }
        }
    }
}

impl Clause {
    /// One check from a condition: a window of the day, or a thing checked.
    fn from_condition(condition: &Value) -> Option<Self> {
        match condition["type"].as_str()? {
            "time" | "sun" => Some(Self::Window(condition.clone())),
            _ => Thing::from_condition(condition).map(Self::Thing),
        }
    }

    /// The condition this check is.
    fn render(&self) -> Value {
        match self {
            Self::Thing(thing) => thing.render(),
            Self::Window(window) => window.clone(),
        }
    }

    /// A first check for `entity`, fitting what kind of thing it is.
    pub fn fresh(entity: &str, home: &Home) -> Self {
        Self::Thing(Thing::fresh(entity, home))
    }

    /// Whether this check holds right now, or `None` if that can't be told: the thing can't be
    /// read, or the home has no time zone to tell the time by. Reads the home's states and
    /// the engine's word on windows, so a view using it follows both.
    pub fn holds_now(&self, home: &Home, windows: &Windows) -> Option<bool> {
        match self {
            Self::Thing(thing) => thing.holds_now(home),
            Self::Window(window) => windows.told(window)?.holds,
        }
    }

    /// The check as a line on its node: "Occupancy detected", "after 14:00".
    pub fn line(&self, home: &Home) -> String {
        self.words(home)
    }

    fn words(&self, home: &Home) -> String {
        match self {
            Self::Thing(thing) => thing.words(home),
            Self::Window(window) => clock_forms::window_words(window),
        }
    }
}

impl Checks {
    /// Sets how the thing at `i` is checked.
    fn set_test(&mut self, i: usize, test: Test) {
        if let Some(Clause::Thing(thing)) = self.clauses.get_mut(i) {
            thing.test = test;
        }
    }

    /// The checks a condition is, or `None` if it's more than checks can say.
    pub fn from_condition(condition: &Value) -> Option<Self> {
        match condition["type"].as_str()? {
            kind @ ("all" | "any") => {
                let clauses = condition["conditions"]
                    .as_array()?
                    .iter()
                    .map(Clause::from_condition)
                    .collect::<Option<Vec<_>>>()?;
                (!clauses.is_empty()).then_some(Self {
                    clauses,
                    any: kind == "any",
                })
            }
            // Written before there were checks: several joined in one expression.
            "expr" => Self::parse_expr(condition["expr"].as_str()?),
            _ => Clause::from_condition(condition).map(|clause| Self {
                clauses: vec![clause],
                any: false,
            }),
        }
    }

    /// Checks joined in one expression, all by `&&` or all by `||`.
    fn parse_expr(expr: &str) -> Option<Self> {
        let expr = expr.trim();
        let (any, parts): (bool, Vec<&str>) = match (expr.contains("&&"), expr.contains("||")) {
            (true, true) => return None,
            (false, true) => (true, expr.split("||").collect()),
            _ => (false, expr.split("&&").collect()),
        };
        let clauses = parts
            .into_iter()
            .map(|part| Thing::parse_expr(part).map(Clause::Thing))
            .collect::<Option<Vec<_>>>()?;
        Some(Self { clauses, any })
    }

    /// The condition these checks are.
    pub fn render(&self) -> Value {
        match self.clauses.as_slice() {
            [] => json!({ "type": "expr", "expr": "true" }),
            [one] => one.render(),
            many => json!({
                "type": if self.any { "any" } else { "all" },
                "conditions": many.iter().map(Clause::render).collect::<Vec<_>>(),
            }),
        }
    }

    /// Something to start from: the first sensor with a number, if there is one.
    pub fn starter(home: &Home) -> Self {
        let entity = home.entities.with_untracked(|entities| {
            entities
                .iter()
                .find(|e| e.capabilities.primary_shape() == Some(ValueShape::Number))
                .or_else(|| entities.iter().find(|e| lasting().contains(&e.id.kind())))
                .map(|e| e.id.to_string())
        });
        Self {
            clauses: entity
                .map(|e| Clause::fresh(&e, home))
                .into_iter()
                .collect(),
            any: false,
        }
    }

    /// The checks as a sentence: "Illuminance below 600 and Occupancy detected".
    pub fn words(&self, home: &Home) -> String {
        self.clauses
            .iter()
            .map(|clause| clause.words(home))
            .collect::<Vec<_>>()
            .join(if self.any { " or " } else { " and " })
    }
}

/// A simple expression as a sentence, or `None` for one that isn't checks.
pub fn expr_words(expr: &str, home: &Home) -> Option<String> {
    Checks::parse_expr(expr).map(|checks| checks.words(home))
}

/// A text a sensor can have: what it has said over the last day offered to pick, or typed.
#[component]
pub fn TextValue(
    entity: String,
    value: String,
    #[prop(optional)] allow_any: bool,
    pick: impl Fn(String) + Send + Sync + 'static,
) -> impl IntoView {
    let home = expect_context::<Home>();
    let choices = Signal::derive(move || {
        let mut choices: Vec<Choice> = entity
            .parse::<EntityId>()
            .map(|id| home.texts(&id))
            .unwrap_or_default()
            .into_iter()
            .map(|text| Choice::new(text.clone(), text))
            .collect();
        let now = entity.parse::<EntityId>().ok().and_then(|id| {
            home.states.with(|states| {
                states
                    .get(&id)
                    .and_then(|state| match state.state.as_ref() {
                        Some(state) => match state.primary() {
                            irori_types::Typed::Text(text) => Some(text),
                            _ => None,
                        },
                        None => None,
                    })
            })
        });
        for choice in &mut choices {
            if now.as_deref() == Some(choice.value.as_str()) {
                choice.detail = "now".into();
            }
        }
        if allow_any {
            choices.insert(0, Choice::new("", "any change"));
        }
        choices
    });
    view! {
        <Combo
            choices=choices
            value=Signal::stored(value)
            custom=true
            placeholder="Pick or type a value…"
            pick=Callback::new(move |text: String| {
                pick(text.trim().chars().filter(|c| !matches!(c, '\'' | '"' | '\\')).collect())
            })
        />
    }
}

/// The checks to fill in: for each thing, a test that fits it — below or above a number, on or
/// off, a text or not — and for a window of the day, its dial or its arc; joined by "and" or
/// "or".
#[component]
pub fn ChecksForm(
    checks: Checks,
    edit: impl Fn(Box<dyn FnOnce(&mut Value)>) + Clone + Send + Sync + 'static,
) -> impl IntoView {
    let home = expect_context::<Home>();
    let count = checks.clauses.len();
    let put = move |next: Checks| {
        let condition = next.render();
        edit(Box::new(move |v: &mut Value| *v = condition));
    };
    let rows = checks
        .clauses
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, clause)| {
            let with = {
                let (checks, put) = (checks.clone(), put.clone());
                move |f: &dyn Fn(&mut Checks)| {
                    let mut next = checks.clone();
                    f(&mut next);
                    put(next);
                }
            };
            let joiner = (i > 0).then(|| {
                let any = checks.any;
                let with = with.clone();
                view! {
                    <div class="joiner">
                        <button type="button" class="join-toggle"
                            title="Switch every check between “and” and “or”"
                            on:click=move |_| with(&|c: &mut Checks| c.any = !c.any)>
                            <span class:on=!any>"and"</span>
                            <span class:on=any>"or"</span>
                        </button>
                    </div>
                }
            });
            let remove = (count > 1).then(|| {
                let with = with.clone();
                view! {
                    <button class="btn small" title="Remove this check"
                        on:click=move |_| with(&|c: &mut Checks| { c.clauses.remove(i); })>
                        "×"
                    </button>
                }
            });
            let body = match clause {
                Clause::Thing(thing) => {
                    let now = thing.entity.parse::<EntityId>().ok().and_then(|id| {
                        home.states.with_untracked(|states| {
                            states.get(&id).map(|s| model::state_words(s, &home))
                        })
                    });
                    let test_input = test_input(&thing, i, with.clone(), home);
                    let which = which_value(&thing, i, with.clone(), home);
                    let previous = thing.test.clone();
                    view! {
                        <div class="clause">
                            <div class="row">
                                <div class="grow">
                                    <EntityPicker value=thing.entity.clone() kinds=lasting()
                                        pick=move |id: String| {
                                            let mut fresh = Thing::fresh(&id, &home);
                                            // The same kind of test as before, where it still fits.
                                            if std::mem::discriminant(&fresh.test)
                                                == std::mem::discriminant(&previous)
                                                && !matches!(previous, Test::Text { .. })
                                            {
                                                fresh.test = previous.clone();
                                            }
                                            with(&|c: &mut Checks| {
                                                c.clauses[i] = Clause::Thing(fresh.clone());
                                            });
                                        } />
                                </div>
                                {remove}
                            </div>
                            {which}
                            <div class="row test">{test_input}</div>
                            {now.map(|n| view! { <div class="muted now-line">{format!("now {n}")}</div> })}
                        </div>
                    }
                    .into_any()
                }
                Clause::Window(window) => {
                    let sun = window["type"] == "sun";
                    // The window's own form, editing this check where it stands in the list.
                    let edit_window = {
                        let (checks, put) = (checks.clone(), put.clone());
                        move |f: Box<dyn FnOnce(&mut Value)>| {
                            let mut next = checks.clone();
                            if let Some(Clause::Window(window)) = next.clauses.get_mut(i) {
                                f(window);
                            }
                            put(next);
                        }
                    };
                    let form = if sun {
                        clock_forms::sun_window_form(&window, i, edit_window)
                    } else {
                        clock_forms::time_window_form(&window, i, edit_window)
                    };
                    view! {
                        <div class="clause window">
                            <div class="row">
                                <strong class="grow clause-title">
                                    {if sun { "The sun" } else { "The time of day" }}
                                </strong>
                                {remove}
                            </div>
                            {form}
                        </div>
                    }
                    .into_any()
                }
            };
            view! {
                {joiner}
                {body}
            }
        })
        .collect_view();
    let add = {
        let checks = checks.clone();
        move |clause: Option<Clause>| {
            let mut next = checks.clone();
            next.clauses.extend(clause);
            put(next);
        }
    };
    let (add_thing, add_time, add_sun) = (add.clone(), add.clone(), add);
    view! {
        {rows}
        <div class="add-checks">
            <span class="muted">{if count == 0 { "Check" } else { "And also check" }}</span>
            <button type="button" class="btn small"
                on:click=move |_| add_thing(Checks::starter(&home).clauses.into_iter().next())>
                "a device"
            </button>
            <button type="button" class="btn small"
                on:click=move |_| add_time(Some(Clause::Window(fresh_window(false))))>
                "the time"
            </button>
            <button type="button" class="btn small"
                on:click=move |_| add_sun(Some(Clause::Window(fresh_window(true))))>
                "the sun"
            </button>
        </div>
    }
}

/// Which of the thing's values is checked: its main one, or another by name. Nothing to choose
/// for a thing with only the one.
fn which_value(
    clause: &Thing,
    i: usize,
    with: impl Fn(&dyn Fn(&mut Checks)) + Clone + Send + Sync + 'static,
    home: Home,
) -> Option<AnyView> {
    let fields = home.fields(&clause.entity);
    if fields.is_empty() {
        return None;
    }
    let entity = clause.entity.clone();
    let options = fields
        .iter()
        .map(|f| {
            let name = f.name;
            view! {
                <option value=name selected=clause.field.as_deref() == Some(name)>
                    {name.replace('_', " ")}
                </option>
            }
        })
        .collect_view();
    Some(
        view! {
            <div class="row test">
                <select on:change=move |e| {
                    let picked = event_target_value(&e);
                    let field = (!picked.is_empty()).then_some(picked);
                    let fresh = Thing::fresh_for(&entity, field.as_deref(), &home);
                    with(&|c: &mut Checks| c.clauses[i] = Clause::Thing(fresh.clone()));
                }>
                    <option value="" selected=clause.field.is_none()>"its main value"</option>
                    {options}
                </select>
            </div>
        }
        .into_any(),
    )
}

/// The inputs for one check's test.
fn test_input(
    clause: &Thing,
    i: usize,
    with: impl Fn(&dyn Fn(&mut Checks)) + Clone + Send + Sync + 'static,
    home: Home,
) -> AnyView {
    match clause.test.clone() {
        Test::Num { op, value } => {
            let (with_op, with_value) = (with.clone(), with);
            view! {
                <select on:change=move |e| {
                    let picked = event_target_value(&e);
                    if let Some((op, _)) = NUM_OPS.iter().find(|(o, _)| *o == picked) {
                        with_op(&|c: &mut Checks| c.set_test(i, Test::Num { op, value }));
                    }
                }>
                    {NUM_OPS.iter().map(|(o, words)| view! {
                        <option value=*o selected=*o == op>{*words}</option>
                    }).collect_view()}
                </select>
                <input type="number" step="any" prop:value=value.to_string()
                    on:change=move |e| {
                        let Ok(value) = event_target_value(&e).trim().parse::<f64>() else { return };
                        with_value(&|c: &mut Checks| c.set_test(i, Test::Num { op, value }));
                    } />
            }
            .into_any()
        }
        Test::Flag(on) => {
            let (yes, no) = clause
                .entity
                .parse::<EntityId>()
                .ok()
                .filter(|_| clause.field.is_none())
                .map_or(("on", "off"), |id| home.flag_words(&id));
            view! {
                <select on:change=move |e| {
                    let on = event_target_value(&e) == "on";
                    with(&|c: &mut Checks| c.set_test(i, Test::Flag(on)));
                }>
                    <option value="on" selected=on>{format!("is {yes}")}</option>
                    <option value="off" selected=!on>{format!("is {no}")}</option>
                </select>
            }
            .into_any()
        }
        Test::Text { equal, value } => {
            let (with_equal, with_value) = (with.clone(), with);
            let kept = value.clone();
            view! {
                <select on:change=move |e| {
                    let equal = event_target_value(&e) == "is";
                    let value = kept.clone();
                    with_equal(&|c: &mut Checks| {
                        c.set_test(i, Test::Text { equal, value: value.clone() });
                    });
                }>
                    <option value="is" selected=equal>"is"</option>
                    <option value="not" selected=!equal>"is not"</option>
                </select>
                <div class="grow">
                    {match clause.field {
                        // One of its other values: nothing lists what it can say, so it's typed.
                        Some(_) => view! {
                            <input type="text" prop:value=value
                                on:change=move |e| {
                                    let text = event_target_value(&e).trim().to_owned();
                                    with_value(&|c: &mut Checks| {
                                        c.set_test(i, Test::Text { equal, value: text.clone() });
                                    });
                                } />
                        }
                        .into_any(),
                        None => view! {
                            <TextValue entity=clause.entity.clone() value=value
                                pick=move |text: String| with_value(&|c: &mut Checks| {
                                    c.set_test(i, Test::Text { equal, value: text.clone() });
                                }) />
                        }
                        .into_any(),
                    }}
                </div>
            }
            .into_any()
        }
    }
}

/// A state's plain value, the way checks compare it: `true`, `21.5`, `"paused"`.
fn irori_rules_value(state: &irori_types::State) -> Value {
    state.primary().to_json()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(condition: Value) {
        let checks = Checks::from_condition(&condition).unwrap_or_else(|| panic!("{condition}"));
        assert_eq!(checks.render(), condition);
    }

    #[test]
    fn conditions_read_as_checks_and_write_back_the_same() {
        round_trip(json!({ "type": "state", "entity": "switch.night", "is": true }));
        round_trip(json!({ "type": "expr", "expr": "num('sensor.lux') < 600" }));
        // One of a thing's other values, by name.
        round_trip(json!({ "type": "expr", "expr": "num('cover.blind', 'position') > 50" }));
        round_trip(
            json!({ "type": "state", "entity": "climate.hall", "field": "hvac_action", "is": "heating" }),
        );
        round_trip(json!({ "type": "not", "condition":
            { "type": "state", "entity": "fan.attic", "field": "direction", "is": "reverse" } }));
        round_trip(json!({ "type": "not", "condition":
            { "type": "state", "entity": "sensor.tv", "is": "playing" } }));
        round_trip(json!({ "type": "all", "conditions": [
            { "type": "state", "entity": "binary_sensor.sofa", "is": true },
            { "type": "not", "condition": { "type": "state", "entity": "sensor.tv", "is": "playing" } },
            { "type": "expr", "expr": "num('sensor.lux') >= 12.5" },
        ] }));
        round_trip(json!({ "type": "any", "conditions": [
            { "type": "state", "entity": "switch.a", "is": false },
            { "type": "state", "entity": "switch.b", "is": true },
        ] }));
    }

    #[test]
    fn a_window_of_the_day_is_a_check_like_any_other() {
        // Alone, and among things checked; written back exactly as it was, offsets and all.
        round_trip(json!({ "type": "time", "after": "19:45" }));
        round_trip(
            json!({ "type": "sun", "after": "sunset", "before": "sunrise",
            "after_offset": "-30m", "before_offset": "15m" }),
        );
        round_trip(json!({ "type": "all", "conditions": [
            { "type": "state", "entity": "binary_sensor.sofa", "is": true },
            { "type": "time", "after": "14:00", "before": "15:00", "weekday": ["sat", "sun"] },
            { "type": "sun", "before": "dusk" },
        ] }));
        let checks = Checks::from_condition(&json!({ "type": "any", "conditions": [
            { "type": "sun", "after": "sunset" },
            { "type": "state", "entity": "switch.night", "is": true },
        ] }))
        .expect("a window and a thing");
        assert!(checks.any);
        assert!(matches!(checks.clauses[0], Clause::Window(_)));
        assert!(matches!(checks.clauses[1], Clause::Thing(_)));
    }

    #[test]
    fn an_expression_of_checks_is_read_as_checks() {
        let checks = Checks::from_condition(&json!({ "type": "expr",
            "expr": "!on('binary_sensor.door') || text('sensor.washer') == 'rinse'" }))
        .expect("an expression of checks");
        assert!(checks.any);
        assert_eq!(
            checks.clauses[0],
            Clause::Thing(Thing {
                entity: "binary_sensor.door".into(),
                field: None,
                test: Test::Flag(false),
            })
        );
        assert_eq!(
            checks.render(),
            json!({ "type": "any", "conditions": [
                { "type": "state", "entity": "binary_sensor.door", "is": false },
                { "type": "state", "entity": "sensor.washer", "is": "rinse" },
            ] })
        );
    }

    #[test]
    fn anything_more_stays_an_expression() {
        for condition in [
            json!({ "type": "expr", "expr": "num('sensor.a') < 3 && on('switch.b') || on('switch.c')" }),
            json!({ "type": "expr", "expr": "num('sensor.a') + 2 < 3" }),
            json!({ "type": "expr", "expr": "var('x') == 1" }),
            json!({ "type": "state", "entity": "sensor.a", "availability": "unavailable" }),
            json!({ "type": "not", "condition": { "type": "expr", "expr": "num('sensor.a') < 3" } }),
            json!({ "type": "all", "conditions": [
                { "type": "any", "conditions": [{ "type": "state", "entity": "switch.a", "is": true }] }
            ] }),
        ] {
            assert_eq!(Checks::from_condition(&condition), None, "{condition}");
        }
    }
}
