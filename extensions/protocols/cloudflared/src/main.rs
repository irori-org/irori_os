//! External process for the Cloudflare Tunnel extension.

use irori_protocol_cloudflared::CloudflareTunnel;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    if let Err(error) = irori_protocol::serve::<CloudflareTunnel>().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
