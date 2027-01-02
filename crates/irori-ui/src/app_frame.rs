//! An extension's own page, framed beside the sidebar (`docs/specs/automations.md` §B3–B4).
//!
//! The page runs in `<iframe sandbox="allow-scripts">`: an opaque origin that can't read this
//! page's storage or call Irori's API as it. It asks for what it needs over the bridge, and this
//! end answers — only messages from its own frame, and only what the extension's declared scopes
//! allow.

use irori_types::format;
use irori_ui_kit::message::{Hello, Reply, Request, TOKENS, Theme, VERSION, scope_for};
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::{use_location, use_navigate, use_params_map};
use web_sys::wasm_bindgen::JsCast;
use web_sys::wasm_bindgen::closure::Closure;

use crate::{Live, Motion, api};

/// `/apps/:id/*rest`: the page of extension `id`, at `rest` inside it.
#[component]
pub fn AppPage() -> impl IntoView {
    let params = use_params_map();
    let id = Memo::new(move |_| params.read().get("id").unwrap_or_default());
    // A new frame only for a different extension: moving within one page is the page's business.
    move || {
        let id = id.get();
        view! { <Frame id=id /> }
    }
}

/// The part of the address after `/apps/<id>/`.
fn rest_of(pathname: &str, id: &str) -> String {
    pathname
        .strip_prefix(&format!("/apps/{id}"))
        .unwrap_or("")
        .trim_start_matches('/')
        .to_owned()
}

#[component]
fn Frame(id: String) -> impl IntoView {
    let live = expect_context::<Live>();
    let motion = expect_context::<Motion>();
    let assistant = expect_context::<crate::Assistant>();
    let asking = expect_context::<crate::assistant::Asking>();
    let navigate = use_navigate();
    let location = use_location();

    let crate::Apps(theirs) = expect_context::<crate::Apps>();
    let crate::Session(session) = expect_context::<crate::Session>();
    let app = {
        let id = id.clone();
        Memo::new(move |_| {
            // A regular user's home says nothing of extensions: the page they may open comes
            // from the list the server gives them.
            if session.with(|s| s.as_ref().is_some_and(|s| !s.owner)) {
                return theirs.with(|entries| {
                    entries
                        .iter()
                        .flatten()
                        .find(|entry| entry.extension == id)
                        .map(|entry| {
                            (
                                api::AppInfo {
                                    label: entry.label.clone(),
                                    api: entry.api.clone(),
                                    entity_format: entry.entity_format,
                                },
                                "running".to_owned(),
                                entry.has_engine,
                            )
                        })
                });
            }
            live.home.with(|home| {
                home.extensions
                    .iter()
                    .find(|(extension, _)| extension.as_str() == id)
                    .and_then(|(_, extension)| {
                        extension
                            .app
                            .clone()
                            .map(|app| (app, extension.state.clone(), extension.engine))
                    })
            })
        })
    };
    let label = move || app.get().map(|(app, _, _)| app.label).unwrap_or_default();

    // Whether its files are there; asked once. `None` while asking.
    let built = RwSignal::new(None::<bool>);
    {
        let id = id.clone();
        spawn_local(async move {
            let entries = api::fetch_apps().await.unwrap_or_default();
            built.set(Some(
                entries
                    .iter()
                    .any(|entry| entry.extension == id && entry.built),
            ));
        });
    }

    let frame = NodeRef::<leptos::html::Iframe>::new();
    // Where the page starts, read once: the frame isn't reloaded when the page moves itself.
    let src = format!(
        "/pages/{id}/#/{}",
        rest_of(&location.pathname.get_untracked(), &id)
    );
    // The last path the page put in the address bar, so back/forward can tell it where to go
    // and its own moves aren't echoed back to it.
    let said_path = RwSignal::new(rest_of(&location.pathname.get_untracked(), &id));
    let greeted = RwSignal::new(false);
    // Devices the page asked to add, waiting on the owner's yes in the shell's own window.
    let adding = RwSignal::new(None::<Adding>);

    let post = move |reply: &Reply| {
        // An answer can come back after the page has gone: there is nobody left to tell.
        let Some(frame) = frame.try_get_untracked().flatten() else {
            return;
        };
        let Some(target) = frame.content_window() else {
            return;
        };
        if let Ok(text) = serde_json::to_string(reply) {
            // `*`: the frame's origin is opaque, so there's no name to address it by.
            let _ = target.post_message(&text.into(), "*");
        }
    };

    // The Automations page draws a flow the assistant suggested. The callback is
    // lifted when this frame goes, so a suggestion never arrives at a page that has gone.
    if id == "automations" {
        let desk = expect_context::<crate::assistant::Chats>().flow_desk();
        desk.lay(Some(Callback::new(move |value: serde_json::Value| {
            let Some(frame) = frame.get_untracked() else {
                return;
            };
            let Some(target) = frame.content_window() else {
                return;
            };
            let reply = Reply::event("flow", value);
            if let Ok(text) = serde_json::to_string(&reply) {
                let _ = target.post_message(&text.into(), "*");
            }
        })));
        on_cleanup(move || desk.lay(None));
    }

    let theme = move || Theme {
        dark: media("(prefers-color-scheme: dark)"),
        reduced_motion: !motion.0.get_untracked() || media("(prefers-reduced-motion: reduce)"),
        tokens: tokens(),
    };

    // Settings' motion switch reaches the page as it changes.
    Effect::new(move |_| {
        motion.0.track();
        if greeted.get_untracked() {
            post(&Reply::event(
                "theme",
                serde_json::to_value(theme()).unwrap_or_default(),
            ));
        }
    });

    // Back and forward inside the page. The router says when a link leads elsewhere in it, but
    // doesn't know where the page moved to by itself (`navigate` below): going back to the
    // address it still holds is no change to it. The browser says that one.
    let moved = move |path: String| {
        if greeted.get_untracked() && path != said_path.get_untracked() {
            said_path.set(path.clone());
            post(&Reply::event("path", serde_json::Value::String(path)));
        }
    };
    {
        let id = id.clone();
        Effect::new(move |_| moved(rest_of(&location.pathname.get(), &id)));
    }
    {
        let id = id.clone();
        let back = window_event_listener(ev::popstate, move |_| {
            // Going back may also have left the page.
            let address = window().location().pathname().unwrap_or_default();
            if inside(&address, &id) {
                moved(rest_of(&address, &id));
            }
        });
        on_cleanup(move || back.remove());
    }

    // Whether the page has text that isn't saved (`unsaved` below). The page can't tell that the
    // person is leaving it for another one, so the shell asks.
    let unsaved = RwSignal::new(false);
    let leaving = ask_before_leaving(id.clone(), unsaved);

    // The home changed. A page reads the shell's picture through the bridge, and may hear
    // this. The first run is before hello, so it doesn't announce a picture the page hasn't
    // asked for yet.
    Effect::new(move |_| {
        live.home.track();
        if greeted.get_untracked() {
            post(&Reply::event("changed", serde_json::Value::Null));
        }
    });

    let listening = {
        let id = id.clone();
        window_event_listener(ev::message, move |message: web_sys::MessageEvent| {
            // Only our own frame. Its origin reads as the string "null", which proves nothing;
            // the window it came from does.
            let ours = match (message.source(), frame.get_untracked()) {
                (Some(source), Some(frame)) => frame
                    .content_window()
                    .is_some_and(|window| js_sys_is(&source, &window)),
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
            let scopes = app
                .get_untracked()
                .map(|(app, _, _)| app.api)
                .unwrap_or_default();
            let entity_format = app
                .get_untracked()
                .map_or(1, |(app, _, _)| app.entity_format);
            if let Some(scope) = scope_for(&request.op)
                && !scopes.iter().any(|declared| declared == scope)
            {
                post(&Reply::answer(
                    request.id,
                    Err(format!("this extension did not request {scope}")),
                ));
                return;
            }
            let id = id.clone();
            match request.op.as_str() {
                "hello" => {
                    greeted.set(true);
                    let hello = Hello {
                        theme: theme(),
                        path: said_path.get_untracked(),
                    };
                    post(&Reply::answer(
                        request.id,
                        serde_json::to_value(hello).map_err(|e| e.to_string()),
                    ));
                }
                "registry" => {
                    let value = live.home.with_untracked(|home| {
                        let entities: Vec<serde_json::Value> = home
                            .entities
                            .iter()
                            .filter_map(|entity| format::entity_for(entity_format, entity))
                            .collect();
                        // Each extension's name by its id: a device's `protocol` says which
                        // extension brought it in, and an app can say so in words.
                        let extensions: std::collections::BTreeMap<_, _> = home
                            .extensions
                            .iter()
                            .map(|(id, extension)| (id.clone(), extension.name.clone()))
                            .collect();
                        serde_json::json!({
                            "entities": entities,
                            "devices": home.devices,
                            "areas": home.areas,
                            "extensions": extensions,
                        })
                    });
                    post(&Reply::answer(request.id, Ok(value)));
                }
                "states" => {
                    let value = live.home.with_untracked(|home| {
                        serde_json::Value::Array(
                            home.states
                                .iter()
                                .filter_map(|state| format::state_for(entity_format, state))
                                .collect(),
                        )
                    });
                    post(&Reply::answer(request.id, Ok(value)));
                }
                "history" => spawn_local(async move {
                    let entity = request.args["entity_id"].as_str().unwrap_or_default();
                    let result = match entity.parse::<irori_types::EntityId>() {
                        // A page can't be told about an entity its format doesn't have.
                        Ok(entity) if !format::readable(entity_format, entity.kind()) => {
                            Ok(serde_json::Value::Array(Vec::new()))
                        }
                        Ok(entity) => api::entity_history(&entity).await.map(|history| {
                            serde_json::Value::Array(
                                history
                                    .states
                                    .iter()
                                    .filter_map(|state| format::state_for(entity_format, state))
                                    .collect(),
                            )
                        }),
                        Err(error) => Err(error.to_string()),
                    };
                    post(&Reply::answer(request.id, result));
                }),
                "rpc" => spawn_local(async move {
                    let method = request.args["method"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    let params = request.args["params"].clone();
                    let result = api::app_rpc(&id, &method, params).await;
                    post(&Reply::answer(request.id, result));
                }),
                // The sandboxed editor can't draw outside its frame, so it says where its
                // Ask button is and the shell opens the chat under it.
                "assistant" => {
                    // Setting the assistant up is the owner's: where there is none to ask, the
                    // button does nothing for anybody else rather than leading to a page they
                    // can't use (`docs/specs/access.md` §2).
                    let ready = assistant
                        .0
                        .get_untracked()
                        .is_some_and(|status| status.ready);
                    let owner = session.with_untracked(|s| s.as_ref().is_none_or(|s| s.owner));
                    if !(ready || owner) {
                        post(&Reply::answer(request.id, Ok(serde_json::Value::Null)));
                        return;
                    }
                    let flow = request.args["id"].as_str().unwrap_or_default().trim();
                    // A flow that is not saved yet has no id; it is asked about as a new one.
                    let scope = if request.args["new"].as_bool() == Some(true) {
                        Some("new-automation".to_owned())
                    } else {
                        (!flow.is_empty()).then(|| format!("automation:{flow}"))
                    };
                    // The button's edges are measured inside the frame. Where the frame is on
                    // the page turns them into edges on the page.
                    let (left, top, right) = frame
                        .get_untracked()
                        .map(|frame| {
                            let rect = frame.get_bounding_client_rect();
                            (rect.left(), rect.top(), rect.right())
                        })
                        .unwrap_or_default();
                    let edge = |name: &str| request.args["rect"][name].as_f64();
                    let bottom = top + edge("bottom").unwrap_or(48.0);
                    let right = edge("right").map_or(right - 16.0, |edge| left + edge);
                    crate::assistant::ask(
                        assistant,
                        asking,
                        &navigate,
                        scope,
                        "this automation".to_owned(),
                        bottom,
                        right,
                    );
                    post(&Reply::answer(request.id, Ok(serde_json::Value::Null)));
                }
                "navigate" => {
                    let path = request.args["path"]
                        .as_str()
                        .unwrap_or_default()
                        .trim_start_matches('/')
                        .to_owned();
                    said_path.set(path.clone());
                    // Straight into history, not through the router: the router would treat it
                    // as a new page and redraw the frame.
                    if let Ok(history) = window().history() {
                        let _ = history.push_state_with_url(
                            &web_sys::wasm_bindgen::JsValue::NULL,
                            "",
                            Some(&format!("/apps/{id}/{path}")),
                        );
                    }
                    post(&Reply::answer(request.id, Ok(serde_json::Value::Null)));
                }
                // Devices the page needs (something it brings over uses them): the shell names
                // them in its own window, which the page can't draw or answer for, and adds
                // them only on the owner's yes. The page hears how many were added, or why none.
                "add_devices" => {
                    let owner = session.with_untracked(|s| s.as_ref().is_none_or(|s| s.owner));
                    let protocol = request.args["protocol"]
                        .as_str()
                        .and_then(|p| irori_types::ExtensionId::try_from(p).ok());
                    let entities: Vec<String> = request.args["entities"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|e| e.as_str().map(str::to_owned))
                        .collect();
                    let refused = if !owner {
                        Some("only the home's owner can add devices")
                    } else if adding.with_untracked(Option::is_some) {
                        Some("a request to add devices is already open")
                    } else if protocol.is_none() || entities.is_empty() {
                        Some("specify the devices: `protocol` and `entities`")
                    } else {
                        None
                    };
                    if let Some(why) = refused {
                        post(&Reply::answer(request.id, Err(why.to_owned())));
                        return;
                    }
                    let protocol = protocol.expect("checked");
                    spawn_local(async move {
                        match api::found_bringing(&protocol, &entities).await {
                            Ok(devices) if devices.is_empty() => post(&Reply::answer(
                                request.id,
                                Ok(serde_json::json!({ "added": 0 })),
                            )),
                            Ok(devices) => adding.set(Some(Adding {
                                reply: request.id,
                                finder: live.home.with_untracked(|home| {
                                    home.extensions
                                        .get(&protocol)
                                        .map(|extension| extension.name.clone())
                                        .filter(|name| !name.is_empty())
                                        .unwrap_or_else(|| protocol.to_string())
                                }),
                                asker: app
                                    .try_get_untracked()
                                    .flatten()
                                    .map(|(app, _, _)| app.label)
                                    .unwrap_or_default(),
                                protocol,
                                devices,
                            })),
                            Err(why) => post(&Reply::answer(request.id, Err(why))),
                        }
                    });
                }
                // A file for the person to keep. The page's own frame may not save files, and stays
                // that way: the owner's shell does it, under a plain name.
                "download" => {
                    let owner = session.with_untracked(|s| s.as_ref().is_none_or(|s| s.owner));
                    let result = if owner {
                        save_file(
                            request.args["name"].as_str().unwrap_or_default(),
                            request.args["data"].as_str().unwrap_or_default(),
                        )
                        .map(|()| serde_json::Value::Null)
                    } else {
                        Err("only the home's owner can download files".to_owned())
                    };
                    post(&Reply::answer(request.id, result));
                }
                "unsaved" => {
                    unsaved.set(request.args["unsaved"].as_bool().unwrap_or_default());
                    post(&Reply::answer(request.id, Ok(serde_json::Value::Null)));
                }
                // What went wrong inside the page, where its own console is out of sight.
                "log" => leptos::logging::error!("{id}'s page: {}", request.args),
                other => post(&Reply::answer(
                    request.id,
                    Err(format!("the bridge has no `{other}`")),
                )),
            }
        })
    };
    on_cleanup(move || listening.remove());
    // The page goes with the window still open: nobody is waiting for the answer.
    on_cleanup(move || adding.set(None));
    let answered = Callback::new(move |(reply, result): (u64, Result<usize, String>)| {
        adding.set(None);
        post(&Reply::answer(
            reply,
            result.map(|added| serde_json::json!({ "added": added })),
        ));
    });

    view! {
        {leaving}
        {move || adding.get().map(|asked| view! { <AddDevices asked answered /> })}
        {move || match (app.get(), built.get()) {
            (None, _) => view! {
                <section class="card">
                    <h1>"Page not found"</h1>
                    <p class="muted">"No running extension has a page at this address."</p>
                </section>
            }
            .into_any(),
            (Some(_), Some(false)) => view! {
                <section class="card">
                    <h1>{label()}</h1>
                    <p class="muted">
                        "This extension's page was not built. From a checkout of Irori, "
                        <code>"cargo xtask ui"</code>
                        " builds it. Then reinstall the extension."
                    </p>
                </section>
            }
            .into_any(),
            (Some((_, state, _)), _) if state != "running" && state != "degraded" => view! {
                <section class="card">
                    <h1>{label()}</h1>
                    <p class="muted">"This extension is not running. See the Extensions page."</p>
                </section>
            }
            .into_any(),
            _ => ().into_any(),
        }}
        <iframe
            class="app-frame"
            class:hidden=move || !matches!(built.get(), Some(true)) || app.get().is_none()
            node_ref=frame
            title=label
            src=src
            sandbox="allow-scripts"
            // A page's copy button: the frame is another origin to the browser, which lets it
            // write to the clipboard only if the frame around it says it may.
            allow="clipboard-write"
        ></iframe>
    }
}

/// While `unsaved`, asks before a link leads out of extension `id`'s page, and has the browser ask
/// before the tab is closed or loaded again. Returns the question, for the page to draw.
fn ask_before_leaving(id: String, unsaved: RwSignal<bool>) -> impl IntoView {
    // The link that was pressed, while it is asked about.
    let leaving = RwSignal::new_local(None::<web_sys::HtmlAnchorElement>);
    let closing = window_event_listener(ev::beforeunload, move |event| {
        if unsaved.get_untracked() {
            event.prevent_default();
        }
    });
    let clicked = Closure::<dyn Fn(web_sys::MouseEvent)>::new(move |event: web_sys::MouseEvent| {
        let link = event
            .target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .and_then(|target| target.closest("a[href]").ok().flatten())
            .and_then(|link| link.dyn_into::<web_sys::HtmlAnchorElement>().ok())
            // A saved file's link, or one that opens a tab of its own, leaves this page as it is.
            .filter(|link| {
                !link.has_attribute("download")
                    && link.target() != "_blank"
                    && !inside(&link.pathname(), &id)
            });
        let new_tab = event.meta_key() || event.ctrl_key() || event.shift_key();
        if !unsaved.get_untracked() || link.is_none() || new_tab {
            return;
        }
        event.prevent_default();
        event.stop_propagation();
        leaving.set(link);
    });
    // On the way down to the link: the router, which follows it, listens on the way up.
    let listen = clicked
        .as_ref()
        .unchecked_ref::<web_sys::js_sys::Function>();
    let _ = document().add_event_listener_with_callback_and_bool("click", listen, true);
    let clicked = StoredValue::new_local(clicked);
    on_cleanup(move || {
        closing.remove();
        clicked.with_value(|clicked| {
            let listen = clicked.as_ref().unchecked_ref();
            let _ = document().remove_event_listener_with_callback_and_bool("click", listen, true);
        });
    });
    move || {
        leaving.with(Option::is_some).then(|| {
            view! {
                <crate::modal::Confirm
                    title="Leave this page?".to_owned()
                    yes="Leave"
                    danger=true
                    on_yes=move |()| {
                        unsaved.set(false);
                        // Pressed again, and followed this time.
                        if let Some(link) = leaving.get_untracked() {
                            link.click();
                        }
                    }
                    on_close=move |()| leaving.set(None)
                >
                    <p>"Your changes are not saved."</p>
                </crate::modal::Confirm>
            }
        })
    }
}

/// Whether `pathname` is in extension `id`'s page.
fn inside(pathname: &str, id: &str) -> bool {
    pathname
        .strip_prefix(&format!("/apps/{id}"))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The longest address Android's WebView passes on whole.
const LONGEST_ADDRESS: usize = 2 * 1024 * 1024;

/// The longest base64 text of a file to save: 50 MB of it.
const LARGEST_SAVED: usize = 50 * 1024 * 1024 / 3 * 4;

/// A file's name as an extension's page gave it, made safe to offer: no folders, and nothing that
/// can't be seen or that turns the text around, which could make a program look like a picture.
fn plain_name(name: &str) -> String {
    let unseen = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    let name: String = name
        .chars()
        .filter(|c| !unseen(*c))
        .map(|c| {
            if matches!(c, '/' | '\\' | ':') {
                '_'
            } else {
                c
            }
        })
        .take(200)
        .collect();
    let name = name.trim().trim_start_matches('.');
    if name.is_empty() {
        "file".to_owned()
    } else {
        name.to_owned()
    }
}

/// Has the browser save `data`, a file in base64, as `name`. It is only ever saved, never opened
/// here: the browser gives it no type to open it as.
fn save_file(name: &str, data: &str) -> Result<(), String> {
    const FAILED: &str = "the browser could not save the file";
    if data.len() > LARGEST_SAVED {
        return Err("the file is too large to save from here".to_owned());
    }
    let name = plain_name(name);
    let agent = window().navigator().user_agent().unwrap_or_default();
    // Irori's Android app. A WebView hands a download over by its address, so the file has to be
    // in it, and its name as well.
    if agent.contains("; wv)") {
        let name: String = web_sys::js_sys::encode_uri_component(&name).into();
        let address = format!("data:application/octet-stream;name={name};base64,{data}");
        if address.len() > LONGEST_ADDRESS {
            return Err(
                "the app can save files of up to 1.5 MB; open Irori in the phone's browser for \
                 larger ones"
                    .to_owned(),
            );
        }
        return offer(&address, "").ok_or_else(|| FAILED.to_owned());
    }
    let failed = |_| FAILED.to_owned();
    // `atob` answers one character for each byte.
    let bytes: Vec<u8> = window()
        .atob(data)
        .map_err(|_| "the file did not arrive whole".to_owned())?
        .chars()
        .map(|c| c as u8)
        .collect();
    let bytes = web_sys::js_sys::Uint8Array::from(bytes.as_slice());
    let blob = web_sys::Blob::new_with_u8_array_sequence(&web_sys::js_sys::Array::of1(&bytes))
        .map_err(failed)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(failed)?;
    let offered = offer(&url, &name);
    // The browser reads it after this turn; a minute is ample.
    set_timeout(
        move || {
            let _ = web_sys::Url::revoke_object_url(&url);
        },
        std::time::Duration::from_secs(60),
    );
    offered.ok_or_else(|| FAILED.to_owned())
}

/// Presses a link that has the browser save what is at `address` as `name`.
fn offer(address: &str, name: &str) -> Option<()> {
    let link: web_sys::HtmlAnchorElement = document().create_element("a").ok()?.dyn_into().ok()?;
    link.set_href(address);
    link.set_download(name);
    link.click();
    Some(())
}

fn js_sys_is(a: &web_sys::js_sys::Object, b: &web_sys::Window) -> bool {
    let b: &web_sys::js_sys::Object = b.unchecked_ref();
    web_sys::js_sys::Object::is(a, b)
}

/// Whether a media query matches right now.
pub(crate) fn media(query: &str) -> bool {
    window()
        .match_media(query)
        .ok()
        .flatten()
        .is_some_and(|list| list.matches())
}

/// The shell's tokens as they compute right now (dark mode included).
fn tokens() -> std::collections::BTreeMap<String, String> {
    let Some(root) = document().document_element() else {
        return Default::default();
    };
    let Ok(Some(style)) = window().get_computed_style(&root) else {
        return Default::default();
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

/// Devices a page asked to add, waiting on the owner.
#[derive(Debug, Clone)]
struct Adding {
    reply: u64,
    /// The page's name, for saying who asks.
    asker: String,
    /// The name of the extension that found them.
    finder: String,
    protocol: irori_types::ExtensionId,
    devices: Vec<api::FoundName>,
}

/// Asks the owner whether to add the devices a page needs, naming each one.
#[component]
fn AddDevices(asked: Adding, answered: Callback<(u64, Result<usize, String>)>) -> impl IntoView {
    let busy = RwSignal::new(false);
    let trouble = RwSignal::new(None::<String>);
    let reply = asked.reply;
    let count = asked.devices.len();
    let title = if count == 1 {
        "Add a device to Irori?".to_owned()
    } else {
        format!("Add {count} devices to Irori?")
    };
    let add = {
        let protocol = asked.protocol.clone();
        let ids: Vec<irori_types::DeviceId> = asked
            .devices
            .iter()
            .map(|device| device.id.clone())
            .collect();
        move |_| {
            let protocol = protocol.clone();
            let ids = ids.clone();
            busy.set(true);
            trouble.set(None);
            spawn_local(async move {
                match api::add_found_devices(&protocol, Some(&ids)).await {
                    Ok(added) => answered.run((reply, Ok(added))),
                    Err(why) => {
                        busy.set(false);
                        trouble.set(Some(why));
                    }
                }
            });
        }
    };
    let cancel = move || answered.run((reply, Err("the devices were not added".to_owned())));
    view! {
        <crate::modal::Modal title=title on_close=move || cancel()>
            <div class="confirm">
                <p>
                    {if count == 1 {
                        format!("{} needs a device that {} found but that is not in the home yet:",
                            asked.asker, asked.finder)
                    } else {
                        format!("{} needs devices that {} found but that are not in the home yet:",
                            asked.asker, asked.finder)
                    }}
                </p>
                <ul>
                    {asked.devices.iter().map(|device| view! { <li>{device.name.clone()}</li> })
                        .collect_view()}
                </ul>
                <p class="muted small">
                    "They are added like any other device: listed on Devices, recorded and "
                    "controllable. Remove a device on the Devices page."
                </p>
                {move || trouble.get().map(|why| view! { <p class="why" role="alert">{why}</p> })}
                <div class="confirm-actions">
                    <button type="button" on:click=move |_| cancel()>"Cancel"</button>
                    <button
                        type="button"
                        class="primary"
                        disabled=move || busy.get()
                        on:click=add
                    >
                        {move || match (busy.get(), count) {
                            (true, _) => "Adding…".to_owned(),
                            (false, 1) => "Add it".to_owned(),
                            (false, n) => format!("Add {n} devices"),
                        }}
                    </button>
                </div>
            </div>
        </crate::modal::Modal>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_stays_in_the_page_only_under_its_own_address() {
        for path in ["/apps/files", "/apps/files/", "/apps/files/areas.toml"] {
            assert!(inside(path, "files"), "{path}");
        }
        for path in ["/", "/devices", "/apps/files2", "/apps/automations"] {
            assert!(!inside(path, "files"), "{path}");
        }
    }

    #[test]
    fn a_saved_file_gets_a_plain_name() {
        for (given, plain) in [
            ("areas.toml", "areas.toml"),
            ("Floor plan (2).png", "Floor plan (2).png"),
            ("../../.zshrc", "_.._.zshrc"),
            ("a/b\\c:d", "a_b_c_d"),
            ("photo\u{202e}gnp.exe", "photognp.exe"),
            ("a\nb\0", "ab"),
            (" . ", "file"),
            ("", "file"),
        ] {
            assert_eq!(plain_name(given), plain, "{given:?}");
        }
        assert_eq!(plain_name(&"x".repeat(5_000)).len(), 200);
    }
}
