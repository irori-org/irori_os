//! External process for the ECHONET Lite extension.

use irori_protocol_echonet::Echonet;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    if let Err(error) = irori_protocol::serve::<Echonet>().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
