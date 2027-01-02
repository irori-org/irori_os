//! What replacing a device with a different one would involve (`docs/specs/api.md` §3, issue
//! #115): which of the old device's entities the new one has a like for, which a person would have
//! to choose between, and what names the old ones.
//!
//! It is a preview and nothing else. No id, name, room, reading or file changes, and nothing here
//! can carry a replacement out. Unlike a handover (`handover.rs`) the two are not the same
//! hardware, so what is left over is never paired by elimination: two sensors that read alike may
//! be in two different places.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use irori_types::{DeviceId, Entity, EntityId, Name, Timestamp, same_name};
use serde::Serialize;

use super::handover::{
    Left, Pair, Side, Uses, automations_using, doors_using, entities_of, extension_name,
    helpers_using, side_of, what_it_is,
};
use super::{AppState, query_value, refused};

#[derive(Debug, Serialize)]
struct Preview {
    from: Side,
    to: Side,
    /// When the old device is forgotten, with its history, for one that is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    expires: Option<Timestamp>,
    matched: Vec<Match>,
    ambiguous: Vec<Choice>,
    /// Entities of the old device with nothing like them on the new one.
    unmatched: Vec<Left>,
    /// Entities of the new device that nothing on the old one is like.
    only_new: Vec<Left>,
    automations: Vec<Uses>,
    /// Why `automations` is empty when they couldn't be read: not that there are none.
    #[serde(skip_serializing_if = "Option::is_none")]
    automations_unread: Option<String>,
    helpers: Vec<Uses>,
    floorplan: OnPlan,
}

#[derive(Debug, Serialize)]
struct Match {
    #[serde(flatten)]
    pair: Pair,
    /// They read alike, but not everything they can do or say of themselves is the same: a lamp
    /// without the other's colours, a meter that counts differently.
    differs: bool,
}

/// An entity of the old device that a person has to choose for.
#[derive(Debug, Serialize)]
struct Choice {
    #[serde(flatten)]
    entity: Left,
    candidates: Vec<Left>,
}

/// Where the old device is on the floorplan.
#[derive(Debug, Serialize)]
struct OnPlan {
    /// How many markers stand for it.
    markers: usize,
    /// Its entities that say whether a door or window is open.
    openings: Vec<EntityId>,
}

/// `GET /api/devices/{id}/replacement?to=<device id>`: what replacing this device with that one
/// would involve.
pub(super) async fn preview(
    State(state): State<AppState>,
    Path(id): Path<DeviceId>,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(to) = query_value(query.as_deref(), "to") else {
        return refused(
            StatusCode::BAD_REQUEST,
            "say which device takes its place: `?to=<device id>`".to_owned(),
        );
    };
    let to = match DeviceId::try_from(to.as_str()) {
        Ok(to) => to,
        Err(error) => return refused(StatusCode::BAD_REQUEST, error.to_string()),
    };
    match preview_of(&state, &id, &to).await {
        Ok(preview) => Json(preview).into_response(),
        Err((status, why)) => refused(status, why),
    }
}

async fn preview_of(
    state: &AppState,
    id: &DeviceId,
    to: &DeviceId,
) -> Result<Preview, (StatusCode, String)> {
    if id == to {
        return Err((
            StatusCode::BAD_REQUEST,
            "a device cannot replace itself".to_owned(),
        ));
    }
    let core = &state.0.core;
    // whole-home: replacing a device is an owner's
    let devices = core.devices();
    let in_home = |id: &DeviceId| devices.iter().any(|device| &device.id == id);
    let nobody = |id: &DeviceId| (StatusCode::NOT_FOUND, format!("there is no device `{id}`"));
    if !in_home(to) {
        return Err(nobody(to));
    }
    let theirs = entities_of(core, to);
    let (from, expires, old, sorted) = if in_home(id) {
        let mine = entities_of(core, id);
        let sorted = sort_out(&mine, &theirs);
        let old = mine.iter().map(left).collect::<Vec<_>>();
        (side_of(core, id, &devices, None), None, old, sorted)
    } else if let Some(gone) = core.gone_devices().remove(id) {
        let old: Vec<Left> = gone
            .entities
            .keys()
            .map(|id| Left {
                id: id.clone(),
                name: Name::try_from(id.as_str()).expect("an id is a name"),
            })
            .collect();
        let side = Side {
            id: id.clone(),
            through: extension_name(core, gone.protocol.as_str()),
            name: gone.name.clone(),
        };
        let sorted = by_kind(gone.entities.keys(), &theirs);
        (side, Some(gone.expires()), old, sorted)
    } else {
        return Err(nobody(id));
    };
    if core.same_hardware(id, to) {
        return Err((
            StatusCode::CONFLICT,
            format!(
                "{} is the same device reached another way: hand it over instead",
                from.name
            ),
        ));
    }

    let named: BTreeSet<EntityId> = old.iter().map(|entity| entity.id.clone()).collect();
    let (automations, automations_unread) = match automations_using(core, &named).await {
        Ok(found) => (found.into_iter().map(|found| found.uses).collect(), None),
        Err(why) => (Vec::new(), Some(why)),
    };
    let helpers = helpers_using(state, &named).await;
    // whole-home: replacing a device is an owner's
    let plan = core.floorplan();
    let floorplan = OnPlan {
        markers: plan
            .floors
            .values()
            .flat_map(|level| &level.devices)
            .filter(|marker| {
                marker.device.as_ref() == Some(id)
                    || marker.entity.as_ref().is_some_and(|e| named.contains(e))
            })
            .count(),
        openings: doors_using(&plan, &named)
            .into_iter()
            .flat_map(|uses| uses.entities)
            .collect(),
    };

    let (mut matched, mut ambiguous, mut unmatched) = (Vec::new(), Vec::new(), Vec::new());
    for entity in old {
        match sorted.get(&entity.id) {
            Some(Like::One { to, differs }) => matched.push(Match {
                pair: Pair {
                    from: entity.id,
                    to: to.id.clone(),
                    name: entity.name,
                    to_name: to.name.clone(),
                },
                differs: *differs,
            }),
            Some(Like::Several(candidates)) => ambiguous.push(Choice {
                entity,
                candidates: candidates.iter().copied().map(left).collect(),
            }),
            None => unmatched.push(entity),
        }
    }
    let spoken_for: BTreeSet<&EntityId> = sorted
        .values()
        .flat_map(|like| match like {
            Like::One { to, .. } => vec![&to.id],
            Like::Several(candidates) => candidates.iter().map(|entity| &entity.id).collect(),
        })
        .collect();
    let only_new = theirs
        .iter()
        .filter(|entity| !spoken_for.contains(&entity.id))
        .map(left)
        .collect();
    Ok(Preview {
        to: side_of(core, to, &devices, None),
        from,
        expires,
        matched,
        ambiguous,
        unmatched,
        only_new,
        automations,
        automations_unread,
        helpers,
        floorplan,
    })
}

fn left(entity: &Entity) -> Left {
    Left {
        id: entity.id.clone(),
        name: entity.name.clone(),
    }
}

/// What the new device has that is like an entity of the old one.
#[derive(Debug)]
enum Like<'a> {
    One {
        to: &'a Entity,
        differs: bool,
    },
    /// One or more that may be it: a person has to say.
    Several(Vec<&'a Entity>),
}

/// What on the new device is like each entity of the old one; an entity with nothing like it is
/// left out. Alike is what a handover calls alike: the same kind and class, with readings of the
/// same type in the same unit. Two are matched when they are the only ones alike on their devices,
/// or the only ones alike with their name; first among those of the same standing (a diagnostic
/// with a diagnostic), then whatever their standing. Anything else that is alike is for a person
/// to choose, even where only one is left.
fn sort_out<'a>(old: &[Entity], new: &'a [Entity]) -> BTreeMap<EntityId, Like<'a>> {
    let what = |entity: &Entity| what_it_is(entity).0.key();
    let with_standing = |entity: &Entity| {
        let (what, standing) = what_it_is(entity);
        format!("{}|{standing:?}", what.key())
    };
    let ways: [&dyn Fn(&Entity) -> String; 2] = [&with_standing, &what];
    let mut alike = BTreeMap::new();
    let mut taken: BTreeSet<&EntityId> = BTreeSet::new();
    for way in ways {
        for one in old {
            if alike.contains_key(&one.id) {
                continue;
            }
            let key = way(one);
            let mine: Vec<&Entity> = old.iter().filter(|other| way(other) == key).collect();
            let theirs: Vec<&Entity> = new.iter().filter(|other| way(other) == key).collect();
            let named = |entity: &&&Entity| same_name(&entity.name, &one.name);
            let found = match (mine.as_slice(), theirs.as_slice()) {
                ([_], [only]) => Some(*only),
                _ if mine.iter().filter(named).count() == 1 => {
                    let mut same = theirs.iter().filter(named);
                    same.next().filter(|_| same.next().is_none()).copied()
                }
                _ => None,
            };
            if let Some(to) = found.filter(|to| !taken.contains(&to.id)) {
                taken.insert(&to.id);
                let differs = one.capabilities != to.capabilities;
                alike.insert(one.id.clone(), Like::One { to, differs });
            }
        }
    }
    for one in old {
        let candidates: Vec<&Entity> = new
            .iter()
            .filter(|other| !taken.contains(&other.id) && what(other) == what(one))
            .collect();
        if !candidates.is_empty() {
            alike
                .entry(one.id.clone())
                .or_insert(Like::Several(candidates));
        }
    }
    alike
}

/// The same for a device that is gone. Only its entities' ids are kept, and those say no more
/// than their kind, so nothing is matched: a person chooses among those of the same kind.
fn by_kind<'a, 'b>(
    old: impl Iterator<Item = &'b EntityId>,
    new: &'a [Entity],
) -> BTreeMap<EntityId, Like<'a>> {
    old.filter_map(|id| {
        let candidates: Vec<&Entity> = new
            .iter()
            .filter(|entity| entity.id.kind() == id.kind())
            .collect();
        (!candidates.is_empty()).then(|| (id.clone(), Like::Several(candidates)))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn temperature(id: &str, name: &str, category: Option<&str>) -> Entity {
        let mut entity = json!({
            "id": id,
            "protocol": "test",
            "unique_id": id,
            "name": name,
            "capabilities": {
                "kind": "sensor", "value_type": "number", "device_class": "temperature",
                "unit": "°C",
            },
        });
        if let Some(category) = category {
            entity["entity_category"] = category.into();
        }
        serde_json::from_value(entity).expect("an entity")
    }

    /// Each old entity with what it was matched with, or what there is to choose from.
    fn sorted(old: &[Entity], new: &[Entity]) -> Value {
        sort_out(old, new)
            .into_iter()
            .map(|(id, like)| {
                let like = match like {
                    Like::One { to, .. } => json!(to.id),
                    Like::Several(several) => several.iter().map(|one| json!(one.id)).collect(),
                };
                (id.to_string(), like)
            })
            .collect()
    }

    #[test]
    fn several_alike_are_matched_by_name_and_what_is_left_is_not() {
        let old = [
            temperature("sensor.old_a", "Left", None),
            temperature("sensor.old_b", "Right", None),
        ];
        let new = [
            temperature("sensor.new_a", "left", None),
            temperature("sensor.new_b", "Outdoor", None),
        ];
        assert_eq!(
            sorted(&old, &new),
            json!({ "sensor.old_a": "sensor.new_a", "sensor.old_b": ["sensor.new_b"] })
        );
    }

    #[test]
    fn one_new_entity_is_not_matched_with_two_old_ones() {
        let old = [
            temperature("sensor.old_a", "Temperature", None),
            temperature("sensor.old_b", "Temperature", None),
        ];
        let new = [temperature("sensor.new", "Temperature", None)];
        assert_eq!(
            sorted(&old, &new),
            json!({ "sensor.old_a": ["sensor.new"], "sensor.old_b": ["sensor.new"] })
        );
        assert_eq!(
            sorted(&new, &old),
            json!({ "sensor.new": ["sensor.old_a", "sensor.old_b"] })
        );
    }

    /// The room's temperature is the room's, and the chip's own is the chip's; the chip's has
    /// nothing to be once the only other one is taken.
    #[test]
    fn standing_tells_a_reading_from_a_diagnostic() {
        let old = [
            temperature("sensor.old_chip", "Chip", Some("diagnostic")),
            temperature("sensor.old_room", "Room", None),
        ];
        let new = [
            temperature("sensor.new_room", "Temperature", None),
            temperature("sensor.new_chip", "Processor", Some("diagnostic")),
        ];
        assert_eq!(
            sorted(&old, &new),
            json!({ "sensor.old_chip": "sensor.new_chip", "sensor.old_room": "sensor.new_room" })
        );
        assert_eq!(
            sorted(&old, &new[..1]),
            json!({ "sensor.old_room": "sensor.new_room" })
        );
    }
}
