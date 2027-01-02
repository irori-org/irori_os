//! The welcome: the first time IroriOS is opened, it asks who you are and where the home is.
//!
//! It is how a home gets its owner. A home is reached from more than the room it is in, so the
//! owner has a password and the welcome doesn't end without one; until then the page is the
//! welcome. The time zone is asked next and is filled in already. Both are in Settings after.
//!
//! Four steps, moving the way the Add device window's steps do: the one being left slides
//! away and the next comes in from the side it's going to.

use irori_types::HomeSettings;
use leptos::ev;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api;
use crate::place::{Place, PlacePicker};
use crate::transition;
use crate::users::password_trouble;

/// The steps, in order. What each is called is what the dots along the bottom are read as.
const STEPS: [&str; 4] = ["Welcome", "You", "Time zone", "Done"];

/// The step that connects to Home Assistant. It is reached only by choosing to, and sits
/// between the time zone and the end, so the dots grow by one then and not otherwise.
const HOME_ASSISTANT: usize = 5;

/// Where step `step` is among the dots: unchanged unless Home Assistant is being connected, when
/// its own step comes before the last.
fn place_of(step: usize, connecting: bool) -> usize {
    match (connecting, step) {
        (true, HOME_ASSISTANT) => 3,
        (true, 3) => 4,
        _ => step,
    }
}

/// The dots' names and the step each stands for.
fn dots(connecting: bool) -> Vec<(usize, &'static str)> {
    let mut dots: Vec<(usize, &'static str)> = STEPS.iter().copied().enumerate().collect();
    if connecting {
        dots.insert(3, (HOME_ASSISTANT, "Home Assistant"));
    }
    dots
}

/// Whether the welcome is on show. Set by the page as it boots, and by Settings to open it
/// again.
#[derive(Debug, Clone, Copy)]
pub struct Showing(pub RwSignal<bool>);

#[component]
pub fn Welcome() -> impl IntoView {
    let Showing(showing) = expect_context::<Showing>();
    let crate::Session(session) = expect_context::<crate::Session>();
    let Place(saved) = expect_context::<Place>();
    let crate::users::People(people) = expect_context::<crate::users::People>();

    let step = RwSignal::new(0usize);
    // Whether Home Assistant was chosen on the first step.
    let connecting = RwSignal::new(false);
    let go = move |to: usize| {
        // By the dots and not the numbers: Home Assistant's step comes before the last.
        let connecting = connecting.get_untracked();
        let forward = place_of(to, connecting) > place_of(step.get_untracked(), connecting);
        transition::around(transition::step(forward), move || step.set(to));
    };
    let trouble = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);

    // A home from before passwords were needed may already have its owner: their name is
    // there to keep or change.
    let name = RwSignal::new(session.with_untracked(|session| {
        session
            .as_ref()
            .and_then(|session| session.user.as_ref())
            .map(|user| user.name.as_str().to_owned())
            .unwrap_or_default()
    }));
    let (password, again) = (RwSignal::new(String::new()), RwSignal::new(String::new()));
    let draft = RwSignal::new(saved.get_untracked().unwrap_or_default());
    // What was set on the way, for the last step to say back.
    let made = RwSignal::new(None::<String>);
    let placed = RwSignal::new(None::<HomeSettings>);
    // What came of connecting to Home Assistant.
    let brought = RwSignal::new(None::<crate::welcome_ha::Brought>);
    // Somebody is already the owner when the welcome is opened again from Settings.
    let has_owner = move || session.with(|s| s.as_ref().is_some_and(|s| s.setup.owner));

    let close = move || {
        showing.set(false);
        crate::users::refresh(people, session);
    };
    let you = move |event: ev::SubmitEvent| {
        event.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let typed = match crate::users::name_of(&name.get_untracked()) {
            Ok(name) => name,
            Err(why) => return trouble.set(Some(why)),
        };
        let secret = password.get_untracked();
        if let Some(why) = password_trouble(&secret, &again.get_untracked(), true) {
            return trouble.set(Some(why.to_owned()));
        }
        busy.set(true);
        trouble.set(None);
        spawn_local(async move {
            match api::set_up(&typed, &secret).await {
                Ok(now) => {
                    session.set(Some(now));
                    made.set(Some(typed.as_str().to_owned()));
                    go(2);
                }
                Err(why) => trouble.set(Some(why)),
            }
            busy.set(false);
        });
    };

    let home = move |_| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        trouble.set(None);
        let wanted = draft.get_untracked();
        spawn_local(async move {
            match api::save_place(&wanted).await {
                Ok(kept) => {
                    saved.set(Some(kept.clone()));
                    placed.set(Some(kept));
                    go(if connecting.try_get_untracked() == Some(true) {
                        HOME_ASSISTANT
                    } else {
                        3
                    });
                }
                Err(why) => trouble.set(Some(why)),
            }
            busy.set(false);
        });
    };

    let finish = move |_| close();

    // A home with no owner asks first for the code it printed where it was started: the page
    // has nothing to show until it is given.
    let needs_code = move || session.with(|s| s.as_ref().is_some_and(|s| s.code));

    let body = move || {
        if needs_code() {
            return view! { <SetupCode /> }.into_any();
        }
        match step.get() {
        0 => view! {
            <div class="welcome-step add-step welcome-hello">
                <span class="start-box welcome-mark" aria-hidden="true">
                    <span class="start-ember"></span>
                </span>
                <h1>"Welcome to IroriOS"</h1>
                <p class="welcome-lede">
                    "Before you start, create an owner account and set the home's time zone."
                </p>
                <div class="welcome-actions">
                    <button
                        type="button"
                        class="welcome-next"
                        on:click=move |_| go(if has_owner() { 2 } else { 1 })
                    >
                        "Set it up"
                    </button>
                    // A home that already runs on Home Assistant can be tried from it: its
                    // devices and rooms come over once the owner and the time zone are set.
                    <button
                        type="button"
                        class="welcome-later"
                        on:click=move |_| {
                            connecting.set(true);
                            go(if has_owner() { 2 } else { 1 });
                        }
                    >
                        "Connect to Home Assistant"
                    </button>
                    // A home that is being moved or rebuilt brings its past with it.
                    {move || (!has_owner()).then(|| view! {
                        <button type="button" class="welcome-later" on:click=move |_| go(4)>
                            "Restore from a backup"
                        </button>
                    })}
                </div>
            </div>
        }
        .into_any(),
        HOME_ASSISTANT => view! {
            <crate::welcome_ha::ConnectHomeAssistant done=Callback::new(move |result| {
                brought.set(result);
                go(3);
            }) />
        }
        .into_any(),
        4 => view! { <RestoreFirst back=Callback::new(move |()| go(0)) /> }.into_any(),
        1 => view! {
            <form class="welcome-step add-step" on:submit=you>
                <h1>"Owner account"</h1>
                <p class="welcome-lede">
                    "The owner can change the home's configuration and add other users."
                </p>
                <label class="settings-field">
                    "Your name"
                    <input
                        type="text"
                        autocomplete="name"
                        autofocus
                        prop:value=move || name.get()
                        on:input=move |event| name.set(event_target_value(&event))
                    />
                </label>
                <label class="settings-field">
                    "A password"
                    <input
                        type="password"
                        autocomplete="new-password"
                        prop:value=move || password.get()
                        on:input=move |event| password.set(event_target_value(&event))
                    />
                </label>
                // Folded away until there is a password to repeat.
                <div class="drawer" class:open=move || !password.with(String::is_empty)
                    inert=move || password.with(String::is_empty).then_some("")>
                    <div class="drawer-inner">
                        <label class="settings-field">
                            "Again, to be sure"
                            <input
                                type="password"
                                autocomplete="new-password"
                                prop:value=move || again.get()
                                on:input=move |event| again.set(event_target_value(&event))
                            />
                        </label>
                    </div>
                </div>
                <p class="muted small">
                    "IroriOS requires sign-in from every address. At least 8 characters. A \
                     forgotten password cannot be recovered from this page; reset it from the \
                     files on the machine."
                </p>
                {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
                <div class="welcome-actions">
                    <button type="submit" class="welcome-next" disabled=move || busy.get()>
                        "Continue"
                    </button>
                </div>
            </form>
        }
        .into_any(),
        2 => view! {
            <div class="welcome-step add-step welcome-wide">
                <h1>"Time zone"</h1>
                <p class="welcome-lede">
                    "Automations use the home's time zone. The map location is optional and is \
                     used to calculate sunrise and sunset."
                </p>
                <PlacePicker draft=draft />
                {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
                <div class="welcome-actions">
                    // No Skip here: the zone is filled in from this browser, so going on costs
                    // nothing, and the map above it can simply be left alone.
                    <button
                        type="button"
                        class="welcome-next"
                        disabled=move || busy.get() || draft.with(|draft| draft.time_zone.is_none())
                        on:click=home
                    >
                        "Continue"
                    </button>
                </div>
            </div>
        }
        .into_any(),
        _ => view! {
            <div class="welcome-step add-step welcome-hello">
                <svg class="welcome-check" viewBox="0 0 48 48" aria-hidden="true">
                    <circle cx="24" cy="24" r="21" pathLength="1" />
                    <path d="M14 25 21.5 32.5 35 17" pathLength="1" />
                </svg>
                <h1>
                    {move || match made.get() {
                        Some(name) => format!("Setup complete, {name}"),
                        None => "Setup complete".to_owned(),
                    }}
                </h1>
                <ul class="welcome-said">
                    <li>
                        {move || match made.get() {
                            Some(_) => "You are the owner, and sign-in is required.",
                            None => "The home already has its owner.",
                        }}
                    </li>
                    <li>
                        {move || match placed.get() {
                            Some(home) => format!("The home is at {}.", crate::place::summary(&home)),
                            None => "No time zone is set, so time-based automations cannot run \
                             yet."
                                .to_owned(),
                        }}
                    </li>
                </ul>
                {move || brought.get().map(|brought| view! {
                    <ul class="welcome-said">
                        <li>
                            {format!(
                                "Home Assistant's {} came over.",
                                crate::welcome_ha::said(&brought)
                            )}
                        </li>
                        {brought.left_out.clone().map(|note| view! { <li>{note}</li> })}
                    </ul>
                })}
                <p class="muted small">"Both are in Settings, under Users and Location and time zone."</p>
                <div class="welcome-actions">
                    <button type="button" class="welcome-next" on:click=finish>"Open IroriOS"</button>
                </div>
            </div>
        }
        .into_any(),
    }
    };

    view! {
        <div class="welcome" role="dialog" aria-modal="true" aria-label="Welcome to IroriOS">
            <div class="welcome-card">
                {body}
                <ol class="welcome-dots" aria-label="Steps">
                    {move || dots(connecting.get())
                        .into_iter()
                        .map(|(i, name)| view! {
                            <li
                                class:here=move || step.get() == i
                                class:past=move || {
                                    let connecting = connecting.get();
                                    place_of(step.get(), connecting) > place_of(i, connecting)
                                }
                                aria-current=move || (step.get() == i).then_some("step")
                            >
                                <span class="visually-hidden">{name}</span>
                            </li>
                        })
                        .collect_view()}
                </ol>
            </div>
        </div>
    }
}

/// The first step of a home with no owner: the code it printed where it was started. Only the
/// person who started Irori has it, so a web page that reaches this server can't set it up.
#[component]
fn SetupCode() -> impl IntoView {
    let code = RwSignal::new(String::new());
    let trouble = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    // A page at another address can show this same step and ask for the code; the address is
    // what tells them apart.
    let here = window().location().host().unwrap_or_default();
    let give = move |event: ev::SubmitEvent| {
        event.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let typed = code.get_untracked();
        if typed.trim().is_empty() {
            return trouble.set(Some("Type the code first.".to_owned()));
        }
        busy.set(true);
        trouble.set(None);
        spawn_local(async move {
            match api::give_setup_code(&typed).await {
                // Everything the page holds was refused until now: start it again, with the code.
                Ok(()) => {
                    let _ = window().location().reload();
                }
                Err(why) => {
                    trouble.set(Some(why));
                    busy.set(false);
                }
            }
        });
    };
    view! {
        <form class="welcome-step add-step welcome-hello" on:submit=give>
            <span class="start-box welcome-mark" aria-hidden="true">
                <span class="start-ember"></span>
            </span>
            <h1>"Welcome to IroriOS"</h1>
            <p class="welcome-lede">
                "Enter the setup code. IroriOS printed it at startup: in the terminal, in its \
                 log, or in the setup.code file in its data folder."
            </p>
            <label class="settings-field">
                "Setup code"
                <input
                    type="text"
                    autocomplete="off"
                    autocapitalize="characters"
                    spellcheck="false"
                    placeholder="XXXX-XXXX-XXXX"
                    autofocus
                    prop:value=move || code.get()
                    on:input=move |event| code.set(event_target_value(&event))
                />
            </label>
            <p class="muted small">
                "The code prevents other people and other web pages from setting up the home \
                 first. This page is at "
                <strong>{here}</strong>
                ": type the code only if that is the address you opened IroriOS at."
            </p>
            {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
            <div class="welcome-actions">
                <button type="submit" class="welcome-next" disabled=move || busy.get()>
                    "Continue"
                </button>
            </div>
        </form>
    }
}

/// The sign-in page: a home that asks who is there, and a browser that hasn't said.
///
/// A name and a password, both typed. The page doesn't say who lives here: a home may be
/// reached from further away than its own network.
#[component]
pub fn SignIn() -> impl IntoView {
    let crate::Session(session) = expect_context::<crate::Session>();
    let who = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let trouble = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    // Flips on each wrong try, so the field shakes each time and not only the first.
    let wrong = RwSignal::new(0u32);

    let enter = move |event: ev::SubmitEvent| {
        event.prevent_default();
        let user = who.get_untracked().trim().to_owned();
        if user.is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        trouble.set(None);
        let typed = password.get_untracked();
        spawn_local(async move {
            match api::sign_in(&user, &typed).await {
                Ok(now) => session.set(Some(now)),
                Err(why) => {
                    trouble.set(Some(why));
                    password.set(String::new());
                    wrong.update(|wrong| *wrong += 1);
                }
            }
            let _ = busy.try_set(false);
        });
    };

    view! {
        <div class="welcome signin">
            <form class="welcome-card" on:submit=enter>
                <div class="welcome-step welcome-hello">
                    <span class="start-box welcome-mark" aria-hidden="true">
                        <span class="start-ember"></span>
                    </span>
                    <h1>"Who is there?"</h1>
                    <label class="settings-field signin-password">
                        "Your name"
                        <input
                            type="text"
                            autocomplete="username"
                            autocapitalize="words"
                            autofocus
                            prop:value=move || who.get()
                            on:input=move |event| who.set(event_target_value(&event))
                        />
                    </label>
                    <label
                        class="settings-field signin-password"
                        class:wrong-a=move || !wrong.get().is_multiple_of(2)
                        class:wrong-b={move || wrong.get() != 0 && wrong.get().is_multiple_of(2)}
                    >
                        "Password"
                        <input
                            type="password"
                            autocomplete="current-password"
                            autofocus
                            prop:value=move || password.get()
                            on:input=move |event| password.set(event_target_value(&event))
                        />
                    </label>
                    {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
                    <div class="welcome-actions">
                        <button type="submit" class="welcome-next" disabled=move || busy.get()>
                            {move || if busy.get() { "Checking…" } else { "Come in" }}
                        </button>
                    </div>
                </div>
            </form>
        </div>
    }
}

/// Instead of setting up: upload a backup and restore it. The home has no owner yet, so
/// this is open the way setting up is; once restored, the people in the backup are the ones
/// who sign in.
#[component]
fn RestoreFirst(back: Callback<()>) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let name = RwSignal::new(None::<String>);
    let key = RwSignal::new(String::new());
    let checked = RwSignal::new(None::<api::BackupVerified>);
    let trouble = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let restarting = RwSignal::new(false);
    let from = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        let (Some(from), Some(health)) = (from.get(), live.health.get()) else {
            return;
        };
        if health.boot_id != from {
            let _ = window().location().reload();
        }
    });

    let picked = move |event: ev::Event| {
        use web_sys::wasm_bindgen::JsCast as _;
        let Some(input) = event
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
        else {
            return;
        };
        let Some(file) = input.files().and_then(|files| files.get(0)) else {
            return;
        };
        busy.set(true);
        trouble.set(None);
        checked.set(None);
        spawn_local(async move {
            match api::upload_backup(file, true).await {
                Ok(sent) => name.set(Some(sent)),
                Err(why) => trouble.set(Some(why)),
            }
            busy.set(false);
        });
    };
    let check = move |_| {
        let Some(sent) = name.get_untracked() else {
            return;
        };
        busy.set(true);
        trouble.set(None);
        let typed = key.get_untracked();
        spawn_local(async move {
            match api::setup_verify_backup(&sent, &typed).await {
                Ok(verified) => checked.set(Some(verified)),
                Err(why) => {
                    checked.set(None);
                    trouble.set(Some(why));
                }
            }
            busy.set(false);
        });
    };
    let restore = move |_| {
        let (Some(sent), Some(boot)) = (
            name.get_untracked(),
            live.health.get_untracked().map(|h| h.boot_id),
        ) else {
            return;
        };
        busy.set(true);
        trouble.set(None);
        let typed = key.get_untracked();
        spawn_local(async move {
            match api::setup_restore_backup(&sent, &typed).await {
                Ok(_) => {
                    restarting.set(true);
                    from.set(Some(boot));
                }
                Err(why) => {
                    trouble.set(Some(why));
                    busy.set(false);
                }
            }
        });
    };

    view! {
        <div class="welcome-step add-step">
            <h1>"Restore a backup"</h1>
            <p class="welcome-lede">
                "Upload a backup file. IroriOS verifies it, restores the home and restarts. Then \
                 sign in with a user name and password from the backup."
            </p>
            <label class="press backup-upload" class:disabled=move || busy.get() || restarting.get()>
                {move || match name.get() {
                    Some(sent) => format!("Uploaded: {sent}. Choose a different file…"),
                    None => "Choose backup file…".to_owned(),
                }}
                <input type="file" hidden accept=".gz,.enc,application/gzip"
                    disabled=move || busy.get() || restarting.get() on:change=picked />
            </label>
            {move || name.get().map(|_| view! {
                <label class="settings-field">
                    "Recovery key (if the backup is encrypted)"
                    <input type="text" autocomplete="off" spellcheck="false"
                        placeholder="XXXXX-XXXXX-XXXXX-XXXXX-XXXXX"
                        prop:value=move || key.get()
                        on:input=move |e| { key.set(event_target_value(&e)); checked.set(None); } />
                </label>
            })}
            {move || checked.get().map(|v| view! {
                <div class="backup-checked" role="status">
                    <p>
                        "Backup is valid. Made by Irori "{v.manifest.irori_version.clone()}" on "
                        {crate::backups::when(&v.manifest.created_at)}", "{v.files}" files."
                    </p>
                    {v.warnings.iter().map(|w| view! { <p class="muted small">"Note: "{w.clone()}</p> }).collect_view()}
                </div>
            })}
            {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
            <div class="welcome-actions">
                <button type="button" class="welcome-later" disabled=move || restarting.get()
                    on:click=move |_| back.run(())>"Back"</button>
                <button type="button" class="welcome-later"
                    disabled=move || busy.get() || name.get().is_none() on:click=check>
                    "Verify"
                </button>
                <button type="button" class="welcome-next"
                    disabled=move || busy.get() || name.get().is_none() on:click=restore>
                    {move || if restarting.get() { "Restarting…" } else { "Restore and restart" }}
                </button>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home that doesn't choose Home Assistant has the four steps it always had.
    #[test]
    fn the_plain_welcome_keeps_its_four_steps() {
        assert_eq!(
            dots(false),
            vec![(0, "Welcome"), (1, "You"), (2, "Time zone"), (3, "Done")]
        );
        for step in 0..=4 {
            assert_eq!(place_of(step, false), step);
        }
    }

    #[test]
    fn home_assistant_comes_before_the_last_step() {
        let named = dots(true);
        assert_eq!(named.len(), 5);
        assert_eq!(named[3], (HOME_ASSISTANT, "Home Assistant"));
        assert_eq!(named[4], (3, "Done"));
        assert!(place_of(HOME_ASSISTANT, true) < place_of(3, true));
        assert!(place_of(2, true) < place_of(HOME_ASSISTANT, true));
    }
}
