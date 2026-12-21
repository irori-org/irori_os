//! When Irori fell behind and lost something on the way (issue #97).
//!
//! Under load, three things are let go rather than making the home wait: state changes the
//! recorder can't save, events an automation engine can't be sent, and state reports an
//! extension sends faster than the core takes them in. Each is counted and logged where it
//! happens; this is where they are kept as a person can be told about them: what was lost,
//! between when and when, and how much.
//!
//! Written only on those paths, never on the way of a change that arrives. Kept in memory: a
//! restart forgets the notice, not the hole it was about.

use std::collections::VecDeque;

use irori_types::Timestamp;
use jiff::SignedDuration;
use serde::Serialize;

/// Losses this close together are one spell: a burst that took a minute is one notice, not
/// sixty.
pub const TOGETHER: SignedDuration = SignedDuration::from_secs(60);

/// How many spells are kept. The oldest goes first.
pub const KEPT: usize = 20;

/// What was lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lost {
    /// State changes that weren't saved to history. A chart or a replay of that time is
    /// missing them for good.
    History,
    /// Events an automation engine wasn't sent. A flow waiting for one of them didn't fire.
    Automations,
    /// State reports an extension sent that the core couldn't take in. The home never saw
    /// them.
    Reports,
}

/// A stretch of time in which something was lost, and how much.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Spell {
    pub from: Timestamp,
    pub to: Timestamp,
    /// How many changes, events or reports.
    pub count: u64,
}

impl Spell {
    /// Whether a loss between `from` and `to` belongs to this spell.
    fn takes(&self, from: Timestamp, to: Timestamp) -> bool {
        from.as_jiff().duration_since(self.to.as_jiff()) <= TOGETHER
            && self.from.as_jiff().duration_since(to.as_jiff()) <= TOGETHER
    }

    fn widen(&mut self, from: Timestamp, to: Timestamp, count: u64) {
        self.from = self.from.min(from);
        self.to = self.to.max(to);
        self.count = self.count.saturating_add(count);
    }
}

/// Spells, oldest first, at most `kept` of them. A loss close to the newest joins it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Spells(VecDeque<Spell>);

impl Spells {
    pub fn note(&mut self, from: Timestamp, to: Timestamp, count: u64, kept: usize) {
        let (from, to) = (from.min(to), from.max(to));
        if let Some(last) = self.0.back_mut()
            && last.takes(from, to)
        {
            last.widen(from, to, count);
            return;
        }
        self.0.push_back(Spell { from, to, count });
        while self.0.len() > kept {
            self.0.pop_front();
        }
    }

    /// The spells that ended at or after `since`, oldest first.
    pub fn since(&self, since: Timestamp) -> impl Iterator<Item = &Spell> {
        self.0.iter().filter(move |spell| spell.to >= since)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A spell of one kind of loss, as the home page is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Episode {
    pub lost: Lost,
    #[serde(flatten)]
    pub spell: Spell,
}

/// Every kind of loss since this start.
#[derive(Debug, Default)]
pub(crate) struct Ledger {
    history: Spells,
    automations: Spells,
    reports: Spells,
}

impl Ledger {
    fn of(&mut self, lost: Lost) -> &mut Spells {
        match lost {
            Lost::History => &mut self.history,
            Lost::Automations => &mut self.automations,
            Lost::Reports => &mut self.reports,
        }
    }

    pub(crate) fn note(&mut self, lost: Lost, count: u64, from: Timestamp, to: Timestamp) {
        if count > 0 {
            self.of(lost).note(from, to, count, KEPT);
        }
    }

    /// Every spell that ended at or after `since`, oldest first.
    pub(crate) fn since(&self, since: Timestamp) -> Vec<Episode> {
        let mut episodes: Vec<Episode> = [
            (Lost::History, &self.history),
            (Lost::Automations, &self.automations),
            (Lost::Reports, &self.reports),
        ]
        .into_iter()
        .flat_map(|(lost, spells)| {
            spells.since(since).map(move |spell| Episode {
                lost,
                spell: *spell,
            })
        })
        .collect();
        episodes.sort_by_key(|episode| episode.spell.from);
        episodes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + seconds).expect("a valid timestamp")
    }

    #[test]
    fn losses_close_together_are_one_spell() {
        let mut spells = Spells::default();
        spells.note(at(0), at(0), 3, KEPT);
        spells.note(at(30), at(40), 2, KEPT);
        spells.note(at(95), at(95), 1, KEPT);
        assert_eq!(
            spells.since(at(-1)).copied().collect::<Vec<_>>(),
            [Spell {
                from: at(0),
                to: at(95),
                count: 6
            }]
        );
        // More than a minute after the last: a new spell.
        spells.note(at(200), at(200), 4, KEPT);
        assert_eq!(spells.since(at(-1)).count(), 2);
        assert_eq!(
            spells.since(at(150)).count(),
            1,
            "the older one ended before"
        );
    }

    #[test]
    fn only_the_newest_spells_are_kept() {
        let mut spells = Spells::default();
        for n in 0..5 {
            spells.note(at(n * 1000), at(n * 1000), 1, 3);
        }
        let kept: Vec<_> = spells.since(at(-1)).map(|spell| spell.from).collect();
        assert_eq!(kept, [at(2000), at(3000), at(4000)]);
    }

    #[test]
    fn the_ledger_lists_every_kind_oldest_first_and_ignores_nothing_lost() {
        let mut ledger = Ledger::default();
        ledger.note(Lost::Automations, 410, at(10), at(10));
        ledger.note(Lost::History, 3120, at(0), at(20));
        ledger.note(Lost::Reports, 0, at(5), at(5));
        let kinds: Vec<_> = ledger.since(at(-1)).iter().map(|e| e.lost).collect();
        assert_eq!(kinds, [Lost::History, Lost::Automations]);
    }
}
