//! A Matter switch (cluster 0x003B), the buttons of a remote or a wall switch, as an `event`
//! entity. A press arrives as a node event, not an attribute, so the entity has no state of its
//! own to read: each press is reported as it comes (`lib`). Which presses a switch can report
//! follows Home Assistant's Matter integration (`homeassistant/components/matter/event.py`,
//! Apache-2.0), from the switch's FeatureMap, so a flow brought over from Home Assistant names
//! the same ones.

use serde_json::Value;

use crate::model::{Node, cluster};

/// Switch's FeatureMap.
const FEATURE_MAP: u32 = 0xFFFC;
/// Switch's MultiPressMax: the most presses in a row it counts.
const MULTI_PRESS_MAX: u32 = 2;

// FeatureMap's bits.
const LATCHING: u64 = 0x01;
const MOMENTARY: u64 = 0x02;
const RELEASE: u64 = 0x04;
const LONG_PRESS: u64 = 0x08;
const MULTI_PRESS: u64 = 0x10;

/// Switch's events by id, in Home Assistant's words.
const EVENTS: &[(u32, &str)] = &[
    (0, "switch_latched"),
    (1, "initial_press"),
    (2, "long_press"),
    (3, "short_release"),
    (4, "long_release"),
    (5, "multi_press_ongoing"),
    (6, "multi_press_complete"),
];

/// MultiPressComplete: said as `multi_press_<n>`, from how many presses it counted.
const MULTI_PRESS_COMPLETE: u32 = 6;

/// Home Assistant counts at most this many presses in a row.
const MOST_PRESSES: u64 = 8;

/// What the switch on `endpoint` can report happening, or `None` when its features aren't
/// known or give it nothing to report.
///
/// - A latching switch reports `switch_latched` only.
/// - One that counts presses reports `multi_press_1` up to its MultiPressMax (2 when it doesn't
///   say, at most 8), and not each press on its own: `multi_press_ongoing` is left out, as
///   many switches don't send it.
/// - Any other momentary switch reports `initial_press`, and `short_release` if it says when
///   it's let go.
/// - A momentary switch that tells a long press adds `long_press` and `long_release`.
pub fn event_types(node: &Node, endpoint: u16) -> Option<Vec<String>> {
    let features = node
        .value(endpoint, cluster::SWITCH, FEATURE_MAP)?
        .as_u64()?;
    let mut types = Vec::new();
    if features & LATCHING != 0 {
        types.push("switch_latched".to_owned());
    } else if features & MULTI_PRESS != 0 {
        let most = node
            .value(endpoint, cluster::SWITCH, MULTI_PRESS_MAX)
            .and_then(Value::as_u64)
            .filter(|&most| most > 0)
            .unwrap_or(2)
            .min(MOST_PRESSES);
        types.extend((1..=most).map(|presses| format!("multi_press_{presses}")));
    } else if features & MOMENTARY != 0 {
        types.push("initial_press".to_owned());
        if features & RELEASE != 0 {
            types.push("short_release".to_owned());
        }
    }
    if features & LATCHING == 0 && features & LONG_PRESS != 0 {
        types.push("long_press".to_owned());
        types.push("long_release".to_owned());
    }
    (!types.is_empty()).then_some(types)
}

/// What a Switch event says happened, if it's one of `types`: a switch's event it doesn't say it
/// can send (some remotes do) is left out, as Home Assistant leaves it out. `data` is the event's
/// fields; MultiPressComplete's `totalNumberOfPressesCounted` says how many presses.
pub fn event_type(event: u32, data: Option<&Value>, types: &[String]) -> Option<String> {
    let happened = if event == MULTI_PRESS_COMPLETE {
        let presses = data
            .and_then(|data| data.get("totalNumberOfPressesCounted"))
            .and_then(Value::as_u64)
            .unwrap_or(1);
        format!("multi_press_{presses}")
    } else {
        let (_, name) = EVENTS.iter().find(|(id, _)| *id == event)?;
        (*name).to_owned()
    };
    types.contains(&happened).then_some(happened)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::Path;

    /// A node with a switch on endpoint 1 that has `features`, and `most` as its MultiPressMax.
    fn switch(features: u64, most: Option<u64>) -> Node {
        let mut node = Node::from_json(&json!({"node_id": 1, "available": true, "attributes": {}}))
            .expect("a node");
        node.set(Path::new(1, cluster::SWITCH, FEATURE_MAP), json!(features));
        if let Some(most) = most {
            node.set(Path::new(1, cluster::SWITCH, MULTI_PRESS_MAX), json!(most));
        }
        node
    }

    fn types(features: u64, most: Option<u64>) -> Option<Vec<String>> {
        event_types(&switch(features, most), 1)
    }

    #[test]
    fn what_a_switch_can_report_follows_its_features() {
        let words = |list: &[&str]| Some(list.iter().map(|w| (*w).to_owned()).collect());
        assert_eq!(types(LATCHING, None), words(&["switch_latched"]));
        // A latching switch has no long press to tell, whatever its bits say.
        assert_eq!(
            types(LATCHING | LONG_PRESS, None),
            words(&["switch_latched"])
        );
        assert_eq!(types(MOMENTARY, None), words(&["initial_press"]));
        assert_eq!(
            types(MOMENTARY | RELEASE | LONG_PRESS, None),
            words(&[
                "initial_press",
                "short_release",
                "long_press",
                "long_release"
            ])
        );
        assert_eq!(
            types(MOMENTARY | RELEASE | MULTI_PRESS, Some(3)),
            words(&["multi_press_1", "multi_press_2", "multi_press_3"])
        );
        // No MultiPressMax, or 0, is 2; more than 8 is 8.
        assert_eq!(
            types(MOMENTARY | MULTI_PRESS, None),
            words(&["multi_press_1", "multi_press_2"])
        );
        assert_eq!(
            types(MOMENTARY | MULTI_PRESS, Some(0)),
            words(&["multi_press_1", "multi_press_2"])
        );
        assert_eq!(
            types(MOMENTARY | MULTI_PRESS, Some(20)).map(|t| t.len()),
            Some(8)
        );
        assert_eq!(types(0, None), None, "nothing to report");
        let unknown = Node::from_json(&json!({"node_id": 1, "available": true, "attributes": {}}))
            .expect("a node");
        assert_eq!(event_types(&unknown, 1), None, "features not known");
    }

    #[test]
    fn a_switch_event_is_said_as_one_of_what_it_can_report() {
        let held = types(MOMENTARY | RELEASE | LONG_PRESS, None).expect("types");
        assert_eq!(event_type(1, None, &held).as_deref(), Some("initial_press"));
        assert_eq!(event_type(3, None, &held).as_deref(), Some("short_release"));
        assert_eq!(event_type(2, None, &held).as_deref(), Some("long_press"));
        assert_eq!(event_type(4, None, &held).as_deref(), Some("long_release"));
        assert_eq!(event_type(9, None, &held), None, "not a Switch event");
        assert_eq!(event_type(6, None, &held), None, "not one it says it sends");

        let counted = types(MOMENTARY | RELEASE | MULTI_PRESS, Some(3)).expect("types");
        let twice = json!({"previousPosition": 1, "totalNumberOfPressesCounted": 2});
        assert_eq!(
            event_type(6, Some(&twice), &counted).as_deref(),
            Some("multi_press_2")
        );
        assert_eq!(
            event_type(6, None, &counted).as_deref(),
            Some("multi_press_1"),
            "a count left out is one press"
        );
        let five = json!({"totalNumberOfPressesCounted": 5});
        assert_eq!(
            event_type(6, Some(&five), &counted),
            None,
            "more than it counts"
        );
        assert_eq!(
            event_type(1, None, &counted),
            None,
            "said by its count instead"
        );
    }
}
