//! Eufy Security cameras.
//!
//! Eufy publishes no API. The community's `eufy-sdk` speaks to Eufy's cloud and to the cameras
//! the way the Eufy app does; this extension runs it on a managed Node.js, behind a small script
//! ([`install`], [`link`]). What belongs to Irori is here: when to sign in ([`account`]), which
//! entities a camera has ([`model`]), and live video that ends by itself ([`live`]).
//!
//! **The cameras run on batteries.** They're asked nothing on a timer. A camera is woken for the
//! first listing after a start, for live video, and to change its guard mode; everything else
//! arrives by itself.

mod account;
mod h26x;
mod install;
mod link;
mod live;
mod model;
pub mod settings;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use irori_cloud::Backoff;
use irori_protocol::{
    AvailabilityTarget, Health, Incoming, IncomingAction, IncomingCall, IncomingLive,
    IncomingPicture, Picture, Protocol, ProtocolContext, ProtocolError, ServiceError,
};
use irori_types::{Availability, ContextId, Service, State, StateReport, UniqueId, Unmodeled};
use tokio::time::Instant;

use crate::account::{Ledger, NotNow};
use crate::link::{Failure, Link, Listed, Login, Message, Request};
use crate::live::{Over, Watch};
use crate::settings::{Account, Settings};

/// The Eufy protocol.
#[derive(Debug)]
pub struct Eufy;

impl Protocol for Eufy {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let Some(account) = settings.account() else {
            return idle(ctx).await;
        };
        ctx.set_health(Health::Degraded(
            "Installing Node.js and the Eufy library. This can take a few minutes".into(),
        ))
        .await;
        tokio::select! {
            () = ctx.stopped() => return Ok(()),
            installed = install::ensure() => installed.map_err(ProtocolError::new)?,
        }
        let mut bridge = tokio::select! {
            () = ctx.stopped() => return Ok(()),
            started = install::start() => started.map_err(ProtocolError::new)?,
        };
        let data =
            std::env::var_os("IRORI_EXTENSION_DATA").map_or_else(PathBuf::new, PathBuf::from);
        let ended = drive(
            &account,
            settings.live_limit(),
            data,
            ctx,
            &mut bridge.link,
            Timing::default(),
        )
        .await;
        let said = install::stop(bridge).await;
        match ended? {
            Ended::Stopped => Ok(()),
            Ended::LostLibrary => Err(ProtocolError::new(match said {
                Some(said) => format!("the Eufy library stopped: {said}"),
                None => "the Eufy library stopped".into(),
            })),
        }
    }
}

/// What a run does until an account is entered. Nothing is downloaded.
async fn idle(mut ctx: ProtocolContext) -> Result<(), ProtocolError> {
    const WHY: &str = "Enter the Eufy account in the settings";
    ctx.set_health(Health::Degraded(WHY.into())).await;
    while let Some(incoming) = ctx.next().await {
        refuse(incoming, WHY);
    }
    Ok(())
}

/// Answers something that can't be done, with the reason.
fn refuse(incoming: Incoming, why: &str) {
    match incoming {
        Incoming::Call(call) => call.reply(Err(ServiceError::unavailable(why))),
        Incoming::Action(action) => action.reply(Err(why.into())),
        Incoming::Unpair(unpair) => unpair.reply(Err(why.into())),
        Incoming::Picture(picture) => picture.reply(Err(why.into())),
        Incoming::Live(live) => live.feed.end(Some(why.into())),
        Incoming::Talk(talk) => talk.line.end(Some(why.into())),
        Incoming::History(history) => history.reply(Err(why.into())),
        Incoming::Ask(ask) => ask.reply(Err(why.into())),
        Incoming::Removing(removing) => removing.reply(Ok(())),
    }
}

/// 128 random bits.
fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("no random numbers: {e}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// How long things take. Tests use shorter times.
#[derive(Debug, Clone, Copy)]
struct Timing {
    /// Between two automatic sign-ins.
    sign_in_gap: Duration,
    /// How long a detection stays on after its last event.
    hold: Duration,
    /// The event service may be away this long before a person is told.
    events_away: Duration,
    /// Before a camera that couldn't be read is read again. Doubles each time: reading it may
    /// wake it.
    read_again: Duration,
    /// Unix seconds.
    now: fn() -> u64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            sign_in_gap: Duration::from_secs(15 * 60),
            hold: Duration::from_secs(30),
            events_away: Duration::from_secs(120),
            read_again: Duration::from_secs(5 * 60),
            now: || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs())
            },
        }
    }
}

/// An event older than this happened before Irori could hear of it: while the extension or the
/// internet connection was down. It turns nothing on.
const STALE_EVENT: Duration = Duration::from_secs(120);
/// The longest wait before a camera that couldn't be read is read again.
const READ_AGAIN_MOST: Duration = Duration::from_secs(6 * 60 * 60);
/// How often the streams are looked at.
const WATCHING: Duration = Duration::from_millis(250);
/// The script's own limit on a stream, beyond the extension's.
const SCRIPT_MARGIN: Duration = Duration::from_secs(10);
/// How long one step of a sign-in may take.
const SIGNING_IN: Duration = Duration::from_secs(90);
/// How long a camera has to confirm a guard mode, waking up included.
const CONFIRMING: Duration = Duration::from_secs(45);

const LEDGER: &str = "sign_ins";
const IDENTITY: &str = "identity";
/// The serial numbers described to Irori, to remove those that leave the account.
const KNOWN: &str = "devices";

const ENTER_CODE: &str = "enter_code";
const SIGN_IN: &str = "sign_in";

#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Stopped,
    LostLibrary,
}

/// Where the sign-in stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Session {
    /// The script is preparing, or a sign-in is on its way since then.
    Trying(Instant),
    SignedIn,
    /// Eufy sent a code to the person.
    NeedsCode,
    /// Out, and what a person should know. Tried again by itself when `next_sign_in` says so.
    Out(String),
}

struct Known {
    listed: Listed,
    /// When each detection that is on goes off.
    off_at: BTreeMap<&'static str, Instant>,
}

/// A guard mode on its way to a camera.
struct ModeCall {
    call: IncomingCall,
    sn: String,
    mode: u8,
    since: Instant,
}

struct World {
    ctx: ProtocolContext,
    requests: tokio::sync::mpsc::UnboundedSender<Request>,
    timing: Timing,
    live_limit: Duration,
    ledger: Ledger,
    session: Session,
    next_sign_in: Option<Instant>,
    /// The button that waits for the sign-in's answer.
    action: Option<IncomingAction>,
    listing: Backoff,
    next_list: Option<Instant>,
    list_trouble: Option<String>,
    devices: BTreeMap<String, Known>,
    /// The serial numbers described to Irori, in this run or an earlier one, and still in the
    /// account.
    known: BTreeSet<String>,
    /// Those in the account that couldn't be read, when to try again, and how long after that.
    unread: BTreeSet<String>,
    next_read: Option<Instant>,
    read_wait: Duration,
    /// How long after a partial list the next one is asked for.
    partial_wait: Duration,
    events_away_since: Option<Instant>,
    watches: BTreeMap<String, Watch>,
    modes: BTreeMap<u32, ModeCall>,
    pictures: BTreeMap<u32, IncomingPicture>,
    last_id: u32,
    health: Option<Health>,
}

async fn drive(
    account: &Account,
    live_limit: Duration,
    data: PathBuf,
    ctx: ProtocolContext,
    link: &mut Link,
    timing: Timing,
) -> Result<Ended, ProtocolError> {
    let stored = |value: Result<Option<serde_json::Value>, irori_protocol::Rejected>| {
        value.map_err(|e| ProtocolError::new(format!("could not read what was stored: {e}")))
    };
    let ledger = Ledger::restored(stored(ctx.load(LEDGER).await)?, account, (timing.now)());
    let identity = match stored(ctx.load(IDENTITY).await)? {
        Some(serde_json::Value::String(identity)) => identity,
        _ => {
            let identity = random_hex().map_err(ProtocolError::new)?;
            ctx.store(IDENTITY, identity.clone().into()).await?;
            identity
        }
    };
    let _ = link.requests.send(Request::Start {
        email: account.email.clone(),
        password: account.password.clone(),
        country: account.country.clone(),
        identity,
        dir: data
            .join(account::fingerprint(account))
            .to_string_lossy()
            .into_owned(),
    });
    let mut world = World {
        ctx,
        requests: link.requests.clone(),
        timing,
        live_limit,
        ledger,
        session: Session::Trying(Instant::now()),
        next_sign_in: None,
        action: None,
        listing: Backoff::new(),
        next_list: None,
        list_trouble: None,
        devices: BTreeMap::new(),
        known: BTreeSet::new(),
        unread: BTreeSet::new(),
        next_read: None,
        read_wait: timing.read_again,
        partial_wait: timing.read_again,
        events_away_since: None,
        watches: BTreeMap::new(),
        modes: BTreeMap::new(),
        pictures: BTreeMap::new(),
        last_id: 0,
        health: None,
    };
    let ended = loop {
        world.tell().await;
        let wake = world.next_wake();
        tokio::select! {
            incoming = world.ctx.next() => match incoming {
                None => break Ended::Stopped,
                Some(incoming) => world.asked(incoming).await,
            },
            message = link.messages.recv() => match message {
                None => break Ended::LostLibrary,
                Some(message) => world.heard(message).await,
            },
            () = tokio::time::sleep_until(wake) => {}
        }
        world.on_time().await;
    };
    let why = match ended {
        Ended::Stopped => "The Eufy extension is stopping",
        Ended::LostLibrary => "The Eufy library stopped",
    };
    for watch in std::mem::take(&mut world.watches).into_values() {
        watch.end(why);
    }
    Ok(ended)
}

impl World {
    // --- What a person is told ---------------------------------------------------------------

    fn now_health(&self) -> Health {
        let why = match &self.session {
            Session::Trying(_) => "Signing in to Eufy".to_owned(),
            Session::NeedsCode => "Eufy sent a verification code to the account's email address \
                                   or phone. Open + Add device, select Eufy Security, and enter it"
                .to_owned(),
            Session::Out(why) => why.clone(),
            Session::SignedIn => {
                if let Some(why) = &self.list_trouble {
                    why.clone()
                } else if !self.unread.is_empty() {
                    let (count, s) = match self.unread.len() {
                        1 => (1, ""),
                        count => (count, "s"),
                    };
                    format!(
                        "{count} camera{s} did not answer. Irori tries again later. Check the \
                         camera's battery and network"
                    )
                } else if self
                    .events_away_since
                    .is_some_and(|since| since.elapsed() >= self.timing.events_away)
                {
                    "Eufy's event service is not connected, so motion and person events do not \
                     arrive"
                        .to_owned()
                } else {
                    return Health::Running;
                }
            }
        };
        Health::Degraded(why)
    }

    async fn tell(&mut self) {
        let health = self.now_health();
        if self.health.as_ref() == Some(&health) {
            return;
        }
        let actions: &[&str] = match self.session {
            Session::NeedsCode => &[ENTER_CODE, SIGN_IN],
            Session::Out(_) => &[SIGN_IN],
            Session::Trying(_) | Session::SignedIn => &[],
        };
        self.ctx
            .set_available_actions(actions.iter().map(|id| (*id).to_owned()).collect())
            .await;
        self.ctx.set_health(health.clone()).await;
        self.health = Some(health);
    }

    // --- Time --------------------------------------------------------------------------------

    fn next_wake(&self) -> Instant {
        let now = Instant::now();
        let mut wake = now + Duration::from_secs(3600);
        let mut at = |instant: Instant| wake = wake.min(instant);
        if !self.watches.is_empty() {
            at(now + WATCHING);
        }
        for known in self.devices.values() {
            known.off_at.values().copied().for_each(&mut at);
        }
        self.modes
            .values()
            .for_each(|mode| at(mode.since + CONFIRMING));
        self.next_sign_in.into_iter().for_each(&mut at);
        self.next_list.into_iter().for_each(&mut at);
        self.next_read.into_iter().for_each(&mut at);
        if let Session::Trying(since) = self.session {
            at(since + SIGNING_IN);
        }
        if let Some(since) = self.events_away_since {
            let told = since + self.timing.events_away;
            if told > now {
                at(told);
            }
        }
        wake
    }

    async fn on_time(&mut self) {
        let now = Instant::now();
        self.detections_off(now);
        self.streams_over(now);
        let late: Vec<u32> = self
            .modes
            .iter()
            .filter(|(_, mode)| now >= mode.since + CONFIRMING)
            .map(|(id, _)| *id)
            .collect();
        for id in late {
            self.mode_answered(
                id,
                Some(Failure {
                    code: "silent".into(),
                    detail: String::new(),
                }),
            );
        }
        if self.next_list.is_some_and(|at| at <= now) {
            self.next_list = None;
            self.request(Request::List);
        }
        if self.next_read.is_some_and(|at| at <= now) {
            self.next_read = None;
            // Signed out, the next sign-in lists everything again.
            if self.session == Session::SignedIn {
                self.request(Request::Read {
                    serials: self.unread.iter().cloned().collect(),
                });
            }
        }
        if self.next_sign_in.is_some_and(|at| at <= now) {
            self.next_sign_in = None;
            self.sign_in(false).await;
        }
        if let Session::Trying(since) = self.session
            && now >= since + SIGNING_IN
        {
            self.signed_in(Login::Unreachable {
                detail: "no answer".into(),
                sent: true,
            })
            .await;
        }
    }

    fn request(&self, request: Request) {
        // A script that is gone ends the loop.
        let _ = self.requests.send(request);
    }

    fn next_id(&mut self) -> u32 {
        self.last_id = self.last_id.wrapping_add(1);
        self.last_id
    }

    // --- Signing in --------------------------------------------------------------------------

    /// Signs in, when it may. `asked` when a person pressed the button.
    async fn sign_in(&mut self, asked: bool) {
        let now = (self.timing.now)();
        match self.ledger.may_sign_in(asked, self.timing.sign_in_gap, now) {
            Ok(()) => {
                self.next_sign_in = None;
                self.ledger.tried(now);
                self.save_ledger().await;
                self.session = Session::Trying(Instant::now());
                self.request(Request::Login);
            }
            Err(not_now) => {
                let (why, again) = match not_now {
                    NotNow::NeedsPerson => (
                        "Eufy asks for a verification code. Open + Add device, select Eufy \
                         Security, then Sign in to get a new code"
                            .to_owned(),
                        None,
                    ),
                    NotNow::Wait(wait) => (
                        format!(
                            "Signed out of Eufy. Irori signs in again in about {} minutes, or \
                             select Sign in to do it now",
                            wait.as_secs().div_ceil(60)
                        ),
                        Some(wait),
                    ),
                    NotNow::Spent(wait) => (
                        format!(
                            "Irori signed in to Eufy {} times today, which is its limit. It signs \
                             in again tomorrow",
                            account::SIGN_INS_A_DAY
                        ),
                        Some(wait),
                    ),
                };
                self.next_sign_in = again.map(|wait| Instant::now() + wait);
                if let Some(action) = self.action.take() {
                    action.reply(Err(why.clone()));
                }
                self.session = Session::Out(why);
            }
        }
    }

    async fn save_ledger(&self) {
        let Ok(value) = serde_json::to_value(&self.ledger) else {
            return;
        };
        if let Err(e) = self.ctx.store(LEDGER, value).await {
            tracing::warn!("could not store the sign-in record: {e}");
        }
    }

    /// A sign-in, or a code, was answered.
    async fn signed_in(&mut self, result: Login) {
        // An answer can come after the time for it was over, when another sign-in is planned.
        self.next_sign_in = None;
        let action = self.action.take();
        let entered_code = action
            .as_ref()
            .is_some_and(|action| action.action_id == ENTER_CODE);
        let answer = match result {
            Login::Ok => {
                self.ledger.needs_person = false;
                self.session = Session::SignedIn;
                self.set_all_available(Availability::Available).await;
                Ok(())
            }
            Login::Code { method } => {
                tracing::info!(method, "Eufy sent a verification code");
                self.ledger.needs_person = true;
                self.session = Session::NeedsCode;
                Ok(())
            }
            Login::Captcha => {
                self.ledger.needs_person = true;
                let why = "Eufy asks for a CAPTCHA, which Irori cannot show. Wait a few hours, \
                           then open + Add device, select Eufy Security, then Sign in";
                self.session = Session::Out(why.into());
                Err(why.to_owned())
            }
            // The sign-in is where it was: waiting for a code.
            Login::Refused { detail } | Login::Unreachable { detail, .. } if entered_code => {
                self.session = Session::NeedsCode;
                Err(format!("Eufy did not accept the code: {detail}"))
            }
            Login::Refused { detail } => {
                // Trying again would fail the same way, and could lock the account.
                let why = format!(
                    "Eufy refused the sign-in: {detail}. Check the email address, password and \
                     country in the settings"
                );
                self.session = Session::Out(why.clone());
                Err(why)
            }
            Login::Unreachable { detail, sent } => {
                let why = if sent {
                    format!("The sign-in to Eufy did not finish: {detail}. Irori tries again")
                } else {
                    self.ledger.reached_nobody((self.timing.now)());
                    format!("Could not reach Eufy: {detail}. Irori tries again")
                };
                self.session = Session::Out(why.clone());
                self.next_sign_in = Some(Instant::now() + self.timing.sign_in_gap);
                Err(why)
            }
        };
        self.save_ledger().await;
        if let Some(action) = action {
            action.reply(answer);
        }
    }

    async fn signed_out(&mut self) {
        // One that ends soon after a sign-in was probably ended by another program's sign-in. That
        // is not worth fighting over: the wait is longer.
        let lately = self.timing.sign_in_gap * 4;
        let contended = self.ledger.tried_within(lately, (self.timing.now)());
        self.session = Session::Out(if contended {
            "Eufy ended Irori's session soon after the sign-in. Another program probably uses the \
             same account. Use a separate Eufy account for Irori"
                .into()
        } else {
            "Eufy ended Irori's session. Irori signs in again shortly".into()
        });
        let wait = if contended { lately } else { Duration::ZERO };
        self.next_sign_in = Some(Instant::now() + wait);
        self.next_list = None;
        self.next_read = None;
        self.list_trouble = None;
        self.set_all_available(Availability::Unavailable).await;
        for (sn, watch) in std::mem::take(&mut self.watches) {
            self.close_stream(&sn, watch, Some("Irori was signed out of Eufy"));
        }
    }

    // --- What the script says ----------------------------------------------------------------

    async fn heard(&mut self, message: Message) {
        match message {
            // A stored session is taken up without asking Eufy for a new one.
            Message::Ready { signed_in: true } => self.request(Request::Resume),
            Message::Ready { signed_in: false } => self.sign_in(false).await,
            Message::Login { result } => self.signed_in(result).await,
            // Said once for each request that Eufy rejected.
            Message::SignedOut if self.session != Session::SignedIn => {}
            Message::SignedOut => self.signed_out().await,
            Message::Devices {
                devices,
                unread,
                partial,
            } => self.listed(devices, unread, partial).await,
            Message::Unread { serials } => self.not_read(serials).await,
            // The next sign-in lists them again.
            Message::DevicesFailed { .. } if self.session != Session::SignedIn => {}
            Message::DevicesFailed { detail } => {
                self.list_trouble = Some(format!("Could not read the camera list: {detail}"));
                self.next_list = Some(Instant::now() + self.listing.failed());
            }
            Message::Device { device } => self.add(device).await,
            Message::Removed { sn } => self.remove(&sn).await,
            Message::Property { sn, name, value } => self.property(&sn, &name, value).await,
            Message::Event { sn, name, age_ms } => self.event(&sn, &name, age_ms),
            Message::Availability { sn, available } => {
                let availability = if available {
                    Availability::Available
                } else {
                    Availability::Unavailable
                };
                if self.devices.contains_key(&sn) {
                    self.set_available(&sn, availability).await;
                }
            }
            Message::Events { connected: true } => self.events_away_since = None,
            Message::Events { connected: false } => {
                self.events_away_since.get_or_insert_with(Instant::now);
            }
            Message::Video(video) => {
                if let Some(watch) = self
                    .watches
                    .values_mut()
                    .find(|watch| watch.stream == video.stream)
                {
                    watch.frame(&video, Instant::now());
                }
            }
            Message::LiveEnd { stream, error } => {
                let sn = self
                    .watches
                    .iter()
                    .find(|(_, watch)| watch.stream == stream)
                    .map(|(sn, _)| sn.clone());
                if let Some(sn) = sn
                    && let Some(watch) = self.watches.remove(&sn)
                {
                    tracing::info!(code = error.code, detail = error.detail, "live video ended");
                    watch.end(live_ended(&error));
                    self.report(&sn, model::CAMERA, Some(model::camera(false)), None);
                }
            }
            Message::Reply { id, error } => {
                if self.modes.contains_key(&id) {
                    self.mode_answered(id, error);
                } else if let Some(asked) = self.pictures.remove(&id) {
                    asked.reply(Err(match error {
                        Some(error) if error.code != "no_picture" => {
                            format!("The picture could not be read: {}", error.detail)
                        }
                        _ => "No picture yet. The picture of the next event appears here".into(),
                    }));
                }
            }
            Message::Picture { id, jpeg } => {
                if let Some(asked) = self.pictures.remove(&id) {
                    asked.reply(Ok(Picture {
                        content_type: "image/jpeg".into(),
                        bytes: jpeg,
                    }));
                }
            }
            Message::Hello { .. } => {}
        }
    }

    // --- Devices -----------------------------------------------------------------------------

    async fn listed(&mut self, devices: Vec<Listed>, unread: Vec<String>, partial: bool) {
        self.listing.succeeded();
        self.next_list = None;
        self.list_trouble = None;
        let in_account: BTreeSet<String> = devices
            .iter()
            .map(|listed| listed.sn.clone())
            .chain(unread.iter().cloned())
            .collect();
        let (mut usable, other): (Vec<Listed>, Vec<Listed>) =
            devices.into_iter().partition(model::usable);
        let unmodeled = other
            .iter()
            .map(|listed| Unmodeled {
                device_unique_id: None,
                platform: "eufy_device".parse().expect("a name"),
                name: listed
                    .name
                    .as_deref()
                    .and_then(|name| irori_types::Name::try_from(name).ok()),
                reason: Some(format!(
                    "Irori supports Eufy cameras. This is a {}",
                    listed.model
                )),
            })
            .collect();
        self.ctx.set_unmodeled(unmodeled).await;
        self.unread.clear();
        self.read_wait = self.timing.read_again;
        self.not_read(unread).await;
        if partial {
            self.list_trouble =
                Some("Eufy gave only a part of the camera list. Irori tries again later".into());
            // Listing wakes the cameras, so this is not tried often.
            self.next_list = Some(Instant::now() + self.partial_wait);
            self.partial_wait = (self.partial_wait * 2).min(READ_AGAIN_MOST);
        } else {
            self.partial_wait = self.timing.read_again;
        }
        if !partial && usable.is_empty() && self.unread.is_empty() {
            // Not taken as "every camera was removed": the wrong country looks the same.
            self.list_trouble = Some(
                "The Eufy account has no cameras. Check the country in the settings, and that the \
                 cameras are shared with this account"
                    .into(),
            );
            return;
        }
        let before: Vec<String> = self
            .ctx
            .load(KNOWN)
            .await
            .ok()
            .flatten()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default();
        self.known.extend(before);
        // Only what the account doesn't list any more. One that didn't answer, or that the
        // library knows too little about today, stays.
        let gone: Vec<String> = if partial {
            Vec::new()
        } else {
            self.known.difference(&in_account).cloned().collect()
        };
        for sn in gone {
            self.remove(&sn).await;
        }
        // A HomeBase before the cameras that name it.
        usable.sort_by_key(model::is_camera);
        for listed in usable {
            self.add(listed).await;
        }
    }

    /// These are in the account but didn't answer: they are tried again, less and less often.
    async fn not_read(&mut self, serials: Vec<String>) {
        if serials.is_empty() {
            return;
        }
        for sn in &serials {
            self.set_available(sn, Availability::Unavailable).await;
        }
        self.unread.extend(serials);
        self.next_read = Some(Instant::now() + self.read_wait);
        self.read_wait = (self.read_wait * 2).min(READ_AGAIN_MOST);
    }

    async fn add(&mut self, listed: Listed) {
        self.unread.remove(&listed.sn);
        if self.unread.is_empty() {
            self.next_read = None;
        }
        if !model::usable(&listed) {
            return;
        }
        let Some(device) = model::device(&listed, |sn| self.devices.contains_key(sn)) else {
            return;
        };
        if let Err(e) = self.ctx.describe_device(device).await {
            tracing::warn!("Irori did not take a camera: {e}");
            return;
        }
        for (key, entity) in model::entities(&listed) {
            if let Err(e) = self.ctx.describe_entity(entity).await {
                tracing::warn!(key, "Irori did not take an entity: {e}");
            }
        }
        let sn = listed.sn.clone();
        let known = self.devices.remove(&sn);
        let off_at = known.map(|known| known.off_at).unwrap_or_default();
        for (key, state) in model::first_states(&listed) {
            // A second listing doesn't turn off what is on.
            let busy = off_at.contains_key(key)
                || (key == model::CAMERA && self.watches.contains_key(&sn));
            if !busy {
                self.report(&sn, key, state, None);
            }
        }
        self.devices.insert(sn.clone(), Known { listed, off_at });
        self.known.insert(sn.clone());
        self.set_available(&sn, Availability::Available).await;
        self.save_known().await;
    }

    async fn remove(&mut self, sn: &str) {
        if let Some(watch) = self.watches.remove(sn) {
            self.close_stream(sn, watch, Some("The camera left the Eufy account"));
        }
        self.devices.remove(sn);
        self.known.remove(sn);
        self.unread.remove(sn);
        if let Ok(id) = UniqueId::try_from(sn)
            && let Err(e) = self.ctx.remove_device(id).await
        {
            tracing::warn!("could not remove a camera: {e}");
        }
        self.save_known().await;
    }

    async fn save_known(&self) {
        if let Err(e) = self.ctx.store(KNOWN, serde_json::json!(self.known)).await {
            tracing::warn!("could not store the list of cameras: {e}");
        }
    }

    async fn set_available(&self, sn: &str, availability: Availability) {
        if let Ok(id) = UniqueId::try_from(sn) {
            let _ = self
                .ctx
                .set_availability(AvailabilityTarget::Device(id), availability)
                .await;
        }
    }

    async fn set_all_available(&self, availability: Availability) {
        // One that did not answer stays unavailable until it does.
        for sn in self.devices.keys().filter(|sn| !self.unread.contains(*sn)) {
            self.set_available(sn, availability).await;
        }
    }

    fn report(&self, sn: &str, key: &str, state: Option<State>, caused_by: Option<ContextId>) {
        let Some(unique_id) = model::entity_id(sn, key) else {
            return;
        };
        self.ctx.report_state(StateReport {
            unique_id,
            state,
            attributes: BTreeMap::new(),
            caused_by,
            replayed: false,
        });
    }

    async fn property(&mut self, sn: &str, name: &str, value: serde_json::Value) {
        let Some(known) = self.devices.get_mut(sn) else {
            return;
        };
        let Some((key, state)) = model::reading(name, &value) else {
            return;
        };
        let first = known
            .listed
            .properties
            .insert(name.to_owned(), value)
            .is_none();
        let Some((_, entity)) = model::entities(&known.listed)
            .into_iter()
            .find(|(of, _)| *of == key)
        else {
            return;
        };
        // A camera may give a reading for the first time long after it was listed.
        if first && let Err(e) = self.ctx.describe_entity(entity).await {
            tracing::warn!(key, "Irori did not take an entity: {e}");
            return;
        }
        self.report(sn, key, state, None);
    }

    fn event(&mut self, sn: &str, name: &str, age_ms: Option<f64>) {
        if age_ms.is_some_and(|age| age > STALE_EVENT.as_millis() as f64) {
            tracing::debug!(name, "an event from before");
            return;
        }
        let Some(known) = self.devices.get_mut(sn) else {
            return;
        };
        if name == model::DOORBELL_PRESSED {
            self.report(sn, model::DOORBELL, Some(model::pressed()), None);
            return;
        }
        let off = Instant::now() + self.timing.hold;
        let mut turned_on = Vec::new();
        for key in model::detected(name) {
            if known.off_at.insert(key, off).is_none() {
                turned_on.push(key);
            }
        }
        for key in turned_on {
            self.report(sn, key, Some(model::on(true)), None);
        }
    }

    fn detections_off(&mut self, now: Instant) {
        let mut off = Vec::new();
        for (sn, known) in &mut self.devices {
            known.off_at.retain(|key, at| {
                let over = *at <= now;
                if over {
                    off.push((sn.clone(), *key));
                }
                !over
            });
        }
        for (sn, key) in off {
            self.report(&sn, key, Some(model::on(false)), None);
        }
    }

    // --- What Irori asks ---------------------------------------------------------------------

    async fn asked(&mut self, incoming: Incoming) {
        match incoming {
            Incoming::Action(action) => self.pressed(action).await,
            Incoming::Call(call) => self.call(call),
            Incoming::Live(live) => self.watch(live),
            Incoming::Picture(asked) => {
                let sn = model::split_id(&asked.unique_id).map(|(sn, _)| sn.to_owned());
                match sn.filter(|sn| self.devices.contains_key(sn)) {
                    Some(sn) => {
                        let id = self.next_id();
                        self.pictures.insert(id, asked);
                        self.request(Request::Picture { id, sn });
                    }
                    None => asked.reply(Err("The camera is not known yet".into())),
                }
            }
            other => refuse(other, "Eufy cameras in Irori do not support this"),
        }
    }

    async fn pressed(&mut self, action: IncomingAction) {
        if self.action.is_some() || matches!(self.session, Session::Trying(_)) {
            action.reply(Err("A sign-in is already in progress".into()));
            return;
        }
        if self.session == Session::SignedIn {
            action.reply(Err("Irori is already signed in to Eufy".into()));
            return;
        }
        match action.action_id.as_str() {
            SIGN_IN => {
                self.action = Some(action);
                self.sign_in(true).await;
            }
            ENTER_CODE if self.session == Session::NeedsCode => {
                let code: String = action
                    .field("code")
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if code.is_empty() || code.len() > 12 {
                    action.reply(Err("Enter the code that Eufy sent".into()));
                    return;
                }
                self.action = Some(action);
                self.session = Session::Trying(Instant::now());
                self.request(Request::Code { code });
            }
            _ => action.reply(Err("Eufy does not wait for a code now".into())),
        }
    }

    fn call(&mut self, call: IncomingCall) {
        let (sn, option) = match (&call.call.service, model::split_id(&call.call.unique_id)) {
            (Service::SelectSelectOption(data), Some((sn, model::GUARD_MODE))) => {
                (sn.to_owned(), data.option.clone())
            }
            _ => {
                call.reply(Err(ServiceError::failed("The camera cannot do this")));
                return;
            }
        };
        let refusal = match (self.devices.get(&sn), model::mode_number(&option)) {
            _ if self.session != Session::SignedIn => {
                Err(ServiceError::unavailable("Irori is not signed in to Eufy"))
            }
            (None, _) => Err(ServiceError::unavailable("The camera is not known yet")),
            (Some(known), _) if known.listed.guest => Err(ServiceError::failed(
                "The camera is shared with Irori's Eufy account as a guest, and a guest cannot \
                 change the guard mode. In the Eufy app, make that account an administrator",
            )),
            (_, None) => Err(ServiceError::failed("Eufy has no such guard mode")),
            _ if self.modes.values().any(|mode| mode.sn == sn) => Err(ServiceError::failed(
                "The camera has not answered the last change of its guard mode yet",
            )),
            (Some(_), Some(mode)) => Ok(mode),
        };
        match refusal {
            Err(why) => call.reply(Err(why)),
            Ok(mode) => {
                let id = self.next_id();
                self.request(Request::SetMode {
                    id,
                    sn: sn.clone(),
                    mode,
                });
                self.modes.insert(
                    id,
                    ModeCall {
                        call,
                        sn,
                        mode,
                        since: Instant::now(),
                    },
                );
            }
        }
    }

    /// The camera answered a new guard mode, or didn't. It's never sent again by itself: the
    /// first one may have worked, and a person may have changed the mode since.
    fn mode_answered(&mut self, id: u32, error: Option<Failure>) {
        let Some(ModeCall { call, sn, mode, .. }) = self.modes.remove(&id) else {
            return;
        };
        let Some(error) = error else {
            let value = serde_json::json!(mode);
            let caused_by = Some(call.call.context.id.clone());
            if let Some((key, state)) = model::reading("armingMode", &value) {
                self.report(&sn, key, state, caused_by);
            }
            call.reply(Ok(()));
            return;
        };
        tracing::info!(
            code = error.code,
            detail = error.detail,
            "guard mode not set"
        );
        call.reply(Err(match error.code.as_str() {
            "silent" => ServiceError::failed(
                "The camera did not confirm the guard mode, so the mode may or may not have \
                 changed. Check it in the Eufy app",
            ),
            "refused" => ServiceError::failed(
                "The camera refused the guard mode. Irori's Eufy account must be an administrator \
                 of the home",
            ),
            "unsupported" => ServiceError::failed("This camera does not have this guard mode"),
            "unreachable" => ServiceError::unavailable("The camera could not be reached"),
            _ => ServiceError::failed(format!("The guard mode was not set: {}", error.detail)),
        }));
    }

    // --- Live video --------------------------------------------------------------------------

    fn watch(&mut self, live: IncomingLive) {
        let sn = match model::split_id(&live.unique_id) {
            Some((sn, model::CAMERA)) if self.devices.contains_key(sn) => sn.to_owned(),
            _ => {
                live.feed.end(Some("The camera is not known yet".into()));
                return;
            }
        };
        if self.session != Session::SignedIn {
            live.feed.end(Some("Irori is not signed in to Eufy".into()));
            return;
        }
        if let Some(watch) = self.watches.get_mut(&sn) {
            watch.join(live);
            return;
        }
        let stream = self.next_id();
        let mut watch = Watch::new(stream, self.live_limit, Instant::now());
        watch.join(live);
        self.request(Request::Live {
            stream,
            sn: sn.clone(),
            limit_ms: (self.live_limit + SCRIPT_MARGIN).as_millis() as u64,
        });
        self.report(&sn, model::CAMERA, Some(model::camera(true)), None);
        self.watches.insert(sn, watch);
    }

    fn streams_over(&mut self, now: Instant) {
        let over: Vec<(String, Over)> = self
            .watches
            .iter_mut()
            .filter_map(|(sn, watch)| Some((sn.clone(), watch.over(now)?)))
            .collect();
        for (sn, over) in over {
            if let Some(watch) = self.watches.remove(&sn) {
                let why = match &over {
                    Over::Unwatched => None,
                    Over::Because(why) => Some(why.as_str()),
                };
                self.close_stream(&sn, watch, why);
            }
        }
    }

    /// Stops the camera, then tells whoever still watches.
    fn close_stream(&self, sn: &str, watch: Watch, why: Option<&str>) {
        self.request(Request::Stop {
            stream: watch.stream,
        });
        watch.end(why.unwrap_or("Nobody watches any more"));
        self.report(sn, model::CAMERA, Some(model::camera(false)), None);
    }
}

/// Why the script ended a stream, for a person.
fn live_ended(error: &Failure) -> &'static str {
    match error.code.as_str() {
        "disabled" => "The camera is turned off in the Eufy app",
        "unreachable" => "The camera could not be reached",
        "signed_out" => "Irori was signed out of Eufy",
        "limit" => "the time limit saves the camera's battery. Select Try again to continue",
        "ended" => "The camera stopped sending video",
        _ => "The camera did not start live video. Try again",
    }
}
