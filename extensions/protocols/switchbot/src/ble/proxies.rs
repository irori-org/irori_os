//! SwitchBot adverts heard through ESPHome Bluetooth proxies (`docs/specs/protocols.md` §5.7).
//!
//! A proxy sends what it hears to one listener, and the ESPHome extension is that listener for
//! the proxies the owner named. This asks it every couple of seconds for the SwitchBot adverts
//! heard since it last asked, and hands them over the way the machine's own radio does, with
//! which proxy heard each.

use std::collections::BTreeMap;
use std::time::Duration;

use irori_protocol::Asker;
use irori_protocol::types::ExtensionId;
use serde::Deserialize;
use tokio::sync::mpsc;

use super::advert::{COMPANY, COMPANY_HUMIDIFIER, COMPANY_OLD, SERVICE, SERVICE_OLD};
use super::{Advert, Radio};

/// How often to ask while there are proxies to listen through.
const EVERY: Duration = Duration::from_secs(2);
/// How often to ask while there are none, or ESPHome can't be asked: it isn't installed, isn't
/// running, or none of its proxies is named.
const IDLE: Duration = Duration::from_secs(60);

/// One ESPHome Bluetooth proxy.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Proxy {
    /// Its id in ESPHome (its MAC address).
    pub device: String,
    pub name: String,
    /// Its mDNS host, which joins it on the network map to the board ESPHome draws.
    #[serde(default)]
    pub host: Option<String>,
    pub online: bool,
}

#[derive(Debug, Deserialize)]
struct Answer {
    run: u64,
    cursor: u64,
    proxies: Vec<Proxy>,
    adverts: Vec<Heard>,
}

#[derive(Debug, Deserialize)]
struct Heard {
    address: String,
    proxy: String,
    rssi: i32,
    /// How long ago the proxy heard it.
    #[serde(default)]
    age_ms: u64,
    #[serde(default)]
    manufacturer: BTreeMap<String, String>,
    #[serde(default)]
    service: BTreeMap<String, String>,
}

/// Asks ESPHome what its proxies heard until `out` closes.
pub async fn keep_asking(asker: Asker, out: mpsc::Sender<Radio>) {
    keep_asking_every(asker, out, EVERY, IDLE).await;
}

/// [`keep_asking`], waiting `every` between asks while a proxy is online and `idle` otherwise.
async fn keep_asking_every(
    asker: Asker,
    out: mpsc::Sender<Radio>,
    every: Duration,
    idle: Duration,
) {
    let Ok(esphome) = ExtensionId::try_from("esphome") else {
        return;
    };
    let params = |run: u64, since: u64| {
        serde_json::json!({
            "run": run,
            "since": since,
            "manufacturers": [COMPANY, COMPANY_OLD, COMPANY_HUMIDIFIER],
            "services": [SERVICE, SERVICE_OLD],
        })
    };
    let (mut run, mut since) = (0, 0);
    // Why the last ask failed, so a lasting reason is logged once rather than every minute.
    let mut failing: Option<String> = None;
    // The proxies ESPHome last named, kept (offline) while it can't be asked, so the map still
    // draws the devices they heard hanging off them.
    let mut known: Vec<Proxy> = Vec::new();
    loop {
        let answer = asker
            .ask(&esphome, "bluetooth.adverts", params(run, since))
            .await
            .and_then(|value| {
                serde_json::from_value::<Answer>(value)
                    .map_err(|e| format!("unexpected response from ESPHome: {e}"))
            });
        let wait = match answer {
            Ok(answer) => {
                if failing.take().is_some() {
                    tracing::info!("ESPHome Bluetooth proxies are available again");
                }
                // Sending `run` lets ESPHome answer from the start after it restarts, so its
                // cursor is always the one to carry on from.
                since = answer.cursor;
                run = answer.run;
                let listening = answer.proxies.iter().any(|proxy| proxy.online);
                known.clone_from(&answer.proxies);
                if out.send(Radio::Proxies(answer.proxies)).await.is_err() {
                    return;
                }
                for heard in answer.adverts {
                    let Some(advert) = heard.advert() else {
                        continue;
                    };
                    let proxied = Radio::Proxied {
                        advert,
                        proxy: heard.proxy,
                        age: Duration::from_millis(heard.age_ms),
                    };
                    if out.send(proxied).await.is_err() {
                        return;
                    }
                }
                if listening { every } else { idle }
            }
            Err(why) => {
                if failing.as_ref() != Some(&why) {
                    // Expected when ESPHome isn't installed: not a warning.
                    tracing::info!("ESPHome Bluetooth proxies are unavailable: {why}");
                    failing = Some(why);
                }
                for proxy in &mut known {
                    proxy.online = false;
                }
                if out.send(Radio::Proxies(known.clone())).await.is_err() {
                    return;
                }
                idle
            }
        };
        tokio::time::sleep(wait).await;
    }
}

impl Heard {
    /// The advert as the radio would hand it over; `None` for one that doesn't read right.
    fn advert(&self) -> Option<Advert> {
        let address = mac(&self.address)?;
        let manufacturer = self
            .manufacturer
            .iter()
            .map(|(id, data)| Some((id.parse().ok()?, bytes(data)?)))
            .collect::<Option<_>>()?;
        let service = self
            .service
            .iter()
            .map(|(uuid, data)| Some((uuid.to_ascii_lowercase(), bytes(data)?)))
            .collect::<Option<_>>()?;
        Some(Advert {
            address: Some(address),
            manufacturer,
            service,
            rssi: Some(i16::try_from(self.rssi.clamp(-127, 20)).unwrap_or(-127)),
        })
    }
}

/// `AA:BB:CC:DD:EE:FF` as six bytes.
fn mac(text: &str) -> Option<[u8; 6]> {
    let parts: Vec<u8> = text
        .split(':')
        .map(|part| u8::from_str_radix(part, 16).ok())
        .collect::<Option<_>>()?;
    parts.try_into().ok()
}

fn bytes(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each ask carries the `run` and cursor of the answer before it; a failed ask leaves the
    /// proxies known, offline, rather than none; and asking carries on after it.
    #[tokio::test]
    async fn asking_carries_run_and_cursor_and_keeps_proxies_through_an_error() {
        use irori_protocol::host;
        let (ctx, host) = host::connect();
        let (out, mut heard) = mpsc::channel(16);
        let quick = Duration::from_millis(5);
        tokio::spawn(keep_asking_every(ctx.asker(), out, quick, quick));
        let mut ops = host.ops;
        let mut asked = Vec::new();
        let proxy = serde_json::json!({
            "device": "11:22:33:44:55:66", "name": "Hall proxy", "host": "hall-proxy.local", "online": true,
        });
        for answer in [
            Ok(serde_json::json!({
                "run": 7, "cursor": 3, "proxies": [proxy],
                "adverts": [{
                    "address": "02:00:00:00:00:01", "proxy": "11:22:33:44:55:66", "rssi": -70,
                    "age_ms": 1500, "manufacturer": { "2409": "0200" },
                }],
            })),
            Err("`esphome` isn't running".to_owned()),
            Ok(serde_json::json!({ "run": 8, "cursor": 1, "proxies": [], "adverts": [] })),
            Ok(serde_json::json!({ "run": 8, "cursor": 1, "proxies": [], "adverts": [] })),
        ] {
            let Some(host::Op::Ask(extension, method, params, reply)) = ops.recv().await else {
                panic!("an ask");
            };
            assert_eq!(
                (extension.as_str(), method.as_str()),
                ("esphome", "bluetooth.adverts")
            );
            asked.push((params["run"].clone(), params["since"].clone()));
            let _ = reply.send(answer);
        }
        assert_eq!(
            asked,
            [(0, 0), (7, 3), (7, 3), (8, 1)]
                .map(|(run, since)| (serde_json::json!(run), serde_json::json!(since)))
        );

        let Some(Radio::Proxies(first)) = heard.recv().await else {
            panic!("the proxies");
        };
        assert!(first[0].online);
        let Some(Radio::Proxied { proxy, age, .. }) = heard.recv().await else {
            panic!("an advert");
        };
        assert_eq!(
            (proxy.as_str(), age),
            ("11:22:33:44:55:66", Duration::from_millis(1500))
        );
        let Some(Radio::Proxies(after_error)) = heard.recv().await else {
            panic!("the proxies");
        };
        assert_eq!(after_error.len(), 1, "kept through the error");
        assert!(!after_error[0].online);
    }

    #[test]
    fn an_advert_from_esphome_reads_as_one_from_the_radio() {
        let heard: Heard = serde_json::from_value(serde_json::json!({
            "address": "02:00:00:00:00:01",
            "proxy": "11:22:33:44:55:66",
            "rssi": -72,
            "age_ms": 300,
            "manufacturer": { "2409": "02000000000110640596" },
            "service": { SERVICE: "6900e405962a" },
        }))
        .expect("reads");
        let advert = heard.advert().expect("an advert");
        assert_eq!(advert.mac().as_deref(), Some("020000000001"));
        assert_eq!(advert.rssi, Some(-72));
        assert_eq!(
            advert.service.get(SERVICE),
            Some(&vec![0x69, 0x00, 0xE4, 0x05, 0x96, 0x2A])
        );
        assert!(!advert.claims_another_address());

        let broken = Heard {
            address: "02:00".into(),
            ..heard
        };
        assert!(broken.advert().is_none());
        assert_eq!(bytes("0g"), None);
    }
}
