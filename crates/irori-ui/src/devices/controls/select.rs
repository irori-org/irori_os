//! One choice out of a list.

use irori_types::{Entity, SelectCapabilities, State};
use leptos::prelude::*;

use crate::choices::choices;
use crate::devices::Controls;

/// More choices than this are a dropdown: as buttons they would wrap over several lines.
const MOST_BUTTONS: usize = 5;

/// A select: its choices as buttons, on the one the device last reported, or a dropdown when it
/// has many. Choosing sends it.
pub(crate) fn select_control(
    entity: &Entity,
    capabilities: &SelectCapabilities,
    value: Option<&State>,
    offline: bool,
    controls: Controls,
) -> AnyView {
    let current = match value {
        Some(State::Select(select)) => Some(select.option.clone()),
        _ => None,
    };
    let entity_id = entity.id.clone();
    let disable = {
        let entity_id = entity_id.clone();
        move || offline || controls.busy.get().contains(&entity_id)
    };
    if capabilities.options.len() > MOST_BUTTONS {
        let name = entity.name.to_string();
        let options = capabilities.options.clone();
        return view! {
            <select
                class="select-control"
                aria-label=name
                disabled=disable
                on:change:target=move |ev| {
                    controls.act.run((
                        entity_id.clone(),
                        "select_option",
                        Some(serde_json::json!({ "option": ev.target().value() })),
                    ));
                }
            >
                // Until it says which, none is shown as chosen.
                <option value="" disabled selected=current.is_none()>"Choose"</option>
                {options.into_iter().map(|option| {
                    let chosen = current.as_deref() == Some(option.as_str());
                    let value = option.clone();
                    view! { <option value=value selected=chosen>{option}</option> }
                }).collect_view()}
            </select>
        }
        .into_any();
    }
    let options = capabilities
        .options
        .iter()
        .map(|option| (option.clone(), option.clone()))
        .collect();
    // Until it says, nothing is pressed rather than its first option.
    let chosen = current.clone();
    choices(
        entity.name.to_string(),
        options,
        move || chosen.clone(),
        disable,
        move |option| {
            controls.act.run((
                entity_id.clone(),
                "select_option",
                Some(serde_json::json!({ "option": option })),
            ));
        },
    )
}
