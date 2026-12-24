//! The pretend speaker and display of the browser demo (`demo/README.md`).

use irori_protocol::host;
use tokio::sync::mpsc;

use crate::discover::{Discovery, Found};
use crate::fake::{Fake, Script};
use crate::settings::Settings;

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let speaker = Fake::start(Script {
        app_id: Some("DEMO0001".to_owned()),
        display_name: Some("Radio".to_owned()),
        player_state: Some("PLAYING".to_owned()),
        title: Some("Morning jazz".to_owned()),
        level: Some(0.35),
        ..Script::default()
    })
    .await;
    let display = Fake::start(Script::default()).await;
    let (found, incoming) = mpsc::channel(8);
    for (receiver, uuid, name, model) in [
        (
            &speaker,
            "00000000000000000000000000000001",
            "Kitchen speaker",
            "Google Nest Mini",
        ),
        (
            &display,
            "00000000000000000000000000000002",
            "Dining room display",
            "Google Nest Hub",
        ),
    ] {
        let seen = Found {
            uuid: uuid.to_owned(),
            name: name.to_owned(),
            model: model.to_owned(),
            version: "1".to_owned(),
            address: receiver.addr,
            known_host: None,
            host: None,
        };
        found.send(Discovery::Seen(seen)).await.expect("open");
    }
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(Settings::default(), ctx, incoming));
    capture::save("cast", host, &[]).await;
    running.abort();
}
