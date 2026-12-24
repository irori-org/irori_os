//! Bringing over the hourly statistics a bridged system kept from before Irori
//! (`docs/specs/api.md` §3, `docs/specs/protocols.md` §5.7), so that a home's energy totals
//! don't end when Home Assistant is retired.
//!
//! What a bridge lends is otherwise read each time and never stored. Here the owner chooses the
//! sensors whose hours Irori keeps as its own. One sensor per request: a page shows how far it
//! is, and one that fails says nothing about the others.
//!
//! The hours are read newest first and each stretch is written as it's read, so whatever stops
//! an import leaves Irori's record with no hole in it, and asking again goes on from there.

use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use irori_core::Core;
use irori_types::{
    Capabilities, DeviceId, EntityId, ExtensionId, Name, SensorClass, StateClass, Timestamp,
};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

use super::{AppState, refused, trail};
use crate::history::class_of;

/// How much is read in one question, so that a slow recorder still answers within the core's
/// limit ([`irori_core::PAST_TIMEOUT`]).
const STRETCH_DAYS: i64 = 90;
/// Two years with nothing in them are taken as the start of what the system kept. A sensor may
/// well have been away for months.
const EMPTY_DAYS: i64 = 2 * 366;
/// How far back is ever looked. Home Assistant has kept statistics since 2021.
const FURTHEST_DAYS: i64 = 20 * 366;

/// The address, as the router and the activity log's table have it.
const PATTERN: &str = "/api/extensions/{id}/history";

/// A sensor whose hours the extension can bring over.
#[derive(Debug, Serialize)]
struct Importable {
    entity_id: EntityId,
    name: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_id: Option<DeviceId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_class: Option<SensorClass>,
    state_class: StateClass,
    #[serde(skip_serializing_if = "Option::is_none")]
    unit: Option<String>,
    /// Where Irori's own hours of it begin. Absent when it has none yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<Timestamp>,
}

#[derive(Debug, Serialize)]
struct ImportableView {
    entities: Vec<Importable>,
    /// How many days hours are kept, so an import goes no further back. Absent when they're
    /// kept for good.
    #[serde(skip_serializing_if = "Option::is_none")]
    kept_days: Option<u32>,
}

/// `GET /api/extensions/{id}/history`: the home's sensors whose hourly statistics from before
/// Irori this extension can bring over. Empty for one that keeps none, or isn't running.
pub(super) async fn list(State(state): State<AppState>, Path(id): Path<ExtensionId>) -> Response {
    let core = &state.0.core;
    if !core.extensions().contains_key(&id) {
        return no_extension(&id);
    }
    let entities = core
        .entities()
        .into_iter()
        .filter_map(|entity| {
            let state_class = class_of(&entity)?;
            let Capabilities::Sensor(sensor) = &entity.capabilities else {
                return None;
            };
            if core.history_lender(&entity.id)? != id
                || !core.lends_hours_of(&entity.id, state_class)
            {
                return None;
            }
            Some(Importable {
                since: core.own_began(&entity.id, true),
                device_class: sensor.device_class,
                unit: sensor.unit.clone(),
                state_class,
                name: entity.name,
                device_id: entity.device_id,
                entity_id: entity.id,
            })
        })
        .collect();
    Json(ImportableView {
        entities,
        kept_days: state.0.config.recorder().await.summary_days,
    })
    .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Import {
    entity_id: EntityId,
}

/// What an import added.
#[derive(Debug, Serialize)]
struct Imported {
    entity_id: EntityId,
    /// How many hours were added: 0 when Irori had them all.
    hours: usize,
    /// Where Irori's own hours of it begin now.
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<Timestamp>,
}

/// `POST /api/extensions/{id}/history`: keeps one sensor's hourly statistics from before Irori
/// as Irori's own.
pub(super) async fn import(
    State(state): State<AppState>,
    Extension(trail): Extension<trail::Trail>,
    Path(id): Path<ExtensionId>,
    Json(Import { entity_id }): Json<Import>,
) -> Response {
    trail.target(entity_id.as_str());
    let core = &state.0.core;
    if !core.extensions().contains_key(&id) {
        return no_extension(&id);
    }
    let class = core.entity(&entity_id).as_ref().and_then(class_of);
    let (Some(class), Some(lender)) = (class, core.history_lender(&entity_id)) else {
        return refused(
            StatusCode::NOT_FOUND,
            format!("`{id}` has no hourly statistics of `{entity_id}`"),
        );
    };
    if lender != id {
        return refused(
            StatusCode::NOT_FOUND,
            format!("`{entity_id}` does not come through `{id}`"),
        );
    }
    if !core.lends_hours_of(&entity_id, class) {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "`{id}` and Irori do not summarize `{entity_id}` the same way: one keeps averages \
                 and the other amounts, so its statistics cannot be imported"
            ),
        );
    }
    // Never further back than hours are kept: they'd be deleted again within the hour.
    let kept_for = state.0.config.recorder().await.summary_days;
    let days = kept_for.map_or(FURTHEST_DAYS, |days| i64::from(days).min(FURTHEST_DAYS));
    // In a task of its own, so a page that closes doesn't cut a stretch short. The task writes
    // its row in the activity log too: the guard is gone with the page.
    tokio::spawn(async move {
        let (hours, stopped) = bring_over(&state, &entity_id, class, days).await;
        trail.detail(match hours {
            1 => "1 hour".to_owned(),
            n => format!("{n} hours"),
        });
        let response = match stopped {
            Ok(()) => Json(Imported {
                hours,
                since: state.0.core.own_began(&entity_id, true),
                entity_id,
            })
            .into_response(),
            Err(why) if hours == 0 => refused(StatusCode::BAD_GATEWAY, why),
            Err(why) => refused(
                StatusCode::BAD_GATEWAY,
                format!("{why}. {hours} hours were imported; import again for the rest"),
            ),
        };
        trail::record(
            &state.0.audit,
            &trail,
            &Method::POST,
            PATTERN,
            PATTERN,
            response.status(),
        )
        .await;
        response
    })
    .await
    .unwrap_or_else(|error| refused(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))
}

/// Reads back from where Irori's own hours begin, writing each stretch as it comes. How many
/// hours were added, and why it stopped if it didn't get to the end.
async fn bring_over(
    state: &AppState,
    entity_id: &EntityId,
    class: StateClass,
    days: i64,
) -> (usize, Result<(), String>) {
    let core = &state.0.core;
    let now = core.now();
    let oldest = back(now, days);
    // Read again, not remembered: hours deleted since would leave a gap that no later import fills.
    core.history_changed(entity_id);
    let mut until = core
        .own_began(entity_id, true)
        .map_or(now, |at| at.min(now));
    let mut last_found = until;
    let mut added = 0;
    while until > oldest
        && last_found.as_jiff().duration_since(until.as_jiff()) < days_of(EMPTY_DAYS)
    {
        // The server waits for this request before it stops, and what's written stays.
        if state.0.stopping.load(Ordering::SeqCst) {
            return (added, Err("Irori is stopping".to_owned()));
        }
        let since = back(until, STRETCH_DAYS).max(oldest);
        let hours = match core.hours_between(entity_id, since, until).await {
            Ok(hours) => hours,
            Err(why) => return (added, Err(why)),
        };
        // Taken out of the home meanwhile: its history went with it, and mustn't come back.
        if core.entity(entity_id).is_none() {
            return (added, Err(format!("`{entity_id}` was removed")));
        }
        if let Some(first) = hours.first() {
            last_found = first.start;
        }
        match keep(core, &state.0.history, entity_id, class, hours) {
            Ok(kept) => added += kept,
            Err(why) => return (added, Err(why)),
        }
        until = since;
    }
    (added, Ok(()))
}

/// Writes hours to the record they're shown from: this entity's, or that of the one that stood
/// for it then (`docs/specs/config.md` §3.11).
fn keep(
    core: &Core,
    history: &crate::history::History,
    entity_id: &EntityId,
    class: StateClass,
    hours: Vec<irori_protocol::PastHour>,
) -> Result<usize, String> {
    let mut records: std::collections::BTreeMap<EntityId, Vec<_>> = Default::default();
    for hour in hours {
        records
            .entry(core.recorded_as(entity_id, hour.start))
            .or_default()
            .push(irori_recorder::SummaryPoint {
                start: hour.start,
                value: hour.value,
                min: hour.min,
                max: hour.max,
            });
    }
    let mut added = 0;
    for (record, hours) in records {
        let kept = history.keep_hours(&record, class, hours);
        core.history_changed(entity_id);
        added += kept.map_err(|why| format!("the history could not be written: {why}"))?;
    }
    Ok(added)
}

fn no_extension(id: &ExtensionId) -> Response {
    refused(
        StatusCode::NOT_FOUND,
        format!("there is no extension `{id}`"),
    )
}

fn days_of(days: i64) -> SignedDuration {
    SignedDuration::from_hours(days * 24)
}

/// `days` before `from`, at the start of that hour. Stretches have to meet between two hours:
/// one that began partway through an hour would leave it out, and so would the next, which
/// ends before that hour does.
fn back(from: Timestamp, days: i64) -> Timestamp {
    let at = from.as_jiff() - days_of(days);
    let into_hour = at.as_nanosecond().rem_euclid(3_600_000_000_000);
    let hour = jiff::Timestamp::from_nanosecond(at.as_nanosecond() - into_hour);
    Timestamp::from_jiff(hour.unwrap_or(at))
}
