//! Tesla cars and Powerwall energy sites, through Tesla's Fleet API, with what the API costs in
//! view.
//!
//! One loop owns the protocol's context. Every call to Tesla runs in a task of its own and sends
//! what came of it back to the loop, so the loop is always free: to save new tokens the moment a
//! refresh asks (the refresh waits for that), to take the next command.

mod account;
mod api;
mod auth;
mod commands;
mod energy;
mod entity;
#[cfg(test)]
mod fake;
mod keys;
mod network;
mod reading;
mod sending;
pub mod settings;
mod setup;
mod signed;
#[cfg(test)]
mod tests;
mod usage;
mod vehicle;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_cloud::Backoff;
use irori_protocol::{ActionAnswer, IncomingCall};
use irori_protocol::{
    Health, Incoming, IncomingAction, Protocol, ProtocolContext, ProtocolError, ServiceError,
};
use irori_types::{DeviceDescription, Name, Service, State, UniqueId, Waiting};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::api::{Api, ApiError, Clock, Hosts, KeyStatus, Meter, Products};
use crate::auth::{Keep, Session};
use crate::commands::{CarCommand, SiteCommand};
use crate::keys::Key;
use crate::reading::{CarSlot, Part, SiteSlot};
use crate::settings::Settings;
use crate::setup::Registered;
use crate::usage::price::{self, Prices};
use crate::usage::{Usage, Why};

/// The Tesla protocol.
#[derive(Debug)]
pub struct Tesla;

impl Protocol for Tesla {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        drive(settings, ctx, Timing::real()).await
    }
}

/// Where Tesla is and how long things take. Tests point it at a fake and fix the time.
#[derive(Debug, Clone)]
pub(crate) struct Timing {
    pub hosts: Hosts,
    pub now: Clock,
    /// How often the cars and sites are listed again, for ones added or sold.
    pub relist: Duration,
    /// How often the meter is saved while it changes.
    pub save: Duration,
    /// How often a car that's awake but doing nothing is read: rarely, so it can fall asleep.
    pub idle: Duration,
    /// How long after Wake the car is read to see it awake, and between tries.
    pub woken: Duration,
    /// How long a command may take, and how often it's tried while the car wakes.
    pub patience: sending::Patience,
    /// How long after registering with Tesla fails it's tried again, the first time; each
    /// failure in a row doubles it, up to `REGISTER_RETRY_MOST`.
    pub register_retry: Duration,
    /// How often it's checked whether the domain opens this Irori, while that matters.
    pub reach: Duration,
}

/// The longest wait (seconds) between tries once Tesla suspended the account over billing.
const BILLING_WAIT_MOST: u64 = 24 * 3600;

/// The longest wait between tries at registering with Tesla.
const REGISTER_RETRY_MOST: Duration = Duration::from_secs(3600);

impl Timing {
    fn real() -> Self {
        Self {
            hosts: Hosts::tesla(),
            now: unix_now,
            relist: Duration::from_secs(24 * 3600),
            save: Duration::from_secs(60),
            idle: usage::pace::LONGEST_GAP,
            woken: Duration::from_secs(25),
            patience: sending::Patience::real(),
            register_retry: Duration::from_secs(60),
            reach: Duration::from_secs(30),
        }
    }
}

/// Store keys, beside the meter's own (`usage::keys`).
mod stored {
    /// The key, app and domain that were registered with Tesla last: no need to register them again.
    /// Another app or domain is another registration, with the same key too.
    pub const REGISTERED: &str = "registered";
    /// The `state` of the sign-in link the person was last given, so a restart between
    /// opening it and pasting the address doesn't turn the paste away.
    pub const SIGN_IN_STATE: &str = "sign_in_state";
    pub const PRODUCTS: &str = "products";
    /// The cars whose key step the person put off. Apart from the listing, which replaces what is
    /// known of each car.
    pub const PUT_OFF: &str = "key_put_off";
    /// Whether the person let Irori publish the public key at its own address.
    pub const PUBLISHED: &str = "key_published";
}

/// What a task sends back to the loop.
enum Done {
    Registered(Result<Registered, ApiError>, Option<IncomingAction>),
    /// Whether the domain opens this Irori, and what was looked for there.
    Reached(bool, String),
    SignedIn(Result<api::Region, ApiError>, IncomingAction),
    Listed(Result<(Products, Option<KeyStatus>), ApiError>),
    /// Which cars have Irori's key, when the person says that they approved it.
    CarKeys(Result<KeyStatus, ApiError>, IncomingAction),
    /// Which cars are awake.
    States(Result<Vec<api::Car>, ApiError>),
    /// A car's data, or (`cached`) what Tesla last heard from it.
    CarRead {
        vin: String,
        cached: bool,
        result: Result<Option<serde_json::Value>, ApiError>,
    },
    SiteRead {
        id: String,
        part: Part,
        result: Result<serde_json::Value, ApiError>,
    },
    /// Tesla's answer to Wake, and the press it answers.
    Woken {
        vin: String,
        result: Result<String, ApiError>,
        call: IncomingCall,
    },
    /// What came of a command to a car or a site.
    Commanded {
        device: String,
        command: sending::Command,
        result: Result<Option<serde_json::Value>, sending::Failure>,
        call: IncomingCall,
    },
}

/// The cars and sites as the last listing found them, kept for the next start.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Known {
    cars: Vec<api::Car>,
    sites: Vec<api::Site>,
    /// Cars without Irori's key on them.
    #[serde(default)]
    unpaired: BTreeSet<String>,
    /// Cars that take only unsigned commands, which Irori doesn't send.
    #[serde(default)]
    unsigned: BTreeSet<String>,
}

/// Where registering the app with Tesla stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Registration {
    Checking,
    Done(Registered),
    /// Tesla couldn't be asked; it's asked again after a wait (`World::next_register`), sooner
    /// when a listing succeeds or Tesla says the app isn't registered.
    Later,
}

struct World {
    ctx: ProtocolContext,
    settings: Settings,
    timing: Timing,
    api: Api,
    meter: Meter,
    /// The private key, or why the one in the settings can't be used.
    key: Result<Key, String>,
    registration: Registration,
    signed_in: bool,
    /// Signed in once, and Tesla signed Irori out since.
    signed_out: bool,
    sign_in_state: Option<String>,
    /// Whether the last check of the key was one the person asked for.
    checked_by_person: bool,
    /// What went wrong for the whole account last, until a call works again.
    trouble: Option<ApiError>,
    known: Known,
    /// The cars whose key step the person put off.
    put_off: BTreeSet<String>,
    http: irori_cloud::reqwest::Client,
    /// What Irori serves at the key's address: the public key once the person published it, and
    /// before that a random text, only to see whether the domain opens this Irori.
    served: String,
    /// Whether the domain opens this Irori; `None` until that was checked.
    reached: Option<bool>,
    next_reach: Option<Instant>,
    listing: bool,
    /// Whether the cars and sites were listed since the person signed in, or since the start.
    listed: bool,
    next_list: Option<Instant>,
    list_backoff: Backoff,
    /// When registering, which failed, is tried again.
    next_register: Option<Instant>,
    /// How many tries at registering have failed in a row.
    register_fails: u32,
    cars: BTreeMap<String, CarSlot>,
    sites: BTreeMap<String, SiteSlot>,
    /// Each car's sessions, for commands.
    links: BTreeMap<String, Arc<sending::Link>>,
    checking_states: bool,
    next_states: Option<Instant>,
    /// For reads that failed for the whole account.
    read_backoff: Backoff,
    /// How the cars spend their time, for pacing.
    activity: usage::pace::Activity,
    account: AccountShown,
    done: mpsc::Sender<Done>,
    reported: Reported,
}

/// The account device as last described and reported.
#[derive(Default)]
struct AccountShown {
    device: Option<DeviceDescription>,
    described: BTreeMap<&'static str, entity::Entity>,
    states: BTreeMap<&'static str, State>,
}

#[derive(Default)]
struct Reported {
    waiting: Option<Vec<Waiting>>,
    actions: Option<Vec<String>>,
    health: Option<Health>,
    map: Option<irori_types::Network>,
}

pub(crate) async fn drive(
    settings: Settings,
    ctx: ProtocolContext,
    timing: Timing,
) -> Result<(), ProtocolError> {
    let now = (timing.now)();
    let key = load_key(&settings, &ctx).await;
    let usage = load_usage(&ctx, &settings, now).await;
    let meter: Meter = Arc::new(Mutex::new(usage));
    let tokens: Option<auth::Kept> = load(&ctx, auth::STORED).await;
    let (keep, mut to_keep) = mpsc::unbounded_channel::<Keep>();
    let http = irori_cloud::client(concat!("irori-tesla/", env!("CARGO_PKG_VERSION")))
        .map_err(|error| ProtocolError::new(format!("no HTTPS client: {error}")))?;
    let session = Session::new(
        http.clone(),
        timing.hosts.clone(),
        &settings,
        tokens,
        keep,
        timing.now,
    );
    let signed_in = session.signed_in().await;
    let api = Api::new(
        http.clone(),
        timing.hosts.clone(),
        session,
        Arc::clone(&meter),
        timing.now,
    );
    let registered: Option<serde_json::Value> = load(&ctx, stored::REGISTERED).await;
    let sign_in_state: Option<String> = load(&ctx, stored::SIGN_IN_STATE).await;
    let known: Known = load(&ctx, stored::PRODUCTS).await.unwrap_or_default();
    let put_off: BTreeSet<String> = load(&ctx, stored::PUT_OFF).await.unwrap_or_default();
    let published: bool = load(&ctx, stored::PUBLISHED).await.unwrap_or_default();
    let served = match &key {
        Ok(key) if published => key.public_pem(),
        _ => auth::new_state(),
    };
    // Before the first registration, which makes Tesla read it.
    if let Err(error) = ctx.publish_file(&served).await {
        tracing::warn!("could not publish at the key's address: {error}");
    }
    let registration = match (&key, registered) {
        (Ok(key), Some(kept)) if kept == registration_of(key, &settings) => {
            Registration::Done(Registered::Yes)
        }
        _ => Registration::Later,
    };
    let (done, mut finished) = mpsc::channel(64);
    let mut world = World {
        ctx,
        settings,
        api,
        meter,
        registration,
        key,
        signed_in,
        signed_out: false,
        sign_in_state,
        checked_by_person: false,
        trouble: None,
        known,
        put_off,
        http,
        served,
        reached: None,
        next_reach: Some(Instant::now()),
        listing: false,
        listed: false,
        next_list: signed_in.then(Instant::now),
        list_backoff: Backoff::new(),
        next_register: None,
        register_fails: 0,
        cars: BTreeMap::new(),
        sites: BTreeMap::new(),
        links: BTreeMap::new(),
        checking_states: false,
        next_states: None,
        read_backoff: Backoff::new(),
        activity: usage::pace::Activity::default(),
        account: AccountShown::default(),
        done,
        reported: Reported::default(),
        timing,
    };
    world.show_account().await;
    world.restore().await;
    world.register(None);
    world.report().await;

    let mut save = tokio::time::interval(world.timing.save);
    save.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let due = world.next_due();
        tokio::select! {
            incoming = world.ctx.next() => {
                let Some(incoming) = incoming else { break };
                world.incoming(incoming).await;
            }
            Some(keep) = to_keep.recv() => world.keep_tokens(keep).await,
            Some(done) = finished.recv() => world.finished(done).await,
            _ = tokio::time::sleep_until(due.unwrap_or_else(far_future)), if due.is_some() => {
                world.tick();
            }
            _ = save.tick() => world.save().await,
        }
        world.report().await;
    }
    world.save().await;
    Ok(())
}

impl World {
    fn now(&self) -> u64 {
        (self.timing.now)()
    }

    async fn incoming(&mut self, incoming: Incoming) {
        match incoming {
            Incoming::Action(action) => self.action(action).await,
            Incoming::Call(call) => self.call(call).await,
            Incoming::Unpair(unpair) => {
                unpair.reply(Err("remove the car or site in the Tesla app".into()));
            }
            Incoming::Picture(picture) => {
                picture.reply(Err("the Tesla extension has no cameras".into()))
            }
            Incoming::Live(live) => live
                .feed
                .end(Some("the Tesla extension has no cameras".into())),
            Incoming::Talk(talk) => talk
                .line
                .end(Some("the Tesla extension has no cameras".into())),
            Incoming::Ask(ask) => ask.reply(Err(
                "the Tesla extension does not answer other extensions".into(),
            )),
            Incoming::History(history) => {
                history.reply(Err("the Tesla extension has no history to give".into()));
            }
            // Never sent: its manifest does not ask for `webhook`.
            Incoming::Webhook(hook) => {
                hook.reply(Err("the Tesla extension does not accept messages".into()))
            }
            Incoming::Removing(removing) => removing.reply(Ok(())),
        }
    }

    /// A service call: a control on the account device, Refresh or Wake, or a command to a car
    /// or a site.
    async fn call(&mut self, call: IncomingCall) {
        let id = call.call.unique_id.as_str().to_owned();
        let Some((device, key)) = id.split_once(':') else {
            call.reply(Err(ServiceError::failed("there is no such entity")));
            return;
        };
        let is_car = self.cars.contains_key(device);
        let is_site = self.sites.contains_key(device);
        match (key, &call.call.service) {
            ("polling", Service::SelectSelectOption(choice))
                if device == account::ACCOUNT_DEVICE =>
            {
                let result = account::mode(&choice.option);
                let result = self.set_prefs(result.map(|mode| (Some(mode), None))).await;
                call.reply(result.map_err(ServiceError::failed));
            }
            ("allowance", Service::NumberSetValue(set)) if device == account::ACCOUNT_DEVICE => {
                let result = account::amount(set.value);
                let result = self
                    .set_prefs(result.map(|allowance| (None, Some(allowance))))
                    .await;
                call.reply(result.map_err(ServiceError::failed));
            }
            ("dashboard", Service::NumberSetValue(set)) if device == account::ACCOUNT_DEVICE => {
                let result = self.calibrate(account::amount(set.value)).await;
                call.reply(result.map_err(ServiceError::failed));
            }
            ("refresh", Service::ButtonPress) if is_car => self.refresh_car(device, call),
            ("refresh", Service::ButtonPress) if is_site => self.refresh_site(device, call),
            ("wake", Service::ButtonPress) if is_car => self.wake_car(device, call),
            (key, service) if is_car => match CarCommand::from_call(key, service) {
                Some(Ok(command)) => self.command_car(device, command, call),
                Some(Err(why)) => call.reply(Err(ServiceError::failed(why))),
                None => call.reply(Err(ServiceError::failed("the car cannot do that"))),
            },
            (key, service) if is_site => match SiteCommand::from_call(key, service) {
                Some(Ok(command)) => self.command_site(device, command, call),
                Some(Err(why)) => call.reply(Err(ServiceError::failed(why))),
                None => call.reply(Err(ServiceError::failed("the energy site cannot do that"))),
            },
            _ => call.reply(Err(ServiceError::failed("there is no such entity"))),
        }
    }

    /// Changes the polling mode or the allowance, keeps it, and plans reading again. The
    /// account's entities and its warning both see the change at once.
    async fn set_prefs(
        &mut self,
        change: Result<(Option<usage::Mode>, Option<price::Micros>), String>,
    ) -> Result<(), String> {
        let (mode, allowance) = change?;
        {
            let mut usage = self
                .meter
                .lock()
                .map_err(|_| "the cost data is not available".to_owned())?;
            if let Some(mode) = mode {
                usage.prefs.mode = mode;
            }
            if let Some(allowance) = allowance {
                usage.prefs.allowance = allowance;
            }
            usage.dirty = true;
        }
        self.save().await;
        self.replan();
        self.show_account().await;
        Ok(())
    }

    /// The person read the account's spend off Tesla's dashboard: other apps' share and rate
    /// change, so reading is planned again.
    async fn calibrate(&mut self, spent: Result<price::Micros, String>) -> Result<(), String> {
        let spent = spent?;
        let now = self.now();
        self.meter
            .lock()
            .map_err(|_| "the cost data is not available".to_owned())?
            .calibrate(now, spent)?;
        self.save().await;
        self.replan();
        self.show_account().await;
        Ok(())
    }

    /// Describes the account device and reports whichever of its states changed.
    async fn show_account(&mut self) {
        let now = self.now();
        let (currency, states) = {
            let Ok(mut usage) = self.meter.lock() else {
                return;
            };
            usage.roll(now);
            let outlook = usage.outlook(now);
            let states: Vec<(&'static str, State)> = account::entities(&usage.currency)
                .iter()
                .filter_map(|entity| {
                    Some((entity.key, account::state(entity.key, &usage, &outlook)?))
                })
                .collect();
            (usage.currency.clone(), states)
        };
        let device = DeviceDescription::new(
            UniqueId::try_from(account::ACCOUNT_DEVICE).expect("a valid id"),
            Name::try_from("Tesla account").expect("a valid name"),
        )
        .with_manufacturer(Some("Tesla".into()))
        .with_model(Some("Fleet API".into()));
        if !reading::describe(
            &self.ctx,
            device,
            &mut self.account.device,
            &mut self.account.described,
            account::entities(&currency),
        )
        .await
        {
            return;
        }
        for (key, state) in states {
            if self.account.states.get(key) == Some(&state) {
                continue;
            }
            reading::report(
                &self.ctx,
                account::ACCOUNT_DEVICE,
                key,
                state.clone(),
                false,
            );
            self.account.states.insert(key, state);
        }
    }

    async fn action(&mut self, action: IncomingAction) {
        match action.action_id.clone().as_str() {
            "sign_in" => self.finish_sign_in(action).await,
            "check_key" => {
                if self.key.is_err() || self.registration == Registration::Checking {
                    action.reply(Err("Irori already checks the key".into()));
                } else {
                    self.register(Some(action));
                }
            }
            "publish_key" => self.publish_key(action).await,
            "check_car" => {
                let api = self.api.clone();
                let done = self.done.clone();
                let vins: Vec<String> = self.known.unpaired.iter().cloned().collect();
                tokio::spawn(async move {
                    let result = api.fleet_status(&vins, Why::Setup).await;
                    let _ = done.send(Done::CarKeys(result, action)).await;
                });
            }
            "car_later" => {
                // Every car without the key now. One that comes later is asked about again.
                self.put_off = self.known.unpaired.clone();
                self.keep_put_off().await;
                action.reply(Ok(()));
            }
            "sign_out" => self.sign_out(action).await,
            other => action.reply(Err(format!("there is no action with the name {other}"))),
        }
    }

    /// Publishes the public key at Irori's own address, then has Tesla read it.
    async fn publish_key(&mut self, action: IncomingAction) {
        let Ok(key) = &self.key else {
            action.reply(Err(
                "Irori cannot use the private key in the settings".into()
            ));
            return;
        };
        if self.registration == Registration::Checking {
            action.reply(Err("Irori already checks the key".into()));
            return;
        }
        if self.reached != Some(true) {
            action.reply(Err(setup::not_reached(&self.settings.domain)));
            return;
        }
        let pem = key.public_pem();
        if self.serve_key(pem).await.is_err() {
            action.reply(Err("Irori could not save the key. Try again".into()));
            return;
        }
        self.register(Some(action));
    }

    /// Serves the public key at its address, from now on and after a restart.
    async fn serve_key(&mut self, pem: String) -> Result<(), irori_protocol::Rejected> {
        self.ctx.publish_file(&pem).await?;
        self.ctx.store(stored::PUBLISHED, true.into()).await?;
        self.served = pem;
        Ok(())
    }

    /// Looks at the key's address for what this Irori serves there: found, the domain opens this
    /// Irori. Only until Tesla has the key.
    fn check_reach(&mut self) {
        if self.registration == Registration::Done(Registered::Yes) {
            return;
        }
        let http = self.http.clone();
        let address = match &self.timing.hosts.website {
            Some(website) => format!("{website}{}", keys::WELL_KNOWN),
            None => setup::key_address(&self.settings.domain),
        };
        let served = self.served.clone();
        let done = self.done.clone();
        tokio::spawn(async move {
            let reached = setup::shows(&http, &address, served.trim()).await;
            let _ = done.send(Done::Reached(reached, served)).await;
        });
    }

    /// Registers the app with Tesla, unless that's done or under way.
    fn register(&mut self, asked: Option<IncomingAction>) {
        let Ok(key) = self.key.clone() else {
            if let Some(action) = asked {
                action.reply(Err(
                    "Irori cannot use the private key in the settings".into()
                ));
            }
            return;
        };
        if asked.is_none() && self.registration != Registration::Later {
            return;
        }
        self.registration = Registration::Checking;
        self.checked_by_person = asked.is_some();
        self.next_register = None;
        let api = self.api.clone();
        let domain = self.settings.domain.clone();
        let done = self.done.clone();
        tokio::spawn(async move {
            let result = setup::register(api, domain, key).await;
            let _ = done.send(Done::Registered(result, asked)).await;
        });
    }

    /// Forgets the sign-in. The app, its key and the registration stay, so signing in again is
    /// all it takes to come back.
    async fn sign_out(&mut self, action: IncomingAction) {
        // First, so that a refresh under way cannot save its tokens after this.
        self.api.session().forget().await;
        if self
            .ctx
            .store(auth::STORED, serde_json::Value::Null)
            .await
            .is_err()
        {
            action.reply(Err(
                "Irori could not remove the saved sign-in. Try again".into()
            ));
            return;
        }
        self.signed_in = false;
        self.signed_out = false;
        self.trouble = None;
        self.next_list = None;
        action.reply(Ok(()));
    }

    async fn finish_sign_in(&mut self, action: IncomingAction) {
        let Some(state) = self.sign_in_state.clone() else {
            action.reply(Err(
                "open the sign-in page first, then paste the address of the page that Tesla opens"
                    .into(),
            ));
            return;
        };
        let code = match action
            .field("address")
            .ok_or_else(|| "paste the address of the page that Tesla opened".to_owned())
            .and_then(|address| auth::parse_landed(address, &state))
        {
            Ok(code) => code,
            Err(why) => {
                action.reply(Err(why));
                return;
            }
        };
        let api = self.api.clone();
        let done = self.done.clone();
        tokio::spawn(async move {
            let meter = Arc::clone(api.meter());
            let result = api.session().exchange(&code, &meter).await;
            let _ = done.send(Done::SignedIn(result, action)).await;
        });
    }

    /// Saves new tokens, then lets the refresh that got them go on.
    async fn keep_tokens(&mut self, keep: Keep) {
        let value = serde_json::to_value(&keep.tokens).unwrap_or_default();
        let saved = self.ctx.store(auth::STORED, value).await.is_ok();
        let _ = keep.done.send(saved);
    }

    async fn finished(&mut self, done: Done) {
        match done {
            Done::Registered(result, asked) => {
                let answer = match &result {
                    Ok(Registered::Yes) => Ok(ActionAnswer::said("Tesla has Irori's key.")),
                    Ok(Registered::KeyDiffers) => {
                        Err("Tesla has a different key for the domain".to_owned())
                    }
                    Ok(Registered::BadSecret(words)) => Err(words.clone()),
                    Ok(Registered::Refused(words)) => {
                        Err(format!("Tesla did not accept the key: {words}"))
                    }
                    Err(error) => Err(error.describe()),
                };
                match result {
                    Ok(registered) => {
                        if registered == Registered::Yes
                            && let Ok(key) = &self.key
                        {
                            let kept = registration_of(key, &self.settings);
                            let pem = key.public_pem();
                            let _ = self.ctx.store(stored::REGISTERED, kept).await;
                            // Tesla has it already, so it is public. A car's approval reads it at
                            // the domain, also after the extension was installed again.
                            if self.served != pem
                                && let Err(error) = self.serve_key(pem).await
                            {
                                tracing::warn!("could not publish the public key: {error}");
                            }
                        }
                        self.registration = Registration::Done(registered);
                        self.register_fails = 0;
                    }
                    Err(error) => {
                        self.registration = Registration::Later;
                        self.next_register = Some(Instant::now() + self.register_wait(&error));
                        self.trouble_from(error);
                    }
                }
                if let Some(action) = asked {
                    action.answer(answer);
                }
            }
            Done::Reached(reached, looked_for) => {
                // What is served changed meanwhile: the answer is about the text before.
                if looked_for == self.served {
                    self.reached = Some(reached);
                }
                self.next_reach = Some(Instant::now() + self.timing.reach);
            }
            Done::SignedIn(result, action) => match result {
                Ok(_) => {
                    self.signed_in = true;
                    self.signed_out = false;
                    self.listed = false;
                    self.trouble = None;
                    self.sign_in_state = None;
                    let _ = self
                        .ctx
                        .store(stored::SIGN_IN_STATE, serde_json::Value::Null)
                        .await;
                    self.next_list = Some(Instant::now());
                    action.answer(Ok(ActionAnswer::said("Signed in to Tesla.")));
                }
                // A code works once, so the same address cannot be pasted again.
                Err(ApiError::SignedOut(why)) => action.reply(Err(format!(
                    "Tesla did not accept the sign-in ({why}). Open the sign-in page again and \
                     paste the new address"
                ))),
                Err(error) => action.reply(Err(error.describe())),
            },
            Done::CarKeys(result, action) => {
                match result {
                    Ok(keys) => {
                        for vin in &keys.paired {
                            self.known.unpaired.remove(vin);
                        }
                        self.keep_known().await;
                        self.forget_paired().await;
                        self.account_worked();
                        action.reply(if keys.paired.is_empty() {
                        Err("The car does not have the key yet. Approve it in the Tesla app, then \
                             try again"
                            .into())
                    } else {
                        Ok(())
                    });
                    }
                    Err(error) => {
                        let said = error.describe();
                        self.trouble_from(error);
                        action.reply(Err(said));
                    }
                }
            }
            Done::Listed(result) => {
                self.listing = false;
                match result {
                    Ok((products, keys)) => {
                        self.list_backoff.succeeded();
                        self.listed = true;
                        self.account_worked();
                        self.known.cars = products.cars;
                        self.known.sites = products.sites;
                        if let Some(keys) = keys {
                            self.known.unpaired = keys.unpaired.into_iter().collect();
                            self.known.unsigned = keys.unsigned.into_iter().collect();
                        }
                        self.keep_known().await;
                        self.forget_paired().await;
                        self.adopt().await;
                        self.next_list = Some(Instant::now() + self.timing.relist);
                        if self.registration == Registration::Later {
                            self.register(None);
                        }
                    }
                    Err(error) => {
                        let wait = match &error {
                            ApiError::RateLimited(Some(wait)) => *wait,
                            ApiError::Billing(_) => self.billing_wait(),
                            _ => self.list_backoff.failed(),
                        };
                        let signed_out = matches!(error, ApiError::SignedOut(_));
                        // Tesla's word for an app it hasn't registered: try that now, not later.
                        if matches!(error, ApiError::Precondition(_))
                            && self.registration == Registration::Later
                        {
                            self.next_register = Some(Instant::now());
                        }
                        self.trouble_from(error);
                        if !signed_out {
                            self.next_list = Some(Instant::now() + wait);
                        }
                    }
                }
            }
            Done::States(result) => self.states_checked(result).await,
            Done::CarRead {
                vin,
                cached,
                result,
            } => self.car_read(vin, cached, result).await,
            Done::SiteRead { id, part, result } => self.site_read(id, part, result).await,
            Done::Woken { vin, result, call } => self.woken(vin, result, call).await,
            Done::Commanded {
                device,
                command,
                result,
                call,
            } => self.commanded(device, command, result, call).await,
        }
    }

    /// Keeps the cars and sites as last listed, and which have Irori's key, for the next start.
    async fn keep_known(&mut self) {
        if let Ok(value) = serde_json::to_value(&self.known) {
            let _ = self.ctx.store(stored::PRODUCTS, value).await;
        }
    }

    async fn keep_put_off(&mut self) {
        if let Ok(value) = serde_json::to_value(&self.put_off) {
            let _ = self.ctx.store(stored::PUT_OFF, value).await;
        }
    }

    /// Asks about a car again when it loses a key it had since its step was put off.
    async fn forget_paired(&mut self) {
        let before = self.put_off.len();
        self.put_off.retain(|vin| self.known.unpaired.contains(vin));
        if self.put_off.len() != before {
            self.keep_put_off().await;
        }
    }

    /// How long to wait before registering again after `error`: what Tesla asked for when it
    /// said to slow down, otherwise a wait that doubles with each failure in a row.
    fn register_wait(&mut self, error: &ApiError) -> Duration {
        self.register_fails = self.register_fails.saturating_add(1);
        if let ApiError::RateLimited(Some(wait)) = error {
            return *wait;
        }
        if let ApiError::Billing(_) = error {
            return self.billing_wait();
        }
        let doublings = self.register_fails.saturating_sub(1).min(16);
        self.timing
            .register_retry
            .saturating_mul(1 << doublings)
            .min(REGISTER_RETRY_MOST)
    }

    /// How long to leave Tesla alone once it suspended the account: every call it turns away is
    /// billed. Until the month turns, or a day, for a limit that was raised meanwhile.
    fn billing_wait(&self) -> Duration {
        let now = self.now();
        let (_, next_month) = usage::month_bounds(now);
        Duration::from_secs(next_month.saturating_sub(now).clamp(60, BILLING_WAIT_MOST))
    }

    /// Notes an account-wide failure.
    fn trouble_from(&mut self, error: ApiError) {
        if matches!(error, ApiError::SignedOut(_)) {
            // A call that was under way when the person signed out is no trouble.
            if !self.signed_in {
                return;
            }
            self.signed_out = self.signed_in;
            self.signed_in = false;
        }
        self.trouble = Some(error);
    }

    /// Lists the cars and sites, and which cars have Irori's key.
    fn list(&mut self) {
        if self.listing || !self.signed_in {
            return;
        }
        self.listing = true;
        let api = self.api.clone();
        let done = self.done.clone();
        tokio::spawn(async move {
            let result = async {
                let products = api.products(Why::Start).await?;
                let vins: Vec<String> = products.cars.iter().map(|car| car.vin.clone()).collect();
                let keys = if vins.is_empty() {
                    None
                } else {
                    // A key check that fails doesn't hide the cars.
                    api.fleet_status(&vins, Why::Start).await.ok()
                };
                Ok((products, keys))
            }
            .await;
            let _ = done.send(Done::Listed(result)).await;
        });
    }

    /// The setup step to do now, and only that one: each starts when the one before it is done.
    /// The last one is there for each car without Irori's key.
    async fn waiting(&mut self) -> Vec<Waiting> {
        if self.key.is_err()
            && let Health::Degraded(why) = self.health()
        {
            return vec![setup::unusable_key_step(why)];
        }
        match &self.registration {
            Registration::Done(Registered::BadSecret(words)) => {
                return vec![setup::secret_step(words)];
            }
            Registration::Done(why @ (Registered::KeyDiffers | Registered::Refused(_))) => {
                if let Ok(key) = &self.key {
                    let domain = &self.settings.domain;
                    let asked = self.checked_by_person;
                    return setup::key_steps(domain, key, why, asked, self.reached);
                }
            }
            // Someone signed in has done this before: Irori checks again by itself.
            Registration::Later | Registration::Checking if !self.signed_in => {
                let trouble = self.trouble.as_ref().map(ApiError::describe);
                return vec![setup::checking_step(trouble)];
            }
            _ => {}
        }
        if !self.signed_in {
            let state = match &self.sign_in_state {
                Some(state) => state.clone(),
                None => {
                    let state = auth::new_state();
                    let _ = self
                        .ctx
                        .store(
                            stored::SIGN_IN_STATE,
                            serde_json::Value::from(state.clone()),
                        )
                        .await;
                    self.sign_in_state = Some(state.clone());
                    state
                }
            };
            let url = self.api.session().authorize_url(&state);
            return vec![setup::sign_in_step(url, self.signed_out)];
        }
        if !self.listed && self.known.cars.is_empty() && self.known.sites.is_empty() {
            let trouble = match self.health() {
                Health::Degraded(why) => Some(why),
                _ => None,
            };
            return vec![setup::looking_step(trouble)];
        }
        let mut steps = Vec::new();
        for car in &self.known.cars {
            if self.known.unpaired.contains(&car.vin)
                && let Some(step) = setup::virtual_key_step(
                    &self.settings.domain,
                    &car.vin,
                    &car.name,
                    self.put_off.contains(&car.vin),
                )
            {
                steps.push(step);
            }
        }
        steps
    }

    fn health(&self) -> Health {
        if let Err(why) = &self.key {
            if self.settings.private_key.is_none() {
                return Health::Degraded(format!(
                    "{}. Restart Irori. Irori does not make a new key, because the website and the \
                     cars use the old key.",
                    capitalise(why)
                ));
            }
            return Health::Degraded(format!(
                "Irori cannot use the private key in the settings: {why}. Correct the key, then save."
            ));
        }
        match &self.trouble {
            Some(ApiError::Billing(_)) => Health::Degraded(format!(
                "The account is at its billing limit, and Tesla stopped the API. Increase the limit \
                 on developer.tesla.com (Billing and usage), then press Refresh on a car or site. \
                 If you do not increase it, readings start again on {}.",
                usage::next_month_label(self.now())
            )),
            Some(ApiError::SignedOut(_)) if self.signed_out => {
                Health::Degraded("Tesla signed Irori out. Sign in again.".into())
            }
            // Before the person signs in, it is the app itself that lacks the permission.
            Some(ApiError::Forbidden(why)) if !self.signed_in => Health::Degraded(format!(
                "The Tesla app does not have a necessary permission ({why}). Give the app all \
                 vehicle and energy permissions on developer.tesla.com."
            )),
            Some(ApiError::Forbidden(why)) => Health::Degraded(format!(
                "Irori does not have a necessary permission ({why}). Sign in again and allow all \
                 access."
            )),
            Some(
                error @ (ApiError::Server(_) | ApiError::Unreachable(_) | ApiError::RateLimited(_)),
            ) => Health::Degraded(format!(
                "{}. Irori will try again.",
                capitalise(&error.describe())
            )),
            _ => {
                let mut notes = Vec::new();
                let (_, plan) = self.plan();
                if let Ok(usage) = self.meter.lock() {
                    let outlook = usage.outlook(self.now());
                    notes.extend(account::warning(&outlook, &plan, &usage.currency));
                }
                let refused = self.refused();
                if !refused.is_empty() {
                    notes.push(format!(
                        "Tesla does not let Irori read {}.",
                        refused.join("; ")
                    ));
                }
                if notes.is_empty() {
                    Health::Running
                } else {
                    Health::Degraded(notes.join(" "))
                }
            }
        }
    }

    fn available_actions(&self) -> Vec<String> {
        let mut actions = Vec::new();
        if !self.signed_in {
            actions.push("sign_in".to_owned());
        }
        if self.key.is_ok() && self.registration != Registration::Done(Registered::Yes) {
            actions.push("check_key".to_owned());
            if self.reached == Some(true) {
                actions.push("publish_key".to_owned());
            }
        }
        if self.signed_in {
            if !self.known.unpaired.is_empty() {
                actions.push("check_car".to_owned());
            }
            if !self.known.unpaired.is_subset(&self.put_off) {
                actions.push("car_later".to_owned());
            }
            actions.push("sign_out".to_owned());
        }
        actions
    }

    /// Tells the core what changed: setup steps, actions, health, the month's figures.
    async fn report(&mut self) {
        self.show_account().await;
        let waiting = self.waiting().await;
        if self.reported.waiting.as_ref() != Some(&waiting) {
            self.ctx.set_waiting(waiting.clone()).await;
            self.reported.waiting = Some(waiting);
        }
        let actions = self.available_actions();
        if self.reported.actions.as_ref() != Some(&actions) {
            self.ctx.set_available_actions(actions.clone()).await;
            self.reported.actions = Some(actions);
        }
        let health = self.health();
        if self.reported.health.as_ref() != Some(&health) {
            self.ctx.set_health(health.clone()).await;
            self.reported.health = Some(health);
        }
        let map = self.map();
        if self.reported.map.as_ref() != Some(&map) {
            self.ctx.set_networks(vec![map.clone()]).await;
            self.reported.map = Some(map);
        }
    }

    /// The map: the cars and sites, through Tesla's cloud.
    fn map(&self) -> irori_types::Network {
        let cars: Vec<(String, String, String)> = self
            .cars
            .iter()
            .map(|(vin, slot)| {
                let state = slot.reading.state.as_deref().unwrap_or("offline");
                let detail = match slot.reading.model() {
                    Some(model) => format!("{model}, {state}"),
                    None => state.to_owned(),
                };
                (vin.clone(), slot.car.name.clone(), detail)
            })
            .collect();
        let sites: Vec<(String, String, String)> = self
            .sites
            .iter()
            .map(|(id, slot)| {
                let model = if slot.site.battery {
                    "Powerwall"
                } else {
                    "Solar"
                };
                (id.clone(), slot.site.name.clone(), model.to_owned())
            })
            .collect();
        let drawn = cars
            .iter()
            .chain(&sites)
            .map(|(id, name, detail)| network::Drawn {
                id,
                name,
                detail: Some(detail),
            });
        network::draw(drawn, self.signed_in)
    }

    /// Stores the meter, if it changed.
    async fn save(&mut self) {
        let values = {
            let Ok(mut usage) = self.meter.lock() else {
                return;
            };
            if !usage.dirty {
                return;
            }
            usage.dirty = false;
            usage.to_store()
        };
        for (key, value) in values {
            if self.ctx.store(&key, value).await.is_err()
                && let Ok(mut usage) = self.meter.lock()
            {
                usage.dirty = true;
            }
        }
    }
}

/// What was registered with Tesla, as kept: the key, for this app and this domain.
fn registration_of(key: &Key, settings: &Settings) -> serde_json::Value {
    serde_json::json!({
        "key": key.public_hex(),
        "client_id": settings.client_id,
        "domain": settings.domain,
    })
}

/// The private key: the one pasted in the settings, else the one Irori made earlier, else a
/// new one, kept.
async fn load_key(settings: &Settings, ctx: &ProtocolContext) -> Result<Key, String> {
    if let Some(pasted) = &settings.private_key {
        return Key::from_pasted(pasted.expose());
    }
    // A key that cannot be read is not a missing one: a new key would replace the one on the
    // website and in every car.
    let kept = ctx
        .load(keys::STORED)
        .await
        .map_err(|_| "Irori could not read its key".to_owned())?;
    if let Some(kept) = kept {
        return Key::from_stored(kept.as_str().unwrap_or_default());
    }
    let key = Key::generate()?;
    let value = serde_json::Value::from(key.to_stored()?);
    ctx.store(keys::STORED, value)
        .await
        .map_err(|_| "Irori could not save its key".to_owned())?;
    Ok(key)
}

async fn load_usage(ctx: &ProtocolContext, settings: &Settings, now: u64) -> Usage {
    let prices = Prices::from_settings(settings);
    let credit = (settings.monthly_credit * price::MICROS as f64).round() as price::Micros;
    let fresh = Usage::new(prices, settings.currency.clone(), credit, now);
    let this = usage::month_of(now);
    let stored = usage::Stored {
        month: load(ctx, &usage::keys::month(&this)).await,
        points: load(ctx, usage::keys::POINTS).await,
        prefs: load(ctx, usage::keys::PREFS).await,
    };
    fresh.restore(now, stored)
}

async fn load<T: serde::de::DeserializeOwned>(ctx: &ProtocolContext, key: &str) -> Option<T> {
    let value = ctx.load(key).await.ok()??;
    serde_json::from_value(value).ok()
}

fn capitalise(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(365 * 86_400)
}
