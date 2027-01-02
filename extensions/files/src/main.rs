//! External process for the Files extension.

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    if let Err(error) = irori_engine_files::run().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
