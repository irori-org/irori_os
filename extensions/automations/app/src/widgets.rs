//! Controls the page is made of: a switch, and the combo box it shares with the shell — a big
//! text field that searches as you type, with the matches in a list below it.

use leptos::prelude::*;

pub use irori_ui_kit::combo::{Choice, Combo};

/// On/off, as a switch that slides.
#[component]
pub fn Toggle(
    #[prop(into)] on: Signal<bool>,
    #[prop(into)] set: Callback<bool>,
    #[prop(optional, into)] label: String,
) -> impl IntoView {
    view! {
        <button
            type="button"
            role="switch"
            class="switch"
            class:on=move || on.get()
            aria-checked=move || on.get().to_string()
            aria-label=label.clone()
            title=label
            on:click=move |event| {
                event.stop_propagation();
                set.run(!on.get_untracked());
            }
        >
            <span class="knob"></span>
        </button>
    }
}

/// The warning before a flow brought over from Home Assistant is turned on (issue #199): its
/// automation there is switched off so the two don't both run. The frame can't show a dialog,
/// so it's said in place, with the two answers.
#[component]
pub fn HandOverWarning(
    /// The Home Assistant automation that will be switched off, by its `entity_id`.
    #[prop(into)]
    automation: String,
    #[prop(into)] busy: Signal<bool>,
    confirm: Callback<()>,
    cancel: Callback<()>,
) -> impl IntoView {
    view! {
        <div class="hand-over" role="alertdialog" aria-label="Turn on in Irori"
            on:click=|event| event.stop_propagation()>
            <p>
                <strong>"Turning this on switches off "</strong>
                <span class="mono">{automation}</span>
                <strong>" in Home Assistant"</strong>
                ", so the two do not both run. Nothing else in Home Assistant changes."
            </p>
            <p class="muted">
                "Turning this flow off, deleting it or removing the Home Assistant extension "
                "turns it on again. If Irori stops while this flow is on, the automation stays "
                "off in Home Assistant until Irori runs again."
            </p>
            <div class="row">
                <button class="btn primary" disabled=move || busy.get()
                    on:click=move |_| confirm.run(())>
                    {move || if busy.get() { "Switching it off…" } else { "Switch it off and turn this on" }}
                </button>
                <button class="btn" on:click=move |_| cancel.run(())>"Cancel"</button>
            </div>
        </div>
    }
}

/// The warning before every flow Home Assistant runs is turned on in Irori at once: each one's
/// automation there is switched off, so none runs twice.
#[component]
pub fn HandOverAllWarning(
    /// The Home Assistant automations that will be switched off, by their `entity_id`s.
    automations: Vec<String>,
    #[prop(into)] busy: Signal<bool>,
    confirm: Callback<()>,
    cancel: Callback<()>,
) -> impl IntoView {
    let count = automations.len();
    view! {
        <div class="hand-over" role="alertdialog" aria-label="Run all in Irori">
            <p>
                <strong>{format!("Turning these {count} on switches off their automations in Home Assistant")}</strong>
                ", so none runs twice. Nothing else in Home Assistant changes:"
            </p>
            <ul class="mono hand-over-list">
                {automations.into_iter().map(|automation| view! { <li>{automation}</li> }).collect_view()}
            </ul>
            <p class="muted">
                "Turning a flow off, deleting it, “Give all back to Home Assistant”, or removing "
                "Irori's Home Assistant extension switches its automation back on. If Irori is "
                "stopped while they are on, the automations stay off in Home Assistant until Irori "
                "is back."
            </p>
            <div class="row">
                <button class="btn primary" disabled=move || busy.get()
                    on:click=move |_| confirm.run(())>
                    {move || if busy.get() { "Switching them off…" } else { "Switch them off and run all in Irori" }}
                </button>
                <button class="btn" disabled=move || busy.get() on:click=move |_| cancel.run(())>"Cancel"</button>
            </div>
        </div>
    }
}
