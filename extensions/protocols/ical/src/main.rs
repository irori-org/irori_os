//! External process for the iCalendar extension.

use irori_protocol_ical::Ical;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    if let Err(error) = irori_protocol::serve::<Ical>().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
