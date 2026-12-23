//! The pretend Matter light, lock and thermostat of the browser demo (`demo/README.md`).

use futures_util::{SinkExt, StreamExt};
use irori_protocol::host;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use crate::client;
use crate::settings::Settings;

#[path = "../../../../demo/capture.rs"]
mod capture;

/// The lab's pretend devices, renamed: `0/40/1`, `3` and `5` are a device's maker, model and
/// name.
fn nodes() -> Value {
    [
        (
            include_str!("../tests/fixtures/lab_light.json"),
            "Porch light",
            "Matter bulb",
        ),
        (
            include_str!("../tests/fixtures/lab_lock.json"),
            "Garden gate",
            "Matter lock",
        ),
        (
            include_str!("../tests/fixtures/lab_thermostat.json"),
            "Basement heating",
            "Matter thermostat",
        ),
    ]
    .into_iter()
    .map(|(fixture, name, model)| {
        let mut node: Value = serde_json::from_str(fixture).expect("JSON");
        node["attributes"]["0/40/1"] = json!("Demo");
        node["attributes"]["0/40/3"] = json!(model);
        node["attributes"]["0/40/5"] = json!(name);
        // The thermostat heats and cools, but doesn't choose between them by itself: the page
        // has no way yet to set the two temperatures that takes.
        if let Some(features) = node["attributes"].get_mut("1/513/65532") {
            *features = json!(0b11);
        }
        node
    })
    .collect()
}

/// A Matter server on loopback with those devices, which takes every command and does nothing.
async fn server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let url = format!("ws://{}/ws", listener.local_addr().expect("an address"));
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("a client");
        let mut socket = tokio_tungstenite::accept_async(stream)
            .await
            .expect("a handshake");
        let hello = json!({
            "fabric_id": 1, "compressed_fabric_id": 1, "schema_version": 13,
            "sdk_version": "demo",
        });
        socket
            .send(Message::text(hello.to_string()))
            .await
            .expect("sent");
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            let asked: Value = serde_json::from_str(text.as_str()).expect("JSON");
            let result = match asked["command"].as_str() {
                Some("start_listening") => nodes(),
                _ => Value::Null,
            };
            let answer = json!({ "message_id": asked["message_id"], "result": result });
            if socket
                .send(Message::text(answer.to_string()))
                .await
                .is_err()
            {
                return;
            }
        }
    });
    url
}

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let connection = client::connect(&server().await).await.expect("connects");
    let (mut ctx, host) = host::connect();
    let running = tokio::spawn(async move {
        let forever = std::future::pending();
        let quiet = crate::network::hear_nothing;
        crate::drive(connection, &Settings::default(), &mut ctx, quiet, forever).await
    });
    capture::save("matter", host, &[]).await;
    running.abort();
}
