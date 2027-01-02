//! What extensions have found but can't use until someone helps: a device that needs its
//! encryption key, say (`docs/specs/protocols.md` §6.6).
//!
//! Generic on purpose. An extension says what it's waiting for and where a secret goes; this
//! page doesn't know what ESPHome is, and a future extension that needs a pairing code gets the
//! same form. A step done somewhere else (signing in to a vendor, a key for a website) comes as a
//! link to open and text to copy, the same way for every vendor.

use std::collections::BTreeMap;

use irori_types::{ExtensionId, Waiting, WaitingCopy, WaitingLink};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api;

/// How long the copy button says it copied.
const COPIED_FOR: std::time::Duration = std::time::Duration::from_millis(1600);

/// Everything waiting, by extension, except its setup steps: those are in its settings
/// (`setup.rs`). A memo over the extensions alone, not the readings: the key
/// field below has to survive a sensor reporting every second (ROADMAP D33).
pub fn everything_waiting(
    live: crate::Live,
) -> Memo<BTreeMap<ExtensionId, (String, Vec<Waiting>)>> {
    Memo::new(move |_| {
        live.home
            .get()
            .extensions
            .into_iter()
            .map(|(id, extension)| {
                let mut waiting = extension.waiting;
                waiting.retain(|item| item.step.is_none());
                (id, (extension.name, waiting))
            })
            .filter(|(_, (_, waiting))| !waiting.is_empty())
            .collect()
    })
}

/// How many things are waiting, across every extension.
pub fn count(waiting: &BTreeMap<ExtensionId, (String, Vec<Waiting>)>) -> usize {
    waiting.values().map(|(_, items)| items.len()).sum()
}

/// The list, with a form for each thing that needs a secret. Shows nothing when nothing waits.
#[component]
pub fn Waiting() -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let waiting = everything_waiting(live);

    move || {
        let all = waiting.get();
        if all.is_empty() {
            return ().into_any();
        }
        let total = count(&all);
        let items = all
            .into_iter()
            .flat_map(|(extension, (name, items))| {
                items
                    .into_iter()
                    .map(move |item| (extension.clone(), name.clone(), item))
            })
            .map(|(extension, through, item)| view! { <Item extension through item /> })
            .collect_view();
        view! {
            <section class="card waiting">
                <h2>
                    {format!(
                        "Found, and waiting for you ({total})",
                    )}
                </h2>
                <p class="muted small">
                    "Irori detects these devices but cannot use them yet."
                </p>
                <ul class="waiting-list">{items}</ul>
            </section>
        }
        .into_any()
    }
}

/// The same list, scoped to one extension — used once "+ Add device" narrows to a single
/// protocol. Shows nothing when nothing of its is waiting.
#[component]
pub fn WaitingFor(extension: ExtensionId) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let waiting = everything_waiting(live);

    move || {
        let Some((name, items)) = waiting.get().remove(&extension) else {
            return ().into_any();
        };
        if items.is_empty() {
            return ().into_any();
        }
        let rows = items
            .into_iter()
            .map(|item| {
                let extension = extension.clone();
                view! { <Item extension through=name.clone() item /> }
            })
            .collect_view();
        view! {
            <div class="waiting-for">
                <p class="muted small">
                    "Found and waiting for setup: Irori detects these devices but cannot use them yet."
                </p>
                <ul class="waiting-list">{rows}</ul>
            </div>
        }
        .into_any()
    }
}

/// What to do, a paragraph to a line. A line that is only an address looks like one.
pub fn reason_view(reason: &str) -> impl IntoView + use<> {
    let lines = reason
        .lines()
        .map(|line| {
            let line = line.to_owned();
            if line.starts_with("https://") && !line.contains(' ') {
                view! { <p><code>{line}</code></p> }.into_any()
            } else {
                view! { <p>{line}</p> }.into_any()
            }
        })
        .collect_view();
    view! { <div class="why-waiting">{lines}</div> }
}

/// Text a step asks the person to put somewhere else, with its Copy button.
pub fn copy_view(copy: WaitingCopy) -> impl IntoView {
    let copied = RwSignal::new(None::<bool>);
    let text = copy.text.clone();
    let press = move |_| {
        let text = text.clone();
        spawn_local(async move {
            copied.set(Some(crate::log_window::write_to_clipboard(&text).await));
            set_timeout(move || copied.set(None), COPIED_FOR);
        });
    };
    view! {
        <p class="muted small">{copy.label.clone()}</p>
        <div class="token-secret-row waiting-copy">
            <code>{copy.text}</code>
            <button
                type="button"
                class="log-copy"
                class:done=move || copied.get() == Some(true)
                aria-label=format!("Copy the {}", copy.label.to_lowercase())
                on:click=press
            >
                {crate::log_window::copy_icon()}
            </button>
        </div>
        {move || (copied.get() == Some(false)).then(|| view! {
            <p class="why">
                "The browser blocked the copy. Select the text and copy it."
            </p>
        })}
    }
}

/// The page a step sends the person to, as a button that says it opens in a new tab.
pub fn link_view(link: WaitingLink) -> impl IntoView {
    view! {
        <a class="press link-out" href=link.url target="_blank" rel="noopener noreferrer">
            {link.label}
            {crate::icons::icon(crate::icons::Icon::NewTab)}
            <span class="visually-hidden">" (opens in a new tab)"</span>
        </a>
    }
}

#[component]
fn Item(extension: ExtensionId, through: String, item: Waiting) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let value = RwSignal::new(String::new());
    let username = RwSignal::new(String::new());
    let sending = RwSignal::new(false);
    let trouble = RwSignal::new(None::<String>);
    let secret = item.secret.clone();

    let send = {
        let secret = secret.clone();
        move || {
            let Some(secret) = secret.clone() else { return };
            let typed = value.get_untracked();
            if typed.trim().is_empty() {
                return;
            }
            // A login: the username is needed too, and the password goes as typed, since a
            // space at either end can be part of it.
            let login = secret.username.is_some();
            let user = username.get_untracked().trim().to_owned();
            if login && user.is_empty() {
                return;
            }
            let extension = extension.clone();
            sending.set(true);
            spawn_local(async move {
                let (typed, user) = if login {
                    (typed.as_str(), Some(user.as_str()))
                } else {
                    (typed.trim(), None)
                };
                match api::give_secret(&extension, &secret.path, typed, user).await {
                    Ok(()) => {
                        // Cleared straight away: the page shouldn't keep a key around any longer
                        // than it takes to send it.
                        value.set(String::new());
                        username.set(String::new());
                        trouble.set(None);
                        crate::refresh(live);
                    }
                    Err(why) => trouble.set(Some(why)),
                }
                sending.set(false);
            });
        }
    };

    view! {
        <li>
            <div class="protocol-head">
                <span class="name">{item.name.to_string()}</span>
                <span class="badge">{through}</span>
                <span class="muted small id">{item.unique_id.to_string()}</span>
            </div>
            {reason_view(&item.reason)}
            {item.copy.clone().map(copy_view)}
            {item.link.clone().map(|link| view! {
                {link.scan.then(|| crate::qr::view(&link.url))}
                <p class="waiting-link">{link_view(link)}</p>
            })}
            {secret.map(|secret| {
                let send = send.clone();
                let asks_username = secret.username.is_some();
                let user_field = secret.username.clone().map(|asked| {
                    let placeholder = asked.placeholder.clone().unwrap_or_else(|| asked.label.clone());
                    view! {
                        <input
                            type="text"
                            autocomplete="off"
                            autocapitalize="off"
                            spellcheck="false"
                            aria-label=asked.label.clone()
                            placeholder=placeholder
                            prop:value=username
                            on:input:target=move |ev| username.set(ev.target().value())
                        />
                    }
                });
                view! {
                    <form
                        class="inline-form"
                        on:submit=move |ev| {
                            ev.prevent_default();
                            send();
                        }
                    >
                        {user_field}
                        <input
                            type="password"
                            autocomplete="off"
                            spellcheck="false"
                            aria-label=secret.label.clone()
                            placeholder=secret.label.clone()
                            prop:value=value
                            on:input:target=move |ev| value.set(ev.target().value())
                        />
                        <button
                            type="submit"
                            class="primary"
                            disabled=move || {
                                sending.get()
                                    || value.get().trim().is_empty()
                                    || (asks_username && username.get().trim().is_empty())
                            }
                        >
                            {move || if sending.get() { "Saving…" } else { "Use this" }}
                        </button>
                    </form>
                    {secret.hint.clone().map(|hint| view! {
                        <p class="muted small">{format!("Where to find it: {hint}.")}</p>
                    })}
                    <p class="muted small">
                        "Stored in secrets.toml in Irori's config folder, readable only by Irori. "
                        "It is not shown again."
                    </p>
                }
            })}
            {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
        </li>
    }
}
