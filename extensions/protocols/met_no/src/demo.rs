//! The made-up weather of the browser demo (`demo/README.md`).

use std::sync::Arc;
use std::time::Duration;

use irori_protocol::host;
use serde_json::{Value, json};

use crate::service::Service;
use crate::settings::Settings;
use crate::{Timing, tests};

#[path = "../../../../demo/capture.rs"]
mod capture;

/// 2026-06-10 06:00 in Brussels, which is two hours ahead of UTC.
const MORNING: i64 = 1_781_064_000;

/// Two cloudy days. The demo works out the weather again for the visitor's own time
/// (`demo/history.js`).
fn forecast() -> String {
    let steps: Vec<Value> = (0..=60)
        .map(|hour| {
            json!({
                "time": jiff::Timestamp::from_second(MORNING + hour * 3600).expect("a time").to_string(),
                "data": {
                    "instant": { "details": {
                        "air_temperature": 12.5, "relative_humidity": 72.0,
                        "air_pressure_at_sea_level": 1014.0, "wind_speed": 3.0,
                        "wind_from_direction": 230.0, "cloud_area_fraction": 80.0,
                    } },
                    "next_1_hours": { "summary": { "symbol_code": "cloudy" },
                        "details": { "precipitation_amount": 0.1 } },
                }
            })
        })
        .collect();
    json!({ "type": "Feature", "properties": { "timeseries": steps } }).to_string()
}

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let (base, service) = tests::stand_in().await;
    tests::answers(&service, 200, "", forecast());
    let service = Service::new(&base).expect("a client");
    let timing = Timing {
        tick: Duration::from_secs(3600),
        place_every: 1,
        now: Arc::new(|| MORNING),
        jitter: 0,
    };
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(Settings::default(), ctx, service, timing));
    capture::save("met_no", host, &[]).await;
    running.abort();
}
