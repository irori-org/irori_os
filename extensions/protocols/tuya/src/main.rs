//! External process for the Tuya extension.

use irori_protocol_tuya::Tuya;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    if let Err(error) = irori_protocol::serve::<Tuya>().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
