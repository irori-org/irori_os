//! From a station's readings to Irori entities, and from a service call to what is changed.

use irori_types::{
    BinarySensorCapabilities, BinarySensorClass, BinarySensorState, Capabilities, EntityCategory,
    NumberCapabilities, NumberMode, NumberState, SensorCapabilities, SensorClass, SensorState,
    SensorValue, SensorValueType, Service, State, StateClass, SwitchCapabilities, SwitchClass,
    SwitchState,
};

use crate::model::Readings;
use crate::wire::{APP_SETTINGS, MAIN, Packet, whole};

/// The limits the EcoFlow app offers, in percent.
const MAX_CHARGE: std::ops::RangeInclusive<u32> = 50..=100;
const MIN_DISCHARGE: std::ops::RangeInclusive<u32> = 0..=30;
/// The least charging power the EcoFlow app offers, in watts. The most is the station's to say.
const LEAST_CHARGING_POWER: u32 = 50;

#[derive(Debug, Clone, PartialEq)]
pub struct Entity {
    pub key: &'static str,
    pub name: &'static str,
    pub capabilities: Capabilities,
    pub category: Option<EntityCategory>,
}

/// Something to change on a station.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    AcOutput(bool),
    MaxCharge(u32),
    MinDischarge(u32),
    ChargingPower(u32),
}

impl Change {
    /// The packet that asks for it (`ConfigWrite`).
    pub fn packet(self) -> Packet {
        let payload = match self {
            Change::MaxCharge(percent) => whole(33, percent),
            Change::MinDischarge(percent) => whole(34, percent),
            Change::ChargingPower(watts) => whole(54, watts),
            Change::AcOutput(on) => whole(76, u32::from(on)),
        };
        Packet::new(APP_SETTINGS, MAIN, 0xFE, 0x11, payload)
    }

    /// Whether the station says it is so.
    pub fn is_in(self, readings: &Readings) -> bool {
        match self {
            Change::AcOutput(on) => readings.ac_on == Some(on),
            Change::MaxCharge(percent) => readings.max_charge == Some(percent),
            Change::MinDischarge(percent) => readings.min_discharge == Some(percent),
            Change::ChargingPower(watts) => readings.charging_power == Some(watts),
        }
    }

    /// Whether two changes are of the same setting.
    pub fn same_setting(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }

    /// Why it can't be asked of a station with these readings.
    pub fn check(self, readings: &Readings) -> Result<(), String> {
        match self {
            Change::MaxCharge(max) if readings.min_discharge.is_some_and(|min| max <= min) => {
                Err("the charge limit must be higher than the discharge limit".to_owned())
            }
            Change::MinDischarge(min) if readings.max_charge.is_some_and(|max| min >= max) => {
                Err("the discharge limit must be lower than the charge limit".to_owned())
            }
            Change::ChargingPower(_) if readings.charging_power_limit.is_none() => {
                Err("the power station has not reported its maximum charging power".to_owned())
            }
            Change::ChargingPower(watts)
                if readings
                    .charging_power_limit
                    .is_some_and(|most| watts > most) =>
            {
                Err("this is above the maximum charging power of the power station".to_owned())
            }
            _ => Ok(()),
        }
    }
}

/// The entities of a station. The charging power is there once the station said how much it takes.
pub fn entities(readings: &Readings) -> Vec<Entity> {
    let power = |key, name| measured(key, name, SensorClass::Power, "W");
    let limit = |key, name, range: std::ops::RangeInclusive<u32>, unit: &str, class, step| Entity {
        key,
        name,
        capabilities: Capabilities::Number(NumberCapabilities {
            min: f64::from(*range.start()),
            max: f64::from(*range.end()),
            step,
            unit: Some(unit.to_owned()),
            device_class: class,
            mode: NumberMode::Slider,
        }),
        category: Some(EntityCategory::Config),
    };
    let mut list = vec![
        measured("battery", "Battery", SensorClass::Battery, "%"),
        power("input_power", "Input power"),
        power("output_power", "Output power"),
        power("ac_input_power", "AC input power"),
        power("ac_output_power", "AC output power"),
        power("solar_input_power", "Solar input power"),
        Entity {
            key: "plugged_in",
            name: "Plugged in",
            capabilities: Capabilities::BinarySensor(BinarySensorCapabilities {
                device_class: Some(BinarySensorClass::Plug),
            }),
            category: None,
        },
        Entity {
            key: "ac_output",
            name: "AC output",
            capabilities: Capabilities::Switch(SwitchCapabilities {
                device_class: Some(SwitchClass::Outlet),
            }),
            category: None,
        },
        limit("max_charge", "Charge limit", MAX_CHARGE, "%", None, 1.0),
        limit(
            "min_discharge",
            "Discharge limit",
            MIN_DISCHARGE,
            "%",
            None,
            1.0,
        ),
    ];
    if let Some(most) = readings
        .charging_power_limit
        .filter(|most| *most > LEAST_CHARGING_POWER)
    {
        list.push(limit(
            "charging_power",
            "AC charging power",
            LEAST_CHARGING_POWER..=most,
            "W",
            Some(SensorClass::Power),
            1.0,
        ));
    }
    list
}

fn measured(key: &'static str, name: &'static str, class: SensorClass, unit: &str) -> Entity {
    Entity {
        key,
        name,
        capabilities: Capabilities::Sensor(SensorCapabilities {
            value_type: SensorValueType::Number,
            device_class: Some(class),
            unit: Some(unit.to_owned()),
            state_class: Some(StateClass::Measurement),
            options: Vec::new(),
        }),
        category: None,
    }
}

/// The state of the entity with `key`; `None` until the station said it. The inner `None` is a
/// limit outside of what the entity can show, set by something else.
pub fn state(key: &str, readings: &Readings) -> Option<Option<State>> {
    let sensor = |value: Option<f64>| {
        value.map(|value| {
            Some(State::Sensor(SensorState {
                value: SensorValue::Number(value),
            }))
        })
    };
    let number = |value: Option<u32>, range: std::ops::RangeInclusive<u32>| {
        value.map(|value| {
            range.contains(&value).then(|| {
                State::Number(NumberState {
                    value: f64::from(value),
                })
            })
        })
    };
    match key {
        "battery" => sensor(readings.battery),
        "input_power" => sensor(readings.input),
        "output_power" => sensor(readings.output),
        "ac_input_power" => sensor(readings.ac_input),
        "ac_output_power" => sensor(readings.ac_output),
        "solar_input_power" => sensor(readings.solar_input),
        "plugged_in" => readings
            .plugged_in
            .map(|on| Some(State::BinarySensor(BinarySensorState { on }))),
        "ac_output" => readings
            .ac_on
            .map(|on| Some(State::Switch(SwitchState { on }))),
        "max_charge" => number(readings.max_charge, MAX_CHARGE),
        "min_discharge" => number(readings.min_discharge, MIN_DISCHARGE),
        "charging_power" => number(
            readings.charging_power,
            LEAST_CHARGING_POWER..=readings.charging_power_limit?,
        ),
        _ => None,
    }
}

/// What a call on the entity with `key` asks for. The core already checked the value against the
/// entity's range; it's checked again here because it sets hardware.
pub fn change(key: &str, service: &Service) -> Result<Change, String> {
    let percent = |value: f64, range: std::ops::RangeInclusive<u32>| {
        let value = whole_number(value)?;
        if range.contains(&value) {
            Ok(value)
        } else {
            Err(format!("must be from {} to {}", range.start(), range.end()))
        }
    };
    match (key, service) {
        ("ac_output", Service::SwitchTurnOn) => Ok(Change::AcOutput(true)),
        ("ac_output", Service::SwitchTurnOff) => Ok(Change::AcOutput(false)),
        ("max_charge", Service::NumberSetValue(set)) => {
            percent(set.value, MAX_CHARGE).map(Change::MaxCharge)
        }
        ("min_discharge", Service::NumberSetValue(set)) => {
            percent(set.value, MIN_DISCHARGE).map(Change::MinDischarge)
        }
        ("charging_power", Service::NumberSetValue(set)) => {
            percent(set.value, LEAST_CHARGING_POWER..=10_000).map(Change::ChargingPower)
        }
        _ => Err("EcoFlow power stations do not support this".to_owned()),
    }
}

fn whole_number(value: f64) -> Result<u32, String> {
    if (0.0..=100_000.0).contains(&value) {
        Ok(value.round() as u32)
    } else {
        Err(format!("{value} is not a valid value"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use irori_types::NumberSetValue;

    fn set(value: f64) -> Service {
        Service::NumberSetValue(NumberSetValue { value })
    }

    /// Every entity has valid capabilities, a state it can show, and a unique key.
    #[test]
    fn every_entity_shows_what_the_station_says() {
        let readings = Readings {
            battery: Some(80.0),
            input: Some(1.0),
            output: Some(2.0),
            ac_input: Some(3.0),
            ac_output: Some(4.0),
            solar_input: Some(5.0),
            plugged_in: Some(true),
            ac_on: Some(false),
            max_charge: Some(90),
            min_discharge: Some(10),
            charging_power: Some(200),
            charging_power_limit: Some(305),
        };
        let list = entities(&readings);
        assert_eq!(list.len(), 11);
        for entity in &list {
            let state = state(entity.key, &readings);
            assert!(matches!(state, Some(Some(_))), "{} has a state", entity.key);
            assert!(super::state(entity.key, &Readings::default()).is_none());
        }
        assert_eq!(
            entities(&Readings::default()).len(),
            10,
            "no charging power yet"
        );
    }

    #[test]
    fn a_limit_outside_the_range_is_not_shown() {
        let readings = Readings {
            max_charge: Some(40),
            ..Readings::default()
        };
        assert_eq!(state("max_charge", &readings), Some(None));
    }

    #[test]
    fn calls_become_changes_and_wrong_values_do_not() {
        assert_eq!(change("max_charge", &set(80.0)), Ok(Change::MaxCharge(80)));
        assert_eq!(
            change("ac_output", &Service::SwitchTurnOff),
            Ok(Change::AcOutput(false))
        );
        for (key, value) in [
            ("max_charge", 49.0),
            ("max_charge", 101.0),
            ("min_discharge", 31.0),
            ("min_discharge", -1.0),
            ("charging_power", 10.0),
            ("max_charge", f64::NAN),
            ("battery", 50.0),
        ] {
            assert!(change(key, &set(value)).is_err(), "{key} {value}");
        }
    }

    #[test]
    fn changes_are_checked_against_the_station() {
        let readings = Readings {
            max_charge: Some(50),
            min_discharge: Some(30),
            charging_power_limit: Some(305),
            ..Readings::default()
        };
        assert!(Change::MaxCharge(60).check(&readings).is_ok());
        assert!(Change::ChargingPower(305).check(&readings).is_ok());
        assert!(Change::ChargingPower(306).check(&readings).is_err());
        assert!(
            Change::ChargingPower(100)
                .check(&Readings::default())
                .is_err()
        );
        let low = Readings {
            max_charge: Some(20),
            ..Readings::default()
        };
        assert!(Change::MinDischarge(20).check(&low).is_err());
    }

    /// Field numbers of `ConfigWrite`; "off" is written out as a zero.
    #[test]
    fn a_change_is_one_field() {
        assert_eq!(Change::AcOutput(false).packet().payload, [0xE0, 0x04, 0]);
        assert_eq!(Change::AcOutput(true).packet().payload, [0xE0, 0x04, 1]);
        assert_eq!(Change::MaxCharge(80).packet().payload, [0x88, 0x02, 80]);
        assert_eq!(Change::MinDischarge(5).packet().payload, [0x90, 0x02, 5]);
        assert_eq!(
            Change::ChargingPower(200).packet().payload,
            [0xB0, 0x03, 0xC8, 0x01]
        );
    }
}
