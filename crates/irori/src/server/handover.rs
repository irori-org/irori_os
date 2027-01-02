//! Handing a device over to another way of reaching the same hardware (`docs/specs/config.md`
//! §3.11, `docs/specs/api.md` §3): a device someone first tried through a bridge (Home
//! Assistant) moves to the extension that reaches it directly, keeping what the home knows of it.
//!
//! Both devices are already in the home and recognised as one (`duplicate_of`,
//! `docs/specs/protocols.md` §6.1). Handing over:
//!
//! - gives the device that takes over the name, description and room the other one had, and its
//!   spot on the floorplan;
//! - rewrites the automations (through the Automations extension, which owns them) and helpers
//!   that name the other one's entities to name the matching entities instead;
//! - takes the other one out of the home without deleting its history, and writes the handover
//!   down in `handovers.toml`, so it isn't offered under "+ Add device" and can be handed back.
//!
//! Nothing is said to the bridge or to what is behind it: Home Assistant is never written to.
//! Anything that names an entity with no counterpart stops the handover before it starts, so no
//! reference is ever left pointing at nothing. Handing back is the same, the other way round,
//! with the pairs that were written down.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use irori_core::{AppRequestError, Core};
use irori_protocol::engine::Caller;
use irori_types::{
    AreaId, Device, DeviceId, Entity, EntityId, EntityKind, ExtensionId, Handover, Name, Placement,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{AppState, edit_failed, refused, trail};
use crate::config::Refused;

/// The extension whose flows are the home's automations.
fn automations() -> ExtensionId {
    ExtensionId::try_from("automations").expect("a valid extension id")
}

/// The extension that keeps helpers, in `extensions/helpers.toml`.
fn helpers() -> ExtensionId {
    ExtensionId::try_from("helpers").expect("a valid extension id")
}

/// One of the two devices, as the page names it.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Side {
    pub(super) id: DeviceId,
    pub(super) name: Name,
    /// The extension that reaches it, by its own name where it has one.
    pub(super) through: String,
}

/// An entity of the device that steps aside, and the one that stands for it from now on.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Pair {
    pub(super) from: EntityId,
    pub(super) to: EntityId,
    pub(super) name: Name,
    /// What the one that stands for it is called.
    pub(super) to_name: Name,
}

/// An entity of the device that steps aside with nothing to stand for it.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Left {
    pub(super) id: EntityId,
    pub(super) name: Name,
}

/// Something of the home's that names the device's entities: an automation, or a helper.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Uses {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) entities: Vec<EntityId>,
}

/// What handing a device over would do. Asking changes nothing: cancelling is not sending.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Plan {
    from: Side,
    to: Side,
    /// Handing back to a device that stepped aside before, rather than over to a new one.
    back: bool,
    /// The name and room the device keeps.
    name: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    area: Option<AreaId>,
    entities: Vec<Pair>,
    /// Entities with nothing to stand for them. Their history is kept with the device that
    /// steps aside; nothing may name them, or the handover is refused.
    left_behind: Vec<Left>,
    automations: Vec<Uses>,
    helpers: Vec<Uses>,
    /// Why it can't be done now, in words for the page. Absent when it can.
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HandOver {
    /// The device to hand over to, as the plan the person saw named it: if that has changed
    /// meanwhile, nothing is done.
    to: DeviceId,
}

/// What a page can be told is wrong.
type Refusal = (StatusCode, String);

/// `GET /api/devices/{id}/handover`: what handing this device over would do.
pub(super) async fn plan(State(state): State<AppState>, Path(id): Path<DeviceId>) -> Response {
    match plan_for(&state, &id).await {
        Ok(plan) => Json(plan).into_response(),
        Err((status, why)) => refused(status, why),
    }
}

/// One handover at a time: two at once could each read an automation before the other saved
/// it, and put back an entity the other had just moved away from.
static HANDING_OVER: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// `POST /api/devices/{id}/handover`: hands this device over, as the plan says.
pub(super) async fn hand_over(
    State(state): State<AppState>,
    Extension(trail): Extension<trail::Trail>,
    Path(id): Path<DeviceId>,
    Json(request): Json<HandOver>,
) -> Response {
    trail.target(id.as_str());
    let _one_at_a_time = HANDING_OVER.lock().await;
    let plan = match plan_for(&state, &id).await {
        Ok(plan) => plan,
        Err((status, why)) => return refused(status, why),
    };
    if plan.to.id != request.to {
        return refused(
            StatusCode::CONFLICT,
            format!(
                "{} would now go to {}, not the device you were shown; look again",
                plan.from.name, plan.to.name
            ),
        );
    }
    if let Some(why) = plan.blocked {
        return refused(StatusCode::CONFLICT, why);
    }
    let pairs: BTreeMap<EntityId, EntityId> = plan
        .entities
        .iter()
        .map(|pair| (pair.from.clone(), pair.to.clone()))
        .collect();
    let core = &state.0.core;
    let (from, to) = (plan.from.id.clone(), plan.to.id.clone());
    let (name, area) = (plan.name.clone(), plan.area.clone());
    let description = core
        .devices()
        .into_iter()
        .find(|device| device.id == from)
        .and_then(|device| device.description);
    let given = Given {
        name: &name,
        description: description.as_ref(),
        area: area.as_ref(),
    };

    // Every step leaves each reference naming a device in the home. Handing over, the device
    // taking over is in the home already. Handing back it has stepped aside, so it comes back
    // first, beside the one handing back, before anything is changed to name it. A step that
    // fails can be tried again: what was already changed has nothing left to change.
    if plan.back {
        let added = state
            .0
            .config
            .edit(core, |settings| {
                given.onto(settings, &from, &to);
                Ok(())
            })
            .await;
        if let Err(e) = added {
            return edit_failed(e);
        }
    }
    let mut changed: Vec<&str> = Vec::new();
    for uses in &plan.automations {
        match rewrite_flow(core, &uses.id, &pairs).await {
            Ok(true) => changed.push(&uses.name),
            Ok(false) => {}
            Err(why) => {
                let done = if changed.is_empty() {
                    "Nothing was changed".to_owned()
                } else {
                    format!(
                        "Already changed to follow it: {}",
                        changed
                            .iter()
                            .map(|name| format!("“{name}”"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                let half = if plan.back {
                    format!(
                        ", and {} is back in the home beside {}",
                        plan.to.name, plan.from.name
                    )
                } else {
                    String::new()
                };
                return refused(
                    StatusCode::BAD_GATEWAY,
                    format!(
                        "Automations did not accept the change to “{}”: {why}. {done}{half}. Try \
                         again to complete it.",
                        uses.name
                    ),
                );
            }
        }
    }
    if !plan.helpers.is_empty() {
        let rewritten = state
            .0
            .config
            .edit_extension(core, &helpers(), |file| {
                for table in file.values_mut() {
                    rewrite(table, &pairs);
                }
                Ok(())
            })
            .await;
        if let Err(e) = rewritten {
            return edit_failed(e);
        }
    }

    // The entities' own rows, by what their protocols call them, while both are known.
    let names: Vec<(irori_types::SettingsKey, irori_types::SettingsKey)> = pairs
        .iter()
        .filter_map(|(was, now)| Some((core.entity_key(was)?, core.entity_key(now)?)))
        .collect();
    let unique_ids: BTreeMap<EntityId, irori_types::UniqueId> = pairs
        .keys()
        .filter_map(|was| Some((was.clone(), core.entity_key(was)?.unique_id)))
        .collect();
    let at = core.now();
    let edited = state
        .0
        .config
        .edit(core, |settings| {
            if settings
                .handovers
                .get(&to)
                .is_some_and(|handover| handover.to != from)
            {
                return Err(Refused(format!("`{to}` was handed over to another device")));
            }
            // When the device taking over stepped aside, if it ever did: what the other
            // recorded since then is borrowed, and what it had recorded before stays its own.
            let since = settings.handovers.remove(&to).map(|handover| handover.at);
            given.onto(settings, &from, &to);
            for (was, now) in &names {
                if let Some(name) = settings.entities.get(was).and_then(|row| row.name.clone()) {
                    settings.entities.entry(now.clone()).or_default().name = Some(name);
                }
            }
            repoint_plan(&mut settings.floorplan, &from, &to, &pairs);
            settings.devices.remove(&from);
            settings.handovers.insert(
                from.clone(),
                Handover {
                    to: to.clone(),
                    entities: pairs.clone(),
                    at,
                    since,
                    // What the other's extension calls each of its entities, to ask it for
                    // what it kept from before Irori.
                    unique_ids: unique_ids.clone(),
                },
            );
            Ok(())
        })
        .await;
    match edited {
        Ok(()) => {
            trail.detail(to.as_str());
            Json(plan).into_response()
        }
        Err(e) => edit_failed(e),
    }
}

/// What the device taking over is given of the one stepping aside.
struct Given<'a> {
    name: &'a Name,
    description: Option<&'a irori_types::Description>,
    area: Option<&'a AreaId>,
}

impl Given<'_> {
    /// Adds `to` to the home with the name, description and room `from` has.
    fn onto(&self, settings: &mut irori_types::Settings, from: &DeviceId, to: &DeviceId) {
        let was = settings.devices.get(from).cloned().unwrap_or_default();
        let device = settings.devices.entry(to.clone()).or_default();
        device.added = true;
        device.name = Some(self.name.clone());
        if let Some(description) = self.description {
            device.description = Some(description.clone());
        }
        device.area = match (self.area, &was.area) {
            (Some(area), _) => Placement::In(area.clone()),
            (None, Placement::Nowhere) => Placement::Nowhere,
            (None, _) => device.area.clone(),
        };
    }
}

/// Works out what handing `id` over would do.
async fn plan_for(state: &AppState, id: &DeviceId) -> Result<Plan, Refusal> {
    let core = &state.0.core;
    // whole-home: handing a device over is an owner's
    let devices = core.devices();
    let Some(from) = devices.iter().find(|device| &device.id == id).cloned() else {
        return Err((StatusCode::NOT_FOUND, format!("there is no device `{id}`")));
    };
    let handovers = core.handovers();
    // Handing back: a device that stepped aside for this one. Only while its extension still
    // has it: handing back to a device that isn't there would leave the home with neither. It
    // may be back in the home already, from a handing back that stopped part way.
    let back = handovers
        .iter()
        .find(|(before, handover)| handover.to == *id && core.device_key(before).is_some())
        .map(|(before, handover)| (before.clone(), handover.clone()));
    let (to_id, pairs) = match (&back, &from.duplicate_of) {
        (Some((before, handover)), _) => {
            let mine: BTreeSet<EntityId> = entities_of(core, id)
                .into_iter()
                .map(|entity| entity.id)
                .collect();
            let pairs: BTreeMap<EntityId, EntityId> = handover
                .entities
                .iter()
                .filter(|(_, now)| mine.contains(*now))
                .map(|(was, now)| (now.clone(), was.clone()))
                .collect();
            (before.clone(), pairs)
        }
        (None, Some(twin)) if devices.iter().any(|device| &device.id == twin) => {
            let pairs = pair_up(&entities_of(core, id), &entities_of(core, twin));
            (twin.clone(), pairs)
        }
        _ => {
            return Err((
                StatusCode::NOT_FOUND,
                format!("{} has no other connection to hand over to", from.name),
            ));
        }
    };
    if back.is_none() && !core.same_hardware(id, &to_id) {
        return Err((
            StatusCode::CONFLICT,
            format!("{} is no longer recognised as the same device", from.name),
        ));
    }
    let to = side_of(core, &to_id, &devices, back.as_ref().map(|_| &from));
    let mine = entities_of(core, id);
    let theirs: BTreeMap<EntityId, Entity> = entities_of(core, &to_id)
        .into_iter()
        .map(|entity| (entity.id.clone(), entity))
        .collect();
    let names: BTreeMap<EntityId, Name> = mine
        .iter()
        .map(|entity| (entity.id.clone(), entity.name.clone()))
        .collect();
    let left_behind: Vec<Left> = mine
        .iter()
        .filter(|entity| !pairs.contains_key(&entity.id))
        .map(|entity| Left {
            id: entity.id.clone(),
            name: entity.name.clone(),
        })
        .collect();
    let entities: Vec<Pair> = pairs
        .iter()
        .map(|(was, now)| {
            let name = names.get(was).cloned().unwrap_or_else(|| from.name.clone());
            Pair {
                from: was.clone(),
                to: now.clone(),
                // Handing back, the other's entities aren't in the home yet: they had the
                // names they stand for.
                to_name: theirs
                    .get(now)
                    .map_or_else(|| name.clone(), |entity| entity.name.clone()),
                name,
            }
        })
        .collect();
    let named: BTreeSet<EntityId> = mine.iter().map(|entity| entity.id.clone()).collect();

    let mut blocked = unreachable(core, &to, &to_id, &pairs, back.is_some());
    let found = match automations_using(core, &named).await {
        Ok(found) => found,
        Err(why) => {
            blocked = blocked.or(Some(why));
            Vec::new()
        }
    };
    // Handing over, each automation is checked as it would be saved; handing back, it is put
    // back as it was before it was handed over.
    if blocked.is_none() && back.is_none() {
        blocked = wont_check(core, &found, &pairs, &to.through).await;
    }
    let automations: Vec<Uses> = found.into_iter().map(|found| found.uses).collect();
    let helpers = helpers_using(state, &named).await;
    let doors = doors_using(&core.floorplan(), &named);
    let (names, pairs_ref) = (&names, &pairs);
    let stranded: Vec<String> = automations
        .iter()
        .chain(&helpers)
        .chain(&doors)
        .flat_map(|uses| {
            uses.entities
                .iter()
                .filter(|entity| !pairs_ref.contains_key(*entity))
                .map(move |entity| {
                    let name = names.get(entity).map_or(entity.as_str(), Name::as_str);
                    format!("“{}” uses {name}", uses.name)
                })
        })
        .collect();
    if blocked.is_none() && !stranded.is_empty() {
        blocked = Some(format!(
            "{} has nothing that stands for what these use, so they would stop working: {}. \
             Change them first.",
            to.name,
            stranded.join("; ")
        ));
    }
    Ok(Plan {
        to,
        back: back.is_some(),
        name: from.name.clone(),
        area: from.area_id.clone(),
        entities,
        left_behind,
        automations,
        helpers,
        blocked,
        from: Side {
            through: through(core, &from),
            id: from.id,
            name: from.name,
        },
    })
}

/// The device being handed over to, as the page names it: in the home, or (handing back)
/// stepped aside, when it goes by the name it's about to be given.
pub(super) fn side_of(
    core: &Core,
    id: &DeviceId,
    devices: &[Device],
    giving: Option<&Device>,
) -> Side {
    if let Some(device) = devices.iter().find(|device| &device.id == id) {
        return Side {
            id: id.clone(),
            name: device.name.clone(),
            through: through(core, device),
        };
    }
    let protocol = core.device_key(id).map(|(protocol, _)| protocol);
    Side {
        id: id.clone(),
        name: giving
            .map(|device| device.name.clone())
            .unwrap_or_else(|| Name::try_from(id.as_str()).expect("an id is a name")),
        through: protocol
            .map(|protocol| extension_name(core, protocol.as_str()))
            .unwrap_or_default(),
    }
}

/// Why the device being handed over to can't be reached now, if it can't: its extension isn't
/// running, or, handing over, an entity that would stand for one of this one's says it's
/// unavailable or has said nothing. Handing over then would leave the device driven by neither.
fn unreachable(
    core: &Core,
    to: &Side,
    to_id: &DeviceId,
    pairs: &BTreeMap<EntityId, EntityId>,
    back: bool,
) -> Option<String> {
    let running = core.device_key(to_id).is_some_and(|(protocol, _)| {
        core.extensions()
            .into_iter()
            .find(|(id, _)| id.as_str() == protocol.as_str())
            .is_some_and(|(_, overview)| {
                matches!(overview.status, irori_core::ExtensionStatus::Running)
            })
    });
    if !running {
        return Some(format!(
            "{} is not running, so it cannot reach {}. Start it, then try again.",
            to.through, to.name
        ));
    }
    if back {
        // Its entities are out of the home until it's back: its extension running and still
        // finding the device is what can be known.
        return None;
    }
    let silent: Vec<String> = pairs
        .values()
        .filter(|entity| {
            core.state(entity)
                .is_none_or(|state| state.availability != irori_types::Availability::Available)
        })
        .map(|entity| {
            core.entity(entity)
                .map_or_else(|| entity.to_string(), |entity| entity.name.to_string())
        })
        .collect();
    (!silent.is_empty()).then(|| {
        format!(
            "{} has not received data from {} yet: {} {} unavailable. Try the handover again after it reports.",
            to.through,
            to.name,
            silent.join(", "),
            if silent.len() == 1 { "is" } else { "are" }
        )
    })
}

fn through(core: &Core, device: &Device) -> String {
    extension_name(core, device.protocol.as_str())
}

pub(super) fn extension_name(core: &Core, protocol: &str) -> String {
    core.extensions()
        .into_iter()
        .find(|(id, _)| id.as_str() == protocol)
        .and_then(|(_, overview)| overview.info.map(|info| info.name.to_string()))
        .unwrap_or_else(|| protocol.to_owned())
}

pub(super) fn entities_of(core: &Core, device: &DeviceId) -> Vec<Entity> {
    // whole-home: handing a device over is an owner's
    core.entities()
        .into_iter()
        .filter(|entity| entity.device_id.as_ref() == Some(device))
        .collect()
}

/// What an entity is, for telling which of the other device's stands for it: its kind, what
/// sort of thing it measures or is, what its readings are (numbers or text, and in what unit),
/// and whether it's a setting or diagnostic.
pub(super) fn what_it_is(entity: &Entity) -> (What, Option<irori_types::EntityCategory>) {
    let capabilities = serde_json::to_value(&entity.capabilities).unwrap_or(Value::Null);
    let text = |field: &str| {
        capabilities
            .get(field)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    (
        What {
            kind: entity.id.kind(),
            class: text("device_class"),
            value_type: text("value_type"),
            unit: text("unit"),
        },
        entity.entity_category,
    )
}

/// What an entity is, whatever its standing on its device.
pub(super) struct What {
    kind: EntityKind,
    class: Option<String>,
    value_type: Option<String>,
    unit: Option<String>,
}

impl What {
    /// The same for two entities that are the same thing.
    pub(super) fn key(&self) -> String {
        format!(
            "{:?}|{:?}|{:?}|{:?}",
            self.kind, self.class, self.value_type, self.unit
        )
    }
}

/// Pairs each entity of the device stepping aside with the one of the other device that stands
/// for it, one to one. Both must be the same kind, of the same class (a temperature with a
/// temperature, or neither with a class), with readings of the same type in the same unit: an
/// automation that compares one with a number must find a number in that unit in the other.
/// First those of the same standing (a diagnostic with a diagnostic), then whatever their
/// standing. Where that leaves several alike on either side, the same name decides; where it
/// still doesn't, they're left unpaired rather than guessed.
pub(super) fn pair_up(from: &[Entity], to: &[Entity]) -> BTreeMap<EntityId, EntityId> {
    let mut pairs = BTreeMap::new();
    let mut taken: BTreeSet<EntityId> = BTreeSet::new();
    let ways: [fn(&Entity) -> String; 2] = [
        |entity| {
            let (what, standing) = what_it_is(entity);
            format!("{}|{standing:?}", what.key())
        },
        |entity| what_it_is(entity).0.key(),
    ];
    for way in ways {
        let mut theirs: BTreeMap<String, Vec<&Entity>> = BTreeMap::new();
        for entity in to.iter().filter(|entity| !taken.contains(&entity.id)) {
            theirs.entry(way(entity)).or_default().push(entity);
        }
        let mut mine: BTreeMap<String, Vec<&Entity>> = BTreeMap::new();
        for entity in from.iter().filter(|entity| !pairs.contains_key(&entity.id)) {
            mine.entry(way(entity)).or_default().push(entity);
        }
        for (what, mine) in mine {
            let Some(theirs) = theirs.get(&what) else {
                continue;
            };
            if let ([one], [other]) = (mine.as_slice(), theirs.as_slice()) {
                pairs.insert(one.id.clone(), other.id.clone());
                taken.insert(other.id.clone());
                continue;
            }
            // Several: only those whose names say which is which.
            for one in &mine {
                let same: Vec<&&Entity> = theirs
                    .iter()
                    .filter(|other| same_name(&one.name, &other.name))
                    .collect();
                let named_alike = mine
                    .iter()
                    .filter(|another| same_name(&another.name, &one.name))
                    .count();
                if let ([other], 1) = (same.as_slice(), named_alike)
                    && !taken.contains(&other.id)
                {
                    pairs.insert(one.id.clone(), other.id.clone());
                    taken.insert(other.id.clone());
                }
            }
        }
    }
    pairs
}

fn same_name(one: &Name, other: &Name) -> bool {
    one.as_str().trim().to_lowercase() == other.as_str().trim().to_lowercase()
}

/// An automation that names the device's entities, as it is now.
pub(super) struct Found {
    pub(super) uses: Uses,
    flow: Value,
    /// What its engine already finds wrong with it, so a rewrite is only blamed for what's new.
    problems: BTreeSet<String>,
}

/// The errors in a list of an automation's problems, by what they say.
fn errors(problems: &Value) -> BTreeSet<String> {
    problems
        .as_array()
        .into_iter()
        .flatten()
        .filter(|problem| problem["severity"] == "error")
        .filter_map(|problem| problem["message"].as_str().map(str::to_owned))
        .collect()
}

/// Every automation that names any of `entities`, with which. Empty when there's no
/// Automations extension; an error, in words, when there is one that can't be asked.
pub(super) async fn automations_using(
    core: &Core,
    entities: &BTreeSet<EntityId>,
) -> Result<Vec<Found>, String> {
    let installed = core.extensions().contains_key(&automations());
    let cannot = |error: AppRequestError| match error {
        AppRequestError::NotRunning(_) => "Automations is not running, so automations that use \
         this device cannot be checked. Start it, then try again."
            .to_owned(),
        other => format!("automations that use this device cannot be checked: {other}"),
    };
    let listed = match core
        .app_request(
            &automations(),
            "flows.list".to_owned(),
            json!({}),
            Caller::owner(),
        )
        .await
    {
        Ok(listed) => listed,
        // Not installed, so there are no automations to follow the device.
        Err(AppRequestError::NotRunning(_)) if !installed => return Ok(Vec::new()),
        Err(error) => return Err(cannot(error)),
    };
    let mut using = Vec::new();
    for summary in listed["flows"].as_array().into_iter().flatten() {
        let Some(id) = summary["id"].as_str() else {
            continue;
        };
        let detail = core
            .app_request(
                &automations(),
                "flows.get".to_owned(),
                json!({ "id": id }),
                Caller::owner(),
            )
            .await
            .map_err(cannot)?;
        let named = named_in(&detail["flow"], entities);
        if !named.is_empty() {
            using.push(Found {
                uses: Uses {
                    id: id.to_owned(),
                    name: summary["name"].as_str().unwrap_or(id).to_owned(),
                    entities: named.into_iter().collect(),
                },
                problems: errors(&detail["problems"]),
                flow: detail["flow"].clone(),
            });
        }
    }
    Ok(using)
}

/// Why an automation wouldn't work once changed to follow the device, if one wouldn't: its
/// engine finds a fault in it that it didn't have before, such as a number compared with text.
async fn wont_check(
    core: &Core,
    found: &[Found],
    pairs: &BTreeMap<EntityId, EntityId>,
    to: &str,
) -> Option<String> {
    for found in found {
        let mut flow = found.flow.clone();
        if !rewrite(&mut flow, pairs) {
            continue;
        }
        let checked = core
            .app_request(
                &automations(),
                "flows.validate".to_owned(),
                json!({ "flow": flow }),
                Caller::owner(),
            )
            .await;
        let new: Vec<String> = match checked {
            Ok(problems) => errors(&problems)
                .into_iter()
                .filter(|problem| !found.problems.contains(problem))
                .collect(),
            Err(error) => vec![error.to_string()],
        };
        if !new.is_empty() {
            return Some(format!(
                "“{}” is not compatible with {to}'s entities: {}. Change it first.",
                found.uses.name,
                new.join("; ")
            ));
        }
    }
    None
}

/// The doors and windows on the floorplan that say they're open by any of `entities`.
pub(super) fn doors_using(
    plan: &irori_types::Floorplan,
    entities: &BTreeSet<EntityId>,
) -> Vec<Uses> {
    let mut named: BTreeSet<EntityId> = BTreeSet::new();
    for level in plan.floors.values() {
        for wall in &level.walls {
            for opening in &wall.openings {
                if let Some(sensor) = opening.sensor.as_ref().filter(|s| entities.contains(*s)) {
                    named.insert(sensor.clone());
                }
            }
        }
    }
    if named.is_empty() {
        return Vec::new();
    }
    vec![Uses {
        id: "floorplan".to_owned(),
        name: "the floorplan's doors and windows".to_owned(),
        entities: named.into_iter().collect(),
    }]
}

/// Every helper that names any of `entities`.
pub(super) async fn helpers_using(state: &AppState, entities: &BTreeSet<EntityId>) -> Vec<Uses> {
    let file = state.0.config.extension_settings(&helpers()).await;
    let mut using = Vec::new();
    for (table, helpers) in &file {
        let Some(helpers) = helpers.as_object() else {
            continue;
        };
        for (id, helper) in helpers {
            let named = named_in(helper, entities);
            if !named.is_empty() {
                using.push(Uses {
                    id: format!("{table}.{id}"),
                    name: helper["name"].as_str().unwrap_or(id).to_owned(),
                    entities: named.into_iter().collect(),
                });
            }
        }
    }
    using
}

/// Saves an automation with its entities renamed, through the extension that keeps it.
/// Whether it named any of them.
async fn rewrite_flow(
    core: &Core,
    id: &str,
    pairs: &BTreeMap<EntityId, EntityId>,
) -> Result<bool, AppRequestError> {
    let detail = core
        .app_request(
            &automations(),
            "flows.get".to_owned(),
            json!({ "id": id }),
            Caller::owner(),
        )
        .await?;
    let mut flow = detail["flow"].clone();
    if !rewrite(&mut flow, pairs) {
        return Ok(false);
    }
    core.app_request(
        &automations(),
        "flows.save".to_owned(),
        json!({ "flow": flow }),
        Caller::owner(),
    )
    .await?;
    Ok(true)
}

/// Moves the device's markers on the floorplan to the device taking over. Where the one stepping
/// aside had a marker of its own, that is where the device is from now on, and any the other had
/// become second markers of it. A door or window that one of its entities says is open is told
/// by the entity standing for it.
fn repoint_plan(
    plan: &mut irori_types::Floorplan,
    from: &DeviceId,
    to: &DeviceId,
    pairs: &BTreeMap<EntityId, EntityId>,
) {
    fn original(marker: &irori_types::PlacedDevice, device: &DeviceId) -> bool {
        marker.entity.is_none() && marker.device.as_ref() == Some(device) && !marker.copy
    }
    let had_one = plan
        .floors
        .values()
        .flat_map(|level| &level.devices)
        .any(|marker| original(marker, from));
    for level in plan.floors.values_mut() {
        for marker in &mut level.devices {
            if had_one && original(marker, to) {
                marker.copy = true;
            }
        }
        for marker in &mut level.devices {
            if marker.entity.is_none() && marker.device.as_ref() == Some(from) {
                marker.device = Some(to.clone());
            }
        }
        for opening in level.walls.iter_mut().flat_map(|wall| &mut wall.openings) {
            if let Some(now) = opening.sensor.as_ref().and_then(|sensor| pairs.get(sensor)) {
                opening.sensor = Some(now.clone());
            }
        }
    }
    plan.keep_originals();
}

/// The entities of `entities` that `value` names, anywhere in its text: a field that is one
/// (`"entity": "light.hall"`) or an expression that mentions one (`num('sensor.hall') < 30`).
pub(super) fn named_in(value: &Value, entities: &BTreeSet<EntityId>) -> BTreeSet<EntityId> {
    let mut found = BTreeSet::new();
    let mut look = |text: &str| {
        for entity in entities {
            if !occurrences(text, entity.as_str()).is_empty() {
                found.insert(entity.clone());
            }
        }
    };
    walk(value, &mut look);
    found
}

fn walk(value: &Value, look: &mut impl FnMut(&str)) {
    match value {
        Value::String(text) => look(text),
        Value::Array(values) => values.iter().for_each(|value| walk(value, look)),
        Value::Object(fields) => fields.values().for_each(|value| walk(value, look)),
        _ => {}
    }
}

/// Renames every whole mention of an entity in `pairs`, anywhere in `value`'s text. Keys are
/// left alone: they're the names of nodes and helpers, not entities. Says whether anything
/// changed.
pub(super) fn rewrite(value: &mut Value, pairs: &BTreeMap<EntityId, EntityId>) -> bool {
    match value {
        Value::String(text) => {
            let mut changed = false;
            for (was, now) in pairs {
                let at = occurrences(text, was.as_str());
                if at.is_empty() {
                    continue;
                }
                // From the end, so the places found first still point where they did.
                for start in at.into_iter().rev() {
                    text.replace_range(start..start + was.as_str().len(), now.as_str());
                }
                changed = true;
            }
            changed
        }
        Value::Array(values) => values
            .iter_mut()
            .fold(false, |changed, value| rewrite(value, pairs) | changed),
        Value::Object(fields) => fields
            .values_mut()
            .fold(false, |changed, value| rewrite(value, pairs) | changed),
        _ => false,
    }
}

/// Where `id` is mentioned whole in `text`: not as the start of a longer id
/// (`sensor.hall` in `sensor.hall_2`) or the end of one.
fn occurrences(text: &str, id: &str) -> Vec<usize> {
    let part_of_id = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    text.match_indices(id)
        .filter(|(start, _)| {
            let before = text[..*start].chars().next_back();
            let after = text[start + id.len()..].chars().next();
            !before.is_some_and(|c| part_of_id(c) || c == '.') && !after.is_some_and(part_of_id)
        })
        .map(|(start, _)| start)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> BTreeSet<EntityId> {
        list.iter().map(|id| id.parse().expect("valid")).collect()
    }

    /// The markers that stood for the device that steps aside stand for the one that takes
    /// over, and where it is stays decided by the marker that decided it before: the stepping
    /// aside one's, when it had one.
    #[test]
    fn the_floorplan_follows_the_device_handed_over() {
        use irori_types::{Floorplan, Level, PlacedDevice, Point};
        let (from, to): (DeviceId, DeviceId) = (
            "hub_plug".parse().expect("valid"),
            "here_plug".parse().expect("valid"),
        );
        let at = |device: &DeviceId, x: i32, copy: bool| PlacedDevice {
            copy,
            ..PlacedDevice::new(device.clone(), Point::new(x, 0))
        };
        let helper = PlacedDevice {
            device: None,
            entity: Some("switch.kettle_group".parse().expect("valid")),
            ..at(&from, 40, false)
        };
        let plan_of = |devices: Vec<PlacedDevice>| Floorplan {
            floors: [(
                "ground".parse().expect("valid"),
                Level {
                    devices,
                    ..Level::default()
                },
            )]
            .into_iter()
            .collect(),
        };
        let markers = |plan: &Floorplan| -> Vec<(Option<String>, i32, bool)> {
            plan.floors
                .values()
                .flat_map(|level| &level.devices)
                .map(|marker| {
                    (
                        marker.device.as_ref().map(ToString::to_string),
                        marker.at.x,
                        marker.copy,
                    )
                })
                .collect()
        };
        let own = |x: i32, copy: bool| (Some(to.to_string()), x, copy);

        let pairs: BTreeMap<EntityId, EntityId> = [(
            "binary_sensor.hub_door".parse().expect("valid"),
            "binary_sensor.here_door".parse().expect("valid"),
        )]
        .into();
        let door = |sensor: &str| irori_types::Wall {
            openings: vec![irori_types::Opening {
                sensor: Some(sensor.parse().expect("valid")),
                ..irori_types::Opening::new(irori_types::OpeningKind::Door, 50, 80)
            }],
            ..irori_types::Wall::new(Point::new(0, 0), Point::new(300, 0))
        };
        let sensors = |plan: &Floorplan| -> Vec<String> {
            plan.floors
                .values()
                .flat_map(|level| &level.walls)
                .flat_map(|wall| &wall.openings)
                .filter_map(|opening| opening.sensor.as_ref().map(ToString::to_string))
                .collect()
        };

        // Both drawn: the bridged one's spot is where it is, the plug's own becomes a copy. The
        // door its sensor said was open is told by the one standing for it; another isn't.
        let mut plan = plan_of(vec![
            at(&from, 10, false),
            at(&from, 20, true),
            at(&to, 30, false),
            helper.clone(),
        ]);
        for level in plan.floors.values_mut() {
            level.walls = vec![door("binary_sensor.hub_door"), door("binary_sensor.other")];
        }
        repoint_plan(&mut plan, &from, &to, &pairs);
        assert_eq!(
            markers(&plan),
            [
                own(10, false),
                own(20, true),
                own(30, true),
                (None, 40, false)
            ]
        );
        assert_eq!(
            sensors(&plan),
            ["binary_sensor.here_door", "binary_sensor.other"]
        );

        // Only a copy of the bridged one: the plug's own spot still decides.
        let mut plan = plan_of(vec![at(&from, 20, true), at(&to, 30, false)]);
        repoint_plan(&mut plan, &from, &to, &pairs);
        assert_eq!(markers(&plan), [own(20, true), own(30, false)]);

        // Only copies, of the bridged one: one of them becomes where it is.
        let mut plan = plan_of(vec![at(&from, 20, true)]);
        repoint_plan(&mut plan, &from, &to, &pairs);
        assert_eq!(markers(&plan), [own(20, false)]);

        // A plan without either is left as it was.
        let mut plan = plan_of(vec![helper]);
        let before = plan.clone();
        repoint_plan(&mut plan, &from, &to, &pairs);
        assert_eq!(plan, before);
    }

    fn entity(id: &str, name: &str, capabilities: Value) -> Entity {
        serde_json::from_value(json!({
            "id": id,
            "protocol": "test",
            "unique_id": id,
            "name": name,
            "capabilities": capabilities,
        }))
        .expect("an entity")
    }

    /// Two entities stand for each other only when an automation reading one would read the
    /// same thing in the other: a reading of the same type, in the same unit, of the same
    /// class. Kind alone is never enough.
    #[test]
    fn entities_are_paired_only_when_they_read_alike() {
        let link = json!({ "kind": "sensor", "value_type": "number", "unit": "lqi" });
        let power = |unit: &str| json!({ "kind": "sensor", "value_type": "number", "unit": unit, "device_class": "power" });
        let ha = [
            entity("sensor.ha_link", "Link quality", link.clone()),
            entity("sensor.ha_power", "Power", power("W")),
            entity("switch.ha_plug", "Plug", json!({ "kind": "switch" })),
        ];
        let z2m = [
            entity(
                "sensor.z2m_action",
                "Action",
                json!({ "kind": "sensor", "value_type": "text" }),
            ),
            entity("sensor.z2m_power", "Power", power("kW")),
            entity("switch.z2m_plug", "Switch", json!({ "kind": "switch" })),
        ];
        let ids = |pairs: BTreeMap<EntityId, EntityId>| -> Vec<(String, String)> {
            pairs
                .into_iter()
                .map(|(one, other)| (one.to_string(), other.to_string()))
                .collect()
        };
        // A number of link quality isn't a text "action", and watts aren't kilowatts.
        assert_eq!(
            ids(pair_up(&ha, &z2m)),
            [("switch.ha_plug".to_owned(), "switch.z2m_plug".to_owned())]
        );

        // The same reading in the same unit, with no class on either: one each, so paired.
        let other = [entity("sensor.z2m_link", "Linkquality", link)];
        assert_eq!(
            ids(pair_up(&ha[..1], &other)),
            [("sensor.ha_link".to_owned(), "sensor.z2m_link".to_owned())]
        );
    }

    #[test]
    fn only_whole_mentions_are_renamed() {
        let pairs: BTreeMap<EntityId, EntityId> = [(
            "sensor.ha_temp".parse().expect("valid"),
            "sensor.esphome_temp".parse().expect("valid"),
        )]
        .into();
        let mut flow = json!({
            "nodes": {
                "sensor.ha_temp": { "entity": "sensor.ha_temp" },
                "warm": { "expr": "num('sensor.ha_temp') > 20 && num('sensor.ha_temp_2') > 0" },
                "other": { "expr": "num('binary_sensor.ha_temp') > 0 || x.sensor.ha_temp" },
            }
        });
        assert!(rewrite(&mut flow, &pairs));
        assert_eq!(
            flow,
            json!({
                "nodes": {
                    "sensor.ha_temp": { "entity": "sensor.esphome_temp" },
                    "warm": { "expr": "num('sensor.esphome_temp') > 20 && num('sensor.ha_temp_2') > 0" },
                    "other": { "expr": "num('binary_sensor.ha_temp') > 0 || x.sensor.ha_temp" },
                }
            })
        );
        assert!(!rewrite(&mut flow, &pairs), "nothing left to rename");
        assert!(named_in(&flow, &ids(&["sensor.ha_temp"])).is_empty());
        assert_eq!(
            named_in(&flow, &ids(&["sensor.esphome_temp", "light.x"])),
            ids(&["sensor.esphome_temp"])
        );
    }
}
