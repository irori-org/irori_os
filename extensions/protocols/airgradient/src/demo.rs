//! The pretend air monitor of the browser demo (`demo/README.md`).

use std::time::Duration;

use irori_protocol::host;

use crate::fake;

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let monitor = fake::start(fake::indoor("0a1b2c3d4e5f")).await;
    monitor.config(Some(fake::settings()));
    let (ctx, host) = host::connect();
    let poll = Duration::from_millis(200);
    let targets = vec![monitor.target()];
    let running = tokio::spawn(crate::drive(poll, ctx, targets, None, None));
    capture::save("airgradient", host, &[]).await;
    running.abort();
}
