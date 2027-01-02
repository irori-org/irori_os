//! The map of the devices (`docs/specs/protocols.md` §6.8): each one on the home's network, straight
//! from Irori. A device does not say whether it is on Wi-Fi or on a cable, so the map does not
//! either. A box that holds several objects (a gateway for the whole home) is several devices here,
//! as it is in the rest of Irori.

use irori_types::{
    DeviceDescription, Network, NetworkLink, NetworkMedium, NetworkNode, NetworkRole,
};

const IRORI: &str = "irori";
/// The longest a node's name and id may be (§6.8).
const MAX_NAME: usize = 100;
const MAX_ID: usize = 64;

/// The map, from every device that has said what it is.
pub fn draw<'a>(devices: impl IntoIterator<Item = &'a DeviceDescription>) -> Network {
    let mut nodes = vec![NetworkNode {
        id: IRORI.to_owned(),
        name: "Irori".to_owned(),
        role: NetworkRole::Controller,
        medium: None,
        device_unique_id: None,
        detail: None,
        host: None,
    }];
    let mut links = Vec::new();
    for device in devices {
        let id = node_id(device.unique_id.as_str());
        nodes.push(NetworkNode {
            id: id.clone(),
            name: device.name.as_str().chars().take(MAX_NAME).collect(),
            role: NetworkRole::Device,
            medium: Some(NetworkMedium::Ip),
            device_unique_id: Some(device.unique_id.clone()),
            detail: None,
            host: None,
        });
        links.push(NetworkLink {
            from: id,
            to: IRORI.to_owned(),
            medium: Some(NetworkMedium::Ip),
            quality: None,
            reading: None,
            detail: None,
        });
    }
    Network {
        name: Some("ECHONET Lite".to_owned()),
        detail: Some("On the home's network".to_owned()),
        scanned_at: None,
        nodes,
        links,
    }
}

/// A node's id from its device's. The end is kept when it is too long: that is where the objects
/// of one box differ.
fn node_id(unique_id: &str) -> String {
    let own: Vec<char> = unique_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let most = MAX_ID - "node:".len();
    let end: String = own[own.len().saturating_sub(most)..].iter().collect();
    format!("node:{end}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_objects_of_one_box_stay_two_nodes_however_long_their_ids() {
        let device = |end: &str| {
            DeviceDescription::new(
                format!("{}-{end}", "f".repeat(80)).parse().expect("an id"),
                "Heater".parse().expect("a name"),
            )
        };
        let devices = [device("026b01"), device("026b02")];
        let map = draw(&devices);
        map.validate().expect("a map the core accepts");
        assert_eq!((map.nodes.len(), map.links.len()), (3, 2));
    }
}
