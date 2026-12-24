//! An iCalendar file (RFC 5545) as the events in it. Only what says when something is and what
//! it is gets read. An event that can't be read is left out and counted; the rest still count.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use rrule::RRuleSet;

use crate::zones;

/// The calendar as it was last read.
#[derive(Debug, Clone, Default)]
pub struct Feed {
    pub events: Vec<Event>,
    /// How many events could not be read.
    pub skipped: usize,
    /// How many of the events name a time zone that can't be told, and are at the home's time.
    pub unknown_zone: usize,
}

/// One event, or a series of them.
#[derive(Debug, Clone)]
pub struct Event {
    pub summary: String,
    pub location: Option<String>,
    pub description: Option<String>,
    pub start: When,
    pub length: Length,
    /// The end as written. Only for an event on its own: for one with no zone, how long it lasts
    /// depends on whether the home's clocks change during it.
    pub end: Option<When>,
    /// The rest of a series: its rules and dates, checked when the calendar was read.
    pub series: Option<RRuleSet>,
    /// Instances of the series that don't happen.
    pub without: Vec<When>,
    /// Instances that an event of their own replaces. Every series with the same UID shares one
    /// list: with a copy each, a small file that repeats a UID would fill the memory.
    pub replaced: Arc<[When]>,
    /// The last moment the rules reach, for a series in the home's zone whose rules say it in
    /// UTC. The home's zone isn't known here, so the rules themselves run a day longer.
    pub until: Option<Timestamp>,
    /// The days and times listed beside the rules, which `until` doesn't end.
    pub listed: Vec<DateTime>,
    /// Changes to "this and all following" instances, shared as `replaced` is.
    pub changes: Arc<[Change]>,
}

/// A change to a series from one of its instances on.
#[derive(Debug, Clone)]
pub struct Change {
    /// The first instance it's for, as the series had it.
    pub from: When,
    /// What that instance is from then on. The ones after it move by as much. `None` when they
    /// are called off.
    pub event: Option<Event>,
}

impl Change {
    /// When the instance the series has at `written` now starts, for a change with an `event`.
    pub fn moved(&self, event: &Event, written: &When) -> Option<When> {
        let from = in_the_series_zone(&self.from, &event.start);
        let by = event.start.civil().duration_since(from);
        let there = in_the_series_zone(written, &event.start);
        Some(event.start.moved_to(there.checked_add(by).ok()?))
    }
}

/// A moment as a calendar writes it.
#[derive(Debug, Clone, PartialEq)]
pub enum When {
    /// A whole day, wherever one is.
    Day(Date),
    /// A time of day wherever one is, with no zone: the home's.
    Floating(DateTime),
    /// A time of day in a zone.
    At(DateTime, TimeZone),
}

/// How long an event lasts: whole days by the calendar, then seconds by the clock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Length {
    pub days: i32,
    pub seconds: i64,
}

impl When {
    /// The day and time as written.
    pub fn civil(&self) -> DateTime {
        match self {
            Self::Day(day) => day.to_datetime(Time::midnight()),
            Self::Floating(at) | Self::At(at, _) => *at,
        }
    }

    pub fn is_day(&self) -> bool {
        matches!(self, Self::Day(_))
    }

    /// The same kind of moment at another day and time.
    pub fn moved_to(&self, civil: DateTime) -> Self {
        match self {
            Self::Day(_) => Self::Day(civil.date()),
            Self::Floating(_) => Self::Floating(civil),
            Self::At(_, zone) => Self::At(civil, zone.clone()),
        }
    }

    /// When that is, for a home in `home`. A time the clocks skip is the one after the skip.
    pub fn instant(&self, home: &TimeZone) -> Option<Timestamp> {
        let zone = match self {
            Self::At(_, zone) => zone,
            Self::Day(_) | Self::Floating(_) => home,
        };
        zone.to_ambiguous_timestamp(self.civil()).compatible().ok()
    }
}

/// One line of the file: `DTSTART;TZID=Europe/Oslo:20261120T090000`.
pub struct Line<'a> {
    pub name: String,
    params: Vec<(String, &'a str)>,
    pub value: &'a str,
}

impl<'a> Line<'a> {
    fn read(text: &'a str) -> Option<Self> {
        // A colon in quotes is part of a parameter.
        let mut quoted = false;
        let mut parts = Vec::new();
        let mut from = 0;
        let mut value = None;
        for (at, c) in text.char_indices() {
            match c {
                '"' => quoted = !quoted,
                ';' | ':' if !quoted => {
                    parts.push(&text[from..at]);
                    from = at + 1;
                    if c == ':' {
                        value = Some(&text[from..]);
                        break;
                    }
                }
                _ => {}
            }
        }
        let value = value?;
        let mut parts = parts.into_iter();
        let name = parts.next()?.trim().to_ascii_uppercase();
        let params = parts
            .filter_map(|part| part.split_once('='))
            .map(|(name, value)| (name.to_ascii_uppercase(), value.trim_matches('"')))
            .collect();
        Some(Self {
            name,
            params,
            value,
        })
    }

    fn param(&self, name: &str) -> Option<&'a str> {
        self.params
            .iter()
            .find(|(param, _)| param == name)
            .map(|(_, value)| *value)
    }

    /// The moments it gives, separated by commas. `None` if one can't be read.
    fn moments(&self, zones: &Zones) -> Option<Vec<When>> {
        self.value
            .split(',')
            // A period (`start/end`) counts from its start.
            .map(|one| one.split('/').next().unwrap_or(one).trim())
            .filter(|one| !one.is_empty())
            .map(|one| {
                let (digits, utc) = match one.strip_suffix(['Z', 'z']) {
                    Some(digits) => (digits, true),
                    None => (one, false),
                };
                if digits.len() == 8 {
                    return Some(When::Day(date(digits)?));
                }
                let (day, time) = digits.split_once(['T', 't'])?;
                let at = date(day)?.to_datetime(time_of_day(time)?);
                Some(if utc {
                    When::At(at, TimeZone::UTC)
                } else {
                    match self.param("TZID").and_then(|name| zones.find(name)) {
                        Some(zone) => When::At(at, zone),
                        None => When::Floating(at),
                    }
                })
            })
            .collect()
    }

    /// Whether it gives a time in a zone that can't be told.
    fn has_unknown_zone(&self, zones: &Zones) -> bool {
        self.value.split(',').any(|one| {
            let one = one.split('/').next().unwrap_or(one).trim();
            one.contains(['T', 't']) && !one.ends_with(['Z', 'z'])
        }) && self
            .param("TZID")
            .is_some_and(|name| zones.find(name).is_none())
    }

    fn moment(&self, zones: &Zones) -> Option<When> {
        self.moments(zones)?.into_iter().next()
    }

    /// Its text, without the escapes.
    fn text(&self) -> String {
        let mut out = String::with_capacity(self.value.len());
        let mut chars = self.value.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some('n' | 'N') => out.push('\n'),
                    Some(other) => out.push(other),
                    None => {}
                },
                c => out.push(c),
            }
        }
        out.trim().to_owned()
    }
}

/// `20261120`.
fn date(digits: &str) -> Option<Date> {
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Date::new(
        digits[..4].parse().ok()?,
        digits[4..6].parse().ok()?,
        digits[6..].parse().ok()?,
    )
    .ok()
}

/// `090000`, or `0900`. A leap second is the second before it.
fn time_of_day(digits: &str) -> Option<Time> {
    if !matches!(digits.len(), 4 | 6) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let second: i8 = digits
        .get(4..)
        .filter(|s| !s.is_empty())
        .unwrap_or("0")
        .parse()
        .ok()?;
    Time::new(
        digits[..2].parse().ok()?,
        digits[2..4].parse().ok()?,
        second.min(59),
        0,
    )
    .ok()
}

/// `PT1H30M`, `P1D`, `P2W`. An event can't last less than nothing.
fn duration(text: &str) -> Option<Length> {
    let text = text.trim().to_ascii_uppercase();
    if text.starts_with('-') {
        return None;
    }
    let text = text.trim_start_matches('+').strip_prefix('P')?;
    let mut length = Length::default();
    let mut number = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        if c == 'T' && number.is_empty() {
            continue;
        }
        let count: i32 = number.parse().ok()?;
        number.clear();
        let seconds = |each: i64| i64::from(count) * each;
        match c {
            'W' => length.days = length.days.checked_add(count.checked_mul(7)?)?,
            'D' => length.days = length.days.checked_add(count)?,
            'H' => length.seconds += seconds(3600),
            'M' => length.seconds += seconds(60),
            'S' => length.seconds += seconds(1),
            _ => return None,
        }
    }
    number.is_empty().then_some(length)
}

/// The zones a file names, with what it says about the ones nobody else knows.
#[derive(Default)]
struct Zones {
    /// What each `VTIMEZONE` comes to, by its `TZID`.
    defined: HashMap<String, TimeZone>,
}

impl Zones {
    /// The zone, or `None` for one that can't be told: then its times are taken as the home's.
    fn find(&self, name: &str) -> Option<TimeZone> {
        zones::named(name).or_else(|| self.defined.get(name.trim()).cloned())
    }
}

/// The lines of a file, each long one put back together: a line that begins with a space goes
/// on from the one before. Only then is it text: lines are cut by bytes, and that can be in the
/// middle of a character.
fn unfolded(text: &[u8]) -> Vec<String> {
    let mut lines: Vec<Vec<u8>> = Vec::new();
    for line in text.split(|byte| *byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        match (line, lines.last_mut()) {
            ([b' ' | b'\t', rest @ ..], Some(last)) => last.extend_from_slice(rest),
            ([], _) => {}
            _ => lines.push(line.to_vec()),
        }
    }
    lines
        .iter()
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect()
}

/// An event as its lines are read.
#[derive(Default)]
struct Draft {
    uid: String,
    summary: String,
    location: Option<String>,
    description: Option<String>,
    start: Option<When>,
    end: Option<When>,
    duration: Option<Length>,
    rules: Vec<String>,
    dates: Vec<When>,
    without: Vec<When>,
    /// The instance of a series that this event replaces.
    replaces: Option<When>,
    /// It replaces that instance and all that follow.
    following: bool,
    cancelled: bool,
    /// Something in it that says when it is could not be read.
    broken: bool,
    /// It names a time zone that can't be told.
    unknown_zone: bool,
}

impl Draft {
    fn take(&mut self, line: &Line<'_>, zones: &Zones) {
        if matches!(
            line.name.as_str(),
            "DTSTART" | "DTEND" | "RECURRENCE-ID" | "RDATE" | "EXDATE"
        ) {
            self.unknown_zone |= line.has_unknown_zone(zones);
        }
        let mut moment = |into: &mut Option<When>| match line.moment(zones) {
            Some(when) => *into = Some(when),
            None => self.broken = true,
        };
        match line.name.as_str() {
            "RECURRENCE-ID" if line.param("RANGE").is_some_and(is_following) => {
                self.following = true;
                moment(&mut self.replaces);
            }
            "DTSTART" => moment(&mut self.start),
            "DTEND" => moment(&mut self.end),
            "RECURRENCE-ID" => moment(&mut self.replaces),
            "DURATION" => match duration(line.value) {
                Some(length) => self.duration = Some(length),
                None => self.broken = true,
            },
            "RRULE" => self.rules.push(line.value.trim().to_owned()),
            "RDATE" | "EXDATE" => match line.moments(zones) {
                Some(all) if line.name == "RDATE" => self.dates.extend(all),
                Some(all) => self.without.extend(all),
                None => self.broken = true,
            },
            "UID" => self.uid = line.value.trim().to_owned(),
            "SUMMARY" => self.summary = line.text(),
            "LOCATION" => self.location = Some(line.text()).filter(|text| !text.is_empty()),
            "DESCRIPTION" => self.description = Some(line.text()).filter(|text| !text.is_empty()),
            "STATUS" => self.cancelled = line.value.trim().eq_ignore_ascii_case("CANCELLED"),
            _ => {}
        }
    }

    fn finish(self) -> Option<Event> {
        let start = self.start.filter(|_| !self.broken)?;
        let length = match (self.duration, &self.end) {
            (Some(length), _) => length,
            (None, Some(end)) if start.is_day() => Length {
                days: days_between(start.civil().date(), end.civil().date()),
                seconds: 0,
            },
            (None, Some(end)) => {
                // Both ends in one zone, whichever it is, are as far apart as in any other.
                let from = start.instant(&TimeZone::UTC)?;
                let to = end.instant(&TimeZone::UTC)?;
                Length {
                    days: 0,
                    seconds: (to.as_second() - from.as_second()).max(0),
                }
            }
            (None, None) => Length::default(),
        };
        // A whole day is at least one.
        let length = if start.is_day() {
            Length {
                days: length.days.max(1),
                seconds: 0,
            }
        } else {
            length
        };
        let (series, until) = if self.rules.is_empty() && self.dates.is_empty() {
            (None, None)
        } else {
            let (series, until) = series(&start, &self.rules, &self.dates)?;
            (Some(series), until)
        };
        let listed = self
            .dates
            .iter()
            .chain([&start])
            .map(|date| in_the_series_zone(date, &start))
            .collect();
        Some(Event {
            summary: self.summary,
            location: self.location,
            description: self.description,
            end: self
                .end
                .filter(|_| self.duration.is_none() && series.is_none() && !start.is_day()),
            start,
            length,
            series,
            without: self.without,
            replaced: Arc::default(),
            until,
            listed,
            changes: Arc::default(),
        })
    }
}

/// The most rules one event can have. The standard advises one.
const RULES_MOST: usize = 10;
/// The most times a day a rule can give. More is every hour or oftener, as `FREQ=HOURLY` is.
const TIMES_MOST: usize = 24;

fn is_following(range: &str) -> bool {
    range.eq_ignore_ascii_case("THISANDFUTURE")
}

fn days_between(from: Date, to: Date) -> i32 {
    from.until(to).map_or(0, |span| span.get_days())
}

/// The rules that make a series, for the library that works them out. It is only ever given days
/// and times as written, called UTC, so "every Monday at nine" stays at nine when the clocks
/// change; [`When::instant`] then says when that is in the series' own zone. Beside it, what
/// [`Event::until`] says.
fn series(start: &When, rules: &[String], dates: &[When]) -> Option<(RRuleSet, Option<Timestamp>)> {
    if rules.len() > RULES_MOST {
        return None;
    }
    let mut exactly: Option<Timestamp> = None;
    let written = |at: DateTime| at.strftime("%Y%m%dT%H%M%SZ").to_string();
    let first = start.civil();
    let mut text = format!("DTSTART:{}\n", written(first));
    for rule in rules {
        let mut times: usize = 1;
        let parts = rule
            .split(';')
            .filter(|part| !part.trim().is_empty())
            .map(|part| {
                let (name, value) = part.split_once('=')?;
                let name = name.trim().to_ascii_uppercase();
                let value = value.trim().to_ascii_uppercase();
                match name.as_str() {
                    // Nothing in a home's calendar happens every minute, and working one out
                    // over years would take for ever.
                    "FREQ" if matches!(value.as_str(), "SECONDLY" | "MINUTELY" | "HOURLY") => None,
                    "BYHOUR" | "BYMINUTE" | "BYSECOND" => {
                        times = times.saturating_mul(value.split(',').count());
                        (times <= TIMES_MOST).then(|| format!("{name}={value}"))
                    }
                    "UNTIL" => {
                        let (last, exact) = until(&value, start, rules.len() == 1)?;
                        exactly = exactly.max(exact);
                        Some(format!("UNTIL={}", written(last)))
                    }
                    _ => Some(format!("{name}={value}")),
                }
            })
            .collect::<Option<Vec<_>>>()?;
        text.push_str(&format!("RRULE:{}\n", parts.join(";")));
    }
    // The first is one of the series whatever the rules say.
    let mut dates: Vec<String> = dates
        .iter()
        .map(|date| written(in_the_series_zone(date, start)))
        .chain([written(first)])
        .collect();
    dates.sort();
    dates.dedup();
    text.push_str(&format!("RDATE:{}", dates.join(",")));
    Some((text.parse().ok()?, exactly))
}

/// The last moment of a series, as the series writes its times. One in UTC for a series in the
/// home's zone is a day later than it says, with the exact moment beside it. That moment would end
/// every rule of the series, so it's only for one that is `alone`.
fn until(value: &str, start: &When, alone: bool) -> Option<(DateTime, Option<Timestamp>)> {
    let line = Line {
        name: String::new(),
        params: Vec::new(),
        value,
    };
    Some(match line.moment(&Zones::default())? {
        // To the end of that day.
        When::Day(day) => (day.to_datetime(Time::constant(23, 59, 59, 0)), None),
        // The first or last second of a UTC day is how some programs write a whole day, whichever
        // zone the calendar is in.
        When::At(at, _)
            if start.is_day()
                && (at.time() == Time::midnight()
                    || at.time() == Time::constant(23, 59, 59, 0)) =>
        {
            (at.date().to_datetime(Time::constant(23, 59, 59, 0)), None)
        }
        When::At(at, zone) if alone && !matches!(start, When::At(..)) => (
            at.checked_add(Span::new().days(1)).ok()?,
            Some(zone.to_timestamp(at).ok()?),
        ),
        when => (in_the_series_zone(&when, start), None),
    })
}

/// `when` as a day and time in the zone `start` is in.
fn in_the_series_zone(when: &When, start: &When) -> DateTime {
    match (when, start) {
        (When::At(at, from), When::At(_, zone)) if from != zone => from
            .to_ambiguous_timestamp(*at)
            .compatible()
            .map_or(*at, |instant| zone.to_datetime(instant)),
        (When::Day(day), start) if !start.is_day() => day.to_datetime(start.civil().time()),
        _ => when.civil(),
    }
}

impl Feed {
    pub fn read(text: impl AsRef<[u8]>) -> Self {
        let lines = unfolded(text.as_ref());
        let lines: Vec<Line<'_>> = lines.iter().filter_map(|line| Line::read(line)).collect();
        let mut zones = Zones::default();
        let mut definition = zones::Definition::default();
        // The part it is inside of, of those that make up a zone.
        let mut part = String::new();
        for line in &lines {
            definition.take(line, &part);
            match line.name.as_str() {
                "BEGIN" => part = line.value.trim().to_ascii_uppercase(),
                "END" if part == "VTIMEZONE" => {
                    part.clear();
                    let (name, zone) = std::mem::take(&mut definition).finish();
                    zones.defined.extend(zone.map(|zone| (name, zone)));
                }
                "END" if matches!(part.as_str(), "STANDARD" | "DAYLIGHT") => {
                    "VTIMEZONE".clone_into(&mut part);
                }
                _ => {}
            }
        }

        let mut drafts = Vec::new();
        // The parts one is inside of, innermost last: an alarm in an event has a description
        // and a duration of its own.
        let mut inside: Vec<String> = Vec::new();
        let mut draft = Draft::default();
        for line in &lines {
            match line.name.as_str() {
                "BEGIN" => {
                    inside.push(line.value.trim().to_ascii_uppercase());
                    if inside.last().is_some_and(|part| part == "VEVENT") {
                        draft = Draft::default();
                    }
                }
                "END" => {
                    if inside.pop().is_some_and(|part| part == "VEVENT") {
                        drafts.push(std::mem::take(&mut draft));
                    }
                }
                _ if inside.last().is_some_and(|part| part == "VEVENT") => {
                    draft.take(line, &zones);
                }
                _ => {}
            }
        }

        // An instance with an event of its own is taken out of its series, whether that event
        // moved it or called it off.
        // One that changes all that follow stays with its series, if that is here.
        let masters: HashSet<String> = drafts
            .iter()
            .filter(|draft| draft.replaces.is_none())
            .map(|draft| draft.uid.clone())
            .collect();
        let mut replaced: HashMap<String, Vec<When>> = HashMap::new();
        let mut changes: HashMap<String, Vec<Change>> = HashMap::new();
        for draft in &mut drafts {
            draft.following &= masters.contains(&draft.uid);
            if let Some(when) = draft.replaces.as_ref().filter(|_| !draft.following) {
                replaced
                    .entry(draft.uid.clone())
                    .or_default()
                    .push(when.clone());
            }
        }
        let replaced: HashMap<String, Arc<[When]>> = replaced
            .into_iter()
            .map(|(uid, all)| (uid, all.into()))
            .collect();
        let mut feed = Self::default();
        let (following, drafts): (Vec<_>, Vec<_>) =
            drafts.into_iter().partition(|draft| draft.following);
        for mut draft in following {
            let Some(from) = draft.replaces.take() else {
                feed.skipped += 1;
                continue;
            };
            let uid = draft.uid.clone();
            let unknown_zone = draft.unknown_zone;
            draft.rules.clear();
            draft.dates.clear();
            let event = if draft.cancelled {
                None
            } else if let Some(event) = draft.finish() {
                Some(event)
            } else {
                feed.skipped += 1;
                continue;
            };
            feed.unknown_zone += usize::from(unknown_zone);
            changes.entry(uid).or_default().push(Change { from, event });
        }
        let changes: HashMap<String, Arc<[Change]>> = changes
            .into_iter()
            .map(|(uid, all)| (uid, all.into()))
            .collect();
        for mut draft in drafts {
            if draft.cancelled {
                continue;
            }
            let (replaced, changes) = if draft.replaces.is_some() {
                // On its own: it is one instance, not a series.
                draft.rules.clear();
                draft.dates.clear();
                Default::default()
            } else {
                (
                    replaced.get(&draft.uid).cloned().unwrap_or_default(),
                    changes.get(&draft.uid).cloned().unwrap_or_default(),
                )
            };
            let unknown_zone = draft.unknown_zone;
            match draft.finish() {
                Some(event) => {
                    feed.unknown_zone += usize::from(unknown_zone);
                    feed.events.push(Event {
                        replaced,
                        changes,
                        ..event
                    });
                }
                None => feed.skipped += 1,
            }
        }
        feed
    }
}

/// When an event that starts at `start` ends.
pub fn end_of(start: &When, length: Length, home: &TimeZone) -> Option<Timestamp> {
    let days = Span::new().try_days(length.days).ok()?;
    let there = start.moved_to(start.civil().checked_add(days).ok()?);
    let end = there.instant(home)?;
    Timestamp::from_second(end.as_second().checked_add(length.seconds)?).ok()
}
