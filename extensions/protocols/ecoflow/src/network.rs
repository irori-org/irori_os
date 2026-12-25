//! The map of the stations (`docs/specs/protocols.md` §6.8): each hangs off Irori, or off the
//! ESPHome proxy it's reached through, over Bluetooth. A proxy is drawn by the host ESPHome draws
//! the board with, so the map joins the two (§5.7).

use std::collections::BTreeSet;

use irori_protocol::bluetooth::Proxy;
use irori_types::{
    LinkQuality, Network, NetworkLink, NetworkMedium, NetworkNode, NetworkRole, access_point_id,
};

use crate::settings::Serial;

const IRORI: &str = "irori";

/// A station that was connected to.
#[derive(Debug, Clone)]
pub struct Drawn<'a> {
    pub serial: &'a Serial,
    /// The proxy it's reached through, by its id in ESPHome.
    pub proxy: Option<&'a str>,
    /// In dBm, as its advert was last heard that way.
    pub rssi: Option<i32>,
}

fn proxy_node(device: &str) -> String {
    let own: String = device
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(50)
        .collect();
    format!("proxy:{own}")
}

pub fn draw(stations: &[Drawn<'_>], proxies: &[Proxy]) -> Network {
    let node = |id: &str, name: &str, role, medium| NetworkNode {
        id: id.to_owned(),
        name: name.to_owned(),
        role,
        medium,
        device_unique_id: None,
        detail: None,
        host: None,
    };
    let link = |from: &str, to: &str, medium| NetworkLink {
        from: from.to_owned(),
        to: to.to_owned(),
        medium: Some(medium),
        quality: None,
        reading: None,
        detail: None,
    };
    let mut nodes = vec![node(IRORI, "Irori", NetworkRole::Controller, None)];
    let mut links = Vec::new();
    let used: BTreeSet<&str> = stations.iter().filter_map(|s| s.proxy).collect();
    let used: Vec<&Proxy> = proxies
        .iter()
        .filter(|proxy| used.contains(proxy.device.as_str()))
        .collect();
    if !used.is_empty() {
        let wifi = access_point_id(None);
        nodes.push(NetworkNode {
            detail: Some("The home's Wi-Fi".to_owned()),
            ..node(
                &wifi,
                "Wi-Fi",
                NetworkRole::AccessPoint,
                Some(NetworkMedium::Wifi),
            )
        });
        links.push(link(&wifi, IRORI, NetworkMedium::Ip));
        for proxy in &used {
            let id = proxy_node(&proxy.device);
            nodes.push(NetworkNode {
                detail: Some("ESPHome Bluetooth proxy".to_owned()),
                host: proxy.host.clone(),
                ..node(
                    &id,
                    &proxy.name,
                    NetworkRole::BorderRouter,
                    Some(NetworkMedium::Wifi),
                )
            });
            links.push(link(&id, &wifi, NetworkMedium::Wifi));
        }
    }
    for station in stations {
        let id = station.serial.as_str();
        nodes.push(NetworkNode {
            device_unique_id: station.serial.unique_id(),
            ..node(
                id,
                station.serial.model().name(),
                NetworkRole::Device,
                Some(NetworkMedium::Bluetooth),
            )
        });
        let to = station
            .proxy
            .filter(|proxy| used.iter().any(|has| has.device == **proxy))
            .map_or_else(|| IRORI.to_owned(), proxy_node);
        links.push(NetworkLink {
            quality: station
                .rssi
                .map(|dbm| LinkQuality::from_rssi(i64::from(dbm))),
            reading: station.rssi.map(|dbm| format!("{dbm} dBm")),
            ..link(id, &to, NetworkMedium::Bluetooth)
        });
    }
    Network {
        name: Some("EcoFlow".to_owned()),
        detail: Some("Over Bluetooth".to_owned()),
        scanned_at: None,
        nodes,
        links,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_station_hangs_off_the_way_it_is_reached() {
        let near = Serial::try_from("R651TEST00000001").expect("a serial number");
        let far = Serial::try_from("R631TEST00000002").expect("a serial number");
        let proxy = Proxy {
            device: "02:00:00:00:00:AA".into(),
            name: "Hall proxy".into(),
            host: Some("hall-proxy.local".into()),
            online: true,
            connects: true,
        };
        let map = draw(
            &[
                Drawn {
                    serial: &near,
                    proxy: None,
                    rssi: Some(-60),
                },
                Drawn {
                    serial: &far,
                    proxy: Some("02:00:00:00:00:AA"),
                    rssi: None,
                },
            ],
            &[proxy],
        );
        map.validate().expect("a valid map");
        let to = |from: &str| {
            let link = map.links.iter().find(|link| link.from == from);
            link.expect("linked").to.clone()
        };
        assert_eq!(to("R651TEST00000001"), IRORI);
        assert_eq!(to("R631TEST00000002"), "proxy:02_00_00_00_00_AA");
        assert!(
            map.nodes
                .iter()
                .any(|n| n.host.as_deref() == Some("hall-proxy.local"))
        );
    }
}
