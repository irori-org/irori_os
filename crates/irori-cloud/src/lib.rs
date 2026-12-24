//! What an extension that talks to a vendor's cloud needs, kept out of the protocol SDK so local
//! extensions don't carry an HTTPS client they never use:
//!
//! - [`client`]: one HTTPS client, rustls, with timeouts and Irori's user agent.
//! - [`Secret`]: a credential that never prints and that the settings form never sends back.
//! - [`Budget`]: how many calls (or how much money) a day or a month allows, so polling slows
//!   down before a vendor's limit is hit rather than after.
//! - [`Backoff`] and [`retry_after`]: how long to wait after a failure, or as long as the vendor
//!   asked.
//! - [`Spot`]: the home's place, rounded, for a service that forecasts for a location.
//! - [`Whereabouts`] and [`Shown`]: the home's place kept up to date, and one device whose
//!   entities are reported only when they change.
//! - [`read_up_to`]: an answer's body, never more of it than expected.

mod budget;
mod pace;
mod secret;
mod shown;
mod spot;

pub use budget::{Budget, Period};
pub use pace::{Backoff, LONGEST_WAIT, retry_after};
pub use reqwest;
pub use secret::Secret;
pub use shown::{Shown, Whereabouts};
pub use spot::{Day, Spot};

use std::time::Duration;

/// How long a request may take altogether. Vendor clouds answer in well under a second; one that
/// hangs shouldn't hold a protocol's loop.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The body of an answer, or `None` when it's longer than `most` bytes or breaks off. Counted
/// after decompression, so a small answer can't unpack into a huge one.
pub async fn read_up_to(mut response: reqwest::Response, most: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > most {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

/// The HTTPS client an extension uses for every call to its vendor. `product` names the extension
/// in the user agent ("irori-switchbot/0.1.0"), so a vendor reading its logs can tell who called.
pub fn client(product: &str) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .user_agent(product)
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
}
