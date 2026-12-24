//! The hourly statistics a bridge can bring over (`docs/specs/api.md` §3): what another home
//! system kept of its sensors from before Irori, so that years of energy totals outlive it. The
//! owner chooses the sensors. Shown on the extension's "+ Add device" step, below the rooms it
//! proposes. Draws nothing for an extension that keeps no statistics of anything in the home.
//!
//! One request per sensor, one after the other: each row says how it went, and leaving the page
//! only stops the ones that haven't started.

use std::collections::{BTreeMap, BTreeSet};

use irori_types::{EntityId, ExtensionId, SensorClass, StateClass, Timestamp};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api::{Importable, Imported};
use crate::behind::grouped;

/// From this many sensors on, there is a field to filter them.
const FILTER_FROM: usize = 10;

/// How one sensor's import is going.
#[derive(Debug, Clone, PartialEq)]
enum Progress {
    Waiting,
    Running,
    Done(Imported),
    Failed(String),
}

/// Whether a sensor counts energy: what most people come here to keep, so listed first.
fn is_energy(sensor: &Importable) -> bool {
    sensor.device_class == Some(SensorClass::Energy)
        && sensor.state_class != StateClass::Measurement
}

/// The day of a time, in UTC: `2023-03-12`.
fn day(at: Timestamp) -> String {
    at.to_string().chars().take(10).collect()
}

/// What a sensor's row says under its name.
fn standing(sensor: &Importable, progress: Option<&Progress>) -> String {
    match progress {
        Some(Progress::Waiting) => "Waiting".to_owned(),
        Some(Progress::Running) => "Importing…".to_owned(),
        Some(Progress::Failed(why)) => why.clone(),
        Some(Progress::Done(done)) => match (done.hours, done.since) {
            (0, _) => "There is nothing earlier to import".to_owned(),
            (hours, Some(since)) => format!(
                "Imported {} hours. History starts on {}",
                grouped(hours),
                day(since)
            ),
            (hours, None) => format!("Imported {} hours", grouped(hours)),
        },
        None => match sensor.since {
            Some(since) => format!("History in Irori starts on {}", day(since)),
            None => "No hourly history in Irori yet".to_owned(),
        },
    }
}

/// Notes where a sensor's history begins now.
fn begins(sensors: &mut [Importable], id: &EntityId, since: Option<Timestamp>) {
    if let Some(sensor) = sensors.iter_mut().find(|sensor| sensor.entity_id == *id) {
        sensor.since = since.or(sensor.since);
    }
}

/// Whether a sensor is one the filter asks for: every word of it is in what the row says.
fn matches(sensor: &Importable, device: &str, filter: &str) -> bool {
    let text = format!("{} {device} {}", sensor.name, sensor.entity_id).to_lowercase();
    filter
        .to_lowercase()
        .split_whitespace()
        .all(|word| text.contains(word))
}

#[component]
pub fn HistoryOffer(extension: ExtensionId) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let sensors = RwSignal::new(Vec::<Importable>::new());
    // Hourly values are deleted after this many days, when they aren't kept for good.
    let kept_days = RwSignal::new(None::<u32>);
    let open = RwSignal::new(false);
    let filter = RwSignal::new(String::new());
    let chosen = RwSignal::new(BTreeSet::<EntityId>::new());
    let progress = RwSignal::new(BTreeMap::<EntityId, Progress>::new());
    let busy = RwSignal::new(false);

    // Asked again when the extension starts or an entity joins the home, not with every reading.
    let standing_of_it = {
        let extension = extension.clone();
        Memo::new(move |_| {
            live.home.with(|home| {
                (
                    home.extensions.get(&extension).map(|e| e.state.clone()),
                    home.entities.len(),
                )
            })
        })
    };
    let asked = extension.clone();
    Effect::new(move |_| {
        standing_of_it.track();
        let extension = asked.clone();
        spawn_local(async move {
            // Not worth a word when it fails: this is an offer, and there is none to make.
            if let Ok(mut view) = crate::api::importable_history(&extension).await {
                view.entities.sort_by_key(|sensor| !is_energy(sensor));
                let _ = kept_days.try_set(view.kept_days);
                let _ = sensors.try_set(view.entities);
            }
        });
    });

    let name = {
        let extension = extension.clone();
        Memo::new(move |_| {
            live.home.with(|home| {
                home.extensions
                    .get(&extension)
                    .map(|e| e.name.clone())
                    .unwrap_or_default()
            })
        })
    };
    let device_of = move |sensor: &Importable| {
        live.home.with_untracked(|home| {
            home.devices
                .iter()
                .find(|device| Some(&device.id) == sensor.device_id.as_ref())
                .map(|device| device.name.to_string())
                .unwrap_or_default()
        })
    };

    let import = move |_| {
        // In the order they're listed.
        let queue: Vec<EntityId> = sensors.with_untracked(|sensors| {
            chosen.with_untracked(|chosen| {
                sensors
                    .iter()
                    .map(|sensor| sensor.entity_id.clone())
                    .filter(|id| chosen.contains(id))
                    .collect()
            })
        });
        if queue.is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        progress.set(
            queue
                .iter()
                .map(|id| (id.clone(), Progress::Waiting))
                .collect(),
        );
        let extension = extension.clone();
        spawn_local(async move {
            for id in queue {
                // The page is gone: what hasn't started doesn't.
                if progress
                    .try_update(|all| all.insert(id.clone(), Progress::Running))
                    .is_none()
                {
                    return;
                }
                let went = match crate::api::import_history(&extension, &id).await {
                    Ok(done) => {
                        // Left ticked when it failed, so Import tries those again.
                        let _ = chosen.try_update(|chosen| chosen.remove(&id));
                        // What the row says once a later import has cleared the progress.
                        let _ = sensors.try_update(|all| begins(all, &id, done.since));
                        Progress::Done(done)
                    }
                    Err(why) => Progress::Failed(why),
                };
                let _ = progress.try_update(|all| all.insert(id, went));
            }
            let _ = busy.try_set(false);
        });
    };

    let some = Memo::new(move |_| sensors.with(|sensors| !sensors.is_empty()));
    let import = StoredValue::new(import);

    move || {
        if !some.get() {
            return ().into_any();
        }
        view! {
            <div class="layout-offer history-offer">
                <div class="layout-offer-text">
                    <p>
                        <strong>{move || format!("Import long-term statistics from {}", name.get())}</strong>
                    </p>
                    <p class="muted small">
                        {move || format!(
                            "Irori saves the earlier hourly values of the sensors you select, for \
                             example energy totals, and keeps them after {} is removed. Nothing is \
                             changed in {}.",
                            name.get(),
                            name.get(),
                        )}
                    </p>
                </div>
                <button
                    type="button"
                    class="quiet-button"
                    aria-expanded=move || open.get().to_string()
                    on:click=move |_| open.update(|open| *open = !*open)
                >
                    {move || if open.get() { "Close" } else { "Select sensors" }}
                </button>
                <div class="drawer" class:open=move || open.get() inert=move || (!open.get()).then_some("")>
                    <div class="drawer-inner">
                        {move || kept_days.get().map(|days| view! {
                            <p class="muted small">
                                {format!(
                                    "Irori keeps hourly values for {days} days, so older values are \
                                     not imported. You can change this in Settings, under History."
                                )}
                            </p>
                        })}
                        <div class="history-offer-head">
                            {move || (sensors.with(Vec::len) >= FILTER_FROM).then(|| view! {
                                <input
                                    class="filter"
                                    type="search"
                                    placeholder="Filter by name or id"
                                    aria-label="Filter the sensors"
                                    prop:value=filter
                                    on:input:target=move |ev| filter.set(ev.target().value())
                                />
                            })}
                            {move || sensors.with(|all| all.iter().any(is_energy)).then(|| view! {
                                <button
                                    type="button"
                                    class="quiet-button"
                                    disabled=move || busy.get()
                                    on:click=move |_| sensors.with_untracked(|sensors| {
                                        chosen.update(|chosen| chosen.extend(
                                            sensors
                                                .iter()
                                                .filter(|sensor| is_energy(sensor))
                                                .map(|sensor| sensor.entity_id.clone()),
                                        ));
                                    })
                                >
                                    "Select all energy sensors"
                                </button>
                            })}
                        </div>
                        <ul class="history-offer-list">
                            {move || {
                                let filter = filter.get();
                                sensors
                                    .get()
                                    .into_iter()
                                    .filter_map(|sensor| {
                                        let device = device_of(&sensor);
                                        matches(&sensor, &device, &filter)
                                            .then(|| row(sensor, &device, chosen, progress, busy))
                                    })
                                    .collect_view()
                            }}
                        </ul>
                        <div class="history-offer-foot">
                            <button
                                type="button"
                                class="primary"
                                disabled=move || busy.get() || chosen.with(BTreeSet::is_empty)
                                on:click=move |ev| import.with_value(|import| import(ev))
                            >
                                {move || match chosen.with(BTreeSet::len) {
                                    _ if busy.get() => "Importing…".to_owned(),
                                    0 => "Import".to_owned(),
                                    count => format!("Import ({count})"),
                                }}
                            </button>
                            {move || busy.get().then(|| view! {
                                <span class="muted small">
                                    "Keep this page open until the import is complete."
                                </span>
                            })}
                        </div>
                    </div>
                </div>
            </div>
        }
        .into_any()
    }
}

fn row(
    sensor: Importable,
    device: &str,
    chosen: RwSignal<BTreeSet<EntityId>>,
    progress: RwSignal<BTreeMap<EntityId, Progress>>,
    busy: RwSignal<bool>,
) -> impl IntoView + use<> {
    let id = sensor.entity_id.clone();
    let ticked = {
        let id = id.clone();
        move || chosen.with(|chosen| chosen.contains(&id))
    };
    let failed = {
        let id = id.clone();
        move || progress.with(|all| matches!(all.get(&id), Some(Progress::Failed(_))))
    };
    let title = match (device, &sensor.unit) {
        ("", None) => sensor.name.to_string(),
        ("", Some(unit)) => format!("{} ({unit})", sensor.name),
        (device, None) => format!("{device}: {}", sensor.name),
        (device, Some(unit)) => format!("{device}: {} ({unit})", sensor.name),
    };
    let says = {
        let id = id.clone();
        move || progress.with(|all| standing(&sensor, all.get(&id)))
    };
    view! {
        <li>
            <label class="pick">
                <input
                    type="checkbox"
                    prop:checked=ticked
                    disabled=move || busy.get()
                    on:change=move |ev| {
                        let on = event_target_checked(&ev);
                        chosen.update(|chosen| {
                            if on {
                                chosen.insert(id.clone());
                            } else {
                                chosen.remove(&id);
                            }
                        });
                    }
                />
                <span class="history-offer-name">{title}</span>
            </label>
            <span class="small" class:why=failed.clone() class:muted=move || !failed()>{says}</span>
        </li>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sensor(class: Option<SensorClass>, state_class: StateClass) -> Importable {
        Importable {
            entity_id: "sensor.meter_total".parse().expect("an id"),
            name: "Total".parse().expect("a name"),
            device_id: None,
            device_class: class,
            state_class,
            unit: Some("kWh".into()),
            since: Some("2026-12-03T10:00:00Z".parse().expect("a time")),
        }
    }

    #[test]
    fn energy_counters_come_first_and_not_a_battery_s_charge() {
        assert!(is_energy(&sensor(
            Some(SensorClass::Energy),
            StateClass::TotalIncreasing
        )));
        assert!(!is_energy(&sensor(
            Some(SensorClass::Energy),
            StateClass::Measurement
        )));
        assert!(!is_energy(&sensor(None, StateClass::Total)));
    }

    #[test]
    fn a_row_says_where_history_starts_and_how_the_import_went() {
        let meter = sensor(Some(SensorClass::Energy), StateClass::Total);
        assert_eq!(
            standing(&meter, None),
            "History in Irori starts on 2026-12-03"
        );
        let done = |hours, since: Option<&str>| {
            Progress::Done(Imported {
                hours,
                since: since.map(|at| at.parse().expect("a time")),
            })
        };
        assert_eq!(
            standing(&meter, Some(&done(17_520, Some("2024-12-03T10:00:00Z")))),
            "Imported 17,520 hours. History starts on 2024-12-03"
        );
        assert_eq!(
            standing(&meter, Some(&done(0, None))),
            "There is nothing earlier to import"
        );
    }

    /// The progress of one import is cleared by the next, and the row must not go back to
    /// saying there is no history.
    #[test]
    fn an_imported_row_still_says_so_after_the_next_import() {
        let mut meter = sensor(None, StateClass::Total);
        meter.since = None;
        let mut all = [meter];
        let id = all[0].entity_id.clone();
        begins(
            &mut all,
            &id,
            Some("2024-12-03T10:00:00Z".parse().expect("a time")),
        );
        assert_eq!(
            standing(&all[0], None),
            "History in Irori starts on 2024-12-03"
        );
    }

    #[test]
    fn the_filter_looks_at_the_device_too() {
        let meter = sensor(None, StateClass::Total);
        assert!(matches(&meter, "Washing machine", "total wash"));
        assert!(matches(&meter, "", "METER"));
        assert!(!matches(&meter, "Washing machine", "dryer"));
        assert!(matches(&meter, "", ""));
    }
}
