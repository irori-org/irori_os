//! The pretend printer of the browser demo (`demo/README.md`), partway through a print.

use std::time::Duration;

use irori_protocol::host;
use serde_json::json;

use crate::fake::Fake;
use crate::link::Timing;

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let (serial, code) = ("00DEMO0000000001", "00000000");
    let printer = Fake::start(serial, code).await;
    let settings = serde_json::from_value(json!({
        "host": "127.0.0.1", "port": printer.port, "serial": serial, "access_code": code,
    }))
    .expect("valid settings");
    let timing = Timing {
        first: Duration::from_millis(20),
        longest: Duration::from_millis(100),
        steady: Duration::from_secs(30),
    };
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(settings, ctx, timing));
    let printing = tokio::spawn(async move {
        while printer.requests() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        printer.report(json!({
            "gcode_state": "RUNNING", "mc_percent": 40, "mc_remaining_time": 75,
            "layer_num": 48, "total_layer_num": 120, "nozzle_temper": 219.5, "bed_temper": 60.0,
            "ams": { "ams": [{ "id": "0", "tray": [
                { "id": "0", "tray_type": "PLA", "tray_color": "C2552DFF", "remain": 80 },
                { "id": "1", "tray_type": "PETG", "tray_color": "FFFFFFFF", "remain": 35 },
                { "id": "2", "tray_type": "PLA", "tray_color": "2B2622FF", "remain": 60 },
                { "id": "3" },
            ]}]},
        }));
        std::future::pending::<()>().await;
    });
    capture::save("bambu", host, &[]).await;
    printing.abort();
    running.abort();
}
