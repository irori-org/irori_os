//! A Bluetooth connection to a station, whichever way it goes: from this machine's adapter, or
//! through an ESPHome proxy.

use std::time::Duration;

use irori_protocol::Asker;
use irori_protocol::bluetooth::{Notifications, Proxied};

use crate::radio::{self, Nearby};

/// The characteristics a station takes commands on and answers on. Stations have one of these.
#[derive(Debug)]
pub struct Profile {
    pub write: &'static str,
    pub notify: &'static str,
}

pub const PROFILES: [Profile; 2] = [
    Profile {
        write: "00000002-0000-1000-8000-00805f9b34fb",
        notify: "00000003-0000-1000-8000-00805f9b34fb",
    },
    Profile {
        write: "6e400002-b5a3-f393-e0a9-e50e24dcca9e",
        notify: "6e400003-b5a3-f393-e0a9-e50e24dcca9e",
    },
];

/// How long one question for notifications waits. ESPHome's longest.
const WAIT: Duration = Duration::from_secs(10);

/// How long ESPHome may take to confirm that a connection is closed. It may have stopped, and it
/// closes the connection either way.
const CLOSED_WITHIN: Duration = Duration::from_secs(1);

/// A way to a station.
#[derive(Debug, Clone)]
pub enum Route {
    Radio(Nearby),
    Proxy {
        /// Its id in ESPHome.
        proxy: String,
        /// The station's Bluetooth address.
        address: String,
    },
}

impl Route {
    /// The proxy it goes through; `None` for this machine's adapter.
    pub fn proxy(&self) -> Option<&str> {
        match self {
            Route::Radio(_) => None,
            Route::Proxy { proxy, .. } => Some(proxy),
        }
    }

    /// Ends the connection this way, after giving up on opening it or on the login over it.
    /// Neither BlueZ nor ESPHome does that by itself, or not soon.
    pub async fn abandon(&self, asker: &Asker) {
        match self {
            Route::Radio(nearby) => nearby.abandon().await,
            Route::Proxy { proxy, address } => {
                let ended = Proxied::abandon(asker, address, proxy);
                let _ = tokio::time::timeout(CLOSED_WITHIN, ended).await;
            }
        }
    }
}

#[derive(Debug)]
pub enum Link {
    Radio(radio::Connection),
    Proxy {
        device: Proxied,
        write: &'static str,
        heard: Notifications,
    },
}

impl Link {
    pub async fn open(route: &Route, asker: &Asker) -> Result<Self, String> {
        match route {
            Route::Radio(nearby) => nearby.connect().await.map(Link::Radio),
            Route::Proxy { proxy, address } => {
                let device = Proxied::connect(asker.clone(), address, Some(proxy)).await?;
                let opened = async {
                    let profile = PROFILES
                        .iter()
                        .find(|p| device.has(p.write) && device.has(p.notify))
                        .ok_or("the device does not have the Bluetooth service of an EcoFlow")?;
                    Ok((profile.write, device.subscribe(profile.notify).await?))
                }
                .await;
                match opened {
                    Ok((write, heard)) => Ok(Link::Proxy {
                        device,
                        write,
                        heard,
                    }),
                    Err(why) => {
                        let _ = device.disconnect().await;
                        Err(why)
                    }
                }
            }
        }
    }

    /// Sends, and waits for the station to confirm it over Bluetooth.
    pub async fn send(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            Link::Radio(connection) => connection.send(data).await,
            Link::Proxy { device, write, .. } => device.write(write, data, true).await,
        }
    }

    /// Waits for what the station sends, in the order it sent it. Dropping the future loses
    /// nothing.
    pub async fn receive(&mut self) -> Result<Vec<u8>, String> {
        match self {
            Link::Radio(connection) => connection.receive().await,
            Link::Proxy { heard, .. } => loop {
                let values = heard.next(WAIT).await?;
                if !values.is_empty() {
                    return Ok(values.concat());
                }
            },
        }
    }

    pub async fn close(&mut self) {
        match self {
            Link::Radio(connection) => connection.close().await,
            Link::Proxy { device, .. } => {
                let _ = tokio::time::timeout(CLOSED_WITHIN, device.disconnect()).await;
            }
        }
    }
}
