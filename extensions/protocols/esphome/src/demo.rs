//! The pretend ESPHome board of the browser demo (`demo/README.md`).

use irori_protocol::host;
use tokio::sync::mpsc;

use crate::settings::Settings;
use crate::{Announced, Devices, apply, arrive, fake_device, members, network};

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let (address, _commands) = fake_device::start().await;
    let (events, mut heard) = mpsc::channel(64);
    let mut devices = Devices::default();
    let announced = Announced {
        address,
        mac: fake_device::MAC.parse().ok(),
        name: "Desk node".to_owned(),
        encrypted: false,
    };
    arrive(announced, &Settings::default(), &mut devices, &events);
    let (ctx, host) = host::connect();
    let running = tokio::spawn(async move {
        while let Some(event) = heard.recv().await {
            apply(event, &ctx, &mut devices).await.expect("taken");
            ctx.set_network(network::draw(&members(&devices))).await;
        }
    });
    capture::save("esphome", host, &[("Fake device", "Desk node")]).await;
    running.abort();
}
