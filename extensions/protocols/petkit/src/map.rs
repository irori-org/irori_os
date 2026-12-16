//! From a PetKit device to Irori entities, and from a service call back to what PetKit is asked.
//!
//! A feeder's one command is "Feed": a select of amounts, 5 g to 50 g, the way Home Assistant's
//! PetKit integration offers it, so an automation that feeds there feeds here the same way.
//! Picking an amount dispenses it once; the select keeps no value. Litter boxes are read only.

use irori_protocol::ServiceError;
use irori_types::{
    BinarySensorCapabilities, BinarySensorClass, BinarySensorState, Capabilities, EntityCategory,
    SelectCapabilities, SensorCapabilities, SensorClass, SensorState, SensorValue, SensorValueType,
    Service, State, StateClass,
};

use crate::model::{Family, LITTER_STATUSES, LitterModel, Reading};

/// The amounts a Fresh Element Mini dispenses, in grams.
pub const FEED_GRAMS: std::ops::RangeInclusive<u32> = 5..=50;
pub const FEED_STEP: u32 = 5;

/// One entity of a device: its key (the end of its unique id), its name, what it can do, and
/// whether it's a diagnostic.
#[derive(Debug, Clone, PartialEq)]
pub struct Entity {
    pub key: &'static str,
    pub name: &'static str,
    pub capabilities: Capabilities,
    pub category: Option<EntityCategory>,
}

/// What a service call asks of PetKit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Feed { grams: u32 },
}

pub fn entities(family: Family) -> Vec<Entity> {
    let mut list = match family {
        Family::FeederMini => vec![
            Entity {
                key: "feed",
                name: "Feed",
                capabilities: Capabilities::Select(SelectCapabilities {
                    options: feed_options(),
                }),
                category: None,
            },
            binary("food_low", "Food low", BinarySensorClass::Problem),
            measured(
                "fed_today",
                "Fed today",
                Some(SensorClass::Weight),
                "g",
                StateClass::TotalIncreasing,
            ),
            measured(
                "planned_today",
                "Planned today",
                Some(SensorClass::Weight),
                "g",
                StateClass::Measurement,
            ),
            measured(
                "desiccant_days",
                "Desiccant left",
                Some(SensorClass::Duration),
                "d",
                StateClass::Measurement,
            ),
        ],
        Family::Litter(model) => {
            let mut list = vec![
                Entity {
                    key: "status",
                    name: "Status",
                    capabilities: Capabilities::Sensor(SensorCapabilities {
                        value_type: SensorValueType::Text,
                        device_class: None,
                        unit: None,
                        state_class: None,
                        options: LITTER_STATUSES.iter().map(|s| (*s).to_owned()).collect(),
                    }),
                    category: None,
                },
                measured(
                    "litter_level",
                    "Litter level",
                    None,
                    "%",
                    StateClass::Measurement,
                ),
                measured(
                    "litter_weight",
                    "Litter weight",
                    Some(SensorClass::Weight),
                    "kg",
                    StateClass::Measurement,
                ),
                binary("litter_low", "Litter low", BinarySensorClass::Problem),
                binary("bin_full", "Waste bin full", BinarySensorClass::Problem),
                measured(
                    "used_today",
                    "Uses today",
                    None,
                    "uses",
                    StateClass::TotalIncreasing,
                ),
            ];
            list.push(match model {
                LitterModel::PuraX => measured(
                    "deodorant_level",
                    "Deodorant level",
                    None,
                    "%",
                    StateClass::Measurement,
                ),
                LitterModel::PuraMax => measured(
                    "deodorant_days",
                    "Odour eliminator left",
                    Some(SensorClass::Duration),
                    "d",
                    StateClass::Measurement,
                ),
                LitterModel::Purobot => measured(
                    "deodorant_days",
                    "Purifier left",
                    Some(SensorClass::Duration),
                    "d",
                    StateClass::Measurement,
                ),
            });
            list
        }
    };
    list.push(Entity {
        key: "error",
        name: "Error",
        capabilities: Capabilities::Sensor(SensorCapabilities {
            value_type: SensorValueType::Text,
            device_class: None,
            unit: None,
            state_class: None,
            options: Vec::new(),
        }),
        category: Some(EntityCategory::Diagnostic),
    });
    list.push(Entity {
        category: Some(EntityCategory::Diagnostic),
        ..measured(
            "signal",
            "Wi-Fi signal",
            Some(SensorClass::SignalStrength),
            "dBm",
            StateClass::Measurement,
        )
    });
    list
}

/// The state of the entity with `key`, or `None` while nothing is known. The feed select has
/// none: it's an action, not a setting.
pub fn state(key: &str, reading: &Reading) -> Option<State> {
    let number = |value: Option<f64>| {
        value.map(|value| {
            State::Sensor(SensorState {
                value: SensorValue::Number(value),
            })
        })
    };
    let on = |value: Option<bool>| value.map(|on| State::BinarySensor(BinarySensorState { on }));
    let words = |value: Option<&String>| {
        value.map(|value| {
            State::Sensor(SensorState {
                value: SensorValue::Text(value.clone()),
            })
        })
    };
    match key {
        "food_low" => on(reading.food_low),
        "fed_today" => number(reading.fed_today),
        "planned_today" => number(reading.planned_today),
        "desiccant_days" => number(reading.desiccant_days),
        "status" => words(reading.status.as_ref()),
        "litter_level" => number(reading.litter_percent),
        "litter_weight" => number(reading.litter_kg),
        "litter_low" => on(reading.litter_low),
        "bin_full" => on(reading.bin_full),
        "used_today" => number(reading.used_today),
        "deodorant_level" => number(reading.deodorant_percent),
        "deodorant_days" => number(reading.deodorant_days),
        "error" => reading.error.as_ref().map(|error| {
            State::Sensor(SensorState {
                value: SensorValue::Text(if error.is_empty() {
                    "none".into()
                } else {
                    error.clone()
                }),
            })
        }),
        "signal" => number(reading.signal),
        _ => None,
    }
}

/// What carrying out `service` on the entity with `key` asks of PetKit.
pub fn command(family: Family, key: &str, service: &Service) -> Result<Command, ServiceError> {
    match (family, key, service) {
        (Family::FeederMini, "feed", Service::SelectSelectOption(choice)) => {
            let grams = grams_of(&choice.option).ok_or_else(|| {
                ServiceError::failed(format!(
                    "Feed amount must be {} to {} g, in steps of {FEED_STEP} g",
                    FEED_GRAMS.start(),
                    FEED_GRAMS.end()
                ))
            })?;
            Ok(Command::Feed { grams })
        }
        _ => Err(ServiceError::failed(
            "This device does not support this action",
        )),
    }
}

/// The feed select's options: "5 g" to "50 g".
fn feed_options() -> Vec<String> {
    FEED_GRAMS
        .step_by(FEED_STEP as usize)
        .map(|grams| format!("{grams} g"))
        .collect()
}

/// The grams an option asks for, when it's one a feeder dispenses. "20 g", "20g" and "20" all
/// read as 20; anything else, 0 included, is refused, so a typo can't empty the hopper.
pub fn grams_of(option: &str) -> Option<u32> {
    let digits = option.trim().trim_end_matches('g').trim();
    let grams: u32 = digits.parse().ok()?;
    (FEED_GRAMS.contains(&grams) && grams.is_multiple_of(FEED_STEP)).then_some(grams)
}

fn measured(
    key: &'static str,
    name: &'static str,
    class: Option<SensorClass>,
    unit: &str,
    state_class: StateClass,
) -> Entity {
    Entity {
        key,
        name,
        capabilities: Capabilities::Sensor(SensorCapabilities {
            value_type: SensorValueType::Number,
            device_class: class,
            unit: Some(unit.to_owned()),
            state_class: Some(state_class),
            options: Vec::new(),
        }),
        category: None,
    }
}

fn binary(key: &'static str, name: &'static str, class: BinarySensorClass) -> Entity {
    Entity {
        key,
        name,
        capabilities: Capabilities::BinarySensor(BinarySensorCapabilities {
            device_class: Some(class),
        }),
        category: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use irori_types::{EntityDescription, Name, SelectOption, UniqueId};

    /// Every entity of every family is one the core accepts, of a kind the manifest lists, and
    /// every state it can report is one its entity takes.
    #[test]
    fn every_family_describes_valid_entities_with_distinct_keys() {
        let manifest = irori_protocol::parse_manifest(include_str!("../irori-extension.toml"))
            .expect("a valid manifest");
        let kinds = &manifest.contributes.protocol[0].entity_kinds;
        let full = Reading {
            status: Some("cleaning".into()),
            error: Some(String::new()),
            ..Reading::default()
        };
        for family in [
            Family::FeederMini,
            Family::Litter(LitterModel::PuraX),
            Family::Litter(LitterModel::PuraMax),
            Family::Litter(LitterModel::Purobot),
        ] {
            let mut keys = Vec::new();
            for entity in entities(family) {
                assert!(
                    !keys.contains(&entity.key),
                    "{family:?} has {} twice",
                    entity.key
                );
                keys.push(entity.key);
                let described = EntityDescription {
                    unique_id: UniqueId::try_from(format!("123:{}", entity.key)).expect("valid"),
                    name: Some(Name::try_from(entity.name).expect("valid")),
                    device_unique_id: Some(UniqueId::try_from("123").expect("valid")),
                    suggested_object_id: None,
                    capabilities: entity.capabilities,
                    entity_category: entity.category,
                    description: None,
                    table: None,
                };
                assert!(
                    kinds.contains(&described.kind()),
                    "{family:?} {}",
                    entity.key
                );
                let json = serde_json::to_value(&described).expect("json");
                serde_json::from_value::<EntityDescription>(json)
                    .unwrap_or_else(|error| panic!("{family:?} {}: {error}", entity.key));
            }
            assert_eq!(
                state("status", &full),
                Some(State::Sensor(SensorState {
                    value: SensorValue::Text("cleaning".into())
                }))
            );
        }
    }

    #[test]
    fn a_feed_is_one_of_the_amounts_the_feeder_dispenses() {
        let feed = |option: &str| {
            command(
                Family::FeederMini,
                "feed",
                &Service::SelectSelectOption(SelectOption {
                    option: option.into(),
                }),
            )
        };
        assert_eq!(feed("20 g"), Ok(Command::Feed { grams: 20 }));
        assert_eq!(feed("50g"), Ok(Command::Feed { grams: 50 }));
        for refused in ["0 g", "55 g", "7 g", "500", "-5", "lots", ""] {
            assert!(feed(refused).is_err(), "{refused:?} would feed");
        }
        assert_eq!(feed_options().first().map(String::as_str), Some("5 g"));
        assert_eq!(feed_options().len(), 10);
        assert!(
            command(
                Family::Litter(LitterModel::PuraMax),
                "feed",
                &Service::ButtonPress
            )
            .is_err()
        );
    }
}
