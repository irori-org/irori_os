//! The pretend Zigbee lamp, door contact and motion sensor of the browser demo (`demo/README.md`).

use irori_protocol::host;
use serde_json::{Value, json};

use crate::broker::{Message, Publisher};
use crate::{Registry, SCAN_NETWORK, act, apply};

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

/// What Zigbee2MQTT says of its network, and its answer to a scan of it.
fn network() -> [(&'static str, Value); 3] {
    let link = |source: &str, target: &str, lqi: u8| json!({ "source": { "ieeeAddr": source }, "target": { "ieeeAddr": target }, "lqi": lqi, "relationship": 1 });
    let (stick, lamp) = ("0x0200000000000000", "0x0200000000000001");
    [
        (
            "zigbee2mqtt/bridge/info",
            json!({
                "version": "2.14.2", "permit_join": false,
                "network": { "channel": 15, "pan_id": 6754 },
                "coordinator": { "ieee_address": stick, "type": "EmberZNet" },
            }),
        ),
        (
            "zigbee2mqtt/bridge/devices",
            json!([
                { "ieee_address": stick, "type": "Coordinator" },
                { "ieee_address": lamp, "type": "Router", "friendly_name": "Reading lamp" },
                { "ieee_address": "0x0200000000000002", "type": "EndDevice",
                  "friendly_name": "Mail slot contact", "power_source": "Battery" },
                { "ieee_address": "0x0200000000000003", "type": "EndDevice",
                  "friendly_name": "Basement motion sensor", "power_source": "Battery" },
            ]),
        ),
        (
            "zigbee2mqtt/bridge/response/networkmap",
            json!({
                "status": "ok", "transaction": "irori-scan-1",
                "data": { "value": { "links": [
                    link(lamp, stick, 212),
                    link("0x0200000000000002", lamp, 148),
                    link("0x0200000000000003", stick, 96),
                ] } },
            }),
        ),
    ]
}

/// What the broker would send: each entity's discovery config, then each device's state.
fn messages() -> Vec<(&'static str, Value)> {
    let device = |id: &str, name: &str, model: &str| json!({ "identifiers": [format!("zigbee2mqtt_{id}")], "name": name, "manufacturer": "Demo", "model": model });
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
        let [info, devices, scanned] = network();
        let known = messages().into_iter().chain([info, devices]);
        for (at, (topic, payload)) in known.chain([scanned]).enumerate() {
            // The scan's answer is the last: it only counts for a scan that was asked for.
            if at == messages().len() + 2 {
                let (scan, _answer) = host::incoming_action(SCAN_NETWORK.to_owned());
                act(scan, &mut registry, &NoBroker, &ctx).await;
            }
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
