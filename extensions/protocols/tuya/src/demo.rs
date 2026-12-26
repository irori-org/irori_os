//! The pretend Tuya presence sensor of the browser demo (`demo/README.md`).

use std::time::Duration;

use irori_protocol::host;
use serde_json::json;
use tokio::sync::mpsc;

use crate::fake::{Fake, ID, KEY};
use crate::wire::Version;

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let reads = json!({ "1": "presence", "2": 5, "3": 35, "4": 600, "9": 120 });
    let sensor = Fake::start(Version::V34, KEY, reads).await;
    let key = String::from_utf8(KEY.to_vec()).expect("text");
    let settings = serde_json::from_value(json!({
        "keys": { ID: key }, "hosts": { ID: "127.0.0.1" }, "versions": { ID: "3.4" },
    }))
    .expect("settings");
    // Kept open, and says nothing: nobody listens for devices on the network here.
    let (_found, discovery) = mpsc::channel(1);
    let (ctx, host) = host::connect();
    let port = sensor.address.port();
    let budget = Duration::from_secs(8);
    let running = tokio::spawn(crate::drive(settings, ctx, discovery, port, budget));
    let renamed = [("Tuya presence sensor fake", "Living room presence")];
    capture::save("tuya", host, &renamed).await;
    running.abort();
}
