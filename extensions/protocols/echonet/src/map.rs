//! A node's objects as Irori devices, entities and states, and commands as the properties to set.
//!
//! Each object is a device: a meter and a solar unit in one box are two. Ids are built from the
//! node's identification number and the object, so they survive a new address. An entity is
//! made for a reading only when the object lists its property in its Get map.

use std::collections::BTreeMap;

use irori_types::{
    BinarySensorCapabilities, BinarySensorState, Capabilities, DeviceDescription,
    EntityDescription, Name, NumberCapabilities, NumberMode, NumberState, SelectCapabilities,
    SelectState, SensorCapabilities, SensorState, SensorValue, SensorValueType, Service, State,
    StateClass, SwitchCapabilities, SwitchState, UniqueId, WaterHeaterCapabilities,
    WaterHeaterMode, WaterHeaterState,
};

use crate::classes::{self, COMMON, Control, Kind, Reading, Setting, SettingValue, Value, heater};
use crate::frame::{Property, epc};
use crate::node::{Object, Setup};

/// The heating setting (`0xB0`) by its codes, under the names Home Assistant's ECHONET Lite
/// integration gives them, so a flow brought over from it keeps working.
pub const HEATING_MODES: [(u8, &str); 3] = [
    (0x41, "auto"),
    (0x42, "manual_heating"),
    (0x43, "manual_no_heating"),
];

const ON: u8 = 0x30;
const OFF: u8 = 0x31;

#[derive(Debug, Clone, PartialEq)]
pub struct Described {
    pub devices: Vec<DeviceDescription>,
    pub entities: Vec<EntityDescription>,
}

fn id(text: String) -> Result<UniqueId, String> {
    UniqueId::try_from(text).map_err(|error| error.to_string())
}

fn name(text: &str) -> Result<Name, String> {
    let cut: String = text.chars().take(100).collect();
    Name::try_from(cut.trim()).map_err(|error| error.to_string())
}

pub fn device_key(node: &str, object: &Object) -> String {
    format!("{node}-{}", object.eoj)
}

pub fn heater_id(node: &str, object: &Object) -> Result<UniqueId, String> {
    id(format!("{}-water_heater", device_key(node, object)))
}

/// The readings an object has: its class's and the common ones, those it lists in its Get map.
fn readings(object: &Object) -> impl Iterator<Item = &'static Reading> + '_ {
    classes::class(object.eoj.class)
        .map(|class| class.readings)
        .unwrap_or_default()
        .iter()
        .chain(COMMON)
        .filter(|reading| object.get_map.contains(&reading.epc))
}

/// The settings an object has: its class's, those it lists in its Get map.
fn settings(object: &Object) -> impl Iterator<Item = Setting> + '_ {
    classes::settings(
        object.eoj.class,
        object.manufacturer,
        object.product.as_deref(),
    )
    .into_iter()
    .filter(|setting| object.get_map.contains(&setting.epc))
}

/// The id of a setting's entity.
pub fn setting_id(node: &str, object: &Object, setting: &Setting) -> Result<UniqueId, String> {
    // A number offered as a list is a select, and an entity can't change kind, so it has an id
    // of its own: a model's profile can turn the one into the other.
    let list = match setting.control {
        Control::Number { limits, .. } if !limits.only.is_empty() => "_choice",
        _ => "",
    };
    id(format!(
        "{}-{}{list}",
        device_key(node, object),
        setting.suffix
    ))
}

/// What the water heater entity is: its heating modes.
const HEATER_ABOUT: &str = "When the heater heats its tank. auto: the heater decides, mostly at \
    night. manual_heating: heat now. manual_no_heating: do not heat.";

/// The settings that can be changed, by entity: those in the object's Set map.
pub fn controls(node: &str, object: &Object) -> Result<Vec<(UniqueId, u8)>, String> {
    settings(object)
        .filter(|setting| object.set_map.contains(&setting.epc))
        .map(|setting| Ok((setting_id(node, object, &setting)?, setting.epc)))
        .collect()
}

fn setting_capabilities(setting: &Setting, settable: bool) -> Capabilities {
    match (setting.control, settable) {
        (Control::Toggle { .. }, true) => {
            Capabilities::Switch(SwitchCapabilities { device_class: None })
        }
        (Control::Toggle { .. }, false) => Capabilities::BinarySensor(BinarySensorCapabilities {
            device_class: setting.binary_class,
        }),
        (Control::Choice(choices), true) => Capabilities::Select(SelectCapabilities {
            options: choices.iter().map(|(_, name)| (*name).to_owned()).collect(),
        }),
        (Control::Choice(choices), false) => Capabilities::Sensor(SensorCapabilities {
            value_type: SensorValueType::Text,
            device_class: None,
            unit: None,
            state_class: None,
            options: choices.iter().map(|(_, name)| (*name).to_owned()).collect(),
        }),
        // A number that takes only some values between its ends is a list of them.
        (Control::Number { limits, unit, .. }, true) if !limits.only.is_empty() => {
            Capabilities::Select(SelectCapabilities {
                options: limits
                    .only
                    .iter()
                    .map(|value| listed(f64::from(*value), unit))
                    .collect(),
            })
        }
        (
            Control::Number {
                limits,
                unit,
                class,
                ..
            },
            true,
        ) => Capabilities::Number(NumberCapabilities {
            min: limits.min,
            max: limits.max,
            step: limits.step,
            unit: unit.map(str::to_owned),
            device_class: class,
            mode: NumberMode::Auto,
        }),
        (Control::Number { unit, class, .. }, false) => Capabilities::Sensor(SensorCapabilities {
            value_type: SensorValueType::Number,
            device_class: class,
            unit: unit.map(str::to_owned),
            state_class: Some(StateClass::Measurement),
            options: Vec::new(),
        }),
    }
}

fn setting_state(setting: &Setting, settable: bool, edt: &[u8]) -> Option<State> {
    Some(match (setting.read(edt)?, settable) {
        (SettingValue::On(on), true) => State::Switch(SwitchState { on }),
        (SettingValue::On(on), false) => State::BinarySensor(BinarySensorState { on }),
        (SettingValue::Choice(name), true) => State::Select(SelectState {
            option: name.to_owned(),
        }),
        (SettingValue::Choice(name), false) => State::Sensor(SensorState {
            value: SensorValue::Text(name.to_owned()),
        }),
        (SettingValue::Number(value), true) => match setting.control {
            Control::Number { limits, unit, .. } if !limits.only.is_empty() => {
                // A value its list doesn't have shows as unknown.
                if !limits.takes(value) {
                    return None;
                }
                State::Select(SelectState {
                    option: listed(value, unit),
                })
            }
            _ => State::Number(NumberState { value }),
        },
        (SettingValue::Number(value), false) => State::Sensor(SensorState {
            value: SensorValue::Number(value),
        }),
    })
}

/// A listed number's option: the value and its unit, e.g. `42 °C`.
fn listed(value: f64, unit: Option<&str>) -> String {
    match unit {
        Some(unit) => format!("{value} {unit}"),
        None => value.to_string(),
    }
}

/// What a number setting takes, in words.
fn taken(setting: &Setting, limits: &classes::Limits) -> String {
    let unit = match setting.control {
        Control::Number {
            unit: Some(unit), ..
        } => format!(" {unit}"),
        _ => String::new(),
    };
    let values = if limits.only.is_empty() {
        let step = if limits.step > 1.0 {
            format!(" in steps of {}", limits.step)
        } else {
            String::new()
        };
        format!("from {} to {}{unit}{step}", limits.min, limits.max)
    } else {
        let mut values: Vec<String> = Vec::new();
        let mut run: Vec<u16> = Vec::new();
        let flush = |run: &mut Vec<u16>, values: &mut Vec<String>| {
            match run.as_slice() {
                [] => {}
                [one] => values.push(one.to_string()),
                [first, .., last] => values.push(format!("{first} to {last}")),
            }
            run.clear();
        };
        for value in limits.only {
            if run.last().is_some_and(|last| last + 1 != *value) {
                flush(&mut run, &mut values);
            }
            run.push(*value);
        }
        flush(&mut run, &mut values);
        let last = values.pop().unwrap_or_default();
        if values.is_empty() {
            format!("{last}{unit}")
        } else {
            format!("{} or {last}{unit}", values.join(", "))
        }
    };
    format!("{} takes {values}.", setting.name)
}

/// The bytes that set `setting` as `service` asks, or why it can't be sent.
fn set_setting(setting: &Setting, service: &Service) -> Result<Vec<u8>, String> {
    match (setting.control, service) {
        (Control::Toggle { on, .. }, Service::SwitchTurnOn) => Ok(vec![on]),
        (Control::Toggle { off, .. }, Service::SwitchTurnOff) => Ok(vec![off]),
        (Control::Choice(choices), Service::SelectSelectOption(data)) => choices
            .iter()
            .find(|(_, name)| *name == data.option)
            .map(|(code, _)| vec![*code])
            .ok_or_else(|| format!("{} has no option {}.", setting.name, data.option)),
        (
            Control::Number {
                limits,
                bytes,
                unit,
                ..
            },
            Service::SelectSelectOption(data),
        ) if !limits.only.is_empty() => limits
            .only
            .iter()
            .map(|value| f64::from(*value))
            .find(|value| listed(*value, unit) == data.option)
            .map(|value| number_bytes(value, bytes))
            .ok_or_else(|| format!("{} has no option {}.", setting.name, data.option)),
        (Control::Number { limits, bytes, .. }, Service::NumberSetValue(data)) => {
            let value = data.value.round();
            if !limits.takes(value) {
                return Err(taken(setting, &limits));
            }
            Ok(number_bytes(value, bytes))
        }
        _ => Err(format!("{} does not support this command.", setting.name)),
    }
}

/// A number it takes, as `bytes` big-endian bytes.
fn number_bytes(value: f64, bytes: usize) -> Vec<u8> {
    // In its limits, so the cast keeps the value.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let raw = value as u32;
    raw.to_be_bytes()[4 - bytes..].to_vec()
}

fn is_heater(object: &Object) -> bool {
    object.eoj.class == classes::WATER_HEATER && object.get_map.contains(&heater::HEATING)
}

/// Whether the object becomes a device: it has something this extension shows.
pub fn shown(object: &Object) -> bool {
    !classes::is_skipped(object.eoj.class)
        && (is_heater(object)
            || readings(object).next().is_some()
            || settings(object).next().is_some())
}

/// What to read from an object at every poll.
pub fn wanted(object: &Object) -> Vec<u8> {
    if !shown(object) {
        return Vec::new();
    }
    let mut out: Vec<u8> = Vec::new();
    let heater_codes = [
        epc::OPERATION_STATUS,
        heater::HEATING,
        heater::TARGET,
        heater::WATER,
    ];
    let heater_codes = if is_heater(object) {
        heater_codes.as_slice()
    } else {
        &[]
    };
    let heater_codes = heater_codes
        .iter()
        .copied()
        .filter(|code| object.get_map.contains(code));
    let codes = heater_codes
        .chain(readings(object).map(|reading| reading.epc))
        .chain(settings(object).map(|setting| setting.epc));
    for code in codes {
        if !out.contains(&code) {
            out.push(code);
        }
    }
    out
}

/// A maker's name, for the makers of Japan's home energy equipment.
pub fn manufacturer_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0x000001 => "Hitachi",
        0x000005 => "Sharp",
        0x000006 => "Mitsubishi Electric",
        0x000008 => "Daikin",
        0x00000B | 0x0000FE => "Panasonic",
        0x000016 => "Toshiba",
        0x00003A => "Sekisui House",
        0x00003B => "Kyocera",
        0x000054 => "Noritz",
        0x000059 => "Rinnai",
        0x000064 => "Omron",
        0x000067 => "Corona",
        0x00006C => "Nichicon",
        0x000088 => "Chofu",
        _ => return None,
    })
}

pub fn describe(setup: &Setup) -> Result<Described, String> {
    let mut devices = Vec::new();
    let mut entities = Vec::new();
    for object in setup.objects.iter().filter(|object| shown(object)) {
        let key = device_key(&setup.id, object);
        let device = id(key.clone())?;
        let class_name = classes::class(object.eoj.class).map_or_else(
            || classes::other_name(object.eoj.class),
            |class| class.name.to_owned(),
        );
        let device_name = match &object.product {
            Some(model) => format!("{class_name} {model}"),
            None => class_name,
        };
        devices.push(DeviceDescription {
            unique_id: device.clone(),
            name: name(&device_name)?,
            manufacturer: object
                .manufacturer
                .or(setup.manufacturer)
                .and_then(manufacturer_name)
                .map(str::to_owned),
            model: object.product.clone(),
            sw_version: None,
            hw_version: None,
            serial_number: None,
            suggested_area: None,
            via_device_unique_id: None,
            connections: Vec::new(),
        });
        if is_heater(object) {
            entities.push(EntityDescription {
                room_of: None,
                table: None,
                description: Some(HEATER_ABOUT.to_owned()),
                unique_id: heater_id(&setup.id, object)?,
                // The device's main feature: it takes the device's name.
                name: None,
                device_unique_id: Some(device.clone()),
                suggested_object_id: None,
                capabilities: Capabilities::WaterHeater(heater_capabilities(object)),
                entity_category: None,
            });
        }
        for reading in readings(object) {
            entities.push(EntityDescription {
                room_of: None,
                table: classes::reading_cell(object.eoj.class, reading),
                description: classes::reading_about(object.eoj.class, reading.epc)
                    .map(str::to_owned),
                unique_id: id(format!("{key}-{}", reading.suffix))?,
                name: Some(name(reading.name)?),
                device_unique_id: Some(device.clone()),
                suggested_object_id: None,
                capabilities: match reading.kind {
                    Kind::Sensor {
                        class,
                        unit,
                        state_class,
                        category: _,
                    } => Capabilities::Sensor(SensorCapabilities {
                        value_type: SensorValueType::Number,
                        device_class: class,
                        unit: Some(unit.to_owned()),
                        state_class: Some(state_class),
                        options: Vec::new(),
                    }),
                    Kind::Binary { class } => {
                        Capabilities::BinarySensor(BinarySensorCapabilities {
                            device_class: class,
                        })
                    }
                },
                entity_category: match reading.kind {
                    Kind::Sensor { category, .. } => category,
                    Kind::Binary { .. } => None,
                },
            });
        }
        for setting in settings(object) {
            entities.push(EntityDescription {
                room_of: None,
                table: None,
                description: Some(setting.about.to_owned()),
                unique_id: setting_id(&setup.id, object, &setting)?,
                name: Some(name(setting.name)?),
                device_unique_id: Some(device.clone()),
                suggested_object_id: None,
                capabilities: setting_capabilities(&setting, object.set_map.contains(&setting.epc)),
                entity_category: setting.category,
            });
        }
    }
    Ok(Described { devices, entities })
}

fn heater_capabilities(object: &Object) -> WaterHeaterCapabilities {
    WaterHeaterCapabilities {
        operation_modes: HEATING_MODES
            .iter()
            .filter_map(|(_, mode)| WaterHeaterMode::named(mode))
            .collect(),
        min_temp: 0.0,
        max_temp: 100.0,
        temp_step: 1.0,
        target_temperature: object.set_map.contains(&heater::TARGET),
        on_off: object.set_map.contains(&epc::OPERATION_STATUS),
    }
}

fn heater_state(object: &Object, values: &BTreeMap<u8, Vec<u8>>) -> Option<State> {
    let on_off = object.set_map.contains(&epc::OPERATION_STATUS);
    let switched_off = values.get(&epc::OPERATION_STATUS).map(Vec::as_slice) == Some(&[OFF]);
    let operation_mode = if on_off && switched_off {
        WaterHeaterMode::Off
    } else {
        let code = values
            .get(&heater::HEATING)
            .and_then(|edt| match edt.as_slice() {
                [code] => Some(*code),
                _ => None,
            })?;
        let (_, mode) = HEATING_MODES.iter().find(|(known, _)| *known == code)?;
        WaterHeaterMode::named(mode)?
    };
    Some(State::WaterHeater(WaterHeaterState {
        operation_mode,
        current_temperature: values
            .get(&heater::WATER)
            .and_then(|edt| classes::target_celsius(edt)),
        target_temperature: values
            .get(&heater::TARGET)
            .and_then(|edt| classes::target_celsius(edt)),
    }))
}

/// Every entity of the object and its state in `values`: unknown when the value isn't there or
/// isn't one.
pub fn states(
    node: &str,
    object: &Object,
    values: &BTreeMap<u8, Vec<u8>>,
) -> Result<BTreeMap<UniqueId, Option<State>>, String> {
    let mut out = BTreeMap::new();
    if !shown(object) {
        return Ok(out);
    }
    if is_heater(object) {
        out.insert(heater_id(node, object)?, heater_state(object, values));
    }
    let key = device_key(node, object);
    for reading in readings(object) {
        let state = values
            .get(&reading.epc)
            .and_then(|edt| (reading.decode)(edt, &object.context))
            .map(|value| match value {
                Value::Number(number) => State::Sensor(SensorState {
                    value: SensorValue::Number(number),
                }),
                Value::On(on) => State::BinarySensor(BinarySensorState { on }),
            });
        out.insert(id(format!("{key}-{}", reading.suffix))?, state);
    }
    for setting in settings(object) {
        let settable = object.set_map.contains(&setting.epc);
        let state = values
            .get(&setting.epc)
            .and_then(|edt| setting_state(&setting, settable, edt));
        out.insert(setting_id(node, object, &setting)?, state);
    }
    Ok(out)
}

/// The properties a command sets on the heater, or why it can't be sent. Only what the object
/// lists in its Set map is ever sent.
pub fn command(
    object: &Object,
    setting: Option<u8>,
    service: &Service,
) -> Result<Vec<Property>, String> {
    let settable = |code: u8| object.set_map.contains(&code);
    if let Some(code) = setting {
        let setting = settings(object)
            .find(|setting| setting.epc == code)
            .ok_or_else(|| "This setting is not available.".to_owned())?;
        if !settable(code) {
            return Err(format!(
                "{} can't be changed over ECHONET Lite.",
                setting.name
            ));
        }
        return Ok(vec![Property {
            epc: code,
            edt: set_setting(&setting, service)?,
        }]);
    }
    let power = |on: bool| -> Result<Property, String> {
        if !settable(epc::OPERATION_STATUS) {
            return Err(if on {
                "This water heater does not support on/off control. Set its heating mode instead."
                    .into()
            } else {
                "This water heater does not support on/off control. Set the mode to manual_no_heating to stop heating.".into()
            });
        }
        Ok(Property {
            epc: epc::OPERATION_STATUS,
            edt: vec![if on { ON } else { OFF }],
        })
    };
    let mode = |mode: &WaterHeaterMode| -> Result<Vec<Property>, String> {
        if *mode == WaterHeaterMode::Off {
            return Ok(vec![power(false)?]);
        }
        let (code, _) = HEATING_MODES
            .iter()
            .find(|(_, name)| *name == mode.as_str())
            .ok_or_else(|| {
                format!(
                    "This water heater does not support the mode {}.",
                    mode.as_str()
                )
            })?;
        if !settable(heater::HEATING) {
            return Err(
                "This water heater does not accept a heating mode over ECHONET Lite.".into(),
            );
        }
        // The heating mode alone, even on a heater with its own switch: choosing a mode never
        // turns on a heater its owner switched off. That is a separate command.
        Ok(vec![Property {
            epc: heater::HEATING,
            edt: vec![*code],
        }])
    };
    match service {
        Service::WaterHeaterSetOperationMode(data) => mode(&data.operation_mode),
        Service::WaterHeaterSetTemperature(data) => {
            if !settable(heater::TARGET) {
                return Err(
                    "This water heater does not accept a target temperature over ECHONET Lite."
                        .into(),
                );
            }
            if !(0.0..=100.0).contains(&data.temperature) {
                return Err("The target temperature must be between 0 and 100 °C.".into());
            }
            // In range, so the cast keeps the value.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let degrees = data.temperature.round() as u8;
            let mut out = vec![Property {
                epc: heater::TARGET,
                edt: vec![degrees],
            }];
            if let Some(chosen) = &data.operation_mode {
                out.extend(mode(chosen)?);
            }
            Ok(out)
        }
        Service::WaterHeaterTurnOn => Ok(vec![power(true)?]),
        Service::WaterHeaterTurnOff => Ok(vec![power(false)?]),
        _ => Err("Supported commands: set mode, set temperature, turn on, turn off.".into()),
    }
}

/// Which readings an object updates on its own (its announcement map), for the README's sake
/// and the tests: everything else is read every poll.
#[cfg(test)]
pub fn announced(object: &Object) -> std::collections::BTreeSet<u8> {
    wanted(object)
        .into_iter()
        .filter(|code| object.inf_map.contains(code))
        .collect()
}

/// Puts the context an object's values need beside them, for tests that build objects by hand.
#[cfg(test)]
pub fn object(class: u16, get: &[u8], set: &[u8]) -> Object {
    Object {
        eoj: crate::frame::Eoj::new(class, 1),
        manufacturer: Some(0x0B),
        product: Some("TEST-1".into()),
        get_map: get.iter().copied().collect(),
        set_map: set.iter().copied().collect(),
        inf_map: std::collections::BTreeSet::new(),
        context: classes::Context::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use irori_types::{WaterHeaterOperationMode, WaterHeaterSetTemperature};
    use std::collections::BTreeSet;

    const NODE: &str = "fe00000b0000000000000000000000000a";

    fn setup(objects: Vec<Object>) -> Setup {
        Setup {
            id: NODE.into(),
            manufacturer: Some(0x0B),
            objects,
        }
    }

    fn ids(described: &Described) -> Vec<&str> {
        described
            .entities
            .iter()
            .map(|entity| entity.unique_id.as_str())
            .collect()
    }

    #[test]
    fn a_solar_unit_shows_only_what_it_answers() {
        let solar = object(classes::SOLAR, &[0x80, 0xE0, 0xE1, 0x88], &[]);
        let described = describe(&setup(vec![solar.clone()])).expect("valid");
        assert_eq!(described.devices.len(), 1);
        assert_eq!(described.devices[0].name.as_str(), "Solar power TEST-1");
        assert_eq!(
            described.devices[0].manufacturer.as_deref(),
            Some("Panasonic")
        );
        assert_eq!(
            ids(&described),
            [
                format!("{NODE}-027901-generating"),
                format!("{NODE}-027901-energy_generated"),
            ]
        );
        // The fault status is never asked, even when listed.
        assert_eq!(wanted(&solar), [0xE0, 0xE1]);
    }

    #[test]
    fn an_object_with_nothing_to_show_is_no_device() {
        let generator_meter = object(0x028E, &[0x80, 0x8A, 0xD0], &[]);
        assert!(!shown(&generator_meter));
        assert!(wanted(&generator_meter).is_empty());
        let metered_other = object(0x0130, &[0x80, 0x84], &[]);
        assert!(shown(&metered_other));
        let controller = object(0x05FF, &[0x84], &[]);
        assert!(!shown(&controller));
        let described = describe(&setup(vec![generator_meter, metered_other])).expect("valid");
        assert_eq!(described.devices.len(), 1);
        assert_eq!(
            described.devices[0].name.as_str(),
            "ECHONET Lite device 0130 TEST-1"
        );
    }

    fn heater(set: &[u8]) -> Object {
        object(
            classes::WATER_HEATER,
            &[0x80, 0x85, 0xB0, 0xB2, 0xB3, 0xC1, 0xC3, 0xE1, 0xE2],
            set,
        )
    }

    #[test]
    fn a_water_heater_has_its_own_modes() {
        let tank = heater(&[0xB0]);
        let described = describe(&setup(vec![tank.clone()])).expect("valid");
        let entity = &described.entities[0];
        assert_eq!(
            entity.unique_id.as_str(),
            format!("{NODE}-026b01-water_heater")
        );
        let Capabilities::WaterHeater(caps) = &entity.capabilities else {
            panic!("a water heater");
        };
        let modes: Vec<&str> = caps
            .operation_modes
            .iter()
            .map(WaterHeaterMode::as_str)
            .collect();
        assert_eq!(modes, ["auto", "manual_heating", "manual_no_heating"]);
        assert!(!caps.target_temperature, "its target isn't in its Set map");
        assert!(!caps.on_off);
        caps.validate().expect("valid capabilities");

        let values: BTreeMap<u8, Vec<u8>> = [
            (0x80, vec![ON]),
            (0xB0, vec![0x41]),
            (0xB3, vec![80]),
            (0xC1, vec![71]),
        ]
        .into();
        let states = states(NODE, &tank, &values).expect("valid");
        let Some(Some(State::WaterHeater(state))) = states.get(&entity.unique_id) else {
            panic!("a heater state");
        };
        assert_eq!(state.operation_mode.as_str(), "auto");
        assert_eq!(state.target_temperature, Some(80.0));
        assert_eq!(state.current_temperature, Some(71.0));
        // Readings it hasn't given yet are unknown.
        let remaining =
            UniqueId::try_from(format!("{NODE}-026b01-hot_water_remaining")).expect("id");
        assert_eq!(states[&remaining], None);
        assert_eq!(wanted(&tank)[..4], [0x80, 0xB0, 0xB3, 0xC1]);
    }

    #[test]
    fn the_heating_mode_is_the_only_thing_set_when_that_is_all_it_takes() {
        let tank = heater(&[0xB0]);
        let set = |service: Service| command(&tank, None, &service);
        let mode = |name: &str| {
            Service::WaterHeaterSetOperationMode(WaterHeaterOperationMode {
                operation_mode: WaterHeaterMode::named(name).expect("mode"),
            })
        };
        assert_eq!(
            set(mode("manual_heating")),
            Ok(vec![Property {
                epc: 0xB0,
                edt: vec![0x42]
            }])
        );
        assert_eq!(
            set(mode("manual_no_heating")),
            Ok(vec![Property {
                epc: 0xB0,
                edt: vec![0x43]
            }])
        );
        assert_eq!(
            set(mode("auto")),
            Ok(vec![Property {
                epc: 0xB0,
                edt: vec![0x41]
            }])
        );
        assert!(set(mode("eco")).is_err());
        assert!(
            set(Service::WaterHeaterTurnOff).is_err(),
            "no switch in its Set map"
        );
        assert!(set(Service::WaterHeaterTurnOn).is_err());
        assert!(
            set(Service::WaterHeaterSetTemperature(
                WaterHeaterSetTemperature {
                    temperature: 60.0,
                    operation_mode: None,
                }
            ))
            .is_err(),
            "its target isn't in its Set map"
        );
        // A heater that doesn't list the heating mode as settable takes nothing.
        let fixed = heater(&[]);
        assert!(command(&fixed, None, &mode("auto")).is_err());
    }

    #[test]
    fn a_heater_with_its_own_switch_turns_off_and_takes_a_target() {
        let tank = heater(&[0x80, 0xB0, 0xB3]);
        let described = describe(&setup(vec![tank.clone()])).expect("valid");
        let Capabilities::WaterHeater(caps) = &described.entities[0].capabilities else {
            panic!("a water heater");
        };
        assert!(caps.on_off && caps.target_temperature);
        // A mode is the mode alone, though the heater also takes a switch.
        assert_eq!(
            command(
                &tank,
                None,
                &Service::WaterHeaterSetOperationMode(WaterHeaterOperationMode {
                    operation_mode: WaterHeaterMode::named("manual_no_heating").expect("a mode"),
                })
            ),
            Ok(vec![Property {
                epc: 0xB0,
                edt: vec![0x43]
            }])
        );
        assert_eq!(
            command(&tank, None, &Service::WaterHeaterTurnOff),
            Ok(vec![Property {
                epc: 0x80,
                edt: vec![OFF]
            }])
        );
        assert_eq!(
            command(
                &tank,
                None,
                &Service::WaterHeaterSetTemperature(WaterHeaterSetTemperature {
                    temperature: 64.6,
                    operation_mode: None,
                })
            ),
            Ok(vec![Property {
                epc: 0xB3,
                edt: vec![65]
            }])
        );
        let off: BTreeMap<u8, Vec<u8>> = [(0x80, vec![OFF]), (0xB0, vec![0x41])].into();
        let states = states(NODE, &tank, &off).expect("valid");
        let id = heater_id(NODE, &tank).expect("id");
        let Some(Some(State::WaterHeater(state))) = states.get(&id) else {
            panic!("a heater state");
        };
        assert_eq!(state.operation_mode, WaterHeaterMode::Off);
    }

    /// The SK376U's maps: a setting in the Set map is a control, one only in the Get map is a
    /// state, and only Set-map codes are ever sent.
    /// A heater's shift forecasts are one table: a row per start time, a column per value.
    #[test]
    fn a_heaters_shift_forecasts_are_one_table() {
        let tank = object(classes::WATER_HEATER, &[0x80, 0xB0, 0xCB, 0xCC], &[0xB0]);
        let described = describe(&setup(vec![tank])).expect("valid");
        let cells: Vec<(String, String)> = described
            .entities
            .iter()
            .filter_map(|entity| entity.table.as_ref())
            .inspect(|cell| assert_eq!(cell.title, "Daytime heating shift forecast"))
            .map(|cell| (cell.row.clone(), cell.column.clone()))
            .collect();
        assert_eq!(cells.len(), 8, "{cells:?}");
        assert!(cells.contains(&("13:00".into(), "Energy per hour".into())));
        assert!(cells.contains(&("17:00".into(), "Expected energy".into())));
    }

    /// A model with a profile takes what its remote control offers, not the specification's
    /// whole range; any other model takes the specification's.
    #[test]
    fn a_profiled_model_takes_what_its_remote_offers() {
        let mut tank = object(
            classes::WATER_HEATER,
            &[0x80, 0xB0, 0xB6, 0xD1, 0xD3, 0xEE],
            &[0xB0, 0xB6, 0xD1, 0xD3, 0xEE],
        );
        tank.manufacturer = Some(0x06);
        tank.product = Some("SK376U".into());
        let described = describe(&setup(vec![tank.clone()])).expect("valid");
        let range = |suffix: &str| match described
            .entities
            .iter()
            .find(|entity| entity.unique_id.as_str().ends_with(suffix))
            .map(|entity| &entity.capabilities)
        {
            Some(Capabilities::Number(number)) => (number.min, number.max, number.step),
            other => panic!("{suffix}: {other:?}"),
        };
        // Supplied water takes only some temperatures in its range, so it is a list of them.
        let supplied = described
            .entities
            .iter()
            .find(|entity| {
                entity
                    .unique_id
                    .as_str()
                    .ends_with("-supplied_water_temperature_choice")
            })
            .map(|entity| entity.capabilities.clone());
        let Some(Capabilities::Select(SelectCapabilities { options })) = supplied else {
            panic!("{supplied:?}");
        };
        assert_eq!(options.len(), 16);
        assert_eq!(options.first().map(String::as_str), Some("35 °C"));
        assert_eq!(options[13..], ["48 °C", "50 °C", "60 °C"]);
        assert_eq!(range("-bath_temperature"), (35.0, 48.0, 1.0));
        assert_eq!(range("-bath_volume"), (100.0, 400.0, 20.0));
        let modes = described
            .entities
            .iter()
            .find(|entity| entity.unique_id.as_str().ends_with("-tank_mode"))
            .map(|entity| entity.capabilities.clone());
        assert_eq!(
            modes,
            Some(Capabilities::Select(SelectCapabilities {
                options: vec!["standard".into(), "extra".into()]
            }))
        );

        let set_on = |tank: &Object, code: u8, value: f64| {
            command(
                tank,
                Some(code),
                &Service::NumberSetValue(irori_types::NumberSetValue { value }),
            )
        };
        let set = |code: u8, value: f64| set_on(&tank, code, value);
        let pick = |option: &str| {
            command(
                &tank,
                Some(0xD1),
                &Service::SelectSelectOption(irori_types::SelectOption {
                    option: option.into(),
                }),
            )
        };
        assert_eq!(pick("50 °C").expect("taken")[0].edt, vec![50]);
        assert_eq!(
            pick("49 °C"),
            Err("Supplied water temperature has no option 49 °C.".into())
        );
        assert_eq!(
            set(0xD3, 34.0),
            Err("Bath water temperature takes from 35 to 48 °C.".into())
        );
        assert_eq!(set(0xEE, 160.0).expect("taken")[0].edt, vec![0x00, 0xA0]);
        assert_eq!(
            set(0xEE, 150.0),
            Err("Bath water volume takes from 100 to 400 L in steps of 20.".into())
        );

        // A reading outside what it takes is still shown as it is, unless it is a list,
        // which shows its own values and nothing else.
        let values: BTreeMap<u8, Vec<u8>> = [(0xD3, vec![30]), (0xD1, vec![42])].into();
        let read = states(NODE, &tank, &values).expect("states");
        let state = |suffix: &str| {
            read.iter()
                .find(|(id, _)| id.as_str().ends_with(suffix))
                .and_then(|(_, state)| state.clone())
        };
        assert_eq!(
            state("-bath_temperature"),
            Some(State::Number(NumberState { value: 30.0 }))
        );
        assert_eq!(
            state("-supplied_water_temperature_choice"),
            Some(State::Select(SelectState {
                option: "42 °C".into()
            }))
        );
        let values: BTreeMap<u8, Vec<u8>> = [(0xD1, vec![49])].into();
        let read = states(NODE, &tank, &values).expect("states");
        assert!(
            read.iter().any(|(id, state)| id
                .as_str()
                .ends_with("-supplied_water_temperature_choice")
                && state.is_none()),
            "{read:?}"
        );

        let mut other = tank.clone();
        other.manufacturer = Some(0x0B);
        assert_eq!(set_on(&other, 0xD3, 20.0).expect("taken")[0].edt, vec![20]);
        // Another model by the same maker has no profile.
        let mut sibling = tank.clone();
        sibling.product = Some("OTHER1".into());
        assert_eq!(
            set_on(&sibling, 0xD3, 20.0).expect("taken")[0].edt,
            vec![20]
        );
    }

    #[test]
    fn a_heater_setting_is_a_control_only_when_it_can_be_set() {
        let tank = object(
            classes::WATER_HEATER,
            &[0x80, 0xB0, 0x88, 0xB6, 0xC0, 0xD1, 0xE5, 0xEA, 0xEE],
            &[0xB0, 0xB6, 0xC0, 0xD1, 0xEE],
        );
        let described = describe(&setup(vec![tank.clone()])).expect("valid");
        let kind = |suffix: &str| {
            described
                .entities
                .iter()
                .find(|entity| entity.unique_id.as_str().ends_with(suffix))
                .map(|entity| entity.capabilities.kind())
                .unwrap_or_else(|| panic!("{suffix} described"))
        };
        use irori_types::EntityKind;
        assert_eq!(kind("-tank_mode"), EntityKind::Select);
        assert_eq!(kind("-daytime_reheating"), EntityKind::Switch);
        assert_eq!(kind("-supplied_water_temperature"), EntityKind::Number);
        assert_eq!(kind("-bath_hot_water_addition"), EntityKind::BinarySensor);
        assert_eq!(kind("-bath_status"), EntityKind::Sensor);
        assert_eq!(kind("-bath_volume"), EntityKind::Number);
        assert!(wanted(&tank).contains(&0xEE));

        let values: BTreeMap<u8, Vec<u8>> = [
            (0x88, vec![0x42]),
            (0xB6, vec![0x41]),
            (0xC0, vec![0x41]),
            (0xD1, vec![41]),
            (0xE5, vec![0x42]),
            (0xEA, vec![0x42]),
            (0xEE, vec![0x00, 0xA0]),
        ]
        .into();
        let states = states(NODE, &tank, &values).expect("states");
        let state = |suffix: &str| {
            states
                .iter()
                .find(|(id, _)| id.as_str().ends_with(suffix))
                .and_then(|(_, state)| state.clone())
                .unwrap_or_else(|| panic!("{suffix} read"))
        };
        assert_eq!(
            state("-tank_mode"),
            State::Select(SelectState {
                option: "standard".into()
            })
        );
        assert_eq!(
            state("-daytime_reheating"),
            State::Switch(SwitchState { on: true })
        );
        assert_eq!(
            state("-supplied_water_temperature"),
            State::Number(NumberState { value: 41.0 })
        );
        assert_eq!(
            state("-bath_status"),
            State::Sensor(SensorState {
                value: SensorValue::Text("no_operation".into())
            })
        );
        assert_eq!(
            state("-bath_volume"),
            State::Number(NumberState { value: 160.0 })
        );

        let set = |code: u8, service: Service| command(&tank, Some(code), &service);
        assert_eq!(
            set(
                0xEE,
                Service::NumberSetValue(irori_types::NumberSetValue { value: 180.0 })
            ),
            Ok(vec![Property {
                epc: 0xEE,
                edt: vec![0x00, 0xB4]
            }])
        );
        assert_eq!(
            set(
                0xB6,
                Service::SelectSelectOption(irori_types::SelectOption {
                    option: "saving".into()
                })
            ),
            Ok(vec![Property {
                epc: 0xB6,
                edt: vec![0x42]
            }])
        );
        assert_eq!(
            set(0xC0, Service::SwitchTurnOff),
            Ok(vec![Property {
                epc: 0xC0,
                edt: vec![0x42]
            }])
        );
        assert!(
            set(
                0xD1,
                Service::NumberSetValue(irori_types::NumberSetValue { value: 101.0 })
            )
            .is_err()
        );
        // Readable, not settable: never sent.
        assert!(set(0xE5, Service::SwitchTurnOn).is_err());
        assert_eq!(
            controls(NODE, &tank)
                .expect("controls")
                .into_iter()
                .map(|(_, code)| code)
                .collect::<Vec<_>>(),
            [0xB6, 0xC0, 0xD1, 0xEE]
        );
    }

    #[test]
    fn a_board_reads_its_totals_in_its_unit() {
        let mut board = object(
            classes::DISTRIBUTION_BOARD,
            &[0x80, 0xB1, 0xB3, 0xB7, 0xC0, 0xC1, 0xC2, 0xC6, 0xC7, 0xC8],
            &[0xB2, 0xB6],
        );
        board.context.energy_exponent = Some(-3);
        let described = describe(&setup(vec![board.clone()])).expect("valid");
        assert_eq!(described.entities.len(), 7);
        // Channel lists and their range settings are never asked or set.
        assert!(
            !wanted(&board)
                .iter()
                .any(|code| (0xB0..=0xBF).contains(code))
        );
        let values: BTreeMap<u8, Vec<u8>> = [(0xC0, 13_723_949u32.to_be_bytes().to_vec())].into();
        let states = states(NODE, &board, &values).expect("valid");
        let bought = UniqueId::try_from(format!("{NODE}-028701-energy_from_grid")).expect("id");
        assert_eq!(
            states[&bought],
            Some(State::Sensor(SensorState {
                value: SensorValue::Number(13723.949)
            }))
        );
    }

    #[test]
    fn announced_values_are_still_read() {
        let mut solar = object(classes::SOLAR, &[0xE0, 0xE1], &[]);
        solar.inf_map = [0xE0].into();
        assert_eq!(announced(&solar), BTreeSet::from([0xE0]));
        assert_eq!(wanted(&solar), [0xE0, 0xE1]);
    }
}
