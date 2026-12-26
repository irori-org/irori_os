//! The pretend tunnel of the browser demo (`demo/README.md`). A script that only waits stands in
//! for `cloudflared`, so nothing reaches Cloudflare.

use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_cloud::Secret;
use irori_protocol::host;

use crate::settings::made_up_token;
use crate::{Run, tests};

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let program = dir.path().join("cloudflared");
    std::fs::write(&program, "#!/bin/sh\nexec sleep 60\n").expect("the script");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("executable");
    let irori = "http://127.0.0.1:8480";
    let answers = Arc::new(Mutex::new((4, tests::leads_to(irori))));
    let run = Run {
        program,
        dir: dir.path().to_path_buf(),
        status: tests::answer(answers).await,
        irori: irori.into(),
        ask_every: Duration::from_millis(50),
    };
    let token = Secret::from(made_up_token());
    let (ctx, host) = host::connect();
    let running = tokio::spawn(async move {
        // What `run` does first, before it downloads anything.
        crate::describe(&ctx).await?;
        crate::drive(run, &token, ctx).await
    });
    capture::save("cloudflared", host, &[]).await;
    running.abort();
}
