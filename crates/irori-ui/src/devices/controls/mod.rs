//! Each entity's control on the Devices page and the device page, one module per kind. A kind
//! that's more than a knob has its own; [`control`] hands each entity to its kind's. Covers and
//! valves share [`opening`].

mod alarm_control_panel;
mod button;
mod calendar;
mod camera;
mod climate;
mod event;
mod fan;
mod humidifier;
mod image;
mod lawn_mower;
mod light;
mod lock;
mod media_player;
pub(crate) mod moment;
mod notify;
mod number;
mod opening;
mod remote;
mod select;
mod sensor;
mod siren;
mod switch;
mod text;
mod timer;
mod todo;
mod update;
mod vacuum;
mod water_heater;
mod weather;

pub(crate) use self::alarm_control_panel::alarm_words;
pub(crate) use self::calendar::calendar_words;
pub(crate) use self::camera::{camera_picture, camera_words};
pub(crate) use self::climate::climate_words;
pub(crate) use self::fan::fan_words;
pub(crate) use self::humidifier::humidifier_words;
pub(crate) use self::lawn_mower::mower_words;
pub(crate) use self::lock::lock_words;
pub(crate) use self::media_player::media_player_words;
pub(crate) use self::number::unit_of;
pub(crate) use self::opening::opening_words;
pub(crate) use self::remote::remote_words;
pub(crate) use self::sensor::wording;
pub(crate) use self::timer::{schedule_words, timer_words};
pub(crate) use self::todo::todo_words;
pub(crate) use self::update::update_words;
pub(crate) use self::vacuum::vacuum_words;
pub(crate) use self::water_heater::water_heater_words;
pub(crate) use self::weather::weather_words;

use irori_types::{Capabilities, CoverState, Entity, EntityState, State};
use leptos::ev;
use leptos::prelude::*;

use crate::devices::Controls;
use crate::icons::{Icon, icon};

pub(crate) fn control(
    entity: &Entity,
    state: Option<&EntityState>,
    offline: bool,
    controls: Controls,
) -> AnyView {
    let value = state.and_then(|s| s.state.as_ref());
    match &entity.capabilities {
        Capabilities::Light(capabilities) => {
            light::light(entity, capabilities, value, offline, controls)
        }
        Capabilities::Switch(_) => switch::switch(entity, value, offline, controls),
        Capabilities::Sensor(capabilities) => sensor::sensor(capabilities, value),
        Capabilities::BinarySensor(capabilities) => {
            sensor::binary(capabilities.device_class, value)
        }
        Capabilities::Number(capabilities) => {
            number::number_control(entity, capabilities, value, offline, controls)
        }
        Capabilities::Select(capabilities) => {
            select::select_control(entity, capabilities, value, offline, controls)
        }
        Capabilities::Text(capabilities) => {
            text::text_control(entity, capabilities, value, offline, controls)
        }
        Capabilities::Date(_) => moment::date_control(entity, value, offline, controls),
        Capabilities::Time(_) => moment::time_control(entity, value, offline, controls),
        Capabilities::Datetime(_) => moment::datetime_control(entity, value, offline, controls),
        Capabilities::Button(capabilities) => {
            button::button_control(entity, capabilities.device_class, offline, controls)
        }
        Capabilities::Scene(_) => button::scene_control(entity, offline, controls),
        Capabilities::Event(_) => event::happened(state),
        Capabilities::DeviceTracker(_) => sensor::tracker(value),
        Capabilities::Schedule(_) => timer::schedule_reading(value),
        Capabilities::Camera(capabilities) => {
            camera::camera_control(entity, capabilities, value, offline, controls)
        }
        Capabilities::Image(_) => image::image_reading(),
        Capabilities::Notify(_) => notify::notify_control(entity, offline, controls),
        Capabilities::Remote(capabilities) => {
            remote::remote_control(entity, capabilities, value, offline, controls)
        }
        Capabilities::Weather(_) => weather::weather_reading(value),
        Capabilities::Calendar(_) => calendar::calendar_reading(value),
        // These three are drawn once and follow a state that changes (`kept`); here the
        // state is whatever it was when this was called.
        Capabilities::Cover(_)
        | Capabilities::Valve(_)
        | Capabilities::Lock(_)
        | Capabilities::AlarmControlPanel(_)
        | Capabilities::Vacuum(_)
        | Capabilities::LawnMower(_)
        | Capabilities::Timer(_)
        | Capabilities::Todo(_) => kept(
            entity,
            Signal::stored(state.cloned()),
            Signal::stored(offline),
            controls,
        )
        .unwrap_or_else(|| ().into_any()),
        Capabilities::Fan(capabilities) => {
            fan::fan_control(entity, capabilities, value, offline, controls)
        }
        Capabilities::Siren(capabilities) => {
            siren::siren_control(entity, capabilities, value, offline, controls)
        }
        Capabilities::Climate(capabilities) => {
            climate::climate_control(entity, capabilities, value, offline, controls)
        }
        Capabilities::WaterHeater(capabilities) => {
            water_heater::water_heater_control(entity, capabilities, value, offline, controls)
        }
        Capabilities::Humidifier(capabilities) => {
            humidifier::humidifier_control(entity, capabilities, value, offline, controls)
        }
        Capabilities::MediaPlayer(_) | Capabilities::Update(_) => kept(
            entity,
            Signal::stored(state.cloned()),
            Signal::stored(offline),
            controls,
        )
        .unwrap_or_else(|| ().into_any()),
    }
}

/// The control of a kind whose buttons depend on what it's doing — a player, a lock, a cover
/// or a valve — drawn once and kept up to date through `state`, rather than drawn again with
/// every reading. That is what lets a button give way to another in place, a padlock's shackle
/// lift, and a slider stay under the finger dragging it. `None` for every other kind, which
/// [`control`] draws from the reading it's given.
pub(crate) fn kept(
    entity: &Entity,
    state: Signal<Option<EntityState>>,
    offline: Signal<bool>,
    controls: Controls,
) -> Option<AnyView> {
    let value =
        Signal::derive(move || state.with(|state| state.as_ref().and_then(|s| s.state.clone())));
    match &entity.capabilities {
        Capabilities::Cover(capabilities) => {
            let cover = Signal::derive(move || match value.get() {
                Some(State::Cover(cover)) => Some(cover),
                _ => None,
            });
            Some(opening::opening_control(
                entity,
                capabilities.opening(),
                Signal::derive(move || cover.get().as_ref().map(CoverState::opening)),
                capabilities
                    .tilt
                    .then(|| Signal::derive(move || cover.get().and_then(|cover| cover.tilt))),
                offline,
                controls,
            ))
        }
        Capabilities::Valve(capabilities) => Some(opening::opening_control(
            entity,
            capabilities.opening(),
            Signal::derive(move || match value.get() {
                Some(State::Valve(valve)) => Some(valve.opening()),
                _ => None,
            }),
            None,
            offline,
            controls,
        )),
        Capabilities::Lock(capabilities) => Some(lock::lock_control(
            entity,
            capabilities,
            value,
            offline,
            controls,
        )),
        Capabilities::AlarmControlPanel(capabilities) => Some(alarm_control_panel::alarm_control(
            entity,
            capabilities,
            value,
            offline,
            controls,
        )),
        Capabilities::Timer(_) => Some(timer::timer_control(entity, value, offline, controls)),
        Capabilities::Todo(capabilities) => Some(todo::todo_control(
            entity,
            *capabilities,
            value,
            offline,
            controls,
        )),
        Capabilities::LawnMower(capabilities) => Some(lawn_mower::mower_control(
            entity,
            *capabilities,
            value,
            offline,
            controls,
        )),
        Capabilities::Vacuum(capabilities) => Some(vacuum::vacuum_control(
            entity,
            capabilities,
            value,
            offline,
            controls,
        )),
        Capabilities::MediaPlayer(capabilities) => Some(media_player::media_player_control(
            entity,
            capabilities,
            value,
            offline,
            controls,
        )),
        Capabilities::Update(capabilities) => Some(update::update_control(
            entity,
            capabilities,
            value,
            offline,
            controls,
        )),
        Capabilities::Camera(_)
        | Capabilities::Image(_)
        | Capabilities::Notify(_)
        | Capabilities::Remote(_)
        | Capabilities::Weather(_)
        | Capabilities::Calendar(_)
        | Capabilities::Light(_)
        | Capabilities::Switch(_)
        | Capabilities::Sensor(_)
        | Capabilities::BinarySensor(_)
        | Capabilities::Number(_)
        | Capabilities::Select(_)
        | Capabilities::Text(_)
        | Capabilities::Button(_)
        | Capabilities::Scene(_)
        | Capabilities::DeviceTracker(_)
        | Capabilities::Schedule(_)
        | Capabilities::Event(_)
        | Capabilities::Fan(_)
        | Capabilities::Siren(_)
        | Capabilities::Climate(_)
        | Capabilities::WaterHeater(_)
        | Capabilities::Humidifier(_)
        | Capabilities::Date(_)
        | Capabilities::Time(_)
        | Capabilities::Datetime(_) => None,
    }
}

/// A button that is an icon. Where it means two things by turns — play and pause, mute and
/// unmute — it holds both drawings and `alt` says which shows, so one gives way to the other in
/// place.
pub(super) fn glyph(
    (first, second): (Icon, Icon),
    alt: Signal<bool>,
    label: Signal<String>,
    disable: Signal<bool>,
    on_click: impl Fn() + 'static,
) -> AnyView {
    view! {
        <button
            type="button"
            class="press glyph"
            class:alt=move || alt.get()
            aria-label=move || label.get()
            title=move || label.get()
            disabled=move || disable.get()
            on:click=move |_| on_click()
        >
            <span class="glyph-first">{icon(first)}</span>
            {(first != second).then(|| view! { <span class="glyph-second">{icon(second)}</span> })}
        </button>
    }
    .into_any()
}

/// Something that is only there while `shown`: it folds away to nothing rather than vanishing,
/// and what's beside it closes up. Tucked away, it can't be tabbed to or pressed.
pub(super) fn tuck(inside: AnyView, shown: Signal<bool>) -> AnyView {
    view! {
        <span class="tuck" class:in=move || shown.get() inert=move || (!shown.get()).then_some("")>
            <span class="tuck-inner">{inside}</span>
        </span>
    }
    .into_any()
}

/// How far along a slider's track `value` sits, as a whole percentage — where its filled part
/// ends. Any number type a slider holds: a light's level, a wall's thickness, a snap step.
pub(crate) fn fill(value: impl Into<f64>, min: impl Into<f64>, max: impl Into<f64>) -> u16 {
    let (value, min, max) = (value.into(), min.into(), max.into());
    if max <= min {
        return 100;
    }
    ((value.clamp(min, max) - min) * 100.0 / (max - min)).floor() as u16
}

/// A switch showing what the entity is doing, not what was last clicked. Clicked, the knob
/// travels at once to where it was sent and waits there, its track shimmering, until the device
/// says it's there; one that never does springs back. Only then is the track solid. A light that
/// has never reported sits in between, and clicking turns it on.
pub(crate) fn knob(
    entity: &Entity,
    on: Option<bool>,
    offline: bool,
    controls: Controls,
) -> impl IntoView + use<> {
    let entity_id = entity.id.clone();
    let busy = {
        let entity_id = entity_id.clone();
        move || controls.busy.get().contains(&entity_id)
    };
    // Where it was sent, while the device hasn't said it's there.
    let heading = {
        let entity_id = entity_id.clone();
        move || {
            controls
                .asked
                .with(|asked| asked.get(&entity_id).map(|(to, _)| *to))
                .filter(|to| Some(*to) != on)
        }
    };
    let pending = {
        let busy = busy.clone();
        let heading = heading.clone();
        move || busy() || heading().is_some()
    };
    let heading_on = {
        let heading = heading.clone();
        move || heading() == Some(true)
    };
    let heading_off = {
        let heading = heading.clone();
        move || heading() == Some(false)
    };
    // Once the device says it's where it was sent, that ask is done: if something else switches
    // it back a moment later, the knob shows that, not the old ask.
    if let Some(on) = on {
        let entity_id = entity_id.clone();
        Effect::new(move || {
            let reached = controls
                .asked
                .with_untracked(|asked| asked.get(&entity_id).is_some_and(|(to, _)| *to == on));
            if reached {
                controls.asked.update(|asked| {
                    asked.remove(&entity_id);
                });
            }
        });
    }
    // What the click means is "I want it off", not "flip whatever it is now": the page sends the
    // state the person asked for, so a second click on a stale row can't undo the first. While
    // the knob is still on its way, the click is about where it's going, not where it was.
    let wanted = {
        let heading = heading.clone();
        move || !heading().or(on).unwrap_or(false)
    };
    let click = {
        let entity_id = entity_id.clone();
        let wanted = wanted.clone();
        move |event: ev::MouseEvent| {
            // A swipe already said what it wanted when it let go.
            if !crate::gesture::swallow_click(&event) {
                controls.set_on.run((entity_id.clone(), wanted()));
            }
        }
    };
    // Swiped: whichever side the knob was let go on, if that's not where it already is.
    let let_go = {
        let entity_id = entity_id.clone();
        move |event: ev::PointerEvent| {
            if let Some(side) = crate::gesture::knob_up(&event)
                && Some(side) != on
            {
                controls.set_on.run((entity_id.clone(), side));
            }
        }
    };
    let label = {
        let name = entity.name.clone();
        move || format!("Turn {} {}", name, if wanted() { "on" } else { "off" })
    };
    // A screen reader is told what the knob shows. `mixed` is how ARIA says "neither", which is
    // what an entity that has never reported is: saying `false` would claim it's off.
    let pressed = match on {
        Some(true) => "true",
        Some(false) => "false",
        None => "mixed",
    };
    view! {
        <button
            type="button"
            class="toggle"
            class:unknown=on.is_none()
            // Waiting on the device, as opposed to unable to reach it: both disable the switch,
            // but only this one is going to change.
            class:pending=pending
            class:heading-on=heading_on
            class:heading-off=heading_off
            aria-label=label
            aria-pressed=pressed
            disabled=move || offline || busy()
            on:click=click
            on:pointerdown=|event| crate::gesture::knob_down(&event)
            on:pointermove=|event| crate::gesture::knob_move(&event)
            on:pointerup=let_go
            on:pointercancel=|event| {
                crate::gesture::knob_up(&event);
            }
        >
            <span class="knob"></span>
        </button>
    }
}

pub(crate) const UNKNOWN: &str = "unknown";

/// A reading a person can read: whole numbers stay whole, the rest keep up to three decimals
/// without trailing zeros. 22.299999999999997 is 22.3.
pub(crate) fn number(n: f64) -> String {
    if !n.is_finite() {
        return UNKNOWN.to_owned();
    }
    let mut text = format!("{n:.3}");
    if text.contains('.') {
        text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    }
    text
}

/// `21.5 °C`, `21 °C`.
pub(crate) fn degrees(celsius: f64) -> String {
    let rounded = (celsius * 10.0).round() / 10.0;
    format!("{rounded} °C")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_are_readable() {
        assert_eq!(number(22.299999999999997), "22.3");
        assert_eq!(number(21.0), "21");
        assert_eq!(number(-0.5), "-0.5");
        assert_eq!(number(1234.56789), "1234.568");
        assert_eq!(number(f64::NAN), UNKNOWN);
    }

    /// A slider's filled part ends where its thumb is, at either end of any range — and a value
    /// outside the range, or a range with nothing in it, can't push the fill off the track.
    #[test]
    fn a_slider_fills_up_to_its_thumb() {
        assert_eq!(fill(1, 1, 100), 0);
        assert_eq!(fill(100, 1, 100), 100);
        assert_eq!(fill(2700, 2000, 6500), 15);
        assert_eq!(fill(9000, 2000, 6500), 100);
        assert_eq!(fill(0, 2000, 6500), 0);
        assert_eq!(fill(50, 50, 50), 100);
    }
}
