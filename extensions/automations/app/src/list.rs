//! Every flow, with whether it's running, how its last run went, and what it nearly did.

use std::collections::BTreeMap;
use std::time::Duration;

use irori_flow_types::api::{Armed, FlowSummary};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::time::ago;
use crate::widgets::{HandOverAllWarning, HandOverWarning, Toggle};
use crate::{Route, api, go, ha_report};

fn status(summary: &FlowSummary) -> impl IntoView + use<> {
    let (class, text) = match (&summary.armed, summary.active_runs) {
        (Armed::Armed, n) if n > 0 => ("chip live", format!("running ×{n}")),
        (Armed::Armed, _) => ("chip ok", "on".to_owned()),
        (Armed::Disabled, _) => ("chip", "off".to_owned()),
        (Armed::Unarmed { .. }, _) => ("chip error", "cannot run".to_owned()),
    };
    view! { <span class=class><span class="dot"></span>{text}</span> }
}

/// The warning on a flow that acts on a device some of Home Assistant's automations act on too
/// (issue #224), naming them.
fn also_controlled(names: &[String]) -> Option<String> {
    /// How many are named on a card; the editor names more.
    const NAMED: usize = 3;
    let verb = match names.len() {
        0 => return None,
        1 => "controls",
        _ => "control",
    };
    let who = irori_flow_types::api::automations_named(names, NAMED);
    Some(format!(
        "{who} also {verb} a device that this flow controls."
    ))
}

/// Notes under flows, by flow id: what turning one on or off said.
type Said = RwSignal<BTreeMap<String, Result<String, String>>>;

/// What the list keeps across its redraws (every few seconds while flows run): a warning open
/// under one flow, or over a whole list, and what was said.
#[derive(Clone, Copy)]
struct Shared {
    listing: RwSignal<Option<Result<api::Listing, String>>>,
    /// The flow whose turn-on warning is open.
    confirming: RwSignal<Option<String>>,
    handing: RwSignal<bool>,
    said: Said,
    /// "Run all in Irori": whether its warning is open, how far it got, and what it said.
    all_warning: RwSignal<bool>,
    all_progress: RwSignal<Option<String>>,
    all_said: RwSignal<Option<Result<String, String>>>,
}

impl Shared {
    fn reread(self) {
        spawn_local(async move {
            // The list may be gone by the time the answer comes.
            let _ = self.listing.try_set(Some(api::list().await));
        });
    }
}

/// What turning a flow with a twin off said.
fn turned_off_note(done: &serde_json::Value) -> String {
    api::still_waiting(done).map_or_else(
        || {
            if api::left_alone(done) {
                "Turned off. Irori had not turned off its Home Assistant automation, so it is not changed.".to_owned()
            } else {
                "Turned off. Home Assistant runs its automation again.".to_owned()
            }
        },
        |why| format!("Turned off. Home Assistant's automation will be turned on again when possible: {why}"),
    )
}

/// What turning a flow with a twin on said.
fn turned_on_note(done: &serde_json::Value) -> String {
    if done["already_off"] == true {
        "Turned on. Its automation was already off in Home Assistant, so it was not changed."
            .to_owned()
    } else {
        "Turned on. Its automation is switched off in Home Assistant while this runs.".to_owned()
    }
}

#[component]
pub fn List() -> impl IntoView {
    let shared = Shared {
        listing: RwSignal::new(None),
        confirming: RwSignal::new(None),
        handing: RwSignal::new(false),
        said: RwSignal::new(BTreeMap::new()),
        all_warning: RwSignal::new(false),
        all_progress: RwSignal::new(None),
        all_said: RwSignal::new(None),
    };
    let listing = shared.listing;
    shared.reread();
    // Kept here, not in the window: the list below is drawn again whenever it changes.
    let home_assistant = HaPanel {
        open: RwSignal::new(false),
        found: RwSignal::new(None),
        results: RwSignal::new(BTreeMap::new()),
        note: RwSignal::new(None),
        adding_all: RwSignal::new(None),
        checks: RwSignal::new(BTreeMap::new()),
    };
    // A run finishing, or a flow file edited by hand, shows without reloading.
    let alive = StoredValue::new(true);
    spawn_local(async move {
        loop {
            gloo_timers::future::sleep(Duration::from_secs(3)).await;
            if !alive.try_get_value().unwrap_or(false) {
                return;
            }
            if let Ok(fresh) = api::list().await
                && let Some(shown) = listing.try_get_untracked()
                && shown.and_then(Result::ok).as_ref() != Some(&fresh)
            {
                let _ = listing.try_set(Some(Ok(fresh)));
            }
        }
    });
    on_cleanup(move || alive.set_value(false));
    let beside =
        move || listing.with(|found| matches!(found, Some(Ok(found)) if found.home_assistant));

    view! {
        <section class="list">
            <div class="row">
                <h1 class="grow">"Automations"</h1>
                {move || beside().then(|| view! {
                    <button class="btn" on:click=move |_| home_assistant.show()>
                        "+ Add from Home Assistant"
                    </button>
                })}
                <button class="btn primary" on:click=move |_| go(Route::New)>"New flow"</button>
            </div>
            <p class="muted">
                "A flow starts on an event, checks conditions and runs actions. Open a flow to "
                "see its runs on the canvas and the reasons why it did not run."
            </p>
            {move || beside().then(|| view! {
                <AddFromHomeAssistant panel=home_assistant brought=Callback::new(move |()| {
                    // What turning a flow on said may not hold any more.
                    shared.said.set(BTreeMap::new());
                    shared.all_said.set(None);
                    shared.reread();
                }) />
            })}
            {move || match listing.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(why)) => view! { <div class="problems-box">{why}</div> }.into_any(),
                Some(Ok(found)) => {
                    let problems = found.file_problems.clone();
                    let beside_home_assistant = found.home_assistant;
                    view! {
                        {(!problems.is_empty()).then(|| view! {
                            <div class="problems-box">
                                <strong>"Some flow files cannot be read. "</strong>
                                "The last good version of each keeps running."
                                <ul>
                                    {problems.into_iter().map(|p| view! {
                                        <li><span class="mono">{p.file}</span>": "{p.reason}</li>
                                    }).collect_view()}
                                </ul>
                            </div>
                        })}
                        {if found.flows.is_empty() {
                            view! {
                                <div class="empty cards">
                                    <p><strong>"No flows yet."</strong></p>
                                    <p class="muted">
                                        {if beside_home_assistant {
                                            "A flow is a diagram of a trigger, its conditions and its actions. Create a flow, or import Home Assistant's automations to test them in Irori."
                                        } else {
                                            "A flow is a diagram of a trigger, its conditions and its actions."
                                        }}
                                    </p>
                                    <p><button class="btn primary" on:click=move |_| go(Route::New)>"Make the first one"</button></p>
                                </div>
                            }.into_any()
                        } else if beside_home_assistant {
                            // Who runs each, now: a flow brought over from Home Assistant and
                            // still off is run by Home Assistant; turned on, by Irori.
                            let (irori, home_assistant): (Vec<_>, Vec<_>) = found
                                .flows
                                .into_iter()
                                .partition(|flow| flow.automation_twin().is_none() || flow.enabled);
                            view! {
                                <RunByIrori flows=irori shared=shared />
                                <RunByHomeAssistant flows=home_assistant shared=shared />
                            }.into_any()
                        } else {
                            view! {
                                <div class="cards">
                                    {found.flows.into_iter().map(|flow| view! {
                                        <FlowCard flow=flow shared=shared />
                                    }).collect_view()}
                                </div>
                            }.into_any()
                        }}
                    }.into_any()
                }
            }}
        </section>
    }
}

/// The flows Irori runs, beside Home Assistant: its own, and those brought over and turned on.
/// Those brought over can all be given back to Home Assistant at once.
#[component]
fn RunByIrori(flows: Vec<FlowSummary>, shared: Shared) -> impl IntoView {
    let twinned: Vec<String> = flows
        .iter()
        .filter(|flow| flow.automation_twin().is_some())
        .map(|flow| flow.id.to_string())
        .collect();
    let give_all_back = move |_| {
        let ids = twinned.clone();
        shared
            .all_progress
            .set(Some("Giving them back…".to_owned()));
        spawn_local(async move {
            let mut failed = Vec::new();
            let mut waiting = Vec::new();
            for id in &ids {
                match api::enable(id, false).await {
                    Ok(done) => {
                        if let Some(why) = api::still_waiting(&done) {
                            waiting.push(why);
                        }
                    }
                    Err(why) => failed.push(format!("{id}: {why}")),
                }
            }
            let note = if failed.is_empty() && waiting.is_empty() {
                Ok(format!(
                    "Returned {} to Home Assistant, which runs them again.",
                    ids.len()
                ))
            } else if failed.is_empty() {
                Ok(format!(
                    "Turned off in Irori. Some automations will be turned on again in Home Assistant when possible: {}",
                    waiting.join("; ")
                ))
            } else {
                Err(format!("Some were not given back: {}", failed.join("; ")))
            };
            let _ = shared.all_progress.try_set(None);
            let _ = shared.all_said.try_set(Some(note));
            shared.reread();
        });
    };
    let some_twinned = flows.iter().any(|flow| flow.automation_twin().is_some());
    view! {
        <div class="row list-head">
            <h2 class="grow">"Run by Irori"</h2>
            {some_twinned.then(|| view! {
                <button class="btn" disabled=move || shared.all_progress.get().is_some()
                    title="Turns off every flow imported from Home Assistant, and turns its automation on again there"
                    on:click=give_all_back>
                    "Give all back to Home Assistant"
                </button>
            })}
        </div>
        {if flows.is_empty() {
            view! { <p class="muted">"None yet. Create a flow, or turn on a flow that Home Assistant runs."</p> }.into_any()
        } else {
            view! {
                <div class="cards">
                    {flows.into_iter().map(|flow| view! { <FlowCard flow=flow shared=shared /> }).collect_view()}
                </div>
            }.into_any()
        }}
    }
}

/// Flows brought over from Home Assistant that are off: Home Assistant runs its own. Turning
/// one on hands it to Irori; "Run all in Irori" does that for all of them, after one warning.
#[component]
fn RunByHomeAssistant(flows: Vec<FlowSummary>, shared: Shared) -> impl IntoView {
    let ids: Vec<String> = flows.iter().map(|flow| flow.id.to_string()).collect();
    let automations: Vec<String> = flows
        .iter()
        .filter_map(|flow| flow.automation_twin().cloned())
        .collect();
    let count = flows.len();
    let run_all = move |()| {
        let ids = ids.clone();
        shared.all_said.set(None);
        spawn_local(async move {
            let mut moved = 0;
            let mut failed = Vec::new();
            for (n, id) in ids.iter().enumerate() {
                let _ = shared.all_progress.try_set(Some(format!(
                    "Switching off {} of {}…",
                    n + 1,
                    ids.len()
                )));
                match api::enable_handing_over(id).await {
                    Ok(_) => moved += 1,
                    Err(why) => failed.push(format!("{id}: {why}")),
                }
                // Each moves across as soon as it's done.
                shared.reread();
            }
            let note = if failed.is_empty() {
                Ok(format!(
                    "Irori now runs {moved} more. Their automations are turned off in Home Assistant while they run."
                ))
            } else {
                Err(format!(
                    "Irori runs {moved} more. These stayed with Home Assistant: {}",
                    failed.join("; ")
                ))
            };
            let _ = shared.all_progress.try_set(None);
            let _ = shared.all_warning.try_set(false);
            let _ = shared.all_said.try_set(Some(note));
        });
    };
    view! {
        <div class="row list-head">
            <h2 class="grow">"Run by Home Assistant"</h2>
            {(count > 1).then(|| view! {
                <button class="btn" disabled=move || shared.all_progress.get().is_some()
                    on:click=move |_| {
                        shared.all_said.set(None);
                        shared.all_warning.set(true);
                    }>
                    "Run all in Irori"
                </button>
            })}
        </div>
        {move || shared.all_progress.get().map(|doing| view! { <p class="meta">{doing}</p> })}
        {move || shared.all_said.get().map(|note| match note {
            Ok(note) => view! { <p class="meta">{note}</p> }.into_any(),
            Err(why) => view! { <div class="problems-box">{why}</div> }.into_any(),
        })}
        {
            let automations = automations.clone();
            move || (shared.all_warning.get() && count > 0).then(|| view! {
                <HandOverAllWarning automations=automations.clone()
                    busy=Signal::derive(move || shared.all_progress.get().is_some())
                    confirm=Callback::new(run_all.clone())
                    cancel=Callback::new(move |()| shared.all_warning.set(false)) />
            })
        }
        {if flows.is_empty() {
            view! {
                <p class="muted">
                    "None. Import Home Assistant's automations with “+ Add from Home Assistant”. "
                    "Each one is listed here and run by Home Assistant until you turn it on in "
                    "Irori."
                </p>
            }.into_any()
        } else {
            view! {
                <p class="muted">
                    "Imported from Home Assistant and still run by Home Assistant. Turning one on "
                    "runs it in Irori and turns off the Home Assistant automation, after "
                    "confirmation."
                </p>
                <div class="cards">
                    {flows.into_iter().map(|flow| view! { <FlowCard flow=flow shared=shared /> }).collect_view()}
                </div>
            }.into_any()
        }}
    }
}

/// One flow: its state, what it last did, and its switch. Turning on one brought over from
/// Home Assistant asks first, under it.
#[component]
fn FlowCard(flow: FlowSummary, shared: Shared) -> impl IntoView {
    let Shared {
        confirming,
        handing,
        said,
        ..
    } = shared;
    let id = flow.id.to_string();
    let open = id.clone();
    let toggle = id.clone();
    let warned = id.clone();
    let told = id.clone();
    let enabled = flow.enabled;
    let twin = flow.automation_twin().cloned();
    let twinned = twin.is_some();
    let last = flow
        .last_run
        .as_ref()
        .map(|run| {
            format!(
                "last run {} · {}",
                ago(&run.started_at),
                if run.summary.is_empty() {
                    run.outcome.clone()
                } else {
                    run.summary.clone()
                }
            )
        })
        .unwrap_or_else(|| "has not run yet".into());
    let misses = flow.near_misses;
    let also = also_controlled(&flow.also_controlled_by);
    let problems = flow.problems;
    let reason = match &flow.armed {
        Armed::Unarmed { reason } => Some(reason.clone()),
        _ => None,
    };
    view! {
        <div class="flow-card" role="button" tabindex="0"
            on:click=move |_| go(Route::Flow(open.clone()))>
            <div class="row">
                <span class="name">{flow.name.to_string()}</span>
                {status(&flow)}
                {flow.home_assistant.as_ref().map(|from| view! {
                    <span class="chip" title=if twinned {
                        format!("Imported from Home Assistant's {from}. While this flow is on, Irori keeps that automation turned off in Home Assistant.")
                    } else {
                        format!("Imported from Home Assistant's {from}. Other flows run it. The script in Home Assistant is not changed.")
                    }>
                        "From Home Assistant"
                    </span>
                })}
                {flow.owner.as_ref().map(|owner| view! {
                    <span class="chip" title="Whose automation this is">
                        {format!("{}'s", owner.name)}
                    </span>
                })}
                {(problems > 0).then(|| view! {
                    <span class="chip warn">{format!("{problems} to fix")}</span>
                })}
                {(misses > 0).then(|| view! {
                    <span class="chip">{format!("{misses} near-miss{}", if misses == 1 { "" } else { "es" })}</span>
                })}
            </div>
            <Toggle
                on=Signal::stored(enabled)
                label=if enabled { "Turn off" } else { "Turn on" }
                set=Callback::new(move |on: bool| {
                    let id = toggle.clone();
                    // Turned on only once the owner read what that does in Home Assistant.
                    if on && twinned {
                        said.update(|all| { all.remove(&id); });
                        confirming.set(Some(id));
                        return;
                    }
                    spawn_local(async move {
                        let answer = api::enable(&id, on).await;
                        if twinned {
                            let note = answer.map(|done| turned_off_note(&done));
                            let _ = said.try_update(|all| all.insert(id, note));
                        }
                        shared.reread();
                    });
                })
            />
            <div class="meta">
                {format!("{} trigger{} · {} steps · {last}", flow.triggers,
                    if flow.triggers == 1 { "" } else { "s" }, flow.nodes)}
                {reason.map(|r| view! { <div style="color: var(--error)">{r}</div> })}
            </div>
            {also.map(|said| view! { <div class="problem warning" role="note">{said}</div> })}
            {move || (confirming.get().as_deref() == Some(warned.as_str())).then(|| {
                let id = warned.clone();
                let automation = twin.clone().unwrap_or_default();
                view! {
                    <HandOverWarning flow=warned.clone() automation=automation busy=handing
                        confirm=Callback::new(move |()| {
                            let id = id.clone();
                            handing.set(true);
                            spawn_local(async move {
                                let answer = api::enable_handing_over(&id).await.map(|done| turned_on_note(&done));
                                let _ = handing.try_set(false);
                                let _ = confirming.try_set(None);
                                let _ = said.try_update(|all| all.insert(id, answer));
                                shared.reread();
                            });
                        })
                        cancel=Callback::new(move |()| confirming.set(None)) />
                }
            })}
            {move || said.with(|all| all.get(&told).cloned()).map(|note| match note {
                Ok(note) => view! { <p class="meta" on:click=|e| e.stop_propagation()>{note}</p> }.into_any(),
                Err(why) => view! { <div class="problems-box" on:click=|e| e.stop_propagation()>{why}</div> }.into_any(),
            })}
        </div>
    }
}

/// What the "Add from Home Assistant" window shows: whether it's open, what it found,
/// what adding each one said (by `entity_id`), what Restore or Forget said, and how far "Add
/// all" got.
#[derive(Clone, Copy)]
struct HaPanel {
    open: RwSignal<bool>,
    found: RwSignal<Option<Result<api::HaAutomations, String>>>,
    results: RwSignal<BTreeMap<String, Result<api::BroughtOver, String>>>,
    /// What Restore or Forget said, kept after the list is read again without that one.
    note: RwSignal<Option<Result<String, String>>>,
    /// "Add all" or "Check all" underway: what it is doing.
    adding_all: RwSignal<Option<String>>,
    /// What "Check all" found.
    checks: ha_report::Checks,
}

impl HaPanel {
    fn load(self) {
        self.found.set(None);
        spawn_local(async move {
            let _ = self.found.try_set(Some(api::ha_automations().await));
        });
    }

    fn show(self) {
        self.results.set(BTreeMap::new());
        self.checks.set(BTreeMap::new());
        self.note.set(None);
        self.open.set(true);
        self.load();
    }
}

/// Home Assistant's own automations and scripts, in a window over the list, as the shell's "+ Add device"
/// lists what extensions found: add one, or all. Each is added as a flow that's off, under
/// "Run by Home Assistant": Home Assistant keeps running its own until the owner turns the
/// flow on. Below them, what Irori switched off there (issue #199), with Restore and Forget.
#[component]
fn AddFromHomeAssistant(panel: HaPanel, brought: Callback<()>) -> impl IntoView {
    let HaPanel {
        open,
        found,
        results,
        note,
        adding_all,
        checks,
    } = panel;
    let close = move || {
        if adding_all.get_untracked().is_none() {
            open.set(false);
        }
    };
    // Checks each in turn. Nothing is written, in Irori or in Home Assistant.
    let check_all = move |ids: Vec<String>| {
        checks.set(BTreeMap::new());
        spawn_local(async move {
            for (n, entity_id) in ids.iter().enumerate() {
                let _ = adding_all.try_set(Some(format!("Checking {} of {}…", n + 1, ids.len())));
                let answer = api::check(entity_id).await;
                let _ = checks.try_update(|all| all.insert(entity_id.clone(), answer));
            }
            let _ = adding_all.try_set(None);
        });
    };
    let add_all = move |ids: Vec<String>| {
        spawn_local(async move {
            // Those that need devices wait, so the owner is asked about all their devices once.
            let mut waiting: Vec<(String, api::NeedsDevices)> = Vec::new();
            for (n, entity_id) in ids.iter().enumerate() {
                let _ = adding_all.try_set(Some(format!("Adding {} of {}…", n + 1, ids.len())));
                let answer = api::bring_over(entity_id).await;
                if let Ok(api::BroughtOver {
                    needs_devices: Some(needs),
                    ..
                }) = &answer
                {
                    waiting.push((entity_id.clone(), needs.clone()));
                    continue;
                }
                let _ = results.try_update(|all| all.insert(entity_id.clone(), answer));
            }
            if let Some((_, first)) = waiting.first() {
                let mut entities: Vec<String> = waiting
                    .iter()
                    .flat_map(|(_, needs)| needs.entities.iter().cloned())
                    .collect();
                entities.sort();
                entities.dedup();
                let needs = api::NeedsDevices {
                    protocol: first.protocol.clone(),
                    entities,
                };
                let _ = adding_all.try_set(Some("Asking to add their devices…".to_owned()));
                let added = api::add_devices(&needs).await;
                for (n, (entity_id, _)) in waiting.iter().enumerate() {
                    let _ = adding_all.try_set(Some(format!(
                        "Adding {} of {} that needed devices…",
                        n + 1,
                        waiting.len()
                    )));
                    let answer = match &added {
                        Ok(_) => api::once_added(entity_id).await,
                        Err(why) => Err(api::not_added(why.clone())),
                    };
                    let _ = results.try_update(|all| all.insert(entity_id.clone(), answer));
                }
            }
            let _ = adding_all.try_set(None);
            brought.run(());
            panel.load();
        });
    };
    let rows = move |found: Vec<api::HaAutomation>| {
        view! {
            <div class="cards ha-rows">
                {found.into_iter().map(|one| view! {
                    <HaRow automation=one results=results checks=checks busy_all=adding_all
                        brought=Callback::new(move |()| {
                            brought.run(());
                            panel.load();
                        }) />
                }).collect_view()}
            </div>
        }
    };
    view! {
        {move || open.get().then(|| view! {
            <leptos::portal::Portal>
                <div class="json-backdrop"
                    on:pointerdown=move |_| close()
                    on:keydown=move |e| {
                        if e.key() == "Escape" {
                            e.stop_propagation();
                            close();
                        }
                    }>
                    <div class="json-window ha-window" role="dialog" aria-modal="true"
                        aria-label="Add from Home Assistant"
                        on:click=|e| e.stop_propagation()
                        on:pointerdown=|e| e.stop_propagation()>
                        <div class="json-head">
                            <h2>"Add from Home Assistant"</h2>
                            <button type="button" class="x" aria-label="Close"
                                on:click=move |_| close()>"×"</button>
                        </div>
                        <div class="json-body">
                            <p class="muted">
                                "Each is added as a flow that is off, under “Run by Home Assistant”: "
                                "Home Assistant keeps running its own. Only when you turn the flow on "
                                "does Irori run it and switch Home Assistant's off, after asking you. "
                                "If it uses devices that are not in your home yet, Irori asks to add "
                                "them too. If anything in one cannot be done by a flow yet, it is not "
                                "added, and you are told why."
                            </p>
                            <p class="muted">
                                "A script is added as a flow that other flows run. The scripts an "
                                "automation runs are added with it. A flow made from a script is on, "
                                "but it does nothing until another flow runs it or you test it. "
                                "The script in Home Assistant is not changed."
                            </p>
                            {move || match found.get() {
                                None => view! { <p class="muted">"Asking Home Assistant…"</p> }.into_any(),
                                Some(Err(why)) => view! { <div class="problems-box">{why}</div> }.into_any(),
                                Some(Ok(all)) => {
                                    let off = all.switched_off;
                                    // What "Add all" adds: every one that can be read and isn't
                                    // here yet, nor refused already.
                                    // Scripts first, as automations run them.
                                    let everything = || all.scripts.iter().chain(&all.automations);
                                    let addable: Vec<String> = everything()
                                        .filter(|automation| automation.flow.is_none() && automation.readable)
                                        .map(|automation| automation.entity_id.clone())
                                        .filter(|entity_id| results.with_untracked(|tried| !tried.contains_key(entity_id)))
                                        .collect();
                                    let count = addable.len();
                                    let total = all.automations.len();
                                    let scripts = all.scripts.len();
                                    let every: Vec<String> = everything()
                                        .map(|automation| automation.entity_id.clone())
                                        .collect();
                                    view! {
                                        <div class="row ha-window-bar">
                                            <span class="muted grow">
                                                {move || adding_all.get().unwrap_or_else(|| {
                                                    let and_scripts = match scripts {
                                                        0 => String::new(),
                                                        1 => " and 1 script".to_owned(),
                                                        n => format!(" and {n} scripts"),
                                                    };
                                                    format!("{total} automation{}{and_scripts} in Home Assistant",
                                                        if total == 1 { "" } else { "s" })
                                                })}
                                            </span>
                                            {(total + scripts > 0).then(|| view! {
                                                <button class="btn"
                                                    title="Checks how each automation and script would be added, without adding anything"
                                                    disabled=move || adding_all.get().is_some()
                                                    on:click=move |_| check_all(every.clone())>
                                                    "Check all"
                                                </button>
                                            })}
                                            {(count > 0).then(|| view! {
                                                <button class="btn primary"
                                                    disabled=move || adding_all.get().is_some()
                                                    on:click=move |_| add_all(addable.clone())>
                                                    {format!("Add all ({count})")}
                                                </button>
                                            })}
                                        </div>
                                        <ha_report::CheckReport checks=checks />
                                        {if all.automations.is_empty() {
                                            view! { <p class="muted">"Home Assistant has no automations."</p> }.into_any()
                                        } else {
                                            rows(all.automations).into_any()
                                        }}
                                        {(!all.scripts.is_empty()).then(|| view! {
                                            <h3>"Scripts"</h3>
                                            {rows(all.scripts)}
                                        })}
                                        {move || note.get().map(|said| match said {
                                            Ok(said) => view! { <p class="meta">{said}</p> }.into_any(),
                                            Err(why) => view! { <div class="problems-box">{why}</div> }.into_any(),
                                        })}
                                        {(!off.is_empty()).then(|| view! {
                                            <SwitchedOffList off=off note=note changed=Callback::new(move |()| {
                                                brought.run(());
                                                panel.load();
                                            }) />
                                        })}
                                    }.into_any()
                                }
                            }}
                        </div>
                    </div>
                </div>
            </leptos::portal::Portal>
        })}
    }
}

/// One of Home Assistant's automations or scripts, and what bringing it over did.
#[component]
fn HaRow(
    automation: api::HaAutomation,
    results: RwSignal<BTreeMap<String, Result<api::BroughtOver, String>>>,
    checks: ha_report::Checks,
    /// "Add all" underway: one at a time.
    busy_all: RwSignal<Option<String>>,
    brought: Callback<()>,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    let entity_id = automation.entity_id.clone();
    let result = {
        let entity_id = entity_id.clone();
        move || results.with(|all| all.get(&entity_id).cloned())
    };
    let checked = {
        let entity_id = entity_id.clone();
        move || {
            let tried = results.with(|all| all.contains_key(&entity_id));
            if tried {
                None
            } else {
                checks.with(|all| all.get(&entity_id).cloned())
            }
        }
    };
    let bring = move |_| {
        let entity_id = entity_id.clone();
        busy.set(true);
        spawn_local(async move {
            let answer = api::bring_over_adding_devices(&entity_id).await;
            let made = matches!(&answer, Ok(done) if done.flow.is_some());
            let _ = busy.try_set(false);
            let _ = results.try_update(|all| all.insert(entity_id, answer));
            if made {
                brought.run(());
            }
        });
    };
    let is_script = automation.entity_id.starts_with("script.");
    let state = match (is_script, automation.on) {
        (true, true) => Some("running in Home Assistant"),
        (true, false) => None,
        (false, true) => Some("on in Home Assistant"),
        (false, false) => Some("off in Home Assistant"),
    };
    let action = match (&automation.flow, automation.readable) {
        (Some(flow), _) => {
            let flow = flow.clone();
            view! {
                <span class="chip ok">"Added"</span>
                <button class="btn" on:click=move |_| go(Route::Flow(flow.clone()))>"Open"</button>
            }
            .into_any()
        }
        (None, false) if is_script => view! {
            <span class="muted" title="Home Assistant did not say which configuration belongs to this script. Open this window again to retry.">
                "Cannot be read now"
            </span>
        }
        .into_any(),
        (None, false) => view! {
            <span class="muted" title="Home Assistant stores no configuration for an automation defined in YAML without an ID">
                "Cannot be read: written in YAML without an id"
            </span>
        }
        .into_any(),
        (None, true) => view! {
            <button class="btn primary" disabled=move || busy.get() || busy_all.get().is_some() on:click=bring>
                {move || if busy.get() { "Adding…" } else { "Add" }}
            </button>
        }
        .into_any(),
    };
    view! {
        <div class="flow-card">
            <div class="row">
                <span class="name grow">{automation.name.clone()}</span>
                {state.map(|state| view! { <span class="chip">{state}</span> })}
                {action}
            </div>
            <div class="meta mono">{automation.entity_id.clone()}</div>
            // What a check found, until Add says more.
            {move || checked().map(|checked| view! {
                <ha_report::CheckedRow checked=checked />
            })}
            {move || result().map(|answer| match answer {
                Err(why) => view! { <div class="problems-box">{why}</div> }.into_any(),
                Ok(done) if !done.untranslatable.is_empty() => view! {
                    <div class="problems-box">
                        <strong>"It cannot be added yet. "</strong>
                        "Home Assistant continues to run it. Not supported in flows yet:"
                        <ul>
                            {done.untranslatable.into_iter().map(|why| view! { <li>{why}</li> }).collect_view()}
                        </ul>
                    </div>
                }.into_any(),
                Ok(done) => {
                    let flow = done.flow.unwrap_or_default();
                    let open = flow.clone();
                    view! {
                        <p class="meta">
                            {match (done.already, is_script) {
                                (true, _) => "Added before, as ",
                                (false, true) => "Added as ",
                                (false, false) => "Added, switched off, as ",
                            }}
                            <a href="#" on:click=move |e| {
                                e.prevent_default();
                                go(Route::Flow(open.clone()));
                            }>{flow}</a>
                            {if is_script {
                                ". Other flows can run it."
                            } else {
                                ". Home Assistant continues to run its automation until you turn the flow on."
                            }}
                        </p>
                        {(!done.scripts.is_empty()).then(|| view! {
                            <div class="meta ha-checked">
                                {format!("Added with the scripts it runs: {}.", done.scripts.join(", "))}
                            </div>
                        })}
                        <ha_report::Notes notes=done.notes />
                    }.into_any()
                }
            })}
        </div>
    }
}

/// What Irori switched off in Home Assistant (issue #199), each with a way back: Restore turns
/// its flow off and switches it back on there; Forget only takes it off the list, for one
/// switched back on in Home Assistant by hand.
#[component]
fn SwitchedOffList(
    off: Vec<api::SwitchedOff>,
    note: RwSignal<Option<Result<String, String>>>,
    changed: Callback<()>,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    view! {
        <div class="hand-over">
            <p>
                <strong>"Switched off in Home Assistant by Irori. "</strong>
                <span class="muted">
                    "Each stays off while its flow runs in Irori and while Irori is stopped. "
                    "Restore turns the flow off and turns the automation on again."
                </span>
            </p>
            {off.into_iter().map(|twin| {
                let restoring = twin.entity_id.clone();
                let forgetting = twin.entity_id.clone();
                let act = move |entity_id: String, restore: bool| {
                    busy.set(true);
                    spawn_local(async move {
                        let answer = if restore {
                            api::ha_restore(&entity_id).await.map(|done| api::still_waiting(&done).map_or_else(
                                || "Switched back on in Home Assistant.".to_owned(),
                                |why| format!("Its flow is off. It will be turned on again in Home Assistant when possible: {why}"),
                            ))
                        } else {
                            api::ha_forget(&entity_id).await.map(|_| "Taken off the list.".to_owned())
                        };
                        let _ = busy.try_set(false);
                        let _ = note.try_set(Some(answer));
                        changed.run(());
                    });
                };
                let forget = act;
                view! {
                    <div class="row">
                        <span class="name grow">{twin.name.clone()}" "<span class="meta mono">{twin.entity_id.clone()}</span></span>
                        {match (&twin.flow, twin.waiting) {
                            (Some(flow), _) => {
                                let flow = flow.clone();
                                let open = flow.clone();
                                view! {
                                    <a href="#" on:click=move |e| {
                                        e.prevent_default();
                                        go(Route::Flow(open.clone()));
                                    }>{format!("on in Irori as {flow}")}</a>
                                }.into_any()
                            }
                            (None, _) => view! { <span class="chip warn">"waiting to be switched back on"</span> }.into_any(),
                        }}
                        <button class="btn" disabled=move || busy.get()
                            on:click=move |_| act(restoring.clone(), true)>"Restore"</button>
                        <button class="btn" disabled=move || busy.get()
                            title="Removes it from this list only. Use this for an automation that was turned on again manually in Home Assistant."
                            on:click=move |_| forget(forgetting.clone(), false)>"Forget"</button>
                    </div>
                }
            }).collect_view()}
        </div>
    }
}
