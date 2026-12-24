//! History from before Irori recorded an entity, read from the system its protocol bridges
//! (`docs/specs/protocols.md` §5.7).
//!
//! Nothing here is written to Irori's history, unless the owner asks for an entity's hours to be
//! kept ([`crate::Core::hours_between`]). A stretch is asked for when a page or an engine
//! wants it, for one entity, and only ever before Irori's own record of that entity begins, so
//! the two never cover the same moment. Answers are kept in memory for a few minutes, so a
//! drawer opened twice doesn't ask twice. Only a protocol whose manifest says `history` is ever
//! asked: a home without one does no extra work at all.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use irori_protocol::history::{MAX_PAST_CHANGES, MAX_PAST_HOURS};
use irori_protocol::{Past, PastHour};
use irori_types::{EntityId, EntityState, Timestamp};
use serde::Serialize;

/// How long a page or an engine waits for the bridged system, its turn included. After this
/// Irori's own history is shown alone.
pub const PAST_TIMEOUT: Duration = Duration::from_secs(8);
/// How far back changes are asked for: a page asks for a day and a backtest a little more.
pub const PAST_CHANGES_DAYS: i64 = 7;
/// How far back hourly summaries are asked for: the longest chart is a year.
pub const PAST_HOURS_DAYS: i64 = 366;
/// How many entities of one engine question are filled in from the bridged system. Past this,
/// the rest get Irori's own history alone, so one question can't become a flood of them.
pub const PAST_ENTITIES_PER_ASK: usize = 24;
/// How many questions go to bridged systems at once, across the home.
const AT_ONCE: usize = 2;
/// How long an answer is kept in memory.
const KEPT_FOR: Duration = Duration::from_secs(10 * 60);
/// How many answers are kept. The oldest goes first.
const KEPT_MOST: usize = 128;

/// Where a stretch of an entity's history came from: the extension that read it, by name, and
/// the moment Irori's own record takes over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Borrowed {
    pub from: String,
    pub until: Timestamp,
}

/// Changes from before Irori recorded an entity, oldest first, all before `borrowed.until`.
#[derive(Debug, Clone, PartialEq)]
pub struct BorrowedChanges {
    pub states: Vec<EntityState>,
    pub borrowed: Borrowed,
}

/// An entity's changes as a page or an engine gets them: what was borrowed, then Irori's own.
#[derive(Debug, Clone, PartialEq)]
pub struct Joined {
    pub states: Vec<EntityState>,
    /// Where the borrowed ones came from, when there are any.
    pub borrowed: Option<Borrowed>,
    /// Older changes were left out: there were more than [`MAX_PAST_CHANGES`].
    pub cut: bool,
}

/// Hourly summaries from before Irori summarized an entity, oldest first.
#[derive(Debug, Clone, PartialEq)]
pub struct BorrowedHours {
    pub hours: Vec<PastHour>,
    pub borrowed: Borrowed,
}

/// Irori's own changes after the borrowed ones, the newest [`MAX_PAST_CHANGES`] of them all,
/// and whether older ones were left out to keep to that.
///
/// Irori's first change of a bridged entity is the bridge telling it what the entity is when it
/// connects, not a change: when it says the same as the last borrowed one, it's left out, so a
/// chart doesn't show a step and a backtest doesn't see the entity "turn on" again at the seam.
/// Before that, Irori may have kept the entity as it was added, with no value yet: Irori wrote
/// that itself (its origin is the system), it isn't a change either, and is left out too. A
/// device that really said it didn't know is kept.
///
/// Only join onto Irori's own changes when they weren't cut: otherwise there's a stretch between
/// where the borrowed ones end and Irori's own read begins that neither covers.
pub fn join(borrowed: Vec<EntityState>, own: Vec<EntityState>) -> (Vec<EntityState>, bool) {
    let mut joined = borrowed;
    let mut own = own.into_iter().peekable();
    if !joined.is_empty() {
        while own.peek().is_some_and(|first| {
            first.state.is_none()
                && first.availability == irori_types::Availability::Available
                && first.context.origin == irori_types::Origin::System
        }) {
            own.next();
        }
        if let (Some(last), Some(first)) = (joined.last(), own.peek())
            && last.state == first.state
            && last.availability == first.availability
        {
            own.next();
        }
    }
    joined.extend(own);
    let extra = joined.len().saturating_sub(MAX_PAST_CHANGES);
    joined.drain(..extra);
    (joined, extra > 0)
}

/// The hours of an answer that can be shown or kept: within the stretch, with real numbers, one
/// for each hour, oldest first, and no more than an answer may hold.
pub(crate) fn checked_hours(
    hours: Vec<PastHour>,
    since: Timestamp,
    until: Timestamp,
) -> Vec<PastHour> {
    let mut hours: Vec<PastHour> = hours
        .into_iter()
        .filter(|hour| hour.start >= since && hour.start < until)
        .filter(|hour| {
            hour.value.is_finite()
                && hour.min.is_none_or(f64::is_finite)
                && hour.max.is_none_or(f64::is_finite)
        })
        .collect();
    hours.sort_by_key(|hour| hour.start);
    hours.dedup_by_key(|hour| hour.start);
    let extra = hours.len().saturating_sub(MAX_PAST_HOURS);
    hours.drain(..extra);
    hours
}

#[derive(Debug)]
struct Kept {
    at: Instant,
    since: Timestamp,
    until: Timestamp,
    /// Asked up to "now": Irori had no record of the entity yet.
    open: bool,
    past: Past,
}

/// What's kept between questions.
#[derive(Debug)]
pub(crate) struct PastCache {
    answers: Mutex<HashMap<(EntityId, bool), Kept>>,
    /// Where Irori's own record of an entity begins, once it has one: (changes, hours).
    began: Mutex<HashMap<(EntityId, bool), Timestamp>>,
    pub(crate) at_once: tokio::sync::Semaphore,
}

impl Default for PastCache {
    fn default() -> Self {
        Self {
            answers: Mutex::default(),
            began: Mutex::default(),
            at_once: tokio::sync::Semaphore::new(AT_ONCE),
        }
    }
}

impl PastCache {
    pub(crate) fn began(&self, entity_id: &EntityId, hourly: bool) -> Option<Timestamp> {
        self.began
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(entity_id.clone(), hourly))
            .copied()
    }

    /// Once there is a first row it stays the first, until retention deletes it, and then the
    /// one kept is only earlier than the truth: less is borrowed, never the same twice.
    /// An answer kept from before there was one asked up to "now", and Irori's own record began
    /// since: it's let go, so what the bridged system kept between its end and Irori's first row
    /// is asked for.
    pub(crate) fn note_began(&self, entity_id: &EntityId, hourly: bool, at: Timestamp) {
        let key = (entity_id.clone(), hourly);
        self.began
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone(), at);
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        if answers.get(&key).is_some_and(|kept| kept.open) {
            answers.remove(&key);
        }
    }

    /// The answer kept for this stretch, cut to it.
    pub(crate) fn get(
        &self,
        entity_id: &EntityId,
        hourly: bool,
        since: Timestamp,
        until: Timestamp,
    ) -> Option<Past> {
        let answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = answers.get(&(entity_id.clone(), hourly))?;
        let covers = kept.since <= since && (kept.open || kept.until >= until);
        if kept.at.elapsed() > KEPT_FOR || !covers {
            return None;
        }
        Some(Past {
            changes: kept
                .past
                .changes
                .iter()
                .filter(|change| change.at >= since && change.at < until)
                .cloned()
                .collect(),
            hours: kept
                .past
                .hours
                .iter()
                .filter(|hour| hour.start >= since && hour.start < until)
                .cloned()
                .collect(),
        })
    }

    pub(crate) fn put(
        &self,
        entity_id: &EntityId,
        hourly: bool,
        since: Timestamp,
        until: Timestamp,
        open: bool,
        past: Past,
    ) {
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        answers.retain(|_, kept| kept.at.elapsed() <= KEPT_FOR);
        while answers.len() >= KEPT_MOST {
            let Some(oldest) = answers
                .iter()
                .min_by_key(|(_, kept)| kept.at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            answers.remove(&oldest);
        }
        answers.insert(
            (entity_id.clone(), hourly),
            Kept {
                at: Instant::now(),
                since,
                until,
                open,
                past,
            },
        );
    }

    /// Which entity stands for which has changed, and with it where records begin.
    pub(crate) fn clear(&self) {
        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.began
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// The entity has left the home, or its record now begins earlier than it did.
    pub(crate) fn forget(&self, entity_id: &EntityId) {
        for hourly in [false, true] {
            let key = (entity_id.clone(), hourly);
            self.answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key);
            self.began
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use irori_types::{Availability, Context, Origin, State, SwitchState};

    use super::*;

    fn switch(on: bool, at: &str) -> EntityState {
        let at: Timestamp = at.parse().expect("a timestamp");
        EntityState {
            entity_id: EntityId::try_from("switch.kettle").expect("an id"),
            availability: Availability::Available,
            state: Some(State::Switch(SwitchState { on })),
            attributes: Default::default(),
            last_changed: at,
            last_updated: at,
            last_reported: at,
            context: Context {
                id: crate::context_id::new_context_id(at),
                parent_id: None,
                origin: Origin::System,
            },
        }
    }

    #[test]
    fn the_seam_is_not_a_change() {
        let borrowed = vec![
            switch(false, "2026-11-20T08:00:00Z"),
            switch(true, "2026-11-20T10:00:00Z"),
        ];
        // Irori kept the switch as it was added, with no value yet, then the bridge saying "on"
        // as it connected: the same as before.
        let mut added = switch(true, "2026-11-20T12:00:00Z");
        added.state = None;
        let own = vec![
            added,
            switch(true, "2026-11-20T12:00:00Z"),
            switch(false, "2026-11-20T13:00:00Z"),
        ];
        let (joined, cut) = join(borrowed, own);
        assert!(!cut);
        let ons: Vec<bool> = joined
            .iter()
            .map(|state| matches!(state.state, Some(State::Switch(SwitchState { on: true }))))
            .collect();
        assert_eq!(ons, [false, true, false]);
        assert_eq!(joined[1].last_updated.to_string(), "2026-11-20T10:00:00Z");
    }

    #[test]
    fn a_real_change_at_the_seam_is_kept() {
        let (joined, _) = join(
            vec![switch(false, "2026-11-20T08:00:00Z")],
            vec![switch(true, "2026-11-20T12:00:00Z")],
        );
        assert_eq!(joined.len(), 2);
    }

    #[test]
    fn a_device_that_said_it_didnt_know_is_kept_at_the_seam() {
        let mut unknown = switch(true, "2026-11-20T12:00:00Z");
        unknown.state = None;
        unknown.context.origin = Origin::Device {
            protocol: irori_types::ProtocolId::try_from("homeassistant").expect("an id"),
        };
        let (joined, _) = join(
            vec![switch(true, "2026-11-20T08:00:00Z")],
            vec![unknown, switch(true, "2026-11-20T12:05:00Z")],
        );
        let states: Vec<bool> = joined.iter().map(|state| state.state.is_some()).collect();
        assert_eq!(states, [true, false, true]);
    }

    #[test]
    fn the_joined_changes_are_the_newest_of_them() {
        let borrowed: Vec<EntityState> = (0..MAX_PAST_CHANGES)
            .map(|i| switch(i % 2 == 0, "2026-11-20T08:00:00Z"))
            .collect();
        let (joined, cut) = join(
            borrowed,
            vec![
                switch(false, "2026-11-20T12:00:00Z"),
                switch(true, "2026-11-20T13:00:00Z"),
            ],
        );
        assert!(cut);
        assert_eq!(joined.len(), MAX_PAST_CHANGES);
        assert_eq!(
            joined.last().map(|state| state.last_updated.to_string()),
            Some("2026-11-20T13:00:00Z".into())
        );
    }

    #[test]
    fn an_answer_asked_up_to_now_is_let_go_once_irori_records() {
        let cache = PastCache::default();
        let id = EntityId::try_from("switch.kettle").expect("an id");
        let at = |text: &str| text.parse::<Timestamp>().expect("a timestamp");
        let (since, until) = (at("2026-11-19T00:00:00Z"), at("2026-11-20T12:00:00Z"));
        cache.put(&id, false, since, until, true, Past::default());
        assert!(cache.get(&id, false, since, until).is_some());
        cache.note_began(&id, false, at("2026-11-20T12:30:00Z"));
        assert!(cache.get(&id, false, since, until).is_none());
    }

    #[test]
    fn a_kept_answer_is_cut_to_the_stretch_asked_for() {
        let cache = PastCache::default();
        let id = EntityId::try_from("switch.kettle").expect("an id");
        let at = |text: &str| text.parse::<Timestamp>().expect("a timestamp");
        let change = |text: &str| irori_protocol::PastChange {
            at: at(text),
            availability: Availability::Available,
            state: None,
        };
        cache.put(
            &id,
            false,
            at("2026-11-19T00:00:00Z"),
            at("2026-11-20T12:00:00Z"),
            false,
            Past {
                changes: vec![
                    change("2026-11-19T06:00:00Z"),
                    change("2026-11-20T06:00:00Z"),
                ],
                hours: Vec::new(),
            },
        );
        let cut = cache
            .get(
                &id,
                false,
                at("2026-11-20T00:00:00Z"),
                at("2026-11-20T12:00:00Z"),
            )
            .expect("covered");
        assert_eq!(cut.changes.len(), 1);
        // Further back than was asked: not covered, asked again.
        assert!(
            cache
                .get(
                    &id,
                    false,
                    at("2026-11-18T00:00:00Z"),
                    at("2026-11-20T12:00:00Z")
                )
                .is_none()
        );
        cache.forget(&id);
        assert!(
            cache
                .get(
                    &id,
                    false,
                    at("2026-11-20T00:00:00Z"),
                    at("2026-11-20T12:00:00Z")
                )
                .is_none()
        );
    }
}
