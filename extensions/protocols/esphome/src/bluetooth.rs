//! ESPHome boards as Bluetooth proxies (`docs/specs/protocols.md` §5.7): what the boards the
//! owner named hear, kept here and handed to the extensions that ask (`bluetooth.adverts`).
//!
//! A proxy sends its adverts to one listener only, so this extension, already connected to the
//! board, is that listener for every Bluetooth extension in Irori. It keeps the latest advert of
//! each device each proxy hears, with the data of its adverts and scan responses merged, and a
//! number that grows with every advert, so an asker gets only what's new since it last asked.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use irori_protocol::types::UniqueId;
use serde::Deserialize;
use serde_json::{Value, json};

/// Proxy feature: sends adverts raw, the only way since ESPHome 2025.8.
pub const RAW_ADVERTISEMENTS: u32 = 1 << 5;
/// Subscription flag asking for raw adverts.
pub const SUBSCRIBE_RAW: u32 = 1;

/// Most devices kept across all proxies; the one heard longest ago goes first.
const MAX_KEPT: usize = 2048;
/// A device unheard this long is forgotten.
const FORGET_AFTER: Duration = Duration::from_secs(300);
/// Most adverts in one answer; the next ask gets the rest.
const MAX_ANSWERED: usize = 1024;
/// Most company ids, and most service UUIDs, kept for one device. An advert and its scan response
/// arrive apart and are merged; past this, a device sending ever-new ids would grow its entry for
/// as long as it keeps advertising, so the entry is replaced by the latest advert instead.
const MAX_IDS: usize = 8;
/// Most company ids and service UUIDs an asker may filter by.
const MAX_FILTERS: usize = 64;

/// The method the asking extensions use.
pub const ADVERTS: &str = "bluetooth.adverts";

/// The proxies the owner named, by board name or Wi-Fi MAC address, in any case. Not by friendly
/// name: ready-made proxy firmware gives every unit the same one, and a match takes the board
/// from Home Assistant.
#[derive(Debug, Clone, Default)]
pub struct Wanted(std::sync::Arc<[String]>);

impl Wanted {
    pub fn new(names: &[String]) -> Self {
        Self(
            names
                .iter()
                .map(|name| plain(name))
                .filter(|name| !name.is_empty())
                .collect(),
        )
    }

    /// Whether the board with this name and Wi-Fi MAC address was named.
    pub fn wants(&self, name: &str, mac: &str) -> bool {
        let (name, mac) = (plain(name), plain(mac));
        self.0
            .iter()
            .any(|wanted| *wanted == name || *wanted == mac)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Lower case, and a MAC without its separators, so `AA:BB:..` and `aabb..` match.
fn plain(name: &str) -> String {
    let name = name.trim().to_ascii_lowercase();
    let bare: String = name.chars().filter(|c| !matches!(c, ':' | '-')).collect();
    if bare.len() == 12 && bare.chars().all(|c| c.is_ascii_hexdigit()) {
        bare
    } else {
        name
    }
}

/// One proxy, as the askers are told about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    pub name: String,
    /// Its mDNS host, as the network map joins nodes by.
    pub host: Option<String>,
    pub online: bool,
    /// Whether it can connect to devices, not only hear them.
    pub connects: bool,
}

/// Where to connect to a device: the proxy, and the device as that proxy hears it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub proxy: UniqueId,
    pub address: u64,
    /// Public or random, as the advert said. A connection needs the same.
    pub address_type: u32,
}

/// One device as one proxy last heard it.
#[derive(Debug)]
struct Entry {
    seq: u64,
    at: Instant,
    rssi: i32,
    address_type: u32,
    manufacturer: BTreeMap<u16, Vec<u8>>,
    service: BTreeMap<String, Vec<u8>>,
}

/// What the proxies heard.
#[derive(Debug)]
pub struct Ears {
    /// Tells askers this extension started again, so its numbering did too.
    run: u64,
    seq: u64,
    proxies: BTreeMap<UniqueId, Proxy>,
    heard: HashMap<(u64, UniqueId), Entry>,
}

impl Default for Ears {
    fn default() -> Self {
        let run = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |since| u64::try_from(since.as_millis()).unwrap_or(1));
        Self {
            run,
            seq: 0,
            proxies: BTreeMap::new(),
            heard: HashMap::new(),
        }
    }
}

impl Ears {
    /// A proxy connected and listening, or gone (`online` false).
    pub fn proxy(&mut self, device: UniqueId, proxy: Proxy) {
        self.proxies.insert(device, proxy);
    }

    /// For a proxy listened through, its mDNS host (empty when it has none): the network map
    /// joins it by that to the node the asking extension draws for it.
    pub fn host(&self, device: &UniqueId) -> Option<String> {
        self.proxies
            .get(device)
            .map(|proxy| proxy.host.clone().unwrap_or_default())
    }

    /// A proxy went away. What it heard stays until it's forgotten: the asker decides what
    /// "lately" means.
    pub fn gone(&mut self, device: &UniqueId) {
        if let Some(proxy) = self.proxies.get_mut(device) {
            proxy.online = false;
        }
    }

    /// Where to connect to the device at `at`: through `through`, or else through the proxy that
    /// hears it best. Only a proxy that heard it lately, since a connection needs the kind of
    /// address its adverts give.
    pub fn route(
        &mut self,
        at: &str,
        through: Option<&str>,
        now: Instant,
    ) -> Result<Route, String> {
        let address = address(at).ok_or("`address` must be written as AA:BB:CC:DD:EE:FF")?;
        self.forget(now);
        let mut heard = false;
        self.heard
            .iter()
            .filter(|((device, proxy), _)| {
                *device == address && through.is_none_or(|through| through == proxy.as_str())
            })
            .inspect(|_| heard = true)
            .filter(|((_, proxy), _)| {
                self.proxies
                    .get(proxy)
                    .is_some_and(|proxy| proxy.online && proxy.connects)
            })
            .max_by_key(|(_, entry)| entry.rssi)
            .map(|((_, proxy), entry)| Route {
                proxy: proxy.clone(),
                address,
                address_type: entry.address_type,
            })
            .ok_or_else(|| {
                if heard {
                    "no Bluetooth proxy that hears this device is online and allows connections"
                } else {
                    "no Bluetooth proxy hears this device"
                }
                .to_owned()
            })
    }

    /// Tells this run of the extension from another ([`crate::gatt::connection_id`]).
    pub fn run(&self) -> u64 {
        self.run
    }

    /// One advert, as `proxy` heard it.
    pub fn hear(
        &mut self,
        proxy: &UniqueId,
        address: u64,
        address_type: u32,
        rssi: i32,
        data: &[u8],
        now: Instant,
    ) {
        let (manufacturer, service) = parse(data);
        if manufacturer.is_empty() && service.is_empty() {
            return; // nothing any asker can filter for
        }
        let key = (address, proxy.clone());
        if !self.heard.contains_key(&key) && self.heard.len() >= MAX_KEPT {
            self.forget(now);
            if self.heard.len() >= MAX_KEPT {
                let oldest = self
                    .heard
                    .iter()
                    .min_by_key(|(_, entry)| entry.at)
                    .map(|(key, _)| key.clone());
                if let Some(oldest) = oldest {
                    self.heard.remove(&oldest);
                }
            }
        }
        self.seq += 1;
        let entry = self.heard.entry(key).or_insert_with(|| Entry {
            seq: 0,
            at: now,
            rssi,
            address_type,
            manufacturer: BTreeMap::new(),
            service: BTreeMap::new(),
        });
        entry.seq = self.seq;
        entry.at = now;
        entry.rssi = rssi;
        entry.address_type = address_type;
        fn new_ids<K: Ord>(kept: &BTreeMap<K, Vec<u8>>, heard: &BTreeMap<K, Vec<u8>>) -> usize {
            heard.keys().filter(|id| !kept.contains_key(*id)).count()
        }
        if entry.manufacturer.len() + new_ids(&entry.manufacturer, &manufacturer) > MAX_IDS
            || entry.service.len() + new_ids(&entry.service, &service) > MAX_IDS
        {
            entry.manufacturer.clear();
            entry.service.clear();
        }
        entry
            .manufacturer
            .extend(manufacturer.into_iter().take(MAX_IDS));
        entry.service.extend(service.into_iter().take(MAX_IDS));
    }

    fn forget(&mut self, now: Instant) {
        self.heard
            .retain(|_, entry| now.duration_since(entry.at) < FORGET_AFTER);
    }

    /// The answer to `bluetooth.adverts`.
    pub fn answer(&mut self, params: &Value, now: Instant) -> Result<Value, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Asked {
            /// The `run` the asker last saw; a different one means this extension restarted.
            #[serde(default)]
            run: Option<u64>,
            #[serde(default)]
            since: u64,
            #[serde(default)]
            manufacturers: Vec<u16>,
            #[serde(default)]
            services: Vec<String>,
        }
        let asked: Asked = serde_json::from_value(params.clone())
            .map_err(|e| format!("invalid `{ADVERTS}` parameters: {e}"))?;
        if asked.manufacturers.is_empty() && asked.services.is_empty() {
            return Err(format!(
                "`{ADVERTS}` requires `manufacturers` or `services`"
            ));
        }
        if asked.manufacturers.len() + asked.services.len() > MAX_FILTERS {
            return Err(format!(
                "`{ADVERTS}` accepts at most {MAX_FILTERS} filter IDs"
            ));
        }
        let services: Vec<String> = asked
            .services
            .iter()
            .map(|uuid| uuid.to_ascii_lowercase())
            .collect();
        self.forget(now);
        // From another run's cursor, or one this run never reached, all of it.
        let since =
            if asked.run.is_some_and(|run| run != 0 && run != self.run) || asked.since > self.seq {
                0
            } else {
                asked.since
            };
        let mut news: Vec<(&(u64, UniqueId), &Entry)> = self
            .heard
            .iter()
            .filter(|(_, entry)| entry.seq > since)
            .filter(|(_, entry)| {
                asked
                    .manufacturers
                    .iter()
                    .any(|id| entry.manufacturer.contains_key(id))
                    || services.iter().any(|uuid| entry.service.contains_key(uuid))
            })
            .collect();
        news.sort_by_key(|(_, entry)| entry.seq);
        news.truncate(MAX_ANSWERED);
        // When cut short, carry on from the last one answered; else from everything heard.
        let cursor = if news.len() == MAX_ANSWERED {
            news.last().map_or(self.seq, |(_, entry)| entry.seq)
        } else {
            self.seq
        };
        let adverts: Vec<Value> = news
            .into_iter()
            .map(|((address, proxy), entry)| {
                json!({
                    "address": mac(*address),
                    "proxy": proxy.as_str(),
                    "rssi": entry.rssi,
                    "age_ms": u64::try_from(now.duration_since(entry.at).as_millis()).unwrap_or(u64::MAX),
                    "manufacturer": entry.manufacturer.iter()
                        .map(|(id, data)| (id.to_string(), Value::String(hex(data))))
                        .collect::<serde_json::Map<_, _>>(),
                    "service": entry.service.iter()
                        .map(|(uuid, data)| (uuid.clone(), Value::String(hex(data))))
                        .collect::<serde_json::Map<_, _>>(),
                })
            })
            .collect();
        let proxies: Vec<Value> = self
            .proxies
            .iter()
            .map(|(device, proxy)| {
                json!({
                    "device": device.as_str(),
                    "name": proxy.name,
                    "host": proxy.host,
                    "online": proxy.online,
                    "connects": proxy.connects,
                })
            })
            .collect();
        Ok(json!({
            "run": self.run,
            "cursor": cursor,
            "proxies": proxies,
            "adverts": adverts,
        }))
    }
}

/// A Bluetooth address as ESPHome sends it (the six bytes in the low 48 bits, first byte
/// highest), written `AA:BB:CC:DD:EE:FF`.
pub fn mac(address: u64) -> String {
    let bytes = address.to_be_bytes();
    bytes[2..]
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub fn hex(data: &[u8]) -> String {
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The bytes written as `hex`; `None` when it isn't hexadecimal.
pub fn bytes(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok())
        .collect()
}

/// The address written `AA:BB:CC:DD:EE:FF`, as ESPHome takes it.
pub fn address(text: &str) -> Option<u64> {
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() != 6 {
        return None;
    }
    parts.iter().try_fold(0, |sum, part| {
        let byte = bytes(part).filter(|byte| byte.len() == 1)?;
        Some(sum << 8 | u64::from(byte[0]))
    })
}

/// A 16- or 32-bit UUID written in full, on the Bluetooth base UUID.
pub fn short_uuid(short: u32) -> String {
    format!("{short:08x}-0000-1000-8000-00805f9b34fb")
}

/// The manufacturer and service data in an advert's raw bytes: AD structures, each a length, a
/// type and its data, the advert's and then its scan response's. Zeros after the last are
/// padding. A structure that runs past the end is left out.
#[allow(clippy::type_complexity)]
pub fn parse(data: &[u8]) -> (BTreeMap<u16, Vec<u8>>, BTreeMap<String, Vec<u8>>) {
    let mut manufacturer = BTreeMap::new();
    let mut service = BTreeMap::new();
    let mut at = 0;
    while at < data.len() {
        let length = usize::from(data[at]);
        if length == 0 {
            // Padding; a scan response may still follow at the second half.
            at += 1;
            continue;
        }
        let Some(structure) = data.get(at + 1..at + 1 + length) else {
            break;
        };
        at += 1 + length;
        let (kind, body) = (structure[0], &structure[1..]);
        match kind {
            0xFF if body.len() >= 2 => {
                manufacturer.insert(u16::from_le_bytes([body[0], body[1]]), body[2..].to_vec());
            }
            0x16 if body.len() >= 2 => {
                let short = u32::from(u16::from_le_bytes([body[0], body[1]]));
                service.insert(short_uuid(short), body[2..].to_vec());
            }
            0x20 if body.len() >= 4 => {
                let short = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                service.insert(short_uuid(short), body[4..].to_vec());
            }
            0x21 if body.len() >= 16 => {
                let mut uuid: Vec<u8> = body[..16].to_vec();
                uuid.reverse();
                let h = hex(&uuid);
                service.insert(
                    format!(
                        "{}-{}-{}-{}-{}",
                        &h[0..8],
                        &h[8..12],
                        &h[12..16],
                        &h[16..20],
                        &h[20..32]
                    ),
                    body[16..].to_vec(),
                );
            }
            _ => {}
        }
    }
    (manufacturer, service)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SWITCHBOT: &str = "0000fd3d-0000-1000-8000-00805f9b34fb";

    fn meter() -> Vec<u8> {
        crate::fake_device::meter_advert()
    }

    fn proxy(name: &str) -> UniqueId {
        UniqueId::try_from(name).expect("valid")
    }

    #[test]
    fn an_address_is_written_first_byte_first() {
        assert_eq!(mac(0x0000_1122_3344_5566), "11:22:33:44:55:66");
    }

    #[test]
    fn manufacturer_and_service_data_are_read_from_the_raw_bytes() {
        let (manufacturer, service) = parse(&meter());
        assert_eq!(
            manufacturer.get(&2409).map(Vec::len),
            Some(10),
            "{manufacturer:?}"
        );
        assert_eq!(
            service.get(SWITCHBOT),
            Some(&vec![0x69, 0x00, 0xE4, 0x05, 0x96, 0x2A])
        );
        // A structure cut off by the end is left out, and nothing panics.
        let (manufacturer, _) = parse(&[0x05, 0xFF, 0x69]);
        assert!(manufacturer.is_empty());
        // A 128-bit UUID is written the usual way round.
        let mut long = vec![0x13, 0x21];
        long.extend((0x00..0x10).rev());
        long.extend([0xAB, 0xCD]);
        let (_, service) = parse(&long);
        assert_eq!(
            service.get("00010203-0405-0607-0809-0a0b0c0d0e0f"),
            Some(&vec![0xAB, 0xCD])
        );
    }

    #[test]
    fn an_asker_gets_what_it_filters_for_and_only_what_is_new() {
        let now = Instant::now();
        let mut ears = Ears::default();
        ears.proxy(
            proxy("11:22:33:44:55:66"),
            Proxy {
                name: "Hall proxy".into(),
                host: Some("hall-proxy.local".into()),
                online: true,
                connects: true,
            },
        );
        let hall = proxy("11:22:33:44:55:66");
        ears.hear(&hall, 0x0000_0200_0000_0001, 1, -70, &meter(), now);
        // A phone: Apple's manufacturer data only.
        ears.hear(
            &hall,
            0x0000_0700_0000_0002,
            1,
            -50,
            &[0x04, 0xFF, 0x4C, 0x00, 0x10],
            now,
        );

        let asked = json!({ "manufacturers": [2409], "services": [SWITCHBOT] });
        let first = ears.answer(&asked, now).expect("answered");
        let adverts = first["adverts"].as_array().expect("a list");
        assert_eq!(adverts.len(), 1, "the phone stays here: {adverts:?}");
        assert_eq!(adverts[0]["address"], "02:00:00:00:00:01");
        assert_eq!(adverts[0]["proxy"], "11:22:33:44:55:66");
        assert_eq!(adverts[0]["rssi"], -70);
        assert_eq!(adverts[0]["service"][SWITCHBOT], "6900e405962a");
        assert_eq!(first["proxies"][0]["host"], "hall-proxy.local");

        // Nothing new since: nothing again.
        let again = ears
            .answer(
                &json!({ "since": first["cursor"], "manufacturers": [2409] }),
                now,
            )
            .expect("answered");
        assert_eq!(again["adverts"].as_array().map(Vec::len), Some(0));

        // Heard again, louder: it's news, once.
        ears.hear(&hall, 0x0000_0200_0000_0001, 1, -60, &meter(), now);
        let louder = ears
            .answer(
                &json!({ "since": first["cursor"], "manufacturers": [2409] }),
                now,
            )
            .expect("answered");
        assert_eq!(louder["adverts"][0]["rssi"], -60);

        // A `since` from an earlier run is a fresh start.
        let fresh = ears
            .answer(&json!({ "since": 1_000_000, "manufacturers": [2409] }), now)
            .expect("answered");
        assert_eq!(fresh["adverts"].as_array().map(Vec::len), Some(1));

        assert!(
            ears.answer(&json!({}), now).is_err(),
            "no filter, no answer"
        );
    }

    #[test]
    fn an_advert_and_its_scan_response_are_merged_and_old_ones_forgotten() {
        let now = Instant::now();
        let mut ears = Ears::default();
        let hall = proxy("11:22:33:44:55:66");
        let full = meter();
        // The advert alone, then the scan response alone.
        ears.hear(&hall, 1, 1, -70, &full[..17], now);
        ears.hear(&hall, 1, 1, -70, &full[17..], now);
        let answer = ears
            .answer(&json!({ "manufacturers": [2409] }), now)
            .expect("answered");
        assert!(answer["adverts"][0]["service"][SWITCHBOT].is_string());

        let later = now + FORGET_AFTER;
        let answer = ears
            .answer(&json!({ "manufacturers": [2409] }), later)
            .expect("answered");
        assert_eq!(answer["adverts"].as_array().map(Vec::len), Some(0));
    }

    /// More than one answer holds is given over two: the second carries on from the cursor of
    /// the first, and nothing is left out or given twice.
    #[test]
    fn a_long_answer_is_cut_and_carried_on_from_its_cursor() {
        let now = Instant::now();
        let mut ears = Ears::default();
        let hall = proxy("11:22:33:44:55:66");
        let count = MAX_ANSWERED + 6;
        for address in 0..count {
            ears.hear(&hall, address as u64, 1, -70, &meter(), now);
        }
        let asked = |since: &Value| json!({ "since": since, "manufacturers": [2409] });
        let first = ears.answer(&asked(&json!(0)), now).expect("answered");
        let second = ears
            .answer(&asked(&first["cursor"]), now)
            .expect("answered");
        let third = ears
            .answer(&asked(&second["cursor"]), now)
            .expect("answered");
        let addresses = |answer: &Value| -> Vec<String> {
            answer["adverts"]
                .as_array()
                .expect("a list")
                .iter()
                .map(|advert| advert["address"].as_str().expect("text").to_owned())
                .collect()
        };
        let (first, second) = (addresses(&first), addresses(&second));
        assert_eq!((first.len(), second.len()), (MAX_ANSWERED, 6));
        let all: std::collections::BTreeSet<_> = first.iter().chain(&second).collect();
        assert_eq!(all.len(), count, "none given twice");
        assert!(addresses(&third).is_empty());
    }

    /// Past `MAX_KEPT` devices, the one heard longest ago goes first.
    #[test]
    fn past_the_most_kept_the_one_heard_longest_ago_goes() {
        let start = Instant::now();
        let mut ears = Ears::default();
        let hall = proxy("11:22:33:44:55:66");
        for address in 0..MAX_KEPT {
            let at = start + Duration::from_millis(address as u64);
            ears.hear(&hall, address as u64, 1, -70, &meter(), at);
        }
        // The first one is heard again, so the second is now the oldest.
        let later = start + Duration::from_secs(10);
        ears.hear(&hall, 0, 1, -70, &meter(), later);
        ears.hear(&hall, 1_000_000, 1, -70, &meter(), later);
        assert_eq!(ears.heard.len(), MAX_KEPT);
        assert!(ears.heard.contains_key(&(0, hall.clone())));
        assert!(!ears.heard.contains_key(&(1, hall.clone())));
        assert!(ears.heard.contains_key(&(1_000_000, hall)));
    }

    /// A device sending ever-new company ids doesn't grow its entry past `MAX_IDS`.
    #[test]
    fn one_device_keeps_at_most_a_handful_of_ids() {
        let now = Instant::now();
        let mut ears = Ears::default();
        let hall = proxy("11:22:33:44:55:66");
        for company in 0..100u16 {
            let [low, high] = company.to_le_bytes();
            ears.hear(&hall, 1, 1, -70, &[0x04, 0xFF, low, high, 0x00], now);
            let entry = &ears.heard[&(1, hall.clone())];
            assert!(entry.manufacturer.len() <= MAX_IDS, "{company}");
            assert!(
                entry.manufacturer.contains_key(&company),
                "the latest is kept"
            );
        }
        // An advert and its scan response still merge.
        let full = meter();
        ears.hear(&hall, 2, 1, -70, &full[..17], now);
        ears.hear(&hall, 2, 1, -70, &full[17..], now);
        let entry = &ears.heard[&(2, hall)];
        assert!(entry.manufacturer.contains_key(&2409) && entry.service.contains_key(SWITCHBOT));
    }

    /// An asker that saw an earlier run gets everything, even when this run's numbers have
    /// already passed its cursor.
    #[test]
    fn an_asker_from_an_earlier_run_gets_everything() {
        let now = Instant::now();
        let mut ears = Ears::default();
        let hall = proxy("11:22:33:44:55:66");
        for address in 0..10 {
            ears.hear(&hall, address, 1, -70, &meter(), now);
        }
        let earlier = ears.run - 1;
        let answer = ears
            .answer(
                &json!({ "run": earlier, "since": 5, "manufacturers": [2409] }),
                now,
            )
            .expect("answered");
        assert_eq!(answer["adverts"].as_array().map(Vec::len), Some(10));
        let same = ears
            .answer(
                &json!({ "run": ears.run, "since": 5, "manufacturers": [2409] }),
                now,
            )
            .expect("answered");
        assert_eq!(same["adverts"].as_array().map(Vec::len), Some(5));
    }

    #[test]
    fn proxies_are_named_by_board_name_or_mac_not_friendly_name() {
        let wanted = Wanted::new(&["Hall-Proxy".into(), "aa:bb:cc:dd:ee:ff".into()]);
        assert!(wanted.wants("hall-proxy", "00:00:00:00:00:01"));
        assert!(wanted.wants("x", "AA-BB-CC-DD-EE-FF"));
        assert!(!wanted.wants("kitchen", "00:00:00:00:00:02"));
        // Every unit of the ready-made firmware shares its friendly name: not a way to name one.
        assert!(
            !Wanted::new(&["Bluetooth Proxy".into()]).wants("esp32-proxy-1", "00:00:00:00:00:03")
        );
        assert!(Wanted::new(&[" ".into()]).is_empty());
    }

    /// A connection goes through the online proxy that hears the device best, or the one asked
    /// for, with the kind of address the device advertises.
    #[test]
    fn a_connection_goes_through_the_proxy_that_hears_the_device_best() {
        let now = Instant::now();
        let mut ears = Ears::default();
        let device = 0x0200_0000_0001;
        let at = "02:00:00:00:00:01";
        assert!(ears.route(at, None, now).is_err(), "nobody hears it");
        for (name, rssi, online, connects) in [
            ("hall", -80, true, true),
            ("attic", -60, true, true),
            ("listens-only", -40, true, false),
            ("away", -30, false, true),
        ] {
            ears.proxy(
                proxy(name),
                Proxy {
                    name: name.into(),
                    host: None,
                    online,
                    connects,
                },
            );
            ears.hear(&proxy(name), device, 1, rssi, &meter(), now);
        }
        let route = ears.route(at, None, now).expect("a route");
        assert_eq!(
            (route.proxy.as_str(), route.address, route.address_type),
            ("attic", device, 1)
        );
        let route = ears.route(at, Some("hall"), now).expect("a route");
        assert_eq!(route.proxy.as_str(), "hall");
        let why = ears.route(at, Some("away"), now).expect_err("offline");
        assert!(why.contains("online"), "{why}");
        assert!(ears.route("02:00", None, now).is_err());
        assert!(ears.route(at, None, now + FORGET_AFTER).is_err());
    }
}
