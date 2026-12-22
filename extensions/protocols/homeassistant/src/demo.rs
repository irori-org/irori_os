//! The pretend Home Assistant of the browser demo (`demo/README.md`).

use std::time::Duration;

use irori_protocol::host;
use serde_json::json;

use crate::Timing;
use crate::fake::{FakeHa, World};

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let mut world = World::new("made up");
    world
        .area("dining", "Dining room", None)
        .area("garden", "Garden", None)
        .device(json!({
            "id": "pendant", "name": "Pendant light", "manufacturer": "Demo", "model": "Bulb",
            "area_id": "dining",
        }))
        .entity(
            "e-pendant",
            "light.pendant",
            Some("pendant"),
            "on",
            json!({
                "supported_color_modes": ["color_temp"], "color_mode": "color_temp",
                "brightness": 160, "color_temp_kelvin": 2700,
                "min_color_temp_kelvin": 2200, "max_color_temp_kelvin": 6500,
            }),
        )
        .device(json!({
            "id": "awning", "name": "Patio awning", "manufacturer": "Demo", "model": "Awning",
            "area_id": "garden",
        }))
        .entity(
            "e-awning",
            "cover.awning",
            Some("awning"),
            "closed",
            json!({ "device_class": "awning", "current_position": 0, "supported_features": 15 }),
        )
        .named("Awning")
        .device(json!({
            "id": "weather", "name": "Weather station", "manufacturer": "Demo", "model": "Station",
            "area_id": "garden",
        }))
        .entity(
            "e-wind",
            "sensor.wind_speed",
            Some("weather"),
            "11.5",
            json!({
                "device_class": "wind_speed", "unit_of_measurement": "km/h",
                "state_class": "measurement",
            }),
        )
        .named("Wind speed")
        .entity(
            "e-outside",
            "sensor.outside_temperature",
            Some("weather"),
            "6.5",
            json!({
                "device_class": "temperature", "unit_of_measurement": "°C",
                "state_class": "measurement",
            }),
        )
        .named("Temperature");
    let home = FakeHa::start(world).await.expect("a port");
    let settings = serde_json::from_value(json!({ "url": home.url, "token": "made up" }))
        .expect("valid settings");
    let timing = Timing {
        first_retry: Duration::from_millis(50),
        most_retry: Duration::from_millis(200),
        refused_retry: Duration::from_secs(3600),
        settle: Duration::from_millis(50),
        starting_retry: Duration::from_millis(50),
        steady: Duration::from_secs(3600),
        tick: Duration::from_millis(10),
    };
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(settings, ctx, timing));
    capture::save("homeassistant", host, &[]).await;
    running.abort();
}
