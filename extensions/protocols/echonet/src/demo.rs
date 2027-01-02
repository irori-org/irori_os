//! The pretend water heater, solar panels and distribution board of the browser demo
//! (`demo/README.md`). On loopback only, as the tests are.

use std::sync::Arc;
use std::time::Duration;

use irori_protocol::host;
use tokio::net::UdpSocket;

use crate::Options;
use crate::fake::{self, Object};
use crate::node::Timing;

#[path = "../../../../demo/capture.rs"]
mod capture;

#[tokio::test]
#[ignore = "writes the demo's devices"]
async fn demo_devices() {
    let heater = Object::new(
        0x026B,
        &[
            (0x80, &[0x30]),
            (0x85, &1_204_500u32.to_be_bytes()),
            (0x8A, &[0x00, 0x00, 0x06]),
            (0x8C, b"DEMO-WH     "),
            (0xB0, &[0x41]),
            (0xB2, &[0x42]),
            (0xB3, &[65]),
            (0xC1, &[62]),
            (0xC3, &[0x42]),
            (0xD1, &[41]),
            (0xE1, &240u16.to_be_bytes()),
            (0xE2, &370u16.to_be_bytes()),
        ],
    )
    .settable(&[0xB0, 0xD1]);
    let solar = Object::new(
        0x0279,
        &[
            (0x80, &[0x30]),
            (0x8A, &[0x00, 0x00, 0x0B]),
            (0x8C, b"DEMO-PV     "),
            (0xE0, &1840u16.to_be_bytes()),
            (0xE1, &2_310_400u32.to_be_bytes()),
        ],
    );
    let board = Object::new(
        0x0287,
        &[
            (0x80, &[0x30]),
            (0x8A, &[0x00, 0x00, 0x0B]),
            (0x8C, b"DEMO-DB     "),
            (0xB1, &[8]),
            (0xC0, &6_402_100u32.to_be_bytes()),
            (0xC1, &1_120_300u32.to_be_bytes()),
            (0xC2, &[0x03]),
            (0xC6, &640i32.to_be_bytes()),
            (0xC7, &[0x00, 0x22, 0x00, 0x1E]),
            (0xC8, &[0x03, 0xEB, 0x03, 0xEE]),
        ],
    );
    let mut nodes = Vec::new();
    for (tag, maker, object) in [(1, 0x06, heater), (2, 0x0B, solar), (3, 0x0B, board)] {
        nodes.push(fake::start(fake::identification(maker, tag), vec![object]).await);
    }
    let search: Vec<_> = nodes.iter().map(|node| node.address).collect();
    let options = Options {
        poll: Duration::from_millis(200),
        timing: Timing {
            setup: Duration::from_millis(300),
            brief: Duration::from_millis(200),
            resend: Duration::from_millis(100),
            again: Duration::from_millis(100),
            poll: Duration::from_millis(300),
            set: Duration::from_millis(500),
            retry: Duration::from_millis(300),
        },
        search_every: Duration::from_millis(400),
        known: search.clone(),
        search,
        anyone: true,
        exact_ports: true,
    };
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.expect("loopback"));
    let (ctx, host) = host::connect();
    let running = tokio::spawn(crate::drive(options, ctx, socket));
    capture::save("echonet", host, &[]).await;
    running.abort();
}
