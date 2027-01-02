//! A flow's editor: the canvas in the middle, where a node opens up to be edited; what can be
//! added on the left; and a panel on the right for the flow's settings, its runs, tests, "why
//! didn't it fire?", and versions.

use std::time::Duration;

use irori_flow_types::api::{ActiveRun, Armed, Problem, Severity};
use irori_flow_types::trace::RunRecord;
use irori_flow_types::{Flow, NodeId};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast as _;

use crate::{Home, Route, api, canvas, go, inspector, model, panels};

/// What's selected on the canvas.
#[derive(Debug, Clone, PartialEq)]
pub enum Selected {
    Nothing,
    Node(NodeId),
    Wire(usize),
}

/// What the canvas shows.
#[derive(Debug, Clone, PartialEq)]
pub enum View {
    /// The draft, to edit, with live runs on it.
    Edit,
    /// A run, drawn on the definition it ran; steps up to `upto` shown.
    Trace {
        record: Box<RunRecord>,
        flow: Box<Flow>,
        upto: usize,
    },
    /// The draft against another version.
    Diff { other: Box<Flow>, version: String },
}

/// The panel's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Flow,
    Runs,
    Test,
    Why,
    Versions,
}

/// Everything the editor's parts share.
#[derive(Debug, Clone, Copy)]
pub struct Editing {
    pub draft: RwSignal<Option<Flow>>,
    pub saved: RwSignal<Option<Flow>>,
    pub is_new: RwSignal<bool>,
    pub problems: RwSignal<Vec<Problem>>,
    pub selected: RwSignal<Selected>,
    pub view: RwSignal<View>,
    pub tab: RwSignal<Tab>,
    pub active: RwSignal<Vec<ActiveRun>>,
    pub armed: RwSignal<Armed>,
    pub message: RwSignal<Option<String>>,
    /// Ticks every second while something is running, for countdowns.
    pub tick: RwSignal<u64>,
    /// The draft from before a suggestion, so Discard can put it back. A later suggestion
    /// does not replace it.
    pub before: RwSignal<Option<Flow>>,
    /// A suggestion that arrived before this flow had loaded.
    pub waiting: RwSignal<Option<serde_json::Value>>,
}

impl Editing {
    /// Changes the draft. Only in edit view: a trace or a diff is looked at, not edited.
    pub fn edit(&self, f: impl FnOnce(&mut Flow)) {
        if !matches!(self.view.get_untracked(), View::Edit) {
            self.view.set(View::Edit);
        }
        self.draft.update(|draft| {
            if let Some(flow) = draft {
                f(flow);
            }
        });
    }

    pub fn id(&self) -> String {
        self.draft
            .with_untracked(|draft| draft.as_ref().map(|f| f.id.to_string()))
            .unwrap_or_default()
    }

    pub fn dirty(&self) -> bool {
        self.is_new.get() || self.draft.get() != self.saved.get()
    }

    /// Problems pinned to one node.
    pub fn problems_at(&self, node: &NodeId) -> Vec<Problem> {
        self.problems.with(|problems| {
            problems
                .iter()
                .filter(|p| p.node.as_ref() == Some(node))
                .cloned()
                .collect()
        })
    }
}

/// Draws `value` on this editor when it is the flow open here.
///
/// A new, unsaved flow takes only a suggestion from the new-automation chat: it has no id yet,
/// and Save names it. A saved one takes only its own, from its own chat. One already drawn is ignored: repeating it would undo Discard or wipe an
/// edit. Nothing is written.
fn offer(ed: Editing, wrapped: serde_json::Value) {
    // The shell says which chat it came from: a new flow's, or a saved one's.
    let for_new = wrapped["new"].as_bool() == Some(true);
    if for_new != ed.is_new.get_untracked() || crate::flow_already_shown(&wrapped) {
        return;
    }
    let value = wrapped["flow"].clone();
    let Some(current) = ed.draft.get_untracked() else {
        ed.waiting.set(Some(wrapped));
        return;
    };
    ed.waiting.set(None);
    let Ok(proposed) = serde_json::from_value::<Flow>(value.clone()) else {
        return;
    };
    if !ed.is_new.get_untracked() && proposed.id != current.id {
        return;
    }
    // Comparing with a version stays that comparison; Done comes back to the suggestion.
    // A run being played steps aside, so the suggestion is what's on the canvas.
    if matches!(ed.view.get_untracked(), View::Trace { .. }) {
        ed.view.set(View::Edit);
    }
    let (next, before) = model::suggest(current, ed.before.get_untracked(), proposed);
    ed.draft.set(Some(next));
    ed.before.set(Some(before));
    crate::remember_flow(wrapped);
}

#[component]
pub fn Editor(id: String, is_new: bool) -> impl IntoView {
    let home = expect_context::<Home>();
    let ed = Editing {
        draft: RwSignal::new(None),
        saved: RwSignal::new(None),
        is_new: RwSignal::new(is_new),
        problems: RwSignal::new(Vec::new()),
        selected: RwSignal::new(Selected::Nothing),
        view: RwSignal::new(View::Edit),
        tab: RwSignal::new(Tab::Flow),
        active: RwSignal::new(Vec::new()),
        armed: RwSignal::new(Armed::Disabled),
        message: RwSignal::new(None),
        tick: RwSignal::new(0),
        before: RwSignal::new(None),
        waiting: RwSignal::new(None),
    };
    provide_context(ed);
    let failed = RwSignal::new(None::<String>);

    // A suggestion for the flow this editor has open. The same JSON twice is ignored, so a
    // replay doesn't undo Discard or replace an edit. One that arrives early waits for the load.
    if let Some(incoming) = crate::incoming_flow() {
        Effect::new(move |_| {
            if let Some(value) = incoming.get() {
                offer(ed, value);
            }
        });
    }

    if is_new {
        ed.draft.set(Some(model::blank(&home)));
    } else {
        let id = id.clone();
        spawn_local(async move {
            match api::get(&id).await {
                Ok(detail) => {
                    ed.saved.set(Some(detail.flow.clone()));
                    ed.draft.set(Some(detail.flow));
                    ed.problems.set(detail.problems);
                    ed.armed.set(detail.armed);
                    if let Some(value) = ed.waiting.get_untracked() {
                        offer(ed, value);
                    }
                }
                Err(why) => failed.set(Some(why)),
            }
        });
    }

    // Every edit is checked against the home a moment after it's made.
    let generation = StoredValue::new(0u64);
    Effect::new(move |_| {
        let Some(flow) = ed.draft.get() else {
            return;
        };
        let mine = generation.get_value() + 1;
        generation.set_value(mine);
        spawn_local(async move {
            gloo_timers::future::sleep(Duration::from_millis(350)).await;
            if generation.try_get_value() != Some(mine) {
                return;
            }
            if let Ok(problems) = api::validate(&flow).await
                && generation.try_get_value() == Some(mine)
            {
                ed.problems.set(problems);
            }
        });
    });

    // Runs in progress, every second, and a clock for their countdowns.
    let alive = StoredValue::new(true);
    spawn_local(async move {
        loop {
            if !alive.try_get_value().unwrap_or(false) {
                return;
            }
            let id = ed.id();
            // The editor may be closed while the answer is on its way.
            if !id.is_empty()
                && !ed.is_new.get_untracked()
                && let Ok(active) = api::active(&id).await
                && ed
                    .active
                    .try_get_untracked()
                    .is_some_and(|shown| shown != active)
            {
                let _ = ed.active.try_set(active);
            }
            if ed.active.try_with_untracked(|runs| !runs.is_empty()) == Some(true) {
                let _ = ed.tick.try_update(|t| *t += 1);
            }
            gloo_timers::future::sleep(Duration::from_secs(1)).await;
        }
    });
    on_cleanup(move || alive.set_value(false));

    // The side columns fold away to give the canvas the room; remembered on this browser.
    let left_open = RwSignal::new(remembered(LEFT_KEY));
    let right_open = RwSignal::new(remembered(RIGHT_KEY));

    let save = move || {
        let Some(mut flow) = ed.draft.get_untracked() else {
            return;
        };
        spawn_local(async move {
            if ed.is_new.get_untracked() {
                // A new flow's id comes from its name, and mustn't be one that's taken.
                let taken: Vec<String> = api::list()
                    .await
                    .map(|l| l.flows.iter().map(|f| f.id.to_string()).collect())
                    .unwrap_or_default();
                let base = model::slug(flow.name.as_str());
                let id = if taken.contains(&base) {
                    (2..)
                        .map(|n| format!("{base}_{n}"))
                        .find(|id| !taken.contains(id))
                        .unwrap_or(base)
                } else {
                    base
                };
                match id.parse() {
                    Ok(id) => flow.id = id,
                    Err(error) => {
                        ed.message.set(Some(format!("{error}")));
                        return;
                    }
                }
            }
            match api::save(&flow).await {
                Ok(saved) => {
                    let errors = saved.problems.iter().filter(|p| p.is_error()).count();
                    ed.problems.set(saved.problems);
                    ed.saved.set(Some(flow.clone()));
                    ed.draft.set(Some(flow.clone()));
                    ed.before.set(None);
                    ed.message.set(Some(if errors == 0 {
                        "Saved. It is running.".into()
                    } else {
                        format!(
                            "Saved, but it will not run until {errors} problem{} {} fixed.",
                            if errors == 1 { "" } else { "s" },
                            if errors == 1 { "is" } else { "are" }
                        )
                    }));
                    if ed.is_new.get_untracked() {
                        ed.is_new.set(false);
                        go(Route::Flow(flow.id.to_string()));
                    }
                    if let Ok(detail) = api::get(flow.id.as_str()).await {
                        ed.armed.set(detail.armed);
                    }
                }
                Err(why) => ed.message.set(Some(why)),
            }
        });
    };

    // Drawn once the flow is there, and not again with every edit: that would start the canvas
    // over, and drop a drag halfway through.
    let loaded = Memo::new(move |_| ed.draft.with(Option::is_some));

    // What the shell's Ask is about: this flow once it is here, by the name it has now.
    let shown = Memo::new(move |_| {
        ed.draft.with(|draft| {
            draft
                .as_ref()
                .map(|flow| (flow.id.to_string(), ed.is_new.get(), flow.name.to_string()))
        })
    });
    Effect::new(move |_| {
        crate::about(shown.get().map_or(
            serde_json::Value::Null,
            |(id, new, name)| serde_json::json!({ "id": id, "new": new, "name": name }),
        ));
    });
    let shell_asks = expect_context::<crate::ShellAsks>();

    let status = move || {
        let errors = ed
            .problems
            .with(|p| p.iter().filter(|p| p.severity == Severity::Error).count());
        let warnings = ed
            .problems
            .with(|p| p.iter().filter(|p| p.severity == Severity::Warning).count());
        let running = ed.active.with(Vec::len);
        view! {
            {(running > 0).then(|| view! {
                <span class="chip live"><span class="dot"></span>{format!("running ×{running}")}</span>
            })}
            {match ed.armed.get() {
                _ if ed.is_new.get() => view! { <span class="chip">"not saved yet"</span> }.into_any(),
                Armed::Armed => view! { <span class="chip ok"><span class="dot"></span>"on"</span> }.into_any(),
                Armed::Disabled => view! { <span class="chip">"off"</span> }.into_any(),
                Armed::Unarmed { .. } => view! { <span class="chip error">"cannot run"</span> }.into_any(),
            }}
            {ed.saved.with(|saved| saved.as_ref().and_then(|flow| flow.home_assistant.clone())).map(|twin| view! {
                <span class="chip" title=if twin.is_automation() {
                    format!("Imported from Home Assistant's {} (ID {}), which Home Assistant continues to run",
                        twin.entity_id, twin.id)
                } else {
                    format!("Imported from Home Assistant's {}. The script in Home Assistant is not changed.",
                        twin.entity_id)
                }>"From Home Assistant"</span>
            })}
            {(errors > 0).then(|| view! {
                <button class="chip error" on:click=move |_| {
                    ed.selected.set(Selected::Nothing);
                    ed.tab.set(Tab::Flow);
                }>{format!("{errors} to fix")}</button>
            })}
            {(warnings > 0).then(|| view! {
                <button class="chip warn" on:click=move |_| {
                    ed.selected.set(Selected::Nothing);
                    ed.tab.set(Tab::Flow);
                }>{format!("{warnings} warning{}", if warnings == 1 { "" } else { "s" })}</button>
            })}
        }
    };

    view! {
        {move || failed.get().map(|why| view! {
            <section class="list">
                <div class="problems-box">{why}</div>
                <p><button class="link" on:click=move |_| go(Route::List)>"Back to all flows"</button></p>
            </section>
        })}
        {move || loaded.get().then(move || view! {
            <div class="editor">
                <header class="bar">
                    <button class="btn small" on:click=move |_| go(Route::List) title="All flows">"←"</button>
                    <input
                        class="title"
                        type="text"
                        aria-label="Name"
                        prop:value=move || ed.draft.with(|d| d.as_ref().map(|f| f.name.to_string()).unwrap_or_default())
                        on:change=move |event| {
                            let name = event_target_value(&event);
                            if let Ok(name) = irori_types::Name::try_from(name.as_str()) {
                                ed.edit(|flow| flow.name = name);
                            }
                        }
                    />
                    <HeaderToggle />
                    {status}
                    <span class="grow"></span>
                    {move || ed.message.get().map(|m| view! { <span class="muted" style="font-size:.85rem">{m}</span> })}
                    // For an Irori from before the shell had an Ask for every page.
                    {move || (shell_asks.0.get() == Some(false)).then(|| view! {
                        <button class="btn ask" title=move || if ed.is_new.get() { "Ask for an automation" } else { "Ask about this automation" } on:click=move |event| {
                            let id = ed.id();
                            let new = ed.is_new.get_untracked();
                            // The shell draws the chat, outside this frame, so it is told
                            // where the button is.
                            let rect = event
                                .current_target()
                                .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                                .map(|button| button.get_bounding_client_rect())
                                .map(|rect| serde_json::json!({
                                    "bottom": rect.bottom(),
                                    "right": rect.right(),
                                }));
                            spawn_local(async move {
                                let _ = crate::bridge()
                                    .call("assistant", serde_json::json!({ "id": id, "new": new, "rect": rect }))
                                    .await;
                            });
                        }>
                            // The same spark as every other Ask in Irori.
                            <svg class="spark" viewBox="0 0 24 24" aria-hidden="true">
                                <path d="M12 3l1.9 5.6L19.5 10l-5.6 1.9L12 17.5l-1.9-5.6L4.5 10l5.6-1.4z"
                                    fill="currentColor" />
                            </svg>
                            "Ask"
                        </button>
                    })}
                    <inspector::FlowJson class="btn" />
                    <button class="btn" on:click=move |_| { ed.tab.set(Tab::Test); if !right_open.get_untracked() { flip(right_open, RIGHT_KEY); } }>"Test"</button>
                    <button class="btn primary" disabled=move || !ed.dirty() on:click=move |_| save()>
                        {move || if ed.dirty() { "Save" } else { "Saved" }}
                    </button>
                </header>
                <div class="body" class:left-closed=move || !left_open.get() class:right-closed=move || !right_open.get()>
                    <Palette />
                    <canvas::Canvas />
                    <button class="edge-toggle left" on:click=move |_| flip(left_open, LEFT_KEY)
                        title=move || if left_open.get() { "Hide the steps" } else { "Show the steps" }
                        aria-label=move || if left_open.get() { "Hide the steps" } else { "Show the steps" }>
                        {move || if left_open.get() { "‹" } else { "›" }}
                    </button>
                    <button class="edge-toggle right" on:click=move |_| flip(right_open, RIGHT_KEY)
                        title=move || if right_open.get() { "Hide the panel" } else { "Show the panel" }
                        aria-label=move || if right_open.get() { "Hide the panel" } else { "Show the panel" }>
                        {move || if right_open.get() { "›" } else { "‹" }}
                    </button>
                    <aside class="panel">
                        <nav class="tabs">
                            {[(Tab::Flow, "Edit"), (Tab::Runs, "Runs"), (Tab::Test, "Test"), (Tab::Why, "Why?"), (Tab::Versions, "Versions")]
                                .into_iter()
                                .map(|(tab, label)| view! {
                                    <button class:on=move || ed.tab.get() == tab on:click=move |_| ed.tab.set(tab)>{label}</button>
                                })
                                .collect_view()}
                        </nav>
                        <div class="panel-body">
                            {move || match ed.tab.get() {
                                Tab::Flow => view! { <div class="tab"><inspector::FlowForm /></div> }.into_any(),
                                Tab::Runs => view! { <div class="tab"><panels::Runs /></div> }.into_any(),
                                Tab::Test => view! { <div class="tab"><panels::Test /></div> }.into_any(),
                                Tab::Why => view! { <div class="tab"><panels::Why /></div> }.into_any(),
                                Tab::Versions => view! { <div class="tab"><panels::Versions /></div> }.into_any(),
                            }}
                        </div>
                    </aside>
                </div>
            </div>
        })}
    }
}

/// Turns the flow on or off. A saved flow switches at once; a new one when it's saved. One
/// brought over from Home Assistant is turned on only once its warning was read (issue #199),
/// and only as it's saved: its automation there is switched off first.
#[component]
fn HeaderToggle() -> impl IntoView {
    let ed = expect_context::<Editing>();
    let on = Signal::derive(move || ed.draft.with(|d| d.as_ref().is_some_and(|f| f.enabled)));
    let twin = Signal::derive(move || {
        ed.saved.with(|saved| {
            saved
                .as_ref()
                .and_then(|flow| flow.automation_twin().cloned())
        })
    });
    let confirming = RwSignal::new(false);
    let handing = RwSignal::new(false);
    let switched = move |id: String, on: bool, answer: Result<serde_json::Value, String>| {
        match answer {
            Ok(done) => {
                for signal in [ed.draft, ed.saved] {
                    signal.update(|f| {
                        if let Some(f) = f {
                            f.enabled = on;
                        }
                    });
                }
                if let Some(why) = api::still_waiting(&done) {
                    ed.message.set(Some(format!(
                        "Turned off. Home Assistant's automation will be turned on again when possible: {why}"
                    )));
                }
                spawn_local(async move {
                    if let Ok(detail) = api::get(&id).await {
                        ed.armed.set(detail.armed);
                    }
                });
            }
            Err(why) => ed.message.set(Some(why)),
        }
    };
    let set = Callback::new(move |on: bool| {
        let twinned = twin.get_untracked().is_some();
        if twinned && (ed.is_new.get_untracked() || ed.dirty()) {
            ed.message.set(Some(
                "Save your changes first: a flow imported from Home Assistant is turned on or off separately."
                    .to_owned(),
            ));
            return;
        }
        if ed.is_new.get_untracked() || ed.dirty() {
            ed.edit(|flow| flow.enabled = on);
            return;
        }
        if on && twinned {
            confirming.set(true);
            return;
        }
        let id = ed.id();
        spawn_local(async move {
            let answer = api::enable(&id, on).await;
            switched(id, on, answer);
        });
    });
    let confirm = Callback::new(move |()| {
        let id = ed.id();
        handing.set(true);
        spawn_local(async move {
            let answer = api::enable_handing_over(&id).await;
            let _ = handing.try_set(false);
            let _ = confirming.try_set(false);
            switched(id, true, answer);
        });
    });
    view! {
        <crate::widgets::Toggle on=on set=set label="On or off" />
        {move || (confirming.get()).then(|| view! {
            <div class="hand-over-float">
                <crate::widgets::HandOverWarning
                    flow=ed.id()
                    automation=twin.get().map(|twin| twin.entity_id).unwrap_or_default()
                    busy=handing
                    confirm=confirm
                    cancel=Callback::new(move |()| confirming.set(false)) />
            </div>
        })}
    }
}

/// What can be added: click one and it lands on the canvas, open.
#[component]
fn Palette() -> impl IntoView {
    let ed = expect_context::<Editing>();
    let home = expect_context::<Home>();
    let mut groups: Vec<&'static str> = Vec::new();
    for template in model::TEMPLATES {
        if !groups.contains(&template.group) {
            groups.push(template.group);
        }
    }
    view! {
        <nav class="palette" aria-label="Add a step">
            {groups.into_iter().map(|group| view! {
                <h3>{group}</h3>
                {model::TEMPLATES.iter().filter(|t| t.group == group).map(|template| {
                    let template = *template;
                    let colour = serde_json::from_value::<irori_flow_types::Node>((template.make)(&home))
                        .map(|node| model::family(&node))
                        .unwrap_or("var(--muted)");
                    view! {
                        <button on:click=move |_| {
                            let Ok(node) = serde_json::from_value::<irori_flow_types::Node>((template.make)(&home)) else {
                                return;
                            };
                            let mut added = None;
                            ed.edit(|flow| {
                                let id = model::fresh_id(flow, template.base);
                                let at = canvas::free_spot(flow);
                                flow.layout.insert(id.clone(), at);
                                flow.nodes.insert(id.clone(), node);
                                added = Some(id);
                            });
                            // It opens where it lands, ready to fill in.
                            if let Some(id) = added {
                                ed.selected.set(Selected::Node(id));
                            }
                        }>
                            <span class="swatch" style=format!("background:{colour}")></span>
                            {template.label}
                        </button>
                    }
                }).collect_view()}
            }).collect_view()}
        </nav>
    }
}

thread_local! {
    /// Which side columns are open, kept while the page is: going from one flow to another
    /// leaves them as they were. (The page's sandbox has no storage to keep them longer.)
    static OPEN: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((true, true)) };
}

const LEFT_KEY: usize = 0;
const RIGHT_KEY: usize = 1;

/// Whether a side column is open.
fn remembered(side: usize) -> bool {
    OPEN.with(|open| {
        if side == LEFT_KEY {
            open.get().0
        } else {
            open.get().1
        }
    })
}

fn flip(open: RwSignal<bool>, side: usize) {
    let now = !open.get_untracked();
    open.set(now);
    OPEN.with(|kept| {
        let (left, right) = kept.get();
        kept.set(if side == LEFT_KEY {
            (now, right)
        } else {
            (left, now)
        });
    });
}
