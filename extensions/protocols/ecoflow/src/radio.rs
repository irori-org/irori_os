//! The machine's own Bluetooth adapter, through btleplug: BlueZ over D-Bus on Linux,
//! CoreBluetooth on macOS. It listens for EcoFlow adverts for as long as the extension runs, and
//! connects to the stations heard.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use btleplug::api::{
    Central as _, CentralEvent, CentralState, Characteristic, Manager as _, Peripheral as _,
    ScanFilter, ValueNotification, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures_util::{Stream, StreamExt as _};
use tokio::sync::{Mutex, Notify, mpsc};

use crate::link::PROFILES;
use crate::model::{COMPANY, serial_of};
use crate::settings::Serial;

const CONNECT_WITHIN: Duration = Duration::from_secs(20);
const DISCONNECT_WITHIN: Duration = Duration::from_secs(3);
/// For a station to confirm one write. BlueZ itself waits up to 30 seconds.
const SENT_WITHIN: Duration = Duration::from_secs(10);

/// What the adapter has to say.
#[derive(Debug)]
pub enum Radio {
    Listening,
    /// Why it can't be used.
    Failed(String),
    Heard {
        serial: String,
        nearby: Nearby,
        rssi: Option<i16>,
    },
}

/// A station the adapter heard, to connect to.
#[derive(Debug, Clone)]
pub struct Nearby {
    adapter: Adapter,
    peripheral: Peripheral,
    scan: Arc<Scan>,
}

/// The adapter's one scan, which opening a connection interrupts.
#[derive(Debug, Default)]
struct Scan {
    /// Held while a connection is opened: one at a time, since each stops the scan and starts it
    /// again.
    opening: Mutex<()>,
    /// The scan could not be started again, so [`listen`] hears nothing more.
    lost: Notify,
}

impl Scan {
    /// Starts the scan again after a connection interrupted it. If that fails, [`listen`] ends
    /// and is tried again.
    async fn resume(&self, adapter: &Adapter) {
        if let Err(error) = start_scan(adapter).await {
            tracing::warn!("the Bluetooth adapter does not scan again: {error}");
            self.lost.notify_one();
        }
    }
}

/// Starts the scan, also when one is running: BlueZ refuses a second one.
async fn start_scan(adapter: &Adapter) -> btleplug::Result<()> {
    let _ = adapter.stop_scan().await;
    adapter.start_scan(ScanFilter::default()).await
}

/// How long until an adapter that failed is tried again.
const AGAIN: Duration = Duration::from_secs(20);
/// For the adapter to say whether it's on.
const READY_WITHIN: Duration = Duration::from_secs(5);
const NOT_READY: &str = "Bluetooth is not ready on this machine. On a Mac, allow it for the app that runs Irori, in System Settings > Privacy & Security > Bluetooth";

/// [`listen`], again and again. `listed` are the stations to connect to.
pub async fn keep_listening(number: usize, listed: Vec<Serial>, out: mpsc::Sender<Radio>) {
    let scan = Arc::new(Scan::default());
    let mut left = Some(listed);
    while let Err(why) = listen(number, &mut left, &scan, out.clone()).await {
        if out.send(Radio::Failed(why)).await.is_err() {
            return;
        }
        tokio::time::sleep(AGAIN).await;
    }
}

/// Listens with adapter number `number` until `out` closes. An `Err` says why Bluetooth can't be
/// used, in words for a person. The first time, it frees the stations in `left`.
async fn listen(
    number: usize,
    left: &mut Option<Vec<Serial>>,
    scan: &Arc<Scan>,
    out: mpsc::Sender<Radio>,
) -> Result<(), String> {
    let adapter = {
        let opening = open(number);
        tokio::pin!(opening);
        match tokio::time::timeout(READY_WITHIN, &mut opening).await {
            Ok(adapter) => adapter?,
            // macOS is asking whether Irori may use Bluetooth, and answers once somebody did.
            Err(_) => {
                let _ = out.send(Radio::Failed(NOT_READY.to_owned())).await;
                opening.await?
            }
        }
    };
    // A scan can be started before this too. It hears nothing then, and doesn't say so.
    ready(&adapter.adapter_state().await)?;
    // Only before this run has connections of its own.
    if let Some(listed) = left.take() {
        free(&adapter, &listed).await;
    }
    let mut events = adapter
        .events()
        .await
        .map_err(|error| format!("the Bluetooth adapter cannot be monitored: {error}"))?;
    start_scan(&adapter)
        .await
        .map_err(|error| format!("the Bluetooth adapter cannot scan: {error}"))?;
    if out.send(Radio::Listening).await.is_err() {
        return Ok(());
    }
    tracing::info!("listening with this machine's Bluetooth adapter");
    let mut hears = false;
    loop {
        let event = tokio::select! {
            event = events.next() => event,
            () = scan.lost.notified() => None,
        };
        let Some(event) = event else {
            return Err("the Bluetooth adapter stopped scanning".into());
        };
        if let CentralEvent::StateUpdate(state) = &event {
            ready(&Ok(state.clone()))?;
        } else if !hears {
            hears = true;
            tracing::info!("the Bluetooth adapter hears devices nearby");
        }
        let CentralEvent::ManufacturerDataAdvertisement {
            id,
            manufacturer_data,
        } = event
        else {
            continue;
        };
        let Some(serial) = manufacturer_data.get(&COMPANY).and_then(|d| serial_of(d)) else {
            continue;
        };
        let Ok(peripheral) = adapter.peripheral(&id).await else {
            continue;
        };
        let rssi = match peripheral.properties().await {
            Ok(Some(properties)) => properties.rssi,
            _ => None,
        };
        let heard = Radio::Heard {
            serial: serial.to_owned(),
            nearby: Nearby {
                adapter: adapter.clone(),
                peripheral,
                scan: Arc::clone(scan),
            },
            rssi,
        };
        match out.try_send(heard) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
            Err(mpsc::error::TrySendError::Closed(_)) => return Ok(()),
        }
    }
}

/// Whether the adapter can be used as it is, or why not.
fn ready(state: &btleplug::Result<CentralState>) -> Result<(), String> {
    match state {
        Ok(CentralState::PoweredOn) => Ok(()),
        Ok(CentralState::PoweredOff) => Err("Bluetooth is off on this machine".to_owned()),
        Ok(CentralState::Unknown) => Err(NOT_READY.to_owned()),
        Err(error) => Err(format!("Bluetooth is not available: {error}")),
    }
}

/// Closes connections to the stations in `listed` that this machine still has from before. BlueZ
/// keeps the connection of a program that was killed, and a connected station doesn't advertise,
/// so it would never be found again.
async fn free(adapter: &Adapter, listed: &[Serial]) {
    for peripheral in adapter.peripherals().await.unwrap_or_default() {
        if !peripheral.is_connected().await.unwrap_or(false) {
            continue;
        }
        // BlueZ keeps the last advert of a device it knows.
        let Ok(Some(known)) = peripheral.properties().await else {
            continue;
        };
        let serial = known.manufacturer_data.get(&COMPANY);
        let serial = serial.and_then(|data| serial_of(data)?.parse::<Serial>().ok());
        if let Some(serial) = serial.filter(|serial| listed.contains(serial)) {
            tracing::info!(
                "closing an earlier Bluetooth connection to power station …{}",
                serial.short()
            );
            disconnect(&peripheral).await;
        }
    }
}

async fn open(number: usize) -> Result<Adapter, String> {
    let unavailable = |error| format!("Bluetooth is not available: {error}");
    let manager = Manager::new().await.map_err(unavailable)?;
    let adapters = manager.adapters().await.map_err(unavailable)?;
    let mut names = Vec::new();
    for adapter in &adapters {
        names.push(adapter.adapter_info().await.unwrap_or_default());
    }
    let count = adapters.len();
    pick(&names, number)
        .and_then(|at| adapters.into_iter().nth(at))
        .ok_or_else(|| match count {
            0 => "no Bluetooth adapter found".to_owned(),
            _ => format!("there is no Bluetooth adapter `hci{number}` (found {count})"),
        })
}

/// Which of the adapters called `names` is number `number`. BlueZ lists them in any order, as
/// `hci0 (…)`. The only adapter is also number 0, whatever its name: one that is plugged in again
/// can become `hci1`, and a Mac's has no number.
fn pick(names: &[String], number: usize) -> Option<usize> {
    let wanted = format!("hci{number}");
    names
        .iter()
        .position(|name| name.split_whitespace().next() == Some(&wanted))
        .or_else(|| (names.len() == 1 && (number == 0 || cfg!(target_os = "macos"))).then_some(0))
}

/// An open connection to a station.
pub struct Connection {
    peripheral: Peripheral,
    write: Characteristic,
    heard: Pin<Box<dyn Stream<Item = ValueNotification> + Send>>,
    notify: String,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection").finish_non_exhaustive()
    }
}

impl Nearby {
    /// Ends a connection that was being opened when it was no longer wanted. [`connect`] may have
    /// been dropped while the scan was off.
    ///
    /// [`connect`]: Self::connect
    pub async fn abandon(&self) {
        disconnect(&self.peripheral).await;
        // Whoever is opening a connection now starts the scan again afterwards.
        if let Ok(_one) = self.scan.opening.try_lock() {
            self.scan.resume(&self.adapter).await;
        }
    }

    pub async fn connect(&self) -> Result<Connection, String> {
        let _one = self.scan.opening.lock().await;
        // Many adapters can't open a connection while they scan.
        let _ = self.adapter.stop_scan().await;
        let connected = tokio::time::timeout(CONNECT_WITHIN, self.open()).await;
        self.scan.resume(&self.adapter).await;
        let connected = connected.unwrap_or_else(|_| Err("no response over Bluetooth".to_owned()));
        if connected.is_err() {
            disconnect(&self.peripheral).await;
        }
        connected
    }

    async fn open(&self) -> Result<Connection, String> {
        let peripheral = self.peripheral.clone();
        peripheral
            .connect()
            .await
            .map_err(|error| format!("cannot connect over Bluetooth: {error}"))?;
        peripheral
            .discover_services()
            .await
            .map_err(|error| format!("cannot read the Bluetooth services: {error}"))?;
        let has = peripheral.characteristics();
        let find = |uuid: &str| has.iter().find(|c| c.uuid.to_string() == uuid).cloned();
        let (write, notify) = PROFILES
            .iter()
            .find_map(|profile| Some((find(profile.write)?, find(profile.notify)?)))
            .ok_or("the device does not have the Bluetooth service of an EcoFlow")?;
        let heard = peripheral
            .notifications()
            .await
            .map_err(|error| format!("cannot receive over Bluetooth: {error}"))?;
        peripheral
            .subscribe(&notify)
            .await
            .map_err(|error| format!("cannot receive over Bluetooth: {error}"))?;
        Ok(Connection {
            peripheral,
            write,
            heard,
            notify: notify.uuid.to_string(),
        })
    }
}

impl Connection {
    pub async fn send(&mut self, data: &[u8]) -> Result<(), String> {
        let sent = self
            .peripheral
            .write(&self.write, data, WriteType::WithResponse);
        tokio::time::timeout(SENT_WITHIN, sent)
            .await
            .map_err(|_| "the power station did not respond over Bluetooth".to_owned())?
            .map_err(|error| format!("cannot send over Bluetooth: {error}"))
    }

    pub async fn receive(&mut self) -> Result<Vec<u8>, String> {
        while let Some(value) = self.heard.next().await {
            if value.uuid.to_string() == self.notify {
                return Ok(value.value);
            }
        }
        Err("the Bluetooth connection was lost".to_owned())
    }

    pub async fn close(&mut self) {
        disconnect(&self.peripheral).await;
    }
}

/// BlueZ keeps a connection after the program that opened it ends, which would keep every other
/// app out of the station.
async fn disconnect(peripheral: &Peripheral) {
    let _ = tokio::time::timeout(DISCONNECT_WITHIN, peripheral.disconnect()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_adapter_is_picked_by_its_name_not_its_place() {
        let names = ["hci1 (usb:v1)", "hci0 (usb:v2)"].map(str::to_owned);
        assert_eq!(pick(&names, 0), Some(1));
        assert_eq!(pick(&names, 1), Some(0));
        assert_eq!(pick(&names, 2), None);
        // Not hci1 for hci10.
        assert_eq!(pick(&["hci10 (usb:v1)".to_owned(), String::new()], 1), None);
        assert_eq!(pick(&["hci1 (usb:v1)".to_owned()], 0), Some(0));
        assert_eq!(pick(&["CoreBluetooth".to_owned()], 0), Some(0));
        assert_eq!(pick(&[], 0), None);
    }

    /// A scan started without Bluetooth hears nothing and reports no error.
    #[test]
    fn an_adapter_that_cannot_listen_says_why() {
        assert_eq!(ready(&Ok(CentralState::PoweredOn)), Ok(()));
        let off = ready(&Ok(CentralState::PoweredOff)).expect_err("off");
        assert!(off.contains("off"), "{off}");
        let asking = ready(&Ok(CentralState::Unknown)).expect_err("not ready");
        assert!(asking.contains("System Settings"), "{asking}");
    }
}
