//! The pretend camera of the browser demo (`demo/README.md`).

use irori_protocol::host;
use serde_json::json;
use tokio::sync::mpsc;

use crate::Found;
use crate::fake::FakeCamera;
use crate::http::Target;
use crate::settings::Settings;

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let id = "00000000-0000-4000-8000-000000000001";
    let camera = FakeCamera::start("demo", "made up", true).await;
    let mut settings: Settings = serde_json::from_value(json!({
        "cameras": { id: { "username": "demo", "password": "made up" } }
    }))
    .expect("settings");
    // Its maker's own API is somewhere nothing listens.
    settings.https_port = Some(1);
    let (found, incoming) = mpsc::channel(8);
    let seen = Found {
        id: id.to_owned(),
        ip: "127.0.0.1".parse().expect("an address"),
        device_service: Target {
            port: camera.port,
            path: "/onvif/device_service".into(),
        },
        name: "Camera".into(),
        hardware: None,
    };
    found.send(seen).await.expect("open");
    camera.notice(
        "tns1:RuleEngine/CellMotionDetector/Motion",
        "IsMotion",
        false,
    );
    camera.notice(
        "tns1:RuleEngine/MyRuleDetector/PeopleDetect",
        "State",
        false,
    );
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(settings, ctx, incoming));
    capture::save("onvif", host, &[("Reolink Duo 2V PoE", "Driveway camera")]).await;
    running.abort();
}
