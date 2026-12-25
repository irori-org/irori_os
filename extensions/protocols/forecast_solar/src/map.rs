//! The forecast as one Irori device with a sensor for each day.

use irori_types::{
    Capabilities, DeviceDescription, EntityDescription, Name, SensorCapabilities, SensorClass,
    SensorState, SensorValue, SensorValueType, State, UniqueId,
};

use jiff::civil::Date;

use crate::service::Days;

/// Today, then tomorrow.
const SENSORS: [(&str, &str); 2] = [
    ("energy_today", "Solar energy today"),
    ("energy_tomorrow", "Solar energy tomorrow"),
];

fn id(text: &str) -> Result<UniqueId, String> {
    UniqueId::try_from(text).map_err(|error| error.to_string())
}

fn name(text: &str) -> Result<Name, String> {
    Name::try_from(text).map_err(|error| error.to_string())
}

pub fn device() -> Result<DeviceDescription, String> {
    Ok(DeviceDescription {
        unique_id: id("forecast")?,
        name: name("Solar forecast")?,
        manufacturer: Some("Forecast.Solar".to_owned()),
        model: None,
        sw_version: None,
        hw_version: None,
        serial_number: None,
        suggested_area: None,
        via_device_unique_id: None,
        connections: Vec::new(),
    })
}

pub fn entities() -> Result<Vec<EntityDescription>, String> {
    SENSORS
        .iter()
        .map(|(unique_id, title)| {
            Ok(EntityDescription {
                room_of: None,
                table: None,
                description: Some(
                    "Expected production for the whole day, all arrays together. Not a \
                     measurement."
                        .to_owned(),
                ),
                unique_id: id(unique_id)?,
                name: Some(name(title)?),
                device_unique_id: Some(id("forecast")?),
                suggested_object_id: None,
                capabilities: Capabilities::Sensor(SensorCapabilities {
                    value_type: SensorValueType::Number,
                    device_class: Some(SensorClass::Energy),
                    unit: Some("kWh".to_owned()),
                    // A forecast goes up and down; it is no meter to add up.
                    state_class: None,
                    options: Vec::new(),
                }),
                entity_category: None,
            })
        })
        .collect()
}

/// What all the arrays together are expected to make on each of the two days: unknown when the
/// forecast of any of them lacks it.
pub fn states(arrays: &[Days], days: [Date; 2]) -> Result<Vec<(UniqueId, Option<State>)>, String> {
    SENSORS
        .iter()
        .zip(days)
        .map(|((unique_id, _), day)| {
            let total: Option<f64> = arrays.iter().map(|array| array.get(&day)).sum();
            let state = total.map(|wh| {
                State::Sensor(SensorState {
                    value: SensorValue::Number((wh / 10.0).round() / 100.0),
                })
            });
            Ok((id(unique_id)?, state))
        })
        .collect()
}
