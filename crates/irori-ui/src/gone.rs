//! Devices their own extension said were gone, without anyone removing them
//! (`docs/specs/config.md` §3.2): a network letting one go, or another tool on an MQTT broker
//! clearing its discovery.
//!
//! Irori keeps each one's name, room, spot on the floorplan and history, and puts it back as it
//! was if it comes back. This list says so, and is where a person forgets one for good rather
//! than waiting out the 30 days.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api::{self, GoneDevice};

/// The list, for the owner. Shows nothing while nothing is gone.
#[component]
pub fn GoneDevices() -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let gone = Memo::new(move |_| live.home.with(|home| home.gone.clone()));
    // The device a person asked to forget, while the window asks if they're sure.
    let forgetting = RwSignal::new(None::<GoneDevice>);

    view! {
        {move || {
            let all = gone.get();
            (!all.is_empty()).then(|| {
                let count = all.len();
                view! {
                    <section class="gone" aria-label="Gone">
                        <h4>
                            {format!(
                                "{count} device{} removed by {}",
                                if count == 1 { "" } else { "s" },
                                if count == 1 { "its extension" } else { "their extensions" }
                            )}
                        </h4>
                        <p class="muted small">
                            "These devices were removed by their extension, not by a user. Irori "
                            "retains their names, rooms, floorplan positions and history. A device "
                            "that is reported again is restored with its previous settings."
                        </p>
                        <ul class="gone-list">
                            {all
                                .into_iter()
                                .map(|device| {
                                    let removed = crate::backups::ago(&device.removed);
                                    let until = crate::backups::when(&device.expires);
                                    let asked = device.clone();
                                    // Its extension's own name, while it's installed.
                                    let by = device
                                        .protocol
                                        .parse::<irori_types::ExtensionId>()
                                        .ok()
                                        .and_then(|id| {
                                            live.home.with_untracked(|home| {
                                                home.extensions.get(&id).map(|e| e.name.clone())
                                            })
                                        })
                                        .unwrap_or_else(|| device.protocol.clone());
                                    view! {
                                        <li>
                                            <div>
                                                <strong>{device.name.to_string()}</strong>
                                                <span class="muted small">
                                                    {format!(
                                                        " · Removed by {by}, {removed}"
                                                    )}
                                                </span>
                                                <div class="muted small">
                                                    {format!("Deleted automatically on {until}")}
                                                </div>
                                            </div>
                                            <button
                                                type="button"
                                                class="quiet-button danger"
                                                on:click=move |_| forgetting.set(Some(asked.clone()))
                                            >
                                                "Forget now"
                                            </button>
                                        </li>
                                    }
                                })
                                .collect_view()}
                        </ul>
                    </section>
                }
            })
        }}
        {move || forgetting.get().map(|device| view! {
            <Forget device=device on_close=move || forgetting.set(None) />
        })}
    }
}

/// Asks before forgetting one for good, and does it.
#[component]
fn Forget(device: GoneDevice, #[prop(into)] on_close: Callback<()>) -> impl IntoView {
    let live = expect_context::<crate::Live>();
    let busy = RwSignal::new(false);
    let trouble = RwSignal::new(None::<String>);
    let id = device.id.clone();
    let forget = move |_| {
        let id = id.clone();
        busy.set(true);
        spawn_local(async move {
            match api::remove_device(&id, false).await {
                Ok(()) => {
                    crate::refresh(live);
                    on_close.run(());
                }
                Err(api::RemoveFailed::Unpair(why) | api::RemoveFailed::Other(why)) => {
                    busy.set(false);
                    trouble.set(Some(why));
                }
            }
        });
    };
    view! {
        <crate::modal::Modal
            title=format!("Forget {}?", device.name)
            on_close=move || on_close.run(())
        >
            <div class="confirm">
                <p>
                    "This permanently deletes the device's name, room, floorplan position and "
                    "history. This cannot be undone."
                </p>
                <p class="muted small">
                    "If its extension reports the device again, it appears under "
                    <strong>"+ Add device"</strong>
                    " as a new device."
                </p>
                {move || trouble.get().map(|why| view! { <p class="why" role="alert">{why}</p> })}
                <div class="confirm-actions">
                    <button type="button" on:click=move |_| on_close.run(())>"Cancel"</button>
                    <button
                        type="button"
                        class="danger-button"
                        disabled=busy
                        on:click=forget
                    >
                        {move || if busy.get() { "Forgetting…" } else { "Forget" }}
                    </button>
                </div>
            </div>
        </crate::modal::Modal>
    }
}
