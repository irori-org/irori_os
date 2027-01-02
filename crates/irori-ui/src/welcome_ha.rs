//! The welcome's "Connect to Home Assistant" step: a trial of Irori on a home that Home
//! Assistant already runs, set up in one go.
//!
//! Given Home Assistant's address and a long-lived access token, this installs the Home
//! Assistant extension, saves its settings, waits for it to read Home Assistant, brings over
//! its floors and rooms, and adds every device it found. It does it all with the calls the
//! rest of the page already makes (install, settings, the layout offer, Add all), so nothing
//! here is new to the server, and a home that never picks this step never runs any of it.
//!
//! Home Assistant is only read, as the extension does; the commands are the extension's, and
//! stay on unless "Only look" is ticked.

use std::time::Duration;

use irori_types::SuggestedLayout;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api::{self, Home};

/// The extension's id.
const ID: &str = "homeassistant";
/// How often the extension's state is read while it connects.
const POLL: Duration = Duration::from_millis(1500);
/// How long it gets to read Home Assistant before the step says it hasn't.
const CONNECT_FOR: Duration = Duration::from_secs(60);
/// What it says when the address is the kind of one Home Assistant answers at on most homes.
pub const ADDRESS_HINT: &str = "http://homeassistant.local:8123";
/// Said under an `http://` address, as the extension's own settings page says it.
const NOT_ENCRYPTED: &str = "Not encrypted: the administrator access token is sent unencrypted on the local network. Use https:// if Home Assistant has a certificate.";

/// How long the extension's install is waited for, when another try started it.
const INSTALL_FOR: Duration = Duration::from_secs(600);
/// How long the extension gets to start again with the new settings.
const RESTART_FOR: Duration = Duration::from_secs(6);

/// What came of it, for the last step to say back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brought {
    pub devices: usize,
    pub rooms: usize,
    /// What the extension said it left out, such as entities over its limit.
    pub left_out: Option<String>,
}

/// What the extension is doing, read from the home.
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    /// Not there yet, or still trying; `why` is what it last said it was waiting for.
    Connecting { why: Option<String> },
    /// It can't go on until the owner does something: its message says what.
    Stuck(String),
    /// It is running: how many devices it holds, the rooms it proposes, and what it says it
    /// left out. Until it has read Home Assistant it holds nothing, so "nothing yet" and "an
    /// empty Home Assistant" look the same here; the step tells them apart by waiting.
    Running {
        held: usize,
        layout: Option<SuggestedLayout>,
        left_out: Option<String>,
    },
}

/// Reads how the extension is faring from the home.
pub fn read(home: &Home) -> Reading {
    let Some((_, extension)) = home.extensions.iter().find(|(id, _)| id.as_str() == ID) else {
        return Reading::Connecting { why: None };
    };
    // A token with too few rights signs in and then can't read the registries: the extension
    // asks for another token, and nothing changes until the owner gives one. What it waits
    // for without asking for a secret (more entities than it brings over) doesn't stop it.
    if let Some(waiting) = extension.waiting.iter().find(|w| w.secret.is_some()) {
        return Reading::Stuck(waiting.reason.clone());
    }
    match extension.state.as_str() {
        "running" => {
            let notes: Vec<&str> = extension
                .waiting
                .iter()
                .map(|w| w.reason.as_str())
                .collect();
            Reading::Running {
                held: home.held.iter().filter(|h| h.protocol == ID).count(),
                layout: extension
                    .suggested_layout
                    .clone()
                    .filter(|layout| !layout.is_empty()),
                left_out: (!notes.is_empty()).then(|| notes.join(" ")),
            }
        }
        "failed" => Reading::Stuck(
            extension
                .reason
                .clone()
                .unwrap_or_else(|| "The Home Assistant extension stopped.".to_owned()),
        ),
        _ => Reading::Connecting {
            why: extension.reason.clone(),
        },
    }
}

/// Whether the extension is in the home, and how many times it has started.
fn starts(home: &Home) -> Option<u64> {
    home.extensions
        .iter()
        .find(|(id, _)| id.as_str() == ID)
        .map(|(_, extension)| extension.starts)
}

/// The rooms the Home Assistant devices ended up in, after they were added.
pub fn brought(home: &Home, left_out: Option<String>) -> Brought {
    let mut rooms = std::collections::BTreeSet::new();
    let mut devices = 0;
    for device in home.devices.iter().filter(|d| d.protocol.as_str() == ID) {
        devices += 1;
        if let Some(area) = &device.area_id {
            rooms.insert(area.clone());
        }
    }
    Brought {
        devices,
        rooms: rooms.len(),
        left_out,
    }
}

/// "12 devices in 4 rooms", "1 device".
pub fn said(brought: &Brought) -> String {
    let devices = match brought.devices {
        1 => "1 device".to_owned(),
        n => format!("{n} devices"),
    };
    match brought.rooms {
        0 => devices,
        1 => format!("{devices} in 1 room"),
        n => format!("{devices} in {n} rooms"),
    }
}

/// The settings to save: the address and the token, and commands off when "Only look" is
/// ticked. Left unticked, `commands` isn't sent: a new extension has them on, and one whose
/// owner turned them off keeps them off.
pub fn settings(
    url: &str,
    token: &str,
    only_look: bool,
) -> serde_json::Map<String, serde_json::Value> {
    let mut settings = serde_json::Map::new();
    settings.insert("url".into(), url.trim().into());
    settings.insert("token".into(), token.trim().into());
    if only_look {
        settings.insert("commands".into(), false.into());
    }
    settings
}

#[component]
pub fn ConnectHomeAssistant(
    /// Leaves the step: with what was brought over, or without when it was skipped.
    done: Callback<Option<Brought>>,
) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let url = RwSignal::new(String::new());
    let token = RwSignal::new(String::new());
    let only_look = RwSignal::new(false);
    // What it is doing now, in a sentence, while it works.
    let working = RwSignal::new(None::<String>);
    // What it is waiting for from Home Assistant, shown under that.
    let waiting_for = RwSignal::new(None::<String>);
    let trouble = RwSignal::new(None::<String>);
    // Counts tries, so one that was given up on stops when the next begins.
    let attempt = RwSignal::new(0u32);
    // Whether this step installed the extension, so skipping takes it away again.
    let installed_here = RwSignal::new(false);

    let connect = move || {
        if working.get_untracked().is_some() {
            return;
        }
        let (address, secret) = (url.get_untracked(), token.get_untracked());
        if address.trim().is_empty() || secret.trim().is_empty() {
            return trouble.set(Some(
                "Home Assistant's address and an access token are both needed.".to_owned(),
            ));
        }
        let this = attempt.get_untracked() + 1;
        attempt.set(this);
        let only = only_look.get_untracked();
        trouble.set(None);
        waiting_for.set(None);
        working.set(Some("Reading the home…".to_owned()));
        spawn_local(async move {
            // Checked after every wait: a try that was stopped, or replaced by the next one,
            // writes nothing more to the form and adds nothing to the home.
            let still_here = move || attempt.try_get_untracked() == Some(this);
            let say = move |what: &str| {
                if still_here() {
                    let _ = working.try_set(Some(what.to_owned()));
                }
            };
            let stop = move |why: String| {
                if still_here() {
                    let _ = trouble.try_set(Some(why));
                    let _ = working.try_set(None);
                }
            };
            let extension = irori_types::ExtensionId::try_from(ID).expect("a valid id");

            // Installed, by this try or another (a try that was stopped keeps installing):
            // wait until the home has it, since its settings can't be saved before.
            let mut asked = false;
            let mut waited = Duration::ZERO;
            let before = loop {
                let home = match api::fetch_home().await {
                    Ok(home) => home,
                    Err(why) => return stop(why),
                };
                if !still_here() {
                    return;
                }
                if let Some(before) = starts(&home) {
                    break before;
                }
                if waited >= INSTALL_FOR {
                    return stop(
                        "The Home Assistant extension did not finish installing. See the \
                         Extensions page for the cause, then try again."
                            .to_owned(),
                    );
                }
                if !asked {
                    say(
                        "Installing the Home Assistant extension. The first installation can take \
                         a few minutes.",
                    );
                    match api::install_extension(ID, false, false, None, None).await {
                        Ok(()) => {
                            let _ = installed_here.try_set(true);
                            asked = true;
                        }
                        // Another try is installing it: ask again after a wait, in case
                        // that one failed.
                        Err(refused) if refused.underway.is_some() => {
                            let _ = installed_here.try_set(true);
                        }
                        Err(refused) => {
                            // "Already installed": the next look finds it.
                            asked = true;
                            if !refused.error.contains("already installed") {
                                return stop(refused.error);
                            }
                        }
                    }
                    if !still_here() {
                        return;
                    }
                }
                gloo_timers::future::sleep(Duration::from_secs(2)).await;
                waited += Duration::from_secs(2);
            };

            say("Signing in to Home Assistant…");
            if let Err(why) =
                api::set_extension_settings(ID, &settings(&address, &secret, only)).await
            {
                return stop(why);
            }
            // What it said before it started again with these settings is out of date.
            // Settings that didn't change don't restart it, so this waits only so long.
            let mut waited = Duration::ZERO;
            while waited < RESTART_FOR {
                gloo_timers::future::sleep(Duration::from_millis(500)).await;
                waited += Duration::from_millis(500);
                if !still_here() {
                    return;
                }
                if let Ok(home) = api::fetch_home().await
                    && starts(&home).is_some_and(|now| now > before)
                {
                    break;
                }
            }

            let mut waited = Duration::ZERO;
            let mut settled = 0u32;
            let mut seen = None::<usize>;
            let found = loop {
                let home = match api::fetch_home().await {
                    Ok(home) => home,
                    Err(why) => return stop(why),
                };
                if !still_here() {
                    return;
                }
                match read(&home) {
                    Reading::Stuck(why) => return stop(why),
                    Reading::Connecting { why } => {
                        let _ = waiting_for.try_set(why);
                        settled = 0;
                        seen = None;
                    }
                    Reading::Running {
                        held,
                        layout,
                        left_out,
                    } => {
                        let _ = waiting_for.try_set(None);
                        say("Reading your Home Assistant…");
                        // It describes its devices over a few moments: it's all there once
                        // the count has stopped moving. It is "running" from the moment it
                        // starts, before it has reached Home Assistant, so nothing found is
                        // only believed once it has had all the time a connection gets.
                        settled = if seen == Some(held) { settled + 1 } else { 0 };
                        seen = Some(held);
                        if settled >= 2 && (held > 0 || layout.is_some() || waited >= CONNECT_FOR) {
                            break (held, layout, left_out);
                        }
                    }
                }
                if waited >= CONNECT_FOR {
                    let why = waiting_for
                        .try_get_untracked()
                        .flatten()
                        .unwrap_or_else(|| "Home Assistant did not respond in time.".to_owned());
                    let stop_mark = if why.ends_with(['.', '!', '?']) {
                        ""
                    } else {
                        "."
                    };
                    return stop(format!(
                        "Could not connect to Home Assistant: {why}{stop_mark} Check the address, \
                         the token and that Home Assistant is running."
                    ));
                }
                gloo_timers::future::sleep(POLL).await;
                waited += POLL;
            };

            let (held, layout, left_out) = found;
            // The rooms first, so each device is added into its own.
            if let Some(layout) = layout {
                say("Bringing over your rooms and floors…");
                let accepted = api::accept_layout(&extension, &layout).await;
                if !still_here() {
                    return;
                }
                if let Err(why) = accepted {
                    return stop(format!("Could not import the rooms: {why}"));
                }
            }
            if held > 0 {
                say("Adding your devices…");
                let added = api::add_found_devices(&extension, None).await;
                if !still_here() {
                    return;
                }
                if let Err(why) = added {
                    return stop(format!("Could not add the devices: {why}"));
                }
            }
            crate::reload(live).await;
            if !still_here() {
                return;
            }
            let result = live.home.with_untracked(|home| brought(home, left_out));
            let _ = token.try_set(String::new());
            let _ = working.try_set(None);
            done.run(Some(result));
        });
    };

    let cancel = move |_| {
        // Whatever is under way gives up at its next look.
        attempt.update(|n| *n += 1);
        working.set(None);
        waiting_for.set(None);
    };

    // Skipping after this step installed the extension takes it away again, with the address
    // and the token: otherwise it would keep trying Home Assistant in a home that said no.
    let skip = move |_| {
        if !installed_here.get_untracked() {
            return done.run(None);
        }
        attempt.update(|n| *n += 1);
        trouble.set(None);
        working.set(Some("Removing the Home Assistant extension…".to_owned()));
        spawn_local(async move {
            // A new address takes the token tied to the old one with it.
            let mut forget = serde_json::Map::new();
            forget.insert("url".into(), "".into());
            let _ = api::set_extension_settings(ID, &forget).await;
            // Nothing was switched off yet, so there is nothing to undo: no need to force it.
            match api::uninstall_extension(ID, false, false).await {
                Ok(()) => {
                    let _ = installed_here.try_set(false);
                    let _ = working.try_set(None);
                    done.run(None);
                }
                Err(refused) => {
                    let _ = working.try_set(None);
                    let _ = trouble.try_set(Some(format!(
                        "Could not remove the Home Assistant extension: {}. Remove it from the \
                         Extensions page.",
                        refused.error
                    )));
                }
            }
        });
    };

    view! {
        <form
            class="welcome-step add-step"
            on:submit=move |event| {
                event.prevent_default();
                connect();
            }
        >
            <h1>"Connect to Home Assistant"</h1>
            <p class="welcome-lede">
                "Use IroriOS with an existing Home Assistant installation. Its devices, rooms and \
                 floors are imported, and Home Assistant continues to control them. The Home \
                 Assistant configuration is not changed."
            </p>
            <label class="settings-field">
                "Home Assistant's address"
                <input
                    type="text"
                    inputmode="url"
                    autocomplete="off"
                    autocapitalize="off"
                    spellcheck="false"
                    placeholder=ADDRESS_HINT
                    disabled=move || working.with(Option::is_some)
                    prop:value=move || url.get()
                    on:input=move |event| url.set(event_target_value(&event))
                />
            </label>
            {move || url.with(|url| url.trim_start().starts_with("http://")).then(|| view! {
                <p class="muted small">{NOT_ENCRYPTED}</p>
            })}
            <label class="settings-field">
                "A long-lived access token"
                <input
                    type="password"
                    autocomplete="off"
                    spellcheck="false"
                    disabled=move || working.with(Option::is_some)
                    prop:value=move || token.get()
                    on:input=move |event| token.set(event_target_value(&event))
                />
            </label>
            <p class="muted small">
                "In Home Assistant, signed in as an administrator, open your profile, then \
                 Security, then Long-lived access tokens, then Create token. Only an \
                 administrator token can read devices and rooms."
            </p>
            <label class="pick-all" style="white-space: normal">
                <input
                    type="checkbox"
                    disabled=move || working.with(Option::is_some)
                    prop:checked=move || only_look.get()
                    on:change=move |event| only_look.set(event_target_checked(&event))
                />
                " Read-only: IroriOS does not control anything in Home Assistant"
            </label>
            {move || working.get().map(|what| view! {
                <p class="muted small" role="status">
                    {what}
                    {move || waiting_for.get().map(|why| format!(" ({why})"))}
                </p>
            })}
            {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
            <div class="welcome-actions">
                {move || if working.with(Option::is_some) {
                    view! {
                        <button type="button" class="welcome-later" on:click=cancel>
                            "Stop and change it"
                        </button>
                    }
                    .into_any()
                } else {
                    view! {
                        <button
                            type="button"
                            class="welcome-later"
                            on:click=skip
                        >
                            {move || if installed_here.get() {
                                "Skip and remove it"
                            } else {
                                "Skip for now"
                            }}
                        </button>
                        <button type="submit" class="welcome-next">"Connect"</button>
                    }
                    .into_any()
                }}
            </div>
        </form>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_says_what_came_over() {
        let said = |devices, rooms| {
            said(&Brought {
                devices,
                rooms,
                left_out: None,
            })
        };
        assert_eq!(said(12, 4), "12 devices in 4 rooms");
        assert_eq!(said(1, 1), "1 device in 1 room");
        assert_eq!(said(3, 0), "3 devices");
    }

    #[test]
    fn it_saves_what_was_typed_without_stray_spaces() {
        let saved = settings(" http://ha.local:8123 ", " abc ", true);
        assert_eq!(saved["url"], "http://ha.local:8123");
        assert_eq!(saved["token"], "abc");
        assert_eq!(saved["commands"], false);
        // Unticked, it leaves commands as the extension has them.
        assert!(!settings("a", "b", false).contains_key("commands"));
    }

    #[test]
    fn before_the_extension_is_there_it_is_connecting() {
        assert_eq!(read(&Home::default()), Reading::Connecting { why: None });
    }

    fn running_home(waiting: Vec<irori_types::Waiting>) -> Home {
        let extension: api::Extension = serde_json::from_value(serde_json::json!({
            "state": "running",
            "starts": 1,
        }))
        .expect("an extension");
        let mut home = Home::default();
        home.extensions.insert(
            irori_types::ExtensionId::try_from(ID).expect("an id"),
            api::Extension {
                waiting,
                ..extension
            },
        );
        home
    }

    fn waiting(id: &str, reason: &str, secret: bool) -> irori_types::Waiting {
        serde_json::from_value(serde_json::json!({
            "unique_id": id,
            "name": "Home Assistant",
            "reason": reason,
            "secret": secret.then(|| serde_json::json!({"path": ["token"], "label": "Access token"})),
        }))
        .expect("a waiting item")
    }

    /// Over the entity limit, the bridge runs and says so; that isn't a reason to stop.
    #[test]
    fn more_entities_than_it_brings_is_not_stuck() {
        let home = running_home(vec![waiting(
            "homeassistant-over-limit",
            "12 more entities qualify than the 2000 this extension brings over.",
            false,
        )]);
        assert_eq!(
            read(&home),
            Reading::Running {
                held: 0,
                layout: None,
                left_out: Some(
                    "12 more entities qualify than the 2000 this extension brings over.".to_owned()
                ),
            }
        );
    }

    #[test]
    fn a_token_without_rights_is_stuck_with_the_reason() {
        let home = running_home(vec![waiting(
            "homeassistant-not-admin",
            "This access token's user is not an administrator.",
            true,
        )]);
        assert_eq!(
            read(&home),
            Reading::Stuck("This access token's user is not an administrator.".to_owned())
        );
        assert_eq!(starts(&home), Some(1));
        assert_eq!(starts(&Home::default()), None);
    }
}
