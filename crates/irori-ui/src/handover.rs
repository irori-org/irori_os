//! Handing a device over to another way of reaching it, on the device's page: a device someone
//! tried through a bridge (Home Assistant) moves to the extension that reaches it directly, and
//! can be handed back (`docs/specs/api.md` §3).
//!
//! The button asks Irori what handing over would do, and only shows when there is somewhere to
//! hand it to. The window says what moves, what follows it, and what can't, before anything is
//! done: closing it is cancelling, since nothing was sent.

use irori_types::DeviceId;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api::{self, HandoverPlan};

/// The button beside a device page's Ask and Remove that hands it over to Irori's own extension,
/// or back. Draws nothing when there is nothing to hand it over to. What it does is said in the
/// window it opens, before anything is done.
#[component]
pub fn HandoverButton(device: DeviceId) -> impl IntoView {
    let plan = LocalResource::new(move || {
        let device = device.clone();
        async move { api::fetch_handover(&device).await }
    });
    let asking = RwSignal::new(false);
    move || {
        let Some(Ok(Some(plan))) = plan.get() else {
            return ().into_any();
        };
        // Forward, it goes to Irori: the extension that reaches it directly is Irori's own,
        // whichever it is. Back, it goes to the bridge, named.
        let button = if plan.back {
            format!("Hand back to {}…", plan.to.through)
        } else {
            "Hand over to Irori…".to_owned()
        };
        let shown = plan.clone();
        view! {
            <button type="button" class="handover-button" on:click=move |_| asking.set(true)>
                {button}
            </button>
            {move || asking.get().then(|| view! {
                <HandOver plan=shown.clone() on_close=move || asking.set(false) />
            })}
        }
        .into_any()
    }
}

/// The window that says what handing over does, and does it.
#[component]
fn HandOver(plan: HandoverPlan, #[prop(into)] on_close: Callback<()>) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let navigate = leptos_router::hooks::use_navigate();
    let busy = RwSignal::new(false);
    let trouble = RwSignal::new(None::<String>);
    let room = plan.area.as_ref().and_then(|area| {
        live.home
            .with_untracked(|home| home.area(area).map(|area| area.name.to_string()))
    });
    let (verb, doing) = if plan.back {
        ("Hand back", "Handing back…")
    } else {
        ("Hand over", "Handing over…")
    };
    let title = format!("{verb} {} to {}?", plan.name, plan.to.through);
    // Where nothing is written: the bridge's side, whichever way this goes.
    let bridge = if plan.back {
        plan.to.through.clone()
    } else {
        plan.from.through.clone()
    };
    let blocked = plan.blocked.clone();
    let (from, to) = (plan.from.id.clone(), plan.to.id.clone());
    let go = move |_| {
        let (from, to) = (from.clone(), to.clone());
        let navigate = navigate.clone();
        busy.set(true);
        trouble.set(None);
        spawn_local(async move {
            match api::hand_over(&from, &to).await {
                Ok(()) => {
                    crate::refresh(live);
                    navigate(&format!("/devices/{to}"), Default::default());
                }
                Err(why) => {
                    busy.set(false);
                    trouble.set(Some(why));
                }
            }
        });
    };
    let uses = |list: &[api::HandoverUses]| {
        list.iter()
            .map(|uses| format!("“{}”", uses.name))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let automations = uses(&plan.automations);
    let helpers = uses(&plan.helpers);
    let left: Vec<String> = plan
        .left_behind
        .iter()
        .map(|entity| entity.name.to_string())
        .collect();
    let to_through = plan.to.through.clone();
    let from_through = plan.from.through.clone();

    view! {
        <crate::modal::Modal title=title on_close=move || on_close.run(())>
            <div class="confirm handover">
                <p>
                    {if plan.back {
                        format!("This moves everything in Irori that uses {} back to its \
                                 {to_through} copy.", plan.name)
                    } else {
                        format!("This moves everything in Irori that uses {} to Irori's own \
                                 copy of it, through {to_through}.", plan.name)
                    }}
                </p>
                <p>
                    {format!("{} goes through {to_through} from now on. It keeps:", plan.name)}
                </p>
                <ul class="handover-keeps">
                    <li>{format!("its name, {}", plan.name)}</li>
                    <li>{match room {
                        Some(room) => format!("its room, {room}"),
                        None => "no room, as now".to_owned(),
                    }}</li>
                    <li>"its spot on the floorplan"</li>
                    <li>{format!("its history: what came through {from_through} stays, \
                                  shown before what {to_through} records")}</li>
                </ul>
                {(!plan.entities.is_empty()).then(|| view! {
                    <p class="muted small">{format!("Its entities and {to_through}'s that stand for them:")}</p>
                    <ul class="handover-pairs muted small">
                        {plan
                            .entities
                            .iter()
                            .map(|pair| view! { <li>{format!("{} → {}", pair.name, pair.to_name)}</li> })
                            .collect::<Vec<_>>()}
                    </ul>
                })}
                {(!automations.is_empty()).then(|| view! {
                    <p>{format!("These automations are changed to follow it: {automations}.")}</p>
                })}
                {(!helpers.is_empty()).then(|| view! {
                    <p>{format!("So are these helpers: {helpers}.")}</p>
                })}
                {(!left.is_empty()).then(|| view! {
                    <p class="muted small">
                        {format!(
                            "{to_through} has nothing for {}, so {} stay{} behind with the \
                             old connection, history included.",
                            left.join(", "),
                            if left.len() == 1 { "it" } else { "they" },
                            if left.len() == 1 { "s" } else { "" },
                        )}
                    </p>
                })}
                <p class="muted small">
                    {format!("Nothing is changed in {bridge}: its own automations on this \
                              device keep running there, so turn them off in {bridge} if only \
                              Irori's should. You can hand it back from this device's page.")}
                </p>
                {blocked.clone().map(|why| view! { <p class="why" role="alert">{why}</p> })}
                {move || trouble.get().map(|why| view! { <p class="why" role="alert">{why}</p> })}
                <div class="confirm-actions">
                    <button type="button" on:click=move |_| on_close.run(())>"Cancel"</button>
                    <button
                        type="button"
                        class="primary"
                        disabled=move || busy.get() || blocked.is_some()
                        on:click=go
                    >
                        {move || if busy.get() { doing } else { verb }}
                    </button>
                </div>
            </div>
        </crate::modal::Modal>
    }
}
