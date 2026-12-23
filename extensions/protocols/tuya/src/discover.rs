//! Hearing devices. A Tuya device broadcasts who it is every few seconds: on UDP 6666 in the
//! clear (3.1 firmware), on 6667 encrypted with a key every device shares (3.3 and 3.4, and some
//! 3.5), and on 7000 (3.5). Listening sends nothing.
//!
//! A broadcast is not proof: anything on the network can send one. It only says where to try,
//! and a device is believed when it answers under its own local key.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use serde_json::Value;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::settings::DeviceId;
use crate::wire::{self, BROADCAST_KEY, From, Version};

/// The ports devices broadcast on.
pub const PORTS: [u16; 3] = [6666, 6667, 7000];

/// One device's broadcast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard {
    pub id: DeviceId,
    pub ip: Ipv4Addr,
    /// The version it says it speaks, when it's one this speaks.
    pub version: Option<Version>,
    /// The version it says, as it says it, for a log line when it's one this doesn't speak.
    pub said_version: Option<String>,
    /// Tuya's product key: the same for every device of one product.
    pub product_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discovery {
    Heard(Heard),
    /// A port couldn't be listened on: another program has it.
    Deaf {
        port: u16,
        why: String,
    },
}

/// Listens on every broadcast port until the receiver is gone.
pub fn start(out: mpsc::Sender<Discovery>) -> Vec<tokio::task::JoinHandle<()>> {
    PORTS
        .into_iter()
        .map(|port| {
            let out = out.clone();
            tokio::spawn(async move {
                let socket =
                    match UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))).await {
                        Ok(socket) => socket,
                        Err(error) => {
                            let _ = out
                                .send(Discovery::Deaf {
                                    port,
                                    why: error.kind().to_string(),
                                })
                                .await;
                            return;
                        }
                    };
                let mut buffer = vec![0u8; 4096];
                loop {
                    let Ok((read, from)) = socket.recv_from(&mut buffer).await else {
                        continue;
                    };
                    if let Some(heard) = decode(&buffer[..read], from.ip())
                        && out.send(Discovery::Heard(heard)).await.is_err()
                    {
                        return;
                    }
                }
            })
        })
        .collect()
}

/// A broadcast, in any of the three shapes. `None` for anything else.
pub fn decode(packet: &[u8], from: IpAddr) -> Option<Heard> {
    let json = if packet.starts_with(&wire::PREFIX_6699) {
        let (frame, _) =
            wire::decode(Version::V35, &BROADCAST_KEY, From::Device, packet).ok()??;
        frame.payload
    } else if packet.starts_with(&wire::PREFIX_55AA) {
        open_55aa(packet)?
    } else {
        return None;
    };
    let text = String::from_utf8_lossy(&json);
    let value: Value = serde_json::from_str(text.trim()).ok()?;
    let id: DeviceId = value.get("gwId")?.as_str()?.parse().ok()?;
    // Where the packet came from, never the address it claims: a forged broadcast can then only
    // point at its own sender. Loopback is refused: it would point Irori at its own host.
    let ip = match from {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped(),
    }
    .filter(|ip| !ip.is_loopback() && !ip.is_unspecified() && !ip.is_broadcast())?;
    let said_version = value
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(Heard {
        id,
        ip,
        version: said_version.as_deref().and_then(Version::parse),
        said_version,
        product_key: value
            .get("productKey")
            .and_then(Value::as_str)
            .filter(|key| key.len() <= 64 && key.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map(str::to_owned),
    })
}

/// A 55AA broadcast: clear on 6666, ECB under the broadcast key on 6667. The CRC is checked; a
/// return code, when there is one, is skipped.
fn open_55aa(packet: &[u8]) -> Option<Vec<u8>> {
    if packet.len() < 24 {
        return None;
    }
    let length = u32::from_be_bytes(packet[12..16].try_into().ok()?) as usize;
    let total = 16usize.checked_add(length)?;
    if length < 8 || packet.len() < total || packet[total - 4..total] != wire::SUFFIX_55AA {
        return None;
    }
    let body_end = total - 8;
    let crc = u32::from_be_bytes(packet[body_end..body_end + 4].try_into().ok()?);
    if wire::crc32(&packet[..body_end]) != crc {
        return None;
    }
    let body = &packet[16..body_end];
    for start in [4, 0] {
        let Some(rest) = body.get(start..) else {
            continue;
        };
        if rest.first() == Some(&b'{') {
            return Some(rest.to_vec());
        }
        if let Some(plain) = wire::ecb_decrypt(&BROADCAST_KEY, rest) {
            return Some(plain);
        }
    }
    None
}

/// A broadcast as a device of `version` sends it. For the fake and the tests.
#[cfg(test)]
pub fn broadcast(version: Version, id: &str, ip: &str, product_key: &str) -> Vec<u8> {
    let json = serde_json::json!({
        "ip": ip, "gwId": id, "active": 2, "ablilty": 0, "encrypt": true,
        "productKey": product_key, "version": version.as_str(),
    })
    .to_string();
    match version {
        Version::V35 => wire::encode_6699(
            &BROADCAST_KEY,
            0,
            wire::cmd::BROADCAST_LPV34,
            json.as_bytes(),
            wire::random_bytes(),
        ),
        _ => udp_55aa(&json),
    }
}

/// A 3.3 or 3.4 broadcast: a return code and the JSON under the broadcast key, without the
/// version header a 3.3 command would carry.
#[cfg(test)]
fn udp_55aa(json: &str) -> Vec<u8> {
    let mut body = 0u32.to_be_bytes().to_vec();
    body.extend_from_slice(&wire::ecb_encrypt(&BROADCAST_KEY, json.as_bytes()));
    let mut out = wire::PREFIX_55AA.to_vec();
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&wire::cmd::UDP_NEW.to_be_bytes());
    out.extend_from_slice(&u32::try_from(body.len() + 8).expect("small").to_be_bytes());
    out.extend_from_slice(&body);
    let crc = wire::crc32(&out);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&wire::SUFFIX_55AA);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "bf00000000000000test";

    #[test]
    fn every_kind_of_broadcast_is_heard() {
        for version in Version::ALL {
            let packet = broadcast(version, ID, "192.168.1.40", "keyabc123");
            let heard = decode(&packet, "192.168.1.40".parse().expect("ip")).expect("heard");
            assert_eq!(heard.id.as_str(), ID);
            assert_eq!(heard.version, Some(version));
            assert_eq!(heard.ip, Ipv4Addr::new(192, 168, 1, 40));
            assert_eq!(heard.product_key.as_deref(), Some("keyabc123"));
        }
    }

    #[test]
    fn the_address_is_where_the_packet_came_from_not_what_it_claims() {
        for claimed in ["8.8.8.8", "10.9.9.9", "127.0.0.1"] {
            let packet = broadcast(Version::V33, ID, claimed, "k");
            let heard = decode(&packet, "192.168.1.41".parse().expect("ip")).expect("heard");
            assert_eq!(heard.ip, Ipv4Addr::new(192, 168, 1, 41), "{claimed}");
        }
    }

    #[test]
    fn a_broadcast_from_this_host_is_ignored() {
        let packet = broadcast(Version::V34, ID, "192.168.1.40", "k");
        assert_eq!(decode(&packet, "127.0.0.1".parse().expect("ip")), None);
        assert_eq!(
            decode(&packet, "::ffff:127.0.0.1".parse().expect("ip")),
            None
        );
    }

    #[test]
    fn a_clear_31_broadcast_is_heard_too() {
        let json = format!(r#"{{"ip":"192.168.1.42","gwId":"{ID}","version":"3.1"}}"#);
        let mut body = 0u32.to_be_bytes().to_vec();
        body.extend_from_slice(json.as_bytes());
        let mut packet = wire::PREFIX_55AA.to_vec();
        packet.extend_from_slice(&0u32.to_be_bytes());
        packet.extend_from_slice(&wire::cmd::UDP_NEW.to_be_bytes());
        packet.extend_from_slice(&u32::try_from(body.len() + 8).expect("small").to_be_bytes());
        packet.extend_from_slice(&body);
        let crc = wire::crc32(&packet);
        packet.extend_from_slice(&crc.to_be_bytes());
        packet.extend_from_slice(&wire::SUFFIX_55AA);
        let heard = decode(&packet, "192.168.1.42".parse().expect("ip")).expect("heard");
        assert_eq!(heard.version, None);
        assert_eq!(heard.said_version.as_deref(), Some("3.1"));
    }

    #[test]
    fn noise_is_not_a_device() {
        assert_eq!(decode(b"hello", "192.168.1.1".parse().expect("ip")), None);
        let mut packet = broadcast(Version::V33, ID, "192.168.1.40", "k");
        let last = packet.len() - 6;
        packet[last] ^= 1;
        assert_eq!(decode(&packet, "192.168.1.1".parse().expect("ip")), None);
    }
}
