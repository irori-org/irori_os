//! Reading a calendar from its link. The link is a secret: nothing here says or logs it.

use std::time::Duration;

use irori_cloud::reqwest::{self, StatusCode, Url, header, redirect};
use irori_cloud::{REQUEST_TIMEOUT, read_up_to};

/// The largest calendar read, unpacked. Ten years of a busy calendar is a few megabytes.
const MOST_BYTES: usize = 20 * 1024 * 1024;

/// What a server says a copy of a calendar is, to ask later whether it has changed.
#[derive(Debug, Clone, Default)]
pub struct Version {
    etag: Option<String>,
    last_modified: Option<String>,
}

#[derive(Debug)]
pub enum Answer {
    /// The calendar is as it was.
    Same,
    /// As it was sent: a character can be split over two lines, so it isn't text yet.
    New(Vec<u8>, Version),
}

/// Why a calendar could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    Unreachable,
    /// The server answered that it won't, or that there's nothing there: a link that was
    /// replaced, usually.
    Refused(u16),
    Busy,
    Failed(u16),
    TooLarge,
    /// It answered with something else: a sign-in page, usually.
    NotACalendar,
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable => f.write_str("the server cannot be reached"),
            Self::Refused(status) => write!(
                f,
                "the server refused the link (HTTP {status}); check that the link is still valid"
            ),
            Self::Busy => f.write_str("the server is limiting requests (HTTP 429)"),
            Self::Failed(status) => write!(f, "the server answered with HTTP {status}"),
            Self::TooLarge => f.write_str("the calendar is too large, or its download broke off"),
            Self::NotACalendar => {
                f.write_str("the link does not lead to an iCalendar file; use the iCal (ICS) link")
            }
        }
    }
}

/// The client every calendar is read with. A server may send it on to another address, but never
/// from https to http, which would show the link to the network.
pub fn client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .user_agent(format!("irori-ical/{}", irori_types::VERSION))
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(Duration::from_secs(10))
        // Its own errors, and the address a redirect came from, can name the link.
        .referer(false)
        .redirect(redirect::Policy::custom(|attempt| {
            let was_secure = attempt
                .previous()
                .last()
                .is_some_and(|url| url.scheme() == "https");
            if attempt.previous().len() > 5 || (was_secure && attempt.url().scheme() != "https") {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .build()
}

pub async fn read(http: reqwest::Client, link: Url, had: Version) -> Result<Answer, Trouble> {
    let mut request = http.get(link);
    if let Some(etag) = &had.etag {
        request = request.header(header::IF_NONE_MATCH, etag);
    }
    if let Some(since) = &had.last_modified {
        request = request.header(header::IF_MODIFIED_SINCE, since);
    }
    let response = request.send().await.map_err(|error| {
        tracing::debug!(error = %error.without_url(), "no answer from a calendar's server");
        Trouble::Unreachable
    })?;
    let text = |name| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let version = Version {
        etag: text(header::ETAG),
        last_modified: text(header::LAST_MODIFIED),
    };
    let status = response.status();
    match status {
        StatusCode::NOT_MODIFIED if had.etag.is_some() || had.last_modified.is_some() => {
            return Ok(Answer::Same);
        }
        StatusCode::OK => {}
        StatusCode::TOO_MANY_REQUESTS => return Err(Trouble::Busy),
        status if status.is_client_error() => return Err(Trouble::Refused(status.as_u16())),
        status => return Err(Trouble::Failed(status.as_u16())),
    }
    let body = read_up_to(response, MOST_BYTES)
        .await
        .ok_or(Trouble::TooLarge)?;
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&body);
    let body = body.trim_ascii_start();
    if !body
        .get(..15)
        .is_some_and(|start| start.eq_ignore_ascii_case(b"BEGIN:VCALENDAR"))
    {
        return Err(Trouble::NotACalendar);
    }
    Ok(Answer::New(body.to_owned(), version))
}
