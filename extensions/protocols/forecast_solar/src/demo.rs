//! The made-up solar forecast of the browser demo (`demo/README.md`).

use std::sync::Arc;
use std::time::Duration;

use irori_protocol::host;
use serde_json::json;

use crate::service::Service;
use crate::{Timing, tests};

#[path = "../../../../demo/capture.rs"]
mod capture;

/// 2026-06-10 06:00 in Brussels, which is two hours ahead of UTC.
const MORNING: i64 = 1_781_064_000;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let (base, service) = tests::stand_in().await;
    let days = tests::forecast([("2026-06-10", 18_250.0), ("2026-06-11", 14_600.0)]);
    tests::answers(&service, 200, "", days);
    let service = Service::new(&base).expect("a client");
    let timing = Timing {
        tick: Duration::from_secs(3600),
        place_every: 1,
        now: Arc::new(|| MORNING),
        jitter: 0,
    };
    let settings =
        serde_json::from_value(json!({ "tilt": 35, "direction": 180, "peak_power": 4.2 }))
            .expect("settings");
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(settings, ctx, service, timing));
    capture::save("forecast_solar", host, &[]).await;
    running.abort();
}
