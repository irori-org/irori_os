//! From a Eufy device to Irori's device and entities, and a reading to a state.

use std::collections::BTreeMap;

use irori_types::{
    BinarySensorCapabilities, BinarySensorClass, BinarySensorState, CameraCapabilities,
    CameraState, CameraStatus, Capabilities, DeviceDescription, EntityCategory, EntityDescription,
    EventCapabilities, EventClass, EventState, LiveQuality, Name, SelectCapabilities, SelectState,
    SensorCapabilities, SensorClass, SensorState, SensorValue, SensorValueType, State, StateClass,
    UniqueId,
};
use serde_json::Value;

use crate::link::Listed;

/// Eufy's guard modes: the number a camera takes, and the option.
pub const GUARD_MODES: [(u8, &str); 9] = [
    (0, "away"),
    (1, "home"),
    (2, "schedule"),
    (3, "custom1"),
    (4, "custom2"),
    (5, "custom3"),
    (6, "off"),
    (47, "geofence"),
    (63, "disarmed"),
];

pub const CAMERA: &str = "camera";
pub const GUARD_MODE: &str = "guard_mode";
pub const DOORBELL: &str = "doorbell";
pub const MOTION: &str = "motion";

/// Something a camera notices: an entity that is on for a while after each event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Detection {
    pub key: &'static str,
    name: &'static str,
    class: BinarySensorClass,
    /// The library's names for it.
    events: &'static [&'static str],
}

pub const DETECTIONS: [Detection; 5] = [
    Detection {
        key: MOTION,
        name: "Motion",
        class: BinarySensorClass::Motion,
        events: &["motion"],
    },
    Detection {
        key: "person",
        name: "Person",
        class: BinarySensorClass::Occupancy,
        // A person whose face is known, or not known.
        events: &["personDetected", "strangerDetected"],
    },
    Detection {
        key: "pet",
        name: "Pet",
        class: BinarySensorClass::Occupancy,
        events: &["petDetection", "dogDetected"],
    },
    Detection {
        key: "vehicle",
        name: "Vehicle",
        class: BinarySensorClass::Occupancy,
        events: &["vehicleDetected"],
    },
    Detection {
        key: "sound",
        name: "Sound",
        class: BinarySensorClass::Sound,
        events: &["soundDetected", "cryingDetected"],
    },
];

/// The entities an event turns on. Whatever a camera recognizes also moved: Eufy sends one event
/// for a person, not a motion event beside it.
pub fn detected(event: &str) -> Vec<&'static str> {
    let Some(found) = DETECTIONS.iter().find(|d| d.events.contains(&event)) else {
        return Vec::new();
    };
    match found.key {
        MOTION | "sound" => vec![found.key],
        key => vec![MOTION, key],
    }
}

pub const DOORBELL_PRESSED: &str = "doorbellPress";

fn has(listed: &Listed, capability: &str) -> bool {
    listed.capabilities.iter().any(|known| known == capability)
}

/// Whether Irori shows it: a camera, or a HomeBase with a guard mode.
pub fn usable(listed: &Listed) -> bool {
    listed.category == "eufy_security" && (has(listed, "camera") || has(listed, "arming"))
}

pub fn is_camera(listed: &Listed) -> bool {
    has(listed, "camera")
}

pub fn entity_id(sn: &str, key: &str) -> Option<UniqueId> {
    UniqueId::try_from(format!("{sn}:{key}")).ok()
}

/// The serial number and the key of an entity's id.
pub fn split_id(id: &UniqueId) -> Option<(&str, &str)> {
    id.as_str().split_once(':')
}

pub fn device(listed: &Listed, known: impl Fn(&str) -> bool) -> Option<DeviceDescription> {
    let station = listed
        .station
        .as_deref()
        .filter(|station| *station != listed.sn && known(station));
    Some(DeviceDescription {
        unique_id: UniqueId::try_from(listed.sn.as_str()).ok()?,
        name: name(listed.name.as_deref(), &listed.model),
        manufacturer: Some("Eufy".into()),
        model: Some(readable(&listed.model).to_owned()),
        sw_version: None,
        hw_version: None,
        serial_number: Some(listed.sn.clone()),
        suggested_area: None,
        via_device_unique_id: station.and_then(|station| UniqueId::try_from(station).ok()),
        connections: Vec::new(),
    })
}

fn name(given: Option<&str>, model: &str) -> Name {
    given
        .and_then(|given| Name::try_from(given.trim()).ok())
        .or_else(|| Name::try_from(readable(model)).ok())
        .unwrap_or_else(|| Name::try_from("Eufy camera").expect("a name"))
}

/// The product name of the models this was written for; the code of any other.
fn readable(model: &str) -> &str {
    match model {
        "T8134" => "SoloCam S220 (T8134)",
        "T81A0" => "Solar Wall Light Cam S120 (T81A0)",
        other => other,
    }
}

/// What the entities of a device are, by key.
pub fn entities(listed: &Listed) -> Vec<(&'static str, EntityDescription)> {
    let mut list: Vec<(
        &'static str,
        Option<&str>,
        Capabilities,
        Option<EntityCategory>,
    )> = Vec::new();
    if is_camera(listed) {
        list.push((
            CAMERA,
            None,
            Capabilities::Camera(CameraCapabilities {
                live: true,
                qualities: vec![LiveQuality::High],
                ..CameraCapabilities::default()
            }),
            None,
        ));
        for detection in &DETECTIONS {
            // Motion and person are what every camera here is for. The others only where the
            // camera can send them.
            let always = matches!(detection.key, MOTION | "person");
            if always
                || listed
                    .events
                    .iter()
                    .any(|e| detection.events.contains(&e.as_str()))
            {
                list.push((
                    detection.key,
                    Some(detection.name),
                    binary(detection.class),
                    None,
                ));
            }
        }
        if has(listed, "doorbell") {
            list.push((
                DOORBELL,
                Some("Doorbell"),
                Capabilities::Event(EventCapabilities {
                    event_types: vec!["press".into()],
                    device_class: Some(EventClass::Doorbell),
                }),
                None,
            ));
        }
    }
    if has(listed, "arming") {
        list.push((
            GUARD_MODE,
            Some("Guard mode"),
            Capabilities::Select(SelectCapabilities {
                options: GUARD_MODES.map(|(_, option)| option.to_owned()).to_vec(),
            }),
            None,
        ));
    }
    for reading in &READINGS {
        if listed.properties.contains_key(reading.property) {
            list.push((
                reading.key,
                Some(reading.name),
                reading.capabilities(),
                Some(EntityCategory::Diagnostic),
            ));
        }
    }
    list.into_iter()
        .filter_map(|(key, name, capabilities, entity_category)| {
            Some((
                key,
                EntityDescription {
                    unique_id: entity_id(&listed.sn, key)?,
                    name: name.and_then(|name| Name::try_from(name).ok()),
                    device_unique_id: Some(UniqueId::try_from(listed.sn.as_str()).ok()?),
                    suggested_object_id: None,
                    capabilities,
                    entity_category,
                    description: None,
                    table: None,
                    room_of: None,
                },
            ))
        })
        .collect()
}

fn binary(class: BinarySensorClass) -> Capabilities {
    Capabilities::BinarySensor(BinarySensorCapabilities {
        device_class: Some(class),
    })
}

/// A reading that is one entity.
struct Reading {
    property: &'static str,
    key: &'static str,
    name: &'static str,
    /// `None` for charging, which is on or off.
    measures: Option<(SensorClass, &'static str)>,
}

const READINGS: [Reading; 4] = [
    Reading {
        property: "battery",
        key: "battery",
        name: "Battery",
        measures: Some((SensorClass::Battery, "%")),
    },
    Reading {
        property: "charging",
        key: "charging",
        name: "Charging",
        measures: None,
    },
    Reading {
        property: "batteryTemperature",
        key: "battery_temperature",
        name: "Battery temperature",
        measures: Some((SensorClass::Temperature, "°C")),
    },
    Reading {
        property: "wifiRssi",
        key: "wifi_signal",
        name: "Wi-Fi signal",
        measures: Some((SensorClass::SignalStrength, "dBm")),
    },
];

impl Reading {
    fn capabilities(&self) -> Capabilities {
        match self.measures {
            Some((class, unit)) => Capabilities::Sensor(SensorCapabilities {
                value_type: SensorValueType::Number,
                device_class: Some(class),
                unit: Some(unit.into()),
                state_class: Some(StateClass::Measurement),
                options: Vec::new(),
            }),
            None => binary(BinarySensorClass::BatteryCharging),
        }
    }
}

/// The entity a reading belongs to, and its state. The state is `None` for a value that makes no
/// sense, so an old one doesn't stay.
pub fn reading(property: &str, value: &Value) -> Option<(&'static str, Option<State>)> {
    if property == "armingMode" {
        let state = guard_mode(value).map(|option| {
            State::Select(SelectState {
                option: option.to_owned(),
            })
        });
        return Some((GUARD_MODE, state));
    }
    let reading = READINGS.iter().find(|r| r.property == property)?;
    let state = match reading.measures {
        None => value.as_bool().map(on),
        Some((class, _)) => value
            .as_f64()
            .filter(|number| match class {
                SensorClass::Battery => (0.0..=100.0).contains(number),
                // 0 is what a camera reports before it knows.
                SensorClass::SignalStrength => (-120.0..0.0).contains(number),
                _ => (-60.0..=100.0).contains(number),
            })
            .map(|number| {
                State::Sensor(SensorState {
                    value: SensorValue::Number(number),
                })
            }),
    };
    Some((reading.key, state))
}

/// The option for a guard mode, given as its number or by the library's name.
fn guard_mode(value: &Value) -> Option<&'static str> {
    let number = value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()));
    if let Some(number) = number {
        return GUARD_MODES
            .iter()
            .find(|(mode, _)| u64::from(*mode) == number)
            .map(|(_, option)| *option);
    }
    let text = match value.as_str()? {
        "geo" => "geofence",
        other => other,
    };
    GUARD_MODES
        .iter()
        .find(|(_, option)| *option == text)
        .map(|(_, option)| *option)
}

pub fn mode_number(option: &str) -> Option<u8> {
    GUARD_MODES
        .iter()
        .find(|(_, known)| *known == option)
        .map(|(mode, _)| *mode)
}

pub fn on(on: bool) -> State {
    State::BinarySensor(BinarySensorState { on })
}

pub fn pressed() -> State {
    State::Event(EventState {
        event_type: "press".into(),
    })
}

pub fn camera(streaming: bool) -> State {
    State::Camera(CameraState {
        state: if streaming {
            CameraStatus::Streaming
        } else {
            CameraStatus::Idle
        },
        motion_detection: None,
        presets: None,
    })
}

/// The states a device starts with: its readings, and nothing detected.
pub fn first_states(listed: &Listed) -> BTreeMap<&'static str, Option<State>> {
    let mut states = BTreeMap::new();
    if is_camera(listed) {
        states.insert(CAMERA, Some(camera(false)));
        for (key, description) in entities(listed) {
            let detection = DETECTIONS.iter().any(|d| d.key == key);
            if detection && matches!(description.capabilities, Capabilities::BinarySensor(_)) {
                states.insert(key, Some(on(false)));
            }
        }
    }
    if has(listed, "arming") {
        // Unknown until the camera says: an old one must not stay.
        states.insert(GUARD_MODE, None);
    }
    for (property, value) in &listed.properties {
        if let Some((key, state)) = reading(property, value) {
            states.insert(key, state);
        }
    }
    states
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn listed(value: Value) -> Listed {
        serde_json::from_value(value).expect("a device")
    }

    fn wall_camera() -> Listed {
        listed(json!({
            "sn": "T8134000000000A1", "name": "Porch", "model": "T8134",
            "category": "eufy_security", "station": "T8134000000000A1",
            "capabilities": ["camera", "battery", "arming", "motion", "person_detection"],
            "events": ["motion", "personDetected", "vehicleDetected"],
            "properties": { "battery": 81, "charging": true, "wifiRssi": -61, "armingMode": 1 }
        }))
    }

    #[test]
    fn a_battery_camera_has_what_it_can_do_and_nothing_else() {
        let entities = entities(&wall_camera());
        let keys: Vec<&str> = entities.iter().map(|(key, _)| *key).collect();
        assert_eq!(
            keys,
            [
                "camera",
                "motion",
                "person",
                "vehicle",
                "guard_mode",
                "battery",
                "charging",
                "wifi_signal"
            ]
        );
        for (_, entity) in &entities {
            if let Capabilities::Camera(camera) = &entity.capabilities {
                camera.validate().expect("valid");
            }
        }
        let states = first_states(&wall_camera());
        assert_eq!(states["motion"], Some(on(false)));
        assert_eq!(
            states["guard_mode"],
            Some(State::Select(SelectState {
                option: "home".into()
            }))
        );
    }

    #[test]
    fn a_person_is_also_motion() {
        assert_eq!(detected("motion"), ["motion"]);
        assert_eq!(detected("personDetected"), ["motion", "person"]);
        assert_eq!(detected("strangerDetected"), ["motion", "person"]);
        assert_eq!(detected("packageDelivered"), Vec::<&str>::new());
    }

    #[test]
    fn a_guard_mode_is_read_by_number_or_name_and_an_unknown_one_is_unknown() {
        assert_eq!(guard_mode(&json!(63)), Some("disarmed"));
        assert_eq!(guard_mode(&json!("47")), Some("geofence"));
        assert_eq!(guard_mode(&json!("geo")), Some("geofence"));
        assert_eq!(guard_mode(&json!(12)), None);
        assert_eq!(reading("armingMode", &json!(12)), Some((GUARD_MODE, None)));
        for (mode, option) in GUARD_MODES {
            assert_eq!(mode_number(option), Some(mode));
        }
    }

    #[test]
    fn readings_that_make_no_sense_are_unknown() {
        assert_eq!(reading("battery", &json!(255)), Some(("battery", None)));
        assert_eq!(reading("wifiRssi", &json!(0)), Some(("wifi_signal", None)));
        assert_eq!(reading("something", &json!(1)), None);
    }

    #[test]
    fn a_camera_behind_a_homebase_names_it() {
        let mut camera = wall_camera();
        camera.station = Some("T8010000000000B1".into());
        let through = |known: bool| {
            device(&camera, |_| known)
                .expect("a device")
                .via_device_unique_id
        };
        assert!(through(true).is_some());
        assert_eq!(through(false), None, "never one Irori wasn't told about");
    }
}
