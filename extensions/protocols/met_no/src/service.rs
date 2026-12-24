//! Asking MET Norway, by its terms (https://api.met.no/doc/TermsOfService): with a user agent
//! that says who asks, never before the last answer expires, and with `If-Modified-Since` so an
//! unchanged forecast isn't sent again.

use irori_cloud::read_up_to;
use irori_cloud::reqwest::{self, StatusCode, header};
use irori_forecast::Spot;

use serde::{Deserialize, Serialize};

use crate::forecast::{self, Step};

pub const BASE: &str = "https://api.met.no/weatherapi/locationforecast/2.0/complete";

/// An answer is about 100 kB unpacked.
const MOST_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug)]
pub struct Service {
    http: reqwest::Client,
    base: String,
}

#[derive(Debug)]
pub struct Answer {
    /// `None` when the forecast hasn't changed since the last one.
    pub steps: Option<Vec<Step>>,
    /// To be sent back as it came.
    pub last_modified: Option<String>,
    /// Seconds since 1970.
    pub expires: Option<i64>,
}

/// Why there's no forecast. Says nothing of the request: its address has the home's location.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trouble {
    Unreachable,
    /// 403: MET Norway doesn't accept requests from this program.
    Refused,
    /// 429: too many requests.
    Busy,
    Failed(u16),
    Unreadable,
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable => f.write_str("api.met.no cannot be reached"),
            Self::Refused => f.write_str("api.met.no refused the request (HTTP 403)"),
            Self::Busy => f.write_str("api.met.no is limiting requests (HTTP 429)"),
            Self::Failed(status) => write!(f, "api.met.no answered with HTTP {status}"),
            Self::Unreadable => f.write_str("api.met.no sent a forecast that cannot be read"),
        }
    }
}

impl Service {
    pub fn new(base: &str) -> Result<Self, reqwest::Error> {
        Ok(Self {
            // With where to reach Irori's developers: MET Norway may block a program it can't
            // contact, and every home sends the same name.
            http: irori_cloud::client(&format!(
                "irori-met-no/{} github.com/irori-org/irori_os",
                irori_types::VERSION
            ))?,
            base: base.to_owned(),
        })
    }

    pub async fn ask(
        &self,
        spot: &Spot,
        altitude: Option<i32>,
        since: Option<&str>,
        now: i64,
    ) -> Result<Answer, Trouble> {
        let mut request = self
            .http
            .get(&self.base)
            .query(&[("lat", spot.latitude()), ("lon", spot.longitude())]);
        if let Some(altitude) = altitude {
            request = request.query(&[("altitude", altitude)]);
        }
        if let Some(since) = since {
            request = request.header(header::IF_MODIFIED_SINCE, since);
        }
        let response = request.send().await.map_err(|error| {
            tracing::debug!(error = %error.without_url(), "no answer from api.met.no");
            Trouble::Unreachable
        })?;
        let headers = response.headers();
        let text = |name| headers.get(name).and_then(|v| v.to_str().ok());
        let last_modified = text(header::LAST_MODIFIED).map(str::to_owned);
        let expires = text(header::EXPIRES).and_then(http_date);
        let steps = match response.status() {
            StatusCode::NOT_MODIFIED if since.is_some() => None,
            status @ (StatusCode::OK | StatusCode::NON_AUTHORITATIVE_INFORMATION) => {
                if status != StatusCode::OK {
                    // How MET Norway says a version is about to be switched off.
                    tracing::warn!(
                        "MET Norway will retire this version of its forecast service; \
                         update this extension"
                    );
                }
                let body = read_up_to(response, MOST_BYTES)
                    .await
                    .ok_or(Trouble::Unreadable)?;
                Some(forecast::read(&body, now).ok_or(Trouble::Unreadable)?)
            }
            StatusCode::FORBIDDEN => return Err(Trouble::Refused),
            StatusCode::TOO_MANY_REQUESTS => return Err(Trouble::Busy),
            status => return Err(Trouble::Failed(status.as_u16())),
        };
        Ok(Answer {
            steps,
            last_modified,
            expires,
        })
    }
}

/// `Wed, 10 Jun 2026 13:04:26 GMT`, in seconds since 1970.
fn http_date(text: &str) -> Option<i64> {
    jiff::fmt::rfc2822::DateTimeParser::new()
        .parse_timestamp(text)
        .ok()
        .map(jiff::Timestamp::as_second)
}

#[cfg(test)]
mod tests {
    #[test]
    fn dates_in_headers_are_read() {
        assert_eq!(
            super::http_date("Wed, 10 Jun 2026 13:04:26 GMT"),
            Some(1_781_096_666)
        );
        assert_eq!(super::http_date("soon"), None);
    }
}
