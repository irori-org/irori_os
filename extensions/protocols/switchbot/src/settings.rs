//! What the SwitchBot extension can be told: the account's API token and secret key, and how
//! much of SwitchBot's daily allowance of calls it may use.
//!
//! The token and secret are secrets (`writeOnly`): kept in `secrets.toml`, never sent back to a
//! page, never printed. Neither is required, so a home with only Bluetooth devices works without
//! an account; a token without its secret, or the other way round, is refused. Bluetooth is on
//! unless turned off.

use irori_cloud::Secret;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};

/// SwitchBot's limit: 10 000 calls a day for the whole account.
pub const ACCOUNT_DAILY_CALLS: u32 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
pub struct Settings {
    /// The account's API token. In the SwitchBot app, open Profile → Preferences → About, tap App
    /// Version ten times, then open Developer Options.
    #[schemars(title = "Token")]
    pub token: Option<Secret>,
    /// The secret key shown beside the token in Developer Options.
    #[schemars(title = "Secret key")]
    pub secret: Option<Secret>,
    /// The number of the account's 10 000 daily API calls that Irori can use. Other apps that use
    /// the same token, such as Home Assistant, share this limit.
    #[schemars(
        title = "Daily API calls",
        default = "default_daily_calls",
        range(min = 100, max = 10_000)
    )]
    pub daily_calls: u32,
    /// Read SwitchBot devices near this machine from their Bluetooth advertisements. This uses no
    /// API calls and shows changes within seconds. On Linux it needs BlueZ (`bluetoothd`). On a
    /// Mac, the app that runs Irori needs Bluetooth permission.
    #[schemars(
        title = "Read nearby devices over Bluetooth",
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
    /// Receive SwitchBot advertisements from the ESPHome Bluetooth proxies listed in the ESPHome
    /// extension's settings. Extends coverage beyond this machine's Bluetooth range and does not
    /// require a Bluetooth adapter on this machine. Requires the ESPHome extension, with at least
    /// one proxy listed in its settings; otherwise this setting has no effect.
    #[schemars(
        title = "Use ESPHome Bluetooth proxies",
        default = "yes",
        extend("x-irori-group" = "Bluetooth")
    )]
    pub bluetooth_proxies: bool,
}

/// The token and secret key, together: there is no use for one without the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub token: Secret,
    pub secret: Secret,
}

impl Settings {
    pub fn account(&self) -> Option<Account> {
        Some(Account {
            token: self.token.clone()?,
            secret: self.secret.clone()?,
        })
    }
}

fn default_daily_calls() -> u32 {
    5_000
}

fn yes() -> bool {
    true
}

fn first_adapter() -> u8 {
    0
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    #[serde(default)]
    token: Option<Secret>,
    #[serde(default)]
    secret: Option<Secret>,
    #[serde(default = "default_daily_calls")]
    daily_calls: u32,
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
        let blank = |secret: Option<Secret>| secret.filter(|secret| !secret.expose().is_empty());
        let (token, secret) = (blank(raw.token), blank(raw.secret));
        if token.is_some() != secret.is_some() {
            return Err(serde::de::Error::custom(
                "enter both the token and the secret key, or neither",
            ));
        }
        if !(100..=ACCOUNT_DAILY_CALLS).contains(&raw.daily_calls) {
            return Err(serde::de::Error::custom(
                "daily API calls must be between 100 and 10000",
            ));
        }
        Ok(Settings {
            token,
            secret,
            daily_calls: raw.daily_calls,
            bluetooth: raw.bluetooth,
            bluetooth_adapter: raw.bluetooth_adapter,
            bluetooth_proxies: raw.bluetooth_proxies,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(value: serde_json::Value) -> Result<Settings, String> {
        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    #[test]
    fn nothing_is_required_so_the_extension_starts_without_setup() {
        let schema = serde_json::to_value(schemars::schema_for!(Settings)).expect("a schema");
        assert_eq!(schema.get("required"), None, "{schema:#}");
    }

    #[test]
    fn no_settings_is_a_bluetooth_only_home() {
        let settings = load(serde_json::json!({})).expect("valid");
        assert_eq!(settings.account(), None);
        assert_eq!(settings.daily_calls, 5_000);
        assert!(settings.bluetooth);
        assert_eq!(settings.bluetooth_adapter, 0);
        assert!(settings.bluetooth_proxies);
    }

    #[test]
    fn a_token_needs_its_secret() {
        let error = load(serde_json::json!({ "token": "abc123" })).expect_err("half an account");
        assert!(error.contains("both"), "{error}");
        assert!(!error.contains("abc123"), "{error}");
        let settings = load(serde_json::json!({ "token": "abc", "secret": " def\n" }))
            .expect("a whole account");
        let account = settings.account().expect("an account");
        assert_eq!(account.secret.expose(), "def");
        assert!(!format!("{settings:?}").contains("abc"));
    }

    #[test]
    fn blank_credentials_are_none_at_all() {
        let settings = load(serde_json::json!({ "token": "", "secret": "  " })).expect("valid");
        assert_eq!(settings.account(), None);
    }

    #[test]
    fn calls_a_day_stay_within_the_account_limit() {
        assert!(load(serde_json::json!({ "daily_calls": 20_000 })).is_err());
        assert!(load(serde_json::json!({ "daily_calls": 10 })).is_err());
        assert_eq!(
            load(serde_json::json!({ "daily_calls": 10_000 }))
                .expect("valid")
                .daily_calls,
            10_000
        );
    }
}
