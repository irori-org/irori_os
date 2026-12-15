//! What the ECHONET Lite extension can be told, in `extensions/echonet.toml`. Nothing is needed:
//! left empty, devices are found by a multicast search on this network. No refusal ever repeats a
//! value.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};

/// How often devices are read, when the settings don't say.
pub const DEFAULT_POLL_SECONDS: u32 = 30;
/// The most known hosts.
pub const MAX_HOSTS: usize = 32;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// Discover devices on the local network with an ECHONET Lite multicast search. Default:
    /// on. When off, only `known_hosts` are queried.
    pub search: bool,
    /// IPv4 addresses of devices to query directly, in addition to the search. Maximum 32. Each
    /// must be a private, loopback or link-local address. Use this for devices on another subnet
    /// or VLAN, which the multicast search does not reach. Ports, host names, IPv6 addresses and
    /// public addresses are rejected.
    #[serde(deserialize_with = "known_hosts")]
    #[schemars(length(max = 32), extend("examples" = [["192.168.1.40", "192.168.1.41"]]))]
    pub known_hosts: Vec<Ipv4Addr>,
    /// IPv4 address of the local network interface used for the multicast search, for hosts with
    /// several interfaces. Must be a private or link-local address. Default: chosen by the
    /// operating system.
    #[serde(deserialize_with = "interface")]
    pub interface: Option<Ipv4Addr>,
    /// Polling interval for each device, in seconds. Range 10–3600. Default: 30.
    #[serde(deserialize_with = "poll_seconds")]
    #[schemars(range(min = 10, max = 3600))]
    pub poll_seconds: Option<u32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            search: true,
            known_hosts: Vec::new(),
            interface: None,
            poll_seconds: None,
        }
    }
}

impl Settings {
    pub fn poll(&self) -> Duration {
        Duration::from_secs(u64::from(self.poll_seconds.unwrap_or(DEFAULT_POLL_SECONDS)))
    }
}

fn poll_seconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    match Option::<u32>::deserialize(deserializer)? {
        Some(seconds) if !(10..=3600).contains(&seconds) => Err(serde::de::Error::custom(
            "poll_seconds must be between 10 and 3600",
        )),
        other => Ok(other),
    }
}

fn known_hosts<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Ipv4Addr>, D::Error> {
    let hosts = Vec::<String>::deserialize(deserializer)?;
    if hosts.len() > MAX_HOSTS {
        return Err(serde::de::Error::custom(format!(
            "known_hosts accepts at most {MAX_HOSTS} addresses"
        )));
    }
    let mut out = Vec::with_capacity(hosts.len());
    for host in hosts {
        let ip = lan_ipv4(&host)
            .map_err(|why| serde::de::Error::custom(format!("known host: {why}")))?;
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    Ok(out)
}

fn interface<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Ipv4Addr>, D::Error> {
    match Option::<String>::deserialize(deserializer)? {
        None => Ok(None),
        Some(text) if text.trim().is_empty() => Ok(None),
        Some(text) => match lan_ipv4(&text) {
            Ok(ip) if ip.is_loopback() => Err(serde::de::Error::custom(
                "interface must be an address on the local network, not a loopback address",
            )),
            Ok(ip) => Ok(Some(ip)),
            Err(why) => Err(serde::de::Error::custom(format!("interface: {why}"))),
        },
    }
}

/// The address, or the reason it is rejected.
fn lan_ipv4(text: &str) -> Result<Ipv4Addr, &'static str> {
    let text = text.trim();
    match text.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) if is_lan_ip(IpAddr::V4(ip)) => Ok(ip),
        Ok(IpAddr::V4(_)) => Err("not a local network address"),
        Ok(IpAddr::V6(_)) => {
            Err("must be an IPv4 address; ECHONET Lite devices are queried over IPv4")
        }
        Err(_) if text.contains(':') => Err("must not include a port"),
        Err(_) => Err("must be an IPv4 address"),
    }
}

/// Whether a frame from here may be read: a private, loopback or link-local address.
pub(crate) fn is_lan_ip(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => return false,
        },
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(value: serde_json::Value) -> Result<Settings, String> {
        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    #[test]
    fn empty_settings_search_this_network() {
        let settings = load(serde_json::json!({})).expect("empty settings are valid");
        assert!(settings.search);
        assert!(settings.known_hosts.is_empty());
        assert_eq!(settings.interface, None);
        assert_eq!(settings.poll().as_secs(), 30);
    }

    #[test]
    fn a_known_host_is_a_local_ipv4_address() {
        let settings = load(serde_json::json!({
            "known_hosts": ["192.168.1.40", " 10.0.30.7 ", "192.168.1.40"]
        }))
        .expect("valid");
        assert_eq!(settings.known_hosts.len(), 2);
        for host in [
            "8.8.8.8",
            "heater.local",
            "192.168.1.40:3610",
            "fd12::1",
            "",
        ] {
            let error = load(serde_json::json!({ "known_hosts": [host] }))
                .expect_err("the host should be refused");
            assert!(host.is_empty() || !error.contains(host), "{error}");
        }
        let many: Vec<String> = (1..=33).map(|n| format!("10.0.0.{n}")).collect();
        assert!(load(serde_json::json!({ "known_hosts": many })).is_err());
    }

    #[test]
    fn the_interface_is_a_local_address_of_this_machine() {
        let settings = load(serde_json::json!({ "interface": "192.168.1.10" })).expect("valid");
        assert_eq!(settings.interface, Some(Ipv4Addr::new(192, 168, 1, 10)));
        assert!(load(serde_json::json!({ "interface": "127.0.0.1" })).is_err());
        assert!(load(serde_json::json!({ "interface": "1.2.3.4" })).is_err());
        let blank = load(serde_json::json!({ "interface": "" })).expect("blank is unset");
        assert_eq!(blank.interface, None);
    }

    #[test]
    fn polling_stays_between_10_and_3600_seconds() {
        assert!(load(serde_json::json!({ "poll_seconds": 9 })).is_err());
        assert!(load(serde_json::json!({ "poll_seconds": 3601 })).is_err());
        let settings = load(serde_json::json!({ "poll_seconds": 60 })).expect("valid");
        assert_eq!(settings.poll().as_secs(), 60);
    }

    #[test]
    fn search_can_be_turned_off() {
        let settings =
            load(serde_json::json!({ "search": false, "known_hosts": ["192.168.1.40"] }))
                .expect("valid");
        assert!(!settings.search);
    }
}
