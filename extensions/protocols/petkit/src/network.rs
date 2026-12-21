//! The map of the devices (`docs/specs/protocols.md` §6.8): Irori reaches PetKit's servers over
//! the internet, and they reach each device on its own Wi-Fi, with the signal the device reports.

use irori_types::{
    LinkQuality, Network, NetworkLink, NetworkMedium, NetworkNode, NetworkRole, UniqueId,
};

use crate::cloud::Listed;

const IRORI: &str = "irori";
const CLOUD: &str = "cloud";

/// One device as the map needs it: what the account lists, and its Wi-Fi signal in dBm.
pub type Drawn<'a> = (&'a Listed, Option<f64>);

pub fn draw<'a>(devices: impl IntoIterator<Item = Drawn<'a>>) -> Network {
    let node = |id: &str, name: &str, role, medium| NetworkNode {
        id: id.to_owned(),
        name: name.to_owned(),
        role,
        medium,
        device_unique_id: None,
        detail: None,
        host: None,
    };
    let mut nodes = vec![
        node(IRORI, "Irori", NetworkRole::Controller, None),
        node(
            CLOUD,
            "PetKit cloud",
            NetworkRole::Cloud,
            Some(NetworkMedium::Internet),
        ),
    ];
    let mut links = vec![NetworkLink {
        from: CLOUD.to_owned(),
        to: IRORI.to_owned(),
        medium: Some(NetworkMedium::Internet),
        quality: None,
        reading: None,
        detail: None,
    }];
    for (listed, signal) in devices {
        let Ok(unique_id) = UniqueId::try_from(listed.id.as_str()) else {
            continue;
        };
        let id = format!("d{}", listed.id);
        nodes.push(NetworkNode {
            device_unique_id: Some(unique_id),
            detail: Some(crate::model::readable(&listed.device_type).to_owned()),
            ..node(
                &id,
                &listed.name,
                NetworkRole::Device,
                Some(NetworkMedium::Wifi),
            )
        });
        let dbm = signal.map(|dbm| dbm.round() as i64);
        links.push(NetworkLink {
            from: id,
            to: CLOUD.to_owned(),
            medium: Some(NetworkMedium::Wifi),
            quality: dbm.map(LinkQuality::from_rssi),
            reading: dbm.map(|dbm| format!("{dbm} dBm")),
            detail: None,
        });
    }
    Network {
        name: Some("PetKit".to_owned()),
        detail: Some("Via the PetKit cloud".to_owned()),
        scanned_at: None,
        nodes,
        links,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_device_hangs_off_the_cloud_with_its_signal() {
        let feeder = Listed {
            id: "10001".into(),
            name: "Feeder".into(),
            device_type: "feedermini".into(),
        };
        let map = draw([(&feeder, Some(-58.0))]);
        map.validate().expect("a map the core accepts");
        let link = map
            .links
            .iter()
            .find(|l| l.from == "d10001")
            .expect("linked");
        assert_eq!(link.to, "cloud");
        assert_eq!(link.reading.as_deref(), Some("-58 dBm"));
    }
}
