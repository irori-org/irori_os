//! What Irori knows of each kind of PetKit device, and what it reads from a device's details.
//!
//! Every field is optional: PetKit documents none of this, devices leave fields out, and one
//! missing or odd field mustn't lose the rest.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cloud::{number, text};

/// A kind of device Irori has entities for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Fresh Element Mini (Pro): one hopper, fed in grams, 5 to 50 at a time.
    FeederMini,
    /// A self-cleaning litter box.
    Litter(LitterModel),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LitterModel {
    /// Pura X: a deodorant spray, measured as a level.
    PuraX,
    /// Pura Max and Pura Max 2: an N50 odour eliminator, measured in days.
    PuraMax,
    /// The newer ones (Purobot): their purifier is measured in days.
    Purobot,
}

impl Family {
    pub fn of(device_type: &str) -> Option<Self> {
        Some(match device_type {
            "feedermini" => Family::FeederMini,
            "t3" => Family::Litter(LitterModel::PuraX),
            "t4" => Family::Litter(LitterModel::PuraMax),
            "t5" | "t6" | "t7" => Family::Litter(LitterModel::Purobot),
            _ => return None,
        })
    }
}

/// PetKit's model name for a kind of device, for the device's page.
pub fn readable(device_type: &str) -> &str {
    match device_type {
        "feedermini" => "Fresh Element Mini",
        "feeder" => "Fresh Element",
        "d3" => "Fresh Element Infinity",
        "d4" => "Fresh Element Solo",
        "d4s" => "Fresh Element Gemini",
        "d4h" => "YumShare Solo",
        "d4sh" => "YumShare Dual-hopper",
        "t3" => "Pura X",
        "t4" => "Pura Max",
        "t5" => "Purobot Ultra",
        "t6" => "Purobot Max Pro",
        "t7" => "Purobot Crystal Duo",
        "w5" | "ctw3" | "w7h" => "Eversweet fountain",
        "k2" | "k3" => "Air purifier",
        other => other,
    }
}

/// What a litter box is doing.
pub const LITTER_STATUSES: &[&str] = &[
    "idle",
    "cleaning",
    "dumping",
    "deodorizing",
    "resetting",
    "levelling",
    "calibrating",
    "maintenance",
    "paused",
    "busy",
];

/// Everything read from a device's details, merged into one per device and kept across restarts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    /// PetKit says the device is offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<f64>,
    /// What's wrong, in PetKit's words; empty when nothing is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,

    // Feeders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub food_low: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fed_today: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_today: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desiccant_days: Option<f64>,

    // Litter boxes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// PetKit's number for what the box is doing (`workState.workMode`), while it's doing
    /// something: pausing, resuming or stopping it names this. Stale while `status` is idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_mode: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub litter_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub litter_kg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub litter_low: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin_full: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_today: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deodorant_days: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deodorant_percent: Option<f64>,
}

impl Reading {
    /// Reads a device's details.
    pub fn from_detail(family: Family, detail: &Value) -> Self {
        let empty = Value::Null;
        let state = detail.get("state").unwrap_or(&empty);
        let get = |key: &str| state.get(key).and_then(number);
        let flag = |key: &str| state.get(key).and_then(truth);
        let mut reading = Reading {
            firmware: detail.get("firmware").and_then(|firmware| match firmware {
                Value::String(_) => text(detail, "firmware"),
                other => number(other).map(|n| n.to_string()),
            }),
            // `pim` is 0 while PetKit can't reach it.
            online: get("pim").map(|pim| pim != 0.0),
            signal: state
                .get("wifi")
                .and_then(|wifi| wifi.get("rsq"))
                .and_then(number)
                .filter(|dbm| *dbm < 0.0),
            error: Some(error_of(state)),
            ..Reading::default()
        };
        match family {
            Family::FeederMini => {
                // `food` is 0 when the hopper's sensor sees too little left.
                reading.food_low = get("food").map(|food| food == 0.0);
                reading.desiccant_days = get("desiccantLeftDays");
                if let Some(feed) = state.get("feedState") {
                    reading.fed_today = feed.get("realAmountTotal").and_then(number);
                    reading.planned_today = feed.get("planAmountTotal").and_then(number);
                }
            }
            Family::Litter(model) => {
                let (status, work_mode) = litter_status(state);
                reading.status = Some(status);
                reading.work_mode = work_mode;
                reading.litter_percent = get("sandPercent");
                // Grams, shown in kilograms.
                reading.litter_kg = get("sandWeight").map(|grams| (grams / 100.0).round() / 10.0);
                reading.litter_low = flag("sandLack");
                reading.bin_full = flag("boxFull");
                reading.used_today = get("usedTimes");
                match model {
                    LitterModel::PuraX => reading.deodorant_percent = get("liquid"),
                    LitterModel::PuraMax => reading.deodorant_days = get("deodorantLeftDays"),
                    LitterModel::Purobot => {
                        reading.deodorant_days =
                            get("purificationLeftDays").or_else(|| get("deodorantLeftDays"));
                    }
                }
            }
        }
        reading
    }

    /// Takes what `newer` knows, keeping what it doesn't say.
    pub fn merge(&mut self, newer: Reading) {
        macro_rules! take {
            ($($field:ident),*) => {
                $(if newer.$field.is_some() { self.$field = newer.$field; })*
            };
        }
        take!(
            firmware,
            online,
            signal,
            error,
            food_low,
            fed_today,
            planned_today,
            desiccant_days,
            status,
            work_mode,
            litter_percent,
            litter_kg,
            litter_low,
            bin_full,
            used_today,
            deodorant_days,
            deodorant_percent
        );
    }
}

/// `true`, `1` or `"1"`.
fn truth(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(on) => Some(*on),
        other => number(other).map(|n| n != 0.0),
    }
}

/// What PetKit says is wrong, or "" when nothing is.
fn error_of(state: &Value) -> String {
    let code = state
        .get("errorCode")
        .map_or(String::new(), |code| match code {
            Value::String(code) => code.trim().to_owned(),
            Value::Number(code) if code.as_f64() != Some(0.0) => code.to_string(),
            _ => String::new(),
        });
    if code.is_empty() || code == "0" {
        return String::new();
    }
    let message = text(state, "errorMsg").or_else(|| text(state, "errorDetail"));
    message.unwrap_or(code).chars().take(200).collect()
}

/// What a litter box's `workState` says it's doing, and its mode number; no `workState` is idle.
/// `workProcess` is two digits: a tens digit of 2 or 4 means the work is paused.
fn litter_status(state: &Value) -> (String, Option<i64>) {
    let Some(work) = state.get("workState").filter(|work| !work.is_null()) else {
        return ("idle".into(), None);
    };
    // Whole numbers only: a fraction isn't a mode.
    let whole = |key: &str| {
        work.get(key)
            .and_then(number)
            .filter(|value| value.fract() == 0.0)
            .map(|value| value as i64)
    };
    let mode = whole("workMode");
    let paused = whole("workProcess").is_some_and(|process| matches!(process / 10, 2 | 4));
    if paused && mode.is_some() {
        return ("paused".into(), mode);
    }
    let status = match mode {
        Some(0) => "cleaning",
        Some(1) => "dumping",
        Some(2) => "deodorizing",
        Some(3) => "resetting",
        Some(4) => "levelling",
        Some(5) => "calibrating",
        Some(9) => "maintenance",
        _ => "busy",
    };
    (status.into(), mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_feeder_reads_its_food_desiccant_and_today() {
        let detail = json!({
            "firmware": 1.406,
            "state": {
                "pim": 1, "food": 0, "desiccantLeftDays": 12,
                "errorCode": "", "wifi": { "rsq": -61 },
                "feedState": { "realAmountTotal": 30, "planAmountTotal": 40 }
            }
        });
        let reading = Reading::from_detail(Family::FeederMini, &detail);
        assert_eq!(reading.firmware.as_deref(), Some("1.406"));
        assert_eq!(reading.online, Some(true));
        assert_eq!(reading.food_low, Some(true));
        assert_eq!(reading.desiccant_days, Some(12.0));
        assert_eq!(
            (reading.fed_today, reading.planned_today),
            (Some(30.0), Some(40.0))
        );
        assert_eq!(reading.signal, Some(-61.0));
        assert_eq!(reading.error.as_deref(), Some(""));
    }

    #[test]
    fn a_litter_box_reads_its_litter_bin_and_what_it_is_doing() {
        let detail = json!({
            "state": {
                "sandPercent": 64, "sandWeight": 7260, "sandLack": false, "boxFull": 1,
                "usedTimes": "3", "deodorantLeftDays": 20,
                "workState": { "workMode": 0, "workProcess": 10 },
                "errorCode": "full", "errorMsg": "Waste bin full"
            }
        });
        let reading = Reading::from_detail(Family::Litter(LitterModel::PuraMax), &detail);
        assert_eq!(reading.litter_percent, Some(64.0));
        assert_eq!(reading.litter_kg, Some(7.3));
        assert_eq!(
            (reading.litter_low, reading.bin_full),
            (Some(false), Some(true))
        );
        assert_eq!(reading.used_today, Some(3.0));
        assert_eq!(reading.deodorant_days, Some(20.0));
        assert_eq!(reading.status.as_deref(), Some("cleaning"));
        assert_eq!(reading.error.as_deref(), Some("Waste bin full"));
        assert_eq!(reading.online, None, "no pim: not known to be offline");

        let idle = Reading::from_detail(
            Family::Litter(LitterModel::PuraX),
            &json!({ "state": { "liquid": 80 } }),
        );
        assert_eq!(idle.status.as_deref(), Some("idle"));
        assert_eq!(idle.deodorant_percent, Some(80.0));
        assert!(LITTER_STATUSES.contains(&"busy"));
        assert_eq!(reading.work_mode, Some(0));
    }

    #[test]
    fn a_paused_litter_box_says_so_and_keeps_its_mode() {
        for process in [21, 22, 41] {
            let paused = Reading::from_detail(
                Family::Litter(LitterModel::PuraX),
                &json!({ "state": { "workState": { "workMode": 1, "workProcess": process } } }),
            );
            assert_eq!(paused.status.as_deref(), Some("paused"), "{process}");
            assert_eq!(paused.work_mode, Some(1));
        }
        assert!(LITTER_STATUSES.contains(&"paused"));
    }

    #[test]
    fn odd_or_missing_fields_lose_only_themselves() {
        let reading = Reading::from_detail(
            Family::FeederMini,
            &json!({ "state": { "food": "lots", "desiccantLeftDays": 3, "wifi": null } }),
        );
        assert_eq!(reading.food_low, None);
        assert_eq!(reading.desiccant_days, Some(3.0));
        let mut kept = Reading {
            food_low: Some(false),
            ..Reading::default()
        };
        kept.merge(reading);
        assert_eq!(kept.food_low, Some(false));
        assert_eq!(kept.desiccant_days, Some(3.0));
    }

    #[test]
    fn only_known_kinds_have_a_family() {
        assert_eq!(Family::of("feedermini"), Some(Family::FeederMini));
        assert_eq!(Family::of("t4"), Some(Family::Litter(LitterModel::PuraMax)));
        assert_eq!(Family::of("d4s"), None);
        assert_eq!(readable("t3"), "Pura X");
    }
}
