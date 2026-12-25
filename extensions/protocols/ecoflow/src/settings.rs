//! What the EcoFlow extension can be told: the account's user ID, which stations to connect to,
//! and which Bluetooth to use.
//!
//! A station takes one Bluetooth connection at a time, so connecting to it keeps the EcoFlow app
//! and Home Assistant out. That's why nothing is connected to until its serial number is listed.

use irori_types::UniqueId;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer};

use crate::model::Model;

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
pub struct Settings {
    /// User ID of the EcoFlow account the power stations are bound to. This is a number, not the
    /// email address. A power station accepts only the account it is bound to. The extension's
    /// README explains how to find it.
    #[schemars(title = "User ID")]
    pub user_id: Option<UserId>,
    /// Serial numbers of the power stations to connect to, for example `R651ZXXXXXXX0000`. A
    /// power station accepts one Bluetooth connection at a time: while Irori is connected, the
    /// EcoFlow app and Home Assistant cannot use Bluetooth with it.
    #[schemars(title = "Power stations", with = "Vec<String>", default)]
    pub stations: Vec<Serial>,
    /// Connect with the Bluetooth adapter of this machine. On Linux this requires BlueZ
    /// (`bluetoothd`). On a Mac, the app that runs Irori requires Bluetooth permission.
    #[schemars(
        title = "Use this machine's Bluetooth",
        default = "yes",
        extend("x-irori-group" = "Bluetooth")
    )]
    pub bluetooth: bool,
    /// The Bluetooth adapter on Linux: 0 for `hci0`. Ignored on a Mac.
    #[schemars(
        title = "Bluetooth adapter",
        default = "first_adapter",
        extend("x-irori-group" = "Bluetooth")
    )]
    pub bluetooth_adapter: u8,
    /// Connect through the ESPHome Bluetooth proxies listed in the ESPHome extension's settings.
    /// Requires the ESPHome extension 0.9.0 or later, with at least one proxy listed in its
    /// settings; otherwise this setting has no effect.
    #[schemars(
        title = "Use ESPHome Bluetooth proxies",
        default = "yes",
        extend("x-irori-group" = "Bluetooth")
    )]
    pub bluetooth_proxies: bool,
}

fn yes() -> bool {
    true
}

fn first_adapter() -> u8 {
    0
}

/// The account's user ID: what a station checks a login against, so it's kept as a secret.
#[derive(Clone, PartialEq, Eq)]
pub struct UserId(String);

impl UserId {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for UserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UserId(…)")
    }
}

impl JsonSchema for UserId {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "UserId".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({ "type": "string", "writeOnly": true })
    }
}

/// The serial number of a station Irori knows the model of, in upper case.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Serial(String);

impl Serial {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn model(&self) -> Model {
        Model::of(&self.0).unwrap_or(Model::River3)
    }

    pub fn unique_id(&self) -> Option<UniqueId> {
        UniqueId::try_from(self.as_str()).ok()
    }

    /// Enough to tell stations apart in the log, without the whole number.
    pub fn short(&self) -> &str {
        &self.0[self.0.len() - 4..]
    }
}

impl TryFrom<&str> for Serial {
    type Error = String;

    fn try_from(text: &str) -> Result<Self, String> {
        let serial = text.trim().to_ascii_uppercase();
        if serial.len() != 16 || !serial.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err(format!(
                "`{serial}` is not a serial number: it must have 16 letters and digits"
            ));
        }
        if Model::of(&serial).is_none() {
            return Err(format!("`{serial}` is not a River 3 or River 3 Plus"));
        }
        Ok(Self(serial))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    stations: Vec<String>,
    #[serde(default = "yes")]
    bluetooth: bool,
    #[serde(default)]
    bluetooth_adapter: u8,
    #[serde(default = "yes")]
    bluetooth_proxies: bool,
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Raw::deserialize(deserializer)?;
        let user_id = raw
            .user_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        if user_id
            .as_ref()
            .is_some_and(|id| id.len() > 64 || !id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        {
            return Err(serde::de::Error::custom(
                "the user ID has only digits; it is not the email address of the account",
            ));
        }
        let mut stations = raw
            .stations
            .iter()
            .filter(|serial| !serial.trim().is_empty())
            .map(|serial| Serial::try_from(serial.as_str()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(serde::de::Error::custom)?;
        stations.sort();
        stations.dedup();
        Ok(Settings {
            user_id: user_id.map(UserId),
            stations,
            bluetooth: raw.bluetooth,
            bluetooth_adapter: raw.bluetooth_adapter,
            bluetooth_proxies: raw.bluetooth_proxies,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn load(value: Value) -> Result<Settings, String> {
        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    #[test]
    fn nothing_is_required_and_nothing_is_connected_to_by_default() {
        let settings = load(json!({})).expect("loads");
        assert!(settings.user_id.is_none() && settings.stations.is_empty());
        assert!(settings.bluetooth && settings.bluetooth_proxies);
        assert_eq!(
            load(json!({ "user_id": " " })).expect("loads").user_id,
            None
        );
    }

    #[test]
    fn serial_numbers_are_tidied_and_checked() {
        let settings = load(json!({
            "stations": [" r651test00000001 ", "R631TEST00000002", "", "R651TEST00000001"],
        }))
        .expect("loads");
        let serials: Vec<&str> = settings.stations.iter().map(Serial::as_str).collect();
        assert_eq!(serials, ["R631TEST00000002", "R651TEST00000001"]);
        assert_eq!(settings.stations[1].short(), "0001");
        for (wrong, says) in [
            ("R651", "16 letters and digits"),
            ("R651TEST0000000é", "16 letters and digits"),
            ("P231TEST00000001", "not a River 3"),
        ] {
            let error = load(json!({ "stations": [wrong] })).expect_err("refused");
            assert!(error.contains(says), "{wrong}: {error}");
        }
    }

    #[test]
    fn the_user_id_is_a_secret_and_not_an_email_address() {
        let settings = load(json!({ "user_id": " 1234567890 " })).expect("loads");
        assert_eq!(
            settings.user_id.as_ref().map(UserId::expose),
            Some("1234567890")
        );
        assert!(!format!("{settings:?}").contains("1234567890"));
        let schema = schemars::schema_for!(Settings).to_value();
        assert_eq!(schema["$defs"]["UserId"]["writeOnly"], json!(true));
        assert!(load(json!({ "user_id": "someone@example.com" })).is_err());
    }
}
