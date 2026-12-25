//! What the Tuya extension can be told: each device's local key, and, for a device that isn't
//! heard on this network, where it is and which protocol version it speaks.
//!
//! Keys are secrets (`writeOnly`): kept in `secrets.toml`, in the extension's own table, never
//! sent back to a page and never printed:
//!
//! ```toml
//! [tuya.keys]
//! "bf0123456789abcdefgh" = "the device's 16-character local key"
//! ```
//!
//! Keyed by device id, because that is what a device announces before anything connects to it,
//! and it is the id the device has in Irori once it's in. A device that is heard and has no key
//! waits for one, with a box for it on the Devices page.
//!
//! A bad entry (a key that isn't 16 characters, an id that isn't an id) is that device's problem
//! and nobody else's: it is kept as the reason that device is still waiting, and nothing it says
//! is repeated.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer};

use crate::wire::Version;

/// How often each device is asked for everything, when the settings don't say. Changes are
/// pushed by the device as they happen; this catches anything a push missed.
pub const DEFAULT_POLL_SECONDS: u32 = 60;

/// Local names. The same set the TP-Link, Cast and MQTT extensions accept.
const LOCAL_DOMAINS: [&str; 6] = ["local", "localhost", "home.arpa", "internal", "lan", "home"];

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// Local key for each device, as `device_id=key` pairs separated by commas. A discovered or
    /// configured device without a key also shows a key field on the Devices page. The tinytuya
    /// wizard lists the ID and key of every device on a Smart Life or Tuya account. Re-pairing a
    /// device in the app assigns a new key.
    #[serde(deserialize_with = "keys_by_id")]
    #[schemars(title = "Local keys", schema_with = "keys_schema")]
    pub keys: BTreeMap<DeviceId, GivenKey>,
    /// Address of each device that is not discovered automatically, as `device_id=address` pairs
    /// separated by commas. Required for devices on another network segment (for example an IoT
    /// VLAN) and for protocol 3.5 devices that do not broadcast. Accepts a private, loopback or
    /// link-local IPv4 address, or a host name under `.local`, `.home.arpa`, `.internal`, `.lan`
    /// or `.home`.
    #[serde(deserialize_with = "hosts_by_id")]
    #[schemars(title = "Addresses", schema_with = "hosts_schema")]
    pub hosts: BTreeMap<DeviceId, Result<String, String>>,
    /// Protocol version of each device, as `device_id=3.4` pairs separated by commas. Needed only
    /// for devices that are not discovered automatically. If omitted, each version is tried in
    /// turn.
    #[serde(deserialize_with = "versions_by_id")]
    #[schemars(title = "Protocol versions", schema_with = "versions_schema")]
    pub versions: BTreeMap<DeviceId, Result<VersionSetting, String>>,
    /// Interval in seconds between full status queries, 10 to 3600. Default: 60. State changes
    /// pushed by devices are received immediately regardless of this setting.
    #[serde(deserialize_with = "poll_seconds")]
    #[schemars(
        title = "Full status query interval (seconds)",
        range(min = 10, max = 3600)
    )]
    pub poll_seconds: Option<u32>,
}

impl Settings {
    pub fn poll(&self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(self.poll_seconds.unwrap_or(DEFAULT_POLL_SECONDS)))
    }

    /// Every device the settings name, with what they say about it.
    pub fn known(&self) -> BTreeMap<DeviceId, Known> {
        let mut out: BTreeMap<DeviceId, Known> = BTreeMap::new();
        for (id, key) in &self.keys {
            out.entry(id.clone()).or_default().key = Some(key.0.clone());
        }
        for (id, host) in &self.hosts {
            let known = out.entry(id.clone()).or_default();
            match host {
                Ok(host) => known.host = Some(host.clone()),
                Err(why) => known.problems.push(why.clone()),
            }
        }
        for (id, version) in &self.versions {
            let known = out.entry(id.clone()).or_default();
            match version {
                Ok(version) => known.version = Some(version.0),
                Err(why) => known.problems.push(why.clone()),
            }
        }
        out
    }
}

/// Keys, as a table by device id or as `id=key` pairs. The whole setting is `writeOnly`, so
/// wherever keys are typed they go to `secrets.toml`, and never come back to a page.
fn keys_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "writeOnly": true,
        "anyOf": [
            { "type": "object", "additionalProperties": { "type": "string" } },
            { "type": "string" }
        ],
    })
}

/// A table by device id, or text the settings form can hold: `id=value, id=value`.
fn hosts_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "anyOf": [
            { "type": "object", "additionalProperties": { "type": "string" } },
            { "type": "string" }
        ],
    })
}

fn versions_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "anyOf": [
            {
                "type": "object",
                "additionalProperties": { "type": "string", "enum": ["3.3", "3.4", "3.5"] }
            },
            { "type": "string" }
        ],
    })
}

/// What the settings say about one device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    pub key: Option<Result<LocalKey, String>>,
    pub host: Option<String>,
    pub version: Option<Version>,
    /// Entries for this device that were ignored, and why. A bad entry affects only its own
    /// device.
    pub problems: Vec<String>,
}

/// A Tuya device id: letters and digits, 10 to 32 of them (they are usually 20 or 22).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(String);

impl DeviceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The end of the id, for telling devices apart in a name.
    pub fn tail(&self) -> &str {
        &self.0[self.0.len().saturating_sub(4)..]
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for DeviceId {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if (10..=32).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric()) {
            Ok(DeviceId(text.to_owned()))
        } else {
            Err("A Tuya device ID must be 10 to 32 letters and digits.".to_owned())
        }
    }
}

impl JsonSchema for DeviceId {
    fn schema_name() -> Cow<'static, str> {
        "TuyaDeviceId".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "description": "Tuya device ID, as shown by the tinytuya wizard or in the Smart Life app's device information.",
        })
    }
}

/// A device's local key: 16 characters, used as the 16 bytes of an AES-128 key.
///
/// Never shown: `Debug` prints nothing of it, and a key that doesn't parse is described without
/// being quoted.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalKey([u8; 16]);

impl LocalKey {
    /// For the connection that needs it, and nowhere else.
    pub fn expose(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Debug for LocalKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalKey(…)")
    }
}

impl std::str::FromStr for LocalKey {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let bytes = text.as_bytes();
        if bytes.len() != 16 || !bytes.iter().all(|b| b.is_ascii_graphic()) {
            return Err(format!(
                "A local key must be 16 characters; this one has {}. Copy the complete `key` value \
                 from tinytuya's devices.json.",
                text.chars().count()
            ));
        }
        let mut key = [0u8; 16];
        key.copy_from_slice(bytes);
        Ok(LocalKey(key))
    }
}

/// A key as it was given: usable, or why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GivenKey(pub Result<LocalKey, String>);

impl<'de> Deserialize<'de> for GivenKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Through a visitor: serde's own "invalid type" errors quote the value, and this one is
        // a secret.
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = GivenKey;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a local key as a string")
            }
            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<GivenKey, E> {
                Ok(GivenKey(text.parse()))
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<GivenKey, E> {
                Ok(GivenKey(Err(NOT_TEXT.to_owned())))
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<GivenKey, E> {
                Ok(GivenKey(Err(NOT_TEXT.to_owned())))
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<GivenKey, E> {
                Ok(GivenKey(Err(NOT_TEXT.to_owned())))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<GivenKey, E> {
                Ok(GivenKey(Err(NOT_TEXT.to_owned())))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

const NOT_TEXT: &str = "A local key must be a quoted string.";

impl JsonSchema for GivenKey {
    fn schema_name() -> Cow<'static, str> {
        "TuyaLocalKey".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "writeOnly": true,
            "description": "16-character local key of the device.",
        })
    }
}

/// A protocol version as the settings give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionSetting(pub Version);

/// A setting by device id: a table, or text the settings form can hold, `id=value` pairs
/// separated by commas, semicolons or lines. With `fixed`, every value is that many characters
/// and may itself contain a separator: a local key can include `,` or `;`. An entry that can't be
/// read is skipped and logged, never quoted, and the rest still load.
fn pairs<'de, D: Deserializer<'de>>(
    deserializer: D,
    what: &str,
    fixed: Option<usize>,
) -> Result<Vec<(DeviceId, serde_json::Value)>, D::Error> {
    let raw = serde_json::Value::deserialize(deserializer)?;
    let entries: Vec<(String, serde_json::Value)> = match raw {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::Object(map) => map.into_iter().collect(),
        serde_json::Value::String(text) => split_pairs(&text, fixed)
            .into_iter()
            .filter_map(|entry| {
                if entry.is_none() {
                    // Not quoted: it may be a key typed without its ID.
                    tracing::warn!(
                        "an entry in tuya.{what} was ignored: it does not have the form \
                         `device_id=value`"
                    );
                }
                entry.map(|(id, value)| (id, serde_json::Value::String(value)))
            })
            .collect(),
        _ => {
            return Err(serde::de::Error::custom(format!(
                "tuya.{what} must be a table keyed by device ID, or a list of `device_id=value` pairs."
            )));
        }
    };
    let mut out = Vec::new();
    for (text, value) in entries {
        match text.parse::<DeviceId>() {
            Ok(id) => out.push((id, value)),
            // Not the entry: a key pasted where the ID goes must not land in the log.
            Err(_) => tracing::warn!(
                "an entry in tuya.{what} was ignored: its name is not a Tuya device ID"
            ),
        }
    }
    Ok(out)
}

fn is_separator(c: char) -> bool {
    matches!(c, ',' | ';' | '\n' | '\r')
}

/// Splits `id=value` pairs. `None` for a piece without `=`.
fn split_pairs(text: &str, fixed: Option<usize>) -> Vec<Option<(String, String)>> {
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches(|c: char| is_separator(c) || c.is_whitespace());
        if rest.is_empty() {
            return out;
        }
        let piece_end = rest.find(is_separator).unwrap_or(rest.len());
        let Some(equals) = rest[..piece_end].find('=') else {
            out.push(None);
            rest = &rest[piece_end..];
            continue;
        };
        let id = rest[..equals].trim().to_owned();
        let after = rest[equals + 1..].trim_start_matches([' ', '\t']);
        // A value of the fixed length, followed by a separator, a space or the end.
        let exact = fixed.and_then(|n| {
            let end = after
                .char_indices()
                .nth(n)
                .map_or(after.len(), |(at, _)| at);
            let value = &after[..end];
            let next = after[end..].chars().next();
            (value.chars().count() == n
                && next.is_none_or(|c| is_separator(c) || c.is_whitespace()))
            .then_some(end)
        });
        let end = exact.unwrap_or_else(|| after.find(is_separator).unwrap_or(after.len()));
        out.push(Some((id, after[..end].trim().to_owned())));
        rest = &after[end..];
    }
}

fn keys_by_id<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<DeviceId, GivenKey>, D::Error> {
    Ok(pairs(deserializer, "keys", Some(16))?
        .into_iter()
        .map(|(id, value)| {
            let given = match value {
                serde_json::Value::String(text) => GivenKey(text.parse()),
                _ => GivenKey(Err(NOT_TEXT.to_owned())),
            };
            (id, given)
        })
        .collect())
}

fn versions_by_id<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<DeviceId, Result<VersionSetting, String>>, D::Error> {
    Ok(pairs(deserializer, "versions", None)?
        .into_iter()
        .map(|(id, value)| {
            let version = value
                .as_str()
                .and_then(Version::parse)
                .map(VersionSetting)
                .ok_or_else(|| {
                    "The protocol version must be 3.3, 3.4 or 3.5; the entry was ignored."
                        .to_owned()
                });
            (id, version)
        })
        .collect())
}

fn hosts_by_id<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<DeviceId, Result<String, String>>, D::Error> {
    Ok(pairs(deserializer, "hosts", None)?
        .into_iter()
        .map(|(id, value)| {
            let host = match value.as_str() {
                Some(host) => normalize_host(host),
                None => Err("A Tuya device address must be a string.".to_owned()),
            };
            (
                id,
                host.map_err(|why| format!("{why} The entry was ignored.")),
            )
        })
        .collect())
}

fn poll_seconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    match Option::<u32>::deserialize(deserializer)? {
        Some(seconds) if !(10..=3600).contains(&seconds) => Err(serde::de::Error::custom(
            "poll_seconds must be between 10 and 3600.",
        )),
        other => Ok(other),
    }
}

/// The host as it will be dialled, or why it can't be. Never repeats the host.
fn normalize_host(host: &str) -> Result<String, String> {
    let host = host.trim().trim_end_matches('.').trim();
    if host.is_empty() {
        return Err("A Tuya device address must not be empty.".into());
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) if v4.is_private() || v4.is_loopback() || v4.is_link_local() => {
                Ok(v4.to_string())
            }
            IpAddr::V4(_) => Err("A Tuya device address must be on the local network.".into()),
            IpAddr::V6(_) => {
                Err("A Tuya device address must be an IPv4 address or a host name.".into())
            }
        };
    }
    if host.contains(':') {
        return Err("A Tuya device address must not include a port.".into());
    }
    let name = host.to_ascii_lowercase();
    let label_ok = |label: &str| {
        !label.is_empty()
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    let local = LOCAL_DOMAINS
        .iter()
        .any(|domain| name == *domain || name.ends_with(&format!(".{domain}")));
    if name.split('.').all(label_ok) && local {
        Ok(name)
    } else {
        Err("A Tuya device address must be on the local network.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "bf00000000000000test";
    const KEY: &str = "0123456789abcdef";

    fn load(value: serde_json::Value) -> Result<Settings, String> {
        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    fn id(text: &str) -> DeviceId {
        text.parse().expect("an id")
    }

    #[test]
    fn nothing_is_required_so_it_starts_and_listens() {
        let settings = load(serde_json::json!({})).expect("valid");
        assert!(settings.known().is_empty());
        assert_eq!(settings.poll().as_secs(), 60);
        let schema = serde_json::to_value(schemars::schema_for!(Settings)).expect("a schema");
        assert_eq!(schema.get("required"), None, "{schema:#}");
    }

    #[test]
    fn keys_are_write_only_and_never_printed() {
        let schema = serde_json::to_value(schemars::schema_for!(Settings)).expect("a schema");
        // On the setting itself, which is where the core looks to keep it in secrets.toml.
        assert_eq!(
            schema["properties"]["keys"]["writeOnly"],
            serde_json::json!(true),
            "{schema:#}"
        );
        let settings = load(serde_json::json!({ "keys": { ID: KEY } })).expect("valid");
        assert!(!format!("{settings:?}").contains(KEY));
        let known = settings.known();
        let key = known[&id(ID)].key.clone().expect("given").expect("good");
        assert_eq!(key.expose(), KEY.as_bytes());
    }

    #[test]
    fn a_bad_key_waits_with_a_reason_that_doesnt_quote_it() {
        let settings = load(serde_json::json!({
            "keys": { ID: "short-secret", "bf11111111111111good": KEY }
        }))
        .expect("one bad key doesn't sink the rest");
        let known = settings.known();
        let why = known[&id(ID)].key.clone().expect("given").expect_err("bad");
        assert!(!why.contains("short-secret"), "{why}");
        assert!(why.contains("16"), "{why}");
        assert!(
            known[&id("bf11111111111111good")]
                .key
                .clone()
                .expect("given")
                .is_ok()
        );
        let number =
            load(serde_json::json!({ "keys": { ID: 1234567890123456u64 } })).expect("still loads");
        let why = number.known()[&id(ID)]
            .key
            .clone()
            .expect("given")
            .expect_err("bad");
        assert!(!why.contains("1234567890123456"), "{why}");
    }

    #[test]
    fn an_entry_whose_name_isnt_an_id_is_skipped() {
        let settings = load(serde_json::json!({ "keys": { KEY: ID, "a b": KEY } })).expect("valid");
        // A 16-character key is a plausible id; what matters is that nothing crashes and
        // nothing is echoed. A name with a space is no id.
        assert!(!settings.keys.contains_key(&DeviceId("a b".into())));
    }

    #[test]
    fn an_address_has_to_be_on_the_local_network() {
        for host in ["192.168.1.30", "10.0.0.5", "sensor.home.arpa"] {
            let settings = load(serde_json::json!({ "hosts": { ID: host } }))
                .unwrap_or_else(|error| panic!("{host}: {error}"));
            assert_eq!(settings.known()[&id(ID)].host.as_deref(), Some(host));
        }
        for host in [
            "8.8.8.8",
            "tuya.example.com",
            "plug",
            "192.168.1.30:6668",
            "fd00::1",
        ] {
            let settings = load(serde_json::json!({
                "hosts": { ID: host, "bf11111111111111good": "10.0.0.9" }
            }))
            .expect("one bad address doesn't stop the rest");
            let known = settings.known();
            assert_eq!(known[&id(ID)].host, None);
            let why = known[&id(ID)].problems.join(" ");
            assert!(!why.is_empty() && !why.contains(host), "{why}");
            assert_eq!(
                known[&id("bf11111111111111good")].host.as_deref(),
                Some("10.0.0.9")
            );
        }
    }

    #[test]
    fn the_settings_form_can_give_them_as_text() {
        let settings = load(serde_json::json!({
            "keys": format!("{ID}={KEY}"),
            "hosts": format!("{ID} = 192.168.1.30, bf11111111111111good=10.0.0.9"),
            "versions": format!("{ID}=3.5"),
        }))
        .expect("valid");
        let known = settings.known();
        assert_eq!(known.len(), 2);
        assert_eq!(known[&id(ID)].host.as_deref(), Some("192.168.1.30"));
        assert_eq!(known[&id(ID)].version, Some(Version::V35));
        assert!(matches!(known[&id(ID)].key, Some(Ok(_))));
        let settings = load(serde_json::json!({ "keys": KEY })).expect("skipped, not fatal");
        assert!(settings.known().is_empty());
    }

    #[test]
    fn a_key_in_text_may_contain_a_separator() {
        let tricky = "ab,cd;ef=gh-ij|k";
        assert_eq!(tricky.len(), 16);
        let settings = load(serde_json::json!({
            "keys": format!("{ID}={tricky}, bf11111111111111good={KEY};bf22222222222222short=abc"),
        }))
        .expect("valid");
        let known = settings.known();
        let key = known[&id(ID)].key.clone().expect("given").expect("good");
        assert_eq!(key.expose(), tricky.as_bytes());
        assert!(matches!(
            known[&id("bf11111111111111good")].key,
            Some(Ok(_))
        ));
        assert!(matches!(
            known[&id("bf22222222222222short")].key,
            Some(Err(_))
        ));
    }

    #[test]
    fn versions_are_the_three_spoken() {
        let settings = load(serde_json::json!({ "versions": { ID: "3.4" } })).expect("valid");
        assert_eq!(settings.known()[&id(ID)].version, Some(Version::V34));
        let settings = load(serde_json::json!({ "versions": { ID: "3.1" } })).expect("loads");
        let known = settings.known();
        assert_eq!(known[&id(ID)].version, None);
        assert_eq!(known[&id(ID)].problems.len(), 1);
    }

    #[test]
    fn polling_stays_between_10_seconds_and_an_hour() {
        assert!(load(serde_json::json!({ "poll_seconds": 9 })).is_err());
        assert!(load(serde_json::json!({ "poll_seconds": 3601 })).is_err());
        assert_eq!(
            load(serde_json::json!({ "poll_seconds": 30 }))
                .expect("valid")
                .poll()
                .as_secs(),
            30
        );
    }
}
