//! A water heater: its mode, and the temperature it heats the water to.

use irori_types::{Entity, State};
use irori_types::{WaterHeaterCapabilities, WaterHeaterMode, WaterHeaterState};
use leptos::prelude::*;

use super::degrees;
use crate::choices::choices;
use crate::devices::Controls;

/// A water heater's mode, in words. A mode the heater names itself is its name spoken:
/// `manual_heating` is "Manual heating".
pub(crate) fn operation_mode_words(mode: &WaterHeaterMode) -> String {
    let words = match mode {
        WaterHeaterMode::Off => "Off",
        WaterHeaterMode::Eco => "Eco",
        WaterHeaterMode::Electric => "Electric",
        WaterHeaterMode::Gas => "Gas",
        WaterHeaterMode::HeatPump => "Heat pump",
        WaterHeaterMode::HighDemand => "High demand",
        WaterHeaterMode::Performance => "Performance",
        WaterHeaterMode::Own(own) => {
            let spaced = own.as_str().replace('_', " ");
            let mut chars = spaced.chars();
            return chars
                .next()
                .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                .unwrap_or_default();
        }
    };
    words.to_owned()
}

/// A water heater in words: "Eco · 55 °C · water 52 °C".
pub(crate) fn water_heater_words(heater: &WaterHeaterState) -> String {
    let mut words = vec![operation_mode_words(&heater.operation_mode)];
    if heater.operation_mode != WaterHeaterMode::Off
        && let Some(target) = heater.target_temperature
    {
        words.push(degrees(target));
    }
    if let Some(water) = heater.current_temperature {
        words.push(format!("water {}", degrees(water)));
    }
    words.join(" · ")
}

/// A water heater: its mode, with off when it has its own switch, and its target.
pub(crate) fn water_heater_control(
    entity: &Entity,
    capabilities: &WaterHeaterCapabilities,
    value: Option<&State>,
    offline: bool,
    controls: Controls,
) -> AnyView {
    let current = match value {
        Some(State::WaterHeater(heater)) => Some(heater.clone()),
        _ => None,
    };
    let entity_id = entity.id.clone();
    let disable = {
        let entity_id = entity_id.clone();
        move || offline || controls.busy.get().contains(&entity_id)
    };
    let mut modes = capabilities.operation_modes.clone();
    if capabilities.on_off && !modes.contains(&WaterHeaterMode::Off) {
        modes.insert(0, WaterHeaterMode::Off);
    }
    let chosen = current.as_ref().map(|heater| heater.operation_mode.clone());
    let options = modes
        .iter()
        .map(|mode| (mode.as_str().to_owned(), operation_mode_words(mode)))
        .collect();
    let switch = capabilities.on_off;
    let mode = {
        let entity_id = entity_id.clone();
        let disable = disable.clone();
        let current_mode = chosen.clone();
        choices(
            format!("Mode for {}", entity.name),
            options,
            move || chosen.as_ref().map(|mode| mode.as_str().to_owned()),
            disable,
            move |picked| {
                // Off by its own switch, and on again with it before a mode is chosen.
                let (action, data) = match (picked.as_str(), switch, current_mode.as_ref()) {
                    ("off", true, _) => ("turn_off", None),
                    (_, true, Some(&WaterHeaterMode::Off)) => ("turn_on", None),
                    _ => (
                        "set_operation_mode",
                        Some(serde_json::json!({ "operation_mode": picked })),
                    ),
                };
                controls.act.run((entity_id.clone(), action, data));
            },
        )
    };
    let running = current
        .as_ref()
        .filter(|heater| heater.operation_mode != WaterHeaterMode::Off);
    let target = (capabilities.target_temperature && running.is_some()).then(|| {
        let at = running.and_then(|heater| heater.target_temperature);
        let entity_id = entity_id.clone();
        view! {
            <label class="climate-target">
                <input
                    type="number"
                    min=capabilities.min_temp.to_string()
                    max=capabilities.max_temp.to_string()
                    step=capabilities.temp_step.to_string()
                    aria-label=format!("Target temperature for {}", entity.name)
                    prop:value=at.map(|t| t.to_string()).unwrap_or_default()
                    disabled=disable.clone()
                    on:change:target=move |ev| {
                        if let Ok(temperature) = ev.target().value().parse::<f64>() {
                            controls.act.run((
                                entity_id.clone(),
                                "set_temperature",
                                Some(serde_json::json!({ "temperature": temperature })),
                            ));
                        }
                    }
                />
                "°C"
            </label>
        }
    });
    let water = current
        .as_ref()
        .and_then(|heater| heater.current_temperature)
        .map(|water| view! { <span class="climate-now">{format!("water {}", degrees(water))}</span> });
    view! { <span class="light-controls">{mode}{target}{water}</span> }.into_any()
}
