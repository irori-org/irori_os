//! The machine's Bluetooth adapter, through btleplug: BlueZ over D-Bus on Linux, CoreBluetooth
//! on macOS. It scans for as long as the extension runs and hands every SwitchBot advert over, and
//! connects to a device it heard when there is a command for it.

use std::collections::{BTreeMap, HashMap};

use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use btleplug::api::{
    Central as _, CentralEvent, Characteristic, Manager as _, Peripheral as _, ScanFilter,
    ValueNotification, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral, PeripheralId};
use futures_util::{Stream, StreamExt as _};
use tokio::sync::{OwnedMutexGuard, mpsc};
use tokio::time::Instant;

use super::link::{Air, Boxed, Connector, Link, Place, Places};
use super::{Advert, Radio};

/// Where a SwitchBot device takes commands, and where it answers them.
const COMMANDS: &str = "cba20002-224d-11e6-9fb8-0002a5d5c51b";
const ANSWERS: &str = "cba20003-224d-11e6-9fb8-0002a5d5c51b";

/// The longest one try at connecting may take. The caller's own limit is shorter; this one ends
/// a try nobody waits for any more.
const LONGEST_TRY: Duration = Duration::from_secs(12);

/// How long a try at connecting may keep another device waiting for the adapter. One in range
/// usually connects sooner.
const FAIR_TRY: Duration = Duration::from_secs(3);

/// The adapter that is scanning, and the SwitchBot devices it heard: what a connection needs. By
/// MAC address, because macOS knows a device only by an id of its own. Cheap to clone.
#[derive(Clone, Default)]
pub struct HostRadio {
    heard: Arc<Mutex<Heard>>,
    /// One connection is made at a time: an adapter does no better with two.
    air: Air,
    places: Places,
}

#[derive(Default)]
struct Heard {
    adapter: Option<Adapter>,
    devices: HashMap<String, PeripheralId>,
}

impl fmt::Debug for HostRadio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HostRadio")
    }
}

impl HostRadio {
    fn change<T>(&self, with: impl FnOnce(&mut Heard) -> T) -> T {
        with(&mut self.heard.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Connector for HostRadio {
    fn connect(&self, mac: &str) -> Boxed<'static, Result<Box<dyn Link>, String>> {
        let found =
            self.change(|heard| Some((heard.adapter.clone()?, heard.devices.get(mac).cloned()?)));
        let air = self.air.clone();
        let place = self.places.take(mac);
        Box::pin(async move {
            let (adapter, id) =
                found.ok_or("this machine's Bluetooth adapter has not received it")?;
            let place = place.await;
            let turn = air.take().await;
            // On a task of its own, so a try the caller gives up on still ends with the device
            // let go of: the link is dropped here when nobody takes it.
            let (mut done, link) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let _turn = turn;
                let opened =
                    HostLink::open(&adapter, &id, place, air.over(done.closed(), FAIR_TRY)).await;
                let _ = done.send(opened);
            });
            let link = link
                .await
                .map_err(|_| "the Bluetooth connection failed".to_owned())??;
            Ok(Box::new(link) as Box<dyn Link>)
        })
    }

    fn closed(&self) -> Boxed<'static, ()> {
        Box::pin(self.places.empty())
    }
}

struct HostLink {
    device: Peripheral,
    commands: Characteristic,
    answers: Pin<Box<dyn Stream<Item = ValueNotification> + Send>>,
    /// Disconnects when the link is dropped.
    _place: Place,
}

impl HostLink {
    /// Connects to the device `id`, unless `over` comes first.
    async fn open(
        adapter: &Adapter,
        id: &PeripheralId,
        place: OwnedMutexGuard<()>,
        over: impl Future<Output = ()>,
    ) -> Result<Self, String> {
        let until = Instant::now() + LONGEST_TRY;
        let mut failed = 0;
        let mut over = std::pin::pin!(over);
        while Instant::now() < until {
            // macOS forgets a device it disconnected from until its next advert.
            if let Ok(device) = adapter.peripheral(id).await {
                let opened = tokio::select! {
                    biased;
                    opened = tokio::time::timeout_at(until, Self::set_up(&device)) => opened.ok(),
                    () = &mut over => None,
                };
                match opened {
                    Some(Ok((commands, answers))) => {
                        let closing = device.clone();
                        return Ok(Self {
                            device,
                            commands,
                            answers,
                            _place: Place::new(place, async move { disconnect(&closing).await }),
                        });
                    }
                    Some(Err(error)) => {
                        tracing::debug!("a Bluetooth connection failed: {error}");
                        disconnect(&device).await;
                        // The first try at a device often fails on a busy radio, at once.
                        failed += 1;
                        if failed == 2 {
                            return Err("the Bluetooth connection failed".into());
                        }
                    }
                    None => {
                        disconnect(&device).await;
                        return Err("it did not respond".into());
                    }
                }
            }
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(250)) => {}
                () = &mut over => break,
            }
        }
        Err("this machine's Bluetooth adapter no longer receives it".into())
    }

    async fn set_up(
        device: &Peripheral,
    ) -> btleplug::Result<(
        Characteristic,
        Pin<Box<dyn Stream<Item = ValueNotification> + Send>>,
    )> {
        device.connect().await?;
        device.discover_services().await?;
        let characteristics = device.characteristics();
        let find = |uuid: &str| {
            characteristics
                .iter()
                .find(|characteristic| characteristic.uuid.to_string() == uuid)
                .cloned()
                .ok_or(btleplug::Error::NoSuchCharacteristic)
        };
        let (commands, answers) = (find(COMMANDS)?, find(ANSWERS)?);
        // Listening before subscribing, so the first answer isn't missed.
        let stream = device.notifications().await?;
        device.subscribe(&answers).await?;
        Ok((commands, stream))
    }
}

impl Link for HostLink {
    fn write(&mut self, frame: Vec<u8>) -> Boxed<'_, Result<(), String>> {
        Box::pin(async move {
            self.device
                .write(&self.commands, &frame, WriteType::WithoutResponse)
                .await
                .map_err(|error| {
                    tracing::debug!("a Bluetooth write failed: {error}");
                    "the Bluetooth connection was lost".to_owned()
                })
        })
    }

    fn answer(&mut self) -> Boxed<'_, Option<Vec<u8>>> {
        Box::pin(async move {
            loop {
                let answer = self.answers.next().await?;
                if answer.uuid.to_string() == ANSWERS {
                    return Some(answer.value);
                }
            }
        })
    }
}

/// Disconnects, and waits until that is done, but never for long: the next connection to the
/// device waits for this.
async fn disconnect(device: &Peripheral) {
    let _ = tokio::time::timeout(Duration::from_secs(3), device.disconnect()).await;
}

/// Scans with adapter number `adapter` (Linux's `hciN`; the Mac has one) and sends each
/// SwitchBot advert to `out`, until `out` closes. An `Err` says why Bluetooth can't be used,
/// in words for a person.
///
/// While it scans, `radio` can connect to the devices heard.
pub async fn listen(
    adapter: usize,
    radio: &HostRadio,
    out: mpsc::Sender<Radio>,
) -> Result<(), String> {
    let scanned = scan(adapter, radio, out).await;
    radio.change(|heard| *heard = Heard::default());
    scanned
}

async fn scan(adapter: usize, radio: &HostRadio, out: mpsc::Sender<Radio>) -> Result<(), String> {
    let central = open(adapter).await?;
    radio.change(|heard| heard.adapter = Some(central.clone()));
    let mut events = central
        .events()
        .await
        .map_err(|error| format!("the Bluetooth adapter cannot be monitored: {error}"))?;
    central
        .start_scan(ScanFilter::default())
        .await
        .map_err(|error| format!("the Bluetooth adapter cannot scan: {error}"))?;
    if out.send(Radio::Listening).await.is_err() {
        return Ok(());
    }
    // Whether each device nearby is a SwitchBot, once known: most of what's heard is phones and
    // watches, and asking the radio about each of their updates is wasted work.
    let mut switchbot: HashMap<_, bool> = HashMap::new();
    while let Some(event) = events.next().await {
        let id = match event {
            CentralEvent::ManufacturerDataAdvertisement {
                id,
                manufacturer_data,
            } => {
                let says = Advert {
                    manufacturer: manufacturer_data.into_iter().collect(),
                    ..Advert::default()
                }
                .is_switchbot();
                if !remember(&mut switchbot, id.clone(), says) {
                    continue;
                }
                id
            }
            CentralEvent::ServiceDataAdvertisement { id, service_data } => {
                let says = Advert {
                    service: service_data
                        .into_iter()
                        .map(|(uuid, data)| (uuid.to_string(), data))
                        .collect(),
                    ..Advert::default()
                }
                .is_switchbot();
                if !remember(&mut switchbot, id.clone(), says) {
                    continue;
                }
                id
            }
            CentralEvent::DeviceDiscovered(id) | CentralEvent::DeviceUpdated(id) => {
                if switchbot.get(&id) == Some(&false) {
                    continue;
                }
                id
            }
            _ => continue,
        };
        let Ok(peripheral) = central.peripheral(&id).await else {
            continue;
        };
        let Ok(Some(properties)) = peripheral.properties().await else {
            continue;
        };
        let advert = Advert {
            address: Some(properties.address.into_inner()),
            manufacturer: properties.manufacturer_data.into_iter().collect(),
            service: properties
                .service_data
                .into_iter()
                .map(|(uuid, data)| (uuid.to_string(), data))
                .collect::<BTreeMap<_, _>>(),
            rssi: properties.rssi,
        };
        let is = advert.is_switchbot();
        remember(&mut switchbot, id.clone(), is);
        if !is {
            continue;
        }
        if let Some(mac) = advert.mac().filter(|_| !advert.claims_another_address()) {
            radio.change(|heard| {
                if heard.devices.len() > 4096 {
                    heard.devices.clear();
                }
                heard.devices.insert(mac, id);
            });
        }
        match out.try_send(Radio::Advert(advert)) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
            Err(mpsc::error::TrySendError::Closed(_)) => return Ok(()),
        }
    }
    Err("the Bluetooth adapter stopped scanning".into())
}

/// Notes whether device `id` is a SwitchBot, and answers whether it is. Once one is, it stays
/// one: a single advert without SwitchBot's data doesn't make it something else. Forgets
/// everything past a few thousand devices, since phones change their address often.
fn remember<K: std::hash::Hash + Eq>(known: &mut HashMap<K, bool>, id: K, is: bool) -> bool {
    if known.len() > 4096 {
        known.clear();
    }
    let entry = known.entry(id).or_insert(is);
    *entry |= is;
    *entry
}

async fn open(adapter: usize) -> Result<Adapter, String> {
    let manager = Manager::new()
        .await
        .map_err(|error| format!("Bluetooth is not available: {error}"))?;
    let adapters = manager
        .adapters()
        .await
        .map_err(|error| format!("Bluetooth is not available: {error}"))?;
    let count = adapters.len();
    adapters
        .into_iter()
        .nth(adapter)
        .ok_or_else(|| match count {
            0 => "no Bluetooth adapter found".to_owned(),
            _ => format!("there is no Bluetooth adapter number {adapter} (found {count})"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switchbot_stays_one_and_the_rest_are_skipped() {
        let mut known = HashMap::new();
        assert!(!remember(&mut known, "phone", false));
        assert!(remember(&mut known, "meter", true));
        // Its next advert carries only the other half of its data.
        assert!(remember(&mut known, "meter", false));
        // A device first heard without SwitchBot's data, then with it.
        assert!(remember(&mut known, "phone", true));
    }
}
