//! A monitor's own settings: its answer to `GET /config`, and the change `PUT /config` takes, as
//! AirGradient documents them for firmware 3.0.10 onwards (`docs/local-server.md` in its firmware
//! repository, "Configuration Parameters (GET/PUT)").
//!
//! Four settings are read and changed: the LED bar's mode and brightness, the display's
//! brightness, and whether readings are posted to AirGradient. A change is one of those fields
//! with one of its documented values. Nothing else is ever sent: no calibration, no test request,
//! no other field of the answer.

use std::collections::BTreeMap;

use irori_types::Service;
use serde_json::Value;

/// Where a monitor's settings are read and changed.
pub const PATH: &str = "/config";

/// The most of a monitor's own words kept from a refusal.
const MAX_REFUSAL_LEN: usize = 200;

/// How a setting is offered, and what it can be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// One of these words, spelled as AirGradient documents them.
    Choice(&'static [&'static str]),
    /// A whole number from 0 to 100.
    Percent,
    /// `true` or `false`.
    Toggle,
}

/// One setting of a monitor that is read and changed.
#[derive(Debug, PartialEq, Eq)]
pub struct Setting {
    /// The field in the monitor's answer, and the one sent to change it.
    pub field: &'static str,
    /// The end of the entity's unique id. Never changes.
    pub suffix: &'static str,
    pub name: &'static str,
    pub control: Control,
    /// Only an indoor monitor has it: the LED bar and the display.
    pub indoor_only: bool,
}

/// Every setting read from a monitor, in the order they're listed on its device.
pub const SETTINGS: [Setting; 4] = [
    Setting {
        field: "ledBarMode",
        suffix: "led_bar_mode",
        name: "LED bar mode",
        control: Control::Choice(&["co2", "pm", "iaqs", "off"]),
        indoor_only: true,
    },
    Setting {
        field: "ledBarBrightness",
        suffix: "led_bar_brightness",
        name: "LED bar brightness",
        control: Control::Percent,
        indoor_only: true,
    },
    Setting {
        field: "displayBrightness",
        suffix: "display_brightness",
        name: "Display brightness",
        control: Control::Percent,
        indoor_only: true,
    },
    Setting {
        field: "postDataToAirGradient",
        suffix: "post_data",
        name: "Post data to AirGradient",
        control: Control::Toggle,
        indoor_only: false,
    },
];

/// What a setting is on the monitor, or is asked to be: always a documented value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    Choice(&'static str),
    Percent(u8),
    Toggle(bool),
}

impl Control {
    /// The documented value a monitor gave, if it gave one.
    fn held(self, value: &Value) -> Option<Held> {
        match self {
            Self::Choice(options) => choice(options, value.as_str()?).map(Held::Choice),
            Self::Percent => value.as_f64().and_then(percent).map(Held::Percent),
            Self::Toggle => value.as_bool().map(Held::Toggle),
        }
    }
}

fn choice(options: &'static [&'static str], said: &str) -> Option<&'static str> {
    options.iter().copied().find(|option| *option == said)
}

/// A whole number from 0 to 100, as both brightness settings are documented.
fn percent(value: f64) -> Option<u8> {
    (0..=100u8).find(|whole| f64::from(*whole) == value)
}

/// What one monitor's settings were, once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// By [`Setting::suffix`]. A setting the monitor didn't give, or gave as something
    /// AirGradient doesn't document, isn't here.
    pub values: BTreeMap<&'static str, Held>,
    /// Its `configurationControl` is `cloud`: it takes its settings from AirGradient's cloud and
    /// refuses a local change.
    pub cloud_only: bool,
}

/// Reads a monitor's answer to `GET /config`, or says why it isn't one.
pub fn parse(body: &[u8]) -> Result<Config, &'static str> {
    let value: Value =
        serde_json::from_slice(body).map_err(|_| "the monitor's settings aren't JSON")?;
    let Value::Object(fields) = value else {
        return Err("the monitor's settings aren't a JSON object");
    };
    let values = SETTINGS
        .iter()
        .filter_map(|setting| {
            let held = setting.control.held(fields.get(setting.field)?)?;
            Some((setting.suffix, held))
        })
        .collect();
    let cloud_only = fields.get("configurationControl").and_then(Value::as_str) == Some("cloud");
    Ok(Config { values, cloud_only })
}

/// One field of `PUT /config` and the documented value to give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    field: &'static str,
    value: Held,
}

impl Change {
    /// The request's body: the one field and nothing else.
    pub fn body(self) -> String {
        let value = match self.value {
            Held::Choice(option) => Value::from(option),
            Held::Percent(percent) => Value::from(percent),
            Held::Toggle(on) => Value::from(on),
        };
        Value::Object([(self.field.to_owned(), value)].into_iter().collect()).to_string()
    }
}

/// The change `service` asks of `setting`, or why it isn't one a monitor is sent. The core has
/// checked the call against the entity already; this is checked again here because what goes to
/// a monitor is this extension's to answer for. No refusal repeats what was asked.
pub fn change(setting: &Setting, service: &Service) -> Result<Change, String> {
    let name = setting.name;
    let value = match (setting.control, service) {
        (Control::Toggle, Service::SwitchTurnOn) => Held::Toggle(true),
        (Control::Toggle, Service::SwitchTurnOff) => Held::Toggle(false),
        (Control::Choice(options), Service::SelectSelectOption(data)) => {
            choice(options, &data.option)
                .map(Held::Choice)
                .ok_or_else(|| format!("{name} is one of {}", options.join(", ")))?
        }
        // A page may send a fraction; the monitor keeps whole numbers.
        (Control::Percent, Service::NumberSetValue(data)) => percent(data.value.round())
            .map(Held::Percent)
            .ok_or_else(|| format!("{name} is a whole number from 0 to 100"))?,
        _ => return Err(format!("{name} doesn't take that command")),
    };
    Ok(Change {
        field: setting.field,
        value,
    })
}

/// Why a monitor turned a change down, in its own words when it gave any.
pub fn refusal(status: u16, body: &[u8]) -> String {
    let said: String = String::from_utf8_lossy(body)
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_REFUSAL_LEN)
        .collect();
    match said.trim() {
        "" => format!("the AirGradient monitor refused the change (status {status})"),
        said => format!("the AirGradient monitor refused the change: {said}"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use irori_types::{NumberSetValue, SelectOption};

    use super::*;
    use crate::measures::SENSORS;

    fn setting(suffix: &str) -> &'static Setting {
        SETTINGS
            .iter()
            .find(|setting| setting.suffix == suffix)
            .expect("a setting")
    }

    fn select(option: &str) -> Service {
        Service::SelectSelectOption(SelectOption {
            option: option.to_owned(),
        })
    }

    fn number(value: f64) -> Service {
        Service::NumberSetValue(NumberSetValue { value })
    }

    /// The answer AirGradient's description gives as its example, with other values.
    fn documented() -> Value {
        serde_json::json!({
            "country": "TH",
            "pmStandard": "ugm3",
            "ledBarMode": "pm",
            "abcDays": 7,
            "tvocLearningOffset": 12,
            "noxLearningOffset": 12,
            "mqttBrokerUrl": "",
            "httpDomain": "",
            "temperatureUnit": "c",
            "configurationControl": "local",
            "postDataToAirGradient": true,
            "ledBarBrightness": 80,
            "displayBrightness": 60,
            "offlineMode": false,
            "model": "I-9PSL",
            "monitorDisplayCompensatedValues": true,
            "corrections": { "pm02": { "correctionAlgorithm": "epa_2021", "slr": {} } }
        })
    }

    #[test]
    fn reads_the_four_settings_and_nothing_else() {
        let config = parse(documented().to_string().as_bytes()).expect("settings");
        assert_eq!(
            config.values,
            BTreeMap::from([
                ("led_bar_mode", Held::Choice("pm")),
                ("led_bar_brightness", Held::Percent(80)),
                ("display_brightness", Held::Percent(60)),
                ("post_data", Held::Toggle(true)),
            ])
        );
        assert!(!config.cloud_only);
    }

    #[test]
    fn a_setting_left_out_or_given_as_something_undocumented_is_absent() {
        let body = serde_json::json!({
            "ledBarMode": "rainbow",
            "ledBarBrightness": 101,
            "displayBrightness": "60",
            "postDataToAirGradient": null
        });
        let config = parse(body.to_string().as_bytes()).expect("settings");
        assert_eq!(config.values, BTreeMap::new());

        let body = serde_json::json!({ "ledBarBrightness": 0, "displayBrightness": 40.5 });
        let config = parse(body.to_string().as_bytes()).expect("settings");
        assert_eq!(
            config.values,
            BTreeMap::from([("led_bar_brightness", Held::Percent(0))]),
            "zero is a brightness; a fraction and a negative number aren't"
        );
    }

    #[test]
    fn only_cloud_control_refuses_local_changes() {
        for (control, cloud_only) in [("cloud", true), ("local", false), ("both", false)] {
            let mut body = documented();
            body["configurationControl"] = Value::from(control);
            let config = parse(body.to_string().as_bytes()).expect("settings");
            assert_eq!(config.cloud_only, cloud_only, "{control}");
        }
    }

    #[test]
    fn anything_but_a_json_object_is_no_settings() {
        for body in [&b"<html>Welcome</html>"[..], b"", b"[]", b"\"pm\"", b"{"] {
            assert!(parse(body).is_err(), "{}", String::from_utf8_lossy(body));
        }
    }

    #[test]
    fn a_change_is_one_documented_field_with_a_documented_value() {
        let sent = |suffix: &str, service: Service| {
            change(setting(suffix), &service).expect("a change").body()
        };
        for mode in ["co2", "pm", "iaqs", "off"] {
            assert_eq!(
                sent("led_bar_mode", select(mode)),
                format!("{{\"ledBarMode\":\"{mode}\"}}")
            );
        }
        assert_eq!(
            sent("led_bar_brightness", number(40.0)),
            r#"{"ledBarBrightness":40}"#
        );
        assert_eq!(
            sent("display_brightness", number(0.0)),
            r#"{"displayBrightness":0}"#
        );
        assert_eq!(
            sent("display_brightness", number(100.0)),
            r#"{"displayBrightness":100}"#
        );
        assert_eq!(
            sent("post_data", Service::SwitchTurnOff),
            r#"{"postDataToAirGradient":false}"#
        );
        assert_eq!(
            sent("post_data", Service::SwitchTurnOn),
            r#"{"postDataToAirGradient":true}"#
        );
    }

    #[test]
    fn a_fraction_is_sent_as_the_nearest_whole_number() {
        let sent = change(setting("led_bar_brightness"), &number(40.4)).expect("a change");
        assert_eq!(sent.body(), r#"{"ledBarBrightness":40}"#);
    }

    #[test]
    fn an_undocumented_value_is_refused_without_repeating_it() {
        let refused = [
            ("led_bar_mode", select("rainbow")),
            ("led_bar_mode", select("OFF")),
            ("led_bar_mode", select("")),
            ("led_bar_brightness", number(101.0)),
            ("led_bar_brightness", number(-1.0)),
            ("display_brightness", number(f64::NAN)),
            ("display_brightness", number(f64::INFINITY)),
        ];
        for (suffix, service) in refused {
            let error = change(setting(suffix), &service).expect_err("refused");
            for asked in ["rainbow", "OFF", "101", "-1", "NaN", "inf"] {
                assert!(!error.contains(asked), "{error}");
            }
        }
    }

    #[test]
    fn a_command_of_another_kind_is_refused() {
        let wrong = [
            ("led_bar_mode", Service::SwitchTurnOn),
            ("led_bar_mode", number(1.0)),
            ("led_bar_brightness", select("off")),
            ("led_bar_brightness", Service::ButtonPress),
            ("post_data", select("off")),
            ("post_data", number(0.0)),
            ("post_data", Service::ButtonPress),
        ];
        for (suffix, service) in wrong {
            assert!(change(setting(suffix), &service).is_err(), "{suffix}");
        }
    }

    #[test]
    fn calibration_and_test_requests_are_not_settings() {
        let fields: BTreeSet<_> = SETTINGS.iter().map(|setting| setting.field).collect();
        assert_eq!(
            fields,
            BTreeSet::from([
                "ledBarMode",
                "ledBarBrightness",
                "displayBrightness",
                "postDataToAirGradient"
            ])
        );
    }

    #[test]
    fn every_setting_has_its_own_id_apart_from_every_sensor() {
        let suffixes: BTreeSet<_> = SETTINGS
            .iter()
            .map(|setting| setting.suffix)
            .chain(SENSORS.iter().map(|sensor| sensor.suffix))
            .collect();
        assert_eq!(suffixes.len(), SETTINGS.len() + SENSORS.len());
    }

    #[test]
    fn a_refusal_carries_the_monitors_words_cut_to_size() {
        assert_eq!(
            refusal(400, b"A made-up refusal from a monitor.\r\n"),
            "the AirGradient monitor refused the change: A made-up refusal from a monitor."
        );
        assert_eq!(
            refusal(400, b" \r\n"),
            "the AirGradient monitor refused the change (status 400)"
        );
        let long = refusal(500, "x".repeat(5000).as_bytes());
        assert!(long.len() < 300, "{}", long.len());
        assert!(!refusal(400, b"a\x1b[31mb\x07").contains('\x1b'));
    }
}
