//! From a PetKit device to Irori entities, and from a service call back to what PetKit is asked.
//!
//! A feeder is fed with two entities: "Feed amount", a slider of 5 g to 50 g that Irori keeps,
//! and "Serve", a button that dispenses that amount once. A litter box has a button for each of
//! the actions the PetKit app offers it: clean, dump, deodorize, level, and pause, resume or stop
//! what it's doing.

use irori_protocol::ServiceError;
use irori_types::{
    BinarySensorCapabilities, BinarySensorClass, BinarySensorState, ButtonCapabilities,
    Capabilities, EntityCategory, NumberCapabilities, NumberMode, NumberState, SensorCapabilities,
    SensorClass, SensorState, SensorValue, SensorValueType, Service, State, StateClass,
};

use crate::model::{Family, LITTER_STATUSES, LitterModel, Reading};

/// The amounts a Fresh Element Mini dispenses, in grams.
pub const FEED_GRAMS: std::ops::RangeInclusive<u32> = 5..=50;
pub const FEED_STEP: u32 = 5;
/// The feed amount until a person sets one.
pub const DEFAULT_FEED_GRAMS: u32 = 10;

/// One entity of a device: its key (the end of its unique id), its name, what it can do, and
/// whether it's a diagnostic.
#[derive(Debug, Clone, PartialEq)]
pub struct Entity {
    pub key: &'static str,
    pub name: &'static str,
    pub capabilities: Capabilities,
    pub category: Option<EntityCategory>,
}

/// What a service call asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Remember the amount "Serve" dispenses. Nothing is sent to PetKit.
    SetAmount { grams: u32 },
    /// Dispense now, once.
    Feed { grams: u32 },
    /// Ask a litter box to do something.
    Litter(LitterCommand),
}

/// A litter box command as PetKit's `controlDevice` takes it: an action and a mode number,
/// sent as `kv={"<action>_action": <mode>}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitterCommand {
    pub action: LitterAction,
    pub mode: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LitterAction {
    Start,
    /// Pauses the work in progress.
    Stop,
    Continue,
    /// Ends the work in progress.
    End,
}

impl LitterAction {
    pub fn name(self) -> &'static str {
        match self {
            LitterAction::Start => "start",
            LitterAction::Stop => "stop",
            LitterAction::Continue => "continue",
            LitterAction::End => "end",
        }
    }
}

/// PetKit's mode numbers for the work a litter box starts.
const CLEAN: i64 = 0;
const DUMP: i64 = 1;
const DEODORIZE: i64 = 2;
const LEVEL: i64 = 4;

pub fn entities(family: Family) -> Vec<Entity> {
    let mut list = match family {
        Family::FeederMini => vec![
            Entity {
                key: "feed_amount",
                name: "Feed amount",
                capabilities: Capabilities::Number(NumberCapabilities {
                    min: f64::from(*FEED_GRAMS.start()),
                    max: f64::from(*FEED_GRAMS.end()),
                    step: f64::from(FEED_STEP),
                    unit: Some("g".to_owned()),
                    device_class: Some(SensorClass::Weight),
                    mode: NumberMode::Slider,
                }),
                category: None,
            },
            button("serve", "Serve"),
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
            list.push(button("clean", "Clean"));
            if matches!(model, LitterModel::PuraX | LitterModel::PuraMax) {
                // The Purobot Crystal Duo can't dump, and Purobot is all three newer models.
                list.push(button("dump", "Dump litter"));
            }
            if model == LitterModel::PuraX {
                // The Pura X sprays its own deodorant; the Pura Max needs an add-on to.
                list.push(button("deodorize", "Deodorize"));
            }
            list.push(button("level", "Level litter"));
            list.push(button("pause", "Pause"));
            list.push(button("resume", "Resume"));
            list.push(button("stop", "Stop"));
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

/// The state of the entity with `key`, or `None` while nothing is known or it has none (a
/// button). `amount` is the feeder's feed amount.
pub fn state(key: &str, reading: &Reading, amount: u32) -> Option<State> {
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
        "feed_amount" => Some(State::Number(NumberState {
            value: f64::from(amount),
        })),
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

/// What carrying out `service` on the entity with `key` asks for. `reading` is what the device
/// last said, `amount` the feeder's feed amount.
pub fn command(
    family: Family,
    key: &str,
    service: &Service,
    reading: &Reading,
    amount: u32,
) -> Result<Command, ServiceError> {
    let start = |mode| {
        Ok(Command::Litter(LitterCommand {
            action: LitterAction::Start,
            mode,
        }))
    };
    let on_work = |action| {
        let idle = reading
            .status
            .as_deref()
            .is_none_or(|status| status == "idle");
        match reading.work_mode {
            Some(mode) if !idle => Ok(Command::Litter(LitterCommand { action, mode })),
            _ => Err(ServiceError::failed(
                "The litter box is idle; there is nothing to pause, resume or stop",
            )),
        }
    };
    let entity_here = entities(family).iter().any(|entity| entity.key == key);
    match (family, key, service) {
        _ if !entity_here => Err(unsupported()),
        (Family::FeederMini, "feed_amount", Service::NumberSetValue(set)) => {
            let grams = grams_of(set.value).ok_or_else(|| {
                ServiceError::failed(format!(
                    "Feed amount must be {} to {} g, in steps of {FEED_STEP} g",
                    FEED_GRAMS.start(),
                    FEED_GRAMS.end()
                ))
            })?;
            Ok(Command::SetAmount { grams })
        }
        (Family::FeederMini, "serve", Service::ButtonPress) => Ok(Command::Feed { grams: amount }),
        (Family::Litter(_), "clean", Service::ButtonPress) => start(CLEAN),
        (Family::Litter(_), "dump", Service::ButtonPress) => start(DUMP),
        (Family::Litter(_), "deodorize", Service::ButtonPress) => start(DEODORIZE),
        (Family::Litter(_), "level", Service::ButtonPress) => start(LEVEL),
        (Family::Litter(_), "pause", Service::ButtonPress) => on_work(LitterAction::Stop),
        (Family::Litter(_), "resume", Service::ButtonPress) => on_work(LitterAction::Continue),
        (Family::Litter(_), "stop", Service::ButtonPress) => on_work(LitterAction::End),
        _ => Err(unsupported()),
    }
}

fn unsupported() -> ServiceError {
    ServiceError::failed("This device does not support this action")
}

/// The grams a feed amount asks for, when it's one a feeder dispenses: a whole multiple of 5
/// from 5 to 50. Anything else, 0 included, is refused, so a typo can't empty the hopper.
pub fn grams_of(value: f64) -> Option<u32> {
    if !value.is_finite() || value.fract() != 0.0 || value < 0.0 {
        return None;
    }
    let grams = value as u32;
    (FEED_GRAMS.contains(&grams) && grams.is_multiple_of(FEED_STEP)).then_some(grams)
}

fn button(key: &'static str, name: &'static str) -> Entity {
    Entity {
        key,
        name,
        capabilities: Capabilities::Button(ButtonCapabilities { device_class: None }),
        category: None,
    }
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
    use irori_types::{EntityDescription, Name, NumberSetValue, UniqueId};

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
                    room_of: None,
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
                state("status", &full, DEFAULT_FEED_GRAMS),
                Some(State::Sensor(SensorState {
                    value: SensorValue::Text("cleaning".into())
                }))
            );
        }
    }

    #[test]
    fn the_feed_amount_is_one_the_feeder_dispenses_and_serve_feeds_it() {
        let idle = Reading::default();
        let set = |value: f64| {
            command(
                Family::FeederMini,
                "feed_amount",
                &Service::NumberSetValue(NumberSetValue { value }),
                &idle,
                DEFAULT_FEED_GRAMS,
            )
        };
        assert_eq!(set(20.0), Ok(Command::SetAmount { grams: 20 }));
        assert_eq!(set(50.0), Ok(Command::SetAmount { grams: 50 }));
        for refused in [0.0, 55.0, 7.0, 12.5, -5.0, f64::NAN, 500.0] {
            assert!(set(refused).is_err(), "{refused} would be fed");
        }
        assert_eq!(
            command(
                Family::FeederMini,
                "serve",
                &Service::ButtonPress,
                &idle,
                25
            ),
            Ok(Command::Feed { grams: 25 })
        );
        assert!(
            command(
                Family::Litter(LitterModel::PuraMax),
                "serve",
                &Service::ButtonPress,
                &idle,
                25
            )
            .is_err()
        );
        assert_eq!(
            state("feed_amount", &idle, 25),
            Some(State::Number(NumberState { value: 25.0 }))
        );
    }

    #[test]
    fn litter_buttons_start_work_and_pause_resume_or_stop_what_it_is_doing() {
        let press = |model, key: &str, reading: &Reading| {
            command(
                Family::Litter(model),
                key,
                &Service::ButtonPress,
                reading,
                10,
            )
        };
        let idle = Reading {
            status: Some("idle".into()),
            work_mode: Some(1),
            ..Reading::default()
        };
        let start = |mode| {
            Ok(Command::Litter(LitterCommand {
                action: LitterAction::Start,
                mode,
            }))
        };
        assert_eq!(press(LitterModel::PuraMax, "clean", &idle), start(0));
        assert_eq!(press(LitterModel::PuraMax, "dump", &idle), start(1));
        assert_eq!(press(LitterModel::PuraX, "deodorize", &idle), start(2));
        assert_eq!(press(LitterModel::PuraMax, "level", &idle), start(4));
        assert!(press(LitterModel::PuraMax, "deodorize", &idle).is_err());
        assert!(press(LitterModel::Purobot, "dump", &idle).is_err());
        // Idle, even with an old mode: nothing to pause.
        for key in ["pause", "resume", "stop"] {
            assert!(press(LitterModel::PuraX, key, &idle).is_err(), "{key}");
        }
        let dumping = Reading {
            status: Some("paused".into()),
            work_mode: Some(1),
            ..Reading::default()
        };
        for (key, action) in [
            ("pause", LitterAction::Stop),
            ("resume", LitterAction::Continue),
            ("stop", LitterAction::End),
        ] {
            assert_eq!(
                press(LitterModel::PuraX, key, &dumping),
                Ok(Command::Litter(LitterCommand { action, mode: 1 })),
                "{key}"
            );
        }
    }
}
