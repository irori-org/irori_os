//! What a device is doing, short enough for the end of its row in the Devices list on a phone:
//! a few words, and a switch where one switch is what the device is.

use irori_types::{Availability, DeviceId, Entity, EntityKind, State};
use leptos::prelude::*;

use super::Controls;
use super::controls::knob;
use crate::api::Home;

/// The end of a device's row.
#[derive(Debug, Clone, PartialEq, Default)]
struct Glance {
    words: Option<String>,
    offline: bool,
    /// The entity its switch turns on or off, and whether that is on.
    switch: Option<(Entity, Option<bool>)>,
}

/// Whether an entity is one that a row may switch, and is on. Not a siren, which nobody should
/// set off with a stray thumb, nor a camera, whose picture is what it is for.
fn on(state: Option<&State>) -> Option<bool> {
    match state? {
        State::Light(light) => Some(light.on),
        State::Switch(switch) => Some(switch.on),
        State::Fan(fan) => Some(fan.on),
        State::Humidifier(humidifier) => Some(humidifier.on),
        _ => None,
    }
}

fn switchable(kind: EntityKind) -> bool {
    matches!(
        kind,
        EntityKind::Light | EntityKind::Switch | EntityKind::Fan | EntityKind::Humidifier
    )
}

/// What a device is doing, chosen by the rules that draw it on the floorplan (`look_for`), so
/// the two never disagree about what a device is.
fn glance(home: &Home, device: &DeviceId) -> Glance {
    let entities: Vec<&Entity> = home
        .entities
        .iter()
        .filter(|entity| entity.device_id.as_ref() == Some(device))
        .collect();
    let reported = |entity: &Entity| {
        home.states
            .iter()
            .find(|state| state.entity_id == entity.id)
    };
    let away = |entity: &Entity| {
        reported(entity).is_some_and(|state| state.availability == Availability::Unavailable)
    };
    // What the device is for: not its settings, nor what it says about itself.
    let main: Vec<&Entity> = entities
        .iter()
        .copied()
        .filter(|entity| entity.entity_category.is_none())
        .collect();
    // A switch beside what a device is (a fan's oscillation, a lock's keypad sound) is not the
    // device's own, though the floorplan takes any switch for it.
    let more_than_switches = main
        .iter()
        .any(|entity| says_what_it_is(entity.capabilities.kind()));
    let look = Some(crate::floorplan::look_for(&entities, &home.states)).filter(|look| {
        !more_than_switches
            || !main.iter().any(|entity| {
                look.switch.as_ref() == Some(&entity.id)
                    && entity.capabilities.kind() == EntityKind::Switch
            })
    });
    let reading = look.as_ref().and_then(|look| look.reading.clone());

    let first = |wanted: &dyn Fn(EntityKind) -> bool| {
        main.iter()
            .copied()
            .find(|entity| wanted(entity.capabilities.kind()))
    };
    // A light first, as on the floorplan.
    let switched = first(&|kind| kind == EntityKind::Light).or_else(|| {
        first(&|kind| switchable(kind) && !(more_than_switches && kind == EntityKind::Switch))
    });
    if let Some(entity) = switched {
        let peers: Vec<&Entity> = main
            .iter()
            .copied()
            .filter(|other| other.capabilities.kind() == entity.capabilities.kind())
            .collect();
        // Several of a kind, such as a power strip: one switch wouldn't say which it is.
        if peers.len() > 1 {
            let lit = peers
                .iter()
                .filter(|peer| on(reported(peer).and_then(|s| s.state.as_ref())) == Some(true))
                .count();
            return Glance {
                words: Some(format!("{lit} of {} on", peers.len())),
                offline: peers.iter().all(|peer| away(peer)),
                switch: None,
            };
        }
        return Glance {
            words: reading,
            offline: away(entity),
            switch: Some((
                entity.clone(),
                on(reported(entity).and_then(|state| state.state.as_ref())),
            )),
        };
    }

    // Otherwise what the floorplan writes on it, or what the device itself says.
    let spoken = speaks_for(&main);
    Glance {
        words: reading.or_else(|| {
            let entity = spoken?;
            let state = reported(entity).filter(|state| state.state.is_some())?;
            Some(crate::device::reading_of(entity, state))
        }),
        offline: look.is_some_and(|look| look.offline) || spoken.is_some_and(away),
        switch: None,
    }
}

/// Whether an entity of this kind is what its device is: a lock, a garage door, a vacuum. Not
/// what a device measures, nor what is set, pressed or happens on it.
fn says_what_it_is(kind: EntityKind) -> bool {
    !matches!(
        kind,
        EntityKind::Sensor
            | EntityKind::BinarySensor
            | EntityKind::Switch
            | EntityKind::Number
            | EntityKind::Select
            | EntityKind::Text
            | EntityKind::Date
            | EntityKind::Time
            | EntityKind::Datetime
            | EntityKind::Button
            | EntityKind::Scene
            | EntityKind::Notify
            | EntityKind::Event
            | EntityKind::Image
            | EntityKind::Update
    )
}

/// The entity whose state says what a device is doing: the lock and not whether its door is
/// shut, the garage door and not what is in its way. A device that only measures has one when
/// it measures one thing: "OK" or "21" from one of several wouldn't say what is.
fn speaks_for<'a>(main: &[&'a Entity]) -> Option<&'a Entity> {
    let kind = |entity: &Entity| entity.capabilities.kind();
    let is = main
        .iter()
        .copied()
        .find(|entity| says_what_it_is(kind(entity)));
    if is.is_some() {
        return is;
    }
    let mut measured = main
        .iter()
        .copied()
        .filter(|entity| matches!(kind(entity), EntityKind::Sensor | EntityKind::BinarySensor));
    let only = measured.next()?;
    measured.next().is_none().then_some(only)
}

/// The end of a device's row: drawn again when what it says changes, and not with every reading
/// in the home.
pub(super) fn cell(live: crate::Live, device: DeviceId) -> impl IntoView {
    let controls = expect_context::<Controls>();
    let glance = Memo::new(move |_| live.home.with(|home| glance(home, &device)));
    move || {
        let Glance {
            words,
            offline,
            switch,
        } = glance.get();
        let failure = switch.as_ref().map(|(entity, _)| {
            let id = entity.id.clone();
            move || {
                controls
                    .failures
                    .with(|failures| failures.get(&id).cloned())
                    .map(|why| view! { <span class="why">{why}</span> })
            }
        });
        view! {
            <span class="cell glance" role="cell" class:offline=offline>
                {if offline {
                    Some(view! { <span class="badge">"offline"</span> }.into_any())
                } else {
                    words.map(|words| view! { <span class="glance-words">{words}</span> }.into_any())
                }}
                {switch.map(|(entity, on)| knob(&entity, on, offline, controls))}
                {failure}
            </span>
        }
    }
}

#[cfg(test)]
mod tests {
    use irori_types::{Capabilities, EntityState};
    use serde_json::{Value, json};

    use super::*;

    /// An entity of the device `thing`, from its id, its kind's capabilities and what its
    /// description adds.
    fn entity(id: &str, capabilities: Capabilities) -> Entity {
        Entity {
            table: None,
            description: None,
            id: id.parse().expect("a valid entity id"),
            protocol: "demo".parse().expect("a valid protocol id"),
            unique_id: id.replace('.', "-").parse().expect("a valid unique id"),
            name: "Thing".parse().expect("a valid name"),
            device_id: Some("thing".parse().expect("a valid device id")),
            area_id: None,
            capabilities,
            entity_category: None,
        }
    }

    fn light(id: &str) -> Entity {
        let plain = serde_json::from_value(json!({})).expect("a light that only switches");
        entity(id, Capabilities::Light(plain))
    }

    fn switch(id: &str) -> Entity {
        entity(id, Capabilities::Switch(Default::default()))
    }

    /// What a door's contact can say.
    fn contact() -> Capabilities {
        let door = serde_json::from_value(json!({"device_class": "door"})).expect("a contact");
        Capabilities::BinarySensor(door)
    }

    fn says(id: &str, availability: &str, state: State) -> EntityState {
        let at = "2026-10-08T12:00:00Z".parse().expect("a valid timestamp");
        EntityState {
            entity_id: id.parse().expect("a valid entity id"),
            availability: serde_json::from_value(json!(availability)).expect("an availability"),
            state: Some(state),
            attributes: Default::default(),
            last_changed: at,
            last_updated: at,
            last_reported: at,
            context: irori_types::Context {
                id: "01K5B2Q9A1B2C3D4E5F6G7H8J9"
                    .parse()
                    .expect("a valid context id"),
                parent_id: None,
                origin: irori_types::Origin::System,
            },
        }
    }

    fn on_or_off(on: bool) -> Value {
        json!({ "on": on })
    }

    fn lit(id: &str, on: bool) -> EntityState {
        let state = serde_json::from_value(on_or_off(on)).expect("a light's state");
        says(id, "available", State::Light(state))
    }

    fn switched(id: &str, on: bool) -> EntityState {
        let state = serde_json::from_value(on_or_off(on)).expect("a switch's state");
        says(id, "available", State::Switch(state))
    }

    fn look(entities: Vec<Entity>, states: Vec<EntityState>) -> Glance {
        let home = Home {
            entities,
            states,
            ..Home::default()
        };
        glance(&home, &"thing".parse().expect("a valid device id"))
    }

    /// The id of what a row switches, and whether that is on.
    fn switches(glance: &Glance) -> Option<(&str, Option<bool>)> {
        glance
            .switch
            .as_ref()
            .map(|(entity, on)| (entity.id.as_str(), *on))
    }

    #[test]
    fn a_light_has_its_switch() {
        for on in [true, false] {
            let row = look(vec![light("light.lamp")], vec![lit("light.lamp", on)]);
            assert_eq!(switches(&row), Some(("light.lamp", Some(on))));
            assert!(!row.offline);
        }
    }

    #[test]
    fn a_fan_has_a_switch_though_the_floorplan_gives_it_none() {
        let fan = entity("fan.tower", Capabilities::Fan(Default::default()));
        let turning = serde_json::from_value(on_or_off(true)).expect("a fan's state");
        let row = look(
            vec![fan],
            vec![says("fan.tower", "available", State::Fan(turning))],
        );
        assert_eq!(switches(&row), Some(("fan.tower", Some(true))));
    }

    /// The floorplan takes any switch for the device's own. In a list it would turn on the wrong
    /// thing, or hide that a door is unlocked.
    #[test]
    fn a_switch_beside_what_a_device_is_does_not_stand_for_it() {
        let turning = serde_json::from_value(on_or_off(false)).expect("a fan's state");
        let fan = look(
            vec![
                switch("switch.oscillation"),
                entity("fan.tower", Capabilities::Fan(Default::default())),
            ],
            vec![
                switched("switch.oscillation", true),
                says("fan.tower", "available", State::Fan(turning)),
            ],
        );
        assert_eq!(switches(&fan), Some(("fan.tower", Some(false))));

        let unlocked = serde_json::from_value(json!({"state": "unlocked"})).expect("a lock's");
        let lock = look(
            vec![
                switch("switch.keypad_sound"),
                entity("lock.front", Capabilities::Lock(Default::default())),
            ],
            vec![
                switched("switch.keypad_sound", true),
                says("lock.front", "available", State::Lock(unlocked)),
            ],
        );
        assert_eq!(switches(&lock), None);
        assert_eq!(lock.words.as_deref(), Some("Unlocked"));
    }

    /// One switch wouldn't say which socket it is.
    #[test]
    fn a_power_strip_counts_instead_of_switching() {
        let row = look(
            vec![switch("switch.left"), switch("switch.right")],
            vec![
                switched("switch.left", true),
                switched("switch.right", false),
            ],
        );
        assert_eq!(row.words.as_deref(), Some("1 of 2 on"));
        assert_eq!(row.switch, None);
    }

    /// A child lock or a status light is a setting: it neither counts nor gets the switch.
    #[test]
    fn a_setting_is_not_what_a_device_is() {
        let mut child_lock = switch("switch.child_lock");
        child_lock.entity_category = Some(irori_types::EntityCategory::Config);
        let row = look(
            vec![child_lock, switch("switch.plug")],
            vec![
                switched("switch.child_lock", false),
                switched("switch.plug", true),
            ],
        );
        assert_eq!(switches(&row), Some(("switch.plug", Some(true))));
    }

    /// A smart lock that also feels its door: a shut door is not a locked one.
    #[test]
    fn a_lock_says_whether_it_is_locked_and_not_whether_its_door_is_shut() {
        let door = entity("binary_sensor.door", contact());
        let lock = entity("lock.front", Capabilities::Lock(Default::default()));
        let shut = serde_json::from_value(on_or_off(false)).expect("a contact's state");
        let unlocked = serde_json::from_value(json!({"state": "unlocked"})).expect("a lock's");
        let row = look(
            vec![door, lock],
            vec![
                says("binary_sensor.door", "available", State::BinarySensor(shut)),
                says("lock.front", "available", State::Lock(unlocked)),
            ],
        );
        assert_eq!(row.words.as_deref(), Some("Unlocked"));
    }

    #[test]
    fn one_measurement_is_said_and_one_of_several_is_not() {
        let shut = || {
            let shut = serde_json::from_value(on_or_off(false)).expect("a contact's state");
            State::BinarySensor(shut)
        };
        let left = || entity("binary_sensor.left", contact());
        let one = look(
            vec![left()],
            vec![says("binary_sensor.left", "available", shut())],
        );
        assert_eq!(one.words.as_deref(), Some("Closed"));
        let two = look(
            vec![left(), entity("binary_sensor.right", contact())],
            vec![
                says("binary_sensor.left", "available", shut()),
                says("binary_sensor.right", "available", shut()),
            ],
        );
        assert_eq!(two.words, None);
    }

    /// A stray thumb shouldn't sound an alarm.
    #[test]
    fn a_siren_gets_no_switch() {
        let siren = entity("siren.hall", Capabilities::Siren(Default::default()));
        let quiet = serde_json::from_value(on_or_off(false)).expect("a siren's state");
        let row = look(
            vec![siren],
            vec![says("siren.hall", "available", State::Siren(quiet))],
        );
        assert_eq!(row.switch, None);
        assert!(row.words.is_some());
    }

    #[test]
    fn a_device_that_is_away_says_so() {
        let away = serde_json::from_value(on_or_off(true)).expect("a light's state");
        let row = look(
            vec![light("light.lamp")],
            vec![says("light.lamp", "unavailable", State::Light(away))],
        );
        assert!(row.offline);
    }

    #[test]
    fn a_device_with_nothing_to_say_says_nothing() {
        assert_eq!(look(vec![light("light.lamp")], Vec::new()).words, None);
        assert_eq!(look(Vec::new(), Vec::new()), Glance::default());
    }
}
