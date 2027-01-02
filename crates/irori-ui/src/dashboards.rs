//! Dashboards (`docs/specs/dashboards.md`): the list at `/dashboards`, and one dashboard at
//! `/d/<id>`, framed beside the sidebar or on its own (`?kiosk`).
//!
//! A dashboard's page runs in `<iframe sandbox="allow-scripts">`, like an extension's page
//! (`app_frame.rs`). This end answers its bridge messages, and checks every one against the
//! dashboard's lists as `/api/dashboards` gave them: the page never says what it may reach.
//! What a person may see is narrower still, since the home this page holds is already only
//! their rooms.

use std::collections::{BTreeMap, BTreeSet};

use irori_types::dashboard::{Dashboard, Theme};
use irori_types::{EntityId, EntityState};
use irori_ui_kit::dashboard::{Needs, needs, themed};
use irori_ui_kit::message::{Reply, Request, TOKENS, VERSION};
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use leptos_router::hooks::{use_navigate, use_params_map, use_query_map};
use web_sys::wasm_bindgen::JsCast;
use web_sys::wasm_bindgen::closure::Closure;

use crate::api::{self, DashboardEntry};
use crate::{Live, Motion, Session};

/// The dashboards this person may open, for the sidebar: each is a tab of its own. For an owner
/// it holds those being made too.
#[derive(Debug, Clone, Copy)]
pub struct BoardList(pub RwSignal<Vec<DashboardEntry>>);

impl BoardList {
    /// Reads the list again: after one is made, drafted, saved, restored or deleted.
    pub fn refresh(self) {
        spawn_local(async move {
            if let Ok(found) = api::fetch_dashboards().await {
                let _ = self.0.try_set(found);
            }
        });
    }
}

/// The glyph of a dashboard that has none of its own: four panes.
const BOARD_GLYPH: &str = r#"<rect x="3.5" y="4" width="7.5" height="9" rx="1.2" fill="none" stroke="currentColor" stroke-width="1.8"/><rect x="13" y="4" width="7.5" height="5" rx="1.2" fill="none" stroke="currentColor" stroke-width="1.8"/><rect x="13" y="11" width="7.5" height="9" rx="1.2" fill="none" stroke="currentColor" stroke-width="1.8"/><rect x="3.5" y="15" width="7.5" height="5" rx="1.2" fill="none" stroke="currentColor" stroke-width="1.8"/>"#;

/// A dashboard's glyph: its own shape, drawn by the shell as a line, or the plain one. The
/// shape is only ever the `d` of a path the shell makes, and the server let through nothing
/// but path data, so it can be no more than a shape.
#[component]
pub fn BoardGlyph(icon: String) -> impl IntoView {
    if icon.trim().is_empty() {
        view! { <svg viewBox="0 0 24 24" aria-hidden="true" inner_html=BOARD_GLYPH></svg> }
            .into_any()
    } else {
        view! {
            <svg viewBox="0 0 24 24" aria-hidden="true">
                <path d=icon fill="none" stroke="currentColor" stroke-width="1.8"
                    stroke-linecap="round" stroke-linejoin="round" />
            </svg>
        }
        .into_any()
    }
}

/// The sidebar's tabs for the dashboards, first under the mark.
#[component]
pub fn BoardLinks() -> impl IntoView {
    let list = expect_context::<BoardList>();
    let Session(session) = expect_context::<Session>();
    // Read again whenever who is signed in is known or changes.
    Effect::new(move |_| {
        session.track();
        list.refresh();
    });
    view! {
        <For
            each=move || list.0.get()
            key=|entry| (entry.id.clone(), entry.name.clone(), entry.icon.clone())
            children=move |entry| {
                let name = entry.name.clone();
                let title = entry.name.clone();
                let icon = entry.icon.clone();
                let arriving = ARRIVING.with_borrow_mut(|arriving| {
                    if arriving.as_deref() == Some(entry.id.as_str()) {
                        arriving.take().is_some()
                    } else {
                        false
                    }
                });
                view! {
                    <A href=format!("/d/{}", entry.id) attr:title=title
                        attr:class=arriving.then_some("arriving")>
                        <BoardGlyph icon=icon />
                        <span class="label">{name}</span>
                    </A>
                }
            }
        />
    }
}

/// Sets `signal` to `value` only when that changes it, so what is drawn from it is not drawn again.
fn keep<T: PartialEq + Send + Sync + 'static>(signal: RwSignal<T>, value: T) {
    if signal.with_untracked(|now| *now != value) {
        signal.set(value);
    }
}

/// Where a dashboard's page remembers that its chat was open. Closed is no entry at all.
fn chat_key(id: &str) -> String {
    format!("irori.dashboard-chat.{id}")
}

/// Takes `key` out of the browser's storage.
fn forget(key: &str) {
    if let Ok(Some(storage)) = window().local_storage() {
        let _ = storage.remove_item(key);
    }
}

/// How many pixels a rem is in this browser, which its own text size sets.
fn root_rem() -> f64 {
    document()
        .document_element()
        .and_then(|root| window().get_computed_style(&root).ok().flatten())
        .and_then(|style| style.get_property_value("font-size").ok())
        .and_then(|size| size.trim().trim_end_matches("px").parse::<f64>().ok())
        .filter(|rem| *rem > 0.0)
        .unwrap_or(16.0)
}

thread_local! {
    /// The dashboard just started with Create dashboard and its blank draft, for its page to
    /// start from instead of reading them again.
    static STARTED: std::cell::RefCell<Option<(String, api::DashboardDraft)>> =
        const { std::cell::RefCell::new(None) };
    /// The id of the dashboard just started, for its sidebar tab to open up rather than appear.
    static ARRIVING: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// What tells the dashboard on show that the device went dark or light.
    #[allow(clippy::type_complexity)]
    static DARK_LISTENER: std::cell::RefCell<Option<(web_sys::MediaQueryList, Closure<dyn Fn()>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Starts a new dashboard and opens it: a tab of its own in the sidebar, with the assistant in
/// the middle of it, waiting to be told what to draw.
#[component]
pub fn CreateDashboard() -> impl IntoView {
    let list = expect_context::<BoardList>();
    let navigate = use_navigate();
    let trouble = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let create = move |_| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        let navigate = navigate.clone();
        spawn_local(async move {
            match api::create_dashboard().await {
                Ok(id) => {
                    trouble.set(None);
                    // Its blank draft and the sidebar's new tab are read before leaving, so the
                    // new page is whole when the page change starts and nothing appears after it.
                    if let Ok(found) = api::dashboard_draft(&id).await {
                        STARTED.with_borrow_mut(|started| {
                            *started = Some((id.as_str().to_owned(), found));
                        });
                    }
                    ARRIVING.with_borrow_mut(|arriving| *arriving = Some(id.as_str().to_owned()));
                    match api::fetch_dashboards().await {
                        Ok(listed) => {
                            let _ = list.0.try_set(listed);
                        }
                        Err(_) => list.refresh(),
                    }
                    // The heading and the chat stay where they are and become the new
                    // dashboard's, rather than the page fading out and its chat rising again.
                    if let Some(root) = document().document_element() {
                        let _ = root.set_attribute("data-hint", "create");
                    }
                    navigate(&format!("/d/{id}"), Default::default());
                }
                Err(why) => trouble.set(Some(why)),
            }
            let _ = busy.try_set(false);
        });
    };
    view! {
        <button type="button" class="add create-dashboard" disabled=move || busy.get() on:click=create
            title="Start a new dashboard and describe it to the assistant">
            <svg viewBox="0 0 24 24" aria-hidden="true" inner_html=BOARD_GLYPH></svg>
            "Create dashboard"
        </button>
        {move || trouble.get().map(|why| view! { <span class="why" role="alert">{why}</span> })}
    }
}

/// `/dashboards`: the dashboards this person may open, and for the owner the assistant's
/// drafts that nobody has saved yet.
#[component]
pub fn Dashboards() -> impl IntoView {
    let Session(session) = expect_context::<Session>();
    // Not taken for an owner until the session says so.
    let owner = move || session.with(|s| s.as_ref().is_some_and(|s| s.owner));
    let list = expect_context::<BoardList>();
    let boards = RwSignal::new(None::<Result<Vec<DashboardEntry>, String>>);
    let load = move || {
        spawn_local(async move {
            boards.set(Some(api::fetch_dashboards().await));
        })
    };
    load();
    lay_desk(None);
    let more_of = RwSignal::new(None::<DashboardEntry>);
    view! {
        <div class="page-head">
            <h1>"Dashboards"</h1>
            {move || owner().then(|| view! {
                <div class="page-actions"><CreateDashboard /></div>
            })}
        </div>
        <p class="lede">
            {move || if owner() {
                "Screens for a wall tablet, a phone or a computer, laid out any way you like. To \
                 make one, click Create dashboard and describe the screen: what it is for, and what \
                 it shows and controls. The assistant draws it, and you save it. A dashboard \
                 reaches only the devices it names, and only in the rooms of the person who \
                 opens it."
            } else {
                "Screens the owner of the home made and shared with you. Each one shows only \
                 your rooms."
            }}
        </p>
        {move || match boards.get() {
            None => view! { <p class="muted">"Loading…"</p> }.into_any(),
            Some(Err(why)) => view! { <p class="banner" role="alert">{why}</p> }.into_any(),
            Some(Ok(list)) if list.is_empty() => view! {
                <p class="muted">
                    {if owner() {
                        "There are no dashboards yet."
                    } else {
                        "No dashboard has been shared with you yet."
                    }}
                </p>
            }
            .into_any(),
            Some(Ok(list)) => view! {
                <div class="ext-grid">
                    {list
                        .into_iter()
                        .map(|entry| view! {
                            <Card entry=entry owner=owner() more_of />
                        })
                        .collect_view()}
                </div>
            }
            .into_any(),
        }}
        {move || more_of.get().map(|entry| view! {
            <crate::modal::Modal title=entry.name.clone() on_close=move || more_of.set(None)>
                <More entry=entry owner=owner() reload=move || {
                    more_of.set(None);
                    load();
                    // The sidebar's tabs, too.
                    list.refresh();
                } />
            </crate::modal::Modal>
        })}
    }
}

/// One dashboard in the list, or a draft of a new one.
#[component]
fn Card(
    entry: DashboardEntry,
    owner: bool,
    more_of: RwSignal<Option<DashboardEntry>>,
) -> impl IntoView {
    let saved = entry.saved;
    let open = open_address(&entry);
    let badge = match (saved, entry.version) {
        _ if entry.extension.is_some() => "extension".to_owned(),
        (false, _) => "draft".to_owned(),
        // Put in its folder by hand: Irori has kept no version of it yet.
        (true, 0) => "saved".to_owned(),
        (true, version) => format!("version {version}"),
    };
    let waiting = (owner && entry.draft.is_some()).then_some(if saved {
        "The assistant has a change waiting."
    } else {
        "Drafted by the assistant. Open it to save it."
    });
    let name = entry.name.clone();
    let shared = shared_words(&entry);
    let description = described(&entry);
    let more = {
        let entry = entry.clone();
        move |_| more_of.set(Some(entry.clone()))
    };
    view! {
        <section class="ext-card dashboard-card">
            {owner.then(|| view! { <span class="ext-category">{badge}</span> })}
            <div class="ext-card-head">
                <div class="ext-card-title">
                    <A href=open.clone() attr:class="name">{name}</A>
                    {owner.then(|| view! { <span class="muted small">{shared}</span> })}
                </div>
            </div>
            <p class="muted ext-description">{description}</p>
            {waiting.map(|words| view! { <p class="dashboard-waiting">{words}</p> })}
            <button type="button" class="quiet-button ext-more-button" on:click=more>
                "Show more"
            </button>
            <div class="ext-actions">
                <A href=open attr:class="add">"Open"</A>
            </div>
        </section>
    }
}

/// Where a dashboard in the list opens: a draft of a new one opens as that draft, with Save.
fn open_address(entry: &DashboardEntry) -> String {
    match entry.draft {
        Some(n) if !entry.saved => format!("/d/{}?draft={n}", entry.id),
        _ => format!("/d/{}", entry.id),
    }
}

fn described(entry: &DashboardEntry) -> String {
    if entry.description.trim().is_empty() {
        "No description.".to_owned()
    } else {
        entry.description.clone()
    }
}

fn shared_words(entry: &DashboardEntry) -> String {
    match entry.people.len() {
        0 => "Only you".to_owned(),
        1 => "Shared with 1 person".to_owned(),
        n => format!("Shared with {n} people"),
    }
}

/// Everything a card had no room for: the whole description, what it reaches, its versions,
/// and Delete.
#[component]
fn More(
    entry: DashboardEntry,
    owner: bool,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    if let Some(extension) = entry.extension.clone() {
        return view! { <FromExtension entry extension owner reload /> }.into_any();
    }
    let trouble = RwSignal::new(None::<String>);
    let id = entry.id.clone();
    let saved = entry.saved;
    let waiting = (owner && saved)
        .then_some(entry.draft)
        .flatten()
        .map(|n| format!("/d/{id}?draft={n}"));
    let remove = {
        let id = id.clone();
        let name = entry.name.clone();
        move |_| {
            let asked = if saved {
                format!(
                    "Delete the dashboard \"{name}\" and all of its versions? This cannot be undone."
                )
            } else {
                format!("Delete the draft \"{name}\"? It was never saved.")
            };
            let confirmed = window().confirm_with_message(&asked).unwrap_or(false);
            if !confirmed {
                return;
            }
            let id = id.clone();
            spawn_local(async move {
                let done = if saved {
                    api::delete_dashboard(&id).await
                } else {
                    api::discard_dashboard_draft(&id).await
                };
                match done {
                    Ok(()) => {
                        forget(&chat_key(id.as_str()));
                        reload();
                    }
                    Err(why) => trouble.set(Some(why)),
                }
            });
        }
    };
    view! {
        <div class="ext-more">
            {owner.then(|| view! {
                <p class="muted small">
                    {if saved { format!("Version {}", entry.version) } else { "Draft, not saved".to_owned() }}
                    " · "{shared_words(&entry)}
                </p>
            })}
            <p>{described(&entry)}</p>
            <p class="muted small">{reach_words(&entry.entities, &entry.control)}</p>
            {waiting.map(|href| view! {
                <p class="dashboard-waiting">
                    "The assistant has a change waiting. "
                    <A href=href>"Look at it"</A>
                </p>
            })}
            {(owner && saved).then(|| view! {
                <h3>"Versions"</h3>
                <Versions id=id.clone() reload />
            })}
            {move || trouble.get().map(|why| view! { <p class="why" role="alert">{why}</p> })}
            {owner.then(|| view! {
                <p>
                    <button type="button" class="quiet-button danger" on:click=remove.clone()>
                        {if saved { "Delete dashboard" } else { "Delete draft" }}
                    </button>
                </p>
            })}
        </div>
    }
    .into_any()
}

/// The same for a dashboard that comes with an extension: its settings are the extension's, it has
/// no versions, and the owner says who may open it here.
#[component]
fn FromExtension(
    entry: DashboardEntry,
    extension: irori_types::ExtensionId,
    owner: bool,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let crate::users::People(everyone) = expect_context::<crate::users::People>();
    let Session(session) = expect_context::<Session>();
    if owner {
        crate::users::refresh(everyone, session);
    }
    let chosen = RwSignal::new(entry.people.clone());
    let before = entry.people.clone();
    let busy = RwSignal::new(false);
    let trouble = RwSignal::new(None::<String>);
    let save = {
        let id = entry.id.clone();
        move |_| {
            let id = id.clone();
            busy.set(true);
            spawn_local(async move {
                let done = api::share_dashboard(&id, &chosen.get_untracked()).await;
                busy.set(false);
                match done {
                    Ok(()) => reload(),
                    Err(why) => trouble.set(Some(why)),
                }
            });
        }
    };
    let changed = move || chosen.with(|chosen| *chosen != before);
    let people = move || {
        everyone
            .get()
            .into_iter()
            .filter(|person| person.role != irori_types::Role::Owner)
            .map(|person| {
                let (shown, flipped) = (person.id.clone(), person.id.clone());
                view! {
                    <button
                        type="button"
                        aria-pressed=move || {
                            chosen.with(|chosen| chosen.contains(&shown)).to_string()
                        }
                        on:click=move |_| chosen.update(|chosen| {
                            if chosen.contains(&flipped) {
                                chosen.retain(|id| *id != flipped);
                            } else {
                                chosen.push(flipped.clone());
                            }
                        })
                    >
                        {person.name.to_string()}
                    </button>
                }
            })
            .collect::<Vec<_>>()
    };
    view! {
        <div class="ext-more">
            <p class="muted small">"From an extension"{owner.then(|| format!(" · {}", shared_words(&entry)))}</p>
            <p>{described(&entry)}</p>
            <p class="muted small">{reach_words(&entry.entities, &entry.control)}</p>
            {owner.then(|| view! {
                <p class="muted small">
                    "To choose what it shows, change the extension's settings. An update of the "
                    "extension replaces the dashboard, and uninstalling the extension removes it."
                </p>
                <p><A href=settings_address(&extension) attr:class="quiet-button">"Settings"</A></p>
                <h3>"Who may open it"</h3>
                <p class="muted small">
                    "Owners always may. A regular user sees only the sensors in their rooms. \
                     Anyone who may open it can also read the sensors and values chosen in its \
                     settings."
                </p>
                {move || {
                    let people = people();
                    if people.is_empty() {
                        view! { <p class="muted small">"There are no regular users."</p> }.into_any()
                    } else {
                        view! {
                            <div class="choices" role="group" aria-label="Who may open it">{people}</div>
                        }
                        .into_any()
                    }
                }}
                {move || trouble.get().map(|why| view! { <p class="why" role="alert">{why}</p> })}
                {move || changed().then(|| view! {
                    <p>
                        <button type="button" class="add" disabled=busy on:click=save.clone()>
                            "Save"
                        </button>
                    </p>
                })}
            })}
        </div>
    }
}

/// Where an extension's settings open.
fn settings_address(extension: &irori_types::ExtensionId) -> String {
    format!("/extensions?settings={extension}")
}

/// What a dashboard may read and control, in words: "Shows sensors and cameras. Controls
/// lights." rather than its patterns.
fn reach_words(entities: &[String], control: &[String]) -> String {
    let shows = kinds(entities);
    let controls = kinds(control);
    match (shows.is_empty(), controls.is_empty()) {
        (true, true) => "Shows nothing yet.".to_owned(),
        (false, true) => format!("Shows {shows}. Controls nothing."),
        (true, false) => format!("Shows and controls {controls}."),
        (false, false) => format!("Shows {shows}. Controls {controls}."),
    }
}

/// The kinds of entity `patterns` reach, as a reader would say them.
fn kinds(patterns: &[String]) -> String {
    if patterns.iter().any(|pattern| pattern == "*") {
        return "everything".to_owned();
    }
    let mut words: Vec<String> = Vec::new();
    for pattern in patterns {
        let (domain, rest) = pattern.split_once('.').unwrap_or((pattern.as_str(), ""));
        let plural = plural(domain);
        let word = if rest == "*" {
            plural
        } else {
            format!("some {plural}")
        };
        if !words.contains(&word) {
            words.push(word);
        }
    }
    // "lights" covers "some lights".
    let all: Vec<String> = words
        .iter()
        .filter(|w| !w.starts_with("some "))
        .cloned()
        .collect();
    words.retain(|word| match word.strip_prefix("some ") {
        Some(rest) => !all.iter().any(|whole| whole == rest),
        None => true,
    });
    match words.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

fn plural(domain: &str) -> String {
    match domain {
        "binary_sensor" | "sensor" => "sensors",
        "light" => "lights",
        "switch" => "switches",
        "camera" => "cameras",
        "lock" => "locks",
        "climate" => "thermostats",
        "media_player" => "media players",
        "cover" => "covers",
        "fan" => "fans",
        "scene" => "scenes",
        "button" => "buttons",
        "number" => "number settings",
        "select" => "option settings",
        "weather" => "weather",
        "vacuum" => "vacuums",
        "alarm_control_panel" => "alarms",
        "valve" => "valves",
        "water_heater" => "water heaters",
        "humidifier" => "humidifiers",
        other => return other.replace('_', " "),
    }
    .to_owned()
}

/// A dashboard's kept versions, newest first, each of which can be restored.
#[component]
fn Versions(
    id: irori_types::DashboardId,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let versions = RwSignal::new(None::<Result<Vec<api::DashboardVersion>, String>>);
    {
        let id = id.clone();
        spawn_local(async move {
            versions.set(Some(api::dashboard_versions(&id).await));
        });
    }
    let trouble = RwSignal::new(None::<String>);
    view! {
        <div class="dashboard-versions">
            {move || match versions.get() {
                None => view! { <p class="muted small">"Loading…"</p> }.into_any(),
                Some(Err(why)) => view! { <p class="why">{why}</p> }.into_any(),
                Some(Ok(list)) if list.is_empty() => view! {
                    <p class="muted small">
                        "No versions are kept yet. A version is kept each time the dashboard is saved through Irori."
                    </p>
                }
                .into_any(),
                Some(Ok(list)) => {
                    let newest = list.first().map(|kept| kept.version);
                    view! {
                        <ul>
                            {list
                                .into_iter()
                                .map(|kept| {
                                    let id = id.clone();
                                    let current = Some(kept.version) == newest;
                                    let restore = move |_| {
                                        let id = id.clone();
                                        spawn_local(async move {
                                            match api::restore_dashboard(&id, kept.version).await {
                                                Ok(()) => reload(),
                                                Err(why) => trouble.set(Some(why)),
                                            }
                                        });
                                    };
                                    view! {
                                        <li>
                                            <span>{format!("Version {}", kept.version)}</span>
                                            <span class="muted small">{local_time(&kept.saved_at)}</span>
                                            {if current {
                                                view! { <span class="muted small">"Current"</span> }.into_any()
                                            } else {
                                                view! {
                                                    <button type="button" class="quiet-button" on:click=restore>
                                                        "Restore"
                                                    </button>
                                                }
                                                .into_any()
                                            }}
                                        </li>
                                    }
                                })
                                .collect_view()}
                        </ul>
                    }
                    .into_any()
                }
            }}
            {move || trouble.get().map(|why| view! { <p class="why" role="alert">{why}</p> })}
        </div>
    }
}

/// An RFC 3339 time in the device's own time zone, or as it came when it can't be read.
fn local_time(rfc3339: &str) -> String {
    let date = web_sys::js_sys::Date::new(&rfc3339.into());
    if date.get_time().is_nan() {
        return rfc3339.to_owned();
    }
    String::from(date.to_locale_string("default", &web_sys::wasm_bindgen::JsValue::UNDEFINED))
}

/// Questions offered in the chat of a dashboard that has nothing in it yet.
const EXAMPLES: &[&str] = &[
    "A phone page with my main lights as big buttons, each with a glyph for what it lights, \
     glowing when on",
    "A wall tablet by the front door: a big clock, the door lock, the doorbell camera and the \
     hall lights",
    "The living room at a glance: temperature, humidity, the TV and a button to turn \
     everything off",
    "A bedside screen, dark and quiet: the time, the bedroom lights and the alarm",
];

/// Whether adding this page to a phone's home screen adds Irori. The web app manifest always opens
/// the Devices list, so a dashboard shown full screen does without it: its shortcut then opens
/// the dashboard.
fn offer_manifest(offered: bool) {
    if let Some(link) = document().get_element_by_id("manifest") {
        let _ = link.set_attribute("rel", if offered { "manifest" } else { "" });
    }
}

/// `/d/<id>`: one dashboard. `?kiosk` shows it with nothing around it; `?theme=dark` or
/// `?theme=light` overrides its theme on this screen; `?chat` opens its chat beside it.
///
/// A dashboard that was only just started has nothing in it: its chat sits in the middle of the
/// page, with questions to start from. Once something is asked the chat moves to the right and
/// the dashboard appears on the left as the assistant writes it.
#[component]
pub fn DashboardPage() -> impl IntoView {
    let params = use_params_map();
    let query = use_query_map();
    let id = Memo::new(move |_| params.read().get("id").unwrap_or_default());
    let kiosk = Memo::new(move |_| query.read().get("kiosk").is_some());
    let Session(session) = expect_context::<Session>();
    // Not taken for an owner until the session says so: until then nobody may ask.
    let owner = Memo::new(move |_| session.with(|s| s.as_ref().is_some_and(|s| s.owner)));
    let theme = Memo::new(move |_| {
        query
            .read()
            .get("theme")
            .and_then(|value| Theme::from_query(&value))
    });
    // The sidebar is the shell's, outside this page: a class on `<html>` hides it.
    Effect::new(move |_| {
        if let Some(root) = document().document_element() {
            let _ = if kiosk.get() {
                root.class_list().add_1("kiosk")
            } else {
                root.class_list().remove_1("kiosk")
            };
        }
        offer_manifest(!kiosk.get());
    });
    on_cleanup(|| {
        if let Some(root) = document().document_element() {
            let _ = root.class_list().remove_1("kiosk");
        }
        offer_manifest(true);
    });
    let list = expect_context::<BoardList>();
    let chats = StoredValue::new(expect_context::<crate::assistant::Chats>());
    let scope = Memo::new(move |_| format!("dashboard:{}", id.get()));
    let chat = move || chats.with_value(|chats| chats.board_chat(&scope.get()));
    // The assistant's draft, shown to an owner in place of the saved dashboard until it is saved
    // or discarded, however the page was reached: from the sidebar, another tab or a reload.
    // `?draft=<n>` only makes each new draft load again. A kiosk shows what is saved.
    let drafting =
        Memo::new(move |_| query.read().get("draft").is_some() || (!kiosk.get() && owner.get()));
    lay_desk(Some(id));
    let entry = RwSignal::new(None::<Result<Option<DashboardEntry>, String>>);
    let draft = RwSignal::new(None::<api::DashboardDraft>);
    // Just started with Create dashboard: drawn at once from what was read there.
    let started = STARTED
        .with_borrow_mut(Option::take)
        .filter(|(started, _)| *started == id.get_untracked())
        .and_then(|(started, found)| {
            let dashboard_id = started.parse::<irori_types::DashboardId>().ok()?;
            entry.set(Some(Ok(Some(drafted(&dashboard_id, &found, None)))));
            draft.set(Some(found));
            Some(started)
        });
    let reload = RwSignal::new(0u32);
    // Whether the dashboard and its draft are being read again: until they are, Save and Discard
    // would act on a draft that may no longer be the newest.
    let loading = RwSignal::new(false);
    // Each load is numbered: one that comes back after a later one began, for this dashboard
    // or the one shown before it, is dropped rather than drawn over the newer.
    let loads = StoredValue::new(0u32);
    Effect::new(move |before: Option<String>| {
        let id = id.get();
        let drafting = drafting.get();
        // The draft's number is in the address, so a new draft loads again.
        query.track();
        reload.track();
        if before.is_none() && started.as_deref() == Some(id.as_str()) {
            return id;
        }
        // Gone to another dashboard: the one before's draft is let go at once, so Save and
        // HTML, which read it, never take it for this one's while this one loads.
        if before.is_some_and(|before| before != id) {
            draft.set(None);
        }
        let shown_id = id.clone();
        loads.update_value(|n| *n = n.wrapping_add(1));
        let this = loads.get_value();
        let current = move || loads.try_get_value() == Some(this);
        loading.set(true);
        spawn_local(async move {
            let saved = api::fetch_dashboards()
                .await
                .map(|list| list.into_iter().find(|entry| entry.id.as_str() == id));
            // The page may have gone meanwhile, and its address with it.
            if !current() {
                return;
            }
            // A new dashboard is only ever shown as its draft.
            let never_saved = matches!(&saved, Ok(Some(entry)) if !entry.saved);
            // Asked for only when there is one, so a dashboard with none is one request.
            let waiting = matches!(&saved, Ok(Some(entry)) if entry.draft.is_some());
            let drafting = drafting && (waiting || query.read_untracked().get("draft").is_some());
            let saved = if never_saved { Ok(None) } else { saved };
            let (the_draft, found) = match (
                drafting || never_saved,
                id.parse::<irori_types::DashboardId>(),
            ) {
                (true, Ok(dashboard_id)) => match api::dashboard_draft(&dashboard_id).await {
                    Ok(found) => {
                        let shown = drafted(
                            &dashboard_id,
                            &found,
                            saved.as_ref().ok().cloned().flatten(),
                        );
                        (Some(found), Ok(Some(shown)))
                    }
                    Err(_) => (None, saved),
                },
                _ => (None, saved),
            };
            if !current() {
                return;
            }
            // Read again and found as it was: the page is not drawn again.
            keep(draft, the_draft);
            keep(entry, Some(found));
            loading.set(false);
        });
        shown_id
    });
    // Nothing in it yet: started, and waiting for its first draft.
    let blank = Memo::new(move |_| {
        draft.with(|draft| draft.as_ref().is_some_and(|draft| draft.n == 0))
            && entry.with(|found| matches!(found, Some(Ok(Some(found))) if !found.saved))
    });
    // The chat beside the dashboard: open from `?chat`, from Ask, or from the page's own
    // button; always, while there is nothing else to show. Each dashboard remembers whether its
    // chat was open, so leaving for another page and coming back, or reloading, keeps it so.
    let chat_was_open = move |id: &str| {
        query.read_untracked().get("chat").is_some()
            || crate::devices::stored(&chat_key(id)).as_deref() == Some("open")
    };
    let chat_open = RwSignal::new(chat_was_open(&id.get_untracked()));
    Effect::new(move |before: Option<(String, bool)>| {
        let now = id.get();
        let asked = query.read().get("chat").is_some();
        match before {
            Some((before, _)) if before != now => chat_open.set(chat_was_open(&now)),
            // `?chat` added to this dashboard's address, as Ask does full screen.
            Some((_, false)) if asked => chat_open.set(true),
            _ => {}
        }
        (now, asked)
    });
    Effect::new(move |_| {
        let open = chat_open.get();
        let key = chat_key(&id.get_untracked());
        if open {
            crate::devices::remember(&key, "open");
        } else {
            forget(&key);
        }
    });
    // An answer that ends while this dashboard is on show: what it drafted is read again here,
    // whatever this page heard or missed of it, as when it was left and come back to.
    Effect::new(move |before: Option<(String, bool)>| {
        let scope = scope.get();
        let answering = chat().answering();
        if before.is_some_and(|(was, answering_then)| was == scope && answering_then && !answering)
        {
            list.refresh();
            loading.set(true);
            reload.update(|n| *n += 1);
        }
        (scope, answering)
    });
    let centered = Memo::new(move |_| blank.get() && !chat().started());
    // A dashboard that comes with an extension is not changed by the assistant, so it has no chat.
    let extension = Memo::new(move |_| {
        entry.with(|found| match found {
            Some(Ok(Some(found))) => found.extension.clone(),
            _ => None,
        })
    });
    // Its settings changed, or it was updated: it starts again, and the page is read again with
    // them. Only an owner is told how extensions are doing; others have it the next time they open
    // the dashboard.
    let live = expect_context::<Live>();
    let starts = Memo::new(move |_| {
        let extension = extension.get()?;
        let starts = live
            .home
            .with(|home| home.extensions.get(&extension).map(|found| found.starts));
        Some((extension, starts))
    });
    Effect::new(
        move |before: Option<Option<(irori_types::ExtensionId, Option<u64>)>>| {
            let now = starts.get();
            // No count after there was one: it was uninstalled, and its dashboard is gone too.
            if let (Some(Some((was, Some(before)))), Some((is, now))) = (&before, &now)
                && was == is
                && *now != Some(*before)
            {
                reload.update(|n| *n += 1);
            }
            now
        },
    );
    let docked = Memo::new(move |_| {
        extension.with(Option::is_none)
            && !kiosk.get()
            && owner.get()
            && !centered.get()
            && (chat_open.get() || blank.get())
    });
    let chat_shown = Memo::new(move |_| centered.get() || docked.get());
    // How far the chat travels to its place on the right, for its move to be drawn: from the
    // page's column when the first question was just asked, and otherwise a short way in from
    // the right, as when Ask opens it.
    let studio = NodeRef::<leptos::html::Div>::new();
    let shift = RwSignal::new(-32.0f64);
    Effect::new(move |before: Option<(String, bool)>| {
        let now = centered.get();
        let this = id.get();
        let same = before.as_ref().is_some_and(|(was, _)| *was == this);
        let was_centered = before.is_some_and(|(_, was)| was);
        if same && was_centered && !now {
            // Asked from the page's column: the chat stays beside what it draws, draft after
            // draft. It was where a page's column starts (index.html), 56rem wide in the
            // middle, and goes to the right edge, 26rem wide, in the browser's own rem.
            chat_open.set(true);
            if let Some(studio) = studio.get_untracked() {
                let width = f64::from(studio.client_width());
                let rem = root_rem();
                let was = ((width - 56.0 * rem) / 2.0).max(0.0) + 1.25 * rem;
                shift.set((width - 26.0 * rem - was).max(0.0));
            }
        } else if !now {
            shift.set(-32.0);
        }
        (this, now)
    });
    Effect::new(move |_| {
        if !docked.get() && !centered.get_untracked() {
            shift.set(-32.0);
        }
    });

    let navigate = use_navigate();
    let trouble = RwSignal::new(None::<String>);
    let save = {
        let navigate = navigate.clone();
        move |_| {
            // Only the draft on screen is saved: none while the assistant writes the next.
            if chat().answering() || loading.get_untracked() {
                return;
            }
            let Some(mut shown) = draft.get_untracked() else {
                return;
            };
            let Ok(dashboard_id) = id.get_untracked().parse::<irori_types::DashboardId>() else {
                return;
            };
            let navigate = navigate.clone();
            spawn_local(async move {
                // Who may open it is kept as it is saved now, whatever the draft holds: a draft
                // never shares a dashboard or stops sharing it.
                shown.dashboard.people = match api::fetch_dashboards().await {
                    Ok(list) => list
                        .into_iter()
                        .find(|entry| entry.id == dashboard_id && entry.saved)
                        .map(|entry| entry.people)
                        .unwrap_or_default(),
                    Err(why) => {
                        trouble.set(Some(why));
                        return;
                    }
                };
                match api::save_dashboard_draft(&dashboard_id, &shown).await {
                    Ok(()) => {
                        trouble.set(None);
                        navigate(&format!("/d/{dashboard_id}"), Default::default());
                        reload.update(|n| *n += 1);
                        list.refresh();
                    }
                    Err(why) => trouble.set(Some(why)),
                }
            });
        }
    };
    // Throwing the draft away shows the saved dashboard again. One that was never saved is
    // gone with it, and the assistant's page, where dashboards are started, is shown.
    let discard = {
        let navigate = navigate.clone();
        move |_| {
            if chat().answering() || loading.get_untracked() {
                return;
            }
            let Ok(dashboard_id) = id.get_untracked().parse::<irori_types::DashboardId>() else {
                return;
            };
            let navigate = navigate.clone();
            spawn_local(async move {
                match api::discard_dashboard_draft(&dashboard_id).await {
                    Ok(()) => {
                        let saved = api::fetch_dashboards().await.is_ok_and(|list| {
                            list.iter()
                                .any(|entry| entry.id == dashboard_id && entry.saved)
                        });
                        list.refresh();
                        if saved {
                            navigate(&format!("/d/{dashboard_id}"), Default::default());
                            reload.update(|n| *n += 1);
                        } else {
                            forget(&chat_key(dashboard_id.as_str()));
                            navigate("/assistant", Default::default());
                        }
                    }
                    Err(why) => trouble.set(Some(why)),
                }
            });
        }
    };
    let details = RwSignal::new(false);
    // Whether the page has a button of its own to ask for changes; until it says, it is taken
    // to have one, so no second button flashes up beside it.
    let own_button = RwSignal::new(true);
    Effect::new(move |_| {
        id.track();
        own_button.set(true);
    });
    let copied = RwSignal::new(None::<bool>);
    // The name and glyph, changed by hand in the chat's head.
    let editing = RwSignal::new(false);
    Effect::new(move |_| {
        id.track();
        editing.set(false);
    });
    // The page as one HTML file: its own style sheets and scripts written into it.
    let copy_html = move |_| {
        let Ok(dashboard_id) = id.get_untracked().parse::<irori_types::DashboardId>() else {
            return;
        };
        let drafted = draft
            .get_untracked()
            .filter(|draft| draft.n > 0)
            .map(|draft| draft.files);
        spawn_local(async move {
            let files = match drafted {
                Some(files) => Ok(files),
                None => api::read_dashboard(&dashboard_id)
                    .await
                    .map(|saved| saved.files),
            };
            let done = match files {
                Ok(files) => crate::log_window::write_to_clipboard(&one_file(&files)).await,
                Err(_) => false,
            };
            copied.set(Some(done));
            set_timeout(
                move || {
                    let _ = copied.try_set(None);
                },
                std::time::Duration::from_secs(2),
            );
        });
    };
    // While the assistant writes, and until what it wrote has loaded, the draft on screen may not
    // be the newest: Save and Discard wait.
    let settling = Memo::new(move |_| chat().answering() || loading.get());
    // Only the draft's Save and Discard sit above the dashboard: everything else is in the
    // chat, so a closed chat leaves the dashboard alone beside the sidebar.
    let bar = {
        let discard = discard.clone();
        move || {
            let save = save.clone();
            let discard = discard.clone();
            (!kiosk.get() && !centered.get()).then(|| {
                view! {
                    {move || draft.with(|draft| draft.as_ref().is_some_and(|draft| draft.n > 0)).then(|| view! {
                        <div class="banner dashboard-draft" role="status">
                            <span>{move || if settling.get() {
                                "The assistant is changing this draft. Save and Discard are \
                                 available when it is done."
                            } else {
                                "Drafted by the assistant. It is not saved yet."
                            }}</span>
                            <button
                                type="button"
                                class="add"
                                disabled=settling
                                on:click=save.clone()
                            >"Save"</button>
                            <button
                                type="button"
                                class="quiet-button"
                                disabled=settling
                                on:click=discard.clone()
                            >
                                "Discard"
                            </button>
                        </div>
                    })}
                    {move || trouble.get().map(|why| view! { <p class="banner" role="alert">{why}</p> })}
                    {move || extension.get().filter(|_| owner.get()).map(|extension| view! {
                        <div class="studio-from-extension">
                            <A href=settings_address(&extension) attr:class="quiet-button">
                                "Settings"
                            </A>
                            <button type="button" class="quiet-button"
                                on:click=move |_| details.set(true)>
                                "Details"
                            </button>
                        </div>
                    })}
                    // A page with no button of its own to ask for changes gets this one.
                    {move || (owner.get() && !docked.get() && !own_button.get()
                        && extension.with(Option::is_none)).then(|| view! {
                        <button
                            type="button"
                            class="ask studio-ask"
                            title="Change this dashboard with the assistant"
                            on:click=move |_| chat_open.set(true)
                        >
                            <crate::assistant::Spark />
                            "Ask"
                        </button>
                    })}
                }
            })
        }
    };
    // The page's own button: the chat beside it, or — full screen — the page with its chat.
    let on_ask = {
        let navigate = navigate.clone();
        Callback::new(move |()| {
            if kiosk.get_untracked() {
                navigate(
                    &format!("/d/{}?chat", id.get_untracked()),
                    Default::default(),
                );
            } else {
                chat_open.set(true);
            }
        })
    };
    // The dashboard as it is being written, over whatever was there: only while it is, so
    // what is left of a finished answer never stands in for the draft. Only whether there is
    // one is followed here; the preview follows the writing itself, so it is not built again
    // with each piece, nor the dashboard with each question.
    let previewing = Memo::new(move |_| {
        chat().answering()
            && chat()
                .building
                .with(|building| building.as_ref().is_some_and(|b| !files_of(b).is_empty()))
    });
    let shown = move || {
        if previewing.get() {
            let files = chat()
                .building
                .with_untracked(|building| building.as_ref().map(files_of))
                .unwrap_or_default();
            return view! { <BuildPreview files /> }.into_any();
        }
        if blank.get() {
            return view! {
                <div class="dashboard-building" role="status">
                    <span class="dashboard-building-pane"></span>
                    <span class="dashboard-building-pane"></span>
                    <span class="dashboard-building-pane"></span>
                    <p>"Reading the home and planning the page…"</p>
                </div>
            }
            .into_any();
        }
        match entry.get() {
            None => ().into_any(),
            Some(Err(why)) => view! {
                <section class="card"><h1>"Dashboard"</h1><p class="why">{why}</p></section>
            }
            .into_any(),
            // Gone: the assistant's page is shown instead (below).
            Some(Ok(None)) => ().into_any(),
            Some(Ok(Some(found))) => {
                let may_ask = (owner.get() && found.extension.is_none()).then_some(on_ask);
                view! {
                    <Board entry=found theme=theme.get() on_ask=may_ask own_button=own_button />
                }
                .into_any()
            }
        }
    };
    // A dashboard that is gone, deleted here or anywhere else, leaves for the assistant's page,
    // where dashboards are started, rather than a page saying it is not there.
    {
        let navigate = navigate.clone();
        Effect::new(move |_| {
            if matches!(entry.get(), Some(Ok(None))) && !blank.get() {
                details.set(false);
                // The assistant's page is an owner's; anybody else goes back to the list.
                navigate(
                    if owner.get_untracked() {
                        "/assistant"
                    } else {
                        "/dashboards"
                    },
                    leptos_router::NavigateOptions {
                        replace: true,
                        ..Default::default()
                    },
                );
            }
        });
    }
    let details_modal = move || {
        details.get().then(|| {
            entry.with(|found| found.as_ref().and_then(|found| found.as_ref().ok().cloned().flatten()))
                .map(|found| view! {
                    <crate::modal::Modal title=found.name.clone() on_close=move || details.set(false)>
                        <More entry=found owner=owner.get_untracked() reload=move || {
                            details.set(false);
                            list.refresh();
                            reload.update(|n| *n += 1);
                        } />
                    </crate::modal::Modal>
                })
        })
    };
    let close_chat = Callback::new(move |()| chat_open.set(false));
    let discard_blank = discard.clone();
    view! {
        <div
            class="studio"
            class:centered=move || centered.get()
            class:docked=move || docked.get()
            style=move || format!("--shift: {}px", shift.get())
            node_ref=studio
        >
            <div class="studio-stage">{bar} {shown}</div>
            {move || {
            // Its own for each dashboard: going from one to another in the sidebar keeps this
            // page, so the chat is built again for the one now shown.
            scope.track();
            chat_shown.get().then(|| {
                let discard_blank = discard_blank.clone();
                view! {
                    <aside class="studio-chat">
                        {move || centered.get().then(|| {
                            let discard_blank = discard_blank.clone();
                            view! {
                                <div class="studio-intro">
                                    <span class="studio-glyph"><BoardGlyph icon=String::new() /></span>
                                    <h1>"New dashboard"</h1>
                                    <button type="button" class="quiet-button" on:click=discard_blank>
                                        "Cancel"
                                    </button>
                                </div>
                            }
                        })}
                        {move || (!centered.get()).then(|| {
                            let shown = entry.with(|found| {
                                found.as_ref().and_then(|found| found.as_ref().ok().cloned().flatten())
                            });
                            let name = shown.as_ref().map(|found| found.name.clone()).unwrap_or_default();
                            let icon = shown.as_ref().map(|found| found.icon.clone()).unwrap_or_default();
                            let saved = shown.as_ref().is_some_and(|found| found.saved);
                            // Before its first draft there is nothing to rename or copy.
                            let written = !blank.get();
                            view! {
                                <div class="studio-tools">
                                    <span class="dashboard-glyph"><BoardGlyph icon=icon /></span>
                                    <h1>{name}</h1>
                                    {written.then(|| view! {
                                    <button type="button" class="quiet-button"
                                        title="Rename the dashboard or change its glyph"
                                        aria-expanded=move || editing.get().to_string()
                                        on:click=move |_| editing.update(|open| *open = !*open)>
                                        "Edit"
                                    </button>
                                    })}
                                    {saved.then(|| view! {
                                        <button type="button" class="quiet-button"
                                            on:click=move |_| details.set(true)>
                                            "Details"
                                        </button>
                                    })}
                                    {written.then(|| view! {
                                    <button type="button" class="quiet-button"
                                        title="Copy the page as one HTML file"
                                        on:click=copy_html>
                                        {move || match copied.get() {
                                            Some(true) => "Copied",
                                            Some(false) => "Copy failed",
                                            None => "HTML",
                                        }}
                                    </button>
                                    })}
                                </div>
                            }
                        })}
                        {move || (editing.get() && !centered.get()).then(|| {
                            let shown = entry.with_untracked(|found| {
                                found.as_ref().and_then(|found| found.as_ref().ok().cloned().flatten())
                            });
                            shown.map(|found| view! {
                                <NameEditor
                                    id=found.id.clone()
                                    name=found.name.clone()
                                    icon=found.icon.clone()
                                    done=Callback::new(move |changed: bool| {
                                        editing.set(false);
                                        if changed {
                                            list.refresh();
                                            reload.update(|n| *n += 1);
                                        }
                                    })
                                />
                            })
                        })}
                        <crate::assistant::Chat
                            scope=scope.get_untracked()
                            title="Dashboard".to_owned()
                            on_close=close_chat
                            examples=blank.get_untracked().then_some(EXAMPLES)
                        />
                    </aside>
                }
            })
            }}
        </div>
        {details_modal}
    }
}

/// Glyphs to choose from by hand: line drawings in a 24 by 24 box, as the assistant draws them.
const GLYPHS: &[(&str, &str)] = &[
    (
        "Dashboard",
        "M4 4h7v7H4zM13 4h7v7h-7zM4 13h7v7H4zM13 13h7v7h-7z",
    ),
    ("Home", "M3 11l9-7 9 7M5 10v10h14V10"),
    (
        "Light",
        "M9 18h6M10 21h4M12 3a6 6 0 0 0-4 10.5c.8.8 1 1.5 1 2.5h6c0-1 .2-1.7 1-2.5A6 6 0 0 0 12 3z",
    ),
    (
        "Sun",
        "M12 8a4 4 0 1 0 0 8 4 4 0 1 0 0-8zM12 2v2M12 20v2M2 12h2M20 12h2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4",
    ),
    ("Moon", "M20 14.5A8 8 0 0 1 9.5 4 8 8 0 1 0 20 14.5z"),
    ("Door", "M6 21V3h12v18M3 21h18M14 12h.01"),
    ("Lock", "M6 11h12v10H6zM8 11V7a4 4 0 0 1 8 0v4"),
    (
        "Temperature",
        "M14 14.8V4a2 2 0 0 0-4 0v10.8a4 4 0 1 0 4 0z",
    ),
    ("Water", "M12 3s6 6.5 6 11a6 6 0 0 1-12 0c0-4.5 6-11 6-11z"),
    ("Screen", "M3 6h18v12H3zM8 21h8"),
    ("Camera", "M3 7h12v10H3zM15 10l6-3v10l-6-3"),
    ("Bed", "M3 18V7M3 12h18v6M21 18v-6M7 12V9h5v3"),
    ("Stairs", "M3 20h5v-5h5v-5h5V5h3"),
    (
        "Plant",
        "M12 21V11M12 11c0-5 4-8 9-8 0 5-4 8-9 8zM12 14c0-3-3-5-7-5 0 3 3 5 7 5z",
    ),
    ("Garage", "M3 21V9l9-6 9 6v12M7 21v-6h10v6M7 18h10"),
    ("Energy", "M13 2L4 14h7l-1 8 9-12h-7z"),
];

/// The dashboard's name and glyph, changed by hand. `done` is told whether anything changed.
#[component]
fn NameEditor(
    id: irori_types::DashboardId,
    name: String,
    icon: String,
    done: Callback<bool>,
) -> impl IntoView {
    let typed = RwSignal::new(name.clone());
    let chosen = RwSignal::new(icon.clone());
    let trouble = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    // The glyph it has now comes first, when it is none of these.
    let mut glyphs: Vec<(String, String)> = Vec::new();
    if !icon.is_empty() && !GLYPHS.iter().any(|(_, path)| *path == icon) {
        glyphs.push(("Current".to_owned(), icon.clone()));
    }
    glyphs.extend(
        GLYPHS
            .iter()
            .map(|(label, path)| ((*label).to_owned(), (*path).to_owned())),
    );
    let save = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let new_name = typed.get_untracked().trim().to_owned();
        let new_icon = chosen.get_untracked();
        if new_name.is_empty() {
            trouble.set(Some("The dashboard needs a name.".to_owned()));
            return;
        }
        if new_name == name && new_icon == icon {
            done.run(false);
            return;
        }
        busy.set(true);
        let id = id.clone();
        spawn_local(async move {
            let result = api::rename_dashboard(&id, &new_name, &new_icon).await;
            busy.set(false);
            match result {
                Ok(()) => done.run(true),
                Err(why) => trouble.set(Some(why)),
            }
        });
    };
    view! {
        <form class="name-editor" on:submit=save>
            <label>
                <span>"Name"</span>
                <input
                    type="text"
                    maxlength=irori_types::dashboard::NAME_MAX.to_string()
                    prop:value=move || typed.get()
                    on:input=move |event| typed.set(event_target_value(&event))
                />
            </label>
            <fieldset>
                <legend>"Glyph"</legend>
                <div class="glyph-choices">
                    {glyphs.into_iter().map(|(label, path)| {
                        let picked = path.clone();
                        let shown = path.clone();
                        view! {
                            <button
                                type="button"
                                class="glyph-choice"
                                class:on=move || chosen.with(|chosen| *chosen == path)
                                title=label.clone()
                                aria-label=label
                                on:click=move |_| chosen.set(picked.clone())
                            >
                                <BoardGlyph icon=shown />
                            </button>
                        }
                    }).collect_view()}
                </div>
            </fieldset>
            {move || trouble.get().map(|why| view! { <p class="banner" role="alert">{why}</p> })}
            <div class="name-editor-actions">
                <button type="submit" class="add" disabled=move || busy.get()>"Save"</button>
                <button type="button" class="quiet-button" on:click=move |_| done.run(false)>
                    "Cancel"
                </button>
            </div>
        </form>
    }
}

/// A dashboard's page as one HTML file: each style sheet and script of its own that
/// `index.html` loads is written into it. What it loads from Irori, like `irori.js`, stays a
/// link, so the copy still needs Irori to run.
fn one_file(files: &std::collections::BTreeMap<String, String>) -> String {
    let Some(html) = files.get(irori_types::dashboard::ENTRY) else {
        return String::new();
    };
    let own = |path: &str| files.get(path.trim_start_matches("./"));
    let mut out = String::with_capacity(html.len());
    let mut rest = html.as_str();
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[..=end];
        let lower = tag.to_ascii_lowercase();
        let attr = |name: &str| {
            let at = lower.find(&format!("{name}=\""))? + name.len() + 2;
            let len = tag[at..].find('"')?;
            Some(tag[at..at + len].to_owned())
        };
        if lower.starts_with("<link")
            && lower.contains("stylesheet")
            && let Some(css) = attr("href").as_deref().and_then(own)
        {
            // Written in, a closing tag in the text would end it early.
            let css = escape_closing(css, "</style");
            out.push_str(&format!("<style>\n{css}\n</style>"));
            rest = &rest[end + 1..];
            continue;
        }
        if lower.starts_with("<script")
            && let Some(js) = attr("src").as_deref().and_then(own)
            && let Some(close) = rest.to_ascii_lowercase().find("</script>")
        {
            let module = if lower.contains("module") {
                " type=\"module\""
            } else {
                ""
            };
            let js = escape_closing(js, "</script");
            out.push_str(&format!("<script{module}>\n{js}\n</script>"));
            rest = &rest[close + "</script>".len()..];
            continue;
        }
        out.push_str(tag);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// `text` with each `closing` (`</script`, any case) written `<\/script`, which means the same
/// in a script or a style sheet and does not end the element it is written into.
fn escape_closing(text: &str, closing: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(at) = lower[from..].find(closing) {
        let at = from + at;
        out.push_str(&text[from..at]);
        out.push_str("<\\/");
        out.push_str(&text[at + 2..at + closing.len()]);
        from = at + closing.len();
    }
    out.push_str(&text[from..]);
    out
}

/// The files of a dashboard as the model is writing it: `[[path, text, open]]`.
fn files_of(building: &serde_json::Value) -> Vec<(String, String)> {
    building["files"]
        .as_array()
        .map(|files| {
            files
                .iter()
                .filter_map(|file| {
                    Some((file[0].as_str()?.to_owned(), file[1].as_str()?.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The page as it would look so far, from the files the model has written: its HTML, with its
/// style sheets in front, and nothing it would fetch. No script runs in it, and nothing from
/// anywhere: its own policy says so, on top of the frame's sandbox.
fn preview_document(files: &[(String, String)], dark: bool) -> String {
    let html = files
        .iter()
        .find(|(path, _)| path == irori_types::dashboard::ENTRY)
        .map(|(_, text)| text.as_str())
        .unwrap_or_default();
    // Its own doctype is dropped: after the policy it would come too late, and the page would
    // be drawn in quirks mode.
    let body = without_doctype(html);
    let styles: String = files
        .iter()
        .filter(|(path, _)| path.ends_with(".css"))
        .map(|(_, text)| text.replace("</style", "<\\/style"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut tokens = shell_tokens();
    for (name, value) in themed(dark) {
        tokens.insert(name.to_owned(), value.to_owned());
    }
    let tokens: String = tokens
        .iter()
        .filter(|(name, value)| {
            name.starts_with("--") && !value.contains(['<', '>', '{', '}', ';'])
        })
        .map(|(name, value)| format!("{name}: {value};"))
        .collect();
    let theme = if dark { "dark" } else { "light" };
    format!(
        "<!doctype html><html data-theme=\"{theme}\" data-motion=\"on\"><meta \
         http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src \
         'unsafe-inline'; img-src data:; font-src data:\"><style>:root {{ color-scheme: \
         {theme}; {tokens} }}</style><style>{styles}</style>{body}"
    )
}

/// A page without its `<!doctype …>`, when it starts with one.
fn without_doctype(html: &str) -> &str {
    let trimmed = html.trim_start();
    // Compared as bytes: a page that starts with other letters than English ones has no
    // character boundary at 9 to cut a string at.
    if trimmed
        .as_bytes()
        .get(..9)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"<!doctype"))
    {
        trimmed.find('>').map_or("", |end| &trimmed[end + 1..])
    } else {
        trimmed
    }
}

/// The dashboard taking shape as the model writes it, in one frame changed in place: what is
/// already drawn stays, what changed changes, and what is new fades in, so the page unrolls
/// rather than being drawn again at each step. The frame runs no script, as its sandbox allows
/// none; being of this page's origin only lets the shell reach in and change it.
#[component]
fn BuildPreview(files: Vec<(String, String)>) -> impl IntoView {
    let chats = StoredValue::new(expect_context::<crate::assistant::Chats>());
    let params = use_params_map();
    let scope =
        Memo::new(move |_| format!("dashboard:{}", params.read().get("id").unwrap_or_default()));
    let dark = media("(prefers-color-scheme: dark)");
    let first = preview_document(&files, dark);
    let frame = NodeRef::<leptos::html::Iframe>::new();
    // What is on show, and the newest written, which waits while the frame first loads.
    let shown = StoredValue::new(first.clone());
    let newest = StoredValue::new(first.clone());
    let loaded = StoredValue::new(false);
    let draw = move || {
        let document = newest.get_value();
        if !loaded.get_value() || shown.with_value(|shown| *shown == document) {
            return;
        }
        let Some(target) = frame
            .get_untracked()
            .and_then(|frame| frame.content_document())
        else {
            return;
        };
        if morph(&target, &document).is_some() {
            shown.set_value(document);
        }
    };
    Effect::new(move |_| {
        let files = chats.with_value(|chats| {
            chats
                .board_chat(&scope.get())
                .building
                .with(|building| building.as_ref().map(files_of))
        });
        let Some(files) = files else {
            return;
        };
        newest.set_value(preview_document(&files, dark));
        draw();
    });
    view! {
        <div class="dashboard-preview" aria-label="The dashboard as it is being written">
            <iframe
                class="app-frame dashboard-frame"
                sandbox="allow-same-origin"
                srcdoc=first
                node_ref=frame
                on:load=move |_| {
                    loaded.set_value(true);
                    draw();
                }
                title="Preview"
            ></iframe>
            <span class="dashboard-preview-badge">"Writing…"</span>
        </div>
    }
}

/// Changes the document in a preview frame into `html`, keeping every node that is the same.
fn morph(target: &web_sys::Document, html: &str) -> Option<()> {
    let parsed = web_sys::DomParser::new()
        .ok()?
        .parse_from_string(html, web_sys::SupportedType::TextHtml)
        .ok()?;
    if let (Some(old), Some(new)) = (target.document_element(), parsed.document_element()) {
        same_attributes(&old, &new);
    }
    let motion = document()
        .document_element()
        .is_none_or(|root| root.get_attribute("data-motion").as_deref() != Some("off"));
    morph_children(
        target.head()?.as_ref(),
        parsed.head()?.as_ref(),
        target,
        false,
    )?;
    morph_children(
        target.body()?.as_ref(),
        parsed.body()?.as_ref(),
        target,
        motion,
    )
}

/// Makes `old`'s children `new`'s: equal ones are left, elements of the same kind are changed in
/// place, and what is added fades in when `motion`.
fn morph_children(
    old: &web_sys::Node,
    new: &web_sys::Node,
    target: &web_sys::Document,
    motion: bool,
) -> Option<()> {
    let news = new.child_nodes();
    for i in 0..news.length() {
        let wanted = news.item(i)?;
        match old.child_nodes().item(i) {
            None => {
                let added = target.import_node_with_deep(&wanted, true).ok()?;
                old.append_child(&added).ok()?;
                if motion {
                    arrive(&added);
                }
            }
            Some(there) if there.is_equal_node(Some(&wanted)) => {}
            Some(there)
                if there.node_type() == web_sys::Node::TEXT_NODE
                    && wanted.node_type() == web_sys::Node::TEXT_NODE =>
            {
                there.set_node_value(wanted.node_value().as_deref());
            }
            Some(there) => match (element_of(&there), element_of(&wanted)) {
                (Some(was), Some(now)) if was.tag_name() == now.tag_name() => {
                    same_attributes(was, now);
                    morph_children(&there, &wanted, target, motion)?;
                }
                _ => {
                    let added = target.import_node_with_deep(&wanted, true).ok()?;
                    old.replace_child(&added, &there).ok()?;
                    if motion {
                        arrive(&added);
                    }
                }
            },
        }
    }
    while old.child_nodes().length() > news.length() {
        let last = old.last_child()?;
        old.remove_child(&last).ok()?;
    }
    Some(())
}

/// The node as an element, when it is one. Asked by its node type, not by `instanceof`: the
/// preview's nodes belong to its frame, whose `Element` is another object than this page's, so
/// `dyn_ref` would never see an element there, and the whole page would be drawn again.
fn element_of(node: &web_sys::Node) -> Option<&web_sys::Element> {
    use web_sys::wasm_bindgen::JsCast;
    (node.node_type() == web_sys::Node::ELEMENT_NODE).then(|| node.unchecked_ref())
}

/// Gives `was` the attributes `now` has, and only those.
fn same_attributes(was: &web_sys::Element, now: &web_sys::Element) {
    let names = |element: &web_sys::Element| -> Vec<String> {
        element
            .get_attribute_names()
            .iter()
            .filter_map(|name| name.as_string())
            .collect()
    };
    for name in names(was) {
        if !now.has_attribute(&name) {
            let _ = was.remove_attribute(&name);
        }
    }
    for name in names(now) {
        let value = now.get_attribute(&name).unwrap_or_default();
        if was.get_attribute(&name).as_deref() != Some(value.as_str()) {
            let _ = was.set_attribute(&name, &value);
        }
    }
}

/// Fades an element just written into the preview in. Only its opacity changes: moving it
/// as well made the page bob as each piece arrived.
fn arrive(node: &web_sys::Node) {
    use web_sys::js_sys::{Array, Object, Reflect};
    use web_sys::wasm_bindgen::{JsCast, JsValue};
    let Some(element) = element_of(node) else {
        return;
    };
    let frame = |opacity: f64| {
        let frame = Object::new();
        let _ = Reflect::set(&frame, &"opacity".into(), &JsValue::from_f64(opacity));
        frame
    };
    let frames = Array::of2(&frame(0.0), &frame(1.0));
    // `Element.animate`, called by name: it needs no more of web-sys than this.
    if let Ok(animate) = Reflect::get(element, &"animate".into())
        && let Some(animate) = animate.dyn_ref::<web_sys::js_sys::Function>()
    {
        let _ = animate.call2(element, &frames, &JsValue::from_f64(300.0));
    }
}

thread_local! {
    /// Which Dashboards page laid the desk last. Going from one to the next, the new page may
    /// lay it before the old one is cleaned up; the old one must then leave it be.
    static LAID: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// While a Dashboards page is open, a draft the assistant writes is listed, and opens on this
/// screen when it is of the dashboard `shown` here.
fn lay_desk(shown: Option<Memo<String>>) {
    let desk = expect_context::<crate::assistant::Chats>().dashboard_desk();
    let list = expect_context::<BoardList>();
    let navigate = use_navigate();
    let mine = LAID.with(|laid| {
        laid.set(laid.get().wrapping_add(1));
        laid.get()
    });
    desk.lay(Some(Callback::new(move |draft: serde_json::Value| {
        let (Some(id), Some(n)) = (draft["id"].as_str(), draft["n"].as_u64()) else {
            return;
        };
        list.refresh();
        // A draft of another dashboard than the one on show waits for its own page: the person
        // went elsewhere, and is not pulled back.
        if shown.is_some_and(|shown| shown.get_untracked() == id) {
            navigate(&format!("/d/{id}?draft={n}"), Default::default());
        }
    })));
    on_cleanup(move || {
        if LAID.with(std::cell::Cell::get) == mine {
            desk.lay(None);
        }
    });
}

/// A draft, as the frame shows it: under the saved dashboard's people, since only an owner sees
/// a draft, and at the draft's address.
fn drafted(
    id: &irori_types::DashboardId,
    draft: &api::DashboardDraft,
    saved: Option<DashboardEntry>,
) -> DashboardEntry {
    let description = &draft.dashboard;
    DashboardEntry {
        id: id.clone(),
        name: description.name.clone(),
        description: description.description.clone(),
        icon: description.icon.clone(),
        theme: description.theme,
        bridge: description.bridge,
        entities: description.entities.clone(),
        control: description.control.clone(),
        // A draft of a saved dashboard is still that dashboard, with its versions and Details.
        version: saved.as_ref().map_or(0, |saved| saved.version),
        saved: saved.is_some(),
        people: saved.map(|saved| saved.people).unwrap_or_default(),
        extension: None,
        settings: None,
        // Each draft is a new address, so the frame loads it again.
        src: format!("{}?draft={}", draft.src, draft.n),
        draft: Some(draft.n),
    }
}

/// The page of one dashboard, and the end of the bridge that answers it.
#[component]
fn Board(
    entry: DashboardEntry,
    theme: Option<Theme>,
    /// What the page's ask button does, for somebody who may change the dashboard: open the
    /// assistant about it. Without it the page is told it can't ask, and hides the button.
    on_ask: Option<Callback<()>>,
    /// Told whether the page has a button of its own to ask for changes.
    #[prop(optional)]
    own_button: Option<RwSignal<bool>>,
) -> impl IntoView {
    let live = expect_context::<Live>();
    let motion = expect_context::<Motion>();
    let board = StoredValue::new(entry.as_dashboard());
    let chosen = theme.unwrap_or(entry.theme);
    let frame = NodeRef::<leptos::html::Iframe>::new();
    let greeted = RwSignal::new(false);
    // What the page was last told of each entity it may read, so it hears only what changed.
    let told = StoredValue::new(BTreeMap::<EntityId, EntityState>::new());
    // Whether the device prefers dark, kept up to date.
    let prefers_dark = RwSignal::new(media("(prefers-color-scheme: dark)"));
    if let Ok(Some(list)) = window().match_media("(prefers-color-scheme: dark)") {
        // One dashboard is shown at a time: the newest one's handler takes the place of the
        // last, which is let go rather than kept for good.
        let changed = Closure::<dyn Fn()>::new(move || {
            let _ = prefers_dark.try_set(media("(prefers-color-scheme: dark)"));
        });
        list.set_onchange(Some(changed.as_ref().unchecked_ref()));
        DARK_LISTENER.with_borrow_mut(|listener| {
            if let Some((before, _)) = listener.replace((list, changed)) {
                before.set_onchange(None);
            }
        });
    }

    let post = move |reply: &Reply| {
        // An answer can come back after the dashboard has gone: there is nobody left to tell.
        let Some(target) = frame
            .try_get_untracked()
            .flatten()
            .and_then(|frame| frame.content_window())
        else {
            return;
        };
        if let Ok(text) = serde_json::to_string(reply) {
            let _ = target.post_message(&text.into(), "*");
        }
    };
    let theme_now = move || {
        let dark = chosen.dark(prefers_dark.get_untracked());
        let mut tokens = shell_tokens();
        for (name, value) in themed(dark) {
            tokens.insert(name.to_owned(), value.to_owned());
        }
        serde_json::json!({
            "dark": dark,
            "reduced_motion": !motion.0.get_untracked() || media("(prefers-reduced-motion: reduce)"),
            "tokens": tokens,
        })
    };
    let dark_now = move || chosen.dark(prefers_dark.get());

    Effect::new(move |_| {
        motion.0.track();
        prefers_dark.track();
        if greeted.get_untracked() {
            post(&Reply::event("theme", theme_now()));
        }
    });

    // States: each one the page may read that changed since it was last told.
    Effect::new(move |_| {
        live.home.track();
        if !greeted.get_untracked() {
            return;
        }
        let changes: Vec<EntityState> = live.home.with_untracked(|home| {
            home.states
                .iter()
                .filter(|state| board.with_value(|b| b.may_read(state.entity_id.as_str())))
                .filter(|state| told.with_value(|told| told.get(&state.entity_id) != Some(*state)))
                .cloned()
                .collect()
        });
        for state in changes {
            told.update_value(|told| {
                told.insert(state.entity_id.clone(), state.clone());
            });
            post(&Reply::event(
                "state",
                serde_json::json!({ "entity_id": state.entity_id, "state": state }),
            ));
        }
    });
    // Entities, devices and areas: the page reads them again only when they change.
    let registry = Memo::new(move |_| {
        live.home.with(|home| {
            let (entities, devices, areas) = reachable(&board.get_value(), home);
            serde_json::to_string(&(entities, devices, areas)).unwrap_or_default()
        })
    });
    Effect::new(move |before: Option<String>| {
        let now = registry.get();
        if before.is_some_and(|before| before != now) && greeted.get_untracked() {
            post(&Reply::event("changed", serde_json::Value::Null));
        }
        now
    });

    let id = entry.id.clone();
    let name = entry.name.clone();
    let settings = entry.settings.clone();
    // Whether the person looking can change those: the page says so where a sensor is missing.
    let Session(session) = expect_context::<Session>();
    let may_set =
        settings.is_some() && session.with_untracked(|s| s.as_ref().is_some_and(|s| s.owner));
    let listening = window_event_listener(ev::message, move |message: web_sys::MessageEvent| {
        let ours = match (message.source(), frame.get_untracked()) {
            (Some(source), Some(frame)) => frame.content_window().is_some_and(|window| {
                let window: &web_sys::js_sys::Object = window.unchecked_ref();
                web_sys::js_sys::Object::is(&source, window)
            }),
            _ => false,
        };
        if !ours {
            return;
        }
        let Some(text) = message.data().as_string() else {
            return;
        };
        let Ok(request) = serde_json::from_str::<Request>(&text) else {
            return;
        };
        if request.irori != VERSION {
            return;
        }
        let entity = request.args["entity_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let entities: Vec<String> = request.args["entity_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|id| id.as_str().unwrap_or_default().to_owned())
            .collect();
        let refusal = match needs(&request.op) {
            Needs::Unknown => Some(format!("bridge 1 has no `{}`", request.op)),
            Needs::Read if !board.with_value(|b| b.may_read(&entity)) => Some(format!(
                "this dashboard may not read `{entity}`: add it to `entities` in dashboard.toml"
            )),
            Needs::ReadEach => entities
                .iter()
                .find(|entity| !board.with_value(|b| b.may_read(entity)))
                .map(|entity| {
                    format!(
                        "this dashboard may not read `{entity}`: add it to `entities` in \
                         dashboard.toml"
                    )
                }),
            Needs::Control if !board.with_value(|b| b.may_control(&entity)) => Some(format!(
                "this dashboard may not control `{entity}`: add it to `control` in dashboard.toml"
            )),
            _ => None,
        };
        if let Some(why) = refusal {
            post(&Reply::answer(request.id, Err(why)));
            return;
        }
        let entity_id = entity.parse::<EntityId>();
        match request.op.as_str() {
            "hello" => {
                greeted.set(true);
                if let Some(own) = own_button {
                    own.set(request.args["button"].as_bool().unwrap_or(false));
                }
                // Everything it may read is known to it from `home`; later changes are news.
                told.set_value(live.home.with_untracked(|home| {
                    home.states
                        .iter()
                        .filter(|state| board.with_value(|b| b.may_read(state.entity_id.as_str())))
                        .map(|state| (state.entity_id.clone(), state.clone()))
                        .collect()
                }));
                let can = board.with_value(|b| {
                    serde_json::json!({
                        "entities": b.entities,
                        "control": b.control,
                        "ask": on_ask.is_some(),
                        "settings": may_set,
                    })
                });
                post(&Reply::answer(
                    request.id,
                    Ok(serde_json::json!({
                        "bridge": irori_types::dashboard::BRIDGE,
                        "dashboard": { "id": id, "name": name },
                        "theme": theme_now(),
                        "can": can,
                    })),
                ));
            }
            "home" => {
                let value = live.home.with_untracked(|home| {
                    let board = board.get_value();
                    let (entities, devices, areas) = reachable(&board, home);
                    let states: Vec<&EntityState> = home
                        .states
                        .iter()
                        .filter(|state| board.may_read(state.entity_id.as_str()))
                        .collect();
                    serde_json::json!({
                        "entities": entities,
                        "devices": devices,
                        "areas": areas,
                        "states": states,
                    })
                });
                post(&Reply::answer(request.id, Ok(value)));
            }
            "command" => {
                let command = request.args["command"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let data = request
                    .args
                    .get("data")
                    .filter(|data| !data.is_null())
                    .cloned();
                spawn_local(async move {
                    let result = match entity_id {
                        Ok(entity) if !command.is_empty() => api::act(&entity, &command, data)
                            .await
                            .map(|_| serde_json::Value::Null),
                        Ok(_) => Err("name the command: `turn_on`, `toggle`, …".to_owned()),
                        Err(why) => Err(why.to_string()),
                    };
                    post(&Reply::answer(request.id, result));
                });
            }
            "history" => spawn_local(async move {
                let result = match entity_id {
                    Ok(entity) => api::entity_history(&entity).await.and_then(|history| {
                        serde_json::to_value(history.states).map_err(|e| e.to_string())
                    }),
                    Err(why) => Err(why.to_string()),
                };
                post(&Reply::answer(request.id, result));
            }),
            "summary" => {
                let since = request.args["since"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                spawn_local(async move {
                    let result =
                        match entity_id {
                            Ok(_) if since.is_empty() => {
                                Err("give `since`, a time in RFC 3339".to_owned())
                            }
                            Ok(entity) => api::entity_summary(&entity, &since).await.and_then(
                                |(points, _)| {
                                    serde_json::to_value(points).map_err(|e| e.to_string())
                                },
                            ),
                            Err(why) => Err(why.to_string()),
                        };
                    post(&Reply::answer(request.id, result));
                });
            }
            "totals" => {
                let text = |key: &str| request.args[key].as_str().unwrap_or_default().to_owned();
                let (since, until, per) = (text("since"), text("until"), text("per"));
                spawn_local(async move {
                    let ids: Result<Vec<EntityId>, _> =
                        entities.iter().map(|id| id.parse::<EntityId>()).collect();
                    let result = match ids {
                        Ok(ids) => api::history_totals(&ids, &since, &until, &per).await,
                        Err(why) => Err(why.to_string()),
                    };
                    post(&Reply::answer(request.id, result));
                });
            }
            "settings" => {
                let result = settings
                    .clone()
                    .map(serde_json::Value::Object)
                    .ok_or_else(|| {
                        "only a dashboard that comes with an extension has settings".to_owned()
                    });
                post(&Reply::answer(request.id, result));
            }
            "picture" => spawn_local(async move {
                let result = match entity_id {
                    Ok(entity) => api::picture_data_url(&entity)
                        .await
                        .map(serde_json::Value::String),
                    Err(why) => Err(why.to_string()),
                };
                post(&Reply::answer(request.id, result));
            }),
            // The page put up or took down its own ask button after its greeting.
            "button" => {
                if let Some(own) = own_button {
                    own.set(request.args["button"].as_bool().unwrap_or(false));
                }
                post(&Reply::answer(request.id, Ok(serde_json::Value::Null)));
            }
            "ask" => {
                let result = match on_ask {
                    Some(ask) => {
                        ask.run(());
                        Ok(serde_json::Value::Null)
                    }
                    None => Err("only somebody who may change this dashboard can ask".to_owned()),
                };
                post(&Reply::answer(request.id, result));
            }
            "log" => leptos::logging::error!("dashboard {id}: {}", request.args),
            _ => {}
        }
    });
    on_cleanup(move || listening.remove());

    view! {
        <iframe
            class="app-frame dashboard-frame"
            style:background=move || if dark_now() { "#1c1714" } else { "#faf7f4" }
            node_ref=frame
            title=entry.name.clone()
            src=entry.src.clone()
            sandbox="allow-scripts"
        ></iframe>
    }
}

/// The entities a dashboard may read in `home`, the devices they belong to, and the areas those
/// are in.
fn reachable<'a>(
    board: &Dashboard,
    home: &'a api::Home,
) -> (
    Vec<&'a irori_types::Entity>,
    Vec<&'a irori_types::Device>,
    Vec<&'a irori_types::Area>,
) {
    let entities: Vec<&irori_types::Entity> = home
        .entities
        .iter()
        .filter(|entity| board.may_read(entity.id.as_str()))
        .collect();
    let device_ids: BTreeSet<&irori_types::DeviceId> = entities
        .iter()
        .filter_map(|entity| entity.device_id.as_ref())
        .collect();
    let devices: Vec<&irori_types::Device> = home
        .devices
        .iter()
        .filter(|device| device_ids.contains(&device.id))
        .collect();
    let area_ids: BTreeSet<&irori_types::AreaId> = entities
        .iter()
        .filter_map(|entity| entity.area_id.as_ref())
        .chain(devices.iter().filter_map(|device| device.area_id.as_ref()))
        .collect();
    let areas = home
        .areas
        .iter()
        .filter(|area| area_ids.contains(&area.id))
        .collect();
    (entities, devices, areas)
}

fn media(query: &str) -> bool {
    window()
        .match_media(query)
        .ok()
        .flatten()
        .is_some_and(|list| list.matches())
}

/// The shell's tokens as they compute now. The themed ones are replaced with the dashboard's.
fn shell_tokens() -> BTreeMap<String, String> {
    let Some(root) = document().document_element() else {
        return BTreeMap::new();
    };
    let Ok(Some(style)) = window().get_computed_style(&root) else {
        return BTreeMap::new();
    };
    TOKENS
        .iter()
        .filter_map(|name| {
            let value = style.get_property_value(name).ok()?;
            let value = value.trim();
            (!value.is_empty()).then(|| ((*name).to_owned(), value.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_copied_page_has_its_own_styles_and_scripts_written_in() {
        let files = std::collections::BTreeMap::from([
            (
                "index.html".to_owned(),
                "<head><link rel=\"stylesheet\" href=\"style.css\"><link rel=\"stylesheet\" \
                 href=\"/irori/v1/x.css\"></head><body><p>Hi</p>\
                 <script type=\"module\" src=\"./app.js\"></script></body>"
                    .to_owned(),
            ),
            ("style.css".to_owned(), "p { color: red }".to_owned()),
            (
                "app.js".to_owned(),
                "import { irori } from \"/irori/v1/irori.js\";".to_owned(),
            ),
        ]);
        let page = one_file(&files);
        assert!(
            page.contains("<style>\np { color: red }\n</style>"),
            "{page}"
        );
        assert!(page.contains("href=\"/irori/v1/x.css\""), "{page}");
        assert!(
            page.contains(
                "<script type=\"module\">\nimport { irori } from \"/irori/v1/irori.js\";\n</script>"
            ),
            "{page}"
        );
        assert!(!page.contains("src=\"./app.js\""), "{page}");
        assert!(page.contains("<p>Hi</p>"), "{page}");
    }

    #[test]
    fn a_closing_tag_in_a_copied_script_does_not_end_it() {
        let files = std::collections::BTreeMap::from([
            (
                "index.html".to_owned(),
                "<link rel=\"stylesheet\" href=\"s.css\"><script src=\"a.js\"></script>".to_owned(),
            ),
            ("s.css".to_owned(), "/* </STYLE> */".to_owned()),
            (
                "a.js".to_owned(),
                "x.innerHTML = `<script></script>`;".to_owned(),
            ),
        ]);
        let page = one_file(&files);
        assert!(page.contains("`<script><\\/script>`"), "{page}");
        assert!(page.contains("/* <\\/STYLE> */"), "{page}");
        assert_eq!(page.matches("</script>").count(), 1, "{page}");
    }

    use super::*;

    #[test]
    fn a_page_in_other_letters_loses_its_doctype_without_failing() {
        assert_eq!(without_doctype("ééééé<p>Hi</p>"), "ééééé<p>Hi</p>");
        assert_eq!(without_doctype("日本語のページ"), "日本語のページ");
        assert_eq!(without_doctype("  <!DOCTYPE html><p>Hi</p>"), "<p>Hi</p>");
        assert_eq!(without_doctype("<p>"), "<p>");
    }

    fn patterns(list: &[&str]) -> Vec<String> {
        list.iter().map(|p| (*p).to_owned()).collect()
    }

    #[test]
    fn what_a_dashboard_reaches_is_said_in_words() {
        assert_eq!(
            reach_words(
                &patterns(&["sensor.*", "binary_sensor.*", "camera.*", "climate.*"]),
                &patterns(&["light.*", "switch.*"])
            ),
            "Shows sensors, cameras and thermostats. Controls lights and switches."
        );
        assert_eq!(
            reach_words(&patterns(&["*"]), &[]),
            "Shows everything. Controls nothing."
        );
        assert_eq!(
            reach_words(
                &[],
                &patterns(&["light.living_room_*", "light.*", "media_player.tv"])
            ),
            "Shows and controls lights and some media players."
        );
        assert_eq!(reach_words(&[], &[]), "Shows nothing yet.");
    }
}
