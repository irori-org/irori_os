//! The pretend plug and power strip of the browser demo (`demo/README.md`).

use std::time::Duration;

use irori_protocol::host;
use tokio::sync::mpsc;

use crate::discover::{Discovery, Found};
use crate::fake::{self, Kind};
use crate::klap::AuthHash;
use crate::settings::Settings;

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let (username, password) = ("me@example.com", "made up");
    let settings = Settings {
        username: Some(username.to_owned()),
        password: Some(password.to_owned()),
        known_hosts: Vec::new(),
        poll_seconds: Some(1),
    };
    let auth = || AuthHash::new(username, password);
    let plug = fake::start(Kind::Plug, auth()).await;
    let strip = fake::start(Kind::Strip, auth()).await;
    {
        let mut strip = strip.state.lock().expect("state");
        strip.outlets[0].name = "Router";
        strip.outlets[0].power_mw = 11_400;
        strip.outlets[1].name = "Printer socket";
        strip.outlets[1].power_mw = 0;
    }
    let (found, incoming) = mpsc::channel(8);
    for (fake, mac, model) in [
        (&plug, "02-00-00-00-00-01", "PP1"),
        (&strip, "02-00-00-00-00-03", "PS4"),
    ] {
        let seen = Found {
            mac: mac.to_owned(),
            address: fake.address,
            model: model.to_owned(),
            device_type: "SMART.TAPOPLUG".to_owned(),
            encryption: "KLAP".to_owned(),
            known_host: None,
        };
        found.send(Discovery::Seen(seen)).await.expect("open");
    }
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(
        settings,
        ctx,
        incoming,
        Duration::from_secs(8),
    ));
    capture::save(
        "tplink",
        host,
        &[("Lamp", "Heated blanket"), ("PS4 00-03", "Power strip")],
    )
    .await;
    running.abort();
}
