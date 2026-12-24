//! The entity format: what an extension that reads entities and states through the API (an
//! automation engine, its page) can parse. See `docs/specs/extensions.md` §5.
//!
//! Extensions parse what they're sent strictly, as Irori itself does, so one built before a kind
//! or a field existed can't read it: an unknown kind in an entity id, or an unknown field, fails
//! the whole message. Each extension says which format it reads (`entity_format` in its
//! manifest), and Irori sends it entities and states in that format: the kinds it had, without
//! the fields added since.
//!
//! **Changing the format.** Anything that changes what an `Entity` or `EntityState` looks like on
//! the wire (a new kind, a new field) bumps [`ENTITY_FORMAT`] and teaches [`entity_for`] and
//! [`state_for`] to leave it out for older readers.

use crate::{Capabilities, Entity, EntityKind, EntityState, State, WaterHeaterMode};

/// The format this build writes.
///
/// 1. The first: `light`, `switch`, `sensor`, `binary_sensor`.
/// 2. Adds `entity_category` on entities, `options` on text sensors, and Home Assistant's full
///    lists of sensor and binary sensor classes.
/// 3. Adds `number`.
/// 4. Adds `select`.
/// 5. Adds `text`.
/// 6. Adds `button`.
/// 7. Adds `event`.
/// 8. Adds `cover`.
/// 9. Adds `lock`.
/// 10. Adds `fan`.
/// 11. Adds `valve`.
/// 12. Adds `siren`.
/// 13. Adds `climate`.
/// 14. Adds `water_heater`.
/// 15. Adds `humidifier`.
/// 16. Adds `media_player`.
/// 17. Adds `update`.
/// 18. Adds `alarm_control_panel`.
/// 19. Adds `date`, `time` and `datetime`.
/// 20. Adds `vacuum`.
/// 21. Adds `lawn_mower`.
/// 22. Adds `scene`.
/// 23. Adds `device_tracker`.
/// 24. Adds `timer`.
/// 25. Adds `schedule`.
/// 26. Adds `camera`.
/// 27. Adds live video (`live`, `qualities`), turning (`pan_tilt`, `zoom`, `presets`) and
///     talking through it (`talk`) to cameras' capabilities, and `presets` to their state.
/// 28. Adds `image`, `notify`, `remote`, `weather`, `calendar` and `todo`.
/// 29. Lets a water heater name modes of its own beside Home Assistant's (`manual_heating`).
///     An older reader isn't sent a water heater that has one, nor its states.
/// 30. Adds `description` and `table` on entities.
/// 31. Adds `update` and `remove` to to-do lists' capabilities and `items` to their state, and
///     `next` to calendars' state.
pub const ENTITY_FORMAT: u32 = 31;

/// A water heater naming a mode of its own, which format 29 added.
/// Whether a reader of `format` is never sent this entity, nor any of its states, whatever kind
/// it is: a water heater with modes of its own, before format 29.
pub fn hides(format: u32, capabilities: &Capabilities) -> bool {
    format < 29 && has_own_modes(capabilities)
}

fn has_own_modes(capabilities: &Capabilities) -> bool {
    matches!(capabilities, Capabilities::WaterHeater(caps) if caps.operation_modes.iter().any(WaterHeaterMode::is_own))
}

/// The camera capabilities format 27 added, which an older reader is sent without.
const CAMERA_27_CAPABILITIES: &[&str] =
    &["live", "qualities", "pan_tilt", "zoom", "presets", "talk"];

pub(crate) fn first() -> u32 {
    1
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
pub(crate) fn is_first(format: &u32) -> bool {
    *format == 1
}

impl EntityKind {
    /// The first entity format that has this kind. A reader of an older one is never sent it.
    pub fn since_format(self) -> u32 {
        match self {
            Self::Light | Self::Switch | Self::Sensor | Self::BinarySensor => 1,
            Self::Number => 3,
            Self::Select => 4,
            Self::Text => 5,
            Self::Button => 6,
            Self::Event => 7,
            Self::Cover => 8,
            Self::Lock => 9,
            Self::Fan => 10,
            Self::Valve => 11,
            Self::Siren => 12,
            Self::Climate => 13,
            Self::WaterHeater => 14,
            Self::Humidifier => 15,
            Self::MediaPlayer => 16,
            Self::Update => 17,
            Self::AlarmControlPanel => 18,
            Self::Date | Self::Time | Self::Datetime => 19,
            Self::Vacuum => 20,
            Self::LawnMower => 21,
            Self::Scene => 22,
            Self::DeviceTracker => 23,
            Self::Timer => 24,
            Self::Schedule => 25,
            Self::Camera => 26,
            Self::Image
            | Self::Notify
            | Self::Remote
            | Self::Weather
            | Self::Calendar
            | Self::Todo => 28,
        }
    }
}

/// Whether a reader of `format` can be sent entities of `kind`.
pub fn readable(format: u32, kind: EntityKind) -> bool {
    kind.since_format() <= format
}

/// The sensor classes the first format had, by name. A reader of it fails on any other.
const FIRST_SENSOR_CLASSES: &[&str] = &[
    "temperature",
    "humidity",
    "illuminance",
    "pressure",
    "power",
    "energy",
    "voltage",
    "current",
    "battery",
    "co2",
    "pm25",
    "signal_strength",
    "distance",
];

/// The binary sensor classes the first format had.
const FIRST_BINARY_SENSOR_CLASSES: &[&str] = &[
    "motion",
    "occupancy",
    "door",
    "window",
    "moisture",
    "smoke",
    "gas",
    "vibration",
    "plug",
    "connectivity",
    "problem",
    "battery",
];

/// A class as a first-format reader knows it: the same, the older one a newer class was split
/// out of (`presence` was `occupancy`), or none.
fn first_format_class(kind: &str, class: &str) -> Option<&'static str> {
    let (known, folded): (&[&str], &[(&str, &str)]) = match kind {
        "sensor" => (
            FIRST_SENSOR_CLASSES,
            &[("atmospheric_pressure", "pressure")],
        ),
        "binary_sensor" => (
            FIRST_BINARY_SENSOR_CLASSES,
            &[
                ("presence", "occupancy"),
                ("garage_door", "door"),
                ("opening", "window"),
                ("safety", "problem"),
            ],
        ),
        // Switch classes haven't changed.
        _ => return None,
    };
    known
        .iter()
        .find(|known| **known == class)
        .copied()
        .or_else(|| {
            folded
                .iter()
                .find(|(new, _)| *new == class)
                .map(|(_, old)| *old)
        })
}

/// `entity` as a reader of `format` can parse it, or `None` if its kind is newer than that.
pub fn entity_for(format: u32, entity: &Entity) -> Option<serde_json::Value> {
    if !readable(format, entity.id.kind()) {
        return None;
    }
    if hides(format, &entity.capabilities) {
        return None;
    }
    let mut value = serde_json::to_value(entity).ok()?;
    if format < 2
        && let Some(object) = value.as_object_mut()
    {
        object.remove("entity_category");
        if let Some(capabilities) = object
            .get_mut("capabilities")
            .and_then(serde_json::Value::as_object_mut)
        {
            capabilities.remove("options");
            let kind = capabilities
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if kind != "switch"
                && let Some(class) = capabilities
                    .get("device_class")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            {
                match first_format_class(&kind, &class) {
                    Some(old) => {
                        capabilities.insert("device_class".into(), old.into());
                    }
                    None => {
                        capabilities.remove("device_class");
                    }
                }
            }
        }
    }
    if format < 30
        && let Some(object) = value.as_object_mut()
    {
        object.remove("description");
        object.remove("table");
    }
    if format < 31
        && entity.id.kind() == EntityKind::Todo
        && let Some(capabilities) = value
            .get_mut("capabilities")
            .and_then(serde_json::Value::as_object_mut)
    {
        capabilities.remove("update");
        capabilities.remove("remove");
    }
    if format < 27
        && entity.id.kind() == EntityKind::Camera
        && let Some(capabilities) = value
            .get_mut("capabilities")
            .and_then(serde_json::Value::as_object_mut)
    {
        for field in CAMERA_27_CAPABILITIES {
            capabilities.remove(*field);
        }
    }
    Some(value)
}

/// `state` as a reader of `format` can parse it, or `None` if its entity's kind is newer than
/// that. A camera's `presets` came in format 27, a list's `items` and a calendar's `next` in 31.
pub fn state_for(format: u32, state: &EntityState) -> Option<serde_json::Value> {
    if !readable(format, state.entity_id.kind()) {
        return None;
    }
    // An older reader can't parse a mode of the heater's own. Its entity isn't sent either
    // (`entity_for`); callers that have the entity also drop its other states (`hides`).
    if format < 29
        && let Some(State::WaterHeater(heater)) = &state.state
        && heater.operation_mode.is_own()
    {
        return None;
    }
    let mut value = serde_json::to_value(state).ok()?;
    if format < 27
        && state.entity_id.kind() == EntityKind::Camera
        && let Some(state) = value
            .get_mut("state")
            .and_then(serde_json::Value::as_object_mut)
    {
        state.remove("presets");
    }
    if format < 31
        && let Some(object) = value
            .get_mut("state")
            .and_then(serde_json::Value::as_object_mut)
    {
        match state.entity_id.kind() {
            EntityKind::Todo => object.remove("items"),
            EntityKind::Calendar => object.remove("next"),
            _ => None,
        };
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIAGNOSTIC_TEXT_SENSOR: &str = r#"{
        "id": "sensor.washer_program", "protocol": "esphome", "unique_id": "w-program",
        "name": "Program",
        "capabilities": {"kind": "sensor", "value_type": "text", "options": ["wash", "rinse"]},
        "entity_category": "diagnostic"
    }"#;

    /// What a reader of the first format was built with: these fields and no others.
    #[test]
    fn a_first_format_reader_gets_only_what_it_knows() {
        let entity: Entity = serde_json::from_str(DIAGNOSTIC_TEXT_SENSOR).expect("valid");
        let old = entity_for(1, &entity).expect("a sensor is in the first format");
        assert_eq!(
            old,
            serde_json::json!({
                "id": "sensor.washer_program", "protocol": "esphome", "unique_id": "w-program",
                "name": "Program",
                "capabilities": {"kind": "sensor", "value_type": "text"},
            })
        );
        let now = entity_for(ENTITY_FORMAT, &entity).expect("current");
        assert_eq!(now, serde_json::to_value(&entity).expect("ser"));
    }

    #[test]
    fn a_reader_is_never_sent_a_kind_newer_than_its_format() {
        let timeout: Entity = serde_json::from_str(
            r#"{"id": "number.hallway_timeout", "protocol": "esphome", "unique_id": "t",
                "name": "Timeout", "capabilities": {"kind": "number", "min": 5, "max": 600, "step": 5}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(2, &timeout), None);
        assert_eq!(entity_for(1, &timeout), None);
        assert!(entity_for(3, &timeout).is_some());
        let mode: Entity = serde_json::from_str(
            r#"{"id": "select.heater_mode", "protocol": "esphome", "unique_id": "m",
                "name": "Mode", "capabilities": {"kind": "select", "options": ["eco", "comfort"]}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(3, &mode), None);
        assert!(entity_for(4, &mode).is_some());
        let message: Entity = serde_json::from_str(
            r#"{"id": "text.display", "protocol": "esphome", "unique_id": "d",
                "name": "Display", "capabilities": {"kind": "text"}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(4, &message), None);
        assert!(entity_for(5, &message).is_some());
        let restart: Entity = serde_json::from_str(
            r#"{"id": "button.restart", "protocol": "esphome", "unique_id": "r",
                "name": "Restart", "capabilities": {"kind": "button"}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(5, &restart), None);
        assert!(entity_for(6, &restart).is_some());
        let remote: Entity = serde_json::from_str(
            r#"{"id": "event.remote", "protocol": "zigbee", "unique_id": "e",
                "name": "Remote", "capabilities": {"kind": "event", "event_types": ["single"]}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(6, &remote), None);
        assert!(entity_for(7, &remote).is_some());
        let blind: Entity = serde_json::from_str(
            r#"{"id": "cover.blind", "protocol": "esphome", "unique_id": "b",
                "name": "Blind", "capabilities": {"kind": "cover"}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(7, &blind), None);
        assert!(entity_for(8, &blind).is_some());
        let door: Entity = serde_json::from_str(
            r#"{"id": "lock.door", "protocol": "esphome", "unique_id": "d",
                "name": "Door", "capabilities": {"kind": "lock"}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(8, &door), None);
        assert!(entity_for(9, &door).is_some());
        let ceiling: Entity = serde_json::from_str(
            r#"{"id": "fan.ceiling", "protocol": "zigbee", "unique_id": "c",
                "name": "Ceiling", "capabilities": {"kind": "fan", "speed_count": 3}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(9, &ceiling), None);
        assert!(entity_for(10, &ceiling).is_some());
        let shutoff: Entity = serde_json::from_str(
            r#"{"id": "valve.main", "protocol": "esphome", "unique_id": "m",
                "name": "Main", "capabilities": {"kind": "valve"}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(10, &shutoff), None);
        assert!(entity_for(11, &shutoff).is_some());
        let alarm: Entity = serde_json::from_str(
            r#"{"id": "siren.hall", "protocol": "esphome", "unique_id": "h",
                "name": "Hall", "capabilities": {"kind": "siren"}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(11, &alarm), None);
        assert!(entity_for(12, &alarm).is_some());
        let thermostat: Entity = serde_json::from_str(
            r#"{"id": "climate.hall", "protocol": "esphome", "unique_id": "c",
                "name": "Hall", "capabilities": {"kind": "climate", "hvac_modes": ["heat"],
                "min_temp": 5, "max_temp": 30, "temp_step": 0.5}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(12, &thermostat), None);
        assert!(entity_for(13, &thermostat).is_some());
        let tank: Entity = serde_json::from_str(
            r#"{"id": "water_heater.tank", "protocol": "esphome", "unique_id": "w",
                "name": "Tank", "capabilities": {"kind": "water_heater",
                "operation_modes": ["eco"], "min_temp": 40, "max_temp": 65, "temp_step": 1}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(13, &tank), None);
        assert!(entity_for(14, &tank).is_some());
        let dryer: Entity = serde_json::from_str(
            r#"{"id": "humidifier.basement", "protocol": "mqtt", "unique_id": "d",
                "name": "Basement", "capabilities": {"kind": "humidifier",
                "humidity": {"min": 35, "max": 80}}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(14, &dryer), None);
        assert!(entity_for(15, &dryer).is_some());
        let tv: Entity = serde_json::from_str(
            r#"{"id": "media_player.living_room", "protocol": "cast", "unique_id": "t",
                "name": "Living room", "capabilities": {"kind": "media_player",
                "device_class": "tv", "volume": true, "turn_on": true, "turn_off": true}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(15, &tv), None);
        assert!(entity_for(16, &tv).is_some());
        let firmware: Entity = serde_json::from_str(
            r#"{"id": "update.plug_firmware", "protocol": "zigbee", "unique_id": "p",
                "name": "Firmware", "capabilities": {"kind": "update",
                "device_class": "firmware", "install": true}}"#,
        )
        .expect("valid");
        assert_eq!(entity_for(16, &firmware), None);
        assert!(entity_for(17, &firmware).is_some());
    }

    /// A reader before format 30 gets an entity without its description, which it would fail on.
    #[test]
    fn a_description_reaches_only_a_new_reader() {
        let entity: Entity = serde_json::from_str(
            r#"{"id": "number.bath", "protocol": "echonet", "unique_id": "b",
                "name": "Bath water temperature", "description": "Temperature the bath is kept at.",
                "table": {"title": "Bath", "row": "Now", "column": "Temperature"},
                "capabilities": {"kind": "number", "min": 35, "max": 48, "step": 1}}"#,
        )
        .expect("valid");
        let old = entity_for(29, &entity).expect("numbers are in format 29");
        assert!(old.get("description").is_none(), "{old}");
        assert!(old.get("table").is_none(), "{old}");
        let now = entity_for(ENTITY_FORMAT, &entity).expect("current");
        assert_eq!(now["description"], "Temperature the bath is kept at.");
        assert_eq!(now["table"]["row"], "Now");

        let empty = r#"{"id": "number.bath", "protocol": "echonet", "unique_id": "b",
            "name": "Bath", "description": "", "capabilities": {"kind": "number", "min": 35,
            "max": 48, "step": 1}}"#;
        assert!(serde_json::from_str::<Entity>(empty).is_err());
    }

    /// A format-30 reader still gets lists and calendars, without what came after.
    #[test]
    fn a_lists_items_and_a_calendars_next_event_reach_only_a_new_reader() {
        let list: Entity = serde_json::from_str(
            r#"{"id": "todo.shopping", "protocol": "helpers", "unique_id": "s",
                "name": "Shopping", "capabilities": {"kind": "todo", "add": true,
                "update": true, "remove": true}}"#,
        )
        .expect("valid");
        assert_eq!(
            entity_for(30, &list).expect("lists are in format 28")["capabilities"],
            serde_json::json!({"kind": "todo", "add": true})
        );
        assert_eq!(
            entity_for(ENTITY_FORMAT, &list).expect("current")["capabilities"]["update"],
            true
        );

        let state = |id: &str, state: serde_json::Value| -> EntityState {
            serde_json::from_value(serde_json::json!({
                "entity_id": id, "availability": "available", "state": state,
                "last_changed": "2026-11-01T08:21:54Z", "last_updated": "2026-11-01T08:21:54Z",
                "last_reported": "2026-11-01T08:21:54Z",
                "context": {"id": "01K5B2Q7M0N1P2Q3R4S5T6V7W8",
                            "origin": {"type": "device", "protocol": "helpers"}}
            }))
            .expect("valid")
        };
        let milk = state(
            "todo.shopping",
            serde_json::json!({"kind": "todo", "open": 1,
                "items": [{"id": "1", "text": "Milk", "done": false}]}),
        );
        assert_eq!(
            state_for(30, &milk).expect("readable")["state"],
            serde_json::json!({"kind": "todo", "open": 1})
        );
        let now = state_for(ENTITY_FORMAT, &milk).expect("readable");
        assert_eq!(now["state"]["items"][0]["text"], "Milk");

        let event =
            serde_json::json!({"summary": "Bins", "start": "2026-11-20", "end": "2026-11-21"});
        let bins = state(
            "calendar.bins",
            serde_json::json!({"kind": "calendar", "on": true, "event": event, "next": event}),
        );
        assert_eq!(
            state_for(30, &bins).expect("readable")["state"],
            serde_json::json!({"kind": "calendar", "on": true, "event": event})
        );
        let now = state_for(ENTITY_FORMAT, &bins).expect("readable");
        assert_eq!(now["state"]["next"], event);
    }

    /// A format-26 reader (Automations before 1.6.0) still gets cameras, without what came
    /// after: it would fail on the fields it doesn't know.
    #[test]
    fn a_camera_reaches_an_older_reader_without_live_video_or_turning() {
        let camera: Entity = serde_json::from_str(
            r#"{"id": "camera.driveway", "protocol": "onvif", "unique_id": "d",
                "name": "Driveway", "capabilities": {"kind": "camera", "motion_detection": true,
                "live": true, "qualities": ["low", "high"], "pan_tilt": true, "presets": true,
                "talk": true}}"#,
        )
        .expect("valid");
        let old = entity_for(26, &camera).expect("cameras are in format 26");
        assert_eq!(
            old["capabilities"],
            serde_json::json!({"kind": "camera", "on_off": false, "motion_detection": true})
        );
        assert_eq!(entity_for(25, &camera), None);
        let now = entity_for(ENTITY_FORMAT, &camera).expect("current");
        assert_eq!(now["capabilities"]["pan_tilt"], true);
        assert_eq!(now["capabilities"]["talk"], true);

        let state: EntityState = serde_json::from_str(
            r#"{"entity_id": "camera.driveway", "availability": "available",
                "state": {"kind": "camera", "state": "idle",
                          "presets": [{"id": "1", "name": "Gate"}]},
                "last_changed": "2026-11-01T08:21:54Z", "last_updated": "2026-11-01T08:21:54Z",
                "last_reported": "2026-11-01T08:21:54Z",
                "context": {"id": "01K5B2Q7M0N1P2Q3R4S5T6V7W8",
                            "origin": {"type": "device", "protocol": "onvif"}}}"#,
        )
        .expect("valid");
        let old = state_for(26, &state).expect("readable");
        assert_eq!(
            old["state"],
            serde_json::json!({"kind": "camera", "state": "idle"})
        );
        let now = state_for(ENTITY_FORMAT, &state).expect("readable");
        assert_eq!(now["state"]["presets"][0]["name"], "Gate");
    }

    /// A water heater with modes of its own reaches only a format-29 reader: an older one would
    /// fail on a mode it doesn't know. One with only Home Assistant's modes still reaches it.
    #[test]
    fn a_water_heater_with_its_own_modes_reaches_only_a_new_reader() {
        let tank: Entity = serde_json::from_str(
            r#"{"id": "water_heater.tank", "protocol": "echonet", "unique_id": "w",
                "name": "Tank", "capabilities": {"kind": "water_heater",
                "operation_modes": ["auto", "manual_heating", "manual_no_heating"],
                "min_temp": 0, "max_temp": 100, "temp_step": 1}}"#,
        )
        .expect("a device can name its own modes");
        assert_eq!(entity_for(28, &tank), None);
        let now = entity_for(ENTITY_FORMAT, &tank).expect("current");
        assert_eq!(now["capabilities"]["operation_modes"][1], "manual_heating");

        let state = |mode: &str| -> EntityState {
            serde_json::from_value(serde_json::json!({
                "entity_id": "water_heater.tank", "availability": "available",
                "state": {"kind": "water_heater", "operation_mode": mode},
                "last_changed": "2026-11-01T08:21:54Z", "last_updated": "2026-11-01T08:21:54Z",
                "last_reported": "2026-11-01T08:21:54Z",
                "context": {"id": "01K5B2Q7M0N1P2Q3R4S5T6V7W8",
                            "origin": {"type": "device", "protocol": "echonet"}}
            }))
            .expect("valid")
        };
        assert_eq!(state_for(28, &state("manual_heating")), None);
        assert!(state_for(28, &state("eco")).is_some());
        assert!(state_for(ENTITY_FORMAT, &state("manual_heating")).is_some());

        let eco: Entity = serde_json::from_str(
            r#"{"id": "water_heater.boiler", "protocol": "esphome", "unique_id": "b",
                "name": "Boiler", "capabilities": {"kind": "water_heater",
                "operation_modes": ["eco"], "min_temp": 40, "max_temp": 65, "temp_step": 1}}"#,
        )
        .expect("valid");
        assert!(entity_for(28, &eco).is_some());
    }

    /// Every `const` and `enum` string in a schema: an enum's names however schemars lays them out.
    fn names<'a>(schema: &'a serde_json::Value, into: &mut Vec<&'a str>) {
        match schema {
            serde_json::Value::Object(object) => {
                for (key, value) in object {
                    match (key.as_str(), value) {
                        ("const", serde_json::Value::String(name)) => into.push(name),
                        ("enum", serde_json::Value::Array(list)) => {
                            into.extend(list.iter().filter_map(serde_json::Value::as_str));
                        }
                        _ => names(value, into),
                    }
                }
            }
            serde_json::Value::Array(list) => list.iter().for_each(|v| names(v, into)),
            _ => {}
        }
    }

    /// Every class there is now reaches a first-format reader as one of its own, or not at all.
    #[test]
    fn a_first_format_reader_only_ever_sees_its_own_classes() {
        let schemas = crate::schemas();
        let entity_schema = schemas
            .iter()
            .find(|doc| doc.name == "entity")
            .expect("an entity schema");
        let defs = &entity_schema.schema.as_value()["$defs"];
        for (kind, enum_name, first) in [
            ("sensor", "SensorClass", FIRST_SENSOR_CLASSES),
            (
                "binary_sensor",
                "BinarySensorClass",
                FIRST_BINARY_SENSOR_CLASSES,
            ),
        ] {
            let mut all = Vec::new();
            names(&defs[enum_name], &mut all);
            assert!(all.len() > first.len(), "{enum_name}");
            for class in all {
                let capabilities = if kind == "sensor" {
                    serde_json::json!({"kind": "sensor", "value_type": "number", "device_class": class})
                } else {
                    serde_json::json!({"kind": "binary_sensor", "device_class": class})
                };
                let entity: Entity = serde_json::from_value(serde_json::json!({
                    "id": format!("{kind}.x"), "protocol": "p", "unique_id": "u", "name": "X",
                    "capabilities": capabilities,
                }))
                .expect("valid");
                let old = entity_for(1, &entity).expect("in the first format");
                match old["capabilities"]["device_class"].as_str() {
                    Some(sent) => assert!(first.contains(&sent), "{class} sent as {sent}"),
                    None => assert!(!first.contains(&class), "{class} dropped"),
                }
            }
        }
        // A split-out class goes back to what it was part of.
        let presence: Entity = serde_json::from_value(serde_json::json!({
            "id": "binary_sensor.desk", "protocol": "p", "unique_id": "u", "name": "Desk",
            "capabilities": {"kind": "binary_sensor", "device_class": "presence"},
        }))
        .expect("valid");
        assert_eq!(
            entity_for(1, &presence).expect("sent")["capabilities"]["device_class"],
            "occupancy"
        );
    }

    #[test]
    fn every_kind_is_in_the_current_format() {
        for kind in EntityKind::ALL {
            assert!(readable(ENTITY_FORMAT, *kind), "{kind}");
        }
    }
}
