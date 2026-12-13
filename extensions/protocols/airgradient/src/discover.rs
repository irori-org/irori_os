//! Monitors found on the local network: each AirGradient monitor announces itself over mDNS as
//! `_airgradient._tcp`, with its serial number in the TXT record `serialno`.
//!
//! An announcement is anyone's word: any host on the network can announce any name, address,
//! port and TXT. So only what is needed is kept from one, each part bounded, and nothing in it is
//! trusted for more than where to ask. A monitor is still identified by the serial number it
//! gives in its own readings, and only a local address is ever asked.

use std::net::IpAddr;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use tokio::sync::mpsc;

/// The service AirGradient's firmware announces.
const SERVICE: &str = "_airgradient._tcp.local.";
/// An mDNS name is at most this long; a longer one isn't a real announcement.
const MAX_NAME_LEN: usize = 255;
/// A serial number is a dozen hex digits; anything much longer isn't one.
const MAX_SERIAL_LEN: usize = 64;
/// Addresses kept from one announcement.
const MAX_ADDRESSES: usize = 8;

/// What one announcement says, as far as it is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    /// The announced instance, e.g. `airgradient_0a1b2c3d4e5f._airgradient._tcp.local.`: what
    /// tells one announcer from another, so one that moves is followed.
    pub instance: String,
    pub addresses: Vec<IpAddr>,
    /// Only used by tests, which can't listen on port 80: a monitor is always asked on port 80.
    pub port: u16,
    /// The serial number it claims. Used only to leave alone a monitor that a known host
    /// already reads, never as its identity.
    pub serial: Option<String>,
}

impl Announcement {
    /// Bounds and checks what was announced, or `None` when it can't be one.
    pub fn new(
        instance: &str,
        addresses: impl Iterator<Item = IpAddr>,
        port: u16,
        serial: Option<&str>,
    ) -> Option<Self> {
        if instance.is_empty() || instance.len() > MAX_NAME_LEN {
            return None;
        }
        let addresses: Vec<IpAddr> = addresses
            .filter(|ip| !ip.is_unspecified())
            .take(MAX_ADDRESSES)
            .collect();
        if addresses.is_empty() {
            return None;
        }
        let serial = serial
            .map(str::trim)
            .filter(|serial| {
                !serial.is_empty()
                    && serial.len() <= MAX_SERIAL_LEN
                    && serial.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
            .map(str::to_owned);
        Some(Self {
            instance: instance.to_ascii_lowercase(),
            addresses,
            port,
            serial,
        })
    }
}

/// Starts listening for monitors, or says why it can't.
pub fn start(found: mpsc::Sender<Announcement>) -> Result<tokio::task::JoinHandle<()>, String> {
    let daemon = ServiceDaemon::new().map_err(|error| error.to_string())?;
    let browse = daemon.browse(SERVICE).map_err(|error| error.to_string())?;
    Ok(tokio::spawn(async move {
        // The daemon has to outlive the browse receiver.
        let _daemon = daemon;
        while let Ok(event) = browse.recv_async().await {
            // A monitor that stops announcing is left as it is: it's read until it stops
            // answering, and its entities and history stay. Only a resolved one is news.
            let ServiceEvent::ServiceResolved(service) = event else {
                continue;
            };
            let announcement = Announcement::new(
                service.get_fullname(),
                service
                    .get_addresses()
                    .iter()
                    .map(mdns_sd::ScopedIp::to_ip_addr),
                service.get_port(),
                service.get_property_val_str("serialno"),
            );
            if let Some(announcement) = announcement
                && found.send(announcement).await.is_err()
            {
                return;
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().expect("an address")
    }

    #[test]
    fn an_announcement_keeps_its_name_addresses_and_serial() {
        let announced = Announcement::new(
            "AirGradient_0a1b2c3d4e5f._airgradient._tcp.local.",
            [ip("10.0.0.21"), ip("0.0.0.0")].into_iter(),
            80,
            Some("0a1b2c3d4e5f"),
        )
        .expect("an announcement");
        assert_eq!(
            announced.instance,
            "airgradient_0a1b2c3d4e5f._airgradient._tcp.local."
        );
        assert_eq!(announced.addresses, [ip("10.0.0.21")]);
        assert_eq!(announced.serial.as_deref(), Some("0a1b2c3d4e5f"));
    }

    #[test]
    fn what_cant_be_an_announcement_is_dropped_and_each_part_is_bounded() {
        let addresses = || [ip("10.0.0.21")].into_iter();
        assert!(Announcement::new("", addresses(), 80, None).is_none());
        assert!(Announcement::new(&"a".repeat(256), addresses(), 80, None).is_none());
        assert!(Announcement::new("x", [ip("0.0.0.0")].into_iter(), 80, None).is_none());
        let many = (1..=50).map(|last| IpAddr::from([10, 0, 0, last]));
        let announced = Announcement::new("x", many, 80, None).expect("an announcement");
        assert_eq!(announced.addresses.len(), MAX_ADDRESSES);
        for serial in ["", "  ", "not a serial", "../../etc", &"a".repeat(65)] {
            let announced =
                Announcement::new("x", addresses(), 80, Some(serial)).expect("an announcement");
            assert_eq!(announced.serial, None, "{serial:?}");
        }
    }
}
