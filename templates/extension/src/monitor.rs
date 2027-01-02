//! The device's own API, as AirGradient documents it: `GET /measures/current` for readings, and
//! `GET` and `PUT /config` for settings. Replace this file with the API of your device.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use irori_protocol::ServiceError;
use reqwest::{Client, Method, StatusCode, redirect};
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, MutexGuard};

/// One request. A command waits for its turn, sends one request and has to be answered within
/// ten seconds.
const REQUEST: Duration = Duration::from_secs(3);
const TURN: Duration = Duration::from_secs(6);
/// A device is not trusted to send a sensible amount.
const MAX_BODY: usize = 64 * 1024;
/// No real reading is near this.
const MAX_VALUE: f64 = 1_000_000.0;

/// The readings that are used, by their name in the monitor's answer.
pub const FIELDS: [&str; 4] = ["rco2", "pm02", "atmp", "rhum"];

#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub serial: String,
    pub model: Option<String>,
    pub firmware: Option<String>,
    /// By name in [`FIELDS`]. A reading the monitor left out is absent, never zero.
    pub values: BTreeMap<&'static str, f64>,
    /// Whether it sends its data to AirGradient. `None` when it did not say.
    pub sends_data: Option<bool>,
}

#[derive(Debug)]
pub struct Monitor {
    address: SocketAddr,
    client: Client,
    /// Held during an exchange, so that a reading never overlaps a change.
    turn: Mutex<()>,
}

impl Monitor {
    pub fn new(address: SocketAddr) -> Result<Self, reqwest::Error> {
        let client = Client::builder()
            .timeout(REQUEST)
            // A redirect or a proxy could send a request outside the local network.
            .redirect(redirect::Policy::none())
            .no_proxy()
            .build()?;
        Ok(Self {
            address,
            client,
            turn: Mutex::new(()),
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub async fn read(&self) -> Result<Reading, String> {
        let _turn = self.turn.lock().await;
        let mut reading = parse(&self.get("/measures/current").await?)?;
        // A monitor that does not give its settings is still read.
        reading.sends_data = self
            .get("/config")
            .await
            .ok()
            .and_then(|config| config.get("postDataToAirGradient")?.as_bool());
        Ok(reading)
    }

    /// Changes the setting. Sent once: after a timeout the monitor may have taken the change, and
    /// the next reading says whether it did.
    pub async fn send_data(&self, on: bool) -> Result<(), ServiceError> {
        let _turn = self.turn().await?;
        let body = json!({ "postDataToAirGradient": on }).to_string();
        let (status, _) = self
            .request(Method::PUT, "/config", Some(body))
            .await
            .map_err(ServiceError::unavailable)?;
        if status == StatusCode::OK {
            Ok(())
        } else {
            Err(ServiceError::failed(format!(
                "the monitor refused the change with status {}",
                status.as_u16()
            )))
        }
    }

    async fn turn(&self) -> Result<MutexGuard<'_, ()>, ServiceError> {
        tokio::time::timeout(TURN, self.turn.lock())
            .await
            .map_err(|_| ServiceError::unavailable("the monitor is busy; nothing was sent to it"))
    }

    async fn get(&self, path: &str) -> Result<Map<String, Value>, String> {
        let (status, body) = self.request(Method::GET, path, None).await?;
        if status != StatusCode::OK {
            return Err(format!("it returned status {}", status.as_u16()));
        }
        serde_json::from_slice(&body).map_err(|_| "its answer is not a JSON object".to_owned())
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<String>,
    ) -> Result<(StatusCode, Vec<u8>), String> {
        let mut request = self
            .client
            .request(method, format!("http://{}{path}", self.address));
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body);
        }
        let mut response = request.send().await.map_err(why)?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(why)? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BODY {
                return Err("its answer is too large".to_owned());
            }
        }
        Ok((response.status(), body))
    }
}

fn why(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "the monitor did not answer in time".to_owned()
    } else if error.is_connect() {
        "the monitor cannot be reached".to_owned()
    } else {
        "the monitor's answer could not be read".to_owned()
    }
}

fn parse(fields: &Map<String, Value>) -> Result<Reading, String> {
    let text = |name: &str| {
        let text = fields.get(name)?.as_str()?.trim();
        (!text.is_empty() && text.len() <= 64).then(|| text.to_owned())
    };
    // The serial number identifies the device for as long as it exists: an address can change.
    let serial = text("serialno")
        .filter(|serial| serial.chars().all(|c| c.is_ascii_alphanumeric()))
        .ok_or("its answer has no serial number")?
        .to_ascii_lowercase();
    let values = FIELDS
        .into_iter()
        .filter_map(|name| {
            let value = fields.get(name)?.as_f64()?;
            (value.abs() < MAX_VALUE).then_some((name, value))
        })
        .collect();
    Ok(Reading {
        serial,
        model: text("model"),
        firmware: text("firmware"),
        values,
        sends_data: None,
    })
}
