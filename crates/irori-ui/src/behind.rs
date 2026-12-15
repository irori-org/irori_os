//! What Irori lost by falling behind, in words (issue #97): the note over an entity's history
//! where it has holes, and the notice on Settings saying what was lost and when.
//!
//! Nothing here shows in a home that kept up: every view is `None` when there is nothing to
//! say.

use irori_types::Timestamp;
use leptos::prelude::*;

use crate::api::{FellBehind, Gap};

/// What's known of an entity's day besides its changes: where it has holes, and whether its
/// oldest changes were left out of the answer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Holes {
    pub gaps: Vec<Gap>,
    pub truncated: bool,
}

/// A count as a person reads it: `1,976`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The clock part of a time, to the minute, in UTC, as the history table and chart say it.
fn minute(at: Timestamp) -> String {
    let text = at.to_string();
    text.get(11..16).map(str::to_owned).unwrap_or(text)
}

/// The clock part of a time, to the minute, in this browser's time, as Automations says it.
/// UTC where there's no browser (the tests).
fn local_minute(at: Timestamp) -> String {
    #[cfg(target_arch = "wasm32")]
    {
        let ms = at.as_jiff().as_millisecond() as f64;
        let date = web_sys::js_sys::Date::new(&web_sys::wasm_bindgen::JsValue::from_f64(ms));
        format!("{:02}:{:02}", date.get_hours(), date.get_minutes())
    }
    #[cfg(not(target_arch = "wasm32"))]
    minute(at)
}

/// "at 14:02", or "between 14:02 and 14:05" for a spell that lasted past its minute.
fn when(from: Timestamp, to: Timestamp) -> String {
    when_by(from, to, minute)
}

fn when_by(from: Timestamp, to: Timestamp, minute: fn(Timestamp) -> String) -> String {
    let (start, end) = (minute(from), minute(to));
    if start == end {
        format!("at {start}")
    } else {
        format!("between {start} and {end}")
    }
}

/// The sentences over an entity's history: where it has holes, and what was left out.
pub fn hole_lines(holes: &Holes) -> Vec<String> {
    let mut lines: Vec<String> = holes
        .gaps
        .iter()
        .map(|gap| {
            format!(
                "Irori was overloaded {} and did not record up to {} {}. Changes from that time \
                 may be missing here.",
                when(gap.from, gap.to),
                grouped(gap.count),
                if gap.count == 1 { "change" } else { "changes" },
            )
        })
        .collect();
    if holes.truncated {
        lines.push(
            "This day has more changes than one view can show. Only the newest 2,000 are shown."
                .to_owned(),
        );
    }
    lines
}

/// The note over an entity's history, if there's anything to say.
pub fn hole_note(holes: &Holes) -> Option<AnyView> {
    let lines = hole_lines(holes);
    (!lines.is_empty()).then(|| {
        view! {
            <div class="settings-warning history-holes" role="note">
                {lines.into_iter().map(|line| view! { <p>{line}</p> }).collect_view()}
            </div>
        }
        .into_any()
    })
}

/// One spell, as the notice on Settings says it.
pub fn episode_line(episode: &FellBehind) -> String {
    let count = grouped(episode.count);
    let when = when_by(episode.from, episode.to, local_minute);
    match episode.lost.as_str() {
        "history" => format!(
            "{when}: up to {count} {} were not recorded in history. Charts of that period may be \
             incomplete.",
            if episode.count == 1 {
                "change"
            } else {
                "changes"
            }
        ),
        "automations" => format!(
            "{when}: an automation engine missed {count} events. A flow that waited for one of \
             them may not have run; see its near-misses."
        ),
        "reports" => format!(
            "{when}: {count} state {} from an extension arrived faster than Irori could process \
             them and were dropped.",
            if episode.count == 1 {
                "report"
            } else {
                "reports"
            }
        ),
        other => format!("{when}: {count} lost ({other})."),
    }
}

/// The notice at the top of Settings: what was lost in the last day because Irori fell
/// behind. Nothing when nothing was.
#[component]
pub fn Notice() -> impl IntoView {
    let live = expect_context::<crate::Live>();
    move || {
        let episodes = live
            .health
            .with(|health| health.as_ref().map(|h| h.fell_behind.clone()))
            .unwrap_or_default();
        (!episodes.is_empty()).then(|| {
            view! {
                <div class="banner fell-behind" role="status">
                    <strong>"Irori was overloaded in the last 24 hours and did not record some events."</strong>
                    <ul>
                        {episodes
                            .iter()
                            .rev()
                            .map(|episode| view! { <li>{episode_line(episode)}</li> })
                            .collect_view()}
                    </ul>
                    <p class="muted small">
                        "This is usually caused by a burst of changes, such as a large bridge \
                         starting. Shown until Irori restarts."
                    </p>
                </div>
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().expect("a valid timestamp")
    }

    #[test]
    fn counts_read_as_a_person_would_say_them() {
        assert_eq!(grouped(7), "7");
        assert_eq!(grouped(1976), "1,976");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }

    #[test]
    fn a_day_without_holes_says_nothing() {
        assert!(hole_lines(&Holes::default()).is_empty());
    }

    #[test]
    fn a_hole_says_when_and_how_much() {
        let holes = Holes {
            gaps: vec![Gap {
                from: at("2026-12-01T14:02:10Z"),
                to: at("2026-12-01T14:05:00Z"),
                count: 1976,
            }],
            truncated: true,
        };
        let lines = hole_lines(&holes);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("between 14:02 and 14:05"), "{}", lines[0]);
        assert!(lines[0].contains("up to 1,976 changes"), "{}", lines[0]);
        assert!(lines[1].contains("newest 2,000"));
    }

    #[test]
    fn each_kind_of_loss_has_its_own_words() {
        let episode = |lost: &str| FellBehind {
            lost: lost.to_owned(),
            from: at("2026-12-01T14:02:00Z"),
            to: at("2026-12-01T14:02:30Z"),
            count: 410,
        };
        assert!(episode_line(&episode("automations")).contains("may not have run"));
        assert!(episode_line(&episode("history")).starts_with("at 14:02: up to 410 changes"));
        assert!(episode_line(&episode("reports")).contains("dropped"));
        assert!(episode_line(&episode("something_new")).contains("something_new"));
    }
}
