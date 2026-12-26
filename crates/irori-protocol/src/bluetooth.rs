//! Bluetooth through the ESPHome extension's proxies (`docs/specs/protocols.md` §5.7), for a
//! protocol whose devices the machine's own radio doesn't reach: [`Adverts`] is what the proxies
//! hear, and [`Proxied`] a connection through one of them. ESPHome holds the connection; this
//! asks it, and keeps the cursor that makes sure no notification is missed or read twice.
//!
//! The protocol's id must be in the `answers` of the ESPHome extension's manifest.

use std::collections::BTreeMap;
use std::time::Duration;

use irori_types::ExtensionId;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::Asker;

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
    /// Whether it can open connections. `false` from an ESPHome extension before 0.9.0, which
    /// couldn't.
    #[serde(default)]
    pub connects: bool,
}

/// What a proxy heard a device say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advert {
    /// `AA:BB:CC:DD:EE:FF`.
    pub address: String,
    /// The proxy, by [`Proxy::device`].
    pub proxy: String,
    /// In dBm.
    pub rssi: i32,
    /// How long ago the proxy heard it.
    pub age: Duration,
    /// By company id.
    pub manufacturer: BTreeMap<u16, Vec<u8>>,
    /// By UUID, in full, lower case.
    pub service: BTreeMap<String, Vec<u8>>,
}

/// Reads what the proxies hear, from some makers' devices. Ask every couple of seconds.
#[derive(Debug)]
pub struct Adverts {
    asker: Asker,
    manufacturers: Vec<u16>,
    services: Vec<String>,
    run: u64,
    cursor: u64,
}

impl Adverts {
    /// Adverts with manufacturer data from one of `manufacturers`, or service data for one of
    /// `services`.
    pub fn new(asker: Asker, manufacturers: &[u16], services: &[&str]) -> Self {
        Self {
            asker,
            manufacturers: manufacturers.to_vec(),
            services: services.iter().map(|uuid| (*uuid).to_owned()).collect(),
            run: 0,
            cursor: 0,
        }
    }

    /// The proxies there are, and what they heard since the last call. An error says why ESPHome
    /// can't be asked, e.g. that it isn't installed; the next call may work.
    pub async fn next(&mut self) -> Result<(Vec<Proxy>, Vec<Advert>), String> {
        #[derive(Deserialize)]
        struct Answer {
            run: u64,
            cursor: u64,
            proxies: Vec<Proxy>,
            adverts: Vec<Heard>,
        }
        #[derive(Deserialize)]
        struct Heard {
            address: String,
            proxy: String,
            rssi: i32,
            #[serde(default)]
            age_ms: u64,
            #[serde(default)]
            manufacturer: BTreeMap<String, String>,
            #[serde(default)]
            service: BTreeMap<String, String>,
        }
        let esphome = ExtensionId::try_from("esphome").map_err(|e| e.to_string())?;
        let params = json!({
            "run": self.run,
            "since": self.cursor,
            "manufacturers": self.manufacturers,
            "services": self.services,
        });
        let answer = self.asker.ask(&esphome, "bluetooth.adverts", params);
        let answer: Answer = read(answer.await?)?;
        // Sending `run` lets ESPHome answer from the start after it restarts, so its cursor is
        // always the one to carry on from.
        (self.run, self.cursor) = (answer.run, answer.cursor);
        let adverts = answer.adverts.into_iter().map(|heard| {
            let manufacturer = heard.manufacturer.iter();
            Ok(Advert {
                manufacturer: manufacturer
                    .map(|(id, data)| Ok((id.parse().map_err(|_| BAD_ADVERT)?, bytes(data)?)))
                    .collect::<Result<_, String>>()?,
                service: heard
                    .service
                    .iter()
                    .map(|(uuid, data)| Ok((uuid.to_ascii_lowercase(), bytes(data)?)))
                    .collect::<Result<_, String>>()?,
                address: heard.address,
                proxy: heard.proxy,
                rssi: heard.rssi,
                age: Duration::from_millis(heard.age_ms),
            })
        });
        // One that doesn't read right is left out; the rest are still news.
        let adverts = adverts.filter_map(|advert: Result<_, String>| advert.ok());
        Ok((answer.proxies, adverts.collect()))
    }
}

const BAD_ADVERT: &str = "unexpected response from ESPHome: a company id is not a number";

/// One characteristic of a connected device.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Characteristic {
    /// In full, lower case.
    pub uuid: String,
    /// The Bluetooth property bits: 0x02 read, 0x04 write without response, 0x08 write, 0x10
    /// notify, 0x20 indicate.
    pub properties: u32,
}

/// An open connection. Dropping it leaves it to ESPHome, which closes a connection nobody has
/// asked about for a minute; [`Proxied::disconnect`] closes it now.
#[derive(Debug, Clone)]
pub struct Proxied {
    asker: Asker,
    esphome: ExtensionId,
    connection: String,
    /// The proxy it goes through, by its id in ESPHome.
    pub proxy: String,
    pub mtu: u32,
    pub characteristics: Vec<Characteristic>,
}

/// Reads what one characteristic sends, in order.
#[derive(Debug)]
pub struct Notifications {
    of: Proxied,
    characteristic: String,
    cursor: u64,
}

impl Proxied {
    /// Connects to the device at `address` (`AA:BB:CC:DD:EE:FF`), through `proxy` or the one
    /// that hears it best. The proxy must have heard the device in the last few minutes.
    pub async fn connect(asker: Asker, address: &str, proxy: Option<&str>) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Opened {
            connection: String,
            proxy: String,
            mtu: u32,
            characteristics: Vec<Characteristic>,
        }
        let esphome = ExtensionId::try_from("esphome").map_err(|e| e.to_string())?;
        let mut params = json!({ "address": address });
        if let Some(proxy) = proxy {
            params["proxy"] = json!(proxy);
        }
        let opened = asker.ask(&esphome, "bluetooth.connect", params).await?;
        let opened: Opened = read(opened)?;
        Ok(Self {
            asker,
            esphome,
            connection: opened.connection,
            proxy: opened.proxy,
            mtu: opened.mtu,
            characteristics: opened.characteristics,
        })
    }

    /// Ends the connection this protocol has to `address` through `proxy`, also one still being
    /// opened. For after giving up on [`Proxied::connect`]: dropping its future doesn't stop
    /// ESPHome, which would hold the device for up to a minute.
    pub async fn abandon(asker: &Asker, address: &str, proxy: &str) -> Result<(), String> {
        let esphome = ExtensionId::try_from("esphome").map_err(|e| e.to_string())?;
        let params = json!({ "address": address, "proxy": proxy });
        asker
            .ask(&esphome, "bluetooth.disconnect", params)
            .await
            .map(|_| ())
    }

    pub fn has(&self, characteristic: &str) -> bool {
        self.characteristics
            .iter()
            .any(|has| has.uuid.eq_ignore_ascii_case(characteristic))
    }

    async fn ask(&self, method: &str, mut params: Value) -> Result<Value, String> {
        params["connection"] = json!(self.connection);
        self.asker.ask(&self.esphome, method, params).await
    }

    /// Writes `data`, at most 512 bytes. With `response`, returns once the device confirmed it.
    pub async fn write(
        &self,
        characteristic: &str,
        data: &[u8],
        response: bool,
    ) -> Result<(), String> {
        let params = json!({
            "characteristic": characteristic,
            "data": hex(data),
            "response": response,
        });
        self.ask("bluetooth.write", params).await.map(|_| ())
    }

    pub async fn read(&self, characteristic: &str) -> Result<Vec<u8>, String> {
        #[derive(Deserialize)]
        struct Read {
            data: String,
        }
        let params = json!({ "characteristic": characteristic });
        let answer: Read = read(self.ask("bluetooth.read", params).await?)?;
        bytes(&answer.data)
    }

    /// Subscribes to a characteristic. Once this returns, whatever the device sends is kept for
    /// [`Notifications::next`]. One reader for each characteristic.
    pub async fn subscribe(&self, characteristic: &str) -> Result<Notifications, String> {
        let mut notifications = Notifications {
            of: self.clone(),
            characteristic: characteristic.to_owned(),
            cursor: 0,
        };
        // The cursor stays at 0, so anything that came already is given again by the first read.
        notifications.ask(Duration::ZERO).await?;
        Ok(notifications)
    }

    pub async fn disconnect(&self) -> Result<(), String> {
        self.ask("bluetooth.disconnect", json!({}))
            .await
            .map(|_| ())
    }
}

#[derive(Debug, Deserialize)]
struct Values {
    cursor: u64,
    values: Vec<String>,
}

impl Notifications {
    async fn ask(&mut self, wait: Duration) -> Result<Values, String> {
        let params = json!({
            "characteristic": self.characteristic,
            "since": self.cursor,
            "wait_ms": u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
        });
        read(self.of.ask("bluetooth.notifications", params).await?)
    }

    /// What the device sent since the last call, waiting up to `wait` (at most 10 seconds) for
    /// something; empty when nothing came. An error means the connection is gone. Dropping the
    /// future loses nothing: the next call gets it.
    pub async fn next(&mut self, wait: Duration) -> Result<Vec<Vec<u8>>, String> {
        let answer = self.ask(wait).await?;
        let values = answer
            .values
            .iter()
            .map(|value| bytes(value))
            .collect::<Result<_, _>>()?;
        self.cursor = answer.cursor;
        Ok(values)
    }
}

fn read<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|e| format!("unexpected response from ESPHome: {e}"))
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn bytes(hex: &str) -> Result<Vec<u8>, String> {
    let digits: Option<Vec<u8>> = hex
        .chars()
        .map(|c| c.to_digit(16).and_then(|digit| u8::try_from(digit).ok()))
        .collect();
    digits
        .filter(|digits| digits.len().is_multiple_of(2))
        .map(|digits| {
            digits
                .chunks(2)
                .map(|pair| pair[0] << 4 | pair[1])
                .collect()
        })
        .ok_or_else(|| "unexpected response from ESPHome: data is not hexadecimal".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{self, Op};

    /// Every question names the connection, the cursor moves only past what was received, and a
    /// lost connection is an error.
    #[tokio::test]
    async fn a_conversation_with_a_device_through_a_proxy() {
        let (ctx, host) = host::connect();
        let mut ops = host.ops;
        let script = vec![
            Ok(json!({
                "connection": "p/1/1", "proxy": "p", "address": "02:00:00:00:00:01", "mtu": 517,
                "characteristics": [{ "uuid": "aa", "handle": 3, "properties": 16 }],
            })),
            Ok(json!({ "cursor": 1, "values": ["01"] })),
            Ok(json!({})),
            Ok(json!({ "cursor": 2, "values": ["01", "02ff"] })),
            Err("the device closed the connection".to_owned()),
            Ok(json!({})),
        ];
        let answering = tokio::spawn(async move {
            let mut asked = Vec::new();
            for answer in script {
                let Some(Op::Ask(extension, method, params, reply)) = ops.recv().await else {
                    panic!("an ask");
                };
                assert_eq!(extension.as_str(), "esphome");
                asked.push((method, params));
                let _ = reply.send(answer);
            }
            asked
        });
        let device = Proxied::connect(ctx.asker(), "02:00:00:00:00:01", None)
            .await
            .expect("connected");
        assert!(device.has("AA") && !device.has("bb"));
        let mut heard = device.subscribe("aa").await.expect("subscribed");
        device.write("bb", &[0x0A, 0xFF], true).await.expect("ok");
        let wait = Duration::from_secs(5);
        assert_eq!(heard.next(wait).await, Ok(vec![vec![1], vec![2, 255]]));
        assert!(heard.next(wait).await.is_err());
        Proxied::abandon(&ctx.asker(), "02:00:00:00:00:01", "p")
            .await
            .expect("ended");
        let asked = answering.await.expect("answered");
        assert_eq!(asked[0].1, json!({ "address": "02:00:00:00:00:01" }));
        assert_eq!(asked[2].1["data"], "0aff");
        assert_eq!(asked[3].1["since"], 0, "the first value is asked for again");
        assert_eq!(asked[4].1["since"], 2);
        assert_eq!(asked[5].0, "bluetooth.disconnect");
        assert_eq!(
            asked[5].1,
            json!({ "address": "02:00:00:00:00:01", "proxy": "p" })
        );
        assert!(asked[1..5].iter().all(|(_, p)| p["connection"] == "p/1/1"));
    }

    /// Each ask carries the `run` and cursor of the answer before it, a failed one changes
    /// neither, and an advert that doesn't read right costs only itself.
    #[tokio::test]
    async fn adverts_carry_on_from_the_last_answer() {
        let (ctx, host) = host::connect();
        let mut ops = host.ops;
        let script = vec![
            Ok(json!({
                "run": 7, "cursor": 3,
                "proxies": [{ "device": "p", "name": "Hall", "online": true }],
                "adverts": [
                    { "address": "02:00:00:00:00:01", "proxy": "p", "rssi": -70, "age_ms": 1500,
                      "manufacturer": { "46517": "0102" }, "service": { "AB": "03" } },
                    { "address": "02:00:00:00:00:02", "proxy": "p", "rssi": -70,
                      "manufacturer": { "46517": "0" } },
                ],
            })),
            Err("`esphome` isn't running".to_owned()),
            Ok(json!({ "run": 8, "cursor": 1, "proxies": [], "adverts": [] })),
            Ok(json!({ "run": 8, "cursor": 1, "proxies": [], "adverts": [] })),
        ];
        let answering = tokio::spawn(async move {
            let mut asked = Vec::new();
            for answer in script {
                let Some(Op::Ask(_, method, params, reply)) = ops.recv().await else {
                    panic!("an ask");
                };
                assert_eq!(method, "bluetooth.adverts");
                asked.push((params["run"].clone(), params["since"].clone()));
                let _ = reply.send(answer);
            }
            asked
        });
        let mut adverts = Adverts::new(ctx.asker(), &[0xB5B5], &[]);
        let (proxies, heard) = adverts.next().await.expect("answered");
        assert!(!proxies[0].connects, "an ESPHome from before connections");
        assert_eq!(heard.len(), 1);
        assert_eq!(heard[0].manufacturer[&0xB5B5], [1, 2]);
        assert_eq!(heard[0].service["ab"], [3]);
        assert_eq!(heard[0].age, Duration::from_millis(1500));
        assert!(adverts.next().await.is_err());
        for _ in 0..2 {
            adverts.next().await.expect("answered");
        }
        assert_eq!(
            answering.await.expect("answered"),
            [(0, 0), (7, 3), (7, 3), (8, 1)].map(|(run, since)| (json!(run), json!(since)))
        );
    }

    #[test]
    fn hexadecimal_goes_both_ways() {
        assert_eq!(bytes(&hex(&[0, 15, 255])), Ok(vec![0, 15, 255]));
        assert!(bytes("0").is_err() && bytes("0g").is_err() && bytes("é1").is_err());
    }
}
