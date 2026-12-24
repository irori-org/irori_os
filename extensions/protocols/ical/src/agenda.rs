//! What is on now, and what comes next, out of everything in a calendar.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use irori_types::{CalendarEvent, CalendarState, CivilDate, ClockTime};
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};

use crate::feed::{Event, Feed, end_of};

/// The longest summary, location and description an entity can say.
const SUMMARY_MOST: usize = 255;
const DETAIL_MOST: usize = 4096;

/// How many dates of one series are gone through to find what is on now. Every day for a
/// hundred years is fewer.
const DATES_MOST: usize = 40_000;

/// One time something in the calendar happens.
#[derive(Debug, Clone, Copy)]
struct Instance<'a> {
    event: &'a Event,
    start: Timestamp,
    end: Timestamp,
}

/// A calendar at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Agenda {
    pub state: CalendarState,
    /// When it next says something else, unless the calendar changes first.
    pub until: Option<Timestamp>,
}

/// The calendar as it is at `now` for a home in `home`.
///
/// Of several events that are on, `event` is the one that began last, and the shorter of two
/// that began together: a dentist's appointment rather than the holiday it falls in. When it
/// ends, the holiday is what is on again.
///
/// `None` if working it out takes longer than `most`: a small file can describe repeating events
/// that would take hours. What was found by then isn't said, since what is missing isn't known.
pub fn at(feed: &Feed, now: Timestamp, home: &TimeZone, most: Duration) -> Option<Agenda> {
    let began = Instant::now();
    let in_time = || began.elapsed() < most;
    let mut on: Vec<Instance<'_>> = Vec::new();
    let mut next: Option<Instance<'_>> = None;
    let order = |one: &Instance<'_>| (one.start, one.end, one.event.summary.clone());
    for event in &feed.events {
        for instance in coming(event, now, home, &in_time)? {
            if instance.start <= now {
                on.push(instance);
            } else if next
                .as_ref()
                .is_none_or(|next| order(&instance) < order(next))
            {
                next = Some(instance);
            }
        }
    }
    let current = on
        .iter()
        .max_by(|a, b| (a.start, b.end, &b.event.summary).cmp(&(b.start, a.end, &a.event.summary)))
        .copied();
    let until = on
        .iter()
        .map(|instance| instance.end)
        .chain(next.map(|next| next.start))
        .min();
    let next = next.and_then(|next| said(&next, home));
    let state = match current.and_then(|current| said(&current, home)) {
        Some(event) => CalendarState {
            on: true,
            event: Some(event),
            next: next.map(Box::new),
        },
        None => CalendarState {
            on: false,
            event: next,
            next: None,
        },
    };
    Some(Agenda { state, until })
}

/// The instances of `event` that are on at `now`, and the first one after. `None` when it isn't
/// `in_time` any more.
fn coming<'a>(
    event: &'a Event,
    now: Timestamp,
    home: &TimeZone,
    in_time: &impl Fn() -> bool,
) -> Option<Vec<Instance<'a>>> {
    if !in_time() {
        return None;
    }
    let instance = |event: &'a Event, start: crate::feed::When| {
        Some(Instance {
            event,
            start: start.instant(home)?,
            end: end_of(&start, event.length, home)?,
        })
    };
    let Some(series) = &event.series else {
        let mut one = instance(event, event.start.clone());
        if let (Some(one), Some(end)) = (&mut one, &event.end) {
            one.end = end.instant(home).unwrap_or(one.end).max(one.start);
        }
        return Some(
            one.filter(|one| one.start > now || one.end > now)
                .into_iter()
                .collect(),
        );
    };
    let without: HashSet<Timestamp> = event
        .without
        .iter()
        .chain(event.replaced.iter())
        .filter(|when| !when.is_day() || event.start.is_day())
        .filter_map(|when| when.instant(home))
        .collect();
    // Some programs leave a day out of a series that has times.
    let days_without: HashSet<_> = event
        .without
        .iter()
        .chain(event.replaced.iter())
        .filter(|when| when.is_day())
        .map(|when| when.civil().date())
        .collect();
    let changes: Vec<_> = event
        .changes
        .iter()
        .filter_map(|change| Some((change.from.instant(home)?, change)))
        .collect();
    let mut found = Vec::new();
    // The library stops by itself at a rule that never comes to anything.
    let series = series.clone().limit();
    for date in (&series).into_iter().take(DATES_MOST) {
        if !in_time() {
            return None;
        }
        // The day and time as written: see `feed::series`.
        let Ok(written) = Timestamp::from_second(date.timestamp()) else {
            break;
        };
        let written = TimeZone::UTC.to_datetime(written);
        let planned = event.start.moved_to(written);
        let Some(at) = planned.instant(home) else {
            continue;
        };
        if without.contains(&at)
            || days_without.contains(&written.date())
            || (event.until.is_some_and(|until| at > until) && !event.listed.contains(&written))
        {
            continue;
        }
        // The last change to "this and all following" that this one follows.
        let change = changes
            .iter()
            .filter(|(from, _)| *from <= at)
            .max_by_key(|(from, _)| *from);
        let one = match change {
            None => instance(event, planned),
            Some((_, change)) => change
                .event
                .as_ref()
                .and_then(|event| instance(event, change.moved(event, &planned)?)),
        };
        let Some(one) = one.filter(|one| one.start > now || one.end > now) else {
            continue;
        };
        let after = one.start > now;
        found.push(one);
        if after {
            break;
        }
    }
    // The last search for a date may have been the long one.
    in_time().then_some(found)
}

/// An instance as the entity says it, in the home's own time.
fn said(instance: &Instance<'_>, home: &TimeZone) -> Option<CalendarEvent> {
    let event = instance.event;
    let start = instance.start.to_zoned(home.clone());
    let end = instance.end.to_zoned(home.clone());
    let day = |at: &Zoned| CivilDate::new(at.year(), at.month(), at.day());
    let time = |at: &Zoned| ClockTime::new(at.hour(), at.minute(), at.second());
    let whole = event.start.is_day();
    let (start_day, start_time) = (day(&start)?, time(&start)?);
    let (end_day, end_time) = (day(&end)?, time(&end)?);
    // An event over the hour the clocks go back can end at an earlier time than it began.
    let (end_day, end_time) = (end_day, end_time).max((start_day, start_time));
    let summary = shortened(&event.summary, SUMMARY_MOST);
    Some(CalendarEvent {
        summary: if summary.is_empty() {
            "Untitled event".to_owned()
        } else {
            summary
        },
        start: start_day,
        start_time: (!whole).then_some(start_time),
        end: end_day,
        end_time: (!whole).then_some(end_time),
        location: event
            .location
            .as_deref()
            .map(|text| shortened(text, DETAIL_MOST)),
        description: event
            .description
            .as_deref()
            .map(|text| shortened(text, DETAIL_MOST)),
    })
}

/// `text`, cut to `most` characters with an ellipsis if it's longer.
fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    text.chars().take(most - 1).chain(['…']).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGES: Duration = Duration::from_secs(600);

    fn feed(events: &str) -> Feed {
        Feed::read(format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}\r\nEND:VCALENDAR\r\n",
            events.trim().replace("\n", "\r\n")
        ))
    }

    fn event(lines: &str) -> String {
        format!("BEGIN:VEVENT\nUID:1\n{}\nEND:VEVENT\n", lines.trim())
    }

    fn zone(name: &str) -> TimeZone {
        jiff::tz::db().get(name).expect("a zone")
    }

    /// The calendar at a time in Oslo, for a home there: `on: event (start-end) > next (start)`.
    fn told(feed: &Feed, at_oslo: &str) -> String {
        told_in(feed, at_oslo, "Europe/Oslo")
    }

    fn told_in(feed: &Feed, local: &str, home: &str) -> String {
        let home = zone(home);
        let now = home
            .to_timestamp(local.parse().expect("a time"))
            .expect("a moment");
        let state = at(feed, now, &home, AGES).expect("in time").state;
        state.validate().expect("a valid state");
        let one = |event: &CalendarEvent| {
            let when = |day: CivilDate, time: Option<ClockTime>| match time {
                Some(time) => format!("{day} {}", &time.to_string()[..5]),
                None => day.to_string(),
            };
            format!(
                "{} {}..{}",
                event.summary,
                when(event.start, event.start_time),
                when(event.end, event.end_time)
            )
        };
        let event = state.event.as_ref().map(one).unwrap_or_default();
        match (&state.next, state.on) {
            (Some(next), _) => format!("on: {event} > {}", one(next)),
            (None, true) => format!("on: {event}"),
            (None, false) => event,
        }
    }

    #[test]
    fn a_calendar_says_what_is_on_and_what_comes_next() {
        let feed = feed(&format!(
            "{}{}",
            event(
                "SUMMARY:Dentist\nDTSTART;TZID=Europe/Oslo:20261120T090000\nDTEND;TZID=Europe/Oslo:20261120T093000"
            ),
            event("SUMMARY:Holiday\nDTSTART;VALUE=DATE:20261120\nDTEND;VALUE=DATE:20261122"),
        ));
        let dentist = "Dentist 2026-11-20 09:00..2026-11-20 09:30";
        let holiday = "Holiday 2026-11-20..2026-11-22";
        assert_eq!(told(&feed, "2026-11-19T12:00"), holiday);
        assert_eq!(
            told(&feed, "2026-11-20T00:00"),
            format!("on: {holiday} > {dentist}")
        );
        assert_eq!(told(&feed, "2026-11-20T09:00"), format!("on: {dentist}"));
        assert_eq!(told(&feed, "2026-11-20T09:30"), format!("on: {holiday}"));
        assert_eq!(told(&feed, "2026-11-22T00:00"), "");
    }

    #[test]
    fn it_says_when_it_changes_next() {
        let feed = feed(&event(
            "SUMMARY:Dentist\nDTSTART:20261120T080000Z\nDURATION:PT30M",
        ));
        let when = |text: &str| text.parse::<Timestamp>().expect("a moment");
        let until = |now: &str| {
            at(&feed, when(now), &TimeZone::UTC, AGES)
                .expect("in time")
                .until
        };
        assert_eq!(
            until("2026-11-20T07:00:00Z"),
            Some(when("2026-11-20T08:00:00Z"))
        );
        assert_eq!(
            until("2026-11-20T08:00:00Z"),
            Some(when("2026-11-20T08:30:00Z"))
        );
        assert_eq!(until("2026-11-20T08:30:00Z"), None);
    }

    #[test]
    fn a_weekly_event_keeps_its_time_of_day_when_the_clocks_change() {
        // Begun years ago, and still going. Oslo's clocks go back on 25 October 2026.
        let feed = feed(&event(
            "SUMMARY:Standup\nDTSTART;TZID=Europe/Oslo:20190107T090000\n\
             DTEND;TZID=Europe/Oslo:20190107T091500\nRRULE:FREQ=WEEKLY;BYDAY=MO",
        ));
        assert_eq!(
            told(&feed, "2026-10-19T10:00"),
            "Standup 2026-10-26 09:00..2026-10-26 09:15"
        );
        // In Tokyo, which doesn't change its clocks, it moves.
        assert_eq!(
            told_in(&feed, "2026-10-19T12:00", "Asia/Tokyo"),
            "Standup 2026-10-19 16:00..2026-10-19 16:15"
        );
        assert_eq!(
            told_in(&feed, "2026-10-26T12:00", "Asia/Tokyo"),
            "Standup 2026-10-26 17:00..2026-10-26 17:15"
        );
    }

    #[test]
    fn a_series_leaves_out_moves_and_calls_off_instances() {
        let feed = feed(&format!(
            "{}{}{}",
            event(
                "SUMMARY:Football\nDTSTART;TZID=Europe/Oslo:20261102T180000\nDURATION:PT1H\n\
                 RRULE:FREQ=WEEKLY;UNTIL=20261130T170000Z\nEXDATE;TZID=Europe/Oslo:20261109T180000"
            ),
            event(
                "SUMMARY:Football (moved)\nRECURRENCE-ID;TZID=Europe/Oslo:20261116T180000\n\
                 DTSTART;TZID=Europe/Oslo:20261117T190000\nDURATION:PT1H"
            ),
            event(
                "SUMMARY:Football\nRECURRENCE-ID:20261123T170000Z\nSTATUS:CANCELLED\n\
                 DTSTART;TZID=Europe/Oslo:20261123T180000\nDURATION:PT1H"
            ),
        ));
        assert_eq!(
            told(&feed, "2026-11-02T20:00"),
            "Football (moved) 2026-11-17 19:00..2026-11-17 20:00"
        );
        // The last one, at 18:00 in Oslo, is at the very end of the series.
        assert_eq!(
            told(&feed, "2026-11-18T00:00"),
            "Football 2026-11-30 18:00..2026-11-30 19:00"
        );
        assert_eq!(told(&feed, "2026-11-30T19:00"), "");
    }

    #[test]
    fn series_of_whole_days_and_of_the_last_friday() {
        let bins = feed(&event(
            "SUMMARY:Bins\nDTSTART;VALUE=DATE:20260106\nRRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=TU\n\
             RDATE;VALUE=DATE:20261224\nEXDATE;VALUE=DATE:20261222",
        ));
        assert_eq!(
            told(&bins, "2026-12-09T08:00"),
            "Bins 2026-12-24..2026-12-25"
        );
        assert_eq!(
            told(&bins, "2026-12-24T08:00"),
            "on: Bins 2026-12-24..2026-12-25 > Bins 2027-01-05..2027-01-06"
        );
        let payday = feed(&event(
            "SUMMARY:Payday\nDTSTART;VALUE=DATE:20260130\nRRULE:FREQ=MONTHLY;BYDAY=-1FR;COUNT=12",
        ));
        assert_eq!(
            told(&payday, "2026-11-01T08:00"),
            "Payday 2026-11-27..2026-11-28"
        );
        assert_eq!(told(&payday, "2026-12-26T08:00"), "");
    }

    #[test]
    fn a_day_left_out_of_a_series_with_times_is_left_out() {
        let feed = feed(&event(
            "SUMMARY:Class\nDTSTART:20261102T080000\nDURATION:PT1H\nRRULE:FREQ=DAILY\n\
             EXDATE;VALUE=DATE:20261103",
        ));
        assert_eq!(
            told(&feed, "2026-11-02T10:00"),
            "Class 2026-11-04 08:00..2026-11-04 09:00"
        );
    }

    #[test]
    fn floating_times_are_the_homes_and_outlooks_zones_are_known() {
        let floating = feed(&event(
            "SUMMARY:Pills\nDTSTART:20261120T080000\nDURATION:PT5M",
        ));
        let said = "Pills 2026-11-20 08:00..2026-11-20 08:05";
        assert_eq!(told(&floating, "2026-11-20T07:00"), said);
        assert_eq!(told_in(&floating, "2026-11-20T07:00", "Asia/Tokyo"), said);

        let outlook = feed(&event(
            "SUMMARY:Call\nDTSTART;TZID=\"Tokyo Standard Time\":20261120T170000\nDURATION:PT1H",
        ));
        assert_eq!(
            told(&outlook, "2026-11-20T07:00"),
            "Call 2026-11-20 09:00..2026-11-20 10:00"
        );
        // A zone only the file itself explains.
        let own = Feed::read(
            "BEGIN:VCALENDAR\nBEGIN:VTIMEZONE\nTZID:Work\nX-LIC-LOCATION:Asia/Tokyo\nEND:VTIMEZONE\n\
             BEGIN:VEVENT\nSUMMARY:Call\nDTSTART;TZID=Work:20261120T170000\nEND:VEVENT\nEND:VCALENDAR",
        );
        assert_eq!(
            told(&own, "2026-11-20T07:00"),
            "Call 2026-11-20 09:00..2026-11-20 09:00"
        );
    }

    /// A file with its own `zone`, and a call in it that begins at `start` and lasts an hour.
    fn call(zone: &str, start: &str) -> Feed {
        feed(&format!(
            "BEGIN:VTIMEZONE\nTZID:Customized Time Zone\n{zone}\nEND:VTIMEZONE\n{}",
            event(&format!(
                "SUMMARY:Call\nDTSTART;TZID=Customized Time Zone:{start}\nDURATION:PT1H"
            ))
        ))
    }

    fn part(kind: &str, from: &str, to: &str, more: &str) -> String {
        format!(
            "BEGIN:{kind}\nDTSTART:16010101T020000\nTZOFFSETFROM:{from}\nTZOFFSETTO:{to}\n\
             {more}\nEND:{kind}"
        )
    }

    #[test]
    fn a_zone_the_file_defines_by_its_offsets_is_used() {
        let same = [
            part("STANDARD", "+0900", "+0900", ""),
            part("DAYLIGHT", "+0900", "+0900", ""),
        ]
        .join("\n");
        let tokyo = call(&same, "20261120T170000");
        assert_eq!(
            told(&tokyo, "2026-11-20T07:00"),
            "Call 2026-11-20 09:00..2026-11-20 10:00"
        );
        assert_eq!(tokyo.unknown_zone, 0);
        let west = call(&part("STANDARD", "-0330", "-0330", ""), "20261120T080000");
        assert_eq!(
            told(&west, "2026-11-20T07:00"),
            "Call 2026-11-20 12:30..2026-11-20 13:30"
        );
        // New York's rules: summer time from 8 March to 1 November 2026.
        let new_york = [
            part(
                "STANDARD",
                "-0400",
                "-0500",
                "RRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=1SU;BYMONTH=11",
            ),
            part(
                "DAYLIGHT",
                "-0500",
                "-0400",
                "RRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=2SU;BYMONTH=3",
            ),
            // And one from years ago.
            part(
                "DAYLIGHT",
                "-0500",
                "-0400",
                "RRULE:FREQ=YEARLY;BYDAY=1SU;BYMONTH=4;UNTIL=20060402T070000Z",
            ),
        ]
        .join("\n");
        for (day, utc) in [
            ("20260307", 14),
            ("20260308", 13),
            ("20261031", 13),
            ("20261101", 14),
        ] {
            let feed = call(&new_york, &format!("{day}T090000"));
            let start = feed.events[0].start.instant(&TimeZone::UTC);
            let start = start.expect("a moment").to_zoned(TimeZone::UTC);
            assert_eq!(start.hour(), utc, "{day}");
        }
        let utc = feed(&event(
            "SUMMARY:Call\nDTSTART;TZID=\"tzone://Microsoft/Utc\":20261120T090000\nDURATION:PT1H",
        ));
        assert_eq!(
            told(&utc, "2026-11-20T07:00"),
            "Call 2026-11-20 10:00..2026-11-20 11:00"
        );
        assert_eq!(utc.unknown_zone, 0);
    }

    #[test]
    fn events_in_a_zone_that_cannot_be_told_are_counted() {
        // Changes on days that aren't a weekday of a month.
        let odd = [
            part("STANDARD", "+0200", "+0100", "RDATE:20261025T030000"),
            part("DAYLIGHT", "+0100", "+0200", "RDATE:20260329T020000"),
        ]
        .join("\n");
        let odd = call(&odd, "20261120T170000");
        assert_eq!(odd.unknown_zone, 1);
        assert_eq!(
            told(&odd, "2026-11-20T07:00"),
            "Call 2026-11-20 17:00..2026-11-20 18:00"
        );
        // Neither a whole day nor a time in UTC needs the zone.
        let without_need = feed(&event(
            "DTSTART;TZID=Nowhere;VALUE=DATE:20261120\nEXDATE;TZID=Nowhere:20261120T080000Z",
        ));
        assert_eq!(without_need.unknown_zone, 0);
    }

    #[test]
    fn an_event_without_a_zone_ends_when_it_says_though_the_clocks_change() {
        let night = "SUMMARY:Night\nDTSTART:20261024T220000\n";
        let written = feed(&event(&format!("{night}DTEND:20261025T070000")));
        assert_eq!(
            told(&written, "2026-10-24T12:00"),
            "Night 2026-10-24 22:00..2026-10-25 07:00"
        );
        // Nine hours by the clock are over an hour earlier.
        let lasting = feed(&event(&format!("{night}DURATION:PT9H")));
        assert_eq!(
            told(&lasting, "2026-10-24T12:00"),
            "Night 2026-10-24 22:00..2026-10-25 06:00"
        );
        // What a change says of its first instance is not the end of the later ones.
        let changed = feed(&format!(
            "{}{}",
            event(
                "SUMMARY:Shift\nDTSTART:20261113T090000\nDTEND:20261113T100000\nRRULE:FREQ=WEEKLY"
            ),
            event(
                "SUMMARY:Late shift\nRECURRENCE-ID;RANGE=THISANDFUTURE:20261120T090000\n\
                 DTSTART:20261120T140000\nDTEND:20261120T160000"
            ),
        ));
        assert_eq!(
            told(&changed, "2026-11-28T00:00"),
            "Late shift 2026-12-04 14:00..2026-12-04 16:00"
        );
    }

    #[test]
    fn series_with_one_uid_share_what_replaces_their_instances() {
        let series = event("SUMMARY:Class\nDTSTART:20261102T080000Z\nRRULE:FREQ=DAILY");
        let moved =
            event("SUMMARY:Moved\nRECURRENCE-ID:20261103T080000Z\nDTSTART:20261103T090000Z");
        let changed = event(
            "SUMMARY:New\nRECURRENCE-ID;RANGE=THISANDFUTURE:20261105T080000Z\n\
             DTSTART:20261105T080000Z",
        );
        let feed = feed(&format!("{series}{series}{moved}{changed}"));
        let (one, other) = (&feed.events[0], &feed.events[1]);
        assert_eq!((one.replaced.len(), one.changes.len()), (1, 1));
        assert!(std::sync::Arc::ptr_eq(&one.replaced, &other.replaced));
        assert!(std::sync::Arc::ptr_eq(&one.changes, &other.changes));
    }

    #[test]
    fn a_calendar_that_takes_too_long_is_given_up() {
        let rule = "RRULE:FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30";
        let feed = feed(&event(&format!("DTSTART:20260101T080000Z\n{rule}")).repeat(1000));
        let began = Instant::now();
        let most = Duration::from_millis(200);
        assert!(at(&feed, Timestamp::UNIX_EPOCH, &TimeZone::UTC, most).is_none());
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn rules_that_would_fill_the_memory_are_left_out() {
        let every = |most: u8| {
            (0..most)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        let seconds = event(&format!(
            "DTSTART:20261120T080000Z\nRRULE:FREQ=YEARLY;BYHOUR={};BYMINUTE={};BYSECOND={}",
            every(24),
            every(60),
            every(60)
        ));
        let many = event(&format!(
            "DTSTART:20261120T080000Z\n{}",
            "RRULE:FREQ=DAILY\n".repeat(11)
        ));
        let thrice = event("DTSTART:20261120T080000Z\nRRULE:FREQ=DAILY;BYHOUR=8,14,20");
        let feed = feed(&format!("{seconds}{many}{thrice}"));
        assert_eq!((feed.skipped, feed.events.len()), (2, 1));
    }

    #[test]
    fn a_series_in_the_homes_zone_ends_when_utc_says() {
        // Nine in the morning in Oslo is eight in UTC.
        let floating = feed(&event(
            "SUMMARY:Pills\nDTSTART;TZID=Customized Time Zone:20261118T090000\n\
             DURATION:PT1H\nRRULE:FREQ=DAILY;UNTIL=20261120T080000Z",
        ));
        assert_eq!(
            told(&floating, "2026-11-20T08:00"),
            "Pills 2026-11-20 09:00..2026-11-20 10:00"
        );
        assert_eq!(told(&floating, "2026-11-20T10:00"), "");
        // Midnight in Tokyo is three in the afternoon the day before.
        let days = feed(&event(
            "SUMMARY:Trip\nDTSTART;VALUE=DATE:20261118\nRRULE:FREQ=DAILY;UNTIL=20261119T150000Z",
        ));
        assert_eq!(
            told_in(&days, "2026-11-19T12:00", "Asia/Tokyo"),
            "on: Trip 2026-11-19..2026-11-20 > Trip 2026-11-20..2026-11-21"
        );
        assert_eq!(told_in(&days, "2026-11-21T00:00", "Asia/Tokyo"), "");
        // A day written as its first or last second in UTC is that day, east and west.
        for until in ["20261119T000000Z", "20261119T235959Z"] {
            let days = feed(&event(&format!(
                "SUMMARY:Trip\nDTSTART;VALUE=DATE:20261118\nRRULE:FREQ=DAILY;UNTIL={until}"
            )));
            for home in ["America/New_York", "Asia/Tokyo"] {
                assert_eq!(
                    told_in(&days, "2026-11-19T12:00", home),
                    "on: Trip 2026-11-19..2026-11-20",
                    "{until} in {home}"
                );
            }
        }
        // The end of one rule is not the end of another.
        let two = feed(&event(
            "SUMMARY:Pills\nDTSTART:20261118T090000\nDURATION:PT1H\n\
             RRULE:FREQ=DAILY;UNTIL=20261119T080000Z\nRRULE:FREQ=WEEKLY",
        ));
        assert_eq!(
            told(&two, "2026-11-24T12:00"),
            "Pills 2026-11-25 09:00..2026-11-25 10:00"
        );
    }

    #[test]
    fn a_change_to_this_and_all_following_moves_them_all() {
        let series = "SUMMARY:Meeting\nDTSTART;TZID=Europe/Oslo:20261113T090000\nDURATION:PT1H\n\
                      RRULE:FREQ=WEEKLY";
        let from = "RECURRENCE-ID;RANGE=THISANDFUTURE;TZID=Europe/Oslo:20261120T090000";
        let moved = feed(&format!(
            "{}{}",
            event(series),
            event(&format!(
                "SUMMARY:Late meeting\n{from}\nDTSTART;TZID=Europe/Oslo:20261120T140000\n\
                 DURATION:PT30M"
            )),
        ));
        assert_eq!(
            told(&moved, "2026-11-13T09:00"),
            "on: Meeting 2026-11-13 09:00..2026-11-13 10:00 > \
             Late meeting 2026-11-20 14:00..2026-11-20 14:30"
        );
        assert_eq!(
            told(&moved, "2026-11-27T09:30"),
            "Late meeting 2026-11-27 14:00..2026-11-27 14:30"
        );
        let called_off = feed(&format!(
            "{}{}",
            event(series),
            event(&format!(
                "{from}\nDTSTART;TZID=Europe/Oslo:20261120T090000\nSTATUS:CANCELLED"
            )),
        ));
        assert_eq!(told(&called_off, "2026-11-13T10:00"), "");
        assert_eq!((moved.skipped, called_off.skipped), (0, 0));
    }

    #[test]
    fn a_character_cut_in_two_by_a_long_line_is_whole_again() {
        let file = event("SUMMARY:Café 会議\nDTSTART:20261120T110000Z").replace('\n', "\r\n");
        let mut folded = Vec::new();
        for byte in format!("BEGIN:VCALENDAR\r\n{file}END:VCALENDAR\r\n").bytes() {
            // Before the second byte of every character that has one.
            if byte & 0b1100_0000 == 0b1000_0000 {
                folded.extend_from_slice(b"\r\n ");
            }
            folded.push(byte);
        }
        assert_eq!(Feed::read(folded).events[0].summary, "Café 会議");
    }

    #[test]
    fn folded_and_escaped_text_is_put_right_and_long_text_cut() {
        let long = "x".repeat(5000);
        let feed = feed(&event(&format!(
            "SUMMARY:Lunch\\, wi\n th Kari\\; and\\nOla\nLOCATION:{long}\nDESCRIPTION:{long}\n\
             DTSTART:20261120T110000Z\nBEGIN:VALARM\nDESCRIPTION:Reminder\nDURATION:PT5M\nEND:VALARM"
        )));
        let agenda = at(
            &feed,
            "2026-11-20T10:00:00Z".parse().expect("a moment"),
            &TimeZone::UTC,
            AGES,
        )
        .expect("in time");
        let event = agenda.state.event.clone().expect("an event");
        assert_eq!(event.summary, "Lunch, with Kari; and\nOla");
        assert_eq!(event.location.map(|text| text.chars().count()), Some(4096));
        assert!(
            event
                .description
                .is_some_and(|text| text.starts_with("xxx") && text.ends_with('…'))
        );
        // The alarm's duration is not the event's.
        assert_eq!(event.end_time, event.start_time);
    }

    #[test]
    fn what_cannot_be_read_is_left_out_and_counted() {
        let feed = feed(&format!(
            "{}{}{}{}{}",
            event("SUMMARY:No start"),
            event("SUMMARY:Bad start\nDTSTART:soon"),
            event("SUMMARY:Bad rule\nDTSTART:20261120T080000Z\nRRULE:FREQ=OFTEN"),
            event("SUMMARY:Every second\nDTSTART:20261120T080000Z\nRRULE:FREQ=SECONDLY"),
            event("DTSTART:20261121T080000Z\nDTEND:20261121T070000Z"),
        ));
        assert_eq!(feed.skipped, 4);
        assert_eq!(
            told(&feed, "2026-11-20T09:00"),
            "Untitled event 2026-11-21 09:00..2026-11-21 09:00"
        );
    }

    #[test]
    fn an_event_over_the_hour_the_clocks_go_back_still_ends_after_it_starts() {
        // 02:45 summer time to 02:15 winter time, half an hour later.
        let feed = feed(&event(
            "SUMMARY:Night\nDTSTART:20261025T004500Z\nDTEND:20261025T011500Z",
        ));
        assert_eq!(
            told(&feed, "2026-10-25T00:00"),
            "Night 2026-10-25 02:45..2026-10-25 02:45"
        );
    }

    #[test]
    fn a_rule_that_never_comes_to_anything_ends() {
        let feed = feed(&event(
            "SUMMARY:Never\nDTSTART;VALUE=DATE:20260101\nRRULE:FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30",
        ));
        assert_eq!(told(&feed, "2026-06-01T00:00"), "");
    }
}
