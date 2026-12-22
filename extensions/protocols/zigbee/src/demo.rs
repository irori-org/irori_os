//! The pretend Zigbee lamp, door contact and motion sensor of the browser demo (`demo/README.md`).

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
}

/// What the broker would send: each entity's discovery config, then each device's state.
fn messages() -> Vec<(&'static str, Value)> {
    let device = |id: &str, name: &str, model: &str| json!({ "identifiers": [id], "name": name, "manufacturer": "Demo", "model": model });
    let lamp = device("0x0200000000000001", "Reading lamp", "Zigbee bulb");
    let contact = device(
        "0x0200000000000002",
        "Mail slot contact",
        "Zigbee contact sensor",
    );
    let motion = device(
        "0x0200000000000003",
        "Basement motion sensor",
        "Zigbee motion sensor",
    );
    vec![
        (
            "homeassistant/light/0x0200000000000001/light/config",
            json!({
                "unique_id": "0x0200000000000001_light", "name": null, "device": lamp,
                "schema": "json", "brightness": true, "supported_color_modes": ["color_temp"],
                "min_mireds": 153, "max_mireds": 454,
                "state_topic": "zigbee2mqtt/Reading lamp",
                "command_topic": "zigbee2mqtt/Reading lamp/set",
            }),
        ),
        (
            "homeassistant/binary_sensor/0x0200000000000002/contact/config",
            json!({
                "unique_id": "0x0200000000000002_contact", "name": null, "device": contact,
                "state_topic": "zigbee2mqtt/Mail slot contact", "device_class": "door",
                "value_template": "{{ value_json.contact }}",
                "payload_on": false, "payload_off": true,
            }),
        ),
        (
            "homeassistant/sensor/0x0200000000000002/battery/config",
            json!({
                "unique_id": "0x0200000000000002_battery", "name": "Battery", "device": contact,
                "state_topic": "zigbee2mqtt/Mail slot contact",
                "value_template": "{{ value_json.battery }}", "device_class": "battery",
                "unit_of_measurement": "%", "state_class": "measurement",
                "entity_category": "diagnostic",
            }),
        ),
        (
            "homeassistant/binary_sensor/0x0200000000000003/occupancy/config",
            json!({
                "unique_id": "0x0200000000000003_occupancy", "name": null, "device": motion,
                "state_topic": "zigbee2mqtt/Basement motion sensor", "device_class": "motion",
                "value_template": "{{ value_json.occupancy }}",
                "payload_on": true, "payload_off": false,
            }),
        ),
        (
            "zigbee2mqtt/Reading lamp",
            json!({
                "state": "ON", "brightness": 150, "color_mode": "color_temp", "color_temp": 370
            }),
        ),
        (
            "zigbee2mqtt/Mail slot contact",
            json!({ "contact": true, "battery": 88 }),
        ),
        (
            "zigbee2mqtt/Basement motion sensor",
            json!({ "occupancy": false }),
        ),
    ]
}

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let (ctx, host) = host::connect();
    let running = tokio::spawn(async move {
        let mut registry = Registry::default();
        for (topic, payload) in messages() {
            let message = Message {
                topic: topic.to_owned(),
                payload: payload.to_string().into_bytes(),
                retained: false,
            };
            apply(message, &mut registry, &NoBroker, &ctx).await;
        }
    });
    capture::save("zigbee", host, &[]).await;
    running.abort();
}
