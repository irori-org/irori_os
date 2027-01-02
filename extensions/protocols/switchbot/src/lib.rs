//! SwitchBot devices, through SwitchBot's cloud API and over Bluetooth.
//!
//! One device is one SwitchBot device, keyed by its MAC address, which is both its cloud
//! `deviceId` and the address its Bluetooth adverts carry. The cloud is polled one device at a
//! time, paced so the day's share of SwitchBot's 10 000 calls lasts until midnight UTC, with
//! doors, leaks and locks polled twice as often as the rest. A device heard over Bluetooth lately
//! isn't polled: its adverts say the same, sooner. Locks, garage doors and leak sensors are the
//! exception, read every ten minutes even while heard, since anyone in range can broadcast an
//! advert; when the cloud contradicts their adverts, the cloud wins until the two agree again.
//! Contact sensors aren't, so that a home full of them spends no calls.
//! Everything said about a device, by either route, is merged into one reading per device,
//! which outlives a restart.
//!
//! With a webhook, SwitchBot also tells Irori of a change as it happens (`webhook`).
//!
//! A command goes straight to a device within reach of this machine's Bluetooth when Irori can
//! speak to it that way (`nearby`), and through the cloud otherwise.

mod ble;
mod cloud;
mod map;
mod model;
mod nearby;
mod network;
mod remotes;
pub mod settings;
mod sign;
mod signin;
mod webhook;

#[cfg(test)]
mod demo;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use irori_cloud::{Backoff, Budget, Period};
use irori_protocol::{
    ActionAnswer, AvailabilityTarget, Health, Incoming, IncomingAction, IncomingCall,
    IncomingRemoving, Protocol, ProtocolContext, ProtocolError, ServiceError,
};
use irori_types::{
    Availability, ContextId, DeviceDescription, EntityDescription, Name, ObjectId, StateReport,
    UniqueId, Unmodeled,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::ble::link::Connector;
use crate::cloud::{Cloud, CloudError, DeviceList, Listed};
use crate::model::{Bolt, Family, Reading};
use crate::nearby::Nearby;
use crate::remotes::{Remotes, SavedRemote};
use crate::settings::{Account, Settings};
use crate::signin::{Scan, SignIn, SignedIn};
use crate::webhook::Webhook;

/// The SwitchBot protocol.
#[derive(Debug)]
pub struct SwitchBot;

impl Protocol for SwitchBot {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let signin = SignIn::new(concat!("irori-switchbot/", env!("CARGO_PKG_VERSION")))
            .map_err(|error| ProtocolError::new(format!("no HTTPS client: {error}")))?;
        // This machine's radio, and the ESPHome Bluetooth proxies: either, both, or neither.
        let host = ble::HostRadio::default();
        let radio = (settings.bluetooth || settings.bluetooth_proxies).then(|| {
            let (radio, heard) = mpsc::channel(256);
            if settings.bluetooth {
                tokio::spawn(ble::keep_listening(
                    usize::from(settings.bluetooth_adapter),
                    host.clone(),
                    radio.clone(),
                ));
            }
            if settings.bluetooth_proxies {
                tokio::spawn(ble::proxies::keep_asking(ctx.asker(), radio));
            }
            heard
        });
        let connector = settings
            .bluetooth
            .then(|| Arc::new(host) as Arc<dyn Connector>);
        drive(settings, ctx, signin, radio, connector, Timing::REAL).await
    }
}

/// How long things take. Tests shorten them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// After a command, how long until the device is read again to see it happened.
    pub recheck: Duration,
    /// How often the device list is fetched again, for devices added or removed in the app.
    pub relist: Duration,
    /// The shortest gap between two status calls, whatever the budget allows.
    pub min_gap: Duration,
    /// The shortest time between two reads of the same device.
    pub per_device: Duration,
    /// How long to wait before asking again with a token SwitchBot refused.
    pub refused: Duration,
    /// How long a device counts as nearby after its last Bluetooth advert. Nearby devices aren't
    /// polled; one that only Bluetooth knows is unavailable once it's been quiet this long.
    pub heard: Duration,
    /// How lately this machine's radio must have heard a device for a command to be tried over
    /// Bluetooth.
    pub reach: Duration,
    /// How often a lock, garage door or leak sensor heard nearby is still read from the cloud. Anyone
    /// in range can broadcast an advert, so what keeps a home safe is checked where it can't be
    /// faked.
    pub confirm: Duration,
    /// How often a contact sensor is still read when SwitchBot sends its changes.
    pub told: Duration,
    /// How long a command may wait for the device to be connected to over Bluetooth, when the
    /// cloud can be tried after it. The core gives a call ten seconds in all.
    pub connect: Duration,
    /// The same, with no cloud to try.
    pub connect_only: Duration,
    /// How long a device has to answer a command over Bluetooth.
    pub answer: Duration,
    /// The time between two questions about a lock's bolt while it turns.
    pub follow: Duration,
    /// How long after a removal was prepared an extension that is still running takes itself to
    /// be staying: the core gave the removal up.
    pub stays: Duration,
    /// How often the quiet are forgotten and the network map is redrawn if it changed.
    pub redraw: Duration,
    /// The time, in seconds since 1970. Tests fix it, so a test run near midnight UTC paces
    /// like one at noon.
    pub now: fn() -> u64,
}

impl Timing {
    const REAL: Timing = Timing {
        recheck: Duration::from_secs(6),
        relist: Duration::from_secs(6 * 3600),
        min_gap: Duration::from_secs(5),
        per_device: Duration::from_secs(60),
        refused: Duration::from_secs(3600),
        heard: Duration::from_secs(600),
        reach: Duration::from_secs(60),
        confirm: Duration::from_secs(600),
        told: Duration::from_secs(6 * 3600),
        connect: Duration::from_millis(5_500),
        connect_only: Duration::from_secs(7),
        answer: Duration::from_millis(2_500),
        follow: Duration::from_secs(1),
        stays: Duration::from_secs(60),
        redraw: Duration::from_secs(10),
        now: unix_now,
    };
}

/// Calls kept back from polling for commands, out of every hundred.
const COMMAND_RESERVE_PERCENT: u64 = 10;

/// What the extension keeps between runs, beside each device's reading.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ledger {
    budget: Budget,
    /// The UTC day (days since 1970) the token last worked. A refusal after it worked the same
    /// day is the day's calls running out, not a wrong token: SwitchBot says the same for both.
    worked_on: Option<u64>,
    /// The account both are about ([`Cloud::fingerprint`]). Each account has calls of its own.
    #[serde(default)]
    account: Option<String>,
}

impl Ledger {
    /// Counts for the account `cloud` from now on: from nothing when it's another one.
    fn count_for(&mut self, cloud: &Cloud, now: u64) {
        let account = cloud.fingerprint();
        if self.account.as_ref().is_some_and(|known| *known != account) {
            self.budget = Budget::new(Period::Day, self.budget.limit(), now);
            self.worked_on = None;
        }
        self.account = Some(account);
    }
}

/// The manifest's actions.
const SIGN_IN: &str = "sign_in";
const SIGN_OUT: &str = "sign_out";

const LEDGER_KEY: &str = "ledger";
const DEVICES_KEY: &str = "devices";
const REMOTES_KEY: &str = "remotes";
const LET_BACK_KEY: &str = "let_back";
/// A device only Bluetooth knows, unheard for this long (seconds), is forgotten by the extension:
/// it's not replayed at start, and a neighbour's device passing through doesn't stay for good.
/// The home keeps a device someone added; it's just unavailable until heard again.
const FORGET_UNHEARD_AFTER: u64 = 86_400;

/// How long after a call came in SwitchBot's cloud may still be asked to carry it out. The core
/// gives a call ten seconds.
const LAST_START: Duration = Duration::from_millis(7_500);

/// How long after a call came in it stops keeping others to the same device waiting: by then the
/// core is about to answer for it.
const LAST_ANSWER: Duration = Duration::from_millis(9_500);

/// How long the extension waits for its Bluetooth connections to close when it stops. The core
/// ends it after five seconds.
const LET_GO: Duration = Duration::from_secs(4);

/// How long the webhook may stay quiet and still be taken to work.
const EVENTS_GO_QUIET: Duration = Duration::from_secs(24 * 3600);

/// How long after a command a change in the device's adverts or events is taken to be the
/// command's doing.
const COMMAND_SHOWS_WITHIN: Duration = Duration::from_secs(15);

/// The most devices kept that only Bluetooth knows. Adverts aren't signed, so anything in range
/// can announce as many "devices" as it likes; a home has a few dozen at most.
const MAX_HEARD: usize = 256;

/// The most addresses of forgotten devices kept so they're let back in when the list is full.
const MAX_LET_BACK: usize = MAX_HEARD;

/// The most devices remembered only so that something is said about each once.
const MAX_NOTED: usize = 4096;

/// Notes `mac` in a set kept so a device is spoken of once, and answers whether to speak of it:
/// whether it is new there. A full set takes no more, and that is said once, naming `what` it
/// holds: past [`MAX_NOTED`], made-up addresses get neither memory nor a line each, and a real
/// device first heard after them isn't logged.
fn noted(set: &mut BTreeSet<String>, mac: &str, what: &str) -> bool {
    if set.len() >= MAX_NOTED || !set.insert(mac.to_owned()) {
        return false;
    }
    if set.len() == MAX_NOTED {
        tracing::warn!("heard {MAX_NOTED} {what}; no longer logging each");
    }
    true
}

/// A device as the last run knew it: enough to describe it and report its states before
/// SwitchBot answers, which on a day whose calls are spent is after midnight UTC.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Saved {
    listed: Listed,
    reading: Reading,
    #[serde(default = "yes")]
    from_cloud: bool,
    /// When it was last heard over Bluetooth (Unix seconds), to the hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heard_at: Option<u64>,
}

fn yes() -> bool {
    true
}

/// A device Irori can use: listed by the account, heard over Bluetooth, or both.
#[derive(Debug)]
struct Known {
    /// What the account lists, or for one only Bluetooth knows, what its adverts say.
    listed: Listed,
    /// The account lists it. One that isn't is left alone by the account's listings.
    from_cloud: bool,
    family: Family,
    reading: Reading,
    /// The entity keys described for it, so ones that drop out can be removed.
    described: BTreeSet<&'static str>,
    /// The firmware version it was described with.
    version: Option<String>,
    available: bool,
    last_read: Option<Instant>,
    /// When it was last heard over Bluetooth (Unix seconds), to the hour.
    heard_at: Option<u64>,
    /// When the advert whose reading was last taken in was sent. A proxy's answer can arrive
    /// after a newer advert from this machine's radio; its older reading is then left out.
    advert_at: Option<Instant>,
    /// The last command it took, and when: what its adverts and SwitchBot's events say soon
    /// after is on that command's behalf.
    commanded: Option<(ContextId, Instant)>,
    /// The way its last change came, for the map.
    came: Option<network::Came>,
    /// When the last change SwitchBot sent happened (Unix milliseconds, SwitchBot's clock).
    event_at: Option<u64>,
    /// When a change of its bolt, door, contact or leak last came in, from an event or from the
    /// lock itself. An answer SwitchBot was asked for before that may be from before the change.
    told_at: Option<Instant>,
    /// What its last advert said about its bolt, door, contact and leak.
    advert_said: Reading,
    /// The cloud contradicted its adverts on those: they're left out, and the cloud polled as if
    /// the device weren't nearby, until the two agree again.
    distrusted: bool,
    /// The cloud contradicted its adverts once. SwitchBot can be a few seconds behind the device,
    /// so it is asked again before they're distrusted.
    doubted: bool,
}

impl Known {
    /// The command behind a change seen now, if one was just sent.
    fn commanded_lately(&self) -> Option<ContextId> {
        self.commanded
            .as_ref()
            .filter(|(_, when)| when.elapsed() < COMMAND_SHOWS_WITHIN)
            .map(|(context, _)| context.clone())
    }

    fn new(listed: Listed, family: Family, reading: Reading) -> Self {
        Self {
            listed,
            from_cloud: true,
            family,
            reading,
            described: BTreeSet::new(),
            version: None,
            available: true,
            last_read: None,
            heard_at: None,
            advert_at: None,
            commanded: None,
            came: None,
            event_at: None,
            told_at: None,
            advert_said: Reading::default(),
            distrusted: false,
            doubted: false,
        }
    }
}

/// What's keeping the extension from working as it should, worst first.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Trouble {
    /// Nobody has signed in, and no token and secret key are set.
    NoAccount,
    /// SwitchBot refused the token and secret key, and they never worked today.
    Refused,
    /// The day's calls are spent: by Irori, or by another app on the account.
    Spent,
    Unreachable(String),
}

/// What hears a device: this machine's radio (`None`), or an ESPHome Bluetooth proxy, by its id
/// in ESPHome.
type Via = Option<String>;

/// The last Bluetooth advert from a device, through one radio.
#[derive(Debug, Clone, Copy)]
struct Ear {
    at: Instant,
    rssi: Option<i16>,
}

/// How the Bluetooth radio is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RadioState {
    Off,
    Listening,
    Failed(String),
}

/// Work done off the loop, coming back.
#[derive(Debug)]
enum Done {
    Listed {
        result: Result<DeviceList, CloudError>,
        /// When it was asked for.
        asked: Instant,
    },
    /// SwitchBot gave a code for its app to scan, for the page that pressed `action`.
    Code {
        code: signin::Code,
        action: IncomingAction,
    },
    /// Someone signed in.
    SignedIn {
        signed: Box<SignedIn>,
        action: IncomingAction,
    },
    /// Before the account someone signed in to is taken up, Irori's address was deleted from the
    /// one used until now, or not.
    Moved {
        settled: webhook::Settled,
        signed: Box<SignedIn>,
        action: IncomingAction,
    },
    /// Irori's address was deleted from the account someone is signing out of, or not.
    SigningOut {
        settled: webhook::Settled,
        action: IncomingAction,
    },
    Status {
        id: String,
        result: Result<serde_json::Map<String, serde_json::Value>, CloudError>,
        /// When it was asked for.
        asked: Instant,
        caused_by: Option<ContextId>,
    },
    /// The device accepted a command over Bluetooth.
    Accepted { id: String, caused_by: ContextId },
    /// A lock says over its encrypted connection where its bolt is.
    Followed {
        id: String,
        reading: Box<Reading>,
        caused_by: ContextId,
    },
    /// SwitchBot answered about the webhook.
    Webhook(webhook::Next),
    /// SwitchBot answered about deleting Irori's address, because the extension is being removed.
    TakenBack(webhook::Settled),
    /// A command went through: read the device again soon, on behalf of the call.
    Commanded { id: String, caused_by: ContextId },
    /// A call failed in a way that says something about the account (refused, too many).
    Failed {
        error: CloudError,
        /// When the call started.
        asked: Instant,
    },
    /// Calls made off the loop beyond what was counted when they started (a command's retry).
    Spent(u64),
    Recheck {
        id: String,
        caused_by: Option<ContextId>,
    },
}

struct World {
    ctx: ProtocolContext,
    signin: SignIn,
    /// The account someone signed in to. It's used rather than the token and lock keys typed in
    /// the settings.
    signed: Option<signin::Saved>,
    /// The account from the token and secret key in the settings.
    typed: Option<Account>,
    /// The lock keys typed in the settings.
    typed_keys: BTreeMap<String, Result<ble::control::LockKey, String>>,
    /// The code a page shows for the SwitchBot app to scan.
    code: Option<signin::Code>,
    /// When the account in use was taken up. An answer to something asked before it is about
    /// another account.
    account_since: Instant,
    /// The account changed: its devices are listed, and its webhook looked at, now.
    account_changed: bool,
    /// The account changed, and none of its devices were listed since.
    unlisted: bool,
    /// The actions last offered.
    offered: Option<Vec<String>>,
    cloud: Option<Cloud>,
    /// Commands over this machine's Bluetooth.
    nearby: Nearby,
    /// The infrared remotes the account's hubs have learned.
    remotes: Remotes,
    webhook: Webhook,
    /// SwitchBot is being asked about the webhook.
    webhook_busy: bool,
    /// When SwitchBot was last asked about the address.
    webhook_asked: Instant,
    /// The extension is about to be removed: nothing more is registered.
    leaving: bool,
    /// The removal, while it waits for SwitchBot to answer something asked before it.
    removal_waits: Option<IncomingRemoving>,
    /// When the last event came in through it.
    last_event: Option<Instant>,
    timing: Timing,
    ledger: Ledger,
    devices: BTreeMap<String, Known>,
    /// A device list is on its way.
    listing: bool,
    /// When a device SwitchBot said it doesn't know last asked for a fresh list. One device that
    /// stays listed but keeps answering 152 asks at most once per relist interval.
    relisted_for_missing: Option<Instant>,
    /// The order devices are polled in; urgent ones appear twice.
    rotation: Vec<String>,
    next_in_rotation: usize,
    /// Devices new to this run, read once each before the paced rotation, so their states show
    /// within seconds of starting.
    sweep: VecDeque<String>,
    /// Nothing is polled before this.
    quiet_until: Option<Instant>,
    trouble: Option<Trouble>,
    reported: Option<Health>,
    readings_dirty: bool,
    /// The call count changed since it was last stored. It's stored once a minute, not after
    /// every call; a crash loses at most a minute of counting.
    ledger_dirty: bool,
    radio: RadioState,
    /// The devices heard over Bluetooth, and when last, by what heard them.
    ears: BTreeMap<String, BTreeMap<Via, Ear>>,
    /// The ESPHome Bluetooth proxies, as ESPHome last said.
    proxies: Vec<ble::Proxy>,
    /// Whether the settings let ESPHome Bluetooth proxies be used.
    use_proxies: bool,
    /// Something on the map changed since it was last drawn.
    map_dirty: bool,
    /// Devices heard nearby that the account doesn't list, each logged once.
    strangers: std::collections::BTreeSet<String>,
    /// Devices whose MAC came in an advert from another address, each logged once.
    impostors: BTreeSet<String>,
    /// Said once each time the list fills: more devices were heard than are kept.
    full_said: bool,
    /// Devices only Bluetooth knew that were forgotten after a day unheard, oldest first: one
    /// heard again is let back in even when [`MAX_HEARD`] are kept, since it may be one someone
    /// added. Kept between runs.
    let_back: VecDeque<String>,
    done: mpsc::Sender<Done>,
}

pub(crate) async fn drive(
    settings: Settings,
    ctx: ProtocolContext,
    signin: SignIn,
    mut radio: Option<mpsc::Receiver<ble::Radio>>,
    connector: Option<Arc<dyn Connector>>,
    timing: Timing,
) -> Result<(), ProtocolError> {
    let now = (timing.now)();
    let ledger: Option<Ledger> = load(&ctx, LEDGER_KEY).await;
    let limit = u64::from(settings.daily_calls);
    let mut ledger = Ledger {
        budget: Budget::restored(
            ledger.as_ref().map(|l| l.budget.clone()),
            Period::Day,
            limit,
            now,
        ),
        worked_on: ledger.as_ref().and_then(|l| l.worked_on),
        account: ledger.and_then(|l| l.account),
    };
    let saved: Vec<Saved> = load(&ctx, DEVICES_KEY).await.unwrap_or_default();
    let remotes: Vec<SavedRemote> = load(&ctx, REMOTES_KEY).await.unwrap_or_default();
    let mut let_back: VecDeque<String> = load(&ctx, LET_BACK_KEY).await.unwrap_or_default();
    while let_back.len() > MAX_LET_BACK {
        let_back.pop_front();
    }
    let signed: Option<signin::Saved> = load(&ctx, signin::KEY).await;
    let typed = settings.account();
    let cloud = signed
        .as_ref()
        .map(signin::Saved::account)
        .or_else(|| typed.clone())
        .map(|account| signin.cloud(account))
        .transpose()
        .map_err(|error| ProtocolError::new(format!("no HTTPS client: {error}")))?;
    if let Some(cloud) = &cloud {
        ledger.count_for(cloud, now);
    }
    let webhook = Webhook::new(
        &ctx,
        settings.webhook_address.as_deref(),
        load(&ctx, webhook::KEY).await,
        cloud.is_some(),
    )
    .await;
    let (done, mut finished) = mpsc::channel(64);
    let mut world = World {
        ctx,
        trouble: cloud.is_none().then_some(Trouble::NoAccount),
        cloud,
        nearby: Nearby::new(connector, keys(&settings.lock_keys, signed.as_ref())),
        signin,
        signed,
        typed,
        typed_keys: settings.lock_keys,
        code: None,
        account_since: Instant::now(),
        account_changed: false,
        unlisted: false,
        offered: None,
        remotes: Remotes::new(settings.remote_buttons),
        webhook,
        webhook_busy: false,
        webhook_asked: Instant::now(),
        leaving: false,
        removal_waits: None,
        last_event: None,
        timing,
        ledger,
        devices: BTreeMap::new(),
        listing: false,
        relisted_for_missing: None,
        rotation: Vec::new(),
        next_in_rotation: 0,
        sweep: VecDeque::new(),
        quiet_until: None,
        reported: None,
        readings_dirty: false,
        ledger_dirty: false,
        use_proxies: settings.bluetooth_proxies,
        radio: if radio.is_some() && settings.bluetooth {
            RadioState::Listening
        } else {
            RadioState::Off
        },
        ears: BTreeMap::new(),
        proxies: Vec::new(),
        map_dirty: false,
        strangers: std::collections::BTreeSet::new(),
        impostors: BTreeSet::new(),
        full_said: false,
        let_back,
        done,
    };
    world.restore(saved).await;
    world.remotes.restore(&world.ctx, remotes).await;
    if world.cloud.is_none() {
        world.unread().await;
    }
    world.report_health().await;

    let mut list_backoff = Backoff::new();
    let mut next_list = world.cloud.is_some().then(Instant::now);
    let mut next_webhook = (world.cloud.is_some() && world.webhook.has_work()).then(Instant::now);
    let mut next_poll = Instant::now() + timing.min_gap;
    let mut save = tokio::time::interval(Duration::from_secs(60));
    save.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut redraw = tokio::time::interval(world.timing.redraw);
    redraw.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let list_at = next_list.unwrap_or_else(far_future);
        tokio::select! {
            incoming = world.ctx.next() => {
                let Some(incoming) = incoming else { break };
                world.incoming(incoming).await;
            }
            _ = tokio::time::sleep_until(next_webhook.unwrap_or_else(far_future)), if next_webhook.is_some() => {
                next_webhook = Some(Instant::now() + timing.relist);
                // A removal that was prepared and never came: the extension stays.
                if !world.webhook_busy {
                    world.leaving = false;
                }
                world.ask_webhook();
            }
            _ = tokio::time::sleep_until(list_at), if next_list.is_some() => {
                next_list = None;
                world.list();
            }
            _ = tokio::time::sleep_until(next_poll) => {
                world.poll_next().await;
                next_poll = Instant::now() + world.gap();
            }
            Some(done) = finished.recv() => match done {
                // About the account used before this one.
                Done::Listed { asked, .. }
                | Done::Status { asked, .. }
                | Done::Failed { asked, .. }
                    if asked < world.account_since => {}
                Done::Webhook(_) if world.webhook_asked < world.account_since => {
                    world.webhook_free();
                    next_webhook = world.cloud.is_some().then(Instant::now);
                }
                Done::Code { code, action } => world.show(code, action),
                Done::SignedIn { signed, action } => world.signed_in(signed, action).await,
                Done::Moved { settled, signed, action } => {
                    let left = matches!(settled.standing, webhook::Standing::Not(_));
                    world.webhook.settled(&world.ctx, settled).await;
                    world.use_account(*signed, action, Some(left)).await;
                    world.webhook_free();
                }
                Done::SigningOut { settled, action } => world.signed_out(settled, action).await,
                Done::Listed { result: Ok(list), .. } => {
                    world.listing = false;
                    list_backoff.succeeded();
                    world.worked().await;
                    world.adopt(list).await;
                    next_list = Some(Instant::now() + timing.relist);
                    // With nothing to read until now, the next poll was a long way off.
                    if !world.sweep.is_empty() {
                        next_poll = next_poll.min(Instant::now() + timing.min_gap);
                    }
                }
                Done::Listed { result: Err(error), .. } => {
                    world.listing = false;
                    let wait = match &error {
                        CloudError::Unauthorized if !world.worked_today() => timing.refused,
                        _ => list_backoff.failed().max(world.wait_for(&error)),
                    };
                    world.failed(error).await;
                    next_list = Some(Instant::now() + wait);
                }
                Done::Status { id, result, asked, caused_by } => {
                    world.status(&id, result, asked, caused_by).await;
                }
                Done::Accepted { id, caused_by } => {
                    if let Some(known) = world.devices.get_mut(&id) {
                        known.commanded = Some((caused_by, Instant::now()));
                    }
                }
                Done::Followed { id, reading, caused_by } => {
                    world.followed(&id, *reading, caused_by).await;
                }
                Done::Webhook(webhook::Next::Register(_)) if world.leaving => world.webhook_free(),
                Done::Webhook(webhook::Next::Register(address)) => world.register(address).await,
                Done::TakenBack(settled) => {
                    world.webhook_busy = false;
                    // The extension stays when its address does.
                    world.leaving = !matches!(settled.standing, webhook::Standing::Not(_));
                    world.webhook.settled(&world.ctx, settled).await;
                    // The core may have stopped waiting for this answer and kept the extension.
                    next_webhook = Some(Instant::now() + timing.stays);
                }
                Done::Webhook(webhook::Next::Done(settled)) => {
                    if settled.again {
                        next_webhook = Some(Instant::now() + timing.refused);
                    } else if !matches!(settled.standing, webhook::Standing::Not(_)) {
                        world.worked().await;
                    }
                    world.webhook.settled(&world.ctx, settled).await;
                    world.webhook_free();
                }
                Done::Commanded { id, caused_by } => {
                    // An event or an advert may show the change before it's read back.
                    if let Some(known) = world.devices.get_mut(&id) {
                        known.commanded = Some((caused_by.clone(), Instant::now()));
                    }
                    world.worked().await;
                    world.recheck(id, Some(caused_by));
                }
                Done::Recheck { id, caused_by } => {
                    world.read(&id, caused_by).await;
                }
                Done::Failed { error, .. } => world.failed(error).await,
                Done::Spent(calls) => {
                    let now = world.now();
                    world.ledger.budget.spend(calls, now);
                    world.ledger_dirty = true;
                }
            },
            event = next_radio(&mut radio) => match event {
                Some(ble::Radio::Listening) => world.listening(),
                Some(ble::Radio::Advert(advert)) => world.hear(&advert, None, Instant::now()).await,
                Some(ble::Radio::Proxied { advert, proxy, age }) => {
                    let at = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
                    world.hear(&advert, Some(proxy), at).await;
                }
                Some(ble::Radio::Proxies(proxies)) => world.proxies(proxies),
                Some(ble::Radio::Failed(why)) => world.deaf(why),
                None => radio = None,
            },
            _ = redraw.tick() => world.redraw().await,
            _ = save.tick() => world.save().await,
        }
        if std::mem::take(&mut world.account_changed) {
            list_backoff.succeeded();
            next_list = world.cloud.is_some().then(Instant::now);
            next_webhook = (world.cloud.is_some() && world.webhook.has_work()).then(Instant::now);
            // With no account the next poll was a long way off.
            next_poll = Instant::now() + timing.min_gap;
        }
        world.report_health().await;
    }
    world.save().await;
    // Tells whatever still follows a lock to let go of it. A device left connected would stop
    // advertising and take no other connection.
    drop(finished);
    let _ = tokio::time::timeout(LET_GO, world.nearby.closed()).await;
    Ok(())
}

/// Why no device can be reached, and what to do about it, with no account, no radio of this
/// machine's and no proxy online. `known` is whether ESPHome has named proxies, all offline.
fn no_source(radio: &RadioState, use_proxies: bool, known: bool) -> String {
    if use_proxies && known {
        const OFFLINE: &str = "The ESPHome Bluetooth proxies are offline. Check their power and Wi-Fi, and that the ESPHome extension is running.";
        return match radio {
            RadioState::Failed(why) => format!("Bluetooth is not working ({why}). {OFFLINE}"),
            _ => OFFLINE.into(),
        };
    }
    let proxies = if use_proxies {
        "list a Bluetooth proxy in the ESPHome extension's settings (requires the ESPHome extension)"
    } else {
        "turn on \"Use ESPHome Bluetooth proxies\" and list a Bluetooth proxy in the ESPHome extension's settings (requires the ESPHome extension)"
    };
    match radio {
        RadioState::Failed(why) => format!(
            "Bluetooth is not working ({why}). To reach your devices another way, sign in to SwitchBot in this extension's settings, or {proxies}."
        ),
        _ => format!(
            "No device source is configured. Sign in to SwitchBot in this extension's settings, enable Bluetooth, or {proxies}."
        ),
    }
}

impl World {
    fn now(&self) -> u64 {
        (self.timing.now)()
    }

    fn worked_today(&self) -> bool {
        self.ledger.worked_on == Some(self.now() / 86_400)
    }

    /// A call went through: the token is good today.
    async fn worked(&mut self) {
        let today = self.now() / 86_400;
        if matches!(
            self.trouble,
            Some(Trouble::Refused | Trouble::Spent | Trouble::Unreachable(_))
        ) {
            self.trouble = None;
            self.quiet_until = None;
        }
        if self.ledger.worked_on != Some(today) {
            self.ledger.worked_on = Some(today);
            self.save_ledger().await;
        }
    }

    /// How long a failure asks the extension to stay quiet.
    fn wait_for(&self, error: &CloudError) -> Duration {
        match error {
            CloudError::TooMany(after) => after.unwrap_or(Duration::from_secs(60)),
            CloudError::Unauthorized => {
                Duration::from_secs(self.ledger.budget.resets_at().saturating_sub(self.now()) + 60)
            }
            _ => Duration::ZERO,
        }
    }

    async fn failed(&mut self, error: CloudError) {
        match &error {
            CloudError::Unauthorized if self.worked_today() => {
                // It worked earlier today: the day's calls are spent, maybe by another app.
                self.ledger.budget.exhaust(self.now());
                self.save_ledger().await;
                self.trouble = Some(Trouble::Spent);
                self.quiet_until = Some(Instant::now() + self.wait_for(&error));
            }
            CloudError::Unauthorized => {
                self.trouble = Some(Trouble::Refused);
                self.quiet_until = Some(Instant::now() + self.timing.refused);
            }
            CloudError::TooMany(_) => {
                self.quiet_until = Some(Instant::now() + self.wait_for(&error));
            }
            CloudError::Unreachable(why)
                if !matches!(self.trouble, Some(Trouble::Refused | Trouble::Spent)) =>
            {
                self.trouble = Some(Trouble::Unreachable(why.clone()));
            }
            _ => {}
        }
    }

    /// Fetches the device list, off the loop.
    fn list(&mut self) {
        let Some(cloud) = self.cloud.clone() else {
            return;
        };
        if self.listing {
            return;
        }
        self.listing = true;
        self.ledger.budget.spend(1, self.now());
        self.ledger_dirty = true;
        let done = self.done.clone();
        let asked = Instant::now();
        tokio::spawn(async move {
            let result = cloud.devices().await;
            let _ = done.send(Done::Listed { result, asked }).await;
        });
    }

    /// Describes the devices the last run knew and reports their last readings, before SwitchBot
    /// has answered anything. Each is read again first thing once SwitchBot answers.
    async fn restore(&mut self, saved: Vec<Saved>) {
        let now = self.now();
        let before = saved.len();
        let (saved, gone): (Vec<Saved>, Vec<Saved>) = saved
            .into_iter()
            .partition(|s| s.from_cloud || !forgotten(s.heard_at, now));
        for s in gone {
            self.let_back_later(s.listed.id);
        }
        // Forgetting one is saved, so it doesn't come back.
        self.readings_dirty |= saved.len() != before;
        let listed: Vec<Listed> = saved.iter().map(|s| s.listed.clone()).collect();
        let mut readings: BTreeMap<String, (Reading, bool, Option<u64>)> = saved
            .into_iter()
            .map(|s| (s.listed.id, (s.reading, s.from_cloud, s.heard_at)))
            .collect();
        for listed in hubs_first(&listed) {
            let Some(family) = Family::of(&listed.device_type) else {
                continue;
            };
            let (reading, from_cloud, heard_at) = readings.remove(&listed.id).unwrap_or_default();
            let mut known = Known::new(listed.clone(), family, reading);
            known.from_cloud = from_cloud;
            known.heard_at = heard_at;
            if self.describe(&mut known).await.is_ok() {
                self.report(&known, None, true);
            }
            if !family.silent() {
                self.sweep.push_back(known.listed.id.clone());
            }
            self.devices.insert(known.listed.id.clone(), known);
        }
        self.draw().await;
        self.rotate();
    }

    async fn draw(&mut self) {
        let devices = self.devices.values().map(|known| network::Drawn {
            listed: &known.listed,
            through_cloud: known.from_cloud,
            heard: self
                .ears
                .get(&known.listed.id)
                .into_iter()
                .flatten()
                .filter(|(_, ear)| ear.at.elapsed() < self.timing.heard)
                .map(|(via, ear)| (via.as_deref(), ear.rssi))
                .collect(),
            came: known.came.as_ref(),
        });
        let map = network::draw(devices, self.cloud.is_some(), &self.proxies);
        self.ctx.set_networks(vec![map]).await;
        self.map_dirty = false;
    }

    /// Reports a change of a device that isn't among `devices` just now, and puts it back. When the
    /// change came another way than the last one, the map is sent first, so that the message is
    /// drawn along the way it came.
    async fn came_by(&mut self, mut known: Known, came: network::Came, by: Option<ContextId>) {
        let id = known.listed.id.clone();
        let moved = known.came.as_ref() != Some(&came);
        known.came = Some(came);
        self.devices.insert(id.clone(), known);
        if moved {
            self.draw().await;
        }
        if let Some(known) = self.devices.get(&id) {
            self.report(known, by, false);
        }
    }

    fn heard_lately(&self, id: &str) -> bool {
        self.heard_within(id, self.timing.heard)
    }

    /// Whether anything heard the device in the last `time`.
    fn heard_within(&self, id: &str, time: Duration) -> bool {
        self.ears
            .get(id)
            .is_some_and(|ears| ears.values().any(|ear| ear.at.elapsed() < time))
    }

    /// Every `timing.redraw`: forgets devices quiet for too long (one only Bluetooth knows goes
    /// unavailable, one the account lists is polled again), and draws the map if it changed.
    async fn redraw(&mut self) {
        let heard = self.timing.heard;
        for ears in self.ears.values_mut() {
            let before = ears.len();
            ears.retain(|_, ear| ear.at.elapsed() < heard);
            if ears.len() != before {
                self.map_dirty = true;
            }
        }
        let quiet: Vec<String> = self
            .ears
            .iter()
            .filter(|(_, ears)| ears.is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        for id in quiet {
            self.ears.remove(&id);
            self.map_dirty = true;
            // With no account, nothing else reads one the account listed.
            let account = self.cloud.is_some();
            let known = self.devices.get(&id);
            if known.is_some_and(|known| !known.from_cloud || !account) {
                self.set_available(&id, false).await;
            }
        }
        let now = self.now();
        let forget: Vec<String> = self
            .devices
            .iter()
            .filter(|(_, known)| !known.from_cloud && forgotten(known.heard_at, now))
            .map(|(id, _)| id.clone())
            .collect();
        for id in forget {
            self.devices.remove(&id);
            self.let_back_later(id.clone());
            // There's room again: say so again the next time the list fills.
            self.full_said = false;
            self.readings_dirty = true;
            self.map_dirty = true;
        }
        if self.map_dirty {
            self.draw().await;
        }
    }

    /// The ESPHome Bluetooth proxies there are now.
    fn proxies(&mut self, proxies: Vec<ble::Proxy>) {
        if proxies != self.proxies {
            for proxy in &proxies {
                let was = self.proxies.iter().find(|p| p.device == proxy.device);
                if proxy.online && !was.is_some_and(|was| was.online) {
                    tracing::info!(proxy = %proxy.name, "receiving advertisements through an ESPHome Bluetooth proxy");
                }
            }
            self.proxies = proxies;
            self.map_dirty = true;
        }
    }

    /// Whether an ESPHome Bluetooth proxy is listening for this extension.
    fn proxied(&self) -> bool {
        self.proxies.iter().any(|proxy| proxy.online)
    }

    /// Bluetooth is scanning, after starting or after trouble.
    fn listening(&mut self) {
        if matches!(self.radio, RadioState::Failed(_)) {
            tracing::info!("SwitchBot over Bluetooth: working again");
        }
        self.radio = RadioState::Listening;
    }

    /// Bluetooth can't be used.
    fn deaf(&mut self, why: String) {
        if self.radio != RadioState::Failed(why.clone()) {
            tracing::warn!("SwitchBot over Bluetooth: {why}");
            self.radio = RadioState::Failed(why);
        }
    }

    /// Remembers that the device `id`, only Bluetooth knew, was forgotten, so it's let back in if
    /// heard again; the oldest goes when [`MAX_LET_BACK`] are remembered. Only an address that
    /// held a place for a day gets here, so made-up ones can push a real device out of this list
    /// only after it has been quiet for a day of theirs.
    fn let_back_later(&mut self, id: String) {
        self.let_back.retain(|known| *known != id);
        if self.let_back.len() >= MAX_LET_BACK {
            self.let_back.pop_front();
        }
        self.let_back.push_back(id);
    }

    /// Whether one more device that only Bluetooth knows may be kept, [`MAX_HEARD`] being the
    /// most. Called for an advert from a device not seen before, when there is no account.
    ///
    /// Full, a new one is left out rather than an old one dropped to make room: the extension
    /// can't tell a device someone added from one merely heard, and a stream of made-up
    /// addresses mustn't be able to push a real device out. Room comes back as devices that
    /// have gone quiet are forgotten. One forgotten that way is let back in regardless.
    fn room_for_heard(&self) -> bool {
        let heard = self
            .devices
            .values()
            .filter(|known| !known.from_cloud)
            .count();
        heard < MAX_HEARD
    }

    /// Takes in a Bluetooth advert: a device the account lists, or with no account, any
    /// SwitchBot device nearby (the core keeps a new one aside until someone adds it).
    /// `via` is the proxy that heard it, by its id in ESPHome; `None` for this machine's radio.
    /// `at` is when the advert was sent: now for this machine's radio, earlier for a proxy's.
    async fn hear(&mut self, advert: &ble::Advert, via: Via, at: Instant) {
        if at.elapsed() >= self.timing.heard {
            return; // a proxy kept it for longer than a device counts as nearby
        }
        let Some(mac) = advert.mac() else {
            return;
        };
        if advert.claims_another_address() {
            if noted(
                &mut self.impostors,
                &mac,
                "SwitchBot devices named in adverts from another address",
            ) {
                tracing::warn!(
                    "heard an advert naming SwitchBot device {mac} from a different Bluetooth address; ignoring adverts like it"
                );
            }
            return;
        }
        let hint = self
            .devices
            .get(&mac)
            .map(|known| known.listed.device_type.clone());
        let Some(heard) = ble::parse(advert, hint.as_deref()) else {
            return;
        };
        if via.is_none() {
            self.radio = RadioState::Listening;
        }
        if !self.devices.contains_key(&mac) {
            // With an account, only its devices: a neighbour's SwitchBot is the neighbour's. Said
            // once per device, so one whose Bluetooth address isn't its cloud id can be spotted.
            if self.cloud.is_some() {
                if noted(
                    &mut self.strangers,
                    &mac,
                    "SwitchBot devices the account does not list",
                ) {
                    tracing::info!(
                        "heard a SwitchBot {} ({mac}) over Bluetooth that the account does not list; leaving it be",
                        crate::model::readable(heard.device_type)
                    );
                }
                return;
            }
            let Some(family) = Family::of(heard.device_type) else {
                return;
            };
            let returning = self.let_back.contains(&mac);
            if !returning && !self.room_for_heard() {
                if !self.full_said {
                    self.full_said = true;
                    tracing::warn!(
                        "heard more than {MAX_HEARD} SwitchBot devices over Bluetooth; leaving the rest be"
                    );
                }
                return;
            }
            let listed = Listed {
                name: format!(
                    "{} {}",
                    crate::model::readable(heard.device_type),
                    &mac[mac.len().saturating_sub(4)..]
                ),
                id: mac.clone(),
                device_type: heard.device_type.to_owned(),
                hub: None,
            };
            let mut known = Known::new(listed, family, Reading::default());
            known.from_cloud = false;
            if self.describe(&mut known).await.is_err() {
                return;
            }
            self.devices.insert(mac.clone(), known);
            self.readings_dirty = true;
            if returning {
                self.let_back.retain(|known| *known != mac);
            }
        }
        let ear = Ear {
            at,
            rssi: heard.rssi,
        };
        let quality = |ear: &Ear| {
            ear.rssi
                .map(|dbm| irori_types::LinkQuality::from_rssi(i64::from(dbm)))
        };
        let ears = self.ears.entry(mac.clone()).or_default();
        match ears.get(&via) {
            // An answer can repeat what this ear already heard later.
            Some(before) if before.at > at => {}
            Some(before) if quality(before) == quality(&ear) => {
                ears.insert(via.clone(), ear);
            }
            _ => {
                ears.insert(via.clone(), ear);
                self.map_dirty = true;
            }
        }
        let Some(mut known) = self.devices.remove(&mac) else {
            return;
        };
        let now = self.now();
        if known
            .heard_at
            .is_none_or(|at| now.saturating_sub(at) >= 3_600)
        {
            known.heard_at = Some(now);
            self.readings_dirty = true;
        }
        if known.advert_at.is_some_and(|newest| newest > at) {
            // Older than the reading already taken in: still heard, but its reading is stale.
            self.devices.insert(mac.clone(), known);
            self.set_available(&mac, true).await;
            return;
        }
        known.advert_at = Some(at);
        let before = known.reading.clone();
        let mut said = heard.reading;
        known.advert_said = guarded(&said);
        if known.distrusted {
            unguard(&mut said);
        }
        known.reading.merge(said);
        if known.reading != before {
            self.readings_dirty = true;
            let keys = map::entities(known.family, &known.reading);
            if keys.len() != known.described.len()
                || keys.iter().any(|e| !known.described.contains(e.key))
            {
                let _ = self.describe(&mut known).await;
            }
            let caused_by = known.commanded_lately();
            self.came_by(known, network::Came::Air(via), caused_by)
                .await;
        } else {
            self.devices.insert(mac.clone(), known);
        }
        self.set_available(&mac, true).await;
    }

    /// Whatever the core passes on: a service call, an event of SwitchBot's, or the word that the
    /// extension is about to be removed.
    async fn incoming(&mut self, incoming: Incoming) {
        const NO: &str = "SwitchBot does not support this";
        match incoming {
            Incoming::Call(call) => self.command(call).await,
            Incoming::Webhook(hook) => {
                if !self.webhook.accepts(&hook.token) {
                    hook.reply(Err("no such address".into()));
                    return;
                }
                let event = webhook::event(&hook.body);
                hook.reply(Ok(()));
                if let Some(event) = event {
                    self.event(event).await;
                }
            }
            Incoming::Removing(removing) => {
                // From here nothing new is registered. An address on its way to SwitchBot is
                // waited for, so it's deleted too.
                self.leaving = true;
                if self.webhook_busy {
                    self.removal_waits = Some(removing);
                } else {
                    self.take_back(removing);
                }
            }
            Incoming::Action(action) => match action.action_id.as_str() {
                SIGN_IN => self.sign_in(action),
                SIGN_OUT => self.sign_out(action).await,
                _ => action.reply(Err(NO.into())),
            },
            Incoming::Unpair(unpair) => unpair.reply(Err(NO.into())),
            Incoming::Picture(picture) => picture.reply(Err(NO.into())),
            Incoming::Live(live) => live.feed.end(Some(NO.into())),
            Incoming::Talk(talk) => talk.line.end(Some(NO.into())),
            Incoming::History(history) => history.reply(Err(NO.into())),
            Incoming::Ask(ask) => ask.reply(Err(NO.into())),
        }
    }

    /// The names of the locks signing in again would bring a Bluetooth key for: those the account
    /// got since, or that SwitchBot could not be asked about.
    fn locks_to_ask_for(&self) -> Vec<&str> {
        let Some(signed) = &self.signed else {
            return Vec::new();
        };
        if self.radio != RadioState::Listening {
            return Vec::new();
        }
        self.devices
            .iter()
            .filter(|(id, known)| {
                known.from_cloud
                    && matches!(known.family, Family::Lock { .. })
                    && !self.nearby.has_key(id)
                    && !signed.is_keyless(id)
            })
            .map(|(_, known)| known.listed.name.as_str())
            .collect()
    }

    /// Offers to sign in, or once someone has, to sign out. Both when signing in again helps:
    /// SwitchBot stopped taking the sign-in, or a lock's key is missing.
    async fn offer(&mut self) {
        let mut actions = Vec::new();
        if self.signed.is_none()
            || self.trouble == Some(Trouble::Refused)
            || !self.locks_to_ask_for().is_empty()
        {
            actions.push(SIGN_IN.to_owned());
        }
        if self.signed.is_some() {
            actions.push(SIGN_OUT.to_owned());
        }
        if self.offered.as_ref() != Some(&actions) {
            self.ctx.set_available_actions(actions.clone()).await;
            self.offered = Some(actions);
        }
    }

    /// Signs in to an account, off the loop: with an email address and password, or with a code
    /// for the SwitchBot app.
    fn sign_in(&mut self, action: IncomingAction) {
        let (signin, done) = (self.signin.clone(), self.done.clone());
        let code = self.code.clone();
        tokio::spawn(async move {
            let came = match (action.way.as_deref(), action.wait) {
                (Some("password"), false) => {
                    let (email, password) = (action.field("email"), action.field("password"));
                    let asked = signin
                        .with_password(email.unwrap_or_default(), password.unwrap_or_default());
                    asked.await.map(|signed| Scan::Done(Box::new(signed)))
                }
                (Some("app"), false) => Ok(Scan::Expired),
                (Some("app"), true) => match &code {
                    Some(code) => signin.scanned(code).await,
                    // The extension was started again since.
                    None => Ok(Scan::Expired),
                },
                _ => Err("SwitchBot has no such way to sign in.".into()),
            };
            match (came, code) {
                (Ok(Scan::Done(signed)), _) => {
                    let _ = done.send(Done::SignedIn { signed, action }).await;
                }
                (Ok(Scan::Waiting), Some(code)) => action.answer(Ok(to_scan(&code))),
                // The first code, or the next one when it ran out.
                (Ok(_), _) => match signin.code().await {
                    Ok(code) => {
                        let _ = done.send(Done::Code { code, action }).await;
                    }
                    Err(why) => action.answer(Err(why)),
                },
                (Err(why), _) => action.answer(Err(why)),
            }
        });
    }

    fn show(&mut self, code: signin::Code, action: IncomingAction) {
        let answer = to_scan(&code);
        self.code = Some(code);
        action.answer(Ok(answer));
    }

    /// Someone signed in. Another account than the one used until now is taken up only once Irori's
    /// address was deleted from that one, while it can still be asked.
    async fn signed_in(&mut self, signed: Box<SignedIn>, action: IncomingAction) {
        let work = self.webhook.removal();
        let before = self
            .cloud
            .clone()
            .filter(|cloud| cloud.fingerprint() != signed.cloud.fingerprint());
        let Some(before) = before.filter(|_| self.webhook_busy || !work.is_nothing()) else {
            self.use_account(*signed, action, None).await;
            return;
        };
        let done = self.done.clone();
        if self.webhook_busy {
            // The address may be on its way to that account right now.
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let _ = done.send(Done::SignedIn { signed, action }).await;
            });
            return;
        }
        self.webhook_busy = true;
        tokio::spawn(async move {
            let settled = work.take_back(&before, &done).await;
            let _ = done
                .send(Done::Moved {
                    settled,
                    signed,
                    action,
                })
                .await;
        });
    }

    /// Takes up the account someone signed in to: kept first, then used at once. `left` is whether
    /// Irori's address is still on the account used before, when it was asked to delete it.
    async fn use_account(&mut self, signed: SignedIn, action: IncomingAction, left: Option<bool>) {
        let mut said = signed.describe();
        if left == Some(true) {
            said.push_str(
                " Irori could not delete its address for events from the account used before.",
            );
        }
        let kept = match serde_json::to_value(&signed.saved) {
            Ok(value) => self.ctx.store(signin::KEY, value).await.is_ok(),
            Err(_) => false,
        };
        if !kept {
            // The account used until now goes on, and gets Irori's address back.
            if left.is_some() {
                self.webhook.account(self.cloud.is_some());
                self.account_changed = true;
            }
            action.answer(Err("Irori could not save the sign-in. Try again.".into()));
            return;
        }
        self.code = None;
        self.signed = Some(signed.saved);
        self.take_up(Some(signed.cloud));
        // Listing the devices was one of the account's calls.
        self.ledger.budget.spend(1, self.now());
        if let Ok(list) = signed.list {
            self.worked().await;
            self.adopt(list).await;
        }
        tracing::info!("signed in to a SwitchBot account");
        action.answer(Ok(ActionAnswer::said(said)));
    }

    /// Forgets the account. Irori's address is deleted from it first, while that's still
    /// possible.
    async fn sign_out(&mut self, action: IncomingAction) {
        if self.signed.is_none() {
            action.reply(Ok(()));
            return;
        }
        let work = self.webhook.removal();
        if self.webhook_busy {
            action.reply(Err(
                "Irori is updating its address on the SwitchBot account. Try again in a moment."
                    .into(),
            ));
            return;
        }
        let Some(cloud) = self.cloud.clone().filter(|_| !work.is_nothing()) else {
            self.forget_account(action).await;
            return;
        };
        self.webhook_busy = true;
        let done = self.done.clone();
        tokio::spawn(async move {
            let settled = work.take_back(&cloud, &done).await;
            let _ = done.send(Done::SigningOut { settled, action }).await;
        });
    }

    async fn signed_out(&mut self, settled: webhook::Settled, action: IncomingAction) {
        // An account that no longer takes Irori's calls can still be signed out of.
        let failed = match &settled.standing {
            webhook::Standing::Not(why) if self.trouble != Some(Trouble::Refused) => {
                Some(why.clone())
            }
            _ => None,
        };
        self.webhook.settled(&self.ctx, settled).await;
        match failed {
            Some(why) => action.reply(Err(format!("Not signed out: {why}"))),
            None => self.forget_account(action).await,
        }
        self.webhook_free();
    }

    async fn forget_account(&mut self, action: IncomingAction) {
        if self.ctx.forget(signin::KEY).await.is_err() {
            action.reply(Err(
                "Irori could not delete the saved sign-in. Try again.".into()
            ));
            return;
        }
        self.signed = None;
        let typed = self.typed.clone();
        self.take_up(typed.and_then(|account| self.signin.cloud(account).ok()));
        if self.cloud.is_none() {
            self.unread().await;
        }
        tracing::info!("signed out of the SwitchBot account");
        action.answer(Ok(ActionAnswer::said(
            "Signed out. Irori deleted the account's token and lock keys from this machine.",
        )));
    }

    /// With no account, nothing reads the devices it listed any more, unless they're nearby.
    async fn unread(&mut self) {
        let ids: Vec<String> = self
            .devices
            .iter()
            .filter(|(id, known)| known.from_cloud && !self.heard_lately(id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.set_available(&id, false).await;
        }
    }

    /// Uses another account from now on, or none.
    fn take_up(&mut self, cloud: Option<Cloud>) {
        if let Some(cloud) = &cloud {
            let now = self.now();
            self.ledger.count_for(cloud, now);
            self.ledger_dirty = true;
        }
        self.unlisted = true;
        self.trouble = cloud.is_none().then_some(Trouble::NoAccount);
        self.cloud = cloud;
        self.quiet_until = None;
        self.listing = false;
        self.account_since = Instant::now();
        self.account_changed = true;
        self.map_dirty = true;
        self.nearby
            .use_keys(keys(&self.typed_keys, self.signed.as_ref()));
        self.webhook.account(self.cloud.is_some());
    }

    /// Reads the account's devices again soon: signing out made them unavailable.
    async fn revive(&mut self) {
        let listed: Vec<(String, Family)> = self
            .devices
            .iter()
            .filter(|(_, known)| known.from_cloud)
            .map(|(id, known)| (id.clone(), known.family))
            .collect();
        for (id, family) in listed {
            if family.silent() {
                self.set_available(&id, true).await;
            } else if !self.sweep.contains(&id) {
                self.sweep.push_back(id);
            }
        }
    }

    /// Deletes Irori's address from the account, off the loop, and answers the removal with how
    /// that went.
    fn take_back(&mut self, removing: IncomingRemoving) {
        let work = self.webhook.removal();
        let Some(cloud) = self.cloud.clone() else {
            removing.reply(if work.is_nothing() {
                Ok(())
            } else {
                self.leaving = false;
                Err("Irori's address is still registered on the SwitchBot account. Sign in to SwitchBot in this extension's settings so that Irori can delete it.".into())
            });
            return;
        };
        self.webhook_busy = true;
        let done = self.done.clone();
        tokio::spawn(async move {
            let settled = work.take_back(&cloud, &done).await;
            let answer = match &settled.standing {
                webhook::Standing::Not(why) => Err(why.clone()),
                _ => Ok(()),
            };
            let _ = done.send(Done::TakenBack(settled)).await;
            removing.reply(answer);
        });
    }

    /// SwitchBot answered: a removal that waited for it can go on.
    fn webhook_free(&mut self) {
        self.webhook_busy = false;
        if let Some(removing) = self.removal_waits.take() {
            self.take_back(removing);
        }
    }

    /// Asks SwitchBot, off the loop, where the account's events go, and puts that right.
    fn ask_webhook(&mut self) {
        let Some(cloud) = self
            .cloud
            .clone()
            .filter(|_| !self.webhook_busy && !self.leaving)
        else {
            return;
        };
        if !self.webhook.has_work() {
            return;
        }
        self.webhook_busy = true;
        self.webhook_asked = Instant::now();
        let work = self.webhook.work();
        let done = self.done.clone();
        tokio::spawn(async move {
            let next = work.look(&cloud, &done).await;
            let _ = done.send(Done::Webhook(next)).await;
        });
    }

    async fn register(&mut self, address: String) {
        let Some(cloud) = self.cloud.clone() else {
            return;
        };
        self.webhook.registering(&self.ctx).await;
        let done = self.done.clone();
        tokio::spawn(async move {
            spent(&done).await;
            let settled = webhook::Work::register(&cloud, address).await;
            let _ = done.send(Done::Webhook(webhook::Next::Done(settled))).await;
        });
    }

    /// Takes in a change SwitchBot sent. It says only what changed, and nothing of whether the
    /// adverts can be trusted: an event and an advert may be of different moments.
    async fn event(&mut self, event: webhook::Event) {
        self.last_event = Some(Instant::now());
        let Some(mut known) = self
            .devices
            .get(&event.id)
            .is_some_and(|known| known.from_cloud)
            .then(|| self.devices.remove(&event.id))
            .flatten()
        else {
            return;
        };
        // Events can arrive out of order.
        if event.at.is_none() || event.at >= known.event_at {
            known.event_at = event.at.or(known.event_at);
            let mut reading = Reading::from_status(known.family, &event.context);
            // An event can be seconds late: an "open" that arrives after the device itself said
            // it is closed must not open it again. The two clocks may differ, so when they
            // disagree the cloud is asked, a moment later.
            if !known.distrusted && self.heard_since(&event, &known) {
                if contradicts(&reading, &known.reading) {
                    self.recheck(event.id.clone(), known.commanded_lately());
                }
                unguard(&mut reading);
            }
            if guarded(&reading) != Reading::default() {
                known.told_at = Some(Instant::now());
            }
            known.reading.merge(reading);
            self.readings_dirty = true;
            self.reshape(&mut known).await;
            let caused_by = known.commanded_lately();
            self.came_by(known, network::Came::Cloud, caused_by).await;
        } else {
            self.devices.insert(event.id.clone(), known);
        }
        self.set_available(&event.id, true).await;
    }

    /// Whether the device said how it is, over Bluetooth, after what `event` tells of. For an
    /// event with no time, whether it did just now.
    fn heard_since(&self, event: &webhook::Event, known: &Known) -> bool {
        let Some(at) = event.at else {
            return self.heard_within(&event.id, self.timing.reach);
        };
        let age = self.now().saturating_mul(1_000).saturating_sub(at);
        let happened = Instant::now().checked_sub(Duration::from_millis(age));
        known
            .advert_at
            .is_some_and(|heard| happened.is_none_or(|happened| heard >= happened))
    }

    /// Reads a device from the cloud in a moment, when SwitchBot has heard of its change too.
    fn recheck(&self, id: String, caused_by: Option<ContextId>) {
        let done = self.done.clone();
        let wait = self.timing.recheck;
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let _ = done.send(Done::Recheck { id, caused_by }).await;
        });
    }

    /// Whether SwitchBot's events reach Irori, going by the last one: then a contact sensor says
    /// itself when it changes.
    fn events_arrive(&self) -> bool {
        self.webhook.standing == webhook::Standing::Registered
            && self
                .last_event
                .is_some_and(|at| at.elapsed() < EVENTS_GO_QUIET)
    }

    /// Describes a device again when its last reading changed which entities it has.
    async fn reshape(&mut self, known: &mut Known) {
        let keys = map::entities(known.family, &known.reading);
        let reshaped = keys.len() != known.described.len()
            || keys.iter().any(|e| !known.described.contains(e.key))
            || known.version != known.reading.version;
        if reshaped {
            let _ = self.describe(known).await;
        }
    }

    /// Takes in what a lock says over its encrypted connection while it carries out a command.
    /// That is not a reading of the cloud's: the lock's answers can't be authenticated, so the
    /// cloud is asked as often as before.
    async fn followed(&mut self, id: &str, mut reading: Reading, caused_by: ContextId) {
        let Some(mut known) = self.devices.remove(id) else {
            return;
        };
        let now = Instant::now();
        if known.distrusted {
            unguard(&mut reading);
        } else {
            known.told_at = Some(now);
            // A proxy's answer may still bring an advert from before the bolt turned.
            known.advert_at = Some(now);
        }
        known.reading.merge(reading);
        self.readings_dirty = true;
        self.report(&known, Some(caused_by), false);
        self.devices.insert(id.to_owned(), known);
        self.set_available(id, true).await;
    }

    /// Takes in a fresh device list: describes what's new or changed, removes what's gone,
    /// and lists what Irori can't use.
    async fn adopt(&mut self, list: DeviceList) {
        let ids: BTreeSet<String> = list.devices.iter().map(|d| d.id.clone()).collect();
        let hubs: BTreeSet<String> = list
            .devices
            .iter()
            .filter(|d| is_hub(d))
            .map(|d| d.id.clone())
            .collect();
        let gone: Vec<String> = self
            .devices
            .iter()
            .filter(|(id, known)| known.from_cloud && !ids.contains(*id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            // Deleted in the app but still nearby: Bluetooth keeps it.
            if self.heard_lately(&id)
                && let Some(known) = self.devices.get_mut(&id)
            {
                known.from_cloud = false;
                known.listed.hub = None;
                continue;
            }
            self.devices.remove(&id);
            self.readings_dirty = true;
            if let Ok(unique_id) = UniqueId::try_from(id.as_str()) {
                let _ = self.ctx.remove_device(unique_id).await;
            }
        }

        let mut unmodeled = Vec::new();
        for listed in hubs_first(&list.devices) {
            let Some(family) = Family::of(&listed.device_type) else {
                unmodeled.push(Unmodeled {
                    device_unique_id: None,
                    platform: platform(&listed.device_type),
                    name: Name::try_from(listed.name.as_str()).ok(),
                    reason: None,
                });
                continue;
            };
            let mut listed = listed.clone();
            listed.hub = listed.hub.filter(|hub| hubs.contains(hub));
            if let Some(known) = self.devices.get_mut(&listed.id) {
                known.from_cloud = true;
            }
            let changed = self
                .devices
                .get(&listed.id)
                .is_none_or(|known| known.listed != listed);
            if !changed {
                continue;
            }
            if !self.devices.contains_key(&listed.id) && !family.silent() {
                self.sweep.push_back(listed.id.clone());
            }
            let mut known = match self.devices.remove(&listed.id) {
                Some(known) => Known {
                    family,
                    listed,
                    ..known
                },
                None => Known::new(listed, family, Reading::default()),
            };
            self.readings_dirty = true;
            if self.describe(&mut known).await.is_ok() {
                self.report(&known, None, true);
            }
            self.devices.insert(known.listed.id.clone(), known);
        }
        unmodeled.extend(self.remotes.adopt(&self.ctx, list.remotes, &hubs).await);
        // A remote found while its hub is down is down with it.
        for hub in hubs {
            if self.devices.get(&hub).is_some_and(|known| !known.available) {
                self.remotes.hub(&self.ctx, &hub, false).await;
            }
        }
        self.readings_dirty = true;
        self.ctx.set_unmodeled(unmodeled).await;
        if std::mem::take(&mut self.unlisted) {
            self.revive().await;
        }
        self.draw().await;
        self.rotate();
    }

    /// Describes a device and the entities it has now, and removes entities it no longer has.
    async fn describe(&self, known: &mut Known) -> Result<(), ()> {
        let device_id = UniqueId::try_from(known.listed.id.as_str()).map_err(drop)?;
        let name = Name::try_from(known.listed.name.as_str())
            .or_else(|_| Name::try_from(known.listed.device_type.as_str()))
            .map_err(drop)?;
        let device = DeviceDescription::new(device_id.clone(), name)
            .with_manufacturer(Some("SwitchBot".into()))
            .with_model(Some(
                crate::model::readable(&known.listed.device_type).to_owned(),
            ))
            .with_sw_version(known.reading.version.clone())
            .with_via_device_unique_id(
                known
                    .listed
                    .hub
                    .as_deref()
                    .and_then(|hub| UniqueId::try_from(hub).ok()),
            );
        if self.ctx.describe_device(device).await.is_err() {
            tracing::warn!("a SwitchBot device could not be added");
            return Err(());
        }
        known.version = known.reading.version.clone();
        let entities = map::entities(known.family, &known.reading);
        let keys: BTreeSet<&'static str> = entities.iter().map(|e| e.key).collect();
        for entity in entities {
            if known.described.contains(entity.key) {
                continue;
            }
            let description = EntityDescription::new(
                entity_id(&known.listed.id, entity.key)?,
                entity.capabilities,
            )
            .with_name(entity.name.and_then(|name| Name::try_from(name).ok()))
            .with_device_unique_id(Some(device_id.clone()))
            .with_entity_category(entity.category);
            if self.ctx.describe_entity(description).await.is_err() {
                tracing::warn!("a SwitchBot entity could not be added");
            }
        }
        for stale in known.described.difference(&keys) {
            if let Ok(id) = entity_id(&known.listed.id, stale) {
                let _ = self.ctx.remove_entity(id).await;
            }
        }
        known.described = keys;
        Ok(())
    }

    /// Reports every entity's state from the device's reading.
    fn report(&self, known: &Known, caused_by: Option<ContextId>, replayed: bool) {
        for key in &known.described {
            let Some(state) = map::state(known.family, key, &known.reading) else {
                continue;
            };
            let Ok(unique_id) = entity_id(&known.listed.id, key) else {
                continue;
            };
            self.ctx.report_state(
                StateReport::new(unique_id, Some(state))
                    .with_caused_by(caused_by.clone())
                    .with_replayed(replayed),
            );
        }
    }

    /// The polling order: every device that has something to read, the urgent ones twice.
    fn rotate(&mut self) {
        let pollable: Vec<(&String, &Known)> = self
            .devices
            .iter()
            .filter(|(_, known)| known.from_cloud && !known.family.silent())
            .collect();
        let mut rotation: Vec<String> = pollable.iter().map(|(id, _)| (*id).clone()).collect();
        rotation.extend(
            pollable
                .iter()
                .filter(|(_, known)| known.family.urgent())
                .map(|(id, _)| (*id).clone()),
        );
        if rotation == self.rotation {
            return;
        }
        // Carry on from the device that was next, so a fresh list doesn't send the rotation back
        // to the top and leave the devices near the end unread.
        let next = self
            .rotation
            .get(self.next_in_rotation)
            .and_then(|id| rotation.iter().position(|other| other == id))
            .unwrap_or(self.next_in_rotation);
        self.next_in_rotation = if rotation.is_empty() {
            0
        } else {
            next % rotation.len()
        };
        self.rotation = rotation;
    }

    /// The wait before the next status call: what the day's budget allows, never faster than
    /// the floor, and never reading one device more often than once a minute.
    fn gap(&self) -> Duration {
        let reserve = self.ledger.budget.limit() * COMMAND_RESERVE_PERCENT / 100;
        let per_device =
            self.timing.per_device / u32::try_from(self.rotation.len().max(1)).unwrap_or(u32::MAX);
        let floor = self.timing.min_gap.max(per_device);
        let pace = if self.sweep.is_empty() {
            self.ledger.budget.pace(self.now(), 1, reserve, floor)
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
        if self.quiet_until.is_some_and(|until| until > Instant::now()) {
            return;
        }
        // A new day starts a new count, even when nothing was spent since midnight.
        self.ledger.budget.roll(self.now());
        let reserve = self.ledger.budget.limit() * COMMAND_RESERVE_PERCENT / 100;
        if self.ledger.budget.remaining() <= reserve {
            return;
        }
        while let Some(id) = self.sweep.pop_front() {
            if self.wants_reading(&id) {
                self.read(&id, None).await;
                return;
            }
        }
        // The next device in the rotation that needs the cloud: one heard nearby is read from
        // its adverts, and one read a moment ago (an urgent one's second turn) can wait.
        for _ in 0..self.rotation.len() {
            let id = self.rotation[self.next_in_rotation % self.rotation.len()].clone();
            self.next_in_rotation = (self.next_in_rotation + 1) % self.rotation.len();
            let fresh = self
                .devices
                .get(&id)
                .and_then(|known| known.last_read)
                .is_some_and(|at| at.elapsed() < self.timing.per_device);
            if !fresh && self.wants_reading(&id) {
                self.read(&id, None).await;
                return;
            }
        }
    }

    /// Whether the cloud should be asked about `id`: the account lists it, and Bluetooth hasn't
    /// heard it lately, or its adverts aren't trusted. A lock, garage door or leak sensor heard
    /// nearby is still read now and then, to check its adverts. A contact sensor isn't: a home
    /// has many of them, and each would spend 144 calls a day. One whose changes SwitchBot sends
    /// is read a few times a day, in case an event was lost.
    fn wants_reading(&self, id: &str) -> bool {
        let Some(known) = self.devices.get(id).filter(|known| known.from_cloud) else {
            return false;
        };
        if known.family == Family::Contact && !known.distrusted && self.events_arrive() {
            return known
                .last_read
                .is_none_or(|at| at.elapsed() >= self.timing.told);
        }
        if !self.heard_lately(id) || known.distrusted {
            return true;
        }
        known.family.urgent()
            && known.family != Family::Contact
            && known
                .last_read
                .is_none_or(|at| at.elapsed() >= self.timing.confirm)
    }

    /// Reads one device's status, off the loop.
    async fn read(&mut self, id: &str, caused_by: Option<ContextId>) {
        let Some(cloud) = self.cloud.clone() else {
            return;
        };
        let Some(known) = self.devices.get_mut(id) else {
            return;
        };
        known.last_read = Some(Instant::now());
        self.ledger.budget.spend(1, self.now());
        self.ledger_dirty = true;
        let done = self.done.clone();
        let id = id.to_owned();
        let asked = Instant::now();
        tokio::spawn(async move {
            let result = cloud.status(&id).await;
            let _ = done
                .send(Done::Status {
                    id,
                    result,
                    asked,
                    caused_by,
                })
                .await;
        });
    }

    async fn status(
        &mut self,
        id: &str,
        result: Result<serde_json::Map<String, serde_json::Value>, CloudError>,
        asked: Instant,
        caused_by: Option<ContextId>,
    ) {
        // Any answer from SwitchBot says it's reachable and the token good, even one about the
        // device; and every answer but 171 says the device's hub is up.
        let hub_up = match &result {
            Ok(_) | Err(CloudError::DeviceOffline | CloudError::Refused { .. }) => Some(true),
            Err(CloudError::HubOffline) => Some(false),
            _ => None,
        };
        let available = match result {
            Ok(status) => {
                self.worked().await;
                let Some(mut known) = self.devices.remove(id) else {
                    return;
                };
                let mut reading = Reading::from_status(known.family, &status);
                let online = reading.online.unwrap_or(true);
                // A change came in while SwitchBot was answering. The answer may be from before
                // it, so where they disagree SwitchBot is asked again.
                let outdated = known.told_at.is_some_and(|told| told >= asked);
                if outdated {
                    if contradicts(&reading, &known.reading) {
                        self.recheck(id.to_owned(), caused_by.clone());
                    }
                    unguard(&mut reading);
                }
                // Only against adverts heard lately: one from hours ago may just be out of date.
                let heard = self.heard_lately(id);
                let mut contradicted = if outdated {
                    known.distrusted
                } else {
                    heard && contradicts(&reading, &known.advert_said)
                };
                if !outdated {
                    let first = contradicted && !known.distrusted && !known.doubted;
                    known.doubted = first;
                    if first {
                        contradicted = false;
                        unguard(&mut reading);
                        self.recheck(id.to_owned(), caused_by.clone());
                    }
                }
                if contradicted != known.distrusted {
                    if contradicted {
                        tracing::warn!(
                            "{}'s Bluetooth adverts disagree with SwitchBot's cloud; going by the cloud until they agree",
                            known.listed.name
                        );
                    } else if heard {
                        tracing::info!(
                            "{}'s Bluetooth adverts agree with SwitchBot's cloud again",
                            known.listed.name
                        );
                    }
                    known.distrusted = contradicted;
                }
                let before = known.reading.clone();
                known.reading.merge(reading);
                self.readings_dirty = true;
                self.reshape(&mut known).await;
                // An answer that says nothing new isn't a change, and leaves the way as it was.
                let came = match known.came.clone() {
                    Some(came) if known.reading == before => came,
                    _ => network::Came::Cloud,
                };
                self.came_by(known, came, caused_by).await;
                Some(online)
            }
            Err(CloudError::DeviceOffline | CloudError::HubOffline) => {
                self.worked().await;
                Some(false)
            }
            Err(CloudError::NotFound) => {
                // Gone from the account: a fresh list removes it properly. Not more often than the
                // lists come anyway, in case the account still lists it.
                self.worked().await;
                if self
                    .relisted_for_missing
                    .is_none_or(|at| at.elapsed() >= self.timing.relist)
                {
                    self.relisted_for_missing = Some(Instant::now());
                    self.list();
                }
                None
            }
            Err(error @ CloudError::Refused { .. }) => {
                self.worked().await;
                tracing::debug!("a SwitchBot status read failed: {}", error.describe());
                None
            }
            Err(error) => {
                self.failed(error).await;
                None
            }
        };
        // Offline to the cloud, but heard nearby: Bluetooth reaches it without its hub.
        if let Some(available) = available
            && (available || !self.heard_lately(id))
        {
            self.set_available(id, available).await;
        }
        // A hub with nothing of its own to read is only known to be up or down through the
        // devices behind it.
        let hub = self
            .devices
            .get(id)
            .and_then(|known| known.listed.hub.clone());
        if let (Some(hub), Some(up)) = (hub, hub_up) {
            self.set_available(&hub, up).await;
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
        set_available(&self.ctx, id, available).await;
        if matches!(self.devices.get(id), Some(known) if matches!(known.family, Family::Hub(_))) {
            // A remote is only its hub's infrared light.
            self.remotes.hub(&self.ctx, id, available).await;
        }
    }

    /// Carries out a service call, off the loop: over Bluetooth when the device is within reach
    /// and Irori can speak to it that way, else through SwitchBot. Answered when the device or
    /// SwitchBot took it. What happened is reported when it's read: from the lock as it turns, from
    /// the device's adverts, or from the cloud a few seconds later.
    async fn command(&mut self, call: IncomingCall) {
        const NO_SUCH: &str = "no SwitchBot device has that entity";
        let Some((id, key)) = call.call.unique_id.as_str().rsplit_once(':') else {
            call.reply(Err(ServiceError::failed(NO_SUCH)));
            return;
        };
        if self.remotes.has(id) {
            self.press(call);
            return;
        }
        let Some(known) = self.devices.get(id) else {
            call.reply(Err(ServiceError::failed(NO_SUCH)));
            return;
        };
        let commands = match map::command(known.family, key, &call.call.service, &known.reading) {
            Ok(commands) => commands,
            Err(error) => {
                call.reply(Err(error));
                return;
            }
        };
        let near = self
            .ears
            .get(id)
            .and_then(|ears| ears.get(&None))
            .is_some_and(|ear| ear.at.elapsed() < self.timing.reach);
        // What sends a lock's adverts would get its commands too, and could say it did them. When
        // the cloud contradicts those adverts, the cloud gets the commands.
        let trusted = !known.distrusted || self.cloud.is_none();
        let direct = (near && trusted)
            .then(|| {
                self.nearby
                    .order(&known.listed, key, &call.call.service, self.cloud.is_some())
            })
            .flatten();
        if direct.is_none() && self.cloud.is_none() {
            let why = self.nearby.why_not(&known.listed, known.family, near);
            call.reply(Err(ServiceError::unavailable(why)));
            return;
        }
        let turns = self.nearby.queue(id, known.family);
        let cloud = self.cloud.clone();
        let done = self.done.clone();
        let id = id.to_owned();
        let caused_by = call.call.context.id.clone();
        let timing = self.timing;
        let started = Instant::now();
        tokio::spawn(async move {
            let mut why_not_direct = None;
            // Held to the end, so two commands to one device are carried out in order.
            let mut turn_held = None;
            if direct.is_none()
                && let Some(turns) = &turns
            {
                match turns.take(started + LAST_START).await {
                    Ok(turn) => turn_held = Some(turn),
                    Err(error) => {
                        call.reply(Err(error));
                        return;
                    }
                }
            }
            if let Some(direct) = direct {
                match direct.carry_out(timing, cloud.is_some()).await {
                    nearby::Outcome::Done(follow) => {
                        call.reply(Ok(()));
                        let _ = done
                            .send(Done::Accepted {
                                id: id.clone(),
                                caused_by: caused_by.clone(),
                            })
                            .await;
                        follow.watch(&id, &caused_by, &done, timing).await;
                        return;
                    }
                    nearby::Outcome::Failed(error) => {
                        call.reply(Err(error));
                        return;
                    }
                    nearby::Outcome::TryCloud(why, turn) => {
                        tracing::info!("SwitchBot over Bluetooth: {why}; using the cloud instead");
                        why_not_direct = Some(why);
                        turn_held = Some(turn);
                    }
                }
            }
            let Some(cloud) = cloud else {
                let why = why_not_direct.unwrap_or_default();
                call.reply(Err(ServiceError::unavailable(format!(
                    "Bluetooth: {why}. Move the device closer, or sign in to SwitchBot in this extension's settings to use the cloud."
                ))));
                return;
            };
            // Whoever called is told it failed after ten seconds. Nothing is sent so late that it
            // would happen after that.
            if started.elapsed() > LAST_START {
                call.reply(Err(ServiceError::unavailable(format!(
                    "Bluetooth: {}. There was no time left to use the cloud. Try again.",
                    why_not_direct.unwrap_or_default()
                ))));
                return;
            }
            // With no connection nothing was sent, so it makes way for a command that waits.
            let patient =
                || time_to_connect(started) && turns.as_ref().is_none_or(|turns| !turns.wanted());
            let queued = turns.is_some();
            for command in &commands {
                let _ = done.send(Done::Spent(1)).await;
                let sending = cloud.command(&id, command, patient);
                let mut sent = in_turn(sending, queued, started).await;
                // 190 is SwitchBot's "something went wrong on our side": worth one more try.
                if matches!(sent, Err(CloudError::Refused { code: 190, .. }))
                    && started.elapsed() < LAST_START
                {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    // The retry is a call too, counted against the day's allowance.
                    let _ = done.send(Done::Spent(1)).await;
                    let sending = cloud.command(&id, command, patient);
                    sent = in_turn(sending, queued, started).await;
                }
                if let Err(error) = sent {
                    let mut reply = refusal(&error);
                    if let Some(why) = why_not_direct {
                        reply.message = format!("Bluetooth: {why}. Cloud: {}", reply.message);
                    }
                    call.reply(Err(reply));
                    match error {
                        CloudError::Unauthorized | CloudError::TooMany(_) => {
                            let _ = done
                                .send(Done::Failed {
                                    error,
                                    asked: started,
                                })
                                .await;
                        }
                        // It may have been carried out all the same.
                        CloudError::Unanswered => {
                            // The next command needn't wait for this.
                            drop(turn_held);
                            tokio::time::sleep(timing.recheck).await;
                            let caused_by = Some(caused_by);
                            let _ = done.send(Done::Recheck { id, caused_by }).await;
                        }
                        _ => {}
                    }
                    return;
                }
            }
            call.reply(Ok(()));
            let _ = done.send(Done::Commanded { id, caused_by }).await;
        });
    }

    /// Presses a button of an infrared remote, off the loop. Sent once and never again, whatever
    /// SwitchBot answers: a second press would undo a power button's first. There is nothing to
    /// read afterwards, since infrared light doesn't answer.
    fn press(&mut self, call: IncomingCall) {
        let command = match self
            .remotes
            .command(call.call.unique_id.as_str(), &call.call.service)
        {
            Ok(command) => command,
            Err(error) => {
                call.reply(Err(error));
                return;
            }
        };
        let Some(cloud) = self.cloud.clone() else {
            call.reply(Err(ServiceError::unavailable(
                "Infrared remotes need SwitchBot's cloud: sign in to SwitchBot in the extension's settings",
            )));
            return;
        };
        self.ledger.budget.spend(1, self.now());
        self.ledger_dirty = true;
        let done = self.done.clone();
        let started = Instant::now();
        tokio::spawn(async move {
            let (id, command) = command;
            let patient = || time_to_connect(started);
            let sent = cloud.command(&id, &command, patient).await;
            call.reply(sent.as_ref().map(drop).map_err(refusal));
            if let Err(error @ (CloudError::Unauthorized | CloudError::TooMany(_))) = sent {
                let _ = done
                    .send(Done::Failed {
                        error,
                        asked: started,
                    })
                    .await;
            }
        });
    }

    async fn report_health(&mut self) {
        // A device offline shows on its own page. A hub offline takes the devices behind it
        // with it, so it's worth saying here.
        let hubs: Vec<&str> = self
            .devices
            .values()
            .filter(|d| !d.available && matches!(d.family, Family::Hub(_)))
            .map(|d| d.listed.name.as_str())
            .collect();
        let health = match &self.trouble {
            // Bluetooth alone is a way to work; it's only trouble when Bluetooth isn't working.
            Some(Trouble::NoAccount) => match &self.radio {
                RadioState::Listening => Health::Running,
                _ if self.proxied() => Health::Running,
                radio => Health::Degraded(no_source(
                    radio,
                    self.use_proxies,
                    !self.proxies.is_empty(),
                )),
            },
            Some(Trouble::Refused) => Health::Degraded(
                "SwitchBot refused Irori's access to the account. Sign in to SwitchBot again in this extension's settings.".into(),
            ),
            Some(Trouble::Spent) => Health::Degraded(
                "SwitchBot's calls for today are used up (another app on the account, such as Home Assistant, may share them). Readings resume after midnight UTC.".into(),
            ),
            Some(Trouble::Unreachable(why)) => {
                Health::Degraded(format!("Cannot reach SwitchBot's cloud: {why}."))
            }
            None => match hubs.as_slice() {
                [] => Health::Running,
                [hub] => Health::Degraded(format!(
                    "The hub {hub} is offline, so the devices it reaches cannot be read. Check its power and Wi-Fi."
                )),
                _ => Health::Degraded(format!(
                    "{} SwitchBot hubs are offline, so the devices they reach cannot be read. Check their power and Wi-Fi.",
                    hubs.len()
                )),
            },
        };
        let health = match (&health, &self.webhook.standing) {
            (Health::Running, webhook::Standing::Not(why)) => {
                Health::Degraded(format!("SwitchBot's events do not reach Irori: {why}"))
            }
            _ => health,
        };
        let locks = self.locks_to_ask_for();
        let health = if health == Health::Running && !locks.is_empty() {
            let names: String = locks.join(", ").chars().take(120).collect();
            Health::Degraded(format!(
                "Irori has no Bluetooth key for: {names}. It controls this through SwitchBot's cloud only. To get the key, sign in to SwitchBot again in this extension's settings."
            ))
        } else {
            health
        };
        if self.reported.as_ref() != Some(&health) {
            self.ctx.set_health(health.clone()).await;
            self.reported = Some(health);
        }
        self.offer().await;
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
        self.save_readings().await;
    }

    async fn save_readings(&mut self) {
        if !self.readings_dirty {
            return;
        }
        let saved: Vec<Saved> = self
            .devices
            .values()
            .map(|known| Saved {
                listed: known.listed.clone(),
                reading: known.reading.clone(),
                from_cloud: known.from_cloud,
                heard_at: known.heard_at,
            })
            .collect();
        if let Ok(value) = serde_json::to_value(&saved)
            && self.ctx.store(DEVICES_KEY, value).await.is_ok()
            && let Ok(value) = serde_json::to_value(self.remotes.saved())
            && self.ctx.store(REMOTES_KEY, value).await.is_ok()
            && let Ok(value) = serde_json::to_value(&self.let_back)
            && self.ctx.store(LET_BACK_KEY, value).await.is_ok()
        {
            self.readings_dirty = false;
        }
    }
}

/// Waits for SwitchBot's answer to a command, and when it keeps others to the same device waiting
/// (`queued`), only until the core answers for it. Not less: SwitchBot may have the command, and
/// one that overtook it could be undone by it.
async fn in_turn(
    sent: impl Future<Output = Result<(), CloudError>>,
    queued: bool,
    started: Instant,
) -> Result<(), CloudError> {
    if !queued {
        return sent.await;
    }
    tokio::time::timeout_at(started + LAST_ANSWER, sent)
        .await
        .unwrap_or(Err(CloudError::Unanswered))
}

/// Whether a command that came in at `started` can wait for one more connection to SwitchBot.
fn time_to_connect(started: Instant) -> bool {
    started.elapsed() + cloud::COMMAND_CONNECTS_WITHIN < LAST_ANSWER
}

/// Counts one call to SwitchBot made off the loop.
async fn spent(done: &mpsc::Sender<Done>) {
    let _ = done.send(Done::Spent(1)).await;
}

async fn set_available(ctx: &ProtocolContext, id: &str, available: bool) {
    let Ok(device) = UniqueId::try_from(id) else {
        return;
    };
    let availability = if available {
        Availability::Available
    } else {
        Availability::Unavailable
    };
    let _ = ctx
        .set_availability(AvailabilityTarget::Device(device), availability)
        .await;
}

/// What a call through SwitchBot's cloud is answered with when it failed.
fn refusal(error: &CloudError) -> ServiceError {
    match error {
        CloudError::DeviceOffline | CloudError::HubOffline => {
            ServiceError::unavailable(error.describe())
        }
        CloudError::Unauthorized => ServiceError::unavailable(
            "SwitchBot is not taking calls: the token is wrong, or the day's calls are used up",
        ),
        _ => ServiceError::failed(error.describe()),
    }
}

/// What the page shows while the SwitchBot app is waited for.
fn to_scan(code: &signin::Code) -> ActionAnswer {
    ActionAnswer::scan(
        &code.qr,
        "Open the SwitchBot app on your phone, scan this code with it, and confirm the sign-in.",
    )
}

/// The locks' keys: those typed in the settings, and over them those the sign-in brought, which
/// SwitchBot itself says are right.
fn keys(
    typed: &BTreeMap<String, Result<ble::control::LockKey, String>>,
    signed: Option<&signin::Saved>,
) -> BTreeMap<String, Result<ble::control::LockKey, String>> {
    let mut keys = typed.clone();
    keys.extend(signed.into_iter().flat_map(signin::Saved::keys));
    keys
}

async fn load<T: serde::de::DeserializeOwned>(ctx: &ProtocolContext, key: &str) -> Option<T> {
    let value = ctx.load(key).await.ok().flatten()?;
    serde_json::from_value(value).ok()
}

fn entity_id(device: &str, key: &str) -> Result<UniqueId, ()> {
    UniqueId::try_from(format!("{device}:{key}")).map_err(drop)
}

/// A device type as an unmodeled platform: lower case, words joined by `_`.
fn platform(device_type: &str) -> ObjectId {
    let mut slug = String::new();
    for c in device_type.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('_') {
            slug.push('_');
        }
    }
    let slug = slug.trim_end_matches('_');
    ObjectId::try_from(if slug.is_empty() { "device" } else { slug })
        .unwrap_or_else(|_| ObjectId::try_from("device").expect("a valid object id"))
}

/// What a reading says about a home's safety: its bolt, door, contact and leak.
fn guarded(reading: &Reading) -> Reading {
    Reading {
        bolt: reading.bolt,
        door_open: reading.door_open,
        contact_open: reading.contact_open,
        leak: reading.leak,
        ..Reading::default()
    }
}

/// Leaves out of `reading` what [`guarded`] keeps.
fn unguard(reading: &mut Reading) {
    reading.bolt = None;
    reading.door_open = None;
    reading.contact_open = None;
    reading.leak = None;
}

/// Whether the cloud's reading contradicts what the adverts said on what [`guarded`] keeps. A
/// lock caught turning says nothing either way.
fn contradicts(cloud: &Reading, adverts: &Reading) -> bool {
    fn differ<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
        matches!((a, b), (Some(a), Some(b)) if a != b)
    }
    let turning = matches!(adverts.bolt, Some(Bolt::Locking | Bolt::Unlocking));
    (!turning && differ(cloud.bolt, adverts.bolt))
        || differ(cloud.door_open, adverts.door_open)
        || differ(cloud.contact_open, adverts.contact_open)
        || differ(cloud.leak, adverts.leak)
}

/// Whether a device only Bluetooth knows, last heard at `heard_at`, is to be forgotten.
fn forgotten(heard_at: Option<u64>, now: u64) -> bool {
    heard_at.is_some_and(|at| now.saturating_sub(at) > FORGET_UNHEARD_AFTER)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(365 * 86_400)
}

fn is_hub(listed: &Listed) -> bool {
    matches!(Family::of(&listed.device_type), Some(Family::Hub(_)))
}

/// Hubs first, so a device can say it's reached through one already described.
fn hubs_first(list: &[Listed]) -> Vec<&Listed> {
    let mut ordered: Vec<&Listed> = list.iter().filter(|d| is_hub(d)).collect();
    ordered.extend(list.iter().filter(|d| !is_hub(d)));
    ordered
}

async fn next_radio(radio: &mut Option<mpsc::Receiver<ble::Radio>>) -> Option<ble::Radio> {
    match radio {
        Some(radio) => radio.recv().await,
        None => std::future::pending().await,
    }
}
