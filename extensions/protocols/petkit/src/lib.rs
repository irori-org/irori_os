//! PetKit feeders and litter boxes, through PetKit's cloud.
//!
//! One device is one PetKit device, keyed by PetKit's id for it. Each is read with one call,
//! one device at a time, paced so the day's share of calls (a person sets it; PetKit publishes no
//! limit) lasts until midnight UTC, and never more often than once a minute.
//!
//! Signing in is what needs care: another app on the same account (Home Assistant's PetKit
//! integration, or the PetKit app) may be signed out by it, and sign Irori out in turn. So the
//! session is kept across restarts, Irori signs in at most once every quarter hour and a few times
//! a day, and says plainly when another app keeps ending its session.
//!
//! A feed is never sent twice on its own: when PetKit's answer doesn't say whether it went out,
//! the call fails and says so. The one retry is after PetKit refused the session outright, which
//! it does before acting on anything.

mod cloud;
mod map;
mod model;
mod network;
pub mod settings;

#[cfg(test)]
mod demo;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use irori_cloud::{Backoff, Budget, Period};
use irori_protocol::{
    AvailabilityTarget, Health, IncomingCall, Protocol, ProtocolContext, ProtocolError,
    ServiceError,
};
use irori_types::{
    Availability, ContextId, DeviceDescription, EntityDescription, Name, ObjectId, StateReport,
    UniqueId, Unmodeled,
};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::cloud::{Cloud, CloudError, Listed, Session};
use crate::map::Command;
use crate::model::{Family, Reading};
use crate::settings::{Account, Settings};

/// The PetKit protocol.
#[derive(Debug)]
pub struct PetKit;

impl Protocol for PetKit {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let cloud = match settings.account() {
            Some(account) => {
                let http = cloud::http_client(concat!("irori-petkit/", env!("CARGO_PKG_VERSION")))
                    .map_err(|error| ProtocolError::new(format!("no HTTPS client: {error}")))?;
                Some(passport_override(Cloud::new(
                    http,
                    cloud::PASSPORT,
                    account,
                )))
            }
            None => None,
        };
        drive(settings, ctx, cloud, Timing::REAL).await
    }
}

/// How long things take. Tests shorten them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// After a feed, how long until the feeder is read again to show it.
    pub recheck: Duration,
    /// How often the device list is fetched again, for devices added or removed in the app.
    pub relist: Duration,
    /// The shortest gap between two calls while polling, whatever the budget allows.
    pub min_gap: Duration,
    /// The shortest time between two reads of the same device.
    pub per_device: Duration,
    /// The shortest time between two sign-ins. Each may sign out another app on the account.
    pub sign_in_gap: Duration,
    /// A session ended this soon after signing in was ended by another app signing in.
    pub contested: Duration,
    /// The time, in seconds since 1970. Tests fix it.
    pub now: fn() -> u64,
}

impl Timing {
    const REAL: Timing = Timing {
        recheck: Duration::from_secs(8),
        relist: Duration::from_secs(6 * 3600),
        min_gap: Duration::from_secs(5),
        per_device: Duration::from_secs(60),
        sign_in_gap: Duration::from_secs(15 * 60),
        contested: Duration::from_secs(3600),
        now: unix_now,
    };
}

/// Calls kept back from polling for feeds, out of every hundred.
const COMMAND_RESERVE_PERCENT: u64 = 10;

/// The most times a day Irori tries to sign in, failed tries included. Past it, it waits for the
/// next day (UTC) rather than keep signing another app out, or keep sending the password to a
/// server that refuses it.
pub const SIGN_INS_A_DAY: u64 = 6;

/// What the extension keeps between runs, beside each device's reading.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ledger {
    budget: Budget,
    /// Sign-in attempts today, failed ones included.
    sign_ins: Budget,
    /// When it last signed in, in seconds since 1970.
    #[serde(default)]
    signed_in_at: Option<u64>,
    /// When it last tried to sign in, whether or not that worked. The gap between attempts is
    /// counted from here, so neither failures nor a restart make it try sooner.
    #[serde(default)]
    tried_at: Option<u64>,
    #[serde(default)]
    session: Option<Session>,
    /// Which account the session is for (a hash of its email and region), so a change of
    /// account in the settings doesn't use the old one's session.
    #[serde(default)]
    session_for: Option<String>,
}

const LEDGER_KEY: &str = "ledger";
const DEVICES_KEY: &str = "devices";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Saved {
    listed: Listed,
    reading: Reading,
    /// A feeder's feed amount, in grams.
    #[serde(default = "default_amount")]
    amount: u32,
}

fn default_amount() -> u32 {
    map::DEFAULT_FEED_GRAMS
}

#[derive(Debug)]
struct Known {
    listed: Listed,
    family: Family,
    reading: Reading,
    described: bool,
    /// The firmware it was described with.
    firmware: Option<String>,
    available: bool,
    last_read: Option<Instant>,
    /// Reads PetKit refused in a row.
    refusals: u32,
    /// A feeder's feed amount, in grams: what "Serve" dispenses.
    amount: u32,
}

/// Refused reads in a row after which a device is marked unavailable, so a reading that stopped
/// updating doesn't keep looking current.
const REFUSALS_BEFORE_UNAVAILABLE: u32 = 3;

/// The shortest pause in reading after PetKit says it is busy.
const BUSY_PAUSE: Duration = Duration::from_secs(30);

/// What's keeping the extension from working as it should.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Trouble {
    NoAccount,
    BadLogin,
    NoRegion(String),
    StrangeGateway(String),
    /// PetKit refused the sign-in with a code Irori doesn't know: perhaps a locked account or a
    /// captcha. Trying again could make it worse, so it waits for the settings to be saved.
    LoginRefused(String),
    /// Another app keeps ending Irori's session.
    Contested,
    /// No more sign-ins today.
    SignInsSpent,
    /// The day's share of calls is used up.
    Spent,
    Unreachable(String),
}

/// Work done off the loop, coming back.
enum Done {
    SignedIn(Result<Session, CloudError>),
    Listed {
        session: Session,
        result: Result<(Vec<Listed>, u64), CloudError>,
    },
    Detail {
        id: String,
        session: Session,
        result: Result<serde_json::Value, CloudError>,
        caused_by: Option<ContextId>,
    },
    /// A feed went out: read the feeder again soon, on behalf of the call.
    Fed {
        id: String,
        caused_by: ContextId,
    },
    /// PetKit refused the session before acting on the call: sign in and send it once more.
    Again {
        session: Session,
        call: IncomingCall,
    },
    /// A call failed in a way that says something about the account.
    Failed {
        session: Session,
        error: CloudError,
    },
    Recheck {
        id: String,
        caused_by: ContextId,
    },
}

struct World {
    ctx: ProtocolContext,
    cloud: Option<Cloud>,
    timing: Timing,
    ledger: Ledger,
    devices: BTreeMap<String, Known>,
    listing: bool,
    listed_once: bool,
    relisted_for_missing: Option<Instant>,
    rotation: Vec<String>,
    next_in_rotation: usize,
    /// Devices not read yet this run, read before the paced rotation.
    sweep: VecDeque<String>,
    quiet_until: Option<Instant>,
    /// How long to pause reading after each busy or slow-down answer in a row.
    read_backoff: Backoff,
    trouble: Option<Trouble>,
    reported: Option<Health>,
    signing_in: bool,
    sign_in_backoff: Backoff,
    /// When to try signing in again, when it couldn't be now.
    next_sign_in: Option<Instant>,
    next_list: Option<Instant>,
    /// Calls waiting for a session, and whether each was already sent once.
    waiting: Vec<(IncomingCall, bool)>,
    readings_dirty: bool,
    ledger_dirty: bool,
    map_dirty: bool,
    done: mpsc::Sender<Done>,
}

pub(crate) async fn drive(
    settings: Settings,
    ctx: ProtocolContext,
    cloud: Option<Cloud>,
    timing: Timing,
) -> Result<(), ProtocolError> {
    let now = (timing.now)();
    let stored: Option<Ledger> = load(&ctx, LEDGER_KEY).await;
    let account = cloud.as_ref().map(|cloud| fingerprint(cloud.account()));
    let ledger = Ledger {
        budget: Budget::restored(
            stored.as_ref().map(|l| l.budget.clone()),
            Period::Day,
            u64::from(settings.daily_calls),
            now,
        ),
        sign_ins: Budget::restored(
            stored.as_ref().map(|l| l.sign_ins.clone()),
            Period::Day,
            SIGN_INS_A_DAY,
            now,
        ),
        signed_in_at: stored.as_ref().and_then(|l| l.signed_in_at),
        tried_at: stored.as_ref().and_then(|l| l.tried_at),
        session: stored
            .as_ref()
            .filter(|l| l.session_for.is_some() && l.session_for == account)
            .and_then(|l| l.session.clone())
            .filter(|session| session.expires_at > now + 60),
        session_for: account,
    };
    let saved: Vec<Saved> = load(&ctx, DEVICES_KEY).await.unwrap_or_default();
    let (done, mut finished) = mpsc::channel(64);
    let mut world = World {
        ctx,
        trouble: cloud.is_none().then_some(Trouble::NoAccount),
        cloud,
        timing,
        ledger,
        devices: BTreeMap::new(),
        listing: false,
        listed_once: false,
        relisted_for_missing: None,
        rotation: Vec::new(),
        next_in_rotation: 0,
        sweep: VecDeque::new(),
        quiet_until: None,
        read_backoff: Backoff::new(),
        reported: None,
        signing_in: false,
        sign_in_backoff: Backoff::new(),
        next_sign_in: None,
        next_list: None,
        waiting: Vec::new(),
        readings_dirty: false,
        ledger_dirty: false,
        map_dirty: false,
        done,
    };
    world.restore(saved).await;
    if world.cloud.is_some() {
        if world.ledger.session.is_some() {
            world.next_list = Some(Instant::now());
        } else {
            world.sign_in().await;
        }
    }
    world.report_health().await;

    let mut list_backoff = Backoff::new();
    let mut next_poll = Instant::now() + timing.min_gap;
    let mut save = tokio::time::interval(Duration::from_secs(60));
    save.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let list_at = world.next_list.unwrap_or_else(far_future);
        let sign_in_at = world.next_sign_in.unwrap_or_else(far_future);
        tokio::select! {
            call = world.ctx.next_call() => {
                let Some(call) = call else { break };
                world.command(call, false).await;
            }
            _ = tokio::time::sleep_until(list_at), if world.next_list.is_some() => {
                world.next_list = None;
                world.list();
            }
            _ = tokio::time::sleep_until(sign_in_at), if world.next_sign_in.is_some() => {
                world.next_sign_in = None;
                world.sign_in().await;
            }
            _ = tokio::time::sleep_until(next_poll) => {
                world.poll_next().await;
                next_poll = Instant::now() + world.gap();
            }
            Some(done) = finished.recv() => match done {
                Done::SignedIn(result) => world.signed_in(result).await,
                Done::Listed { session, result } => {
                    world.listing = false;
                    match result {
                        Ok((list, calls)) => {
                            list_backoff.succeeded();
                            world.spend(calls.saturating_sub(1));
                            world.worked();
                            world.adopt(list).await;
                            world.next_list = Some(Instant::now() + timing.relist);
                        }
                        Err(error) => {
                            let wait = list_backoff.failed().max(world.wait_for(&error));
                            world.failed(&session, error).await;
                            if world.ledger.session.is_some() {
                                world.next_list = Some(Instant::now() + wait);
                            }
                        }
                    }
                }
                Done::Detail { id, session, result, caused_by } => {
                    world.detail(&id, &session, result, caused_by).await;
                }
                Done::Fed { id, caused_by } => {
                    world.worked();
                    let done = world.done.clone();
                    let wait = timing.recheck;
                    tokio::spawn(async move {
                        tokio::time::sleep(wait).await;
                        let _ = done.send(Done::Recheck { id, caused_by }).await;
                    });
                }
                Done::Recheck { id, caused_by } => world.read(&id, Some(caused_by)),
                Done::Again { session, call } => {
                    world.failed(&session, CloudError::SessionExpired).await;
                    world.command(call, true).await;
                }
                Done::Failed { session, error } => world.failed(&session, error).await,
            },
            _ = save.tick() => world.save().await,
        }
        world.report_health().await;
    }
    world.save().await;
    Ok(())
}

impl World {
    fn now(&self) -> u64 {
        (self.timing.now)()
    }

    fn spend(&mut self, calls: u64) {
        if calls > 0 {
            let now = self.now();
            self.ledger.budget.spend(calls, now);
            self.ledger_dirty = true;
        }
    }

    /// A call went through: whatever kept PetKit from answering is over.
    fn worked(&mut self) {
        self.read_backoff.succeeded();
        if matches!(self.trouble, Some(Trouble::Unreachable(_))) {
            self.trouble = None;
        }
        // Another app ending the session is over once a session has outlived the window it was
        // ended in; a call that works right after signing in again says nothing about that.
        let now = self.now();
        let lasted = self
            .ledger
            .signed_in_at
            .is_some_and(|at| now.saturating_sub(at) >= self.timing.contested.as_secs());
        if self.trouble == Some(Trouble::Contested) && lasted {
            self.trouble = None;
        }
    }

    fn wait_for(&self, error: &CloudError) -> Duration {
        match error {
            CloudError::TooMany(after) => after.unwrap_or(Duration::from_secs(60)),
            _ => Duration::ZERO,
        }
    }

    /// Signs in, when it may: not while one is on its way, not sooner than the gap after the
    /// last one, and not more than [`SIGN_INS_A_DAY`] times a day. When it may not yet, it's
    /// tried again when it may.
    async fn sign_in(&mut self) {
        let Some(cloud) = self.cloud.clone() else {
            return;
        };
        if self.signing_in || self.ledger.session.is_some() {
            return;
        }
        if self.needs_settings() {
            // Another try would fail the same way, and a wrong password tried again and again
            // may lock the account. New settings restart the extension.
            self.refuse_waiting_for_trouble();
            return;
        }
        if self.next_sign_in.is_some_and(|at| at > Instant::now()) {
            // Waiting out a back-off, or a time PetKit asked for; the timer tries again then.
            self.refuse_waiting_for_trouble();
            return;
        }
        let now = self.now();
        self.ledger.sign_ins.roll(now);
        if self.ledger.sign_ins.remaining() == 0 {
            self.trouble = Some(Trouble::SignInsSpent);
            let wait = self.ledger.sign_ins.resets_at().saturating_sub(now) + 60;
            self.next_sign_in = Some(Instant::now() + Duration::from_secs(wait));
            self.refuse_waiting("Daily PetKit sign-in limit reached");
            return;
        }
        let since = self
            .ledger
            .tried_at
            .max(self.ledger.signed_in_at)
            .map_or(u64::MAX, |at| now.saturating_sub(at));
        let gap = self.timing.sign_in_gap.as_secs();
        if since < gap {
            self.next_sign_in = Some(Instant::now() + Duration::from_secs(gap - since));
            self.refuse_waiting("Not signed in to PetKit. Sign-in is retried shortly");
            return;
        }
        self.signing_in = true;
        // Counted when tried, not when it works: a login that keeps failing is rationed too.
        self.ledger.sign_ins.spend(1, now);
        self.ledger.tried_at = Some(now);
        // The passport server, then the login.
        self.spend(2);
        // Saved before the login goes out, so a crash right after can't forget the attempt and
        // send the login again on the next start.
        self.save_ledger().await;
        let done = self.done.clone();
        tokio::spawn(async move {
            let _ = done.send(Done::SignedIn(cloud.sign_in(now).await)).await;
        });
    }

    async fn signed_in(&mut self, result: Result<Session, CloudError>) {
        self.signing_in = false;
        let now = self.now();
        match result {
            Ok(session) => {
                self.sign_in_backoff.succeeded();
                self.ledger.signed_in_at = Some(now);
                self.ledger.session = Some(session);
                self.save_ledger().await;
                if matches!(
                    self.trouble,
                    Some(Trouble::SignInsSpent | Trouble::Unreachable(_))
                ) {
                    self.trouble = None;
                }
                // A failed listing that ended the session left no relist due.
                if !self.listing && self.next_list.is_none() {
                    self.next_list = Some(if self.listed_once {
                        Instant::now() + self.timing.relist
                    } else {
                        Instant::now()
                    });
                }
                for (call, again) in std::mem::take(&mut self.waiting) {
                    self.command(call, again).await;
                }
            }
            Err(error) => {
                match &error {
                    CloudError::BadLogin => {
                        tracing::warn!("PetKit refused the email and password");
                        self.trouble = Some(Trouble::BadLogin);
                    }
                    CloudError::NoRegion => {
                        let region = self
                            .cloud
                            .as_ref()
                            .map(|cloud| cloud.account().region.clone())
                            .unwrap_or_default();
                        self.trouble = Some(Trouble::NoRegion(region));
                    }
                    CloudError::StrangeGateway(host) => {
                        tracing::warn!(
                            "PetKit named an unknown server ({host}); not signing in there"
                        );
                        self.trouble = Some(Trouble::StrangeGateway(host.clone()));
                    }
                    CloudError::Refused { .. } => {
                        tracing::warn!("PetKit refused the sign-in: {}", error.describe());
                        self.trouble = Some(Trouble::LoginRefused(error.describe()));
                    }
                    other => {
                        if other.never_reached() {
                            // Nothing reached PetKit: the attempt doesn't count against the day's
                            // sign-ins, so a network outage can't use them all up. The gap still
                            // applies.
                            self.ledger.sign_ins.refund(1, now);
                            self.save_ledger().await;
                        }
                        if !matches!(
                            self.trouble,
                            Some(Trouble::Contested | Trouble::SignInsSpent)
                        ) {
                            self.trouble = Some(Trouble::Unreachable(other.describe()));
                        }
                        let wait = self.sign_in_backoff.failed().max(self.wait_for(other));
                        self.next_sign_in = Some(Instant::now() + wait);
                    }
                }
                self.refuse_waiting(&format!("PetKit sign-in failed: {}", error.describe()));
            }
        }
    }

    /// Whether signing in waits for the settings to be saved again.
    fn needs_settings(&self) -> bool {
        matches!(
            self.trouble,
            Some(
                Trouble::BadLogin
                    | Trouble::NoRegion(_)
                    | Trouble::StrangeGateway(_)
                    | Trouble::LoginRefused(_)
            )
        )
    }

    /// Answers every call waiting for a session with what's keeping Irori from signing in.
    fn refuse_waiting_for_trouble(&mut self) {
        if self.waiting.is_empty() {
            return;
        }
        let why = self
            .trouble_message()
            .unwrap_or_else(|| "Not signed in to PetKit. Sign-in is retried later".to_owned());
        self.refuse_waiting(&why);
    }

    /// Answers every call waiting for a session.
    fn refuse_waiting(&mut self, why: &str) {
        for (call, _) in self.waiting.drain(..) {
            call.reply(Err(ServiceError::unavailable(why.to_owned())));
        }
    }

    /// A call made with `session` failed.
    async fn failed(&mut self, session: &Session, error: CloudError) {
        match error {
            CloudError::SessionExpired => {
                if self.ledger.session.as_ref() != Some(session) {
                    // Already dropped, or a newer one is in use.
                    return;
                }
                let now = self.now();
                let soon = self
                    .ledger
                    .signed_in_at
                    .is_some_and(|at| now.saturating_sub(at) < self.timing.contested.as_secs());
                if soon {
                    tracing::warn!(
                        "PetKit ended Irori's session soon after it signed in: another app is probably signed in to the same account"
                    );
                    self.trouble = Some(Trouble::Contested);
                } else {
                    tracing::info!("PetKit's session ended; signing in again");
                }
                self.ledger.session = None;
                self.save_ledger().await;
                self.sign_in().await;
            }
            CloudError::TooMany(_) => {
                let pause = self.read_backoff.failed().max(self.wait_for(&error));
                self.quiet_until = Some(Instant::now() + pause);
            }
            CloudError::Busy => {
                let pause = self.read_backoff.failed().max(BUSY_PAUSE);
                self.quiet_until = Some(Instant::now() + pause);
                if self.trouble.is_none() {
                    self.trouble = Some(Trouble::Unreachable(error.describe()));
                }
            }
            CloudError::Unreachable(_) if self.trouble.is_none() => {
                self.trouble = Some(Trouble::Unreachable(error.describe()));
            }
            _ => {}
        }
    }

    /// Fetches the device list, off the loop.
    fn list(&mut self) {
        let (Some(cloud), Some(session)) = (self.cloud.clone(), self.ledger.session.clone()) else {
            return;
        };
        if self.listing {
            return;
        }
        self.listing = true;
        self.spend(1);
        let now = self.now();
        let done = self.done.clone();
        tokio::spawn(async move {
            let result = cloud.devices(&session, now).await;
            let _ = done.send(Done::Listed { session, result }).await;
        });
    }

    /// Describes the devices the last run knew and reports their last readings, before PetKit
    /// has answered anything.
    async fn restore(&mut self, saved: Vec<Saved>) {
        for saved in saved {
            let Some(family) = Family::of(&saved.listed.device_type) else {
                continue;
            };
            let mut known = Known {
                listed: saved.listed,
                family,
                reading: saved.reading,
                amount: map::grams_of(f64::from(saved.amount)).unwrap_or(map::DEFAULT_FEED_GRAMS),
                described: false,
                firmware: None,
                available: true,
                last_read: None,
                refusals: 0,
            };
            if self.describe(&mut known).await.is_ok() {
                self.report(&known, None, true);
            }
            self.sweep.push_back(known.listed.id.clone());
            self.devices.insert(known.listed.id.clone(), known);
        }
        self.draw().await;
        self.rotate();
    }

    async fn adopt(&mut self, list: Vec<Listed>) {
        self.listed_once = true;
        let ids: Vec<&str> = list.iter().map(|d| d.id.as_str()).collect();
        let gone: Vec<String> = self
            .devices
            .keys()
            .filter(|id| !ids.contains(&id.as_str()))
            .cloned()
            .collect();
        for id in gone {
            self.devices.remove(&id);
            self.readings_dirty = true;
            if let Ok(unique_id) = UniqueId::try_from(id.as_str()) {
                let _ = self.ctx.remove_device(unique_id).await;
            }
        }
        let mut unmodeled = Vec::new();
        for listed in list {
            let Some(family) = Family::of(&listed.device_type) else {
                unmodeled.push(Unmodeled {
                    device_unique_id: None,
                    platform: platform(&listed.device_type),
                    name: Name::try_from(listed.name.as_str()).ok(),
                    reason: Some(format!(
                        "Irori doesn't read PetKit's {} yet",
                        model::readable(&listed.device_type)
                    )),
                });
                continue;
            };
            if self
                .devices
                .get(&listed.id)
                .is_some_and(|known| known.listed == listed)
            {
                continue;
            }
            let mut known = match self.devices.remove(&listed.id) {
                Some(known) => Known {
                    listed,
                    family,
                    described: false,
                    ..known
                },
                None => {
                    self.sweep.push_back(listed.id.clone());
                    Known {
                        listed,
                        family,
                        reading: Reading::default(),
                        amount: map::DEFAULT_FEED_GRAMS,
                        described: false,
                        firmware: None,
                        available: true,
                        last_read: None,
                        refusals: 0,
                    }
                }
            };
            self.readings_dirty = true;
            if self.describe(&mut known).await.is_ok() {
                self.report(&known, None, true);
            }
            self.devices.insert(known.listed.id.clone(), known);
        }
        self.ctx.set_unmodeled(unmodeled).await;
        self.draw().await;
        self.rotate();
    }

    async fn describe(&self, known: &mut Known) -> Result<(), ()> {
        let device_id = UniqueId::try_from(known.listed.id.as_str()).map_err(drop)?;
        let model = model::readable(&known.listed.device_type).to_owned();
        let name = Name::try_from(known.listed.name.as_str())
            .or_else(|_| Name::try_from(model.as_str()))
            .map_err(drop)?;
        let device = DeviceDescription {
            unique_id: device_id.clone(),
            name,
            manufacturer: Some("PetKit".into()),
            model: Some(model),
            sw_version: known.reading.firmware.clone(),
            hw_version: None,
            serial_number: None,
            suggested_area: None,
            via_device_unique_id: None,
            connections: Vec::new(),
        };
        if self.ctx.describe_device(device).await.is_err() {
            tracing::warn!("a PetKit device couldn't be added");
            return Err(());
        }
        known.firmware = known.reading.firmware.clone();
        if !known.described {
            for entity in map::entities(known.family) {
                let description = EntityDescription {
                    room_of: None,
                    unique_id: entity_id(&known.listed.id, entity.key)?,
                    name: Name::try_from(entity.name).ok(),
                    device_unique_id: Some(device_id.clone()),
                    suggested_object_id: None,
                    capabilities: entity.capabilities,
                    entity_category: entity.category,
                    description: None,
                    table: None,
                };
                if self.ctx.describe_entity(description).await.is_err() {
                    tracing::warn!("a PetKit entity couldn't be added");
                }
            }
            known.described = true;
        }
        Ok(())
    }

    fn report(&self, known: &Known, caused_by: Option<ContextId>, replayed: bool) {
        for entity in map::entities(known.family) {
            let Some(state) = map::state(entity.key, &known.reading, known.amount) else {
                continue;
            };
            let Ok(unique_id) = entity_id(&known.listed.id, entity.key) else {
                continue;
            };
            self.ctx.report_state(StateReport {
                unique_id,
                state: Some(state),
                attributes: BTreeMap::new(),
                caused_by: caused_by.clone(),
                replayed,
            });
        }
    }

    async fn draw(&mut self) {
        let map = network::draw(
            self.devices
                .values()
                .map(|known| (&known.listed, known.reading.signal)),
        );
        self.ctx.set_networks(vec![map]).await;
        self.map_dirty = false;
    }

    fn rotate(&mut self) {
        let rotation: Vec<String> = self.devices.keys().cloned().collect();
        if rotation == self.rotation {
            return;
        }
        self.next_in_rotation = if rotation.is_empty() {
            0
        } else {
            self.next_in_rotation % rotation.len()
        };
        self.rotation = rotation;
    }

    fn reserve(&self) -> u64 {
        self.ledger.budget.limit() * COMMAND_RESERVE_PERCENT / 100
    }

    /// How long until the next read: the day's share spread to midnight UTC, a minute per
    /// device at the least, and longer while PetKit asked to be left alone.
    fn gap(&self) -> Duration {
        let devices = u32::try_from(self.rotation.len().max(1)).unwrap_or(u32::MAX);
        let floor = self.timing.min_gap.max(self.timing.per_device / devices);
        let pace = if self.sweep.is_empty() {
            self.ledger
                .budget
                .pace(self.now(), 1, self.reserve(), floor)
        } else {
            self.timing.min_gap
        };
        match self.quiet_until {
            Some(until) if until > Instant::now() => pace.max(until - Instant::now()),
            _ => pace,
        }
    }

    async fn poll_next(&mut self) {
        if self.cloud.is_none() || self.rotation.is_empty() {
            return;
        }
        if self.ledger.session.is_none() {
            self.sign_in().await;
            return;
        }
        if self.quiet_until.is_some_and(|until| until > Instant::now()) {
            return;
        }
        let now = self.now();
        self.ledger.budget.roll(now);
        if self.ledger.budget.remaining() <= self.reserve() {
            if self.trouble.is_none() {
                self.trouble = Some(Trouble::Spent);
            }
            return;
        }
        if self.trouble == Some(Trouble::Spent) {
            self.trouble = None;
        }
        while let Some(id) = self.sweep.pop_front() {
            if self.devices.contains_key(&id) {
                self.read(&id, None);
                return;
            }
        }
        for _ in 0..self.rotation.len() {
            let id = self.rotation[self.next_in_rotation % self.rotation.len()].clone();
            self.next_in_rotation = (self.next_in_rotation + 1) % self.rotation.len();
            let fresh = self
                .devices
                .get(&id)
                .and_then(|known| known.last_read)
                .is_some_and(|at| at.elapsed() < self.timing.per_device);
            if !fresh {
                self.read(&id, None);
                return;
            }
        }
    }

    fn read(&mut self, id: &str, caused_by: Option<ContextId>) {
        let (Some(cloud), Some(session)) = (self.cloud.clone(), self.ledger.session.clone()) else {
            return;
        };
        let Some(known) = self.devices.get_mut(id) else {
            return;
        };
        known.last_read = Some(Instant::now());
        let listed = known.listed.clone();
        self.spend(1);
        let now = self.now();
        let done = self.done.clone();
        tokio::spawn(async move {
            let result = cloud.detail(&session, &listed, now).await;
            let _ = done
                .send(Done::Detail {
                    id: listed.id,
                    session,
                    result,
                    caused_by,
                })
                .await;
        });
    }

    async fn detail(
        &mut self,
        id: &str,
        session: &Session,
        result: Result<serde_json::Value, CloudError>,
        caused_by: Option<ContextId>,
    ) {
        match result {
            Ok(detail) => {
                self.worked();
                let Some(mut known) = self.devices.remove(id) else {
                    return;
                };
                let reading = Reading::from_detail(known.family, &detail);
                let online = reading.online.unwrap_or(true);
                known.refusals = 0;
                let signal_before = known.reading.signal.map(|dbm| dbm.round() as i64);
                known.reading.merge(reading);
                self.readings_dirty = true;
                if known.reading.signal.map(|dbm| dbm.round() as i64) != signal_before {
                    self.map_dirty = true;
                }
                if known.firmware != known.reading.firmware || !known.described {
                    let _ = self.describe(&mut known).await;
                }
                self.report(&known, caused_by, false);
                self.devices.insert(id.to_owned(), known);
                self.set_available(id, online).await;
            }
            Err(CloudError::NotFound) => {
                self.worked();
                if self
                    .relisted_for_missing
                    .is_none_or(|at| at.elapsed() >= self.timing.relist)
                {
                    self.relisted_for_missing = Some(Instant::now());
                    self.list();
                }
            }
            Err(error @ CloudError::Refused { .. }) => {
                self.worked();
                let Some(known) = self.devices.get_mut(id) else {
                    return;
                };
                known.refusals += 1;
                let refusals = known.refusals;
                if refusals >= REFUSALS_BEFORE_UNAVAILABLE {
                    tracing::warn!(
                        "PetKit refused {refusals} reads of device {id} in a row ({}); marking it unavailable",
                        error.describe()
                    );
                    self.set_available(id, false).await;
                } else {
                    tracing::debug!("a PetKit read failed: {}", error.describe());
                }
            }
            Err(error) => self.failed(session, error).await,
        }
    }

    async fn set_available(&mut self, id: &str, available: bool) {
        let Some(known) = self.devices.get_mut(id) else {
            return;
        };
        if known.available == available {
            return;
        }
        known.available = available;
        if let Ok(device) = UniqueId::try_from(id) {
            let _ = self
                .ctx
                .set_availability(
                    AvailabilityTarget::Device(device),
                    if available {
                        Availability::Available
                    } else {
                        Availability::Unavailable
                    },
                )
                .await;
        }
    }

    /// A service call. `again` when it was sent once and PetKit refused the session before
    /// acting on it.
    async fn command(&mut self, call: IncomingCall, again: bool) {
        let unique_id = call.call.unique_id.as_str().to_owned();
        let Some((id, key)) = unique_id.rsplit_once(':') else {
            call.reply(Err(ServiceError::failed(
                "No PetKit device has this entity",
            )));
            return;
        };
        let Some(known) = self.devices.get(id) else {
            call.reply(Err(ServiceError::failed(
                "No PetKit device has this entity",
            )));
            return;
        };
        let command = match map::command(
            known.family,
            key,
            &call.call.service,
            &known.reading,
            known.amount,
        ) {
            Ok(command) => command,
            Err(error) => {
                call.reply(Err(error));
                return;
            }
        };
        if let Command::SetAmount { grams } = command {
            // Kept here, not on the feeder: nothing goes to PetKit until "Serve".
            let caused_by = call.call.context.id.clone();
            if let Some(known) = self.devices.get_mut(id) {
                known.amount = grams;
            }
            self.readings_dirty = true;
            call.reply(Ok(()));
            if let Some(known) = self.devices.get(id) {
                self.report(known, Some(caused_by), false);
            }
            return;
        }
        let listed = known.listed.clone();
        let Some(cloud) = self.cloud.clone() else {
            call.reply(Err(ServiceError::unavailable(
                "Enter the PetKit account in the extension settings first",
            )));
            return;
        };
        let Some(session) = self.ledger.session.clone() else {
            self.waiting.push((call, again));
            self.sign_in().await;
            return;
        };
        self.spend(1);
        let now = self.now();
        let done = self.done.clone();
        let caused_by = call.call.context.id.clone();
        tokio::spawn(async move {
            let sent = match command {
                Command::Feed { grams } => cloud.feed(&session, &listed, grams, now).await,
                Command::Litter(litter) => cloud.control(&session, &listed, litter, now).await,
                Command::SetAmount { .. } => Ok(()),
            };
            match sent {
                Ok(()) => {
                    call.reply(Ok(()));
                    let _ = done
                        .send(Done::Fed {
                            id: listed.id,
                            caused_by,
                        })
                        .await;
                }
                Err(CloudError::SessionExpired) if !again => {
                    // Refused before it acted: safe to send once more, signed in afresh.
                    let _ = done.send(Done::Again { session, call }).await;
                }
                Err(error) => {
                    let reply = match &error {
                        CloudError::Busy | CloudError::Unreachable(_) => {
                            ServiceError::failed(format!(
                                "{}. The device may have carried out the command; it was not resent",
                                error.describe()
                            ))
                        }
                        CloudError::SessionExpired => ServiceError::unavailable(
                            "PetKit session expired. Another client may be signed in to the same account",
                        ),
                        _ => ServiceError::failed(error.describe()),
                    };
                    call.reply(Err(reply));
                    let _ = done.send(Done::Failed { session, error }).await;
                }
            }
        });
    }

    async fn report_health(&mut self) {
        let health = self
            .trouble_message()
            .map_or(Health::Running, Health::Degraded);
        if self.reported.as_ref() != Some(&health) {
            self.ctx.set_health(health.clone()).await;
            self.reported = Some(health);
        }
    }

    /// What the extension's health says, when something is wrong.
    fn trouble_message(&self) -> Option<String> {
        let message = match self.trouble.as_ref()? {
            Trouble::NoAccount => "Enter the PetKit account email address, password, country or region, and time zone in the extension settings.".to_owned(),
            Trouble::BadLogin => "PetKit rejected the email address or password. Check the extension settings.".to_owned(),
            Trouble::NoRegion(region) => format!(
                "No PetKit server exists for country or region {region:?}. Use the region shown for the account in the PetKit app, for example JP, US or DE."
            ),
            Trouble::StrangeGateway(host) => format!(
                "PetKit returned an unrecognized server ({host}). The password was not sent."
            ),
            Trouble::LoginRefused(why) => format!(
                "{why}. Sign-in is not retried. Check the account in the PetKit app, then save the extension settings to retry."
            ),
            Trouble::Contested => "PetKit ended the session shortly after sign-in. Another client, such as Home Assistant or the PetKit app, is likely signed in to the same account. Sign-in is retried at most every 15 minutes. To avoid this, use a second PetKit account with the devices shared to it.".to_owned(),
            Trouble::SignInsSpent => format!(
                "Daily sign-in limit reached ({SIGN_INS_A_DAY} attempts). The limit prevents repeatedly ending other clients' sessions. Sign-in resumes after 00:00 UTC."
            ),
            Trouble::Spent => "Daily PetKit call budget used. Readings resume after 00:00 UTC. Feed commands are still sent.".to_owned(),
            Trouble::Unreachable(why) => format!("{why}."),
        };
        Some(message)
    }

    async fn save_ledger(&mut self) {
        if let Ok(value) = serde_json::to_value(&self.ledger)
            && self.ctx.store(LEDGER_KEY, value).await.is_ok()
        {
            self.ledger_dirty = false;
        }
    }

    async fn save(&mut self) {
        if self.ledger_dirty {
            self.save_ledger().await;
        }
        if self.map_dirty {
            self.draw().await;
        }
        if !self.readings_dirty {
            return;
        }
        let saved: Vec<Saved> = self
            .devices
            .values()
            .map(|known| Saved {
                listed: known.listed.clone(),
                reading: known.reading.clone(),
                amount: known.amount,
            })
            .collect();
        if let Ok(value) = serde_json::to_value(&saved)
            && self.ctx.store(DEVICES_KEY, value).await.is_ok()
        {
            self.readings_dirty = false;
        }
    }
}

/// In a debug build only, `IRORI_PETKIT_PASSPORT` points the extension at a stand-in for PetKit's
/// cloud on this machine, for trying it in a scratch home without a real account. A release build
/// never reads it, and an address that isn't this machine's is ignored.
fn passport_override(cloud: Cloud) -> Cloud {
    #[cfg(debug_assertions)]
    if let Ok(passport) = std::env::var("IRORI_PETKIT_PASSPORT")
        && let Some(local) = passport.strip_prefix("http://127.0.0.1:")
        && local.trim_end_matches('/').parse::<u16>().is_ok()
    {
        tracing::warn!("using a stand-in for PetKit's cloud at {passport}");
        let passport = format!("{}/", passport.trim_end_matches('/'));
        return cloud.with_passport(passport).trusting("127.0.0.1");
    }
    cloud
}

/// Which account a session is for: only to notice that the settings name another account. It
/// isn't secret; an unsalted hash of an email address can be matched against a list of addresses.
fn fingerprint(account: &Account) -> String {
    let digest = Md5::digest(format!("{}|{}", account.email, account.region).as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn load<T: serde::de::DeserializeOwned>(ctx: &ProtocolContext, key: &str) -> Option<T> {
    let value = ctx.load(key).await.ok().flatten()?;
    serde_json::from_value(value).ok()
}

fn entity_id(device: &str, key: &str) -> Result<UniqueId, ()> {
    UniqueId::try_from(format!("{device}:{key}")).map_err(drop)
}

fn platform(device_type: &str) -> ObjectId {
    let slug: String = device_type
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    ObjectId::try_from(if slug.is_empty() {
        "device"
    } else {
        slug.as_str()
    })
    .unwrap_or_else(|_| ObjectId::try_from("device").expect("a valid object id"))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(365 * 86_400)
}
