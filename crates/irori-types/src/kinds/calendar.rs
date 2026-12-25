//! `calendar`: a calendar the home can read: a family's, the bin collection days, school
//! holidays. Home Assistant's `calendar`.
//!
//! Its value is whether an event is on now. It also says the event that is on, or the next one,
//! in the home's own time: a day, and a time of day unless it lasts all day. While an event is
//! on, a calendar that knows says which one comes next. Reading a calendar's other events, and
//! adding to it, are not here yet.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::moment::{CivilDate, ClockTime};
use super::{Field, Typed};
use crate::InvariantError;

/// The longest summary, and the longest location or description.
pub const SUMMARY_MOST: usize = 255;
pub const DETAIL_MOST: usize = 4096;

/// What a calendar can do: say its events. Nothing to say yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CalendarCapabilities {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CalendarState {
    /// An event is on now.
    pub on: bool,
    /// The event that is on, or the next one. Absent when it has none coming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<CalendarEvent>,
    /// While an event is on, the next one to start. Absent when none is on (then `event` is the
    /// next one), when there is none, and when the calendar doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Box<CalendarEvent>>,
}

/// One event, in the home's own time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CalendarEvent {
    /// What it is.
    #[schemars(length(max = 255))]
    pub summary: String,
    /// The day it starts.
    pub start: CivilDate,
    /// When on that day, unless it lasts all day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<ClockTime>,
    /// The day it ends: for an all-day event, the day after its last.
    pub end: CivilDate,
    /// When on that day, unless it lasts all day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time: Option<ClockTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 4096))]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 4096))]
    pub description: Option<String>,
}

impl CalendarEvent {
    /// Whether it lasts all day: it has days and no times.
    pub fn all_day(&self) -> bool {
        self.start_time.is_none()
    }

    fn validate(&self) -> Result<(), InvariantError> {
        let event = self;
        if event.summary.chars().count() > SUMMARY_MOST {
            return Err(InvariantError(format!(
                "an event's summary is at most {SUMMARY_MOST} characters"
            )));
        }
        for detail in [&event.location, &event.description].into_iter().flatten() {
            if detail.chars().count() > DETAIL_MOST {
                return Err(InvariantError(format!(
                    "an event's location and description are at most {DETAIL_MOST} characters"
                )));
            }
        }
        if event.start_time.is_some() != event.end_time.is_some() {
            return Err(InvariantError(
                "an event has times at both ends, or lasts all day and has none".into(),
            ));
        }
        if (event.end, event.end_time) < (event.start, event.start_time) {
            return Err(InvariantError("an event ends after it starts".into()));
        }
        Ok(())
    }
}

impl CalendarState {
    /// Deserialization runs this; call it yourself when building one in code.
    pub fn validate(&self) -> Result<(), InvariantError> {
        if self.next.is_some() && !(self.on && self.event.is_some()) {
            return Err(InvariantError(
                "a calendar has a `next` event only while `event` is on".into(),
            ));
        }
        for event in [self.event.as_ref(), self.next.as_deref()]
            .into_iter()
            .flatten()
        {
            event.validate()?;
        }
        Ok(())
    }

    /// The next event to start, whether or not one is on now.
    pub fn upcoming(&self) -> Option<&CalendarEvent> {
        if self.on {
            self.next.as_deref()
        } else {
            self.event.as_ref()
        }
    }
}

/// `2026-11-20 09:00`, or `2026-11-20` for an event that lasts all day.
fn moment(day: CivilDate, time: Option<ClockTime>) -> Typed {
    Typed::Text(match time {
        Some(time) => format!("{day} {}", &time.to_string()[..5]),
        None => day.to_string(),
    })
}

pub(crate) fn primary(state: &CalendarState) -> Typed {
    Typed::Bool(state.on)
}

/// What rules read by name. `event`, `start`, `end` and `location` are of the event on now, or
/// the next one; `next_event` and `next_start` are always of the next one to start:
/// `text('calendar.bins', 'event') == 'Recycling'`.
pub(crate) fn fields() -> Vec<Field> {
    [
        "event",
        "start",
        "end",
        "location",
        "next_event",
        "next_start",
    ]
    .map(Field::text)
    .into()
}

pub(crate) fn field(state: &CalendarState, name: &str) -> Option<Typed> {
    let event = state.event.as_ref();
    match name {
        "event" => event.map(|event| Typed::Text(event.summary.clone())),
        "start" => event.map(|event| moment(event.start, event.start_time)),
        "end" => event.map(|event| moment(event.end, event.end_time)),
        "location" => event.and_then(|event| event.location.clone().map(Typed::Text)),
        "next_event" => state
            .upcoming()
            .map(|event| Typed::Text(event.summary.clone())),
        "next_start" => state
            .upcoming()
            .map(|event| moment(event.start, event.start_time)),
        _ => None,
    }
}

/// Keeps the event it said last.
pub(crate) fn with_primary(
    previous: Option<&CalendarState>,
    value: &Typed,
) -> Option<CalendarState> {
    let Typed::Bool(on) = value else {
        return None;
    };
    Some(CalendarState {
        on: *on,
        event: previous.and_then(|previous| previous.event.clone()),
        next: previous
            .filter(|_| *on)
            .and_then(|previous| previous.next.clone()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bins() -> CalendarEvent {
        CalendarEvent {
            summary: "Recycling".into(),
            start: CivilDate::new(2026, 11, 20).expect("a day"),
            start_time: None,
            end: CivilDate::new(2026, 11, 21).expect("a day"),
            end_time: None,
            location: None,
            description: None,
        }
    }

    #[test]
    fn whether_an_event_is_on_is_its_value_and_the_event_a_field() {
        let state = CalendarState {
            on: false,
            event: Some(bins()),
            next: None,
        };
        assert!(state.validate().is_ok());
        assert!(bins().all_day());
        assert_eq!(primary(&state), Typed::Bool(false));
        assert_eq!(
            field(&state, "event"),
            Some(Typed::Text("Recycling".into()))
        );
    }

    #[test]
    fn an_event_ends_after_it_starts_and_has_times_at_both_ends_or_neither() {
        let mut backwards = bins();
        backwards.end = CivilDate::new(2026, 11, 19).expect("a day");
        let state = |event| CalendarState {
            on: true,
            event: Some(event),
            next: None,
        };
        assert!(state(backwards).validate().is_err());
        let mut half = bins();
        half.start_time = ClockTime::new(9, 0, 0);
        assert!(state(half).validate().is_err());
    }

    #[test]
    fn the_next_event_is_there_to_read_while_another_is_on() {
        let dentist = CalendarEvent {
            summary: "Dentist".into(),
            start_time: ClockTime::new(9, 0, 0),
            end_time: ClockTime::new(9, 30, 0),
            ..bins()
        };
        let text = |text: &str| Some(Typed::Text(text.into()));
        let mut state = CalendarState {
            on: true,
            event: Some(bins()),
            next: Some(Box::new(dentist)),
        };
        assert!(state.validate().is_ok());
        assert_eq!(field(&state, "start"), text("2026-11-20"));
        assert_eq!(field(&state, "end"), text("2026-11-21"));
        assert_eq!(field(&state, "location"), None);
        assert_eq!(field(&state, "next_event"), text("Dentist"));
        assert_eq!(field(&state, "next_start"), text("2026-11-20 09:00"));

        // Nothing on: the event it says is the next one.
        state.on = false;
        assert!(state.validate().is_err());
        state.next = None;
        assert!(state.validate().is_ok());
        assert_eq!(field(&state, "next_event"), text("Recycling"));

        // One that doesn't say what comes next.
        state.on = true;
        assert_eq!(field(&state, "next_event"), None);
    }
}
