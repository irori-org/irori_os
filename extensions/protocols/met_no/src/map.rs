//! The forecast as one Irori device: the weather now, and a sensor for each thing a day comes to,
//! so an automation reads "rain today" or "high tomorrow" as any other number.

use irori_types::{
    Capabilities, DeviceDescription, EntityDescription, Name, SensorCapabilities, SensorClass,
    SensorState, SensorValue, SensorValueType, State, StateClass, UniqueId, WeatherCapabilities,
};

use irori_forecast::Day;

use crate::forecast::{self, Step, Totals24};

const DEVICE: &str = "forecast";
const WEATHER: &str = "weather";

/// One sensor: its id and name, which day it's of (0 is today), and what it reads.
struct Sensor {
    id: &'static str,
    name: &'static str,
    day: usize,
    class: SensorClass,
    unit: &'static str,
    description: Option<&'static str>,
    read: fn(&Totals24) -> f64,
}

const RAIN: Option<&str> = Some(
    "Expected precipitation for the whole day. Snow is counted as the water it melts to. Hours \
     that have passed are included as last forecast.",
);

const SENSORS: [Sensor; 6] = [
    Sensor {
        id: "rain_today",
        name: "Rain today",
        day: 0,
        class: SensorClass::Precipitation,
        unit: "mm",
        description: RAIN,
        read: |day| day.rain,
    },
    Sensor {
        id: "high_today",
        name: "High today",
        day: 0,
        class: SensorClass::Temperature,
        unit: "°C",
        description: None,
        read: |day| day.high,
    },
    Sensor {
        id: "low_today",
        name: "Low today",
        day: 0,
        class: SensorClass::Temperature,
        unit: "°C",
        description: None,
        read: |day| day.low,
    },
    Sensor {
        id: "rain_tomorrow",
        name: "Rain tomorrow",
        day: 1,
        class: SensorClass::Precipitation,
        unit: "mm",
        description: Some(
            "Expected precipitation for the whole day. Snow is counted as the water it melts to.",
        ),
        read: |day| day.rain,
    },
    Sensor {
        id: "high_tomorrow",
        name: "High tomorrow",
        day: 1,
        class: SensorClass::Temperature,
        unit: "°C",
        description: None,
        read: |day| day.high,
    },
    Sensor {
        id: "low_tomorrow",
        name: "Low tomorrow",
        day: 1,
        class: SensorClass::Temperature,
        unit: "°C",
        description: None,
        read: |day| day.low,
    },
];

fn id(text: &str) -> Result<UniqueId, String> {
    UniqueId::try_from(text).map_err(|error| error.to_string())
}

fn name(text: &str) -> Result<Name, String> {
    Name::try_from(text).map_err(|error| error.to_string())
}

pub fn device() -> Result<DeviceDescription, String> {
    Ok(
        DeviceDescription::new(id(DEVICE)?, name("Weather forecast")?)
            .with_manufacturer(Some("MET Norway".to_owned()))
            .with_model(Some("Locationforecast 2.0".to_owned())),
    )
}

pub fn entities() -> Result<Vec<EntityDescription>, String> {
    let entity = |unique_id, title, description: Option<&str>, capabilities| {
        Ok::<_, String>(
            EntityDescription::new(id(unique_id)?, capabilities)
                .with_description(description.map(str::to_owned))
                .with_name(Some(name(title)?))
                .with_device_unique_id(Some(id(DEVICE)?)),
        )
    };
    std::iter::once(entity(
        WEATHER,
        "Weather",
        Some("Forecast for the current hour at the location of the home. Not a measurement."),
        Capabilities::Weather(WeatherCapabilities {}),
    ))
    .chain(SENSORS.iter().map(|sensor| {
        entity(
            sensor.id,
            sensor.name,
            sensor.description,
            Capabilities::Sensor(SensorCapabilities {
                value_type: SensorValueType::Number,
                device_class: Some(sensor.class),
                unit: Some(sensor.unit.to_owned()),
                state_class: Some(StateClass::Measurement),
                options: Vec::new(),
            }),
        )
    }))
    .collect()
}

/// Every entity's state now: unknown for what the forecast doesn't say.
pub fn states(
    steps: &[Step],
    days: [Day; 2],
    now: i64,
) -> Result<Vec<(UniqueId, Option<State>)>, String> {
    let totals = days.map(|day| forecast::day(steps, day, now));
    let mut states = vec![(
        id(WEATHER)?,
        forecast::current(steps, now).map(State::Weather),
    )];
    for sensor in &SENSORS {
        let state = totals[sensor.day].as_ref().map(|day| {
            State::Sensor(SensorState {
                value: SensorValue::Number((sensor.read)(day)),
            })
        });
        states.push((id(sensor.id)?, state));
    }
    Ok(states)
}
