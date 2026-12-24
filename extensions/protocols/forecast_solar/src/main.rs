//! External process for the Forecast.Solar extension.

use irori_protocol_forecast_solar::ForecastSolar;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    if let Err(error) = irori_protocol::serve::<ForecastSolar>().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
