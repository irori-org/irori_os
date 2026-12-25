//! The report of how Home Assistant's automations and scripts would come over (issue #149). "Check all"
//! asks about each one in turn (`home_assistant.check`), which writes nothing in Irori or in Home
//! Assistant. The report counts them by how they stand and lists the reasons seen most often.

use std::collections::BTreeMap;

use leptos::prelude::*;

use crate::api;

/// What "Check all" found so far, by the `entity_id` of the automation or script.
pub type Checks = RwSignal<BTreeMap<String, Result<api::Checked, String>>>;

/// How a check's `status` is shown: its label, the chip's class and what it means.
pub fn status_label(status: &str) -> (&'static str, &'static str, &'static str) {
    match status {
        "added" => ("Added", "ok", "A flow was already created from it."),
        "ready" => ("Ready to add", "ok", "It can be added as a flow now."),
        "needs_devices" => (
            "Needs devices",
            "warn",
            "It can be added after the devices it uses are added to Irori. Add asks about them.",
        ),
        "refused" => (
            "Not supported yet",
            "error",
            "It uses something that flows cannot do yet. Home Assistant continues to run it.",
        ),
        "unreadable" => (
            "Cannot be read",
            "",
            "Home Assistant has no stored configuration for it, or it could not be read.",
        ),
        _ => ("Unknown", "", ""),
    }
}

/// The order statuses are counted in.
const STATUSES: [&str; 5] = ["added", "ready", "needs_devices", "refused", "unreadable"];

/// The summary of a "Check all": how many stand each way, and the reasons seen most often.
#[component]
pub fn CheckReport(checks: Checks) -> impl IntoView {
    move || {
        checks.with(|all| {
            if all.is_empty() {
                return None;
            }
            let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
            let mut failed = 0;
            // Each reason, with how many it stops.
            let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
            for checked in all.values() {
                let Ok(checked) = checked else {
                    failed += 1;
                    continue;
                };
                *counts.entry(checked.status.as_str()).or_insert(0) += 1;
                if checked.status == "refused" {
                    for reason in checked.reasons.iter().filter(|r| !r.device) {
                        *reasons.entry(reason.why.clone()).or_insert(0) += 1;
                    }
                }
            }
            let mut reasons: Vec<(String, usize)> = reasons.into_iter().collect();
            reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let entities = entity_groups(all);
            let more = reasons.len().saturating_sub(10);
            reasons.truncate(10);
            let chips = STATUSES
                .iter()
                .filter_map(|status| {
                    let count = *counts.get(status)?;
                    let (label, class, means) = status_label(status);
                    Some(view! {
                        <span class=format!("chip {class}") title=means>{format!("{label}: {count}")}</span>
                    })
                })
                .collect_view();
            Some(view! {
                <div class="ha-report">
                    <div class="row wrap">
                        {chips}
                        {(failed > 0).then(|| view! {
                            <span class="chip error" title="Irori could not check these. Try again.">
                                {format!("Not checked: {failed}")}
                            </span>
                        })}
                    </div>
                    {(!reasons.is_empty()).then(|| view! {
                        <details open>
                            <summary>"Most common reasons"</summary>
                            <ul class="ha-reasons">
                                {reasons.into_iter().map(|(why, count)| view! {
                                    <li>
                                        <span class="ha-count">{count}</span>" "{why}
                                    </li>
                                }).collect_view()}
                            </ul>
                            {(more > 0).then(|| view! {
                                <p class="meta">{format!("{more} more reasons, shown on each automation and script.")}</p>
                            })}
                        </details>
                    })}
                    {(!entities.is_empty()).then(|| view! {
                        <details>
                            <summary>"Entities and scripts used"</summary>
                            {entities.into_iter().map(|(found, rows)| {
                                let (label, means) = match_label(found);
                                view! {
                                    <p class="ha-entities-head" title=means>
                                        <strong>{label}</strong>" "<span class="muted">{rows.len()}</span>
                                    </p>
                                    <ul class="ha-reasons">
                                        {rows.into_iter().map(|row| view! {
                                            <li>
                                                <span class="mono">{row.home_assistant}</span>
                                                {row.entity.map(|entity| view! {
                                                    " → "<span class="mono">{entity}</span>
                                                })}
                                                <span class="meta">{format!(
                                                    " used {} time{}",
                                                    row.used_by,
                                                    if row.used_by == 1 { "" } else { "s" },
                                                )}</span>
                                            </li>
                                        }).collect_view()}
                                    </ul>
                                }
                            }).collect_view()}
                        </details>
                    })}
                </div>
            })
        })
    }
}

/// What the check said about one automation or script, under its row.
#[component]
pub fn CheckedRow(checked: Result<api::Checked, String>) -> impl IntoView {
    match checked {
        Err(why) => view! { <div class="problems-box">"Not checked: "{why}</div> }.into_any(),
        // The row already says it was added.
        Ok(checked) if checked.status == "added" => ().into_any(),
        Ok(checked) => {
            let (label, class, means) = status_label(&checked.status);
            let reasons = checked.reasons;
            view! {
                <div class="ha-checked">
                    <span class=format!("chip {class}") title=means>{label}</span>
                    {(!reasons.is_empty()).then(|| view! {
                        <ul class="ha-reasons">
                            {reasons.into_iter().map(|reason| view! {
                                <li>{reason.why}</li>
                            }).collect_view()}
                        </ul>
                    })}
                    <Notes notes=checked.notes />
                </div>
            }
            .into_any()
        }
    }
}

/// What works differently in the flow of an automation or script that can be added.
#[component]
pub fn Notes(notes: Vec<String>) -> impl IntoView {
    (!notes.is_empty()).then(|| {
        view! {
            <div class="meta ha-checked">"Differences from Home Assistant:"</div>
            <ul class="ha-reasons">
                {notes.into_iter().map(|note| view! { <li>{note}</li> }).collect_view()}
            </ul>
        }
    })
}

/// One of Home Assistant's entities, across everything checked.
struct EntityRow {
    home_assistant: String,
    entity: Option<String>,
    used_by: usize,
}

/// How a `match` is shown: a heading, and what it means.
fn match_label(found: &str) -> (&'static str, &'static str) {
    match found {
        "not_imported" => (
            "Not imported from Home Assistant",
            "The Home Assistant extension did not import these. Check its settings for the \
             entities it imports.",
        ),
        "needs_device" => (
            "Waiting for their device to be added",
            "Imported, but their device is not added to Irori yet. Add asks about them.",
        ),
        "matched" => (
            "Matched",
            "Each is the Irori entity shown after the arrow, or the flow of a script.",
        ),
        _ => ("Other", ""),
    }
}

/// The entities everything checked names, grouped by what they matched (those needing
/// attention first), each with how many use it.
fn entity_groups(
    all: &BTreeMap<String, Result<api::Checked, String>>,
) -> Vec<(&'static str, Vec<EntityRow>)> {
    let mut rows: BTreeMap<&str, EntityRow> = BTreeMap::new();
    let mut found: BTreeMap<&str, &str> = BTreeMap::new();
    for checked in all.values().flatten() {
        for entity in &checked.entities {
            let row = rows
                .entry(entity.home_assistant.as_str())
                .or_insert_with(|| EntityRow {
                    home_assistant: entity.home_assistant.clone(),
                    entity: entity.entity.clone(),
                    used_by: 0,
                });
            row.used_by += 1;
            found.insert(entity.home_assistant.as_str(), entity.found.as_str());
        }
    }
    ["not_imported", "needs_device", "matched"]
        .into_iter()
        .filter_map(|group| {
            let in_group: Vec<EntityRow> = found
                .iter()
                .filter(|(_, found)| **found == group)
                .filter_map(|(ha, _)| rows.remove(ha))
                .collect();
            (!in_group.is_empty()).then_some((group, in_group))
        })
        .collect()
}
