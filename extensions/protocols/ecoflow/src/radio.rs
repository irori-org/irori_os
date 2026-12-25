//! The machine's own Bluetooth adapter, through btleplug: BlueZ over D-Bus on Linux,
//! CoreBluetooth on macOS. It listens for EcoFlow adverts for as long as the extension runs, and
//! connects to the stations heard.

use std::pin::Pin;
use std::time::Duration;

use btleplug::api::{
    Central as _, CentralEvent, Characteristic, Manager as _, Peripheral as _, ScanFilter,
    ValueNotification, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures_util::{Stream, StreamExt as _};
use tokio::sync::mpsc;

use crate::link::PROFILES;
use crate::model::{COMPANY, serial_of};

const CONNECT_WITHIN: Duration = Duration::from_secs(20);
const DISCONNECT_WITHIN: Duration = Duration::from_secs(3);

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
}

/// How long until an adapter that failed is tried again.
const AGAIN: Duration = Duration::from_secs(60);

/// [`listen`], again and again.
pub async fn keep_listening(number: usize, out: mpsc::Sender<Radio>) {
    while let Err(why) = listen(number, out.clone()).await {
        if out.send(Radio::Failed(why)).await.is_err() {
            return;
        }
        tokio::time::sleep(AGAIN).await;
    }
}

/// Listens with adapter number `number` until `out` closes. An `Err` says why Bluetooth can't be
/// used, in words for a person.
async fn listen(number: usize, out: mpsc::Sender<Radio>) -> Result<(), String> {
    let adapter = open(number).await?;
    let mut events = adapter
        .events()
        .await
        .map_err(|error| format!("the Bluetooth adapter cannot be monitored: {error}"))?;
    adapter
        .start_scan(ScanFilter::default())
        .await
        .map_err(|error| format!("the Bluetooth adapter cannot scan: {error}"))?;
    if out.send(Radio::Listening).await.is_err() {
        return Ok(());
    }
    while let Some(event) = events.next().await {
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
            },
            rssi,
        };
        match out.try_send(heard) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
            Err(mpsc::error::TrySendError::Closed(_)) => return Ok(()),
        }
    }
    Err("the Bluetooth adapter stopped scanning".into())
}

async fn open(number: usize) -> Result<Adapter, String> {
    let unavailable = |error| format!("Bluetooth is not available: {error}");
    let manager = Manager::new().await.map_err(unavailable)?;
    let adapters = manager.adapters().await.map_err(unavailable)?;
    let count = adapters.len();
    adapters.into_iter().nth(number).ok_or_else(|| match count {
        0 => "no Bluetooth adapter found".to_owned(),
        _ => format!("there is no Bluetooth adapter number {number} (found {count})"),
    })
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
    /// Ends a connection that was being opened when it was no longer wanted.
    pub async fn abandon(&self) {
        disconnect(&self.peripheral).await;
    }

    pub async fn connect(&self) -> Result<Connection, String> {
        // Many adapters can't open a connection while they scan.
        let _ = self.adapter.stop_scan().await;
        let connected = tokio::time::timeout(CONNECT_WITHIN, self.open()).await;
        if let Err(error) = self.adapter.start_scan(ScanFilter::default()).await {
            tracing::warn!("the Bluetooth adapter does not scan again: {error}");
        }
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
        self.peripheral
            .write(&self.write, data, WriteType::WithResponse)
            .await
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
