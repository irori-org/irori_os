//! A device's data points, as Irori devices, entities and states.
//!
//! Locally, a device gives only numbered data points (`"1": true`, `"19": 425`). Which number
//! means what is Tuya's per-product schema, which lives in Tuya's cloud, and this extension
//! never asks the cloud. So what a device is comes from what its data points look like, against
//! the standard layouts Tuya publishes for each category:
//!
//! - **Presence sensor** (Tuya's `hps`): data point 1 is a word, `presence` or `none`. 2 is the
//!   sensitivity, 3 and 4 the near and far edges of the detection range in centimetres, 9 the
//!   closest target's distance in centimetres.
//! - **Plug** (Tuya's `cz`): data point 1 is true or false, the relay. 18 is the current in
//!   milliamps, 19 the power in tenths of a watt, 20 the voltage in tenths of a volt. Older
//!   plugs put the same three at 4, 5 and 6.
//!
//! Anything else a device reports is listed as a data point Irori doesn't model, so nothing is
//! silently dropped. Ids are built from the device id, which survives renaming in the app and a
//! new address (and not pairing again).

use std::collections::BTreeMap;

use irori_types::{
    BinarySensorCapabilities, BinarySensorClass, BinarySensorState, Capabilities,
    DeviceDescription, EntityCategory, EntityDescription, Name, ObjectId, SensorCapabilities,
    SensorClass, SensorState, SensorValue, SensorValueType, State, StateClass, SwitchCapabilities,
    SwitchClass, SwitchState, UniqueId, Unmodeled,
};
use serde_json::Value;

use crate::session::Dps;
use crate::settings::DeviceId;
use crate::wire::Version;

/// What a device is, from its data points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    PresenceSensor,
    Plug,
    /// Neither: read, and every data point listed as unmodeled.
    Other,
}

/// The modes a light's second data point reports, in Tuya's older light layout, where the first
/// data point is its on/off. Such a device is not a plug.
const LIGHT_MODES: [&str; 4] = ["white", "colour", "scene", "music"];

/// The words a presence sensor's first data point says. `none` is the only empty one.
const PRESENCE_WORDS: [&str; 5] = ["none", "presence", "peaceful", "small_move", "large_move"];

impl Kind {
    pub fn of(dps: &Dps) -> Kind {
        match dps.get("1") {
            Some(Value::Bool(_))
                if !dps
                    .get("2")
                    .and_then(Value::as_str)
                    .is_some_and(|mode| LIGHT_MODES.contains(&mode)) =>
            {
                Kind::Plug
            }
            Some(Value::String(word)) if PRESENCE_WORDS.contains(&word.as_str()) => {
                Kind::PresenceSensor
            }
            _ => Kind::Other,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Kind::PresenceSensor => "presence sensor",
            Kind::Plug => "plug",
            Kind::Other => "device",
        }
    }

    fn model(self) -> Option<String> {
        match self {
            Kind::PresenceSensor => Some("Human presence sensor".to_owned()),
            Kind::Plug => Some("Smart plug".to_owned()),
            Kind::Other => None,
        }
    }
}

/// A number data point, scaled.
struct Reading {
    dp: &'static str,
    suffix: &'static str,
    name: &'static str,
    class: Option<SensorClass>,
    unit: Option<&'static str>,
    scale: f64,
    category: Option<EntityCategory>,
}

const PLUG_METER: [Reading; 3] = [
    Reading {
        dp: "19",
        suffix: "power",
        name: "Power",
        class: Some(SensorClass::Power),
        unit: Some("W"),
        scale: 0.1,
        category: None,
    },
    Reading {
        dp: "20",
        suffix: "voltage",
        name: "Voltage",
        class: Some(SensorClass::Voltage),
        unit: Some("V"),
        scale: 0.1,
        category: None,
    },
    Reading {
        dp: "18",
        suffix: "current",
        name: "Current",
        class: Some(SensorClass::Current),
        unit: Some("A"),
        scale: 0.001,
        category: None,
    },
];

/// The same meter where older plugs put it.
const OLD_PLUG_METER: [Reading; 3] = [
    Reading {
        dp: "5",
        ..PLUG_METER[0]
    },
    Reading {
        dp: "6",
        ..PLUG_METER[1]
    },
    Reading {
        dp: "4",
        ..PLUG_METER[2]
    },
];

const PRESENCE_READINGS: [Reading; 4] = [
    Reading {
        dp: "9",
        suffix: "target_distance",
        name: "Closest target distance",
        class: Some(SensorClass::Distance),
        unit: Some("cm"),
        scale: 1.0,
        category: None,
    },
    Reading {
        dp: "2",
        suffix: "sensitivity",
        name: "Sensitivity",
        class: None,
        unit: None,
        scale: 1.0,
        category: Some(EntityCategory::Diagnostic),
    },
    Reading {
        dp: "3",
        suffix: "near_detection",
        name: "Near detection",
        class: Some(SensorClass::Distance),
        unit: Some("cm"),
        scale: 1.0,
        category: Some(EntityCategory::Diagnostic),
    },
    Reading {
        dp: "4",
        suffix: "far_detection",
        name: "Far detection",
        class: Some(SensorClass::Distance),
        unit: Some("cm"),
        scale: 1.0,
        category: Some(EntityCategory::Diagnostic),
    },
];

/// The number readings a device of this kind has, among the data points it reported.
fn readings(kind: Kind, dps: &Dps) -> Vec<&'static Reading> {
    let set: &'static [Reading] = match kind {
        Kind::PresenceSensor => &PRESENCE_READINGS,
        Kind::Plug if PLUG_METER.iter().any(|r| dps.contains_key(r.dp)) => &PLUG_METER,
        Kind::Plug if old_meter_is_plausible(dps) => &OLD_PLUG_METER,
        Kind::Plug => &[],
        Kind::Other => &[],
    };
    set.iter()
        .filter(|reading| dps.get(reading.dp).is_some_and(Value::is_number))
        .collect()
}

/// Whether data points 4, 5 and 6 look like an older plug's meter: all numbers, the voltage
/// (in tenths of a volt) between 90 and 260 V, and the current and power not negative. Many
/// other devices with an on/off at data point 1 use 4 to 6 for something else.
fn old_meter_is_plausible(dps: &Dps) -> bool {
    let number = |dp: &str| dps.get(dp).and_then(Value::as_f64);
    match (number("4"), number("5"), number("6")) {
        (Some(current), Some(power), Some(voltage)) => {
            (900.0..=2600.0).contains(&voltage) && current >= 0.0 && power >= 0.0
        }
        _ => false,
    }
}

/// The data points a kind accounts for.
fn modeled(kind: Kind, dps: &Dps) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = readings(kind, dps).iter().map(|r| r.dp).collect();
    if kind != Kind::Other {
        out.push("1");
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct Described {
    pub device: DeviceDescription,
    pub entities: Vec<EntityDescription>,
    pub unmodeled: Vec<Unmodeled>,
}

fn id(text: String) -> Result<UniqueId, String> {
    UniqueId::try_from(text).map_err(|error| error.to_string())
}

fn name(text: &str) -> Result<Name, String> {
    Name::try_from(text).map_err(|error| error.to_string())
}

pub fn switch_id(device: &DeviceId) -> Result<UniqueId, String> {
    id(format!("{device}-switch"))
}

fn connection_id(device: &DeviceId) -> Result<UniqueId, String> {
    id(format!("{device}-connection"))
}

/// What the connection entity says: that it is local, and over which version.
pub fn connection(version: Version) -> String {
    format!("Local (protocol {version})")
}

/// The device, its entities, and what it reports that isn't modeled. `dps` is everything the
/// device has reported, so a data point seen once stays described.
pub fn describe(device: &DeviceId, kind: Kind, dps: &Dps) -> Result<Described, String> {
    let device_id = id(device.to_string())?;
    let mut entities = Vec::new();
    match kind {
        Kind::PresenceSensor => entities.push(EntityDescription {
            description: None,
            table: None,
            unique_id: id(format!("{device}-occupancy"))?,
            // The device's main feature: it takes the device's name.
            name: None,
            device_unique_id: Some(device_id.clone()),
            room_of: None,
            suggested_object_id: None,
            capabilities: Capabilities::BinarySensor(BinarySensorCapabilities {
                device_class: Some(BinarySensorClass::Occupancy),
            }),
            entity_category: None,
        }),
        Kind::Plug => entities.push(EntityDescription {
            description: None,
            table: None,
            unique_id: switch_id(device)?,
            name: None,
            device_unique_id: Some(device_id.clone()),
            room_of: None,
            suggested_object_id: None,
            capabilities: Capabilities::Switch(SwitchCapabilities {
                device_class: Some(SwitchClass::Outlet),
            }),
            entity_category: None,
        }),
        Kind::Other => {}
    }
    for reading in readings(kind, dps) {
        entities.push(EntityDescription {
            description: None,
            table: None,
            unique_id: id(format!("{device}-{}", reading.suffix))?,
            name: Some(name(reading.name)?),
            device_unique_id: Some(device_id.clone()),
            room_of: None,
            suggested_object_id: None,
            capabilities: Capabilities::Sensor(SensorCapabilities {
                value_type: SensorValueType::Number,
                device_class: reading.class,
                unit: reading.unit.map(str::to_owned),
                state_class: Some(StateClass::Measurement),
                options: Vec::new(),
            }),
            entity_category: reading.category,
        });
    }
    entities.push(EntityDescription {
        description: None,
        table: None,
        unique_id: connection_id(device)?,
        name: Some(name("Connection")?),
        device_unique_id: Some(device_id.clone()),
        room_of: None,
        suggested_object_id: None,
        capabilities: Capabilities::Sensor(SensorCapabilities {
            value_type: SensorValueType::Text,
            device_class: None,
            unit: None,
            state_class: None,
            options: Vec::new(),
        }),
        entity_category: Some(EntityCategory::Diagnostic),
    });

    let covered = modeled(kind, dps);
    let platform = ObjectId::try_from("data_point").map_err(|error| error.to_string())?;
    let mut unmodeled = Vec::new();
    for dp in dps.keys().filter(|dp| !covered.contains(&dp.as_str())) {
        unmodeled.push(Unmodeled {
            device_unique_id: Some(device_id.clone()),
            platform: platform.clone(),
            name: Name::try_from(format!("Data point {dp}").as_str()).ok(),
            reason: None,
        });
    }

    Ok(Described {
        device: DeviceDescription {
            unique_id: device_id,
            name: name(&format!("Tuya {} {}", kind.label(), device.tail()))?,
            manufacturer: Some("Tuya".to_owned()),
            model: kind.model(),
            sw_version: None,
            hw_version: None,
            serial_number: None,
            suggested_area: None,
            via_device_unique_id: None,
            connections: Vec::new(),
        },
        entities,
        unmodeled,
    })
}

/// Every described entity's state, from everything the device has reported.
pub fn states(
    device: &DeviceId,
    kind: Kind,
    dps: &Dps,
    version: Version,
) -> Result<BTreeMap<UniqueId, Option<State>>, String> {
    let mut out = BTreeMap::new();
    match kind {
        Kind::PresenceSensor => {
            let on = dps
                .get("1")
                .and_then(Value::as_str)
                .map(|word| word != "none");
            out.insert(
                id(format!("{device}-occupancy"))?,
                on.map(|on| State::BinarySensor(BinarySensorState { on })),
            );
        }
        Kind::Plug => {
            let on = dps.get("1").and_then(Value::as_bool);
            out.insert(
                switch_id(device)?,
                on.map(|on| State::Switch(SwitchState { on })),
            );
        }
        Kind::Other => {}
    }
    for reading in readings(kind, dps) {
        let value = dps.get(reading.dp).and_then(Value::as_f64).map(|raw| {
            // Rounded to the device's own precision, so 0.1 × 425 isn't 42.500000000000004.
            let scaled = raw * reading.scale;
            (scaled * 1000.0).round() / 1000.0
        });
        out.insert(
            id(format!("{device}-{}", reading.suffix))?,
            value.map(|value| {
                State::Sensor(SensorState {
                    value: SensorValue::Number(value),
                })
            }),
        );
    }
    out.insert(
        connection_id(device)?,
        Some(State::Sensor(SensorState {
            value: SensorValue::Text(connection(version)),
        })),
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dps(value: Value) -> Dps {
        value
            .as_object()
            .expect("an object")
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    fn device() -> DeviceId {
        "bf00000000000000test".parse().expect("an id")
    }

    fn ids(described: &Described) -> Vec<String> {
        described
            .entities
            .iter()
            .map(|e| {
                e.unique_id
                    .as_str()
                    .trim_start_matches("bf00000000000000test-")
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn a_presence_sensor_is_occupancy_with_its_range() {
        let read = dps(json!({"1": "presence", "2": 5, "3": 35, "4": 600, "9": 120, "101": 3}));
        assert_eq!(Kind::of(&read), Kind::PresenceSensor);
        let described = describe(&device(), Kind::PresenceSensor, &read).expect("valid");
        assert_eq!(described.device.name.as_str(), "Tuya presence sensor test");
        assert_eq!(
            ids(&described),
            [
                "occupancy",
                "target_distance",
                "sensitivity",
                "near_detection",
                "far_detection",
                "connection"
            ]
        );
        assert_eq!(described.unmodeled.len(), 1);
        assert_eq!(
            described.unmodeled[0].name.as_ref().map(Name::as_str),
            Some("Data point 101")
        );
        let states = states(&device(), Kind::PresenceSensor, &read, Version::V34).expect("valid");
        let get = |suffix: &str| states[&id(format!("{}-{suffix}", device())).expect("id")].clone();
        assert_eq!(
            get("occupancy"),
            Some(State::BinarySensor(BinarySensorState { on: true }))
        );
        assert_eq!(
            get("far_detection"),
            Some(State::Sensor(SensorState {
                value: SensorValue::Number(600.0)
            }))
        );
        assert_eq!(
            get("connection"),
            Some(State::Sensor(SensorState {
                value: SensorValue::Text("Local (protocol 3.4)".into())
            }))
        );
    }

    #[test]
    fn no_one_there_is_occupancy_off() {
        let read = dps(json!({"1": "none"}));
        let states = states(&device(), Kind::of(&read), &read, Version::V33).expect("valid");
        assert_eq!(
            states[&id(format!("{}-occupancy", device())).expect("id")],
            Some(State::BinarySensor(BinarySensorState { on: false }))
        );
    }

    #[test]
    fn a_plug_is_its_relay_and_its_meter_in_proper_units() {
        let read = dps(json!({"1": true, "9": 0, "17": 3, "18": 1234, "19": 2875, "20": 2301}));
        assert_eq!(Kind::of(&read), Kind::Plug);
        let described = describe(&device(), Kind::Plug, &read).expect("valid");
        assert_eq!(
            ids(&described),
            ["switch", "power", "voltage", "current", "connection"]
        );
        // Countdown and the energy counter aren't modeled, and are listed.
        assert_eq!(described.unmodeled.len(), 2);
        let states = states(&device(), Kind::Plug, &read, Version::V33).expect("valid");
        let number =
            |suffix: &str| match &states[&id(format!("{}-{suffix}", device())).expect("id")] {
                Some(State::Sensor(SensorState {
                    value: SensorValue::Number(n),
                })) => *n,
                other => panic!("{other:?}"),
            };
        assert_eq!(number("power"), 287.5);
        assert_eq!(number("voltage"), 230.1);
        assert_eq!(number("current"), 1.234);
    }

    #[test]
    fn an_older_plug_has_its_meter_at_4_to_6() {
        let read = dps(json!({"1": false, "4": 100, "5": 50, "6": 2400}));
        let described = describe(&device(), Kind::Plug, &read).expect("valid");
        assert_eq!(
            ids(&described),
            ["switch", "power", "voltage", "current", "connection"]
        );
        assert!(described.unmodeled.is_empty());
    }

    #[test]
    fn a_light_in_the_older_layout_is_not_a_plug() {
        let read = dps(json!({"1": true, "2": "white", "3": 255, "4": 128, "5": "ff0000"}));
        assert_eq!(Kind::of(&read), Kind::Other);
        let described = describe(&device(), Kind::of(&read), &read).expect("valid");
        assert_eq!(ids(&described), ["connection"]);
    }

    #[test]
    fn numbers_at_4_to_6_that_are_not_a_meter_are_left_unmodeled() {
        for read in [
            // A heater: target and current temperature, a mode.
            dps(json!({"1": true, "4": 22, "5": 19, "6": 1})),
            // Two of three.
            dps(json!({"1": true, "4": 100, "5": 50})),
            // A voltage out of range.
            dps(json!({"1": true, "4": 100, "5": 50, "6": 120})),
        ] {
            assert_eq!(Kind::of(&read), Kind::Plug);
            let described = describe(&device(), Kind::Plug, &read).expect("valid");
            assert_eq!(ids(&described), ["switch", "connection"], "{read:?}");
            assert_eq!(described.unmodeled.len(), read.len() - 1, "{read:?}");
        }
    }

    #[test]
    fn anything_else_is_read_and_listed() {
        let read = dps(json!({"1": 3, "2": "x"}));
        assert_eq!(Kind::of(&read), Kind::Other);
        let described = describe(&device(), Kind::Other, &read).expect("valid");
        assert_eq!(ids(&described), ["connection"]);
        assert_eq!(described.unmodeled.len(), 2);
    }

    #[test]
    fn states_cover_every_entity_described() {
        for read in [
            dps(json!({"1": "presence", "2": 5, "3": 35, "4": 600, "9": 120})),
            dps(json!({"1": true, "18": 1, "19": 2, "20": 3})),
        ] {
            let kind = Kind::of(&read);
            let described = describe(&device(), kind, &read).expect("valid");
            let states = states(&device(), kind, &read, Version::V35).expect("valid");
            for entity in &described.entities {
                assert!(
                    states.contains_key(&entity.unique_id),
                    "{:?}",
                    entity.unique_id
                );
            }
            assert_eq!(states.len(), described.entities.len());
        }
    }
}
