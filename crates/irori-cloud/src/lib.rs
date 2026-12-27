//! What an extension that talks to a vendor's cloud needs, kept out of the protocol SDK so local
//! extensions don't carry an HTTPS client they never use:
//!
//! - [`client`]: one HTTPS client, rustls, with timeouts and Irori's user agent.
//! - [`Secret`]: a credential that never prints and that the settings form never sends back.
//! - [`Budget`]: how many calls (or how much money) a day or a month allows, so polling slows
//!   down before a vendor's limit is hit rather than after.
//! - [`Backoff`] and [`retry_after`]: how long to wait after a failure, or as long as the vendor
//!   asked.
//! - [`read_up_to`]: an answer's body, never more of it than expected.

mod budget;
mod pace;
mod secret;

pub use budget::{Budget, Period};
pub use pace::{Backoff, LONGEST_WAIT, retry_after};
pub use reqwest;
pub use secret::Secret;

use std::time::Duration;

use reqwest::redirect;

/// How long a request may take altogether. Vendor clouds answer in well under a second; one that
/// hangs shouldn't hold a protocol's loop.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MOST_REDIRECTS: usize = 5;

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
///
/// An address may carry the home's location, so it goes to no other server than the one asked: a
/// redirect elsewhere isn't followed (its 3xx is the answer), and no `Referer` is sent.
pub fn client(product: &str) -> Result<reqwest::Client, reqwest::Error> {
    client_connecting_within(product, CONNECT_TIMEOUT)
}

/// The same, for calls that can't wait as long for a connection: a command someone is waiting for.
pub fn client_connecting_within(
    product: &str,
    connect: Duration,
) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .user_agent(product)
        .referer(false)
        .redirect(redirect::Policy::custom(|attempt| {
            let asked = attempt.previous().first().map(reqwest::Url::origin);
            if asked == Some(attempt.url().origin()) && attempt.previous().len() <= MOST_REDIRECTS {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(connect)
        .build()
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    /// A server that answers every request with `response` and passes on what it was sent.
    async fn server(response: String) -> (String, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let base = format!("http://{}", listener.local_addr().expect("bound"));
        let (heard, requests) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read_u8().await {
                        Ok(byte) => head.push(byte),
                        Err(_) => break,
                    }
                }
                let head = String::from_utf8_lossy(&head).to_lowercase();
                // Only the first address moves.
                let answer = if head.starts_with("get /moved") {
                    "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                } else {
                    &response
                };
                let _ = heard.send(head);
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        (base, requests)
    }

    fn moved_to(address: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nlocation: {address}\r\ncontent-length: 0\r\n\
             connection: close\r\n\r\n"
        )
    }

    #[tokio::test]
    async fn a_redirect_is_followed_on_the_same_server_only_and_carries_no_referer() {
        let http = super::client("irori-test").expect("a client");

        let (base, mut requests) = server(moved_to("/moved")).await;
        let answer = http.get(format!("{base}/asked?lat=60.10")).send().await;
        assert_eq!(answer.expect("answered").status(), 200);
        requests.recv().await.expect("the first request");
        let second = requests.recv().await.expect("the second request");
        assert!(second.starts_with("get /moved "), "{second}");
        assert!(!second.contains("referer"), "{second}");

        let (elsewhere, mut others) = server(String::new()).await;
        let (base, _requests) = server(moved_to(&format!("{elsewhere}/moved"))).await;
        let answer = http.get(format!("{base}/asked?lat=60.10")).send().await;
        assert_eq!(answer.expect("answered").status(), 302);
        assert!(others.try_recv().is_err(), "the other server was asked");
    }
}
