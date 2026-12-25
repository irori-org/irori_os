//! What a person can set. Irori draws the form from `config.schema.json`, which is generated from
//! this type: after a change here, run `UPDATE_SCHEMA=1 cargo test`.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, de::Error};

const HTTP: u16 = 80;
const MAX_MONITORS: usize = 32;

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// The local IPv4 address of each monitor, such as `192.168.1.40`. At most 32. A port can
    /// follow, as in `192.168.1.40:8080`; without one it is 80.
    #[serde(deserialize_with = "monitors")]
    #[schemars(with = "Vec<String>", length(max = 32))]
    pub monitors: Vec<SocketAddr>,
    /// Seconds between readings, 10 to 3600. Default: 60.
    #[serde(deserialize_with = "poll_seconds")]
    #[schemars(range(min = 10, max = 3600))]
    pub poll_seconds: Option<u32>,
}

impl Settings {
    pub fn poll(&self) -> Duration {
        Duration::from_secs(u64::from(self.poll_seconds.unwrap_or(60)))
    }
}

fn poll_seconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    let seconds = Option::<u32>::deserialize(deserializer)?;
    if seconds.is_some_and(|seconds| !(10..=3600).contains(&seconds)) {
        return Err(D::Error::custom("poll_seconds is between 10 and 3600"));
    }
    Ok(seconds)
}

fn monitors<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<SocketAddr>, D::Error> {
    let mut monitors = Vec::new();
    for text in Vec::<String>::deserialize(deserializer)? {
        let address = address(text.trim()).map_err(D::Error::custom)?;
        if !monitors.contains(&address) {
            monitors.push(address);
        }
    }
    if monitors.len() > MAX_MONITORS {
        return Err(D::Error::custom("monitors lists at most 32 addresses"));
    }
    Ok(monitors)
}

/// The manifest asks only for the local network (`lan = true`), so any other address is refused.
fn address(text: &str) -> Result<SocketAddr, &'static str> {
    let address = text
        .parse::<SocketAddr>()
        .or_else(|_| text.parse::<IpAddr>().map(|ip| SocketAddr::new(ip, HTTP)))
        .map_err(|_| "a monitor is an IPv4 address, with or without a port")?;
    match address.ip() {
        IpAddr::V4(ip) if ip.is_private() || ip.is_loopback() || ip.is_link_local() => Ok(address),
        IpAddr::V4(_) => Err("a monitor's address is not on the local network"),
        IpAddr::V6(_) => Err("a monitor is an IPv4 address, with or without a port"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Settings, String> {
        toml::from_str(text).map_err(|error| error.to_string())
    }

    #[test]
    fn an_address_may_have_a_port_and_is_listed_once() {
        let settings = parse(
            r#"monitors = ["10.0.0.21", " 10.0.0.21:80", "127.0.0.1:8081"]
               poll_seconds = 30"#,
        )
        .expect("valid");
        let monitors: Vec<String> = settings.monitors.iter().map(ToString::to_string).collect();
        assert_eq!(monitors, ["10.0.0.21:80", "127.0.0.1:8081"]);
        assert_eq!(settings.poll(), Duration::from_secs(30));
    }

    #[test]
    fn other_addresses_and_unknown_settings_are_refused() {
        // 192.0.2.10 is a documentation address and stands in for a public one.
        for text in [
            r#"monitors = ["192.0.2.10"]"#,
            r#"monitors = ["[::1]:80"]"#,
            r#"monitors = ["monitor.example.com"]"#,
            "poll_seconds = 1",
            "monitor = []",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_schema_file_is_up_to_date() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/config.schema.json");
        let schema = schemars::schema_for!(Settings);
        let text = serde_json::to_string_pretty(&schema).expect("a schema is JSON") + "\n";
        if std::env::var_os("UPDATE_SCHEMA").is_some() {
            std::fs::write(path, &text).expect("config.schema.json can be written");
        }
        let file = std::fs::read_to_string(path).unwrap_or_default();
        assert_eq!(file, text, "run `UPDATE_SCHEMA=1 cargo test`");
    }
}
