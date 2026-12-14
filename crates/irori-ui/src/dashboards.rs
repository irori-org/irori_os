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

/// `/dashboards`: the dashboards this person may open.
#[component]
pub fn Dashboards() -> impl IntoView {
    let Session(session) = expect_context::<Session>();
    let owner = move || session.with(|s| s.as_ref().is_none_or(|s| s.owner));
    let boards = RwSignal::new(None::<Result<Vec<DashboardEntry>, String>>);
    let load = move || {
        spawn_local(async move {
            boards.set(Some(api::fetch_dashboards().await));
        })
    };
    load();
    lay_desk();
    view! {
        <section class="card">
            <div class="dashboard-head">
                <h1>"Dashboards"</h1>
                {move || owner().then(|| view! {
                    <crate::assistant::Ask scope="new-dashboard".to_owned() title="New dashboard".to_owned() />
                })}
            </div>
            <p class="muted">
                "A dashboard is a web page that shows and controls part of the home. It can be "
                "laid out in any way. It reaches only the entities its "
                <code>"dashboard.toml"</code>
                " lists, and only in the rooms of the person who opens it."
            </p>
            {move || match boards.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(why)) => view! { <p class="why" role="alert">{why}</p> }.into_any(),
                Some(Ok(list)) if list.is_empty() => view! {
                    <p class="muted">
                        {if owner() {
                            "There are no dashboards yet."
                        } else {
                            "No dashboard has been shared with you yet. The owner of the home \
                             shares one by adding you to its people."
                        }}
                    </p>
                }
                .into_any(),
                Some(Ok(list)) => view! {
                    <ul class="dashboard-list">
                        {list
                            .into_iter()
                            .map(|entry| view! { <Row entry=entry owner=owner() reload=load /> })
                            .collect_view()}
                    </ul>
                }
                .into_any(),
            }}
        </section>
        {move || owner().then(|| view! { <HowTo /> })}
    }
}

/// One dashboard in the list.
#[component]
fn Row(entry: DashboardEntry, owner: bool, reload: impl Fn() + Copy + Send + Sync + 'static) -> impl IntoView {
    let showing_versions = RwSignal::new(false);
    let trouble = RwSignal::new(None::<String>);
    let id = entry.id.clone();
    let open = format!("/d/{id}");
    let kiosk = format!("/d/{id}?kiosk");
    let shared = match entry.people.len() {
        0 => "Owner only".to_owned(),
        1 => "Shared with 1 person".to_owned(),
        n => format!("Shared with {n} people"),
    };
    let reaches = format!(
        "Reads {}; controls {}",
        list_or_none(&entry.entities),
        list_or_none(&entry.control)
    );
    let remove = {
        let id = id.clone();
        let name = entry.name.clone();
        move |_| {
            let confirmed = window()
                .confirm_with_message(&format!(
                    "Delete the dashboard \"{name}\" and all of its versions? This cannot be undone."
                ))
                .unwrap_or(false);
            if !confirmed {
                return;
            }
            let id = id.clone();
            spawn_local(async move {
                match api::delete_dashboard(&id).await {
                    Ok(()) => reload(),
                    Err(why) => trouble.set(Some(why)),
                }
            });
        }
    };
    view! {
        <li class="dashboard-row">
            <div class="dashboard-head">
                <A href=open.clone() attr:class="dashboard-name">{entry.name.clone()}</A>
                <span class="muted small">
                    {format!("{} · version {}", entry.id, entry.version)}
                </span>
            </div>
            {owner.then(|| view! {
                <p class="muted small">{format!("{shared}. {reaches}.")}</p>
            })}
            <div class="dashboard-actions">
                <A href=open attr:class="quiet-button">"Open"</A>
                <a class="quiet-button" href=kiosk>"Full screen"</a>
                {owner.then(|| view! {
                    <button type="button" class="quiet-button"
                        on:click=move |_| showing_versions.update(|showing| *showing = !*showing)>
                        "Versions"
                    </button>
                    <button type="button" class="quiet-button" on:click=remove.clone()>"Delete"</button>
                })}
            </div>
            {move || trouble.get().map(|why| view! { <p class="why" role="alert">{why}</p> })}
            {
                let id = id.clone();
                move || showing_versions.get().then(|| view! { <Versions id=id.clone() reload /> })
            }
        </li>
    }
}

fn list_or_none(patterns: &[String]) -> String {
    if patterns.is_empty() {
        "nothing".to_owned()
    } else {
        patterns.join(", ")
    }
}

/// A dashboard's kept versions, newest first, each of which can be restored.
#[component]
fn Versions(id: irori_types::DashboardId, reload: impl Fn() + Copy + Send + Sync + 'static) -> impl IntoView {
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

/// How a dashboard is made, for the owner.
#[component]
fn HowTo() -> impl IntoView {
    view! {
        <section class="card">
            <h2>"Making a dashboard"</h2>
            <p>
                "Ask an AI model to write one. Give it the guide at "
                <a href="/irori/v1/guide.md" target="_blank" rel="noopener">"/irori/v1/guide.md"</a>
                " and describe the screen and what it should show and control. It writes a folder "
                "with a "
                <code>"dashboard.toml"</code>
                " and the page."
            </p>
            <p>"Then, on the machine Irori runs on:"</p>
            <pre><code>"irori login\nirori dashboards push ./my_dashboard"</code></pre>
            <p class="muted small">
                "Each push is kept as a version. Push again to change it, or restore an older "
                "version here."
            </p>
        </section>
    }
}

/// `/d/<id>`: one dashboard. `?kiosk` shows it with nothing around it; `?theme=dark` or
/// `?theme=light` overrides its theme on this screen.
#[component]
pub fn DashboardPage() -> impl IntoView {
    let params = use_params_map();
    let query = use_query_map();
    let id = Memo::new(move |_| params.read().get("id").unwrap_or_default());
    let kiosk = Memo::new(move |_| query.read().get("kiosk").is_some());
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
    });
    on_cleanup(|| {
        if let Some(root) = document().document_element() {
            let _ = root.class_list().remove_1("kiosk");
        }
    });
    let Session(session) = expect_context::<Session>();
    let owner = Memo::new(move |_| session.with(|s| s.as_ref().is_none_or(|s| s.owner)));
    // `?draft=<n>`: the assistant's draft, shown in place of the saved dashboard until it is
    // saved or discarded.
    let drafting = Memo::new(move |_| query.read().get("draft").is_some());
    lay_desk();
    let entry = RwSignal::new(None::<Result<Option<DashboardEntry>, String>>);
    let draft = RwSignal::new(None::<api::DashboardDraft>);
    let reload = RwSignal::new(0u32);
    Effect::new(move |_| {
        let id = id.get();
        let drafting = drafting.get();
        // The draft's number is in the address, so a new draft loads again.
        query.track();
        reload.track();
        spawn_local(async move {
            let saved = api::fetch_dashboards()
                .await
                .map(|list| list.into_iter().find(|entry| entry.id.as_str() == id));
            let found = match (drafting, id.parse::<irori_types::DashboardId>()) {
                (true, Ok(dashboard_id)) => match api::dashboard_draft(&dashboard_id).await {
                    Ok(found) => {
                        let shown = drafted(&dashboard_id, &found, saved.as_ref().ok().cloned().flatten());
                        draft.set(Some(found));
                        Ok(Some(shown))
                    }
                    Err(_) => {
                        draft.set(None);
                        saved
                    }
                },
                _ => {
                    draft.set(None);
                    saved
                }
            };
            entry.set(Some(found));
        });
    });
    let navigate = use_navigate();
    let trouble = RwSignal::new(None::<String>);
    let save = {
        let navigate = navigate.clone();
        move |_| {
            let Some(shown) = draft.get_untracked() else {
                return;
            };
            let Ok(dashboard_id) = id.get_untracked().parse::<irori_types::DashboardId>() else {
                return;
            };
            let navigate = navigate.clone();
            spawn_local(async move {
                match api::save_dashboard_draft(&dashboard_id, &shown).await {
                    Ok(()) => {
                        trouble.set(None);
                        navigate(&format!("/d/{dashboard_id}"), Default::default());
                        reload.update(|n| *n += 1);
                    }
                    Err(why) => trouble.set(Some(why)),
                }
            });
        }
    };
    let discard = move |_| navigate(&format!("/d/{}", id.get_untracked()), Default::default());
    let bar = move || {
        let save = save.clone();
        let discard = discard.clone();
        (!kiosk.get()).then(|| {
            let name = entry.with(|found| {
                found
                    .as_ref()
                    .and_then(|found| found.as_ref().ok().cloned().flatten())
                    .map(|found| found.name)
                    .unwrap_or_default()
            });
            let full_screen = format!("/d/{}?kiosk", id.get());
            view! {
                <div class="dashboard-bar">
                    <A href="/dashboards" attr:class="muted small">"Dashboards"</A>
                    <span class="dashboard-bar-name">{name.clone()}</span>
                    {move || draft.get().is_some().then(|| view! {
                        <span class="dashboard-draft-note">
                            "Draft from the assistant. It is not saved."
                        </span>
                        <button type="button" class="primary" on:click=save.clone()>"Save"</button>
                        <button type="button" class="quiet-button" on:click=discard.clone()>
                            "Discard"
                        </button>
                    })}
                    {move || trouble.get().map(|why| view! { <span class="why" role="alert">{why}</span> })}
                    <span class="dashboard-bar-end">
                        <a class="quiet-button" href=full_screen>"Full screen"</a>
                        {move || owner.get().then(|| view! {
                            <crate::assistant::Ask
                                scope=format!("dashboard:{}", id.get())
                                title=name.clone()
                            />
                        })}
                    </span>
                </div>
            }
        })
    };
    let shown = move || match entry.get() {
        None => ().into_any(),
        Some(Err(why)) => view! {
            <section class="card"><h1>"Dashboard"</h1><p class="why">{why}</p></section>
        }
        .into_any(),
        Some(Ok(None)) => view! {
            <section class="card">
                <h1>"Dashboard not found"</h1>
                <p class="muted">"There is no dashboard at this address that you may open."</p>
                <p><A href="/dashboards" attr:class="quiet-button">"All dashboards"</A></p>
            </section>
        }
        .into_any(),
        Some(Ok(Some(found))) => view! { <Board entry=found theme=theme.get() /> }.into_any(),
    };
    view! { {bar} {shown} }
}

thread_local! {
    /// Which Dashboards page laid the desk last. Going from one to the next, the new page may
    /// lay it before the old one is cleaned up; the old one must then leave it be.
    static LAID: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// While a Dashboards page is open, a draft the assistant writes opens on this screen.
fn lay_desk() {
    let desk = expect_context::<crate::assistant::Chats>().dashboard_desk();
    let navigate = use_navigate();
    let mine = LAID.with(|laid| {
        laid.set(laid.get().wrapping_add(1));
        laid.get()
    });
    desk.lay(Some(Callback::new(move |draft: serde_json::Value| {
        let (Some(id), Some(n)) = (draft["id"].as_str(), draft["n"].as_u64()) else {
            return;
        };
        navigate(&format!("/d/{id}?draft={n}"), Default::default());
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
        theme: description.theme,
        bridge: description.bridge,
        entities: description.entities.clone(),
        control: description.control.clone(),
        people: saved.map(|saved| saved.people).unwrap_or_default(),
        version: 0,
        // Each draft is a new address, so the frame loads it again.
        src: format!("{}?draft={}", draft.src, draft.n),
    }
}

/// The page of one dashboard, and the end of the bridge that answers it.
#[component]
fn Board(entry: DashboardEntry, theme: Option<Theme>) -> impl IntoView {
    let live = expect_context::<Live>();
    let motion = expect_context::<Motion>();
    let board = StoredValue::new(entry.description());
    let chosen = theme.unwrap_or(entry.theme);
    let frame = NodeRef::<leptos::html::Iframe>::new();
    let greeted = RwSignal::new(false);
    // What the page was last told of each entity it may read, so it hears only what changed.
    let told = StoredValue::new(BTreeMap::<EntityId, EntityState>::new());
    // Whether the device prefers dark, kept up to date.
    let prefers_dark = RwSignal::new(media("(prefers-color-scheme: dark)"));
    if let Ok(Some(list)) = window().match_media("(prefers-color-scheme: dark)") {
        // One dashboard is shown at a time, so the newest one's handler replaces the last.
        let changed = Closure::<dyn Fn()>::new(move || {
            let _ = prefers_dark.try_set(media("(prefers-color-scheme: dark)"));
        });
        list.set_onchange(Some(changed.as_ref().unchecked_ref()));
        changed.forget();
    }

    let post = move |reply: &Reply| {
        let Some(target) = frame.get_untracked().and_then(|frame| frame.content_window()) else {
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
        let entity = request.args["entity_id"].as_str().unwrap_or_default().to_owned();
        let refusal = match needs(&request.op) {
            Needs::Unknown => Some(format!("bridge 1 has no `{}`", request.op)),
            Needs::Read if !board.with_value(|b| b.may_read(&entity)) => Some(format!(
                "this dashboard may not read `{entity}`: add it to `entities` in dashboard.toml"
            )),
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
                // Everything it may read is known to it from `home`; later changes are news.
                told.set_value(live.home.with_untracked(|home| {
                    home.states
                        .iter()
                        .filter(|state| board.with_value(|b| b.may_read(state.entity_id.as_str())))
                        .map(|state| (state.entity_id.clone(), state.clone()))
                        .collect()
                }));
                let can = board.with_value(|b| {
                    serde_json::json!({ "entities": b.entities, "control": b.control })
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
                let command = request.args["command"].as_str().unwrap_or_default().to_owned();
                let data = request.args.get("data").filter(|data| !data.is_null()).cloned();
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
                    Ok(entity) => api::entity_history(&entity)
                        .await
                        .and_then(|history| {
                            serde_json::to_value(history.states).map_err(|e| e.to_string())
                        }),
                    Err(why) => Err(why.to_string()),
                };
                post(&Reply::answer(request.id, result));
            }),
            "summary" => {
                let since = request.args["since"].as_str().unwrap_or_default().to_owned();
                spawn_local(async move {
                    let result = match entity_id {
                        Ok(_) if since.is_empty() => {
                            Err("give `since`, a time in RFC 3339".to_owned())
                        }
                        Ok(entity) => api::entity_summary(&entity, &since)
                            .await
                            .and_then(|(points, _)| {
                                serde_json::to_value(points).map_err(|e| e.to_string())
                            }),
                        Err(why) => Err(why.to_string()),
                    };
                    post(&Reply::answer(request.id, result));
                });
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
