//! The parts of a settings form for choosing entities and for filling in rows: `"format":
//! "entity"`, a list of those, and a list of flat objects (`docs/specs/extensions.md` §6.3).

use std::collections::BTreeMap;

use leptos::prelude::*;
use serde_json::Value;

use crate::api::Home;
use crate::settings_form::{Field, FieldKind};

/// Which entities a field can hold: the schema's `x-irori-entity`. Empty means any.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wanted {
    kind: Option<String>,
    device_class: Vec<String>,
    state_class: Vec<String>,
    /// Words that an entity for this field often has in its name, lower case. Those are offered
    /// first. The person chooses.
    words: Vec<String>,
}

const ENTITY: &str = "x-irori-entity";

impl Wanted {
    pub fn of(field_schema: &Value) -> Self {
        let Some(wanted) = field_schema.get(ENTITY) else {
            return Self::default();
        };
        let words = |key: &str| -> Vec<String> {
            wanted
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_lowercase)
                .collect()
        };
        Self {
            kind: wanted
                .get("kind")
                .and_then(Value::as_str)
                .map(str::to_owned),
            device_class: words("device_class"),
            state_class: words("state_class"),
            words: words("words"),
        }
    }

    fn fits(&self, entity: &irori_types::Entity) -> bool {
        let kind = entity.id.as_str().split('.').next().unwrap_or_default();
        if self.kind.as_ref().is_some_and(|wanted| wanted != kind) {
            return false;
        }
        if self.device_class.is_empty() && self.state_class.is_empty() {
            return true;
        }
        let capabilities = serde_json::to_value(&entity.capabilities).unwrap_or_default();
        let one_of = |key: &str, wanted: &[String]| {
            wanted.is_empty()
                || capabilities
                    .get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|has| wanted.iter().any(|wanted| wanted == has))
        };
        one_of("device_class", &self.device_class) && one_of("state_class", &self.state_class)
    }

    fn suggests(&self, named: &str) -> bool {
        let named = named.to_lowercase();
        self.words.iter().any(|word| named.contains(word))
    }
}

/// An entity to choose, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Offer {
    id: String,
    words: String,
    suggested: bool,
}

/// The entities of the home that fit, by name: the entity, its device, its area and what it says
/// now.
fn offers(home: &Home, wanted: &Wanted) -> Vec<Offer> {
    let mut found: Vec<Offer> = home
        .entities
        .iter()
        .filter(|entity| wanted.fits(entity))
        .map(|entity| {
            let device = entity
                .device_id
                .as_ref()
                .and_then(|id| home.devices.iter().find(|device| &device.id == id));
            let area = entity
                .area_id
                .as_ref()
                .and_then(|id| home.area(id))
                .map(|area| area.name.to_string())
                .or_else(|| home.area_of(device?));
            let state = home
                .states
                .iter()
                .find(|state| state.entity_id == entity.id);
            let mut parts = vec![entity.name.to_string()];
            parts.extend(device.map(|device| device.name.to_string()));
            parts.dedup();
            let suggested = wanted.suggests(&parts.join(" "));
            parts.extend(area);
            parts.extend(
                state
                    .filter(|state| state.state.is_some())
                    .map(|state| crate::device::reading_of(entity, state)),
            );
            Offer {
                id: entity.id.to_string(),
                words: parts.join(" · "),
                suggested,
            }
        })
        .collect();
    found.sort_by_key(|offer| (offer.words.to_lowercase(), offer.id.clone()));
    found
}

/// A list to choose one entity from. What is chosen stays in it when the home no longer has it,
/// and says so.
#[component]
pub fn EntitySelect(
    wanted: Wanted,
    /// What a screen reader calls it, where it has no label of its own.
    #[prop(into)]
    name: String,
    #[prop(into)] value: Signal<String>,
    /// What choosing nothing is called.
    #[prop(default = "None")]
    nothing: &'static str,
    #[prop(into)] on_pick: Callback<String>,
) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    // The list is made again when entities come or go, not with every reading: that would close
    // it under a person's finger.
    let count = Memo::new(move |_| live.home.with(|home| home.entities.len()));
    let options = move || {
        count.track();
        let chosen = value.get();
        let offers = live.home.with_untracked(|home| offers(home, &wanted));
        let gone = !chosen.is_empty() && !offers.iter().any(|offer| offer.id == chosen);
        let option = |offer: Offer| {
            let selected = offer.id == chosen;
            view! { <option value=offer.id selected=selected>{offer.words}</option> }
        };
        let (suggested, others): (Vec<Offer>, Vec<Offer>) =
            offers.into_iter().partition(|offer| offer.suggested);
        let others = others.into_iter().map(option).collect_view();
        view! {
            <option value="" selected=chosen.is_empty()>{nothing}</option>
            {gone.then(|| view! {
                <option value=chosen.clone() selected=true>
                    {format!("{chosen} (not in the home, or not the right type)")}
                </option>
            })}
            {if suggested.is_empty() {
                others.into_any()
            } else {
                view! {
                    <optgroup label="Suggested">
                        {suggested.into_iter().map(option).collect_view()}
                    </optgroup>
                    <optgroup label="Others">{others}</optgroup>
                }
                .into_any()
            }}
        }
    };
    view! {
        <select aria-label=name on:change:target=move |ev| on_pick.run(ev.target().value())>
            {options}
        </select>
    }
}

/// The entity ids a field's text holds: a JSON array, or nothing.
fn ids(text: &str) -> Vec<String> {
    serde_json::from_str(text).unwrap_or_default()
}

/// A list of values as a field's text. An empty list is blank, so the field counts as cleared.
fn text_of<T: serde::Serialize>(values: &[T]) -> String {
    if values.is_empty() {
        return String::new();
    }
    serde_json::to_string(values).unwrap_or_default()
}

/// Several entities: those chosen, each with a button to take it off, and a list to add one.
#[component]
pub fn EntityList(
    #[prop(into)] name: String,
    wanted: Wanted,
    value: RwSignal<String>,
    touched: RwSignal<bool>,
) -> impl IntoView {
    let change = move |to: Vec<String>| {
        value.set(text_of(&to));
        touched.set(true);
    };
    let add_name = format!("Add to {name}");
    let each = wanted.clone();
    view! {
        <div class="settings-list" role="group" aria-label=name>
            {move || {
                let all = ids(&value.get());
                all.iter()
                    .enumerate()
                    .map(|(n, id)| {
                        let (replaced, without) = (all.clone(), {
                            let mut all = all.clone();
                            all.remove(n);
                            all
                        });
                        let id = id.clone();
                        view! {
                            <div class="settings-list-row">
                                <EntitySelect
                                    wanted=each.clone()
                                    name=format!("Entity {}", n + 1)
                                    value=Signal::derive(move || id.clone())
                                    nothing="Remove"
                                    on_pick=move |picked: String| {
                                        let mut all = replaced.clone();
                                        if picked.is_empty() || all.contains(&picked) {
                                            all.remove(n);
                                        } else {
                                            all[n] = picked;
                                        }
                                        change(all);
                                    }
                                />
                                <button
                                    type="button"
                                    class="press"
                                    on:click=move |_| change(without.clone())
                                >
                                    "Remove"
                                </button>
                            </div>
                        }
                    })
                    .collect_view()
            }}
            {move || {
                // Made again after each choice, so it goes back to saying "Add".
                value.track();
                view! {
                    <EntitySelect
                        wanted=wanted.clone()
                        name=add_name.clone()
                        value=Signal::derive(String::new)
                        nothing="Add…"
                        on_pick=move |picked: String| {
                            let mut all = value.with_untracked(|text| ids(text));
                            if !picked.is_empty() && !all.contains(&picked) {
                                all.push(picked);
                            }
                            change(all);
                        }
                    />
                }
            }}
        </div>
    }
}

/// One row's cells as text, by column.
pub type Cells = BTreeMap<String, String>;

/// The rows a field's text holds.
pub fn rows_in(text: &str) -> Vec<Cells> {
    serde_json::from_str(text).unwrap_or_default()
}

/// The saved rows as a field's text: each cell as the text its box shows.
pub fn rows_as_text(saved: &[Value]) -> String {
    let rows: Vec<Cells> = saved
        .iter()
        .filter_map(Value::as_object)
        .map(|row| {
            row.iter()
                .filter_map(|(key, value)| {
                    let text = match value {
                        Value::String(text) => text.clone(),
                        Value::Number(_) | Value::Bool(_) => value.to_string(),
                        _ => return None,
                    };
                    Some((key.clone(), text))
                })
                .collect()
        })
        .collect();
    text_of(&rows)
}

/// One row on the page: a number of its own, so that removing one leaves the others' boxes be.
#[derive(Debug, Clone)]
struct Line {
    key: usize,
    cells: BTreeMap<String, RwSignal<String>>,
}

/// Rows to fill in, each with the same few fields.
#[component]
pub fn RowsField(
    #[prop(into)] name: String,
    columns: Vec<Field>,
    value: RwSignal<String>,
    touched: RwSignal<bool>,
) -> impl IntoView {
    let next = StoredValue::new(0usize);
    let line = {
        let columns = columns.clone();
        move |cells: &Cells| {
            let key = next.get_value();
            next.set_value(key + 1);
            Line {
                key,
                cells: columns
                    .iter()
                    .map(|column| {
                        let text = cells.get(&column.key).cloned().unwrap_or_default();
                        (column.key.clone(), RwSignal::new(text))
                    })
                    .collect(),
            }
        }
    };
    let lines = RwSignal::new(
        value
            .with_untracked(|text| rows_in(text))
            .iter()
            .map(&line)
            .collect::<Vec<Line>>(),
    );
    let changed = move || {
        let rows: Vec<Cells> = lines.with_untracked(|lines| {
            lines
                .iter()
                .map(|line| {
                    line.cells
                        .iter()
                        .map(|(key, text)| (key.clone(), text.get_untracked()))
                        .filter(|(_, text)| !text.trim().is_empty())
                        .collect()
                })
                .collect()
        });
        value.set(text_of(&rows));
        touched.set(true);
    };
    let add = {
        let columns = columns.clone();
        move |_| {
            // A new row is usually one more of the same plan: it starts with the last one's
            // choices and dates, and blank otherwise.
            let like: Cells = lines.with_untracked(|lines| {
                let Some(last) = lines.last() else {
                    return Cells::new();
                };
                columns
                    .iter()
                    .filter(|column| matches!(column.kind, FieldKind::Choice(_) | FieldKind::Date))
                    .filter_map(|column| {
                        let text = last.cells.get(&column.key)?.get_untracked();
                        Some((column.key.clone(), text))
                    })
                    .collect()
            });
            let new = line(&like);
            lines.update(|lines| lines.push(new));
            changed();
        }
    };
    view! {
        <div class="settings-rows" role="group" aria-label=name>
            <For
                each=move || lines.get()
                key=|line| line.key
                children=move |line| {
                    let key = line.key;
                    let cells = columns
                        .iter()
                        .filter_map(|column| {
                            let text = *line.cells.get(&column.key)?;
                            Some(cell(column, text, changed))
                        })
                        .collect_view();
                    view! {
                        <div class="settings-row">
                            {cells}
                            <button
                                type="button"
                                class="press"
                                on:click=move |_| {
                                    lines.update(|lines| lines.retain(|line| line.key != key));
                                    changed();
                                }
                            >
                                "Remove"
                            </button>
                        </div>
                    }
                }
            />
            <button type="button" class="press settings-row-add" on:click=add>"Add row"</button>
        </div>
    }
}

fn cell(
    column: &Field,
    text: RwSignal<String>,
    changed: impl Fn() + Copy + Send + Sync + 'static,
) -> AnyView {
    let set = move |to: String| {
        text.set(to);
        changed();
    };
    let options = |options: Vec<(String, String)>| {
        view! {
            <select on:change:target=move |ev| set(ev.target().value())>
                <option value="" selected=move || text.get().is_empty()></option>
                {options
                    .into_iter()
                    .map(|(option, words)| {
                        let this = option.clone();
                        view! {
                            <option value=option selected=move || text.get() == this>{words}</option>
                        }
                    })
                    .collect_view()}
            </select>
        }
        .into_any()
    };
    let typed = |kind: &'static str, step: Option<&'static str>| {
        let placeholder = column.placeholder.clone();
        view! {
            <input
                type=kind
                step=step
                placeholder=placeholder
                prop:value=text
                on:input:target=move |ev| set(ev.target().value())
            />
        }
        .into_any()
    };
    let control = match &column.kind {
        FieldKind::Choice(choices) => options(
            choices
                .iter()
                .map(|choice| (choice.clone(), capitalised(choice)))
                .collect(),
        ),
        FieldKind::Bool => options(vec![
            ("true".to_owned(), "Yes".to_owned()),
            ("false".to_owned(), "No".to_owned()),
        ]),
        FieldKind::Entity(wanted) => view! {
            <EntitySelect
                wanted=wanted.clone()
                name=column.label.clone()
                value=text
                on_pick=set
            />
        }
        .into_any(),
        FieldKind::Date => typed("date", None),
        FieldKind::Integer => typed("number", Some("1")),
        FieldKind::Number => typed("number", Some("any")),
        _ => typed("text", None),
    };
    view! {
        <label class="settings-cell">
            <span>{column.label.clone()}</span>
            {control}
        </label>
    }
    .into_any()
}

fn capitalised(text: &str) -> String {
    let mut text = text.replace('_', " ");
    if let Some(first) = text.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn home() -> Home {
        let sensor = |id: &str, name: &str, device: &str, class: &str, state: &str| {
            json!({
                "id": id, "protocol": "demo", "unique_id": id, "name": name, "device_id": device,
                "capabilities": {"kind": "sensor", "value_type": "number", "unit": "kWh",
                    "device_class": class, "state_class": state},
            })
        };
        let device = |id: &str, name: &str| json!({"id": id, "protocol": "demo", "unique_id": id, "name": name});
        serde_json::from_value(json!({
            "devices": [device("roof", "Solar inverter"), device("plug", "Fridge plug")],
            "entities": [
                sensor("sensor.fridge", "Energy", "plug", "energy", "total_increasing"),
                sensor("sensor.roof", "Energy", "roof", "energy", "total"),
                sensor("sensor.roof_power", "Power", "roof", "power", "measurement"),
            ],
            "states": [], "extensions": {},
        }))
        .expect("a home")
    }

    #[test]
    fn only_entities_that_fit_are_offered_and_likely_ones_are_marked() {
        let wanted = Wanted::of(&json!({"x-irori-entity": {
            "kind": "sensor", "device_class": ["energy"],
            "state_class": ["total", "total_increasing"], "words": ["Solar", "pv"],
        }}));
        let offered: Vec<(String, String, bool)> = offers(&home(), &wanted)
            .into_iter()
            .map(|offer| (offer.id, offer.words, offer.suggested))
            .collect();
        assert_eq!(
            offered,
            [
                ("sensor.fridge".into(), "Energy · Fridge plug".into(), false),
                ("sensor.roof".into(), "Energy · Solar inverter".into(), true),
            ]
        );
        // With no wishes, every entity is offered.
        assert_eq!(offers(&home(), &Wanted::of(&json!({}))).len(), 3);
    }

    #[test]
    fn rows_go_to_text_and_back() {
        let text = rows_as_text(&[json!({"price": 36.5, "from": "2026-01-01", "odd": [1]})]);
        let rows = rows_in(&text);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("price").map(String::as_str), Some("36.5"));
        assert_eq!(rows[0].get("odd"), None);
        assert_eq!(rows_as_text(&[]), "", "no rows is a blank field");
    }
}
