//! The pretend Tasmota plug and thermometer of the browser demo (`demo/README.md`).

use irori_protocol::host;
use serde_json::{Value, json};

use crate::broker::{Message, Publisher};
use crate::{Registry, apply};

#[path = "../../../../demo/capture.rs"]
mod capture;

/// Takes everything and sends it nowhere: there is no broker here.
struct NoBroker;

impl Publisher for NoBroker {
    async fn publish(&self, _: &str, _: Vec<u8>, _: bool) -> Result<(), String> {
        Ok(())
    }

    async fn subscribe(&self, _: &str) -> Result<(), String> {
        Ok(())
    }

    async fn unsubscribe(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

/// What the broker would send: each entity's discovery config, then each device's state.
fn messages() -> Vec<(&'static str, Value)> {
    let plug = json!({
        "identifiers": ["demo-tasmota"], "name": "Washing machine plug",
        "manufacturer": "Tasmota", "model": "Smart plug",
    });
    let probe = json!({
        "identifiers": ["demo-probe"], "name": "Aquarium thermometer",
        "manufacturer": "Tasmota", "model": "Temperature probe",
    });
    vec![
        (
            "homeassistant/switch/demo-tasmota/relay/config",
            json!({
                "unique_id": "demo-tasmota-relay", "name": null, "device": plug,
                "state_topic": "tasmota/washer/state", "command_topic": "tasmota/washer/set",
                "value_template": "{{ value_json.state }}", "device_class": "outlet",
            }),
        ),
        (
            "homeassistant/sensor/demo-tasmota/power/config",
            json!({
                "unique_id": "demo-tasmota-power", "name": "Power", "device": plug,
                "state_topic": "tasmota/washer/state",
                "value_template": "{{ value_json.power }}",
                "device_class": "power", "unit_of_measurement": "W", "state_class": "measurement",
            }),
        ),
        (
            "homeassistant/sensor/demo-probe/temperature/config",
            json!({
                "unique_id": "demo-probe-temperature", "name": "Temperature", "device": probe,
                "state_topic": "tasmota/aquarium/state",
                "value_template": "{{ value_json.temperature }}",
                "device_class": "temperature", "unit_of_measurement": "°C",
                "state_class": "measurement",
            }),
        ),
        (
            "tasmota/washer/state",
            json!({ "state": "ON", "power": 412 }),
        ),
        ("tasmota/aquarium/state", json!({ "temperature": 24.6 })),
    ]
}

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let settings: crate::settings::Settings =
        serde_json::from_value(json!({ "host": "127.0.0.1" })).expect("valid settings");
    let (ctx, host) = host::connect();
    let running = tokio::spawn(async move {
        let mut registry = Registry::default();
        for (topic, payload) in messages() {
            let message = Message {
                topic: topic.to_owned(),
                payload: payload.to_string().into_bytes(),
                retained: false,
            };
            apply(message, &settings, &mut registry, &NoBroker, &ctx).await;
        }
    });
    capture::save("mqtt", host, &[]).await;
    running.abort();
}
