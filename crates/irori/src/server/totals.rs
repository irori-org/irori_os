//! `GET /api/history/totals` (`docs/specs/api.md` §7.1): how much several counters changed, by
//! hour, day or month on the home's clock.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Extension, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use irori_types::{EntityId, StateClass, Timestamp};
use jiff::tz::TimeZone;
use jiff::{ToSpan as _, Zoned};
use serde::Serialize;

use super::{AppState, Reach, query_value, refused};

/// The most counters one answer has.
const MOST_ENTITIES: usize = 24;
/// The most periods one answer has: a year of hours, and some before it.
const MOST_PERIODS: usize = 9_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Per {
    Hour,
    Day,
    Month,
}

impl Per {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "hour" => Some(Self::Hour),
            "day" => Some(Self::Day),
            "month" => Some(Self::Month),
            _ => None,
        }
    }

    /// The start of the period `at` is in. Hours start on the hour in UTC, as they are recorded.
    fn start_of(self, at: &Zoned) -> Result<Zoned, jiff::Error> {
        match self {
            Self::Hour => {
                let seconds = at.timestamp().as_second();
                Ok(
                    jiff::Timestamp::from_second(seconds - seconds.rem_euclid(3_600))?
                        .to_zoned(at.time_zone().clone()),
                )
            }
            Self::Day => at.start_of_day(),
            Self::Month => at.first_of_month()?.start_of_day(),
        }
    }

    fn after(self, start: &Zoned) -> Result<Zoned, jiff::Error> {
        match self {
            Self::Hour => start.checked_add(1.hour()),
            // The next day's own start: where clocks change at midnight, a day later isn't it.
            Self::Day => start.date().tomorrow()?.to_zoned(start.time_zone().clone()),
            Self::Month => start
                .date()
                .checked_add(1.month())?
                .to_zoned(start.time_zone().clone()),
        }
    }
}

/// The starts of the periods from `since` until `until`, the first being the one `since` is in.
fn periods(
    per: Per,
    since: Timestamp,
    until: Timestamp,
    zone: &TimeZone,
) -> Result<Vec<Zoned>, String> {
    let text = |error: jiff::Error| error.to_string();
    let until = until.as_jiff();
    if until <= since.as_jiff() {
        return Err("`until` has to be after `since`".to_owned());
    }
    let mut next = per
        .start_of(&since.as_jiff().to_zoned(zone.clone()))
        .map_err(text)?;
    let mut starts = Vec::new();
    while next.timestamp() < until {
        if starts.len() == MOST_PERIODS {
            return Err(format!(
                "that is more than {MOST_PERIODS} periods: ask for a shorter time, or for longer \
                 periods with `per`"
            ));
        }
        let after = per.after(&next).map_err(text)?;
        starts.push(next);
        next = after;
    }
    Ok(starts)
}

/// Each period's sum, and how many hours are in it. A period with no hour has no sum.
fn sums(starts: &[Zoned], hours: &[(Timestamp, f64)]) -> (Vec<Option<f64>>, Vec<u32>) {
    let mut values = vec![None; starts.len()];
    let mut counted = vec![0; starts.len()];
    for (at, value) in hours {
        let after = starts.partition_point(|start| start.timestamp() <= at.as_jiff());
        let Some(period) = after.checked_sub(1) else {
            continue;
        };
        *values[period].get_or_insert(0.0) += value;
        counted[period] += 1;
    }
    (values, counted)
}

#[derive(Debug, Serialize)]
struct Totals {
    per: &'static str,
    /// The start of each period, on the home's clock.
    starts: Vec<String>,
    /// By entity, one value for each start. `null` is a period with no record.
    values: BTreeMap<EntityId, Vec<Option<f64>>>,
    /// By entity, how many hours each sum has. Only for days and months.
    #[serde(skip_serializing_if = "Option::is_none")]
    hours: Option<BTreeMap<EntityId, Vec<u32>>>,
}

pub(super) async fn totals(
    State(state): State<AppState>,
    Extension(reach): Extension<Reach>,
    RawQuery(query): RawQuery,
) -> Response {
    let wrong = |why: String| refused(StatusCode::UNPROCESSABLE_ENTITY, why);
    let given = |name: &str| query_value(query.as_deref(), name);
    let time = |name: &str| -> Result<Timestamp, String> {
        given(name)
            .ok_or_else(|| format!("give `{name}`, a time like 2026-01-01T00:00:00Z"))?
            .parse::<Timestamp>()
            .map_err(|error| format!("`{name}`: {error}"))
    };
    let (since, until) = match (time("since"), time("until")) {
        (Ok(since), Ok(until)) => (since, until),
        (Err(why), _) | (_, Err(why)) => return wrong(why),
    };
    let per_text = given("per").unwrap_or_else(|| "hour".to_owned());
    let Some(per) = Per::parse(&per_text) else {
        return wrong("`per` is `hour`, `day` or `month`".to_owned());
    };
    let mut entities: Vec<EntityId> = Vec::new();
    for id in given("entities")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        match id.parse::<EntityId>() {
            Ok(id) if entities.contains(&id) => {}
            Ok(id) => entities.push(id),
            Err(why) => return wrong(format!("`{id}`: {why}")),
        }
    }
    if entities.is_empty() {
        return wrong("name the counters, as entities=sensor.solar,sensor.grid".to_owned());
    }
    if entities.len() > MOST_ENTITIES {
        return wrong(format!("at most {MOST_ENTITIES} entities in one request"));
    }
    for id in &entities {
        // Checked as the person looking: a sensor in a room that isn't theirs isn't there.
        let Some(entity) = state.0.core.seen(&reach).entity(id) else {
            return refused(StatusCode::NOT_FOUND, format!("there is no entity `{id}`"));
        };
        if !counts(&entity) {
            return wrong(format!(
                "`{id}` is not a counter: only a sensor with the state class `total` or \
                 `total_increasing` has totals"
            ));
        }
    }
    let zone = home_zone(&state);
    let starts = match periods(per, since, until, &zone) {
        Ok(starts) => starts,
        Err(why) => return wrong(why),
    };
    let from = starts
        .first()
        .map_or(since, |start| Timestamp::from_jiff(start.timestamp()));
    let mut values = BTreeMap::new();
    let mut hours = BTreeMap::new();
    for (id, counted) in counted(&state, entities, from, until).await {
        let (sums, held) = sums(&starts, &counted);
        values.insert(id.clone(), sums);
        hours.insert(id, held);
    }
    Json(Totals {
        per: match per {
            Per::Hour => "hour",
            Per::Day => "day",
            Per::Month => "month",
        },
        starts: starts
            .iter()
            .map(|start| start.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string())
            .collect(),
        values,
        hours: (per != Per::Hour).then_some(hours),
    })
    .into_response()
}

fn counts(entity: &irori_types::Entity) -> bool {
    matches!(
        crate::history::class_of(entity),
        Some(StateClass::Total | StateClass::TotalIncreasing)
    )
}

fn home_zone(state: &AppState) -> TimeZone {
    state
        .0
        .core
        .place()
        .time_zone
        .as_ref()
        .and_then(|zone| TimeZone::get(zone.as_str()).ok())
        .unwrap_or_else(TimeZone::system)
}

/// Each counter's hours from `since` until `until`, with what stood for it before it took over
/// from another device, and what the system its protocol bridges kept from before Irori: as
/// `entity_summary` puts an entity's hours together.
async fn counted(
    state: &AppState,
    entities: Vec<EntityId>,
    since: Timestamp,
    until: Timestamp,
) -> Vec<(EntityId, Vec<(Timestamp, f64)>)> {
    let history = &state.0.history;
    let core = &state.0.core;
    let own = history.counted(entities.clone(), since, until);
    let mut all = Vec::new();
    for (index, id) in entities.into_iter().enumerate() {
        let mut hours = own.get(index).cloned().unwrap_or_default();
        for (earlier, handover) in core.took_over_from(&id) {
            hours.retain(|(at, _)| !handover.spans(*at));
            hours.extend(
                history
                    .counted(vec![earlier], since, until)
                    .into_iter()
                    .flatten()
                    .filter(|(at, _)| handover.spans(*at)),
            );
            hours.sort_by_key(|(at, _)| *at);
        }
        if core.lends_history(&id)
            && let Some(past) = core.past_hours(&id, since).await
        {
            let first = hours.first().map(|(at, _)| *at);
            let mut joined: Vec<(Timestamp, f64)> = past
                .hours
                .into_iter()
                .filter(|hour| hour.start < until && first.is_none_or(|first| hour.start < first))
                .map(|hour| (hour.start, hour.value))
                .collect();
            joined.append(&mut hours);
            hours = joined;
        }
        all.push((id, hours));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().expect("a valid timestamp")
    }

    fn zone(name: &str) -> TimeZone {
        TimeZone::get(name).expect("a known zone")
    }

    #[test]
    fn a_day_when_the_clock_changes_has_its_own_number_of_hours() {
        let brussels = zone("Europe/Brussels");
        let days = periods(
            Per::Day,
            at("2026-03-28T12:00:00Z"),
            at("2026-03-31T00:00:00Z"),
            &brussels,
        )
        .expect("four days");
        let starts: Vec<String> = days.iter().map(|day| day.timestamp().to_string()).collect();
        assert_eq!(
            starts,
            [
                "2026-03-27T23:00:00Z",
                "2026-03-28T23:00:00Z",
                "2026-03-29T22:00:00Z",
                "2026-03-30T22:00:00Z"
            ]
        );
        let hours: Vec<(Timestamp, f64)> = periods(
            Per::Hour,
            at("2026-03-28T23:00:00Z"),
            at("2026-03-29T22:00:00Z"),
            &brussels,
        )
        .expect("the hours of the short day")
        .iter()
        .map(|hour| (Timestamp::from_jiff(hour.timestamp()), 1.0))
        .collect();
        let (values, counted) = sums(&days, &hours);
        assert_eq!(values, [None, Some(23.0), None, None]);
        assert_eq!(counted, [0, 23, 0, 0]);
    }

    #[test]
    fn months_start_on_the_first_and_too_many_periods_are_refused() {
        let tokyo = zone("Asia/Tokyo");
        let months = periods(
            Per::Month,
            at("2026-01-31T14:59:00Z"),
            at("2026-03-01T00:00:00Z"),
            &tokyo,
        )
        .expect("three months");
        let starts: Vec<String> = months
            .iter()
            .map(|start| start.date().to_string())
            .collect();
        assert_eq!(starts, ["2026-01-01", "2026-02-01", "2026-03-01"]);

        let year = periods(
            Per::Hour,
            at("2023-12-24T15:00:00Z"),
            at("2024-12-31T15:00:00Z"),
            &tokyo,
        )
        .expect("a leap year and the week before it");
        assert_eq!(year.len(), (366 + 7) * 24);
        let why = periods(
            Per::Hour,
            at("2023-01-01T00:00:00Z"),
            at("2024-12-31T00:00:00Z"),
            &tokyo,
        )
        .expect_err("two years of hours");
        assert!(why.contains("9000"), "{why}");
        assert!(
            periods(
                Per::Day,
                at("2026-01-02T00:00:00Z"),
                at("2026-01-02T00:00:00Z"),
                &tokyo
            )
            .is_err()
        );
    }
}
