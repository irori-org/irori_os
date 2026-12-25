//! Calendars read from iCalendar (ICS) links: the secret address of a Google calendar, a
//! published iCloud, Outlook or Nextcloud calendar, a town's bin collection days.
//!
//! One device, with a `calendar` entity for each calendar in the settings. Every calendar is
//! read every quarter of an hour, on its own, so one whose server is slow or gone holds nothing
//! else up. Each is worked out on its own as well, and one that takes too long is given up. In between, what each says moves with the clock: an event begins and ends when it
//! does, not when the calendar is next read.
//!
//! A link gives access to the whole calendar, so it is a secret: never logged and never in an
//! error. Nothing is written to a calendar.

mod agenda;
mod feed;
mod service;
pub mod settings;
mod zones;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use irori_cloud::reqwest::{self, Url};
use irori_protocol::types::SecretRequest;
use irori_protocol::{
    AvailabilityTarget, Health, Protocol, ProtocolContext, ProtocolError, Rejected,
};
use irori_types::{
    Availability, CalendarCapabilities, CalendarState, Capabilities, DeviceDescription,
    EntityDescription, Name, ObjectId, State, StateReport, UniqueId, Waiting,
};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::task::JoinSet;

use crate::agenda::Agenda;
use crate::feed::Feed;
use crate::service::{Answer, Trouble, Version};
use crate::settings::{Named, Settings};

/// The iCalendar extension.
#[derive(Debug)]
pub struct Ical;

impl Protocol for Ical {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        drive(settings, ctx, Timing::real()).await
    }
}

/// How long things take. Tests shorten them.
#[derive(Clone)]
struct Timing {
    /// The longest between two looks at the clock: it can be set forward, or the machine sleep.
    look: Duration,
    /// How often the home's time zone is asked again, in seconds.
    zone_every: i64,
    /// How long working out one calendar can take.
    work_most: Duration,
    now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
}

impl Timing {
    fn real() -> Self {
        Self {
            look: Duration::from_secs(30),
            zone_every: 300,
            work_most: Duration::from_secs(10),
            now: Arc::new(Timestamp::now),
        }
    }
}

/// How long to wait after a first failure, in seconds; doubled for each one after it, up to
/// [`LONGEST_WAIT`], or the read interval where that's longer.
const AFTER_FAILURE: i64 = 60;
const LONGEST_WAIT: i64 = 3600;

/// How long a calendar that can't be read goes on being shown as it last was, in seconds.
const STALE: i64 = 24 * 3600;

/// How long a calendar that took too long to work out is left alone, in seconds, unless it is
/// read anew: the machine may only have been busy.
const GIVEN_UP: i64 = 3600;

const DEVICE: &str = "calendars";
/// Where the entities described last time are kept, so a calendar taken out of the settings is
/// taken out of the home.
const DESCRIBED: &str = "described";

/// One calendar as it runs.
struct Calendar {
    name: String,
    unique_id: UniqueId,
    link: Url,
    feed: Arc<Feed>,
    version: Version,
    /// When the server last said this is the calendar, in seconds since 1970.
    confirmed_at: Option<i64>,
    next_at: i64,
    reading: bool,
    failures: u32,
    trouble: Option<Trouble>,
    /// What is worked out again before it is said again: from when, and until when it holds.
    holds: Option<(Timestamp, Option<Timestamp>)>,
    /// It is being worked out.
    working: bool,
    /// Counts what makes work under way of no use: another file, or another time zone.
    turn: u64,
    /// What was worked out and is still to be said.
    worked: Option<CalendarState>,
    /// It could not be worked out in time.
    too_much: bool,
    described: bool,
    said: Option<CalendarState>,
    available: Option<bool>,
}

impl Calendar {
    fn new(name: String, unique_id: UniqueId, link: Url) -> Self {
        Self {
            name,
            unique_id,
            link,
            feed: Arc::default(),
            version: Version::default(),
            confirmed_at: None,
            next_at: 0,
            reading: false,
            failures: 0,
            trouble: None,
            holds: None,
            working: false,
            turn: 0,
            worked: None,
            too_much: false,
            described: false,
            said: None,
            available: None,
        }
    }

    /// Takes in what reading it came to, and says when to read it again.
    fn take(&mut self, answer: Result<Read, Trouble>, now: i64, every: i64) {
        self.reading = false;
        match answer {
            Ok(read) => {
                if let Read::New(feed, version) = read {
                    if feed.skipped > 0 {
                        tracing::warn!(
                            calendar = %self.name,
                            skipped = feed.skipped,
                            "some events cannot be read and are left out"
                        );
                    }
                    if feed.unknown_zone > 0 {
                        tracing::warn!(
                            calendar = %self.name,
                            events = feed.unknown_zone,
                            "some events are in a time zone that is not known"
                        );
                    }
                    self.feed = feed;
                    self.version = version;
                    self.forget_work();
                }
                self.confirmed_at = Some(now);
                self.failures = 0;
                self.trouble = None;
                self.next_at = now + every;
            }
            Err(trouble) => {
                let wait = (AFTER_FAILURE << self.failures.min(8)).min(LONGEST_WAIT.max(every));
                self.failures = self.failures.saturating_add(1);
                self.next_at = now
                    + match trouble {
                        // Asking on would only make it worse.
                        Trouble::Refused(_) | Trouble::Busy | Trouble::NotACalendar => {
                            LONGEST_WAIT.max(every)
                        }
                        _ => wait,
                    };
                tracing::warn!(calendar = %self.name, "not read: {trouble}");
                self.trouble = Some(trouble);
            }
        }
    }

    /// Why it needs another link, if it looks as though it does: one that is mistyped, or that
    /// was replaced where the calendar is kept. A server that is only down for a while has
    /// answered before.
    fn needs_a_link(&self) -> Option<String> {
        let trouble = self.trouble?;
        let wrong = match trouble {
            Trouble::Refused(_) | Trouble::NotACalendar => true,
            Trouble::Unreachable => self.confirmed_at.is_none(),
            Trouble::Busy | Trouble::Failed(_) | Trouble::TooLarge => false,
        };
        wrong.then(|| format!("Cannot be read: {trouble}. If the link is wrong, enter it again."))
    }

    fn fresh(&self, now: i64) -> bool {
        self.confirmed_at.is_some_and(|at| now - at < STALE)
    }

    /// What was worked out, or is being, no longer counts.
    fn forget_work(&mut self) {
        self.holds = None;
        self.worked = None;
        self.turn += 1;
    }

    fn holds_at(&self, now: Timestamp) -> bool {
        self.holds
            .is_some_and(|(from, until)| from <= now && until.is_none_or(|until| now < until))
    }

    /// Starts working out what it says at `now`, unless that is known or under way.
    fn work(
        &mut self,
        now: Timestamp,
        home: &TimeZone,
        most: Duration,
    ) -> Option<impl FnOnce() -> Option<Agenda> + Send + use<>> {
        if self.working || !self.fresh(now.as_second()) || self.holds_at(now) {
            return None;
        }
        self.working = true;
        let (feed, home) = (Arc::clone(&self.feed), home.clone());
        Some(move || agenda::at(&feed, now, &home, most))
    }

    /// Takes in what it says as of `from`. `None` is that it took too long, or failed.
    fn take_work(&mut self, turn: u64, from: Timestamp, agenda: Option<Agenda>) {
        self.working = false;
        if turn != self.turn {
            return;
        }
        self.too_much = agenda.is_none();
        if let Some(agenda) = agenda {
            self.holds = Some((from, agenda.until));
            self.worked = Some(agenda.state);
        } else {
            tracing::warn!(calendar = %self.name, "its repeating events cannot be worked out in time");
            let again = Timestamp::from_second(from.as_second() + GIVEN_UP).ok();
            self.holds = Some((from, again));
            self.worked = None;
        }
    }

    async fn show(&mut self, ctx: &ProtocolContext, now: Timestamp) -> Result<(), ProtocolError> {
        let fresh = self.fresh(now.as_second());
        if !fresh {
            // Read again later, it is worked out before it is shown.
            self.forget_work();
        }
        if !fresh || self.too_much {
            // One never shown isn't made for this.
            if self.described {
                self.set_available(ctx, false).await?;
            }
            return Ok(());
        }
        let state = self.worked.take();
        if state.is_none() && !self.holds_at(now) {
            // Until the work under way is done, it stays as it is.
            return Ok(());
        }
        if !self.described {
            ctx.describe_entity(entity(&self.unique_id, &self.name)?)
                .await?;
            self.described = true;
        }
        if let Some(state) = state
            && self.said.as_ref() != Some(&state)
        {
            ctx.report_state(StateReport {
                unique_id: self.unique_id.clone(),
                state: Some(State::Calendar(state.clone())),
                attributes: BTreeMap::new(),
                caused_by: None,
                replayed: false,
            });
            self.said = Some(state);
        }
        self.set_available(ctx, true).await?;
        Ok(())
    }

    async fn set_available(
        &mut self,
        ctx: &ProtocolContext,
        available: bool,
    ) -> Result<(), Rejected> {
        if self.available != Some(available) {
            ctx.set_availability(
                AvailabilityTarget::Entities(vec![self.unique_id.clone()]),
                if available {
                    Availability::Available
                } else {
                    Availability::Unavailable
                },
            )
            .await?;
            self.available = Some(available);
        }
        Ok(())
    }
}

/// What reading a calendar came to, already parsed.
enum Read {
    Same,
    New(Arc<Feed>, Version),
}

async fn read(http: reqwest::Client, link: Url, had: Version) -> Result<Read, Trouble> {
    match service::read(http, link, had).await? {
        Answer::Same => Ok(Read::Same),
        Answer::New(text, version) => {
            let feed = tokio::task::spawn_blocking(move || Feed::read(&text))
                .await
                .map_err(|_| Trouble::NotACalendar)?;
            Ok(Read::New(Arc::new(feed), version))
        }
    }
}

fn device() -> Result<DeviceDescription, ProtocolError> {
    Ok(DeviceDescription {
        unique_id: UniqueId::try_from(DEVICE)?,
        name: Name::try_from("Calendars")?,
        manufacturer: None,
        model: None,
        sw_version: None,
        hw_version: None,
        serial_number: None,
        suggested_area: None,
        via_device_unique_id: None,
        connections: Vec::new(),
    })
}

fn entity(unique_id: &UniqueId, name: &str) -> Result<EntityDescription, ProtocolError> {
    Ok(EntityDescription {
        room_of: None,
        table: None,
        description: None,
        unique_id: unique_id.clone(),
        name: Some(Name::try_from(name)?),
        device_unique_id: Some(UniqueId::try_from(DEVICE)?),
        // `calendar.family`: read in flows, so it goes by the name it was given.
        suggested_object_id: object_id(name),
        capabilities: Capabilities::Calendar(CalendarCapabilities {}),
        entity_category: None,
    })
}

/// `Family` as `family`, `Bin days` as `bin_days`. `None` for a name with no such letters, for
/// the core to make one.
fn object_id(name: &str) -> Option<ObjectId> {
    let words: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    ObjectId::try_from(words.join("_")).ok()
}

/// What keeps a calendar that has no usable link out of the home, with a box for one. Links
/// `typed` in the settings are one text, which a single link can't be put into: then it says
/// where to correct them instead.
fn waiting(
    unique_id: UniqueId,
    name: &str,
    mut reason: String,
    typed: bool,
) -> Result<Waiting, ProtocolError> {
    if typed {
        reason.push_str(
            " The links were entered in this extension's settings: enter all of them again there, \
             under Links.",
        );
    }
    Ok(Waiting {
        unique_id,
        name: Name::try_from(name)?,
        reason,
        link: None,
        copy: None,
        secret: (!typed).then(|| {
            SecretRequest {
            path: vec!["links".to_owned(), name.to_owned()],
            label: "iCal link".to_owned(),
            hint: Some(
                "The calendar's iCalendar (ICS) link. In Google Calendar: Settings, the calendar's \
                 name, Integrate calendar, \"Secret address in iCal format\"."
                    .to_owned(),
            ),
            username: None,
        }
        }),
    })
}

async fn drive(
    settings: Settings,
    mut ctx: ProtocolContext,
    timing: Timing,
) -> Result<(), ProtocolError> {
    let every = settings.every();
    let typed = settings.links.typed;
    let mut calendars = Vec::new();
    let mut wanting = Vec::new();
    let mut names = BTreeSet::new();
    for Named { name, link } in settings.named().map_err(ProtocolError::new)? {
        let unique_id = UniqueId::try_from(format!("calendar-{name}"))?;
        names.insert(unique_id.to_string());
        match link {
            Ok(link) => calendars.push(Calendar::new(name, unique_id, link)),
            Err(why) => wanting.push(waiting(unique_id, &name, why, typed)?),
        }
    }
    forget_the_gone(&ctx, &names).await?;
    let unlinked = wanting.len();
    if !calendars.is_empty() {
        ctx.describe_device(device()?).await?;
    }
    let http = service::client()
        .map_err(|error| ProtocolError::new(format!("no HTTPS client: {error}")))?;

    let mut reads: JoinSet<(usize, Result<Read, Trouble>)> = JoinSet::new();
    // Off to the side: years of a busy calendar take a moment.
    let mut works: JoinSet<(usize, u64, Timestamp, Option<Agenda>)> = JoinSet::new();
    let mut home: Result<TimeZone, String> = Err(String::new());
    let mut zone_at = i64::MIN;
    let mut said_health = None;
    let mut said_waiting = None;
    loop {
        let now = (timing.now)();
        let second = now.as_second();
        // Nothing says when the home's time zone changes, so it's asked again.
        if home.is_err() || !(zone_at..zone_at.saturating_add(timing.zone_every)).contains(&second)
        {
            zone_at = second;
            match time_zone(&ctx).await {
                Ok(zone) => {
                    if home.as_ref() != Ok(&zone) {
                        calendars.iter_mut().for_each(Calendar::forget_work);
                        home = Ok(zone);
                    }
                }
                // The one it has still stands.
                Err(_) if home.is_ok() => {}
                Err(why) => home = Err(why),
            }
        }
        for (at, calendar) in calendars.iter_mut().enumerate() {
            // A clock set back must not leave it waiting for a time long after.
            let due =
                second >= calendar.next_at || calendar.next_at > second + every.max(LONGEST_WAIT);
            if due && !calendar.reading {
                calendar.reading = true;
                let read = read(
                    http.clone(),
                    calendar.link.clone(),
                    calendar.version.clone(),
                );
                reads.spawn(async move { (at, read.await) });
            }
        }
        if let Ok(home) = &home {
            for (at, calendar) in calendars.iter_mut().enumerate() {
                calendar.show(&ctx, now).await?;
                if let Some(work) = calendar.work(now, home, timing.work_most) {
                    let turn = calendar.turn;
                    works.spawn(async move {
                        let agenda = tokio::task::spawn_blocking(work).await;
                        if let Err(error) = &agenda {
                            tracing::error!("a calendar could not be worked out: {error}");
                        }
                        (at, turn, now, agenda.ok().flatten())
                    });
                }
            }
        }
        let mut waits = wanting.clone();
        for calendar in &calendars {
            if let Some(why) = calendar.needs_a_link() {
                waits.push(waiting(
                    calendar.unique_id.clone(),
                    &calendar.name,
                    why,
                    typed,
                )?);
            }
        }
        if said_waiting.as_ref() != Some(&waits) {
            ctx.set_waiting(waits.clone()).await;
            said_waiting = Some(waits);
        }
        let health = health(&calendars, unlinked, home.as_ref().err());
        if said_health.as_ref() != Some(&health) {
            ctx.set_health(health.clone()).await;
            said_health = Some(health);
        }

        let wake = calendars
            .iter()
            .filter_map(|calendar| calendar.holds.and_then(|(_, until)| until))
            // One that went unread for a day is no longer worked out, so its moment passes and
            // stays past: waking for it would never sleep.
            .filter(|until| *until > now)
            .min()
            .map_or(timing.look, |until| {
                let left = until.as_millisecond() - now.as_millisecond();
                Duration::from_millis(u64::try_from(left).unwrap_or(0)).min(timing.look)
            });
        tokio::select! {
            () = tokio::time::sleep(wake) => {}
            Some(done) = reads.join_next(), if !reads.is_empty() => {
                // A read that panicked is the program's own fault: say so rather than go on
                // without that calendar.
                let (at, answer) = done
                    .map_err(|error| ProtocolError::new(format!("a read failed: {error}")))?;
                if let Some(calendar) = calendars.get_mut(at) {
                    calendar.take(answer, (timing.now)().as_second(), every);
                }
            }
            Some(done) = works.join_next(), if !works.is_empty() => {
                let (at, turn, from, agenda) = done.map_err(|error| {
                    ProtocolError::new(format!("working out a calendar failed: {error}"))
                })?;
                if let Some(calendar) = calendars.get_mut(at) {
                    calendar.take_work(turn, from, agenda);
                }
            }
            // It has nothing to command: dropping a call says so.
            incoming = ctx.next() => if incoming.is_none() { return Ok(()) },
        }
    }
}

/// Takes the calendars that are no longer in the settings out of the home.
async fn forget_the_gone(
    ctx: &ProtocolContext,
    names: &BTreeSet<String>,
) -> Result<(), ProtocolError> {
    let before: BTreeSet<String> = ctx
        .load(DESCRIBED)
        .await?
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    for gone in before.difference(names) {
        // Removing one that's already gone (a person deleted it by hand) is nothing to fail over.
        let _ = ctx.remove_entity(UniqueId::try_from(gone.as_str())?).await;
    }
    if before != *names {
        ctx.store(DESCRIBED, serde_json::json!(names)).await?;
    }
    Ok(())
}

async fn time_zone(ctx: &ProtocolContext) -> Result<TimeZone, String> {
    let place = ctx.place().await.map_err(|why| why.to_string())?;
    let Some(name) = place.time_zone else {
        return Err(
            "Set the home's time zone in Settings, under Location and time zone.".to_owned(),
        );
    };
    zones::known(name.as_str())
        .ok_or_else(|| "The home's time zone is not known to this extension.".to_owned())
}

fn health(calendars: &[Calendar], unlinked: usize, no_zone: Option<&String>) -> Health {
    if let Some(why) = no_zone {
        return Health::Degraded(why.clone());
    }
    let mut problems: Vec<String> = calendars
        .iter()
        .filter_map(|calendar| Some(format!("{}: {}", calendar.name, calendar.trouble?)))
        .collect();
    for calendar in calendars.iter().filter(|one| one.trouble.is_none()) {
        let name = &calendar.name;
        if calendar.too_much {
            problems.push(format!(
                "{name}: not shown, its repeating events cannot be worked out in time"
            ));
        }
        match calendar.feed.skipped {
            0 => {}
            1 => problems.push(format!("{name}: 1 event cannot be read and is left out")),
            n => problems.push(format!(
                "{name}: {n} events cannot be read and are left out"
            )),
        }
        match calendar.feed.unknown_zone {
            0 => {}
            1 => problems.push(format!(
                "{name}: 1 event is in an unknown time zone and is shown in the home's"
            )),
            n => problems.push(format!(
                "{name}: {n} events are in an unknown time zone and are shown in the home's"
            )),
        }
    }
    match unlinked {
        0 => {}
        1 => problems.push("1 calendar needs a link".to_owned()),
        n => problems.push(format!("{n} calendars need a link")),
    }
    if calendars.is_empty() && unlinked == 0 {
        problems.push("Enter a name for each calendar in the settings".to_owned());
    }
    if problems.is_empty() {
        Health::Running
    } else {
        Health::Degraded(format!("{}.", problems.join(". ")))
    }
}
