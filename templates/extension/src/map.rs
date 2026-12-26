//! A reading, as an Irori device, its entities and their states.
//!
//! A `unique_id` is permanent: names, rooms and history are kept by it. Build it from something
//! the device reports for itself, and never change how it is built.

use std::collections::BTreeSet;

use irori_types::{
    Capabilities, ContextId, DeviceDescription, EntityCategory, EntityDescription, Name,
    SensorCapabilities, SensorClass, SensorState, SensorValue, SensorValueType, State, StateClass,
    StateReport, SwitchCapabilities, SwitchState, UniqueId,
};

use crate::monitor::Reading;

/// The end of the switch's `unique_id`, and its place in [`Described`] and `seen`.
const SWITCH: &str = "send_data";

struct Sensor {
    /// The name in the monitor's answer.
    field: &'static str,
    /// The end of the entity's `unique_id`.
    suffix: &'static str,
    name: &'static str,
    class: SensorClass,
    unit: &'static str,
}

const SENSORS: [Sensor; 4] = [
    Sensor {
        field: "rco2",
        suffix: "co2",
        name: "Carbon dioxide",
        class: SensorClass::Co2,
        unit: "ppm",
    },
    Sensor {
        field: "pm02",
        suffix: "pm25",
        name: "PM2.5",
        class: SensorClass::Pm25,
        unit: "µg/m³",
    },
    Sensor {
        field: "atmp",
        suffix: "temperature",
        name: "Temperature",
        class: SensorClass::Temperature,
        unit: "°C",
    },
    Sensor {
        field: "rhum",
        suffix: "humidity",
        name: "Humidity",
        class: SensorClass::Humidity,
        unit: "%",
    },
];

#[derive(Debug, Clone, PartialEq)]
pub struct Described {
    pub device: DeviceDescription,
    pub entities: Vec<EntityDescription>,
}

pub fn is_switch(unique_id: &UniqueId, serial: &str) -> bool {
    unique_id
        .as_str()
        .strip_suffix(SWITCH)
        .and_then(|rest| rest.strip_suffix('-'))
        == Some(serial)
}

fn id(serial: &str, suffix: &str) -> Result<UniqueId, String> {
    UniqueId::try_from(format!("{serial}-{suffix}")).map_err(|error| error.to_string())
}

fn name(text: &str) -> Result<Name, String> {
    Name::try_from(text).map_err(|error| error.to_string())
}

/// The device, with an entity for each reading in `seen` and one for the switch.
pub fn describe(reading: &Reading, seen: &BTreeSet<&'static str>) -> Result<Described, String> {
    let serial = reading.serial.as_str();
    let device_id = UniqueId::try_from(serial.to_owned()).map_err(|error| error.to_string())?;
    // The end of the serial number distinguishes two monitors. A person can rename them.
    let label = name(&format!(
        "Air monitor {}",
        &serial[serial.len().saturating_sub(4)..]
    ))?;
    let device = DeviceDescription::new(device_id.clone(), label)
        .with_manufacturer(Some("AirGradient".to_owned()))
        .with_model(reading.model.clone())
        .with_sw_version(reading.firmware.clone())
        .with_serial_number(Some(serial.to_owned()));
    let entity = |suffix: &str, label: &str, capabilities, entity_category| {
        Ok::<_, String>(
            EntityDescription::new(id(serial, suffix)?, capabilities)
                .with_name(Some(name(label)?))
                .with_device_unique_id(Some(device_id.clone()))
                .with_entity_category(entity_category),
        )
    };
    let mut entities = Vec::new();
    for sensor in SENSORS.iter().filter(|sensor| seen.contains(sensor.field)) {
        let capabilities = Capabilities::Sensor(SensorCapabilities {
            value_type: SensorValueType::Number,
            device_class: Some(sensor.class),
            unit: Some(sensor.unit.to_owned()),
            state_class: Some(StateClass::Measurement),
            options: Vec::new(),
        });
        entities.push(entity(sensor.suffix, sensor.name, capabilities, None)?);
    }
    // Described even when a reading comes without the setting: its state is then unknown.
    entities.push(entity(
        SWITCH,
        "Send data to AirGradient",
        Capabilities::Switch(SwitchCapabilities { device_class: None }),
        Some(EntityCategory::Config),
    )?);
    Ok(Described { device, entities })
}

/// The state of every described entity. `None` is "unknown", for a reading that was left out.
/// `answers` is the entity a command changed and the command's context, so that Irori can show
/// who caused the change.
pub fn reports(
    reading: &Reading,
    seen: &BTreeSet<&'static str>,
    answers: Option<&(UniqueId, ContextId)>,
) -> Result<Vec<StateReport>, String> {
    let sensors = SENSORS
        .iter()
        .filter(|sensor| seen.contains(sensor.field))
        .map(|sensor| {
            let state = reading.values.get(sensor.field).map(|value| {
                State::Sensor(SensorState {
                    value: SensorValue::Number(*value),
                })
            });
            (sensor.suffix, state)
        });
    let switch = reading
        .sends_data
        .map(|on| State::Switch(SwitchState { on }));
    sensors
        .chain([(SWITCH, switch)])
        .map(|(suffix, state)| {
            let unique_id = id(&reading.serial, suffix)?;
            let caused_by = answers
                .filter(|(changed, _)| *changed == unique_id)
                .map(|(_, context)| context.clone());
            Ok(StateReport::new(unique_id, state).with_caused_by(caused_by))
        })
        .collect()
}
