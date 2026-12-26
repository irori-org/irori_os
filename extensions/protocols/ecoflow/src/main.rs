//! External process for the EcoFlow extension.

use irori_protocol_ecoflow::EcoFlow;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    if let Err(error) = irori_protocol::serve::<EcoFlow>().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
