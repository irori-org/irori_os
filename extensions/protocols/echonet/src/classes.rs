//! What is read from each kind of object, and how its bytes become numbers.
//!
//! Written from the ECHONET Lite device object specifications (Appendix, release Q and later):
//! the electric water heater (`0x026B`), household solar power generation (`0x0279`) and power
//! distribution board metering (`0x0287`), and the power and energy any object may carry
//! (`0x84`, `0x85`). A property is only ever asked for when the object lists it in its Get map.
//!
//! A value outside its property's range is unknown, never a number: the specification reserves
//! the top codes of each size for "no data", overflow and underflow.

use irori_types::{BinarySensorClass, EntityCategory, SensorClass, StateClass};

use crate::frame::epc;

/// A value read from a property.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value {
    Number(f64),
    On(bool),
}

/// What some values need from another property of the same object, read once.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Context {
    /// A distribution board's unit for its energy totals (`0xC2`), as a power of ten of kWh.
    pub energy_exponent: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Sensor {
        class: Option<SensorClass>,
        unit: &'static str,
        state_class: StateClass,
        category: Option<EntityCategory>,
    },
    Binary {
        class: Option<BinarySensorClass>,
    },
}

/// One reading of an object: a property, or one part of it.
#[derive(Debug, Clone, Copy)]
pub struct Reading {
    pub epc: u8,
    /// The end of the entity's unique id.
    pub suffix: &'static str,
    pub name: &'static str,
    pub kind: Kind,
    pub decode: fn(&[u8], &Context) -> Option<Value>,
}

/// A kind of object this extension describes.
#[derive(Debug)]
pub struct Class {
    pub code: u16,
    /// The device's name, before its model.
    pub name: &'static str,
    pub readings: &'static [Reading],
    /// Settings and states with a fixed set of values: a control when the object lists the
    /// property in its Set map, a read-only entity when it doesn't.
    pub settings: &'static [Setting],
    /// Read once when the object is set up, for its [`Context`].
    pub setup: &'static [u8],
}

pub const WATER_HEATER: u16 = 0x026B;
pub const SOLAR: u16 = 0x0279;
pub const DISTRIBUTION_BOARD: u16 = 0x0287;

/// A water heater's properties its own entity is made of.
pub mod heater {
    /// Automatic water heating setting: `0x41` auto, `0x42` manual heating, `0x43` manual no
    /// heating.
    pub const HEATING: u8 = 0xB0;
    /// Water heating temperature setting, °C, `0xFD` undefined.
    pub const TARGET: u8 = 0xB3;
    /// Measured temperature of the water in the tank, °C.
    pub const WATER: u8 = 0xC1;
}

/// How a setting's bytes read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Control {
    /// One byte, one code for on and one for off: a switch.
    Toggle { on: u8, off: u8 },
    /// One byte from a fixed list, each code by the name Home Assistant's ECHONET Lite
    /// integration gives it, so a flow brought over keeps working.
    Choice(&'static [(u8, &'static str)]),
    /// An unsigned whole number of `bytes` (1 or 2), big-endian. A reading counts from `min` to
    /// `max`, the specification's range; a command must be within `limits`, which a model's
    /// profile can narrow.
    Number {
        min: f64,
        max: f64,
        limits: Limits,
        bytes: usize,
        unit: Option<&'static str>,
        class: Option<SensorClass>,
    },
}

/// One property shown as a setting, or as a state when it can't be set.
#[derive(Debug, Clone, Copy)]
pub struct Setting {
    pub epc: u8,
    /// The end of the entity's unique id.
    pub suffix: &'static str,
    pub name: &'static str,
    /// What it is or does, shown beside its name.
    pub about: &'static str,
    pub control: Control,
    pub category: Option<EntityCategory>,
    /// For a toggle shown read-only.
    pub binary_class: Option<BinarySensorClass>,
}

impl Setting {
    /// The value in `edt`, or `None` when it isn't one this setting has.
    pub fn read(&self, edt: &[u8]) -> Option<SettingValue> {
        match self.control {
            Control::Toggle { on, off } => match edt {
                [code] if *code == on => Some(SettingValue::On(true)),
                [code] if *code == off => Some(SettingValue::On(false)),
                _ => None,
            },
            Control::Choice(choices) => match edt {
                [code] => choices
                    .iter()
                    .find(|(known, _)| known == code)
                    .map(|(_, name)| SettingValue::Choice(name)),
                _ => None,
            },
            Control::Number {
                min, max, bytes, ..
            } => {
                if edt.len() != bytes {
                    return None;
                }
                let raw = edt
                    .iter()
                    .fold(0u32, |sum, byte| (sum << 8) | u32::from(*byte));
                let value = f64::from(raw);
                (min..=max)
                    .contains(&value)
                    .then_some(SettingValue::Number(value))
            }
        }
    }
}

/// What a number setting takes when set.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    /// When not empty, the only values it takes between `min` and `max`.
    pub only: &'static [u16],
}

impl Limits {
    pub fn takes(&self, value: f64) -> bool {
        (self.min..=self.max).contains(&value)
            && ((value - self.min) % self.step).abs() < f64::EPSILON
            && (self.only.is_empty() || self.only.iter().any(|only| f64::from(*only) == value))
    }
}

impl Limits {
    /// Every whole number from `min` to `max`.
    pub const fn range(min: f64, max: f64) -> Self {
        Self {
            min,
            max,
            step: 1.0,
            only: &[],
        }
    }
}

/// What a reading is, shown beside its name, where its name alone doesn't say.
pub fn reading_about(class: u16, epc: u8) -> Option<&'static str> {
    Some(match (class, epc) {
        (WATER_HEATER, 0xE1) => {
            "Estimated hot water left, counted as water mixed with cold water to a usable \
             temperature at the tap, so it can be more than the tank capacity."
        }
        (WATER_HEATER, 0xE2) => "How much water the tank holds.",
        (WATER_HEATER, 0xCB) => {
            "The energy the heater expects to use if a daytime heating shift starts at this \
             time. Reported while energy shift participation is on."
        }
        (WATER_HEATER, 0xCC) => {
            "The energy per hour the heater expects to use during a daytime heating shift that \
             starts at this time. Reported while energy shift participation is on."
        }
        (WATER_HEATER, 0xB2) => "Whether the heat pump is heating the tank now.",
        (WATER_HEATER, 0xC3) => "Whether hot water is flowing to a tap, shower or the bath now.",
        _ => return None,
    })
}

/// Where a reading sits in a table of its device's entities: a water heater's daytime heating
/// shift forecasts, by start time and what each value is.
pub fn reading_cell(class: u16, reading: &Reading) -> Option<irori_types::TableCell> {
    let column = match (class, reading.epc) {
        (WATER_HEATER, 0xCB) => "Expected energy",
        (WATER_HEATER, 0xCC) => "Energy per hour",
        _ => return None,
    };
    // The start time is the end of its name: "… shift at 10:00".
    let row = reading.name.rsplit(' ').next()?;
    Some(irori_types::TableCell {
        title: "Daytime heating shift forecast".to_owned(),
        row: row.to_owned(),
        column: column.to_owned(),
    })
}

/// What one model takes differently from the specification.
#[derive(Debug, Clone, Copy)]
pub enum Override {
    /// A number's values.
    Limits(Limits),
    /// A choice's options: those the model offers, by the same names.
    Choices(&'static [(u8, &'static str)]),
}

/// One model's settings where they differ from the specification's.
#[derive(Debug, Clone, Copy)]
pub struct Profile {
    pub maker: u32,
    pub class: u16,
    /// Product codes (`0x8C`) as the device reports them.
    pub products: &'static [&'static str],
    pub overrides: &'static [(u8, Override)],
}

const MITSUBISHI: u32 = 0x00_0006;

/// Models whose settings take less than the specification allows.
pub const PROFILES: &[Profile] = &[
    // The Mitsubishi SK376U EcoCute, from Mitsubishi's owner's manual for it (`t965z319`): what
    // its remote controls offer.
    Profile {
        maker: MITSUBISHI,
        class: WATER_HEATER,
        products: &["SK376U"],
        overrides: &[
            // Its heating amount: おまかせ (automatic) or 多め (more).
            (
                0xB6,
                Override::Choices(&[(0x41, "standard"), (0x43, "extra")]),
            ),
            // 35 to 48 °C, 50 °C and 60 °C. Its remote also offers cold water only, whose code
            // isn't known.
            (
                0xD1,
                Override::Limits(Limits {
                    min: 35.0,
                    max: 60.0,
                    step: 1.0,
                    only: &[
                        35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 50, 60,
                    ],
                }),
            ),
            (0xD3, Override::Limits(Limits::range(35.0, 48.0))),
            (
                0xEE,
                Override::Limits(Limits {
                    min: 100.0,
                    max: 400.0,
                    step: 20.0,
                    only: &[],
                }),
            ),
        ],
    },
];

/// A class's settings for one model: the specification's, with what its profile changes.
pub fn settings(class: u16, maker: Option<u32>, product: Option<&str>) -> Vec<Setting> {
    let profile = PROFILES.iter().find(|profile| {
        Some(profile.maker) == maker
            && profile.class == class
            && product.is_some_and(|product| profile.products.contains(&product))
    });
    let base = self::class(class)
        .map(|class| class.settings)
        .unwrap_or_default();
    base.iter()
        .map(|setting| {
            let mut setting = *setting;
            let change = profile.and_then(|profile| {
                profile
                    .overrides
                    .iter()
                    .find(|(epc, _)| *epc == setting.epc)
                    .map(|(_, change)| *change)
            });
            match (&mut setting.control, change) {
                (Control::Number { limits, .. }, Some(Override::Limits(model))) => *limits = model,
                (Control::Choice(choices), Some(Override::Choices(model))) => *choices = model,
                _ => {}
            }
            setting
        })
        .collect()
}

/// A setting's value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SettingValue {
    On(bool),
    Choice(&'static str),
    Number(f64),
}

const ON_OFF: Control = Control::Toggle {
    on: 0x41,
    off: 0x42,
};

const fn celsius_setting() -> Control {
    Control::Number {
        min: 0.0,
        max: 100.0,
        limits: Limits::range(0.0, 100.0),
        bytes: 1,
        unit: Some("°C"),
        class: Some(SensorClass::Temperature),
    }
}

/// An electric water heater's settings and states besides its heating mode, as Home
/// Assistant's ECHONET Lite integration reads them (the MRA's `0x026B`). Not its fault status
/// (`0x88`), which is never asked (`node.rs`).
const HEATER_SETTINGS: &[Setting] = &[
    Setting {
        epc: 0xB6,
        suffix: "tank_mode",
        name: "Tank operation mode",
        about: "How much hot water the heater makes. standard: what recent use needs. extra: more, for days with high use. saving: less.",
        control: Control::Choice(&[(0x41, "standard"), (0x42, "saving"), (0x43, "extra")]),
        category: Some(EntityCategory::Config),
        binary_class: None,
    },
    Setting {
        epc: 0xC0,
        suffix: "daytime_reheating",
        name: "Daytime reheating",
        about: "Lets the heater heat water during the day when the tank runs low.",
        control: ON_OFF,
        category: Some(EntityCategory::Config),
        binary_class: None,
    },
    Setting {
        epc: 0xC7,
        suffix: "energy_shift",
        name: "Energy shift participation",
        about: "Lets a home energy management system move some of the night heating to the daytime, for example to use solar power.",
        control: Control::Toggle {
            on: 0x01,
            off: 0x00,
        },
        category: Some(EntityCategory::Config),
        binary_class: None,
    },
    Setting {
        epc: 0xC9,
        suffix: "energy_shifts",
        name: "Energy shifts per day",
        about: "How many daytime heating shifts the heater accepts per day.",
        control: Control::Number {
            min: 1.0,
            max: 2.0,
            limits: Limits::range(1.0, 2.0),
            bytes: 1,
            unit: None,
            class: None,
        },
        category: Some(EntityCategory::Diagnostic),
        binary_class: None,
    },
    Setting {
        epc: 0xCA,
        suffix: "shift_time_1",
        name: "Daytime heating shift time 1",
        about: "When the first daytime heating shift starts. Used only when energy shift participation is on.",
        control: Control::Choice(&[
            (0x00, "No shift"),
            (0x09, "9:00"),
            (0x0A, "10:00"),
            (0x0B, "11:00"),
            (0x0C, "12:00"),
            (0x0D, "13:00"),
            (0x0E, "14:00"),
            (0x0F, "15:00"),
            (0x10, "16:00"),
            (0x11, "17:00"),
        ]),
        category: Some(EntityCategory::Config),
        binary_class: None,
    },
    Setting {
        epc: 0xD1,
        suffix: "supplied_water_temperature",
        name: "Supplied water temperature",
        about: "Temperature of the hot water sent to taps and showers.",
        control: celsius_setting(),
        category: None,
        binary_class: None,
    },
    Setting {
        epc: 0xD3,
        suffix: "bath_temperature",
        name: "Bath water temperature",
        about: "Temperature the bath is filled to and kept at.",
        control: celsius_setting(),
        category: None,
        binary_class: None,
    },
    Setting {
        epc: 0xE3,
        suffix: "automatic_bath",
        name: "Automatic bath",
        about: "Fills the bath to the set volume and temperature, then keeps it warm.",
        control: ON_OFF,
        category: None,
        binary_class: None,
    },
    Setting {
        epc: 0xE5,
        suffix: "bath_hot_water_addition",
        name: "Bath hot water addition",
        about: "Adds hot water to the bath.",
        control: ON_OFF,
        category: None,
        binary_class: None,
    },
    Setting {
        epc: 0xE6,
        suffix: "bath_lukewarm_water",
        name: "Bath lukewarm water",
        about: "Lowers the bath temperature by adding cold water.",
        control: ON_OFF,
        category: None,
        binary_class: None,
    },
    Setting {
        epc: 0xEA,
        suffix: "bath_status",
        name: "Bath",
        about: "What the bath is doing: filling with hot water, keeping it warm, or nothing.",
        control: Control::Choice(&[
            (0x41, "running_hot_water"),
            (0x42, "no_operation"),
            (0x43, "keeping_temperature"),
        ]),
        category: None,
        binary_class: None,
    },
    Setting {
        epc: 0xEE,
        suffix: "bath_volume",
        name: "Bath water volume",
        about: "How much water the bath is filled with.",
        control: Control::Number {
            min: 0.0,
            max: 65533.0,
            limits: Limits::range(0.0, 65533.0),
            bytes: 2,
            unit: Some("L"),
            class: Some(SensorClass::Volume),
        },
        category: None,
        binary_class: None,
    },
];

/// The distribution board's unit for its energy totals.
pub const BOARD_ENERGY_UNIT: u8 = 0xC2;

/// The energy a daytime heating shift is expected to take, in Wh: a forecast, not a total.
const SHIFT_ENERGY: Kind = sensor(
    SensorClass::Energy,
    "Wh",
    StateClass::Measurement,
    Some(EntityCategory::Diagnostic),
);

const fn sensor(
    class: SensorClass,
    unit: &'static str,
    state_class: StateClass,
    category: Option<EntityCategory>,
) -> Kind {
    Kind::Sensor {
        class: Some(class),
        unit,
        state_class,
        category,
    }
}

const POWER: Kind = sensor(SensorClass::Power, "W", StateClass::Measurement, None);
const ENERGY: Kind = sensor(
    SensorClass::Energy,
    "kWh",
    StateClass::TotalIncreasing,
    None,
);

/// What any object may carry: its own power draw and energy use.
pub const COMMON: &[Reading] = &[
    Reading {
        epc: epc::POWER,
        suffix: "power",
        name: "Power",
        kind: POWER,
        decode: watts_u16,
    },
    Reading {
        epc: epc::ENERGY,
        suffix: "energy",
        name: "Energy",
        kind: ENERGY,
        decode: kwh_milli,
    },
];

pub static CLASSES: &[Class] = &[
    Class {
        code: WATER_HEATER,
        name: "Electric water heater",
        readings: &[
            Reading {
                epc: heater::WATER,
                suffix: "water_temperature",
                name: "Water temperature",
                kind: sensor(
                    SensorClass::Temperature,
                    "°C",
                    StateClass::Measurement,
                    None,
                ),
                decode: celsius_u8,
            },
            Reading {
                epc: 0xE1,
                suffix: "hot_water_remaining",
                name: "Hot water remaining",
                kind: sensor(
                    SensorClass::VolumeStorage,
                    "L",
                    StateClass::Measurement,
                    None,
                ),
                decode: litres_u16,
            },
            Reading {
                epc: 0xE2,
                suffix: "tank_capacity",
                name: "Tank capacity",
                kind: sensor(
                    SensorClass::VolumeStorage,
                    "L",
                    StateClass::Measurement,
                    Some(EntityCategory::Diagnostic),
                ),
                decode: litres_u16,
            },
            Reading {
                epc: 0xB2,
                suffix: "heating",
                name: "Heating",
                kind: Kind::Binary {
                    class: Some(BinarySensorClass::Heat),
                },
                decode: yes_no,
            },
            Reading {
                epc: 0xC3,
                suffix: "supplying_hot_water",
                name: "Supplying hot water",
                kind: Kind::Binary {
                    class: Some(BinarySensorClass::Running),
                },
                decode: yes_no,
            },
            Reading {
                epc: 0xCB,
                suffix: "shift_expected_energy_10",
                name: "Expected energy, shift at 10:00",
                kind: SHIFT_ENERGY,
                decode: wh_u32_slot::<0>,
            },
            Reading {
                epc: 0xCC,
                suffix: "shift_energy_per_hour_10",
                name: "Energy per hour, shift at 10:00",
                kind: SHIFT_ENERGY,
                decode: wh_u16_slot::<0>,
            },
            Reading {
                epc: 0xCB,
                suffix: "shift_expected_energy_13",
                name: "Expected energy, shift at 13:00",
                kind: SHIFT_ENERGY,
                decode: wh_u32_slot::<1>,
            },
            Reading {
                epc: 0xCC,
                suffix: "shift_energy_per_hour_13",
                name: "Energy per hour, shift at 13:00",
                kind: SHIFT_ENERGY,
                decode: wh_u16_slot::<1>,
            },
            Reading {
                epc: 0xCB,
                suffix: "shift_expected_energy_15",
                name: "Expected energy, shift at 15:00",
                kind: SHIFT_ENERGY,
                decode: wh_u32_slot::<2>,
            },
            Reading {
                epc: 0xCC,
                suffix: "shift_energy_per_hour_15",
                name: "Energy per hour, shift at 15:00",
                kind: SHIFT_ENERGY,
                decode: wh_u16_slot::<2>,
            },
            Reading {
                epc: 0xCB,
                suffix: "shift_expected_energy_17",
                name: "Expected energy, shift at 17:00",
                kind: SHIFT_ENERGY,
                decode: wh_u32_slot::<3>,
            },
            Reading {
                epc: 0xCC,
                suffix: "shift_energy_per_hour_17",
                name: "Energy per hour, shift at 17:00",
                kind: SHIFT_ENERGY,
                decode: wh_u16_slot::<3>,
            },
        ],
        settings: HEATER_SETTINGS,
        setup: &[],
    },
    Class {
        code: SOLAR,
        name: "Solar power",
        readings: &[
            Reading {
                epc: 0xE0,
                suffix: "generating",
                name: "Generating",
                kind: POWER,
                decode: watts_u16,
            },
            Reading {
                epc: 0xE1,
                suffix: "energy_generated",
                name: "Energy generated",
                kind: ENERGY,
                decode: kwh_milli,
            },
            Reading {
                epc: 0xE3,
                suffix: "energy_sold",
                name: "Energy sold",
                kind: ENERGY,
                decode: kwh_milli,
            },
        ],
        settings: &[],
        setup: &[],
    },
    Class {
        code: DISTRIBUTION_BOARD,
        name: "Distribution board",
        readings: &[
            // "Normal direction" is energy coming in from the grid, "reverse" going out to it.
            Reading {
                epc: 0xC0,
                suffix: "energy_from_grid",
                name: "Energy from the grid",
                kind: ENERGY,
                decode: board_kwh,
            },
            Reading {
                epc: 0xC1,
                suffix: "energy_to_grid",
                name: "Energy to the grid",
                kind: ENERGY,
                decode: board_kwh,
            },
            // Positive while the home draws from the grid, negative while it sends power out.
            Reading {
                epc: 0xC6,
                suffix: "grid_power",
                name: "Grid power",
                kind: POWER,
                decode: watts_i32,
            },
            Reading {
                epc: 0xC7,
                suffix: "current_r",
                name: "Current, R phase",
                kind: sensor(SensorClass::Current, "A", StateClass::Measurement, None),
                decode: |edt, _| deci_i16(edt.get(0..2)?),
            },
            Reading {
                epc: 0xC7,
                suffix: "current_t",
                name: "Current, T phase",
                kind: sensor(SensorClass::Current, "A", StateClass::Measurement, None),
                decode: |edt, _| deci_i16(edt.get(2..4)?),
            },
            Reading {
                epc: 0xC8,
                suffix: "voltage_r_n",
                name: "Voltage, R to N",
                kind: sensor(SensorClass::Voltage, "V", StateClass::Measurement, None),
                decode: |edt, _| deci_u16(edt.get(0..2)?),
            },
            Reading {
                epc: 0xC8,
                suffix: "voltage_n_t",
                name: "Voltage, N to T",
                kind: sensor(SensorClass::Voltage, "V", StateClass::Measurement, None),
                decode: |edt, _| deci_u16(edt.get(2..4)?),
            },
        ],
        settings: &[],
        setup: &[BOARD_ENERGY_UNIT],
    },
];

pub fn class(code: u16) -> Option<&'static Class> {
    CLASSES.iter().find(|class| class.code == code)
}

/// The name of an object this extension has no table for, when it still meters itself.
pub fn other_name(code: u16) -> String {
    format!("ECHONET Lite device {code:04X}")
}

/// Objects never described, though they may meter: what the node is, and controllers.
pub fn is_skipped(code: u16) -> bool {
    matches!(code, 0x0EF0 | 0x05FF)
}

fn exactly<const N: usize>(edt: &[u8]) -> Option<[u8; N]> {
    edt.try_into().ok()
}

fn celsius_u8(edt: &[u8], _: &Context) -> Option<Value> {
    let [value] = exactly::<1>(edt)?;
    (value <= 100).then_some(Value::Number(f64::from(value)))
}

/// A water heater's target, which is also read for its entity.
pub fn target_celsius(edt: &[u8]) -> Option<f64> {
    match celsius_u8(edt, &Context::default())? {
        Value::Number(value) => Some(value),
        Value::On(_) => None,
    }
}

/// The `I`th of four values of four bytes each, in Wh (`0xCB`: one per shift start time).
fn wh_u32_slot<const I: usize>(edt: &[u8], _: &Context) -> Option<Value> {
    let all = exactly::<16>(edt)?;
    let value = u32::from_be_bytes(all[I * 4..I * 4 + 4].try_into().ok()?);
    (value <= 0xFFFF_FFFD).then(|| Value::Number(f64::from(value)))
}

/// The `I`th of four values of two bytes each, in Wh (`0xCC`: one per shift start time).
fn wh_u16_slot<const I: usize>(edt: &[u8], _: &Context) -> Option<Value> {
    let all = exactly::<8>(edt)?;
    let value = u16::from_be_bytes(all[I * 2..I * 2 + 2].try_into().ok()?);
    (value <= 65533).then_some(Value::Number(f64::from(value)))
}

fn u16_up_to_65533(edt: &[u8]) -> Option<f64> {
    let value = u16::from_be_bytes(exactly::<2>(edt)?);
    (value <= 65533).then_some(f64::from(value))
}

fn watts_u16(edt: &[u8], _: &Context) -> Option<Value> {
    u16_up_to_65533(edt).map(Value::Number)
}

fn litres_u16(edt: &[u8], _: &Context) -> Option<Value> {
    u16_up_to_65533(edt).map(Value::Number)
}

/// Thousandths of a kWh in four bytes, 0 to 999,999.999 kWh.
fn kwh_milli(edt: &[u8], _: &Context) -> Option<Value> {
    let value = u32::from_be_bytes(exactly::<4>(edt)?);
    (value <= 999_999_999).then(|| Value::Number(f64::from(value) / 1000.0))
}

/// A board's energy total, in the unit its `0xC2` says (1 kWh when it says none). 0 to
/// 99,999,999 of that unit; `FFFFFFFE` is no data.
fn board_kwh(edt: &[u8], context: &Context) -> Option<Value> {
    let value = u32::from_be_bytes(exactly::<4>(edt)?);
    if value > 99_999_999 {
        return None;
    }
    let exponent = context.energy_exponent.unwrap_or(0);
    let value = f64::from(value);
    // Divided rather than multiplied by a fraction, so 13723949 × 0.001 reads 13723.949.
    Some(Value::Number(if exponent < 0 {
        value / 10f64.powi(-exponent)
    } else {
        value * 10f64.powi(exponent)
    }))
}

/// `0xC2`: the board's energy unit, as a power of ten of kWh.
pub fn energy_exponent(edt: &[u8]) -> Option<i32> {
    match exactly::<1>(edt)? {
        [0x00] => Some(0),
        [0x01] => Some(-1),
        [0x02] => Some(-2),
        [0x03] => Some(-3),
        [0x04] => Some(-4),
        [0x0A] => Some(1),
        [0x0B] => Some(2),
        [0x0C] => Some(3),
        [0x0D] => Some(4),
        _ => None,
    }
}

/// Signed watts in four bytes. `7FFFFFFE` is no data; `7FFFFFFF` and `80000000` are overflow and
/// underflow.
fn watts_i32(edt: &[u8], _: &Context) -> Option<Value> {
    let value = i32::from_be_bytes(exactly::<4>(edt)?);
    (-2_147_483_647..=2_147_483_645)
        .contains(&value)
        .then(|| Value::Number(f64::from(value)))
}

/// Tenths, signed, in two bytes. `7FFE` is no data.
fn deci_i16(edt: &[u8]) -> Option<Value> {
    let value = i16::from_be_bytes(exactly::<2>(edt)?);
    (-32767..=32765)
        .contains(&value)
        .then(|| Value::Number(f64::from(value) / 10.0))
}

/// Tenths, unsigned, in two bytes.
fn deci_u16(edt: &[u8]) -> Option<Value> {
    u16_up_to_65533(edt).map(|value| Value::Number(value / 10.0))
}

/// `0x41` yes, `0x42` no.
fn yes_no(edt: &[u8], _: &Context) -> Option<Value> {
    match exactly::<1>(edt)? {
        [0x41] => Some(Value::On(true)),
        [0x42] => Some(Value::On(false)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shift_forecast_is_read_one_start_time_at_a_time() {
        let context = Context::default();
        let mut expected = Vec::new();
        for wh in [1200u32, 900, 0, 450] {
            expected.extend(wh.to_be_bytes());
        }
        assert_eq!(
            wh_u32_slot::<0>(&expected, &context),
            Some(Value::Number(1200.0))
        );
        assert_eq!(
            wh_u32_slot::<3>(&expected, &context),
            Some(Value::Number(450.0))
        );
        let per_hour: Vec<u8> = [600u16, 300, 0, 0xFFFE]
            .iter()
            .flat_map(|wh| wh.to_be_bytes())
            .collect();
        assert_eq!(
            wh_u16_slot::<1>(&per_hour, &context),
            Some(Value::Number(300.0))
        );
        assert_eq!(wh_u16_slot::<3>(&per_hour, &context), None, "no data");
        assert_eq!(
            wh_u16_slot::<0>(&per_hour[..6], &context),
            None,
            "too short"
        );
    }

    fn read(class: u16, suffix: &str, edt: &[u8], context: &Context) -> Option<Value> {
        let reading = super::class(class)
            .map(|class| class.readings)
            .unwrap_or(COMMON)
            .iter()
            .chain(COMMON)
            .find(|reading| reading.suffix == suffix)
            .expect("a reading");
        (reading.decode)(edt, context)
    }

    const NONE: Context = Context {
        energy_exponent: None,
    };

    #[test]
    fn solar_power_and_energy() {
        assert_eq!(
            read(SOLAR, "generating", &[0x0B, 0xB8], &NONE),
            Some(Value::Number(3000.0))
        );
        assert_eq!(read(SOLAR, "generating", &[0xFF, 0xFE], &NONE), None);
        // 5,298.548 kWh in thousandths.
        assert_eq!(
            read(
                SOLAR,
                "energy_generated",
                &5_298_548u32.to_be_bytes(),
                &NONE
            ),
            Some(Value::Number(5298.548))
        );
        assert_eq!(
            read(SOLAR, "energy_sold", &[0xFF, 0xFF, 0xFF, 0xFE], &NONE),
            None
        );
        assert_eq!(read(SOLAR, "energy_sold", &[0x00, 0x01], &NONE), None);
    }

    #[test]
    fn a_board_counts_energy_in_its_own_unit() {
        let thousandths = Context {
            energy_exponent: energy_exponent(&[0x03]),
        };
        assert_eq!(
            read(
                DISTRIBUTION_BOARD,
                "energy_from_grid",
                &13_723_949u32.to_be_bytes(),
                &thousandths
            ),
            Some(Value::Number(13723.949))
        );
        let tens = Context {
            energy_exponent: energy_exponent(&[0x0A]),
        };
        assert_eq!(
            read(
                DISTRIBUTION_BOARD,
                "energy_to_grid",
                &507u32.to_be_bytes(),
                &tens
            ),
            Some(Value::Number(5070.0))
        );
        assert_eq!(
            read(
                DISTRIBUTION_BOARD,
                "energy_to_grid",
                &[0xFF, 0xFF, 0xFF, 0xFE],
                &tens
            ),
            None,
            "no data"
        );
        assert_eq!(energy_exponent(&[0x05]), None);
    }

    #[test]
    fn a_board_reads_signed_power_and_both_phases() {
        assert_eq!(
            read(
                DISTRIBUTION_BOARD,
                "grid_power",
                &3995i32.to_be_bytes(),
                &NONE
            ),
            Some(Value::Number(3995.0))
        );
        assert_eq!(
            read(
                DISTRIBUTION_BOARD,
                "grid_power",
                &(-1200i32).to_be_bytes(),
                &NONE
            ),
            Some(Value::Number(-1200.0)),
            "sending power out"
        );
        assert_eq!(
            read(
                DISTRIBUTION_BOARD,
                "grid_power",
                &0x7FFF_FFFEi32.to_be_bytes(),
                &NONE
            ),
            None
        );
        // R 21.0 A, T -18.7 A.
        let currents = [0x00, 0xD2, 0xFF, 0x45];
        assert_eq!(
            read(DISTRIBUTION_BOARD, "current_r", &currents, &NONE),
            Some(Value::Number(21.0))
        );
        assert_eq!(
            read(DISTRIBUTION_BOARD, "current_t", &currents, &NONE),
            Some(Value::Number(-18.7))
        );
        assert_eq!(
            read(
                DISTRIBUTION_BOARD,
                "current_t",
                &[0x00, 0xD2, 0x7F, 0xFE],
                &NONE
            ),
            None
        );
        // 100.5 V and 101.8 V.
        let voltages = [0x03, 0xED, 0x03, 0xFA];
        assert_eq!(
            read(DISTRIBUTION_BOARD, "voltage_r_n", &voltages, &NONE),
            Some(Value::Number(100.5))
        );
        assert_eq!(
            read(DISTRIBUTION_BOARD, "voltage_n_t", &voltages, &NONE),
            Some(Value::Number(101.8))
        );
        assert_eq!(
            read(DISTRIBUTION_BOARD, "voltage_n_t", &voltages[..3], &NONE),
            None
        );
    }

    #[test]
    fn a_water_heater_reads_its_tank() {
        assert_eq!(
            read(WATER_HEATER, "water_temperature", &[71], &NONE),
            Some(Value::Number(71.0))
        );
        assert_eq!(
            read(WATER_HEATER, "water_temperature", &[0xFD], &NONE),
            None
        );
        assert_eq!(
            read(WATER_HEATER, "hot_water_remaining", &[0x01, 0x22], &NONE),
            Some(Value::Number(290.0))
        );
        assert_eq!(
            read(WATER_HEATER, "heating", &[0x41], &NONE),
            Some(Value::On(true))
        );
        assert_eq!(
            read(WATER_HEATER, "heating", &[0x42], &NONE),
            Some(Value::On(false))
        );
        assert_eq!(read(WATER_HEATER, "heating", &[0x30], &NONE), None);
        assert_eq!(
            read(WATER_HEATER, "energy", &2_645_088u32.to_be_bytes(), &NONE),
            Some(Value::Number(2645.088))
        );
        assert_eq!(target_celsius(&[80]), Some(80.0));
        assert_eq!(target_celsius(&[0xFD]), None, "undefined");
    }

    #[test]
    fn every_reading_of_a_class_has_its_own_id() {
        for class in CLASSES {
            let mut suffixes: Vec<&str> = class
                .readings
                .iter()
                .chain(COMMON)
                .map(|reading| reading.suffix)
                .collect();
            suffixes.push("water_heater");
            let all = suffixes.len();
            suffixes.sort_unstable();
            suffixes.dedup();
            assert_eq!(suffixes.len(), all, "{}", class.name);
        }
    }

    #[test]
    fn a_shift_time_reads_as_a_time() {
        let shift = settings(WATER_HEATER, None, None)
            .into_iter()
            .find(|setting| setting.epc == 0xCA)
            .expect("shift time");
        assert_eq!(shift.read(&[0x0D]), Some(SettingValue::Choice("13:00")));
        assert_eq!(shift.read(&[0x00]), Some(SettingValue::Choice("No shift")));
    }
}
