//! The program Irori starts. It speaks to Irori over standard input and output, so logs go to
//! standard error; Irori shows them on the Extensions page.

use irori_ext_air_monitor::AirMonitor;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    if let Err(error) = irori_protocol::serve::<AirMonitor>().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
