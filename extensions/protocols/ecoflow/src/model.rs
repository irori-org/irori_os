//! What a station is and what it says about itself: its model, by its serial number, and its
//! readings, kept from the updates it sends.

use crate::wire::{self, Value};

/// The company id in an EcoFlow's Bluetooth adverts.
pub const COMPANY: u16 = 0xB5B5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    River3,
    River3Ups,
    River3Plus,
    River3PlusWireless,
}

impl Model {
    /// By the start of the serial number.
    pub fn of(serial: &str) -> Option<Self> {
        Some(match serial.get(..4)? {
            "R651" | "R653" => Model::River3,
            "R654" | "R655" => Model::River3Ups,
            "R631" | "R634" => Model::River3Plus,
            "R635" => Model::River3PlusWireless,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Model::River3 => "River 3",
            Model::River3Ups => "River 3 UPS",
            Model::River3Plus => "River 3 Plus",
            Model::River3PlusWireless => "River 3 Plus Wireless",
        }
    }
}

/// The serial number in the manufacturer data of an advert, after the company id.
pub fn serial_of(data: &[u8]) -> Option<&str> {
    std::str::from_utf8(data.get(1..17)?).ok()
}

/// What a station last said. A field is `None` until it says it. Powers are in whole watts, zero
/// or more: a power meter that moves by hundredths of a watt every second would fill the
/// history with nothing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Readings {
    pub battery: Option<f64>,
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub ac_input: Option<f64>,
    pub ac_output: Option<f64>,
    pub solar_input: Option<f64>,
    pub plugged_in: Option<bool>,
    pub ac_on: Option<bool>,
    pub max_charge: Option<u32>,
    pub min_discharge: Option<u32>,
    pub charging_power: Option<u32>,
    /// The most `charging_power` can be set to.
    pub charging_power_limit: Option<u32>,
}

impl Readings {
    /// Takes an update (`DisplayPropertyUpload`). It holds only what changed; the rest stays.
    /// Returns whether anything did.
    pub fn update(&mut self, message: &[u8]) -> bool {
        let before = self.clone();
        for (field, value) in wire::fields(message) {
            match value {
                Value::Float(value) if value.is_finite() => {
                    let watts = Some(f64::from(value).abs().round());
                    match field {
                        3 => self.input = watts,
                        4 => self.output = watts,
                        54 => self.ac_input = watts,
                        262 => self.battery = Some(f64::from(value).round().clamp(0.0, 100.0)),
                        361 => self.solar_input = watts,
                        // The station counts what leaves it as negative.
                        368 => self.ac_output = watts,
                        _ => {}
                    }
                }
                Value::Whole(value) => {
                    let number = u32::try_from(value).ok();
                    match field {
                        202 => self.plugged_in = Some(value != 0),
                        209 => self.charging_power = number,
                        270 => self.max_charge = number,
                        271 => self.min_discharge = number,
                        // The state of the output, in the lowest two bits: 2 and 3 are on.
                        367 => self.ac_on = Some(value & 0b10 != 0),
                        458 => self.charging_power_limit = number,
                        _ => {}
                    }
                }
                Value::Float(_) | Value::Other => {}
            }
        }
        *self != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{float, whole};

    #[test]
    fn an_update_changes_only_what_it_holds() {
        let mut readings = Readings::default();
        let first: Vec<u8> = [
            float(262, 73.4),
            float(3, 120.6),
            float(368, -45.3),
            whole(367, 2),
            whole(270, 90),
        ]
        .concat();
        assert!(readings.update(&first));
        assert_eq!(
            (readings.battery, readings.input),
            (Some(73.0), Some(121.0))
        );
        assert_eq!(
            (readings.ac_output, readings.ac_on),
            (Some(45.0), Some(true))
        );
        assert_eq!(
            (readings.max_charge, readings.min_discharge),
            (Some(90), None)
        );
        // A zero is a value, and what isn't there stays.
        assert!(readings.update(&[float(3, 0.0), whole(367, 0)].concat()));
        assert_eq!((readings.input, readings.ac_on), (Some(0.0), Some(false)));
        assert_eq!(readings.battery, Some(73.0));
        assert!(
            !readings.update(&float(262, 73.2)),
            "the same whole percent"
        );
        assert!(!readings.update(&float(3, f32::NAN)));
    }

    #[test]
    fn a_zero_is_never_negative() {
        let mut readings = Readings::default();
        readings.update(&[float(368, -0.0), float(4, -0.2)].concat());
        assert!(readings.ac_output.is_some_and(f64::is_sign_positive));
        assert!(readings.output.is_some_and(f64::is_sign_positive));
    }

    #[test]
    fn the_output_is_on_by_its_lowest_two_bits() {
        for (value, on) in [
            (0, false),
            (1, false),
            (2, true),
            (3, true),
            (4, false),
            (6, true),
        ] {
            let mut readings = Readings::default();
            readings.update(&whole(367, value));
            assert_eq!(readings.ac_on, Some(on), "{value}");
        }
    }

    #[test]
    fn a_station_is_known_by_its_advert() {
        let mut data = vec![0x13];
        data.extend(b"R631TEST00000001");
        data.extend([0x80, 0, 0, 0, 0, 0x38]);
        let serial = serial_of(&data).expect("a serial number");
        assert_eq!(Model::of(serial), Some(Model::River3Plus));
        assert_eq!(serial_of(&data[..16]), None);
        assert_eq!(Model::of("P231"), None);
        assert_eq!(Model::of("R6é"), None);
    }
}
