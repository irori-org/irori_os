//! The map of the devices (`docs/specs/protocols.md` §6.8). Through the cloud, Irori reaches
//! SwitchBot's servers over the internet, they reach each hub and each device on Wi-Fi of its
//! own, and a hub reaches the devices behind it over Bluetooth: a device that depends on a hub
//! hangs off it, so a hub going offline shows what goes with it. A device heard nearby is also
//! linked to Irori over Bluetooth, with its signal (the map draws this machine's Bluetooth radio
//! between them), and one heard through an ESPHome
//! Bluetooth proxy to that proxy. The proxy is drawn as the way into Bluetooth, on the home's
//! Wi-Fi, by the same host ESPHome draws the board with, so the map joins the two
//! (`docs/specs/protocols.md` §5.7).
//!
//! A device with several ways to Irori lists the one its last change came by first, and the map
//! sends its messages along that one.

use std::collections::BTreeSet;

use irori_types::{
    LinkQuality, Network, NetworkLink, NetworkMedium, NetworkNode, NetworkRole, UniqueId,
    access_point_id,
};

use crate::ble::Proxy;
use crate::cloud::Listed;
use crate::model::Family;

const IRORI: &str = "irori";
const CLOUD: &str = "cloud";

/// One device as the map needs it.
#[derive(Debug, Clone)]
pub struct Drawn<'a> {
    pub listed: &'a Listed,
    /// The account lists it, so the cloud reaches it.
    pub through_cloud: bool,
    /// Heard over Bluetooth lately: by whom (`None` is this machine's radio, else a proxy's id
    /// in ESPHome), with its signal in dBm when the radio said.
    pub heard: Vec<(Option<&'a str>, Option<i16>)>,
    /// The way its last change came.
    pub came: Option<&'a Came>,
}

/// The way a change reached Irori.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Came {
    /// Over Bluetooth, through this machine's radio (`None`) or a proxy, by its id in ESPHome.
    Air(Option<String>),
    Cloud,
}

/// A proxy's node id on this map.
fn proxy_node(device: &str) -> String {
    let own: String = device
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(50)
        .collect();
    format!("proxy:{own}")
}

/// Whether a device has only Bluetooth, so that SwitchBot's servers reach it through a hub or not
/// at all. Some locks also have Wi-Fi, so a lock isn't one.
fn only_bluetooth(device_type: &str) -> bool {
    matches!(
        Family::of(device_type),
        Some(
            Family::Meter { .. }
                | Family::Contact
                | Family::Motion
                | Family::Leak
                | Family::Bot
                | Family::Curtain
                | Family::RollerShade
                | Family::BlindTilt
        )
    )
}

/// The map. `cloud` is whether there's an account to reach devices through; `proxies` are the
/// ESPHome Bluetooth proxies there are.
pub fn draw<'a>(
    devices: impl IntoIterator<Item = Drawn<'a>>,
    cloud: bool,
    proxies: &[Proxy],
) -> Network {
    let devices: Vec<Drawn<'a>> = devices.into_iter().collect();
    let ids: BTreeSet<&str> = devices.iter().map(|d| d.listed.id.as_str()).collect();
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
    if cloud {
        nodes.push(node(
            CLOUD,
            "SwitchBot cloud",
            NetworkRole::Cloud,
            Some(NetworkMedium::Internet),
        ));
        links.push(link(CLOUD, IRORI, NetworkMedium::Internet));
    }
    // Only the proxies something was heard through, on the home's Wi-Fi like ESPHome draws them.
    let used: BTreeSet<&str> = devices
        .iter()
        .flat_map(|d| d.heard.iter().filter_map(|(via, _)| *via))
        .collect();
    let drawn: Vec<&Proxy> = proxies
        .iter()
        .filter(|proxy| used.contains(proxy.device.as_str()))
        .collect();
    if !drawn.is_empty() {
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
        for proxy in &drawn {
            let id = proxy_node(&proxy.device);
            nodes.push(NetworkNode {
                detail: Some(
                    if proxy.online {
                        "ESPHome Bluetooth proxy"
                    } else {
                        "ESPHome Bluetooth proxy, not connected"
                    }
                    .to_owned(),
                ),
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
    let drawn: BTreeSet<&str> = drawn.iter().map(|proxy| proxy.device.as_str()).collect();
    for device in &devices {
        let listed = device.listed;
        let Ok(unique_id) = UniqueId::try_from(listed.id.as_str()) else {
            continue;
        };
        // A hub not on the map (one Irori doesn't use) can't be linked to; the device hangs off
        // the cloud instead.
        let hub = listed.hub.as_deref().filter(|hub| ids.contains(hub));
        let through_cloud = cloud && device.through_cloud;
        let heard = !device.heard.is_empty();
        let medium = match (heard, hub, through_cloud) {
            (true, _, _) | (false, Some(_), true) | (false, _, false) => NetworkMedium::Bluetooth,
            (false, None, true) => NetworkMedium::Wifi,
        };
        nodes.push(NetworkNode {
            device_unique_id: Some(unique_id),
            detail: Some(listed.device_type.clone()),
            ..node(&listed.id, &listed.name, NetworkRole::Device, Some(medium))
        });
        // Each way to Irori, with what puts it before the others: whether the last change came by
        // it, then its signal.
        let mut ways: Vec<((bool, Option<i16>), NetworkLink)> = Vec::new();
        if through_cloud {
            let by_cloud = (device.came == Some(&Came::Cloud), None);
            match hub {
                Some(hub) => ways.push((by_cloud, link(&listed.id, hub, NetworkMedium::Bluetooth))),
                // It is read over Bluetooth, and has no Wi-Fi to reach the servers with.
                None if heard && only_bluetooth(&listed.device_type) => {}
                None => ways.push((by_cloud, link(&listed.id, CLOUD, NetworkMedium::Internet))),
            }
        }
        for (via, rssi) in &device.heard {
            let to = match via {
                None => IRORI.to_owned(),
                Some(proxy) if drawn.contains(proxy) => proxy_node(proxy),
                Some(_) => continue,
            };
            let last = matches!(device.came, Some(Came::Air(by)) if by.as_deref() == *via);
            let way = NetworkLink {
                quality: rssi.map(|dbm| LinkQuality::from_rssi(i64::from(dbm))),
                reading: rssi.map(|dbm| format!("{dbm} dBm")),
                ..link(&listed.id, &to, NetworkMedium::Bluetooth)
            };
            ways.push(((last, *rssi), way));
        }
        // Also when it was heard only through a proxy that is gone: a device on the map has a way
        // to Irori.
        if ways.is_empty() {
            links.push(link(&listed.id, IRORI, NetworkMedium::Bluetooth));
        }
        ways.sort_by_key(|(first, _)| std::cmp::Reverse(*first));
        links.extend(ways.into_iter().map(|(_, way)| way));
    }
    let heard = devices.iter().any(|d| !d.heard.is_empty());
    Network {
        name: Some("SwitchBot".to_owned()),
        detail: Some(
            match (cloud, heard) {
                (true, true) => "Through SwitchBot's cloud, and over Bluetooth nearby",
                (true, false) => "Through SwitchBot's cloud",
                (false, _) => "Over Bluetooth nearby",
            }
            .to_owned(),
        ),
        scanned_at: None,
        nodes,
        links,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(id: &str, hub: Option<&str>) -> Listed {
        Listed {
            id: id.to_owned(),
            name: id.to_owned(),
            device_type: "Meter".to_owned(),
            hub: hub.map(str::to_owned),
        }
    }

    fn through_cloud(listed: &Listed) -> Drawn<'_> {
        Drawn {
            listed,
            through_cloud: true,
            heard: Vec::new(),
            came: None,
        }
    }

    #[test]
    fn a_device_behind_a_hub_hangs_off_it_and_the_hub_off_the_cloud() {
        let devices = [listed("HUB1", None), listed("METER1", Some("HUB1"))];
        let map = draw(devices.iter().map(through_cloud), true, &[]);
        map.validate().expect("a map the core accepts");
        let hub = map.links.iter().find(|l| l.from == "HUB1").expect("linked");
        assert_eq!(
            (hub.to.as_str(), hub.medium),
            ("cloud", Some(NetworkMedium::Internet))
        );
        let meter = map
            .links
            .iter()
            .find(|l| l.from == "METER1")
            .expect("linked");
        assert_eq!(
            (meter.to.as_str(), meter.medium),
            ("HUB1", Some(NetworkMedium::Bluetooth))
        );
        let orphan = [listed("METER2", Some("GONE"))];
        draw(orphan.iter().map(through_cloud), true, &[])
            .validate()
            .expect("a device whose hub is not drawn hangs off the cloud");
    }

    #[test]
    fn a_device_heard_nearby_is_linked_to_irori_with_its_signal() {
        let meter = listed("METER1", None);
        let map = draw(
            [Drawn {
                listed: &meter,
                through_cloud: false,
                heard: vec![(None, Some(-61))],
                came: None,
            }],
            false,
            &[],
        );
        map.validate().expect("a map the core accepts");
        assert!(map.nodes.iter().all(|n| n.role != NetworkRole::Cloud));
        let link = &map.links[0];
        assert_eq!((link.from.as_str(), link.to.as_str()), ("METER1", "irori"));
        assert_eq!(link.reading.as_deref(), Some("-61 dBm"));
        assert!(link.quality.is_some());
    }

    #[test]
    fn a_sensor_heard_nearby_with_no_hub_is_not_linked_to_the_cloud() {
        let meter = Listed {
            device_type: "MeterPro".to_owned(),
            ..listed("METER1", None)
        };
        let plug = Listed {
            device_type: "Plug Mini (JP)".to_owned(),
            ..listed("PLUG1", None)
        };
        let near = |listed| Drawn {
            heard: vec![(None, Some(-61))],
            ..through_cloud(listed)
        };
        let map = draw([near(&meter), near(&plug)], true, &[]);
        map.validate().expect("a map the core accepts");
        let ways = |id: &str| -> Vec<&str> {
            map.links
                .iter()
                .filter(|l| l.from == id)
                .map(|l| l.to.as_str())
                .collect()
        };
        assert_eq!(ways("METER1"), ["irori"]);
        assert_eq!(ways("PLUG1"), ["irori", "cloud"], "a plug has Wi-Fi");
        let map = draw([through_cloud(&meter)], true, &[]);
        assert!(
            map.links
                .iter()
                .any(|l| l.from == "METER1" && l.to == "cloud"),
            "not heard, so the cloud is how it is read"
        );
    }

    #[test]
    fn the_way_the_last_change_came_is_listed_first_then_the_strongest() {
        let meter = listed("METER1", Some("HUB1"));
        let hub = listed("HUB1", None);
        let proxy = Proxy {
            device: "aa".into(),
            name: "Hall proxy".into(),
            host: None,
            online: true,
        };
        let first = |came: Option<Came>| {
            let near = Drawn {
                heard: vec![(None, Some(-80)), (Some("aa"), Some(-50))],
                came: came.as_ref(),
                ..through_cloud(&meter)
            };
            let map = draw(
                [through_cloud(&hub), near],
                true,
                std::slice::from_ref(&proxy),
            );
            map.validate().expect("a map the core accepts");
            let link = map.links.iter().find(|l| l.from == "METER1");
            link.expect("linked").to.clone()
        };
        assert_eq!(first(None), proxy_node("aa"));
        assert_eq!(first(Some(Came::Air(None))), "irori");
        assert_eq!(first(Some(Came::Air(Some("aa".into())))), proxy_node("aa"));
        assert_eq!(first(Some(Came::Cloud)), "HUB1");
    }

    #[test]
    fn a_device_heard_through_a_proxy_hangs_off_it_and_the_proxy_off_the_wifi() {
        let meter = listed("METER1", None);
        let proxies = [
            Proxy {
                device: "11:22:33:44:55:66".into(),
                name: "Hall proxy".into(),
                host: Some("hall-proxy.local".into()),
                online: true,
            },
            // Heard nothing: not drawn.
            Proxy {
                device: "11:22:33:44:55:77".into(),
                name: "Attic proxy".into(),
                host: None,
                online: true,
            },
        ];
        let map = draw(
            [Drawn {
                listed: &meter,
                through_cloud: false,
                heard: vec![(Some("11:22:33:44:55:66"), Some(-81)), (None, Some(-90))],
                came: None,
            }],
            false,
            &proxies,
        );
        map.validate().expect("a map the core accepts");
        let proxy = map
            .nodes
            .iter()
            .find(|n| n.role == NetworkRole::BorderRouter)
            .expect("the proxy is drawn");
        assert_eq!(proxy.host.as_deref(), Some("hall-proxy.local"));
        assert_eq!(
            map.nodes
                .iter()
                .filter(|n| n.role == NetworkRole::BorderRouter)
                .count(),
            1,
            "only the proxy that heard something"
        );
        let through = map
            .links
            .iter()
            .find(|l| l.from == "METER1" && l.to == proxy.id)
            .expect("the meter hangs off the proxy");
        assert_eq!(through.reading.as_deref(), Some("-81 dBm"));
        assert!(
            map.links
                .iter()
                .any(|l| l.from == "METER1" && l.to == "irori"),
            "and off Irori, which hears it too"
        );
        assert!(
            map.links
                .iter()
                .any(|l| l.from == proxy.id && l.to == access_point_id(None)),
            "the proxy is on the home's Wi-Fi"
        );
    }
}
