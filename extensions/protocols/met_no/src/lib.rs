//! The weather and its forecast at the home, from MET Norway's Locationforecast: a service for
//! any place on earth that needs no account.
//!
//! One device, with the weather now and the rain and temperatures of today and tomorrow. The
//! forecast is fetched every three hours, as MET Norway asks, and kept across restarts, so
//! neither a restart nor a crash asks sooner. In between, what's shown moves with the clock:
//! the hour that is now, and at midnight tomorrow becomes today.
//!
//! The location is the home's own, rounded to about a kilometre before it's sent, and is never
//! logged.

mod forecast;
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

use crate::forecast::Step;
use crate::service::{Service, Trouble};
use crate::settings::Settings;

/// The MET Norway weather extension.
#[derive(Debug)]
pub struct MetNo;

impl Protocol for MetNo {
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
            jitter: 15 * 60,
        }
    }
}

/// The shortest time between two requests. MET Norway asks for no more than one every three
/// hours outside the Nordic countries.
const EVERY: i64 = 3 * 3600;

/// How long to wait after a first failure, in seconds; doubled for each one after it, up to
/// [`EVERY`].
const AFTER_FAILURE: i64 = 10 * 60;

/// How old a forecast may get, in seconds, before it's no longer shown.
const STALE: i64 = 24 * 3600;

const KEY: &str = "forecast";

/// What is kept between runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// Where the forecast is for, as it was asked. Another place starts afresh.
    place: String,
    /// The altitude it was asked with.
    altitude: Option<i32>,
    steps: Vec<Step>,
    last_modified: Option<String>,
    /// When MET Norway last said this is the forecast.
    confirmed_at: i64,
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
                saved.settle(&spot, settings.altitude);
                // A clock set back must not leave it waiting for a time long after.
                if now >= saved.next_at || saved.next_at > now + EVERY + LONGEST_EXPIRY {
                    let since = saved
                        .last_modified
                        .as_deref()
                        .filter(|_| !saved.steps.is_empty());
                    let answer = tokio::select! {
                        answer = service.ask(&spot, settings.altitude, since, now) => answer,
                        () = ctx.stopped() => return Ok(()),
                    };
                    let today = spot.days(now).map_or(now, |[today, _]| today.start);
                    saved.take(answer, today, now, timing.jitter);
                    if let Err(why) = ctx.store(KEY, serde_json::to_value(&saved)?).await {
                        tracing::warn!(%why, "could not keep the forecast for the next start");
                    }
                }
                match spot.days(now) {
                    Some(days) if !saved.steps.is_empty() && now - saved.confirmed_at < STALE => {
                        let states =
                            map::states(&saved.steps, days, now).map_err(ProtocolError::new)?;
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

/// The furthest off an `Expires` is believed, in seconds.
const LONGEST_EXPIRY: i64 = 12 * 3600;

impl Saved {
    /// Starts afresh when the home isn't where the forecast is for. For another altitude it only
    /// asks again: what there is stays, or the rain of today's past hours would be lost. The wait
    /// after a refusal or at the request limit stays: that is for who asks, not for what was asked.
    fn settle(&mut self, spot: &Spot, altitude: Option<i32>) {
        let place = format!("{},{}", spot.latitude(), spot.longitude());
        if self.place == place && self.altitude == altitude {
            return;
        }
        if self.place != place {
            self.steps = Vec::new();
            self.confirmed_at = 0;
        }
        self.place = place;
        self.altitude = altitude;
        self.last_modified = None;
        self.failures = 0;
        if !matches!(self.trouble, Some(Trouble::Refused | Trouble::Busy)) {
            self.next_at = 0;
            self.trouble = None;
        }
    }

    /// Takes in what asking came to, and says when to ask again.
    fn take(
        &mut self,
        answer: Result<service::Answer, Trouble>,
        today: i64,
        now: i64,
        jitter: i64,
    ) {
        let late = if jitter > 0 {
            i64::from(subsecond()) % jitter
        } else {
            0
        };
        match answer {
            Ok(answer) => {
                if let Some(steps) = answer.steps {
                    self.steps = forecast::merge(std::mem::take(&mut self.steps), steps, today);
                    self.last_modified = answer.last_modified;
                }
                self.confirmed_at = now;
                self.failures = 0;
                let expires = answer.expires.unwrap_or(0).min(now + LONGEST_EXPIRY);
                self.next_at = expires.max(now + EVERY) + late;
                self.trouble = None;
            }
            Err(trouble) => {
                let doubled = AFTER_FAILURE << self.failures.min(8);
                let wait = match trouble {
                    // Asking on would only make it worse.
                    Trouble::Refused | Trouble::Busy => EVERY,
                    _ => doubled,
                };
                self.failures = self.failures.saturating_add(1);
                self.next_at = now + wait.min(EVERY) + late;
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
    if let Ok(stand_in) = std::env::var("IRORI_MET_NO_BASE")
        && stand_in.starts_with("http://127.0.0.1:")
    {
        tracing::warn!("using a stand-in for MET Norway's service at {stand_in}");
        return stand_in;
    }
    service::BASE.to_owned()
}

/// Different enough from one home to the next to spread requests out.
fn subsecond() -> u32 {
    jiff::Timestamp::now().subsec_nanosecond().unsigned_abs() / 1000
}
