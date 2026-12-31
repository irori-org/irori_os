//! Setting an extension up as one flow: the steps its manifest lists (`setup`), one under the
//! other in its settings window. The first is its settings form. The extension says which of the
//! others is to be done now (a [`Waiting`] with a `step`), and what finishes a step (a link, text
//! to copy, a field and its button) is inside that step, so nobody looks for the next thing to do
//! somewhere else. The devices it found are added at the end, in the same window.

use std::collections::BTreeMap;

use irori_types::{ExtensionId, Waiting};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;

use crate::api::{self, Extension};
use crate::devices::{ActionForm, ActionForms};
use crate::settings_form::SettingsForm;

/// How long after a save the step it finished may still be shown as the one to do: the extension
/// starts again with the new settings, and until then it says what it said before.
const RESTARTS_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

/// Where setting up stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// This step is to be done, counted from 1.
    Step(usize),
    /// The extension is starting, or has not said yet.
    Connecting,
    Done,
}

/// Where an extension's setup stands; `None` for one that lists no steps.
pub fn place(extension: &Extension) -> Option<Place> {
    if extension.setup.is_empty() {
        return None;
    }
    if extension.state == "needs_setup" {
        return Some(Place::Step(1));
    }
    let step = extension
        .waiting
        .iter()
        .filter(|item| !put_off(item))
        .filter_map(|item| item.step)
        .min();
    Some(match step {
        Some(step) => Place::Step(usize::from(step).clamp(1, extension.setup.len())),
        // An extension says what it waits for before what it can be asked to do. With neither,
        // it has only just started.
        None if extension.available_actions.is_empty() => Place::Connecting,
        None => Place::Done,
    })
}

/// Whether the person put this step off.
fn put_off(item: &Waiting) -> bool {
    item.later.as_ref().is_some_and(|later| later.chosen)
}

/// Whether the settings window shows the flow and not only the form: something is still to be done,
/// or was put off and is done from there.
pub fn shows_flow(extension: &Extension) -> bool {
    place(extension)
        .is_some_and(|place| place != Place::Done || extension.waiting.iter().any(put_off))
}

/// The title of the step to do, for an extension whose setup is not finished.
pub fn unfinished(extension: &Extension) -> Option<String> {
    match place(extension)? {
        Place::Step(step) => extension.setup.get(step - 1).cloned(),
        Place::Connecting | Place::Done => None,
    }
}

/// Why each step's button failed last, by what it is for and its action. Kept for the whole flow: a
/// step is drawn again while the extension answers, and its answer must still be there.
#[derive(Clone, Copy)]
struct Troubles(RwSignal<BTreeMap<(String, String), String>>);

/// The flow, inside the extension's settings window.
#[component]
pub fn SetupFlow(
    id: ExtensionId,
    schema: serde_json::Value,
    current: serde_json::Map<String, serde_json::Value>,
    secrets_set: Vec<String>,
    #[prop(into)] on_close: Callback<()>,
) -> impl IntoView {
    provide_context(Troubles(RwSignal::new(BTreeMap::new())));
    let live = expect_context::<crate::Live>();
    let forms = ActionForms::new();
    // Only what the flow is drawn from: a reading elsewhere in the home must not redraw it.
    let extension = {
        let id = id.clone();
        Memo::new(move |_| {
            live.home.with(|home| {
                let (_, extension) = home.extensions.iter().find(|(known, _)| **known == id)?;
                let mut extension = extension.clone();
                extension.open_actions.clear();
                extension.unmodeled.clear();
                extension.rejected_reports = 0;
                extension.dropped_reports = 0;
                Some(extension)
            })
        })
    };
    let starts = Memo::new(move |_| extension.with(|e| e.as_ref().map(|e| e.starts)));
    // The starts there were when the form was saved, until it has started again.
    let saved_at = RwSignal::new(None::<Option<u64>>);
    let at = Memo::new(move |_| {
        if saved_at.get().is_some_and(|then| then == starts.get()) {
            return Place::Connecting;
        }
        extension
            .with(|e| e.as_ref().and_then(place))
            .unwrap_or(Place::Connecting)
    });
    let titles = extension.with_untracked(|e| e.as_ref().map(|e| e.setup.clone()));
    let titles = titles.unwrap_or_default();
    // The step whose content is drawn: while it connects, the one after the form.
    let shown = Memo::new(move |_| match at.get() {
        Place::Step(step) => step,
        Place::Connecting => 2,
        Place::Done => usize::MAX,
    });
    // The form, opened again after it was done.
    let editing = RwSignal::new(false);
    let form_open = Memo::new(move |_| shown.get() == 1 || editing.get());
    let last = titles.len();
    // Whether there is an account to sign out of.
    let signs_out = Memo::new(move |_| {
        extension.with(|e| {
            e.as_ref().is_some_and(|e| {
                e.actions.iter().any(|action| {
                    action.place == irori_types::ActionPlace::Account
                        && e.available_actions.contains(&action.id)
                })
            })
        })
    });
    // What the form starts from: read again after a save.
    let saved = StoredValue::new((current, secrets_set));

    let form = {
        let id = id.clone();
        move || {
            let (current, secrets_set) = saved.get_value();
            let wanted = id.to_string();
            // The guide is for the first time: later the form is there to correct something.
            let known =
                extension.with_untracked(|e| e.as_ref().is_some_and(|e| e.state != "needs_setup"));
            view! {
                <SettingsForm
                    id=id.to_string()
                    schema=schema.clone()
                    current=current
                    secrets_set=secrets_set
                    no_guide=known
                    on_close=move || {
                        if shown.get_untracked() == 1 {
                            on_close.run(());
                        } else {
                            editing.set(false);
                        }
                    }
                    on_saved=move || {
                        saved_at.set(Some(starts.get_untracked()));
                        set_timeout(
                            move || {
                                let _ = saved_at.try_set(None);
                            },
                            RESTARTS_WITHIN,
                        );
                        editing.set(false);
                        crate::refresh(live);
                        let wanted = wanted.clone();
                        spawn_local(async move {
                            if let Ok(catalog) = api::fetch_catalog().await
                                && let Some(entry) =
                                    catalog.into_iter().find(|entry| entry.id == wanted)
                            {
                                let _ = saved.try_set_value((entry.settings, entry.secrets_set));
                            }
                        });
                    }
                />
            }
        }
    };

    let steps = titles
        .into_iter()
        .enumerate()
        .map(|(index, title)| {
            let step = index + 1;
            let here = Memo::new(move |_| shown.get() == step);
            let items = Memo::new(move |_| {
                extension.with(|e| {
                    e.iter()
                        .flat_map(|e| &e.waiting)
                        .filter(|item| item.step.map(usize::from) == Some(step))
                        .cloned()
                        .collect::<Vec<_>>()
                })
            });
            // Put off, and not the step to do for something else: named as such, not ticked.
            let waits =
                Memo::new(move |_| !here.get() && items.with(|items| items.iter().any(put_off)));
            let done = move || shown.get() > step && !waits.get();
            // Come back to after it was put off.
            let resumed = RwSignal::new(false);
            // Of several ways to do it, the one the person picked.
            let picked = RwSignal::new(None::<String>);
            let id = id.clone();
            let forms = forms.clone();
            let body = move || {
                if waits.get() && resumed.get() {
                    let items = items.get();
                    let several = items.len() > 1;
                    return items
                        .into_iter()
                        .map(|item| step_view(&id, item, several, extension, &forms, None))
                        .collect_view()
                        .into_any();
                }
                if !here.get() {
                    return ().into_any();
                }
                if at.get() == Place::Connecting {
                    return connecting(extension).into_any();
                }
                let items: Vec<_> = items.get().into_iter().filter(|item| !put_off(item)).collect();
                let (ways, items): (Vec<_>, Vec<_>) =
                    items.into_iter().partition(|item| item.alternative);
                let several = items.len() > 1;
                // The form is the step: what the extension says about it is what was wrong.
                if step == 1 {
                    return ways
                        .into_iter()
                        .chain(items)
                        .map(|item| view! { <p class="why" role="alert">{item.reason}</p> })
                        .collect_view()
                        .into_any();
                }
                // One button puts off all that the step still asks for.
                let later = ways
                    .iter()
                    .chain(&items)
                    .find_map(|item| item.later.as_ref())
                    .and_then(|later| action_of(extension, &later.action))
                    .map(|action| view! { <PlainAction id=id.clone() of="later".to_owned() action=action quiet=true /> });
                // With ways to pick from, the other items say what the step is for.
                if !ways.is_empty() {
                    let why = items
                        .iter()
                        .map(|item| crate::waiting::reason_view(&item.reason))
                        .collect_view();
                    let ways = ways_view(&id, ways, picked, extension, &forms);
                    return view! { <div class="setup-step-do">{why}</div>{ways}{later} }.into_any();
                }
                // Beside the buttons of the one thing to do, or below them all.
                let mut later = later.map(IntoAny::into_any);
                let steps = items
                    .into_iter()
                    .map(|item| {
                        let later = if several { None } else { later.take() };
                        step_view(&id, item, several, extension, &forms, later)
                    })
                    .collect_view();
                view! { {steps}{later} }.into_any()
            };
            let form = (step == 1).then(|| {
                let form = form.clone();
                move || form_open.get().then(&form)
            });
            view! {
                <li
                    class="setup-step"
                    class:done=done
                    class:here=here
                    aria-current=move || here.get().then_some("step")
                >
                    <div class="setup-step-head">
                        <span class="setup-step-mark" aria-hidden="true">
                            {move || if done() {
                                crate::icons::icon(crate::icons::Icon::Check).into_any()
                            } else {
                                step.to_string().into_any()
                            }}
                        </span>
                        <h3>{title}</h3>
                        {move || done().then(|| view! { <span class="visually-hidden">"Done"</span> })}
                        {move || waits.get().then(|| view! {
                            <span class="setup-later">"Later"</span>
                            <button
                                type="button"
                                class="quiet-button"
                                hidden=move || resumed.get()
                                on:click=move |_| resumed.set(true)
                            >
                                "Set up now"
                            </button>
                        })}
                        {(step == 1).then(|| view! {
                            <button
                                type="button"
                                class="quiet-button"
                                hidden=move || !done() || editing.get()
                                on:click=move |_| editing.set(true)
                            >
                                "Change"
                            </button>
                        })}
                    </div>
                    <div class="setup-step-body">{body}{form}</div>
                </li>
            }
        })
        .collect_view();

    view! {
        <div class="setup-flow">
            <ol class="setup-steps">{steps}</ol>
            {found(id.clone(), at, last, extension)}
            {move || signs_out.get().then(|| view! { <crate::devices::AccountActions id=id.clone() /> })}
        </div>
    }
}

/// While the extension starts: that it does, and what is wrong when it says so.
fn connecting(extension: Memo<Option<Extension>>) -> impl IntoView {
    let why = move || extension.with(|e| e.as_ref().and_then(|e| e.reason.clone()));
    let name = extension
        .with_untracked(|e| e.as_ref().map(|e| e.name.clone()))
        .unwrap_or_default();
    view! {
        <p class="setup-wait" role="status">
            <span class="join-wait" aria-hidden="true"></span>
            {format!("Connecting to {name}…")}
        </p>
        {move || why().map(|why| view! { <p class="why">{why}</p> })}
    }
}

/// The action the manifest lists under this id.
fn action_of(extension: Memo<Option<Extension>>, id: &str) -> Option<api::ProtocolActionInfo> {
    extension.with_untracked(|e| {
        let actions = &e.as_ref()?.actions;
        actions.iter().find(|known| known.id == id).cloned()
    })
}

/// The way to show of those a step can be done in: the one picked, while it can be, or the only
/// one there is.
fn way_shown<'a>(ways: &'a [Waiting], picked: Option<&str>) -> Option<&'a Waiting> {
    if let [only] = ways {
        return Some(only);
    }
    ways.iter()
        .filter(|way| way.unavailable.is_none())
        .find(|way| Some(way.unique_id.as_str()) == picked)
}

/// The ways a step can be done in, by name, and what the picked one asks for. One that cannot be
/// picked now is turned off, and says why on hover, on focus and on a tap.
fn ways_view(
    id: &ExtensionId,
    ways: Vec<Waiting>,
    picked: RwSignal<Option<String>>,
    extension: Memo<Option<Extension>>,
    forms: &ActionForms,
) -> impl IntoView + use<> {
    let picker = (ways.len() > 1).then(|| {
        let buttons = ways
            .iter()
            .map(|way| {
                let id = way.unique_id.to_string();
                let tip_id = format!("why-not-{id}");
                let off = way.unavailable.is_some();
                let pressed = {
                    let id = id.clone();
                    move || (!off && picked.with(|p| p.as_deref() == Some(&id))).to_string()
                };
                view! {
                    <span class="setup-way">
                        <button
                            type="button"
                            aria-pressed=pressed
                            aria-disabled=off.then_some("true")
                            aria-describedby=off.then(|| tip_id.clone())
                            on:click=move |_| {
                                if !off {
                                    picked.set(Some(id.clone()));
                                }
                            }
                        >
                            {way.name.to_string()}
                        </button>
                        {way.unavailable.clone().map(|why| view! {
                            <span class="setup-way-tip" role="tooltip" id=tip_id>{why}</span>
                        })}
                    </span>
                }
            })
            .collect_view();
        view! {
            <div class="choices setup-ways" role="group" aria-label="How to do this step">
                {buttons}
            </div>
        }
    });
    let id = id.clone();
    let forms = forms.clone();
    let shown = move || {
        picked
            .with(|picked| way_shown(&ways, picked.as_deref()).cloned())
            .map(|way| step_view(&id, way, false, extension, &forms, None))
    };
    view! { {picker}{shown} }
}

/// The sign-in link with this Irori's own address after its `state`, in hex. The vendor sends
/// `state` back as it is, and the page that it opens reads there where to send the person
/// (`return-page/`). A link without a `state` stays as it is.
fn with_home(url: &str, home: &str) -> String {
    let Some((page, query)) = url.split_once('?') else {
        return url.to_owned();
    };
    let query: Vec<String> = query
        .split('&')
        .map(|pair| {
            if pair.starts_with("state=") {
                let home: String = home.bytes().map(|byte| format!("{byte:02x}")).collect();
                format!("{pair}.{home}")
            } else {
                pair.to_owned()
            }
        })
        .collect();
    format!("{page}?{}", query.join("&"))
}

/// What one step asks for: what to do, then the link, the text to copy and the field or button
/// that finishes it, in that order.
fn step_view(
    id: &ExtensionId,
    item: Waiting,
    several: bool,
    extension: Memo<Option<Extension>>,
    forms: &ActionForms,
    later: Option<AnyView>,
) -> impl IntoView + use<> {
    let action = item
        .action
        .as_ref()
        .and_then(|wanted| action_of(extension, wanted));
    // With nothing to do here, the extension is busy with it itself.
    let waits = action.is_none() && item.link.is_none() && item.copy.is_none();
    let code = item
        .link
        .as_ref()
        .filter(|link| link.scan)
        .map(|link| crate::qr::view(&link.url));
    let comes_back = action.as_ref().is_some_and(|action| {
        action
            .ways
            .iter()
            .any(|way| way.fields.iter().any(|f| f.landing))
    });
    let link = item.link.map(|mut link| {
        if comes_back && let Ok(home) = window().location().origin() {
            link.url = with_home(&link.url, &home);
        }
        crate::waiting::link_view(link)
    });
    let of = item.unique_id.to_string();
    let row = |buttons: AnyView| view! { <div class="setup-buttons">{buttons}</div> }.into_any();
    // The buttons are on one line. A form keeps its own below what is to be filled in.
    let buttons = match action {
        Some(action) if !action.ways.is_empty() => {
            let state = forms.of(id, &action);
            let form = view! {
                <ActionForm id=id.clone() action=action state=state offered=true />
            };
            // The page that the link leads to finishes the step. The form is only for when it
            // does not come back.
            let form = if comes_back && link.is_some() {
                view! {
                    <details class="setup-by-hand">
                        <summary>"The page did not open Irori?"</summary>
                        {form}
                    </details>
                }
                .into_any()
            } else {
                form.into_any()
            };
            view! {
                {link.map(|link| row(link.into_any()))}
                {form}
                {later.map(row)}
            }
            .into_any()
        }
        None if link.is_none() && later.is_none() => ().into_any(),
        action => row(view! {
            {link}
            {action.map(|action| view! { <PlainAction id=id.clone() of=of action=action /> })}
            {later}
        }
        .into_any()),
    };
    view! {
        <div class="setup-step-do">
            {several.then(|| view! { <h4>{item.name.to_string()}</h4> })}
            {if waits {
                view! {
                    <p class="setup-wait" role="status">
                        <span class="join-wait" aria-hidden="true"></span>
                        {item.reason.clone()}
                    </p>
                }
                    .into_any()
            } else {
                crate::waiting::reason_view(&item.reason).into_any()
            }}
            {item.copy.map(crate::waiting::copy_view)}
            {code}
            {buttons}
        </div>
    }
}

/// An action without fields, as the button that finishes a step, or the `quiet` one that puts
/// it off. `of` is what it is for: why it failed is kept under that, and shown below the button.
#[component]
fn PlainAction(
    id: ExtensionId,
    of: String,
    action: api::ProtocolActionInfo,
    #[prop(optional)] quiet: bool,
) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let sending = RwSignal::new(false);
    let Troubles(troubles) = expect_context();
    let action_id = action.id.clone();
    let key = (of, action.id.clone());
    let trouble = {
        let key = key.clone();
        Memo::new(move |_| troubles.with(|troubles| troubles.get(&key).cloned()))
    };
    let label = action.label.clone();
    view! {
        <button
            type="button"
            class=if quiet { "quiet-button setup-put-off" } else { "press setup-finish" }
            disabled=move || sending.get()
            on:click=move |_| {
                let id = id.clone();
                let action_id = action_id.clone();
                let key = key.clone();
                sending.set(true);
                troubles.update(|troubles| {
                    troubles.remove(&key);
                });
                spawn_local(async move {
                    // The step may be gone by the time it is answered: it worked.
                    match api::trigger_action(&id, &action_id).await {
                        Ok(()) => crate::refresh(live),
                        Err(why) => {
                            let _ = troubles.try_update(|troubles| troubles.insert(key, why));
                        }
                    }
                    let _ = sending.try_set(false);
                });
            }
        >
            {move || if sending.get() { "Working…".to_owned() } else { label.clone() }}
        </button>
        {move || trouble.get().map(|why| view! { <p class="why" role="alert">{why}</p> })}
    }
}

/// The end of the flow: what was found, and one button to add it all. It is there from the last
/// step on: before that, there is nothing yet that the person set out to add.
fn found(
    id: ExtensionId,
    at: Memo<Place>,
    last: usize,
    extension: Memo<Option<Extension>>,
) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let adding = RwSignal::new(false);
    let trouble = RwSignal::new(None::<String>);
    let name = extension
        .with_untracked(|e| e.as_ref().map(|e| e.name.clone()))
        .unwrap_or_default();
    let held = {
        let id = id.clone();
        Memo::new(move |_| {
            live.home.with(|home| {
                home.held
                    .iter()
                    .filter(|device| device.protocol == id.as_str())
                    .map(|device| device.name.to_string())
                    .collect::<Vec<_>>()
            })
        })
    };
    let here = {
        let id = id.clone();
        Memo::new(move |_| {
            live.home.with(|home| {
                home.devices
                    .iter()
                    .filter(|device| device.protocol.as_str() == id.as_str())
                    .count()
            })
        })
    };
    let add = move |_| {
        let id = id.clone();
        adding.set(true);
        trouble.set(None);
        spawn_local(async move {
            match api::add_found_devices(&id, None).await {
                Ok(_) => crate::refresh(live),
                Err(why) => {
                    let _ = trouble.try_set(Some(format!("Could not add the devices: {why}")));
                }
            }
            let _ = adding.try_set(false);
        });
    };
    move || {
        let held = held.get();
        let done = at.get() == Place::Done;
        // An extension that is busy with the last step itself may still find more.
        let asks = extension.with(|e| {
            e.as_ref()
                .is_some_and(|e| e.waiting.iter().any(|item| item.action.is_some()))
        });
        if !done && (held.is_empty() || at.get() != Place::Step(last) || !asks) {
            return ().into_any();
        }
        let add = add.clone();
        let what = if !held.is_empty() {
            let count = held.len();
            view! {
                <p>{format!("Irori found: {}.", held.join(", "))}</p>
                <button
                    type="button"
                    class="press setup-finish"
                    disabled=move || adding.get()
                    on:click=add
                >
                    {move || if adding.get() {
                        "Adding…".to_owned()
                    } else if count == 1 {
                        "Add it to your home".to_owned()
                    } else {
                        format!("Add all {count} to your home")
                    }}
                </button>
            }
            .into_any()
        } else if here.get() > 0 {
            view! {
                <p>"The devices are in your home. "<A href="/devices">"Open Devices"</A></p>
            }
            .into_any()
        } else {
            view! { <p class="muted">"Irori looks for your devices…"</p> }.into_any()
        };
        view! {
            <div class="setup-found">
                {done.then(|| view! { <h3 role="status">{format!("{name} is connected")}</h3> })}
                {what}
                {move || extension.with(|e| e.as_ref().and_then(|e| e.reason.clone())).map(|why| {
                    view! { <p class="why">{why}</p> }
                })}
                {move || trouble.get().map(|why| view! { <p class="why">{why}</p> })}
            </div>
        }
        .into_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extension(state: &str, steps: &[u8], actions: &[&str]) -> Extension {
        let waiting: Vec<_> = steps
            .iter()
            .map(|step| {
                serde_json::json!({
                    "unique_id": "account", "name": "Account", "reason": "Do it", "step": step
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "name": "Car",
            "state": state,
            "setup": ["Connect your app", "Put the key on your website", "Sign in"],
            "waiting": waiting,
            "available_actions": actions,
        }))
        .expect("an extension")
    }

    #[test]
    fn a_sign_in_link_carries_the_address_of_this_irori_in_its_state() {
        let link = "https://auth.example.com/authorize?client_id=a&state=0123ab&prompt=x";
        assert_eq!(
            with_home(link, "http://a:8480"),
            "https://auth.example.com/authorize?client_id=a\
             &state=0123ab.687474703a2f2f613a38343830&prompt=x"
        );
        for other in ["https://example.com", "https://example.com/?my_state=1"] {
            assert_eq!(with_home(other, "http://a:8480"), other);
        }
    }

    #[test]
    fn the_flow_goes_from_the_form_to_connected() {
        let fresh = extension("needs_setup", &[], &[]);
        assert_eq!(place(&fresh), Some(Place::Step(1)));
        assert_eq!(unfinished(&fresh).as_deref(), Some("Connect your app"));
        // Started, and it has said nothing yet: not taken for done.
        let started = extension("running", &[], &[]);
        assert_eq!(place(&started), Some(Place::Connecting));
        assert_eq!(unfinished(&started), None);
        let signing_in = extension("running", &[3], &["sign_in"]);
        assert_eq!(place(&signing_in), Some(Place::Step(3)));
        assert_eq!(unfinished(&signing_in).as_deref(), Some("Sign in"));
        assert_eq!(
            place(&extension("running", &[], &["sign_out"])),
            Some(Place::Done)
        );
        // A step the manifest does not list is its last one, not a panic.
        assert_eq!(
            place(&extension("running", &[9], &[])),
            Some(Place::Step(3))
        );
    }

    #[test]
    fn a_step_that_was_put_off_does_not_hold_the_setup_up() {
        let mut car = extension("running", &[3], &["check_car"]);
        let later = |chosen| {
            Some(irori_types::WaitingLater {
                action: "car_later".into(),
                chosen,
            })
        };
        car.waiting[0].later = later(false);
        assert_eq!(place(&car), Some(Place::Step(3)), "it only can be");
        car.waiting[0].later = later(true);
        assert_eq!(place(&car), Some(Place::Done));
        assert_eq!(unfinished(&car), None);
        assert!(shows_flow(&car), "the way back to the step");
        // Another car that nobody has decided about is the step again.
        let mut other = car.waiting[0].clone();
        other.later = later(false);
        car.waiting.push(other);
        assert_eq!(place(&car), Some(Place::Step(3)));
    }

    #[test]
    fn a_step_with_several_ways_shows_the_one_that_was_picked() {
        let mut car = extension("running", &[2, 2], &["check_key"]);
        for (way, id) in car.waiting.iter_mut().zip(["here", "elsewhere"]) {
            way.unique_id = id.parse().expect("an id");
            way.alternative = true;
        }
        assert_eq!(place(&car), Some(Place::Step(2)));
        let shown =
            |ways: &[Waiting], picked| way_shown(ways, picked).map(|way| way.unique_id.to_string());
        assert_eq!(
            shown(&car.waiting, None),
            None,
            "nothing is picked for them"
        );
        assert_eq!(shown(&car.waiting, Some("here")).as_deref(), Some("here"));
        assert_eq!(shown(&car.waiting[..1], None).as_deref(), Some("here"));
        car.waiting[0].unavailable = Some("Not now".into());
        assert_eq!(shown(&car.waiting, Some("here")), None);
    }

    #[test]
    fn an_extension_without_steps_has_no_flow() {
        let mut plain = extension("needs_setup", &[], &[]);
        plain.setup.clear();
        assert_eq!(place(&plain), None);
        assert_eq!(unfinished(&plain), None);
    }
}
