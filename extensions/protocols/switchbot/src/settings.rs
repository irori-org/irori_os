//! What the SwitchBot extension can be told besides signing in (`signin`), which needs none of
//! this: the account's API token and secret key, how much of
//! SwitchBot's daily allowance of calls it may use, the locks' Bluetooth keys, and the names of
//! infrared buttons SwitchBot doesn't list.
//!
//! The token, the secret and the lock keys are secrets (`writeOnly`): kept in `secrets.toml`, never sent back to a
//! page, never printed. Neither is required, so a home with only Bluetooth devices works without
//! an account; a token without its secret, or the other way round, is refused. Bluetooth is on
//! unless turned off.

use std::collections::BTreeMap;

use irori_cloud::Secret;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::ble::control::LockKey;

/// SwitchBot's limit: 10 000 calls a day for the whole account.
pub const ACCOUNT_DAILY_CALLS: u32 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(transform = nothing_required)]
pub struct Settings {
    /// The account's API token, for use without signing in. In the SwitchBot app, open Profile →
    /// Preferences → About, tap App Version ten times, then open Developer Options. Ignored while
    /// you are signed in.
    #[schemars(title = "Token", extend("x-irori-group" = "Manual setup"))]
    pub token: Option<Secret>,
    /// The secret key shown beside the token in Developer Options.
    #[schemars(title = "Secret key", extend("x-irori-group" = "Manual setup"))]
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
    /// The Bluetooth key of each lock, as `MAC address=key ID:encryption key` pairs separated by
    /// commas, for example `AA:BB:CC:DD:EE:FF=5a:0123…`. Not needed when you sign in: Irori then
    /// gets the keys from your account, and uses those first.
    #[schemars(
        title = "Lock keys",
        schema_with = "keys_schema",
        extend("x-irori-group" = "Manual setup")
    )]
    pub lock_keys: BTreeMap<String, Result<LockKey, String>>,
    /// The names of the buttons you added to infrared remotes in the SwitchBot app, as
    /// `remote name=button, button` entries separated by semicolons. SwitchBot does not list these
    /// buttons, so Irori cannot find them. Type each name exactly as in the app. A remote of the
    /// type "Others" has no other buttons.
    #[schemars(title = "Infrared remote buttons", schema_with = "buttons_schema")]
    pub remote_buttons: BTreeMap<String, Vec<String>>,
    /// The address that opens Irori from the internet, for example `https://home.example.com`.
    /// SwitchBot then sends each change to Irori as it happens, and contact sensors use almost no
    /// API calls. Requires an owner password and, for example, the Cloudflare Tunnel extension.
    /// Leave it empty to turn this off. A SwitchBot account sends its events to one address only:
    /// if another app such as Home Assistant already receives them, Irori does not replace it.
    #[schemars(title = "Public address for events")]
    pub webhook_address: Option<String>,
}

/// A table left out is an empty one, which the derived schema doesn't know.
fn nothing_required(schema: &mut Schema) {
    schema.remove("required");
}

/// Keys, as a table by MAC address or as text. The whole setting is `writeOnly`, so wherever keys
/// are typed they go to `secrets.toml`, and never come back to a page.
fn keys_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "writeOnly": true,
        "anyOf": [
            { "type": "object", "additionalProperties": { "type": "string" } },
            { "type": "string" }
        ],
    })
}

fn buttons_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "anyOf": [
            {
                "type": "object",
                "additionalProperties": { "type": "array", "items": { "type": "string" } }
            },
            { "type": "string" }
        ],
    })
}

/// A MAC address as SwitchBot's cloud writes it: upper case, no separators.
pub fn mac(text: &str) -> Option<String> {
    let digits: String = text
        .trim()
        .chars()
        .filter(|c| !matches!(c, ':' | '-'))
        .collect();
    (digits.len() == 12 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| digits.to_ascii_uppercase())
}

/// The lock keys. An entry that can't be read is that lock's problem: it's kept as the reason, or
/// left out when it doesn't name a lock, and it's never repeated, since it may be a key.
fn lock_keys<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Result<LockKey, String>>, D::Error> {
    let entries: Vec<(String, Value)> = match Value::deserialize(deserializer)? {
        Value::Null => Vec::new(),
        Value::Object(map) => map.into_iter().collect(),
        Value::String(text) => text
            .split([',', ';', '\n', '\r'])
            .filter(|entry| !entry.trim().is_empty())
            .map(|entry| {
                let (name, key) = entry.split_once('=').unwrap_or(("", ""));
                (name.to_owned(), Value::String(key.to_owned()))
            })
            .collect(),
        _ => {
            return Err(serde::de::Error::custom(
                "lock keys must be `MAC address=key ID:encryption key` pairs",
            ));
        }
    };
    let mut keys = BTreeMap::new();
    for (name, value) in entries {
        let Some(mac) = mac(&name) else {
            tracing::warn!("a lock key was ignored: it does not start with a lock's MAC address");
            continue;
        };
        let key = value
            .as_str()
            .ok_or_else(|| "A lock key must be text.".to_owned())
            .and_then(str::parse);
        if let Err(why) = &key {
            tracing::warn!("the key of the lock {mac} was ignored. {why}");
        }
        keys.insert(mac, key);
    }
    Ok(keys)
}

/// The most buttons named for one remote.
const MOST_BUTTONS: usize = 100;

fn remote_buttons<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Vec<String>>, D::Error> {
    let entries: Vec<(String, Vec<String>)> = match Value::deserialize(deserializer)? {
        Value::Null => Vec::new(),
        Value::Object(map) => map
            .into_iter()
            .map(|(remote, buttons)| {
                let buttons = match buttons {
                    Value::Array(list) => list
                        .iter()
                        .filter_map(|name| name.as_str().map(str::to_owned))
                        .collect(),
                    Value::String(text) => text.split(',').map(str::to_owned).collect(),
                    _ => Vec::new(),
                };
                (remote, buttons)
            })
            .collect(),
        Value::String(text) => text
            .split([';', '\n', '\r'])
            .filter_map(|entry| entry.split_once('='))
            .map(|(remote, buttons)| {
                (
                    remote.to_owned(),
                    buttons.split(',').map(str::to_owned).collect(),
                )
            })
            .collect(),
        _ => {
            return Err(serde::de::Error::custom(
                "infrared remote buttons must be `remote name=button, button` entries",
            ));
        }
    };
    let mut remotes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (remote, names) in entries {
        let known = remotes.entry(remote.trim().to_owned()).or_default();
        for name in names {
            let name = name.trim();
            if !name.is_empty()
                && known.len() < MOST_BUTTONS
                && !known.iter().any(|other| other == name)
            {
                known.push(name.to_owned());
            }
        }
    }
    Ok(remotes)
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
    #[serde(default, deserialize_with = "lock_keys")]
    lock_keys: BTreeMap<String, Result<LockKey, String>>,
    #[serde(default, deserialize_with = "remote_buttons")]
    remote_buttons: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    webhook_address: Option<String>,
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
            lock_keys: raw.lock_keys,
            remote_buttons: raw.remote_buttons,
            webhook_address: raw.webhook_address,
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

    /// One lock's bad key doesn't stop the rest, and no key is printed or sent back to a page.
    #[test]
    fn lock_keys_are_read_from_text_or_a_table_and_never_shown() {
        const KEY: &str = "5a:000102030405060708090a0b0c0d0e0f";
        let schema = serde_json::to_value(schemars::schema_for!(Settings)).expect("a schema");
        assert_eq!(schema["properties"]["lock_keys"]["writeOnly"], true);
        let text = format!("aa:bb:cc:dd:ee:03={KEY}, AABBCCDDEE04=short-secret, {KEY}");
        for given in [
            serde_json::json!(text),
            serde_json::json!({ "aa-bb-cc-dd-ee-03": KEY, "AABBCCDDEE04": "short-secret", KEY: "x" }),
        ] {
            let settings = load(serde_json::json!({ "lock_keys": given })).expect("valid");
            assert_eq!(settings.lock_keys.len(), 2);
            assert!(settings.lock_keys["AABBCCDDEE03"].is_ok());
            assert!(settings.lock_keys["AABBCCDDEE04"].is_err());
            let shown = format!("{settings:?}");
            assert!(
                !shown.contains("0001") && !shown.contains("short-secret"),
                "{shown}"
            );
        }
    }

    #[test]
    fn remote_buttons_are_read_from_text_or_a_table() {
        for given in [
            serde_json::json!("Lights = Warm, Cool , Warm; TV=ボタン"),
            serde_json::json!({ "Lights": ["Warm", "Cool"], "TV": "ボタン" }),
        ] {
            let settings = load(serde_json::json!({ "remote_buttons": given })).expect("valid");
            assert_eq!(settings.remote_buttons["Lights"], ["Warm", "Cool"]);
            assert_eq!(settings.remote_buttons["TV"], ["ボタン"]);
        }
    }
}
