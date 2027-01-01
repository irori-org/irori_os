//! External process for the Eufy extension.

use irori_protocol_eufy::Eufy;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    if let Err(error) = irori_protocol::serve::<Eufy>().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
