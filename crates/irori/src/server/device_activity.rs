//! `GET /api/devices/{id}/activity`: what happened on one device in the last day, newest first,
//! each change with who or what made it (issue #234).
//!
//! It is the history of the device's entities put together, less what would fill it without
//! telling anybody anything: readings, unless they're asked for, and changes that only repeat
//! what the change before them said. That is done here and not on the page, because the answer is
//! limited, and a sensor that reports every second would leave no room for the door that opened.

use std::collections::{BTreeMap, HashMap};

use axum::Json;
use axum::extract::{Extension, Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use irori_core::Reach;
use irori_recorder::{Newest, Place};
use irori_types::{
    AuditActor, Availability, Capabilities, ContextId, DeviceId, Entity, EntityCategory, EntityId,
    EntityKind, EntityState, ExtensionId, Handover, Origin, SensorValueType, Timestamp, UserId,
};
use serde::Serialize;

use super::{AppState, auth, query_value, refused};

/// The most changes one answer holds.
const MOST: usize = 200;

/// How many rows of an entity are read at first, and how many more each time when too few of
/// them say something new.
const FIRST_PAGE: usize = 400;
const NEXT_PAGE: usize = irori_recorder::MAX_RETURNED;

/// Where reading back stops, over all the entities of a device: one that says something every
/// second would otherwise have its whole day read for every question.
const ROWS_READ: usize = 40_000;

/// How far a call is followed back to what started it: a person's command to a group, whose
/// member is a group.
const HOPS: usize = 4;

/// An entity Irori itself marked out of reach, by stopping or by starting its extension again,
/// and that is back this soon was never away: that is no line. One that takes longer is.
const RESTART: jiff::SignedDuration = jiff::SignedDuration::from_mins(10);

/// An entity that is back and gone again this soon, with nothing new to say in between, never was
/// back: an extension that starts again first describes a device and then finds it is still away.
const GLIMPSE: jiff::SignedDuration = jiff::SignedDuration::from_secs(10);

#[derive(Debug, Serialize)]
struct ActivityView {
    device: DeviceId,
    /// Newest first.
    changes: Vec<ChangeView>,
    /// The day had more than this: the oldest were left out. Absent when nothing was.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
}

#[derive(Debug, Serialize)]
struct ChangeView {
    what: What,
    state: EntityState,
    /// Who or what caused it, when Irori knows. Absent says only that: a device may change by
    /// itself, or answer a command without saying which.
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<Cause>,
}

/// What kind of change it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum What {
    /// It has another value.
    Changed,
    /// A button was pressed, or a scene turned on: it has no value.
    Pressed,
    /// It can't be reached any more.
    Offline,
    /// It can be reached again, with the value it had.
    Online,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Cause {
    kind: CauseKind,
    /// Left out for somebody who isn't told: a person with some rooms is told their own name
    /// and nobody else's, nor the names of the home's flows.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// The extension that says it ran the flow: any that sends commands may give a name. Left
    /// out like the name.
    #[serde(skip_serializing_if = "Option::is_none")]
    extension: Option<Engine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Engine {
    id: ExtensionId,
    name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CauseKind {
    Person,
    /// A program with an access token.
    Program,
    Flow,
    /// An extension that didn't say which flow, or has none, such as the room thermostat of
    /// the helpers.
    Extension,
}

pub async fn list(
    State(state): State<AppState>,
    Extension(reach): Extension<Reach>,
    Extension(who): Extension<auth::Actor>,
    Path(id): Path<DeviceId>,
    RawQuery(query): RawQuery,
) -> Response {
    let seen = state.0.core.seen(&reach);
    // Outside a person's rooms it is answered as a device that was never there.
    if seen.device(&id).is_none() {
        return refused(StatusCode::NOT_FOUND, format!("there is no device `{id}`"));
    }
    let readings = query_value(query.as_deref(), "readings").as_deref() == Some("true");
    let entities: Vec<Entity> = seen
        .entities()
        .into_iter()
        .filter(|entity| entity.device_id.as_ref() == Some(&id))
        .filter(|entity| readings || !is_reading(entity))
        .collect();
    let (mut changes, mut truncated) = changes(&state, &entities, readings);
    changes.sort_by_key(|(_, change)| std::cmp::Reverse(change.last_updated));
    if changes.len() > MOST {
        changes.truncate(MOST);
        truncated = true;
    }

    let causes = causes(&state, changes.iter().filter_map(|(_, c)| call_of(c))).await;
    let me = who.user.as_ref().map(|user| user.id.clone());
    let told = |cause: &Found| -> Cause {
        let whole = reach.is_whole();
        match cause {
            Found::Actor(actor) => Cause {
                kind: match actor {
                    AuditActor::Token { .. } => CauseKind::Program,
                    AuditActor::Extension { .. } => CauseKind::Extension,
                    _ => CauseKind::Person,
                },
                name: (whole || (me.is_some() && actor.person() == me.as_ref())).then(
                    || match actor {
                        // The kind says it is a program; the name is the token's own.
                        AuditActor::Token { name, .. } => name.clone(),
                        other => other.to_string(),
                    },
                ),
                extension: None,
            },
            Found::Flow { name, by } => Cause {
                kind: CauseKind::Flow,
                name: whole.then(|| name.clone()),
                extension: whole.then(|| Engine {
                    id: by.clone(),
                    name: extension_name(&state, by),
                }),
            },
            Found::Extension(id) => Cause {
                kind: CauseKind::Extension,
                name: whole.then(|| extension_name(&state, id)),
                extension: None,
            },
        }
    };
    let changes = changes
        .into_iter()
        .map(|(what, state)| ChangeView {
            what,
            by: call_of(&state).and_then(|call| causes.get(call)).map(told),
            state: if reach.is_whole() {
                state
            } else {
                without_who(state, me.as_ref())
            },
        })
        .collect();
    Json(ActivityView {
        device: id,
        changes,
        truncated,
    })
    .into_response()
}

/// A state for a person with some rooms: a press is kept with the context of the command itself,
/// which has the id of whoever sent it. Their own stays.
fn without_who(mut state: EntityState, me: Option<&UserId>) -> EntityState {
    let tells = match &state.context.origin {
        Origin::User { user_id } => Some(user_id) != me,
        Origin::Automation { .. } | Origin::Api { .. } => true,
        Origin::Device { .. } | Origin::System => false,
    };
    if tells {
        state.context.origin = Origin::System;
    }
    state
}

/// What an extension calls itself, or its id when it isn't in the home any more.
fn extension_name(state: &AppState, id: &ExtensionId) -> String {
    state
        .0
        .core
        .extensions()
        .get(id)
        .and_then(|extension| extension.info.as_ref())
        .map(|info| info.name.to_string())
        .unwrap_or_else(|| id.to_string())
}

/// Whether an entity only measures: a number that moves by itself, how the device is doing, the
/// weather. Everything else is something that happens.
fn is_reading(entity: &Entity) -> bool {
    entity.entity_category == Some(EntityCategory::Diagnostic)
        || match &entity.capabilities {
            Capabilities::Sensor(sensor) => sensor.value_type == SensorValueType::Number,
            Capabilities::Weather(_) => true,
            _ => false,
        }
}

/// One entity's recorded day, read from its newest change back, a page at a time.
struct Day {
    entity: EntityId,
    /// Which of its rows count, by when they were: all of them, unless a device stood for another.
    counts: Box<dyn Fn(Timestamp) -> bool>,
    /// When another device's rows may be part of the same history.
    others: Vec<Handover>,
    /// Oldest first, without the rows that say nothing the one before them didn't.
    states: Vec<EntityState>,
    /// What it was before the oldest row that was read.
    before: Option<EntityState>,
    /// Where the next page begins, going back.
    until: Option<Place>,
    /// There is more of the day to read.
    more: bool,
}

impl Day {
    fn new(
        entity: EntityId,
        counts: impl Fn(Timestamp) -> bool + 'static,
        others: Vec<Handover>,
    ) -> Self {
        Self {
            entity,
            counts: Box::new(counts),
            others,
            states: Vec::new(),
            before: None,
            until: None,
            more: true,
        }
    }

    /// Puts an older page in front of what was read.
    fn add(&mut self, kind: EntityKind, page: Newest) {
        self.more = page.older.is_some();
        self.until = page.older;
        self.before = page
            .before
            .filter(|state| (self.counts)(state.last_updated));
        let mut states: Vec<EntityState> = Vec::new();
        for state in page.changes.states {
            if (self.counts)(state.last_updated)
                && !states.last().is_some_and(|before| {
                    only_repeats(kind, before, &state)
                        && !self.between(before.last_updated, state.last_updated)
                })
            {
                states.push(state);
            }
        }
        states.append(&mut self.states);
        self.states = states;
    }

    /// Whether another device may have said something between two rows, so that the second isn't
    /// told from the first.
    fn between(&self, from: Timestamp, to: Timestamp) -> bool {
        self.others
            .iter()
            .any(|other| other.since.is_none_or(|since| since <= to) && other.at > from)
    }
}

/// Whether a row can be forgotten beside the one before it, because [`worth_a_line`] would learn
/// nothing from it: an attribute or a part that drifts moved, on an entity in reach.
fn only_repeats(kind: EntityKind, before: &EntityState, state: &EntityState) -> bool {
    let in_reach = |state: &EntityState| state.availability != Availability::Unavailable;
    in_reach(before)
        && in_reach(state)
        && (!kind.counts_every_report() || state.last_changed < state.last_updated)
        && gist(kind, state).is_some_and(|now| gist(kind, before).as_ref() == Some(&now))
}

/// Each entity's changes worth a line, and whether the day had more than were read.
fn changes(
    state: &AppState,
    entities: &[Entity],
    readings: bool,
) -> (Vec<(What, EntityState)>, bool) {
    let days = entities
        .iter()
        .map(|entity| {
            // While another device stood for this one, what it recorded is this one's history,
            // and what this one recorded meanwhile isn't: as `entity_history` has it.
            let earlier = state.0.core.took_over_from(&entity.id);
            (entity.id.clone(), days_of(&entity.id, &earlier))
        })
        .collect();
    read_back(days, readings, |asked, each| {
        state.0.history.newest(asked, each)
    })
}

/// An entity's own day, and that of each entity that stood for it.
fn days_of(entity: &EntityId, earlier: &[(EntityId, Handover)]) -> Vec<Day> {
    let spans: Vec<Handover> = earlier.iter().map(|(_, span)| span.clone()).collect();
    let own = {
        let spans = spans.clone();
        move |at| !spans.iter().any(|span| span.spans(at))
    };
    let mut days = vec![Day::new(entity.clone(), own, spans.clone())];
    for (n, (id, span)) in earlier.iter().enumerate() {
        let mut others = spans.clone();
        others.remove(n);
        let span = span.clone();
        days.push(Day::new(id.clone(), move |at| span.spans(at), others));
    }
    days
}

/// Reads each entity back with `newest` until it has enough lines, its day is read, or
/// [`ROWS_READ`] rows were: most rows of an entity may say nothing new.
fn read_back(
    mut entities: Vec<(EntityId, Vec<Day>)>,
    readings: bool,
    newest: impl Fn(Vec<(EntityId, Option<Place>)>, usize) -> Vec<Newest>,
) -> (Vec<(What, EntityState)>, bool) {
    let mut worth = Vec::new();
    let mut truncated = false;
    let mut left = ROWS_READ;
    let mut page = FIRST_PAGE;
    while !entities.is_empty() {
        let asked: Vec<_> = entities
            .iter()
            .flat_map(|(_, days)| days)
            .filter(|day| day.more)
            .map(|day| (day.entity.clone(), day.until))
            .collect();
        // An equal part of what is left for each, before anything is read.
        let each = page.min(left / asked.len().max(1));
        if each > 0 {
            left -= each * asked.len();
            let mut pages = newest(asked, each).into_iter();
            for (entity, days) in &mut entities {
                for day in days.iter_mut().filter(|day| day.more) {
                    let page = pages.next().unwrap_or_default();
                    // What it had less of is there for the others.
                    if page.older.is_none() {
                        left += each.saturating_sub(page.changes.states.len());
                    }
                    day.add(entity.kind(), page);
                }
            }
        }
        entities.retain(|(entity, days)| {
            let lines = lines_of(entity, days, readings);
            let more = days.iter().any(|day| day.more);
            if more && lines.len() < MOST && each > 0 {
                return true;
            }
            truncated |= more;
            worth.extend(lines);
            false
        });
        page = NEXT_PAGE;
    }
    (worth, truncated)
}

/// The lines of one entity, from its own day and those of the devices that stood for it.
fn lines_of(entity: &EntityId, days: &[Day], readings: bool) -> Vec<(What, EntityState)> {
    let mut states: Vec<EntityState> = days
        .iter()
        .flat_map(|day| &day.states)
        .cloned()
        .map(|mut state| {
            state.entity_id = entity.clone();
            state
        })
        .collect();
    states.sort_by_key(|state| state.last_updated);
    // Further back than every one of the days was read, a row of another may be missing.
    let mut known = 0;
    for day in days.iter().filter(|day| day.more) {
        known = known.max(day.until.map_or(states.len(), |until| {
            states.partition_point(|state| state.last_updated < until.at)
        }));
    }
    let after = states.split_off(known);
    let before = states
        .iter()
        .chain(days.iter().filter_map(|day| day.before.as_ref()))
        .max_by_key(|state| state.last_updated);
    worth_a_line(entity.kind(), before, after, readings)
}

/// Of one entity's changes, oldest first, those that say something the one before didn't.
/// `before` is what it was when they began.
fn worth_a_line(
    kind: EntityKind,
    before: Option<&EntityState>,
    states: Vec<EntityState>,
    readings: bool,
) -> Vec<(What, EntityState)> {
    let mut kept = Vec::new();
    // What it last said, and whether it could be reached.
    let mut said = before.and_then(|state| gist(kind, state));
    let mut reachable = before.is_none_or(|state| state.availability != Availability::Unavailable);
    // While it is out of reach by Irori's own doing: since when, and the line that says so.
    let mut restarting = before
        .filter(|state| !reachable && by_irori(state))
        .map(|state| (state.last_updated, None));
    for state in states {
        if is_press(&state) {
            kept.push((What::Pressed, state));
            continue;
        }
        if state.availability == Availability::Unavailable {
            // It keeps the last value it had, which is what a new one is told from.
            said = said.or_else(|| gist(kind, &state));
            let glimpsed = reachable
                && kept
                    .last()
                    .is_some_and(|(what, back): &(What, EntityState)| {
                        *what == What::Online
                            && state
                                .last_updated
                                .as_jiff()
                                .duration_since(back.last_updated.as_jiff())
                                <= GLIMPSE
                    });
            if glimpsed {
                // Still away since the line before.
                kept.pop();
            } else if reachable {
                restarting = by_irori(&state).then_some((state.last_updated, Some(kept.len())));
                kept.push((What::Offline, state));
            } else if let Some((since, _)) = &mut restarting {
                // Said again when Irori starts after a stop. The time it was off isn't the
                // device's, however long.
                *since = state.last_updated;
            }
            reachable = false;
            continue;
        }
        if let Some((since, line)) = restarting.take()
            && state.last_updated.as_jiff().duration_since(since.as_jiff()) <= RESTART
        {
            if let Some(line) = line {
                kept.remove(line);
            }
            reachable = true;
        }
        let Some(now) = gist(kind, &state) else {
            // Reachable without a value yet: it is back once it says something, unless it is of
            // a kind that may have nothing to say.
            if !reachable && may_stay_silent(kind) {
                reachable = true;
                kept.push((What::Online, state));
            }
            continue;
        };
        let was_reachable = std::mem::replace(&mut reachable, true);
        let same = said.as_ref() == Some(&now);
        // With nothing older to compare with, whether the value is new isn't known, and that it
        // came back is.
        let came_back = !was_reachable && (same || said.is_none());
        said = Some(now);
        if came_back {
            kept.push((What::Online, state));
            continue;
        }
        // An event's every report is something that happened, even the same thing again.
        let repeats = if kind.counts_every_report() {
            state.last_changed < state.last_updated
        } else {
            // Only an attribute moved (a signal strength), or a part that drifts by itself.
            same || state.last_changed < state.last_updated
        };
        // A device's own clock, said every minute. One that somebody set has a call behind it.
        let ticks = !readings
            && matches!(
                kind,
                EntityKind::Date | EntityKind::Time | EntityKind::Datetime
            )
            && state.context.parent_id.is_none();
        if !repeats && !ticks {
            kept.push((What::Changed, state));
        }
    }
    kept
}

/// Whether Irori wrote this state by itself, and not from what a device or its extension said:
/// everything an extension has is out of reach when it stops, and when Irori starts.
fn by_irori(state: &EntityState) -> bool {
    state.context.origin == Origin::System
}

/// Whether an entity of this kind can be in reach and have no value for good: a button never has
/// one, and an event has none until it happens.
fn may_stay_silent(kind: EntityKind) -> bool {
    matches!(
        kind,
        EntityKind::Button
            | EntityKind::Scene
            | EntityKind::Notify
            | EntityKind::Image
            | EntityKind::Event
    )
}

/// A state without the parts that move by themselves, to tell a change from a drift: the room's
/// temperature on a thermostat isn't something that happened to it, nor is where a player is in
/// a song, nor each step of a blind on its way.
fn gist(kind: EntityKind, state: &EntityState) -> Option<serde_json::Value> {
    let mut value = serde_json::to_value(state.state.as_ref()?).ok()?;
    if let Some(parts) = value.as_object_mut() {
        let moving = matches!(
            parts.get("state").and_then(serde_json::Value::as_str),
            Some("opening" | "closing")
        );
        let drifting: &[&str] = match kind {
            EntityKind::Climate | EntityKind::WaterHeater | EntityKind::Humidifier => {
                &["current_temperature", "current_humidity"]
            }
            EntityKind::MediaPlayer => &["position", "duration"],
            EntityKind::Update => &["progress"],
            EntityKind::Schedule => &["next_change"],
            EntityKind::Calendar => &["next"],
            EntityKind::Cover | EntityKind::Valve if moving => &["position", "tilt"],
            _ => &[],
        };
        for part in drifting {
            parts.remove(*part);
        }
    }
    Some(value)
}

/// Whether a row is a press and not a state (`crate::history::PRESSED`). A press has no value;
/// an entity that has one may call an attribute of its own `pressed`.
fn is_press(state: &EntityState) -> bool {
    state.state.is_none()
        && state.attributes.iter().any(|(key, value)| {
            key.as_str() == crate::history::PRESSED && value == &serde_json::Value::Bool(true)
        })
}

/// The call a row answers. A press is kept with the call's own context; a change of state has
/// one of its own, whose parent is the call.
fn call_of(state: &EntityState) -> Option<&ContextId> {
    if is_press(state) {
        Some(&state.context.id)
    } else {
        state.context.parent_id.as_ref()
    }
}

/// What a call turned out to be.
#[derive(Debug, Clone)]
enum Found {
    Actor(AuditActor),
    /// A flow, by the name it had, and the extension that said so.
    Flow {
        name: String,
        by: ExtensionId,
    },
    Extension(ExtensionId),
}

/// Who or what sent each call. A person's or a program's is in the activity log, a flow's is
/// kept beside history. A helper sends its calls for somebody (a group passes a command on to its
/// members), so those are followed to who that was; a flow is where following stops, because
/// what comes before it is only what triggered it.
async fn causes<'a>(
    state: &AppState,
    calls: impl Iterator<Item = &'a ContextId>,
) -> HashMap<ContextId, Found> {
    let mut found = HashMap::new();
    // Each call still looked for, by the call it is followed to now.
    let mut open: BTreeMap<ContextId, ContextId> =
        calls.map(|call| (call.clone(), call.clone())).collect();
    for _ in 0..HOPS {
        if open.is_empty() {
            break;
        }
        let mut now: Vec<ContextId> = open.values().cloned().collect();
        now.sort();
        now.dedup();
        let audit = state.0.audit.clone();
        let asked = now.clone();
        let actors = tokio::task::spawn_blocking(move || audit.who_for(&asked))
            .await
            .unwrap_or_default();
        let automations = state.0.history.calls(now);
        open = open
            .into_iter()
            .filter_map(|(call, at)| {
                if let Some(actor) = actors.get(&at) {
                    // In a home nobody has signed in to yet, the log knows only that.
                    if *actor != AuditActor::Nobody {
                        found.insert(call, Found::Actor(actor.clone()));
                    }
                    return None;
                }
                let sent = automations.get(&at)?;
                if let Some(name) = &sent.run_name {
                    let flow = Found::Flow {
                        name: name.clone(),
                        by: sent.extension.clone(),
                    };
                    found.insert(call, flow);
                    return None;
                }
                // Said if nothing further back is found.
                found.insert(call.clone(), Found::Extension(sent.extension.clone()));
                sent.parent_id.clone().map(|parent| (call, parent))
            })
            .collect();
    }
    found
}

#[cfg(test)]
mod tests {
    use irori_types::{BinarySensorState, ClimateState, Context, HvacMode, State, SwitchState};

    use super::*;

    fn at(second: u8) -> Timestamp {
        format!("2026-12-26T10:00:{second:02}Z")
            .parse()
            .expect("a valid timestamp")
    }

    fn row(entity: &str, second: u8, state: Option<State>) -> EntityState {
        EntityState {
            entity_id: entity.parse().expect("id"),
            availability: Availability::Available,
            state,
            attributes: Default::default(),
            last_changed: at(second),
            last_updated: at(second),
            last_reported: at(second),
            context: Context {
                id: "01K5B2Q9A1B2C3D4E5F6G7H8J9".parse().expect("id"),
                parent_id: None,
                origin: Origin::Device {
                    protocol: "demo".parse().expect("protocol"),
                },
            },
        }
    }

    fn lines(entity: &str, states: Vec<EntityState>) -> Vec<(What, String)> {
        lines_after(entity, None, states)
    }

    fn lines_after(
        entity: &str,
        before: Option<&EntityState>,
        states: Vec<EntityState>,
    ) -> Vec<(What, String)> {
        let kind = states[0].entity_id.kind();
        assert_eq!(states[0].entity_id.as_str(), entity);
        worth_a_line(kind, before, states, false)
            .into_iter()
            .map(|(what, state)| (what, state.last_updated.to_string()[17..19].to_owned()))
            .collect()
    }

    fn line(what: What, second: &str) -> (What, String) {
        (what, second.to_owned())
    }

    /// Going out of reach and coming back are said once each, and a value that is new when it
    /// comes back is said as the change it is.
    #[test]
    fn out_of_reach_and_back_is_two_lines() {
        let plug = |second, on| {
            row(
                "switch.plug",
                second,
                Some(State::Switch(SwitchState { on })),
            )
        };
        let away = |second| EntityState {
            availability: Availability::Unavailable,
            ..plug(second, true)
        };
        assert_eq!(
            lines(
                "switch.plug",
                vec![
                    plug(1, true),
                    away(2),
                    away(3),
                    plug(4, true),
                    away(20),
                    plug(21, false)
                ],
            ),
            [
                line(What::Changed, "01"),
                line(What::Offline, "02"),
                line(What::Online, "04"),
                line(What::Offline, "20"),
                line(What::Changed, "21"),
            ]
        );
    }

    /// A device that connects before it knows its value is back when it says it, and one that
    /// goes away again in between has not been back.
    #[test]
    fn back_without_a_value_is_not_back_yet() {
        let plug = |second, state| row("switch.plug", second, state);
        let on = || Some(State::Switch(SwitchState { on: true }));
        let away = |second| EntityState {
            availability: Availability::Unavailable,
            ..plug(second, on())
        };
        assert_eq!(
            lines(
                "switch.plug",
                vec![
                    plug(1, on()),
                    away(2),
                    plug(3, None),
                    away(4),
                    plug(5, None),
                    plug(6, on())
                ],
            ),
            [
                line(What::Changed, "01"),
                line(What::Offline, "02"),
                line(What::Online, "06"),
            ]
        );
    }

    /// Only an entity without a value is pressed: a switch may have an attribute of that name.
    #[test]
    fn an_attribute_called_pressed_is_not_a_press() {
        let mut plug = row(
            "switch.plug",
            1,
            Some(State::Switch(SwitchState { on: true })),
        );
        plug.attributes.insert(
            crate::history::PRESSED.to_owned().try_into().expect("key"),
            serde_json::Value::Bool(true),
        );
        assert_eq!(
            lines("switch.plug", vec![plug]),
            [line(What::Changed, "01")]
        );
    }

    /// An attribute that moved, and the room's temperature on a thermostat, are not things that
    /// happened; the mode it was put in is.
    #[test]
    fn what_drifts_by_itself_is_not_a_line() {
        let mut signal = row(
            "binary_sensor.door",
            2,
            Some(State::BinarySensor(BinarySensorState { on: true })),
        );
        signal.last_changed = at(1);
        assert_eq!(
            lines(
                "binary_sensor.door",
                vec![
                    row(
                        "binary_sensor.door",
                        1,
                        Some(State::BinarySensor(BinarySensorState { on: true })),
                    ),
                    signal,
                ],
            ),
            [line(What::Changed, "01")]
        );
        let climate = |second, mode, warmth| {
            let state: ClimateState = serde_json::from_value(serde_json::json!({
                "hvac_mode": mode, "current_temperature": warmth,
            }))
            .expect("a climate state");
            row("climate.hall", second, Some(State::Climate(state)))
        };
        assert_eq!(
            lines_after(
                "climate.hall",
                Some(&climate(0, HvacMode::Heat, 19.5)),
                vec![
                    climate(1, HvacMode::Heat, 20.0),
                    climate(2, HvacMode::Heat, 20.5),
                    climate(3, HvacMode::Off, 20.5),
                ],
            ),
            [line(What::Changed, "03")]
        );
        // The first change of the day is told from a drift by what it was the day before, whoever
        // made it: here somebody at the thermostat itself.
        assert_eq!(
            lines_after(
                "climate.hall",
                Some(&climate(0, HvacMode::Off, 19.5)),
                vec![climate(1, HvacMode::Heat, 19.5)],
            ),
            [line(What::Changed, "01")]
        );
    }

    /// One that was out of reach when the day began is not said to go out of reach in it.
    #[test]
    fn out_of_reach_since_before_is_said_when_it_is_back() {
        let plug = |second| {
            row(
                "switch.plug",
                second,
                Some(State::Switch(SwitchState { on: true })),
            )
        };
        let away = |second| EntityState {
            availability: Availability::Unavailable,
            ..plug(second)
        };
        assert_eq!(
            lines_after("switch.plug", Some(&away(0)), vec![away(1), plug(2)]),
            [line(What::Online, "02")]
        );
    }

    /// A press has no value, and each one counts.
    #[test]
    fn every_press_is_a_line() {
        let press = |second| {
            let mut press = row("button.restart", second, None);
            press.attributes.insert(
                crate::history::PRESSED.to_owned().try_into().expect("key"),
                serde_json::Value::Bool(true),
            );
            press
        };
        assert_eq!(
            lines("button.restart", vec![press(1), press(2)]),
            [line(What::Pressed, "01"), line(What::Pressed, "02")]
        );
    }

    /// A clock that says the time every minute is left out; one a person set is not.
    #[test]
    fn a_devices_own_clock_is_not_activity() {
        let clock = |second, time: &str| {
            let state =
                serde_json::from_value(serde_json::json!({ "kind": "time", "value": time }))
                    .expect("a time");
            row("time.bath_clock", second, Some(state))
        };
        let mut set = clock(3, "11:54:00");
        set.context.parent_id = Some("01K5B2Q9A1B2C3D4E5F6G7H8JA".parse().expect("id"));
        assert_eq!(
            lines(
                "time.bath_clock",
                vec![clock(1, "11:52:00"), clock(2, "11:53:00"), set],
            ),
            [line(What::Changed, "03")]
        );
    }

    /// A button never has a value, so being in reach is all there is to say it is back.
    #[test]
    fn a_button_comes_back_without_a_value() {
        let button = |second| row("button.test", second, None);
        let away = |second| EntityState {
            availability: Availability::Unavailable,
            ..button(second)
        };
        assert_eq!(
            lines(
                "button.test",
                vec![button(1), away(2), button(3), away(20), button(21)],
            ),
            [
                line(What::Offline, "02"),
                line(What::Online, "03"),
                line(What::Offline, "20"),
                line(What::Online, "21"),
            ]
        );
    }

    fn plug_at(when: &str, on: bool) -> EntityState {
        let when: Timestamp = format!("2026-12-26T{when}Z").parse().expect("a timestamp");
        EntityState {
            last_changed: when,
            last_updated: when,
            ..row("switch.plug", 0, Some(State::Switch(SwitchState { on })))
        }
    }

    /// As Irori marks it when an extension stops, and again when Irori starts.
    fn marked_away(state: EntityState) -> EntityState {
        let mut state = state;
        state.availability = Availability::Unavailable;
        state.context.origin = Origin::System;
        state
    }

    fn what(before: Option<&EntityState>, states: Vec<EntityState>) -> Vec<(What, String)> {
        worth_a_line(states[0].entity_id.kind(), before, states, false)
            .into_iter()
            .map(|(what, state)| (what, state.last_updated.to_string()[11..19].to_owned()))
            .collect()
    }

    /// Irori stopping and starting is not the device going away, however long Irori was off; a
    /// value that is new since is still a change.
    #[test]
    fn a_restart_of_irori_is_not_activity() {
        let on = plug_at("08:00:00", true);
        let restart = |last| {
            vec![
                marked_away(plug_at("09:00:00", true)),
                marked_away(plug_at("11:00:00", true)),
                last,
            ]
        };
        assert_eq!(what(Some(&on), restart(plug_at("11:00:05", true))), []);
        assert_eq!(
            what(Some(&on), restart(plug_at("11:00:05", false))),
            [(What::Changed, "11:00:05".to_owned())]
        );
        // Nothing older is kept: the value it had is in the mark itself.
        assert_eq!(what(None, restart(plug_at("11:00:05", true))), []);
        // The day began while Irori was off.
        let off = marked_away(plug_at("07:00:00", true));
        assert_eq!(what(Some(&off), restart(plug_at("11:00:05", true))), []);
        // Back without a value first, as an extension that describes before it reads.
        let mut empty = plug_at("11:00:05", true);
        empty.state = None;
        let mut states = restart(empty);
        states.push(plug_at("11:30:00", true));
        assert_eq!(what(Some(&on), states), []);
    }

    /// A button and a doorbell have no value after a restart, and were not away either.
    #[test]
    fn a_restart_is_not_activity_of_what_has_no_value() {
        for name in ["button.test", "event.doorbell"] {
            let states = vec![marked_away(row(name, 1, None)), row(name, 2, None)];
            assert_eq!(what(None, states), [], "{name}");
        }
    }

    /// An extension that starts again describes a device that is still away as in reach, and then
    /// says it isn't: that is no line. A new value in between, or a longer time back, is.
    #[test]
    fn a_device_that_stays_away_through_a_restart_is_one_line() {
        let on = plug_at("08:00:00", true);
        let away = |when, value| EntityState {
            availability: Availability::Unavailable,
            ..plug_at(when, value)
        };
        let offline = (What::Offline, "08:30:00".to_owned());
        let restarts = vec![
            away("08:30:00", true),
            plug_at("09:00:00", true),
            away("09:00:03", true),
            plug_at("10:00:00", true),
            away("10:00:03", true),
        ];
        assert_eq!(
            what(Some(&on), restarts.clone()),
            std::slice::from_ref(&offline)
        );
        let mut back = restarts;
        back.push(plug_at("12:00:00", true));
        assert_eq!(
            what(Some(&on), back),
            [offline.clone(), (What::Online, "12:00:00".to_owned())]
        );
        assert_eq!(
            what(
                Some(&on),
                vec![
                    away("08:30:00", true),
                    plug_at("09:00:00", false),
                    away("09:00:03", false),
                    plug_at("10:00:00", false),
                    away("10:01:00", false),
                ]
            ),
            [
                offline,
                (What::Changed, "09:00:00".to_owned()),
                (What::Offline, "09:00:03".to_owned()),
                (What::Online, "10:00:00".to_owned()),
                (What::Offline, "10:01:00".to_owned()),
            ]
        );
    }

    /// An extension that stays stopped does leave its devices out of reach, and so does a device
    /// that doesn't return after a restart, or that was away before it.
    #[test]
    fn being_away_for_long_is_said_whoever_marked_it() {
        let on = plug_at("08:00:00", true);
        let marked = marked_away(plug_at("09:00:00", true));
        assert_eq!(
            what(Some(&on), vec![marked.clone(), plug_at("09:30:00", true)]),
            [
                (What::Offline, "09:00:00".to_owned()),
                (What::Online, "09:30:00".to_owned()),
            ]
        );
        assert_eq!(
            what(Some(&on), vec![marked.clone()]),
            [(What::Offline, "09:00:00".to_owned())]
        );
        let unplugged = EntityState {
            availability: Availability::Unavailable,
            ..plug_at("08:30:00", true)
        };
        assert_eq!(
            what(
                Some(&on),
                vec![unplugged, marked, plug_at("09:00:05", true)]
            ),
            [
                (What::Offline, "08:30:00".to_owned()),
                (What::Online, "09:00:05".to_owned()),
            ]
        );
    }
    /// A recorder with these rows, each list oldest first, that counts what is read from it.
    fn kept<'a>(
        rows: &'a HashMap<EntityId, Vec<EntityState>>,
        read: &'a std::cell::Cell<usize>,
    ) -> impl Fn(Vec<(EntityId, Option<Place>)>, usize) -> Vec<Newest> + 'a {
        move |asked, each| {
            asked
                .into_iter()
                .map(|(id, until)| {
                    let all = rows.get(&id).map(Vec::as_slice).unwrap_or_default();
                    let end = until.map_or(all.len(), |place| place.row as usize);
                    let from = end.saturating_sub(each);
                    read.set(read.get() + end - from);
                    Newest {
                        before: from.checked_sub(1).map(|n| all[n].clone()),
                        changes: irori_recorder::Changes {
                            states: all[from..end].to_vec(),
                            truncated: from > 0,
                        },
                        older: (from > 0).then(|| Place {
                            at: all[from].last_updated,
                            row: from as i64,
                        }),
                    }
                })
                .collect()
        }
    }

    fn plug(entity: &str, millisecond: i64, on: bool) -> EntityState {
        let at =
            Timestamp::from_jiff(at(0).as_jiff() + jiff::SignedDuration::from_millis(millisecond));
        EntityState {
            last_changed: at,
            last_updated: at,
            last_reported: at,
            ..row(entity, 0, Some(State::Switch(SwitchState { on })))
        }
    }

    fn stood_in(since: Option<u8>, until: u8) -> Handover {
        Handover {
            to: "demo_plug".parse().expect("id"),
            at: at(until),
            entities: BTreeMap::new(),
            since: since.map(at),
            unique_ids: BTreeMap::new(),
        }
    }

    /// Off, then on while another device stood for it, then off again after it was handed back:
    /// the last one is a change, though the device itself said "off" twice in a row.
    #[test]
    fn a_change_after_a_device_is_handed_back_is_a_line() {
        let id: EntityId = "switch.plug".parse().expect("id");
        let other: EntityId = "switch.other".parse().expect("id");
        let rows = HashMap::from([
            (
                id.clone(),
                vec![
                    plug("switch.plug", 1_000, false),
                    // Nothing in between: this one does say the same again.
                    plug("switch.plug", 2_000, false),
                    plug("switch.plug", 30_000, false),
                ],
            ),
            (other.clone(), vec![plug("switch.other", 15_000, true)]),
        ]);
        let read = std::cell::Cell::new(0);
        let days = days_of(&id, &[(other, stood_in(Some(10), 20))]);
        let (lines, truncated) = read_back(vec![(id.clone(), days)], false, kept(&rows, &read));
        let said: Vec<_> = lines
            .iter()
            .map(|(what, state)| (*what, state.last_updated, state.state.clone()))
            .collect();
        let changed = |second, on| {
            (
                What::Changed,
                at(second),
                Some(State::Switch(SwitchState { on })),
            )
        };
        assert_eq!(
            said,
            [changed(1, false), changed(15, true), changed(30, false)]
        );
        assert!(lines.iter().all(|(_, state)| state.entity_id == id));
        assert!(!truncated);
    }

    /// Devices that handed over one after the other both count from the start of the day, so what
    /// one of them repeats may have another's change in between.
    #[test]
    fn a_change_between_two_devices_that_stood_in_at_once_is_a_line() {
        let id: EntityId = "switch.plug".parse().expect("id");
        let [one, two]: [EntityId; 2] =
            ["switch.one", "switch.two"].map(|id| id.parse().expect("id"));
        let rows = HashMap::from([
            (
                one.clone(),
                vec![
                    plug("switch.one", 1_000, false),
                    plug("switch.one", 3_000, false),
                ],
            ),
            (two.clone(), vec![plug("switch.two", 2_000, true)]),
        ]);
        let read = std::cell::Cell::new(0);
        let days = days_of(&id, &[(one, stood_in(None, 10)), (two, stood_in(None, 20))]);
        let (lines, _) = read_back(vec![(id, days)], false, kept(&rows, &read));
        assert_eq!(lines.len(), 3, "{lines:?}");
    }

    /// Many entities that repeat themselves all day are read up to the limit and not past it,
    /// and the answer says that their day had more.
    #[test]
    fn a_device_with_many_busy_entities_is_read_up_to_the_limit() {
        for (count, each) in [(16, 4_400), (150, 1_000), (3, 20_000)] {
            let ids: Vec<EntityId> = (0..count)
                .map(|n| format!("switch.plug_{n}").parse().expect("id"))
                .collect();
            let rows = ids
                .iter()
                .map(|id| {
                    let all = (0..each).map(|n| plug(id.as_str(), n, true)).collect();
                    (id.clone(), all)
                })
                .collect();
            let read = std::cell::Cell::new(0);
            let days = ids.iter().map(|id| (id.clone(), days_of(id, &[])));
            let (_, truncated) = read_back(days.collect(), false, kept(&rows, &read));
            assert!(truncated, "{count} entities");
            assert!(read.get() <= ROWS_READ, "{} rows", read.get());
            // And what it may read is used, but for what can't be divided.
            assert!(read.get() > ROWS_READ - count, "{} rows", read.get());
        }
    }

    /// A day that was read only part of the way back says nothing about what came before that,
    /// also where the day of a device that stood in was read further.
    #[test]
    fn nothing_is_said_from_before_a_day_was_read() {
        let id: EntityId = "switch.plug".parse().expect("id");
        let other: EntityId = "switch.other".parse().expect("id");
        let mut days = days_of(&id, &[(other, stood_in(None, 1))]);
        for (day, states, more) in [
            (0, vec![plug("switch.plug", 5_000, true)], true),
            (1, vec![plug("switch.other", 500, true)], false),
        ] {
            days[day].states = states;
            days[day].more = more;
        }
        days[0].before = Some(plug("switch.plug", 4_000, false));
        days[0].until = Some(Place { at: at(5), row: 7 });
        let lines = lines_of(&id, &days, false);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].1.last_updated, at(5));
        // Not read at all: nothing is known.
        days[0].until = None;
        assert!(lines_of(&id, &days, false).is_empty());
    }
}
