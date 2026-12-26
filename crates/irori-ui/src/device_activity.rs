//! The Activity card of a device's page: what happened on it in the last day, newest first, and
//! who or what caused each change (issue #234).
//!
//! The server puts the list together (`GET /api/devices/{id}/activity`), because only it can
//! leave out what a chatty sensor says before the list is cut to its length. The card asks again
//! when something on the device changes, rather than adding the change it was sent: a live change
//! doesn't say who caused it.

use std::collections::BTreeMap;
use std::time::Duration;

use irori_types::{Capabilities, DeviceId, Entity, EntityCategory, EntityId, SensorValueType};
use leptos::prelude::*;
use leptos::task::spawn_local;
use web_sys::js_sys::Date;
use web_sys::wasm_bindgen::{JsCast, JsValue};

use crate::api::{self, ActivityChange, Cause, CauseKind, What};

/// The entity whose history a line of the card asked for. The entity's own row watches it and
/// opens. Counted, so the same line clicked twice is two asks.
#[derive(Debug, Clone, Copy)]
pub struct ShowHistory(pub RwSignal<Option<(u32, EntityId)>>);

/// Lines shown at first, and how many more each time.
const AT_FIRST: usize = 8;
const MORE: usize = 25;

/// How long after a change the list is asked for again: long enough for the change and its
/// cause to be written, and for a burst to be one question.
const AFTER_CHANGE: Duration = Duration::from_millis(1_200);
/// The same with readings on, when something changes all the time.
const AFTER_READING: Duration = Duration::from_secs(5);

/// Entities of one device that go offline within this long of each other are one line.
const TOGETHER_MS: f64 = 5_000.0;

/// One line of the list.
#[derive(Debug, Clone, PartialEq)]
struct Line {
    /// The entity it is about; none for several at once.
    entity: Option<EntityId>,
    name: String,
    value: String,
    by: Option<String>,
    at_ms: f64,
}

/// The lines for `changes`, newest first as they come. `value` says a state in the words of the
/// entity's own row.
fn lines(
    changes: &[ActivityChange],
    entities: &BTreeMap<EntityId, Entity>,
    value: impl Fn(&Entity, &ActivityChange) -> String,
) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    // How many entities the last line is about, and what happened to them, while it can grow.
    let mut together: Option<(What, usize)> = None;
    for change in changes {
        // An entity that has left the device since has no name to say.
        let Some(entity) = entities.get(&change.state.entity_id) else {
            continue;
        };
        let at_ms = change.state.last_updated.as_jiff().as_millisecond() as f64;
        let grows = matches!(change.what, What::Offline | What::Online);
        if let (true, Some((what, count)), Some(last)) = (grows, &mut together, lines.last_mut())
            && *what == change.what
            && last.at_ms - at_ms <= TOGETHER_MS
        {
            *count += 1;
            last.entity = None;
            last.name = format!("{count} entities");
            continue;
        }
        together = grows.then_some((change.what, 1));
        lines.push(Line {
            entity: Some(entity.id.clone()),
            name: entity.name.to_string(),
            value: match change.what {
                What::Offline => "Offline".to_owned(),
                What::Online => "Online again".to_owned(),
                What::Pressed => "Pressed".to_owned(),
                What::Changed => value(entity, change),
            },
            by: change.by.as_ref().map(said_by),
            at_ms,
        });
    }
    lines
}

/// Who or what caused a change, as the end of a sentence.
fn said_by(cause: &Cause) -> String {
    match (cause.kind, cause.name.as_deref()) {
        (CauseKind::Person, Some(name)) => format!("by {name}"),
        (CauseKind::Person, None) => "by another user".to_owned(),
        (CauseKind::Program, Some(name)) => format!("by the program {name}"),
        (CauseKind::Program, None) => "by a program".to_owned(),
        (CauseKind::Flow, Some(name)) => format!("by the flow {name}"),
        (CauseKind::Flow, None) => "by a flow".to_owned(),
        (CauseKind::Extension, Some(name)) => format!("by the extension {name}"),
        (CauseKind::Extension, None) => "by an extension".to_owned(),
    }
}

/// Whether an entity only measures. The server decides what is in the list; this decides only
/// whether a change is worth asking it again for.
fn is_reading(entity: &Entity) -> bool {
    entity.entity_category == Some(EntityCategory::Diagnostic)
        || match &entity.capabilities {
            Capabilities::Sensor(sensor) => sensor.value_type == SensorValueType::Number,
            Capabilities::Weather(_) => true,
            _ => false,
        }
}

fn date(ms: f64) -> Date {
    Date::new(&JsValue::from_f64(ms))
}

/// The time of day in this browser's time: "11:55:34".
fn clock(ms: f64) -> String {
    let date = date(ms);
    format!(
        "{:02}:{:02}:{:02}",
        date.get_hours(),
        date.get_minutes(),
        date.get_seconds()
    )
}

/// The day a line is under: "Today" or "Yesterday", which is as far back as the list goes.
fn day(ms: f64) -> &'static str {
    let (then, now) = (date(ms), date(Date::now()));
    if then.get_date() == now.get_date() && then.get_month() == now.get_month() {
        "Today"
    } else {
        "Yesterday"
    }
}

#[component]
pub fn ActivityCard(
    device: DeviceId,
    /// Every entity of the device.
    entities: Vec<Entity>,
    /// Those with a row on this page that a line can open.
    opens: Vec<EntityId>,
) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let ShowHistory(show) = expect_context::<ShowHistory>();
    let entities: BTreeMap<EntityId, Entity> = entities
        .into_iter()
        .map(|entity| (entity.id.clone(), entity))
        .collect();
    let has_readings = entities.values().any(is_reading);
    // A device that only measures would otherwise say that nothing happened while it works.
    let only_readings = has_readings && entities.values().all(is_reading);
    let entities = StoredValue::new(entities);
    let opens = StoredValue::new(opens);

    let readings = RwSignal::new(only_readings);
    let answer = RwSignal::new(None::<Result<api::DeviceActivity, String>>);
    let shown = RwSignal::new(AT_FIRST);
    // Which question is the latest: an answer to an earlier one is dropped when it lands.
    let latest = StoredValue::new(0_u32);
    let device = StoredValue::new(device);
    let ask = move || {
        latest.update_value(|latest| *latest += 1);
        let mine = latest.get_value();
        let (device, readings) = (device.get_value(), readings.get_untracked());
        spawn_local(async move {
            let said = api::device_activity(&device, readings).await;
            // Gone with the page while the answer was on its way, or asked again since.
            if latest.try_get_value() != Some(mine) {
                return;
            }
            // One question that fails doesn't take away a list that is already there.
            if said.is_err() && answer.with_untracked(|there| matches!(there, Some(Ok(_)))) {
                return;
            }
            answer.set(Some(said));
        });
    };
    Effect::new(move |_| {
        readings.track();
        ask();
    });

    // Something on the device changed: ask again in a moment, once for everything until then.
    // Told from the states themselves and not from the last one heard: several arrive at once,
    // and after the connection was lost they come as one new picture of the home.
    let newest = Memo::new(move |_| {
        let all = readings.get();
        live.home.with(|home| {
            entities.with_value(|entities| {
                home.states
                    .iter()
                    .filter(|state| {
                        entities
                            .get(&state.entity_id)
                            .is_some_and(|entity| all || !is_reading(entity))
                    })
                    .map(|state| (state.entity_id.clone(), state.last_updated))
                    .collect::<Vec<_>>()
            })
        })
    });
    let waiting = StoredValue::new(None::<TimeoutHandle>);
    Effect::new(move |before: Option<()>| {
        // Read, not only tracked: a memo nobody has read watches nothing yet, so it never says it
        // changed.
        newest.with(|_| ());
        // A press changes no state. It is a command, and those are told apart from states.
        live.stirred.track();
        // What there was before the card was there is in its first answer.
        if before.is_none() || waiting.with_value(Option::is_some) {
            return;
        }
        let all = readings.get_untracked();
        let after = if all { AFTER_READING } else { AFTER_CHANGE };
        waiting.set_value(
            set_timeout_with_handle(
                move || {
                    waiting.set_value(None);
                    ask();
                },
                after,
            )
            .ok(),
        );
    });
    on_cleanup(move || {
        if let Some(Some(timer)) = waiting.try_get_value() {
            timer.clear();
        }
    });

    let list = move || {
        let said = match answer.get() {
            None => return view! { <p class="muted small">"Loading…"</p> }.into_any(),
            Some(Err(_)) => {
                return view! {
                    <p class="muted small">
                        "No data. Irori cannot read the activity at the moment."
                    </p>
                }
                .into_any();
            }
            Some(Ok(said)) => said,
        };
        let lines = entities.with_value(|entities| {
            lines(&said.changes, entities, |entity, change| {
                crate::device::reading_of(entity, &change.state)
            })
        });
        if lines.is_empty() {
            return view! {
                <p class="muted small">"No activity in the last 24 hours."</p>
            }
            .into_any();
        }
        let count = lines.len();
        let mut under = "";
        let rows = lines
            .into_iter()
            .take(shown.get())
            .map(|line| {
                let day = day(line.at_ms);
                let heading = (day != under).then(|| {
                    under = day;
                    view! { <li class="happened-day">{day}</li> }
                });
                let target = line
                    .entity
                    .clone()
                    .filter(|id| opens.with_value(|opens| opens.contains(id)));
                view! { {heading} {row(line, target, show)} }
            })
            .collect_view();
        view! {
            <ol class="happened">{rows}</ol>
            {move || (shown.get() < count).then(|| view! {
                <button type="button" class="press"
                    on:click=move |_| shown.update(|shown| *shown += MORE)>
                    "Show more"
                </button>
            })}
            {move || (said.truncated && shown.get() >= count).then(|| view! {
                <p class="muted small">
                    "This list shows only the newest changes. The history of each entity has all \
                     changes of the last 24 hours."
                </p>
            })}
        }
        .into_any()
    };

    view! {
        <section class="card">
            <div class="happened-head">
                <h2>"Activity"</h2>
                {has_readings.then(|| view! {
                    <div class="choices">
                        <button
                            type="button"
                            title="Measurements are values that change often, such as temperature, \
                                   humidity, power and battery level. Diagnostic entities are \
                                   shown and hidden with them."
                            on:click=move |_| readings.update(|readings| *readings = !*readings)
                        >
                            {move || if readings.get() {
                                "Hide measurements"
                            } else {
                                "Show measurements"
                            }}
                        </button>
                    </div>
                })}
            </div>
            {list}
        </section>
    }
}

/// One line: what changed and to what, and under it when and by whom. A button when the entity
/// has a row whose history it can open.
fn row(
    line: Line,
    target: Option<EntityId>,
    show: RwSignal<Option<(u32, EntityId)>>,
) -> impl IntoView {
    let label = format!("Show the history of {}", line.name);
    let words = view! {
        <span class="happened-name">{line.name}</span>
        <span class="happened-value">{line.value}</span>
        <span class="happened-by">{line.by}</span>
        <time class="happened-at">{clock(line.at_ms)}</time>
    };
    let words = match target {
        Some(id) => view! {
            <button
                type="button"
                class="happened-line"
                title=label
                on:click=move |_| show.update(|show| {
                    let count = show.as_ref().map_or(0, |(count, _)| count + 1);
                    *show = Some((count, id.clone()));
                })
            >
                {words}
            </button>
        }
        .into_any(),
        None => view! { <span class="happened-line">{words}</span> }.into_any(),
    };
    view! { <li class="happened-row">{words}</li> }
}

/// Brings an entity's row into sight, opening the folded group it may be in.
pub fn bring_into_sight(row: &web_sys::Element) {
    if let Ok(Some(fold)) = row.closest("details") {
        let _ = fold.set_attribute("open", "");
    }
    if let Some(row) = row.dyn_ref::<web_sys::HtmlElement>() {
        row.scroll_into_view();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity(id: &str, name: &str) -> (EntityId, Entity) {
        let entity: Entity = serde_json::from_value(serde_json::json!({
            "id": id, "unique_id": id, "protocol": "demo", "name": name,
            "capabilities": { "kind": "switch" },
        }))
        .expect("an entity");
        (entity.id.clone(), entity)
    }

    fn change(id: &str, what: &str, second: u8) -> ActivityChange {
        let at = format!("2026-12-26T10:00:{second:02}Z");
        serde_json::from_value(serde_json::json!({
            "what": what,
            "state": {
                "entity_id": id, "state": { "kind": "switch", "on": true },
                "availability": "available", "attributes": {},
                "last_changed": at, "last_updated": at, "last_reported": at,
                "context": { "id": "01K5B2Q9A1B2C3D4E5F6G7H8J9", "origin": { "type": "system" } },
            },
        }))
        .expect("a change")
    }

    /// A device that loses its connection takes every entity with it: that is one line, and a
    /// line about one entity stays its own.
    #[test]
    fn entities_that_go_together_are_one_line() {
        let entities: BTreeMap<EntityId, Entity> =
            [entity("switch.a", "Left"), entity("switch.b", "Right")].into();
        let said = lines(
            &[
                change("switch.a", "online", 40),
                change("switch.b", "offline", 22),
                change("switch.a", "offline", 20),
                change("switch.a", "offline", 5),
                change("switch.b", "changed", 4),
                change("switch.gone", "changed", 3),
            ],
            &entities,
            |_, _| "On".to_owned(),
        );
        let said: Vec<(&str, &str, bool)> = said
            .iter()
            .map(|line| {
                (
                    line.name.as_str(),
                    line.value.as_str(),
                    line.entity.is_some(),
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                ("Left", "Online again", true),
                ("2 entities", "Offline", false),
                ("Left", "Offline", true),
                ("Right", "On", true),
            ]
        );
    }

    /// The cause is said with its name, or without one to somebody who isn't told it.
    #[test]
    fn a_cause_reads_as_the_end_of_a_sentence() {
        let cause = |kind, name: Option<&str>| {
            said_by(&Cause {
                kind,
                name: name.map(str::to_owned),
            })
        };
        assert_eq!(cause(CauseKind::Person, Some("Leo")), "by Leo");
        assert_eq!(cause(CauseKind::Person, None), "by another user");
        assert_eq!(
            cause(CauseKind::Flow, Some("Hall lights")),
            "by the flow Hall lights"
        );
        assert_eq!(cause(CauseKind::Flow, None), "by a flow");
    }
}
