//! Asking Forecast.Solar's public API (https://doc.forecast.solar/api:estimate): one request for
//! each array, at most 12 an hour from one internet address, whoever sends them.

use std::collections::BTreeMap;

use irori_cloud::read_up_to;
use irori_cloud::reqwest::{self, StatusCode};
use irori_forecast::Spot;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::settings::Array;

pub const BASE: &str = "https://api.forecast.solar";

/// An answer is a few kB.
const MOST_BYTES: usize = 512 * 1024;

/// The code in an error for a location its solar database (PVGIS) has nothing for. Seen for
/// places in Germany and Norway while that database was out of service (December 2026); not in the
/// documentation.
const NO_SOLAR_DATA: i64 = 601;

/// Watt hours for each day, by its date at the home.
pub type Days = BTreeMap<Date, f64>;

#[derive(Debug)]
pub struct Service {
    http: reqwest::Client,
    base: String,
}

/// Why there's no forecast. Says nothing of the request: its address has the home's location.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trouble {
    Unreachable,
    /// 400, 404 or 422: it has no forecast for this location or these panels.
    Refused(u16),
    /// The same statuses with [`NO_SOLAR_DATA`]: nothing is wrong with the settings.
    NoData,
    /// 429, and when it may be asked again, in seconds since 1970, when it says.
    Busy(Option<i64>),
    Failed(u16),
    Unreadable,
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable => f.write_str("api.forecast.solar cannot be reached"),
            Self::Refused(status) => write!(
                f,
                "api.forecast.solar does not accept the location or the array settings \
                 (HTTP {status})"
            ),
            Self::NoData => f.write_str(
                "api.forecast.solar has no solar data for this location at the moment. This can \
                 be temporary",
            ),
            Self::Busy(_) => f.write_str(
                "the hourly request limit of api.forecast.solar is reached (HTTP 429); other \
                 software on this internet connection counts towards it",
            ),
            Self::Failed(status) => write!(f, "api.forecast.solar answered with HTTP {status}"),
            Self::Unreadable => {
                f.write_str("api.forecast.solar sent a forecast that cannot be read")
            }
        }
    }
}

#[derive(Deserialize)]
struct Answer {
    result: Estimate,
}

#[derive(Deserialize)]
struct Estimate {
    watt_hours_day: Days,
}

impl Service {
    pub fn new(base: &str) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: irori_cloud::client(&format!("irori-forecast-solar/{}", irori_types::VERSION))?,
            base: base.to_owned(),
        })
    }

    pub async fn ask(&self, spot: &Spot, array: &Array) -> Result<Days, Trouble> {
        let url = format!(
            "{}/estimate/{}/{}/{}/{}/{}",
            self.base,
            spot.latitude(),
            spot.longitude(),
            array.tilt,
            array.azimuth(),
            array.peak_power
        );
        let response = self.http.get(url).send().await.map_err(|error| {
            tracing::debug!(error = %error.without_url(), "no answer from api.forecast.solar");
            Trouble::Unreachable
        })?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::TOO_MANY_REQUESTS => {
                let retry_at = response
                    .headers()
                    .get("x-ratelimit-retry-at")
                    .and_then(|at| at.to_str().ok())
                    .and_then(|at| at.parse::<jiff::Timestamp>().ok())
                    .map(jiff::Timestamp::as_second);
                return Err(Trouble::Busy(retry_at));
            }
            status @ (StatusCode::BAD_REQUEST
            | StatusCode::NOT_FOUND
            | StatusCode::UNPROCESSABLE_ENTITY) => {
                let body = read_up_to(response, MOST_BYTES).await.unwrap_or_default();
                return Err(match code(&body) {
                    Some(NO_SOLAR_DATA) => Trouble::NoData,
                    _ => Trouble::Refused(status.as_u16()),
                });
            }
            status => return Err(Trouble::Failed(status.as_u16())),
        }
        let body = read_up_to(response, MOST_BYTES)
            .await
            .ok_or(Trouble::Unreadable)?;
        read(&body).ok_or(Trouble::Unreadable)
    }
}

/// The code of an error. Its text is left alone: it quotes the location.
fn code(body: &[u8]) -> Option<i64> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()?
        .pointer("/message/code")?
        .as_i64()
}

fn read(body: &[u8]) -> Option<Days> {
    let days = serde_json::from_slice::<Answer>(body)
        .ok()?
        .result
        .watt_hours_day;
    let sound = days.values().all(|wh| wh.is_finite() && *wh >= 0.0);
    (sound && !days.is_empty() && days.len() <= 31).then_some(days)
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_answer_is_read_by_date_and_anything_else_refused() {
        // From Forecast.Solar's documentation, shortened.
        let days = super::read(
            br#"{"result":{"watts":{"2022-10-12 07:29:00":0},
                "watt_hours_day":{"2022-10-12":33365,"2022-10-13":11907}},
                "message":{"code":0,"type":"success","ratelimit":{"limit":12}}}"#,
        )
        .expect("a forecast");
        assert_eq!(days[&jiff::civil::date(2022, 10, 13)], 11907.0);
        for body in [
            "",
            r#"{"result":[]}"#,
            r#"{"result":{"watt_hours_day":{}}}"#,
            r#"{"result":{"watt_hours_day":{"2022-10-12":-5}}}"#,
        ] {
            assert_eq!(super::read(body.as_bytes()), None, "{body}");
        }
    }
}
