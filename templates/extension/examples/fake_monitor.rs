//! A made-up monitor on this computer, to try the extension without a device:
//!
//! ```sh
//! cargo run --example fake_monitor -- 8081
//! ```
//!
//! Then add `127.0.0.1:8081` to `monitors` in the extension's settings.

use irori_ext_air_monitor::fake::Fake;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let port = std::env::args()
        .nth(1)
        .and_then(|port| port.parse().ok())
        .unwrap_or(8081);
    let fake = Fake::start(port).await?;
    println!("a made-up monitor answers at {}", fake.address);
    std::future::pending::<()>().await;
    Ok(())
}
