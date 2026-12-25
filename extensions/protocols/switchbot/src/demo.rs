//! The pretend SwitchBot hub, meter, curtain and vacuum of the browser demo (`demo/README.md`).

use std::time::Duration;

use irori_cloud::Secret;
use irori_protocol::host;
use serde_json::json;

use crate::Timing;
use crate::cloud::Cloud;
use crate::fake::{Answer, Fake};
use crate::settings::{Account, Settings};

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let hub = "AABBCCDDEE01";
    let cloud = Fake::start().await;
    cloud.with(|state| {
        let device = |id: &str, name: &str, kind: &str, through: &str| {
            json!({
                "deviceId": id, "deviceName": name, "deviceType": kind, "hubDeviceId": through
            })
        };
        state.devices = Some(Answer::ok(json!({
            "deviceList": [
                device(hub, "SwitchBot hub", "Hub Mini", "000000000000"),
                device("AABBCCDDEE02", "Pantry meter", "Meter", hub),
                device("AABBCCDDEE03", "Living room curtain", "Curtain3", hub),
                device("AABBCCDDEE04", "Robot vacuum", "K10+", hub),
            ],
            "infraredRemoteList": []
        })));
        for (id, status) in [
            (
                "AABBCCDDEE02",
                json!({ "temperature": 18.5, "humidity": 52, "battery": 90, "version": "V2.1" }),
            ),
            (
                "AABBCCDDEE03",
                json!({ "slidePosition": 0, "moving": false, "calibrate": true, "battery": 74 }),
            ),
            (
                "AABBCCDDEE04",
                json!({ "workingStatus": "ChargeDone", "onlineStatus": "online", "battery": 100 }),
            ),
        ] {
            state.status.insert(id.into(), Answer::ok(status));
        }
    });
    let account = || Account {
        token: Secret::from("made up".to_owned()),
        secret: Secret::from("made up too".to_owned()),
    };
    let settings = Settings {
        token: Some(account().token),
        secret: Some(account().secret),
        daily_calls: 5_000,
        bluetooth: false,
        bluetooth_adapter: 0,
        bluetooth_proxies: false,
        lock_keys: Default::default(),
        remote_buttons: Default::default(),
        webhook_address: None,
    };
    let client = irori_cloud::client("irori-switchbot-demo").expect("a client");
    let account = Cloud::new(client, cloud.base.clone(), account());
    let timing = Timing {
        recheck: Duration::from_millis(50),
        relist: Duration::from_secs(3600),
        min_gap: Duration::from_millis(20),
        per_device: Duration::ZERO,
        refused: Duration::from_secs(3600),
        heard: Duration::from_secs(600),
        reach: Duration::from_secs(60),
        confirm: Duration::from_secs(3600),
        told: Duration::from_secs(3600),
        connect: Duration::from_secs(1),
        connect_only: Duration::from_secs(1),
        answer: Duration::from_secs(1),
        follow: Duration::from_secs(1),
        yields: Duration::from_secs(1),
        stays: Duration::from_secs(3600),
        redraw: Duration::from_secs(3600),
        now: || 1_792_843_200,
    };
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(
        settings,
        ctx,
        Some(account),
        None,
        None,
        timing,
    ));
    capture::save("switchbot", host, &[]).await;
    running.abort();
}
