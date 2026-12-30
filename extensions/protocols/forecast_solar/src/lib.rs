//! How much energy the home's solar panels are expected to make today and tomorrow, from
//! Forecast.Solar's public API, which needs no account.
//!
//! The public API allows 12 requests an hour from one internet address, shared with anything else
//! in the home that uses it (Home Assistant, say), and takes one array of panels at a time. So
//! each array is asked for once every hour, and the answers are kept across restarts.
//!
//! The location is the home's own, rounded to about a kilometre before it's sent, and is never
//! logged.

mod map;
mod service;
pub mod settings;

#[cfg(test)]
mod demo;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use irori_forecast::{Shown, Spot, Whereabouts};
use irori_protocol::{Health, Protocol, ProtocolContext, ProtocolError};
use serde::{Deserialize, Serialize};

use crate::service::{Days, Service, Trouble};
use crate::settings::{Array, Settings};

/// The Forecast.Solar extension.
#[derive(Debug)]
pub struct ForecastSolar;

impl Protocol for ForecastSolar {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let service = Service::new(&base())
            .map_err(|error| ProtocolError::new(format!("no HTTPS client: {error}")))?;
        drive(settings, ctx, service, Timing::real()).await
    }
}

/// How long things take. Tests shorten them.
#[derive(Clone)]
struct Timing {
    /// How often what's shown is brought up to date with the clock, and whether it's time to
    /// ask is looked at. Until the home has a location, also how often that's asked.
    tick: Duration,
    /// How often the home's location is asked again once it has one, in ticks.
    place_every: u32,
    /// Seconds since 1970.
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Up to how many seconds late a request goes out, so homes don't all ask at once.
    jitter: i64,
}

impl Timing {
    fn real() -> Self {
        Self {
            tick: Duration::from_secs(30),
            place_every: 10,
            now: Arc::new(|| jiff::Timestamp::now().as_second()),
            jitter: 5 * 60,
        }
    }
}

/// The shortest time between two rounds of requests, in seconds.
const EVERY: i64 = 3600;

/// How long to wait after a first failure, in seconds; doubled for each one after it, up to
/// [`LONGEST`].
const AFTER_FAILURE: i64 = 30 * 60;

/// The longest it waits, in seconds.
const LONGEST: i64 = 6 * 3600;

/// How old a forecast may get, in seconds, before it's no longer shown.
const STALE: i64 = 24 * 3600;

const KEY: &str = "forecast";

/// What is kept between runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// What the forecast is for, as it was asked. Another place, or other panels, starts afresh.
    asked: String,
    /// One for each array.
    arrays: Vec<Days>,
    /// When it was fetched.
    at: i64,
    /// Not to be asked again before this.
    next_at: i64,
    failures: u32,
    /// Why the last time it asked came to nothing.
    trouble: Option<Trouble>,
}

async fn drive(
    settings: Settings,
    mut ctx: ProtocolContext,
    service: Service,
    timing: Timing,
) -> Result<(), ProtocolError> {
    let mut saved: Saved = match ctx.load(KEY).await {
        Ok(Some(value)) => serde_json::from_value(value).unwrap_or_default(),
        Ok(None) | Err(_) => Saved::default(),
    };
    let mut shown = Shown::new(
        map::device().map_err(ProtocolError::new)?,
        map::entities().map_err(ProtocolError::new)?,
    );
    let mut whereabouts = Whereabouts::new(timing.place_every);
    loop {
        match whereabouts.look(&ctx).await {
            Ok(spot) => {
                let now = (timing.now)();
                saved.settle(&spot, &settings.arrays);
                // A clock set back must not leave it waiting for a time long after.
                if now >= saved.next_at || saved.next_at > now + 2 * LONGEST {
                    let answer = tokio::select! {
                        answer = ask_all(&service, &spot, &settings.arrays) => answer,
                        () = ctx.stopped() => return Ok(()),
                    };
                    saved.take(answer, now, timing.jitter);
                    if let Err(why) = ctx.store(KEY, serde_json::to_value(&saved)?).await {
                        tracing::warn!(%why, "could not keep the forecast for the next start");
                    }
                }
                match spot.days(now) {
                    Some([today, tomorrow])
                        if !saved.arrays.is_empty() && now - saved.at < STALE =>
                    {
                        let states = map::states(&saved.arrays, [today.date, tomorrow.date])
                            .map_err(ProtocolError::new)?;
                        shown.show(&ctx, states).await?;
                    }
                    _ => shown.hide(&ctx).await?,
                }
                let health = match saved.trouble {
                    Some(trouble) => Health::Degraded(format!(
                        "No new forecast: {trouble}. Irori will try again."
                    )),
                    None => Health::Running,
                };
                shown.health(&ctx, health).await;
            }
            Err(why) => {
                shown.hide(&ctx).await?;
                shown.health(&ctx, Health::Degraded(why)).await;
            }
        }

        tokio::select! {
            () = tokio::time::sleep(timing.tick) => {}
            // It has nothing to command: dropping a call says so.
            incoming = ctx.next() => if incoming.is_none() { return Ok(()) },
        }
    }
}

/// One array after another, as Forecast.Solar asks. Any that fails fails the round: half the
/// panels' energy would look like a cloudy day.
async fn ask_all(service: &Service, spot: &Spot, arrays: &[Array]) -> Result<Vec<Days>, Trouble> {
    let mut answers = Vec::with_capacity(arrays.len());
    for array in arrays {
        answers.push(service.ask(spot, array).await?);
    }
    Ok(answers)
}

impl Saved {
    /// Starts afresh when the home or its panels aren't what the forecast is for. The wait
    /// for the request limit stays: that is for the internet address, not for what was asked.
    fn settle(&mut self, spot: &Spot, arrays: &[Array]) {
        let asked = format!("{},{},{arrays:?}", spot.latitude(), spot.longitude());
        if self.asked != asked {
            let limited = matches!(self.trouble, Some(Trouble::Busy(_)));
            *self = Self {
                asked,
                next_at: if limited { self.next_at } else { 0 },
                trouble: self.trouble.filter(|_| limited),
                ..Self::default()
            };
        }
    }

    /// Takes in what asking came to, and says when to ask again.
    fn take(&mut self, answer: Result<Vec<Days>, Trouble>, now: i64, jitter: i64) {
        let late = if jitter > 0 {
            i64::from(subsecond()) % jitter
        } else {
            0
        };
        match answer {
            Ok(arrays) => {
                self.arrays = arrays;
                self.at = now;
                self.failures = 0;
                self.next_at = now + EVERY + late;
                self.trouble = None;
            }
            Err(trouble) => {
                let doubled = (AFTER_FAILURE << self.failures.min(8)).min(LONGEST);
                let wait = match trouble {
                    // The same question would get the same answer.
                    Trouble::Refused(_) | Trouble::NoData => LONGEST,
                    Trouble::Busy(until) => {
                        let asked = until.map_or(EVERY, |until| until - now);
                        asked.clamp(60, LONGEST).max(doubled)
                    }
                    _ => doubled,
                };
                self.failures = self.failures.saturating_add(1);
                self.next_at = now + wait + late;
                tracing::warn!("no new forecast: {trouble}");
                self.trouble = Some(trouble);
            }
        }
    }
}

/// The service's address. A debug build takes a stand-in on this machine instead, to try the
/// extension without asking the real one.
fn base() -> String {
    #[cfg(debug_assertions)]
    if let Ok(stand_in) = std::env::var("IRORI_FORECAST_SOLAR_BASE")
        && stand_in.starts_with("http://127.0.0.1:")
    {
        tracing::warn!("using a stand-in for Forecast.Solar at {stand_in}");
        return stand_in;
    }
    service::BASE.to_owned()
}

/// Different enough from one home to the next to spread requests out.
fn subsecond() -> u32 {
    jiff::Timestamp::now().subsec_nanosecond().unsigned_abs() / 1000
}
