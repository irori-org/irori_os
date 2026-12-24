//! Home Assistant's `repeat` as steps that go round a circle (`docs/specs/flows.md` §2.3.1).
//!
//! A `set` counts the rounds, the steps follow it, and a `gate` sends the run back to it or on.
//! In the same flow, rather than in another one that a `run` step repeats, so that a `stop`
//! inside ends the whole run and variables carry on, as in Home Assistant.

use irori_flows::engine::MAX_STEPS;
use serde_json::{Value, json};

use super::template::Ty;
use super::{Build, items, number, templated, unknown_key};

/// Whether `name` is one a repeat counts its rounds in.
pub(super) fn is_counter(name: &str) -> bool {
    ["repeat_", "times_"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

impl Build<'_, '_> {
    /// `repeat` with `count`, `while` or `until`, after `tails`.
    pub(super) fn repeat(&mut self, action: &Value, mut tails: Vec<String>) -> Vec<String> {
        let repeat = &action["repeat"];
        let kind = ["count", "while", "until"]
            .into_iter()
            .find(|key| repeat.get(key).is_some_and(|v| !v.is_null()));
        if repeat.get("for_each").is_some() {
            self.miss(
                "a `repeat` over a list (`for_each`), which this import does not support yet",
            );
        } else if kind.is_none() {
            self.miss("a `repeat` with no `count`, `while` or `until`");
        }
        if let Some(extra) =
            unknown_key(repeat, &["count", "while", "until", "for_each", "sequence"])
        {
            self.miss(format!("a `repeat` with `{extra}`"));
        }
        self.loops += 1;
        let n = self.loops;
        let round = format!("repeat_{n}");

        // How many times, when that is known before it starts.
        let mut times = None;
        let mut most = None;
        if kind == Some("count") {
            let count = &repeat["count"];
            if let Value::String(text) = count
                && templated(count)
            {
                if let Some(expr) = self.number_template(text) {
                    // Home Assistant works it out once, before the first round.
                    let name = format!("times_{n}");
                    let id = self.add(
                        "times",
                        json!({ "type": "set", "name": name, "expr": expr }),
                    );
                    self.wire(&tails, &id);
                    tails = vec![id];
                    most = Some(format!("var('{round}') <= var('{name}')"));
                }
            } else {
                match number(count).filter(|n| *n >= 0.0 && n.fract() == 0.0) {
                    Some(0.0) => return tails,
                    Some(n) => times = Some(n),
                    None => self.miss(format!("a `repeat` with a `count` of {count}")),
                }
            }
        }

        let start = self.add(
            "start",
            json!({ "type": "set", "name": round, "expr": "0" }),
        );
        self.wire(&tails, &start);
        let before = std::mem::take(&mut self.cost);
        let head = self.add(
            "round",
            json!({ "type": "set", "name": round, "expr": format!("var('{round}') + 1") }),
        );
        self.wire(&[start], &head);
        self.repeats.push(round.clone());
        let mut out = Vec::new();
        let mut inside = vec![head.clone()];
        // Checked before each round, the first too.
        let first = match (kind, most) {
            (Some("while"), _) => Some(self.all_of(items(repeat, &["while"]))),
            (_, Some(expr)) => Some(Some(json!({ "type": "expr", "expr": expr }))),
            _ => None,
        };
        let checked_first = first.is_some();
        if let Some(condition) = first {
            let gate = self.add("again", json!({ "type": "gate", "condition": condition }));
            self.wire(&inside, &gate);
            inside = vec![format!("{gate}:yes")];
            out.push(format!("{gate}:no"));
        }
        let ends = self.block(items(repeat, &["sequence"]), inside);
        if checked_first {
            self.wire(&ends, &head);
        } else {
            // Checked after each round.
            let (condition, back, on) = match kind {
                Some("until") => (self.all_of(items(repeat, &["until"])), "no", "yes"),
                _ => (
                    Some(json!({
                        "type": "expr",
                        "expr": format!("var('{round}') < {}", times.unwrap_or(1.0)),
                    })),
                    "yes",
                    "no",
                ),
            };
            // Steps that always stop never get here.
            if !ends.is_empty() {
                let gate = self.add("again", json!({ "type": "gate", "condition": condition }));
                self.wire(&ends, &gate);
                self.wire(&[format!("{gate}:{back}")], &head);
                out.push(format!("{gate}:{on}"));
            }
        }
        self.repeats.pop();
        let each = self.cost.max(1);
        let left = (MAX_STEPS as usize).saturating_sub(before);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a whole number, not below 0; one too large stays the largest"
        )]
        let rounds = times.map(|times| times as usize);
        if rounds.is_none() && kind.is_some() {
            self.note(format!(
                "it repeats steps an unknown number of times: a run in Irori takes at most \
                 {MAX_STEPS} steps, so it ends with an error after about {} rounds",
                left / each
            ));
        }
        self.cost = before.saturating_add(each.saturating_mul(rounds.unwrap_or(1)));
        out
    }

    /// A template that gives a number, or `None` with why said.
    fn number_template(&mut self, text: &str) -> Option<String> {
        let (expr, ty) = self.typed(text)?;
        if ty != Ty::Num {
            self.miss(format!(
                "a `repeat` whose `count` is `{text}`, not a number"
            ));
            return None;
        }
        Some(expr)
    }
}
