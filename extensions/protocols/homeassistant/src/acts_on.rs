//! What one of Home Assistant's automations acts on, for warning about an Irori flow that acts
//! on the same device (issue #224).
//!
//! [`acted_on`] reads the actions of an automation's setup and nothing else of it: a sensor that
//! only starts the automation is not acted on. [`Reach`] is what turns the devices, areas, floors
//! and labels an action may name into entities, as Home Assistant itself does.
//!
//! Left out, as the actions alone don't say it: a target worked out by a template, and what a
//! script the automation runs does. An automation made from a blueprint is read like any other:
//! Home Assistant gives its actions with the blueprint's inputs filled in.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Map, Value};

use crate::model::{Bridged, HaState, Registry, domain};

/// The keys an action names what it acts on by, besides `entity_id`.
const PLACES: [&str; 4] = ["device_id", "area_id", "floor_id", "label_id"];

/// Domains whose actions only write something down, whatever entity they name.
const WRITES_DOWN: [&str; 4] = ["logbook", "logger", "recorder", "system_log"];

/// Actions that read an entity and don't change it.
const READS: [&str; 4] = [
    "homeassistant.update_entity",
    "homeassistant.reload_config_entry",
    "camera.snapshot",
    "camera.record",
];

/// The kinds `homeassistant.turn_on`, `turn_off` and `toggle` all reach. Home Assistant skips an
/// entity whose kind has no such action of its own.
const SWITCHED: [&str; 11] = [
    "automation",
    "climate",
    "fan",
    "humidifier",
    "input_boolean",
    "light",
    "media_player",
    "remote",
    "script",
    "siren",
    "switch",
];

/// Kinds whose own actions Home Assistant carries out only on entities of that kind, whatever
/// else a group in the target holds. `tts` is left out: its older actions name the player to
/// speak on.
const KINDS: [&str; 38] = [
    "alarm_control_panel",
    "assist_satellite",
    "automation",
    "button",
    "calendar",
    "camera",
    "climate",
    "counter",
    "cover",
    "date",
    "datetime",
    "fan",
    "humidifier",
    "image",
    "input_boolean",
    "input_button",
    "input_datetime",
    "input_number",
    "input_select",
    "input_text",
    "lawn_mower",
    "light",
    "lock",
    "media_player",
    "number",
    "remote",
    "scene",
    "select",
    "siren",
    "switch",
    "text",
    "time",
    "timer",
    "todo",
    "update",
    "vacuum",
    "valve",
    "water_heater",
];

/// How many groups and scenes inside one another are followed.
const DEEPEST: usize = 8;

/// One of Home Assistant's entities, and where it is.
#[derive(Debug, Clone, Default)]
struct Placed {
    /// The integration it comes from.
    platform: String,
    device: Option<String>,
    /// The device its device is a part of: an action on that one reaches it too.
    parent: Option<String>,
    /// Its own area, or else its device's, or else its device's parent's.
    area: Option<String>,
    /// Its own labels: an action on one reaches it even when it's a setting or a diagnostic.
    labels: BTreeSet<String>,
    /// Its device's labels, its device's parent's and its area's.
    around: BTreeSet<String>,
    hidden: bool,
    /// Whether it's one of its device's settings or diagnostics, which an action on the device
    /// or the area leaves out, as it does hidden entities.
    secondary: bool,
}

/// What an automation acts on, as Irori knows it: `unique_id`s of what was brought over, sorted.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Acted {
    /// The very entities it acts on.
    pub on: Vec<String>,
    /// The others of a device it acts on through an entity that was not brought over: a hidden
    /// one, or one of a kind Irori doesn't have.
    pub beside: Vec<String>,
    /// Groups and scenes that hold something it acts on.
    pub within: Vec<String>,
}

/// Which entities a target reaches, from Home Assistant's registries.
#[derive(Debug, Clone, Default)]
pub struct Reach {
    entities: BTreeMap<String, Placed>,
    /// Each entity's `entity_id` by its registry entry's own id, which device actions name.
    by_registry_id: HashMap<String, String>,
    floor_of_area: HashMap<String, String>,
    /// The devices an older device was split into, by its id ([`Registry::splits`]).
    splits: HashMap<String, Vec<String>>,
    /// What a group or a scene acts on: the entities its state lists.
    members: HashMap<String, Vec<String>>,
    /// The `unique_id` in Irori of each entity brought over.
    brought: HashMap<String, String>,
}

impl Reach {
    pub fn new(registry: &Registry, brought: &[Bridged]) -> Self {
        let devices: HashMap<&str, _> = registry
            .devices
            .iter()
            .map(|device| (device.id.as_str(), device))
            .collect();
        let areas: HashMap<&str, _> = registry
            .areas
            .iter()
            .map(|area| (area.area_id.as_str(), area))
            .collect();
        let mut entities = BTreeMap::new();
        let mut by_registry_id = HashMap::new();
        for entity in registry.entities.iter().filter(|e| e.disabled_by.is_none()) {
            let device = entity.device_id.as_deref().and_then(|id| devices.get(id));
            let parent = device
                .and_then(|device| device.parent_device_id.as_deref())
                .and_then(|id| devices.get(id));
            let area = entity
                .area_id
                .clone()
                .or_else(|| device.and_then(|device| device.area_id.clone()))
                .or_else(|| parent.and_then(|parent| parent.area_id.clone()));
            let around = device
                .into_iter()
                .chain(parent)
                .map(|device| &device.labels)
                .chain(
                    area.as_deref()
                        .and_then(|id| areas.get(id))
                        .map(|area| &area.labels),
                )
                .flatten()
                .cloned()
                .collect();
            by_registry_id.insert(entity.id.clone(), entity.entity_id.clone());
            entities.insert(
                entity.entity_id.clone(),
                Placed {
                    platform: entity.platform.clone(),
                    device: entity.device_id.clone(),
                    parent: parent.map(|parent| parent.id.clone()),
                    area,
                    labels: entity.labels.iter().cloned().collect(),
                    around,
                    hidden: entity.hidden_by.is_some(),
                    secondary: entity.entity_category.is_some(),
                },
            );
        }
        // Some entities have a state and no registry entry (a group written in YAML): `all`
        // reaches them, and so does their own name.
        for entity_id in registry.states.keys() {
            entities.entry(entity_id.clone()).or_default();
        }
        Self {
            entities,
            by_registry_id,
            floor_of_area: registry
                .areas
                .iter()
                .filter_map(|area| Some((area.area_id.clone(), area.floor_id.clone()?)))
                .collect(),
            splits: registry.splits.clone(),
            members: members(&registry.states),
            brought: brought
                .iter()
                .map(|b| {
                    (
                        b.entity_id.clone(),
                        b.description.unique_id.as_str().to_owned(),
                    )
                })
                .collect(),
        }
    }

    /// The same, with the groups and scenes as `states` has them now. Editing a group or a scene
    /// changes its state and none of the registries, so nothing else says its members changed.
    pub fn with_states(&self, states: &HashMap<String, HaState>) -> Self {
        Self {
            members: members(states),
            ..self.clone()
        }
    }

    /// What `setup`'s actions act on.
    pub fn acted_on(&self, setup: &Value) -> Acted {
        let acted = acted_on(setup, self);
        let device_of = |id: &String| self.entities.get(id)?.device.as_ref();
        let devices: BTreeSet<&String> = acted.iter().filter_map(device_of).collect();
        let left_out: BTreeSet<&String> = acted
            .iter()
            .filter(|id| !self.brought.contains_key(*id))
            .filter_map(device_of)
            .collect();
        let mut out = Acted::default();
        for (entity_id, unique_id) in &self.brought {
            if acted.contains(entity_id) {
                out.on.push(unique_id.clone());
                continue;
            }
            if device_of(entity_id).is_some_and(|device| left_out.contains(device)) {
                out.beside.push(unique_id.clone());
            }
            if self.members.contains_key(entity_id) {
                let mut held = BTreeSet::new();
                self.add(entity_id, 0, &mut held);
                if held.iter().any(|member| {
                    acted.contains(member)
                        || device_of(member).is_some_and(|device| devices.contains(device))
                }) {
                    out.within.push(unique_id.clone());
                }
            }
        }
        out.on.sort();
        out.beside.sort();
        out.within.sort();
        out
    }

    /// Adds `named` (an `entity_id`, or a registry entry's own id) and, for a group or a scene,
    /// what it acts on.
    fn add(&self, named: &str, deep: usize, found: &mut BTreeSet<String>) {
        let entity_id = self
            .by_registry_id
            .get(named)
            .map_or(named, String::as_str)
            .to_owned();
        if !found.insert(entity_id.clone()) || deep >= DEEPEST {
            return;
        }
        for member in self.members.get(&entity_id).into_iter().flatten() {
            self.add(member, deep + 1, found);
        }
    }

    /// The entities `named` stands for in a target: itself, or what a `group.` holds, which Home
    /// Assistant puts in the group's place before anything else.
    fn expand(&self, named: &str, seen: &mut BTreeSet<String>, found: &mut BTreeSet<String>) {
        let entity_id = self.by_registry_id.get(named).map_or(named, String::as_str);
        match self.members.get(entity_id) {
            Some(members) if domain(entity_id) == "group" => {
                if seen.insert(entity_id.to_owned()) {
                    for member in members {
                        self.expand(member, seen, found);
                    }
                }
            }
            _ => {
                found.insert(entity_id.to_owned());
            }
        }
    }

    /// The entities of `place` (a device, an area, a floor or a label, by `key`). An action
    /// leaves out hidden ones and its devices' settings; `every` one is for what a target
    /// excludes.
    fn at<'a>(
        &'a self,
        key: &'a str,
        place: &'a str,
        every: bool,
    ) -> impl Iterator<Item = &'a String> {
        let split = self.splits.get(place).filter(|_| key == "device_id");
        let devices = split.map_or_else(
            || vec![place],
            |ids| ids.iter().map(String::as_str).collect(),
        );
        self.entities.iter().filter_map(move |(entity_id, placed)| {
            let there = match key {
                "device_id" => [&placed.device, &placed.parent]
                    .into_iter()
                    .flatten()
                    .any(|device| devices.contains(&device.as_str())),
                "area_id" => placed.area.as_deref() == Some(place),
                "floor_id" => placed
                    .area
                    .as_ref()
                    .and_then(|area| self.floor_of_area.get(area))
                    .is_some_and(|floor| floor == place),
                "label_id" => placed.around.contains(place),
                _ => false,
            };
            let labelled = key == "label_id" && placed.labels.contains(place);
            let reached = labelled || (there && (every || !placed.secondary));
            (reached && (every || !placed.hidden)).then_some(entity_id)
        })
    }

    /// Whether the action `of`.`name` reaches this one when it is on a place or on all: an
    /// entity of its kind or, for an integration's own action (`lifx.effect_pulse`), one of the
    /// integration's.
    fn takes(&self, of: &str, name: &str, entity_id: &str) -> bool {
        of_kind(of, name, entity_id)
            || (of != "homeassistant"
                && !KINDS.contains(&of)
                && self
                    .entities
                    .get(entity_id)
                    .is_some_and(|e| e.platform == of))
    }
}

/// What each group and scene acts on: the entities its state lists.
fn members(states: &HashMap<String, HaState>) -> HashMap<String, Vec<String>> {
    states
        .iter()
        .filter_map(|(entity_id, state)| {
            let listed: Vec<String> = state
                .attributes
                .get("entity_id")?
                .as_array()?
                .iter()
                .filter_map(|member| member.as_str().map(str::to_owned))
                .collect();
            (!listed.is_empty()).then(|| (entity_id.clone(), listed))
        })
        .collect()
}

/// Whether the action `of`.`name` reaches entities of this one's kind:
/// `light.turn_on` on a room does not touch the room's blinds, nor does
/// `homeassistant.turn_off`.
fn of_kind(of: &str, name: &str, entity_id: &str) -> bool {
    let kind = domain(entity_id);
    if of != "homeassistant" {
        return kind == of;
    }
    match name {
        "turn_on" => {
            SWITCHED.contains(&kind) || ["camera", "scene", "water_heater"].contains(&kind)
        }
        "turn_off" => SWITCHED.contains(&kind) || ["camera", "water_heater"].contains(&kind),
        "toggle" => SWITCHED.contains(&kind) || ["cover", "valve"].contains(&kind),
        _ => false,
    }
}

/// The `entity_id`s the actions of `setup` act on.
fn acted_on(setup: &Value, reach: &Reach) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let actions = [&setup["actions"], &setup["action"]]
        .into_iter()
        .find(|actions| !actions.is_null());
    if let Some(actions) = actions {
        steps(actions, reach, &mut found);
    }
    found
}

/// Reads steps in order: a list of them, or one on its own.
fn steps(value: &Value, reach: &Reach, found: &mut BTreeSet<String>) {
    match value {
        Value::Array(all) => {
            for one in all {
                steps(one, reach, found);
                // Nothing after a stop is ever done.
                if one.get("stop").is_some() && !switched_off(one) {
                    break;
                }
            }
        }
        Value::Object(step) if !switched_off(value) => read_step(step, reach, found),
        _ => {}
    }
}

/// Whether a step is switched off in Home Assistant, which also takes a boolean written as text
/// or a number. One a template switches may be on.
fn switched_off(step: &Value) -> bool {
    match &step["enabled"] {
        Value::Bool(on) => !on,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(text) => matches!(
            text.trim().to_lowercase().as_str(),
            "0" | "false" | "no" | "off" | "disable"
        ),
        _ => false,
    }
}

fn read_step(step: &Map<String, Value>, reach: &Reach, found: &mut BTreeSet<String>) {
    // Steps that hold other steps.
    if let Some(options) = step.get("choose") {
        let one = std::slice::from_ref(options);
        for option in options.as_array().map_or(one, Vec::as_slice) {
            if !switched_off(option) {
                steps(&option["sequence"], reach, found);
            }
        }
    }
    for key in ["default", "then", "else", "parallel", "sequence"] {
        if let Some(inner) = step.get(key) {
            steps(inner, reach, found);
        }
    }
    if let Some(repeat) = step.get("repeat") {
        steps(&repeat["sequence"], reach, found);
    }

    if let Some(scene) = step.get("scene") {
        for scene in names(scene) {
            reach.add(&scene, 0, found);
        }
        return;
    }
    let service = step
        .get("action")
        .or_else(|| step.get("service"))
        .and_then(Value::as_str);
    if let Some(service) = service {
        call(service.trim(), step, reach, found);
        return;
    }
    // A device action: the device, what to do, and mostly which of its entities. A condition on
    // a device is written much the same, and only checks it.
    if let (Some(device), Some(of)) = (
        step.get("device_id"),
        step.get("domain").and_then(Value::as_str),
    ) && !step.contains_key("condition")
        && !step.contains_key("trigger")
    {
        match step.get("entity_id") {
            Some(entity) => {
                for entity in names(entity) {
                    reach.add(&entity, 0, found);
                }
            }
            None => {
                for device in names(device) {
                    for entity_id in reach.at("device_id", &device, false) {
                        if domain(entity_id) == of {
                            reach.add(entity_id, 0, found);
                        }
                    }
                }
            }
        }
    }
}

/// A call of `service`. What it acts on may be under `target`, in its data, or beside it, as
/// older automations have it.
fn call(service: &str, step: &Map<String, Value>, reach: &Reach, found: &mut BTreeSet<String>) {
    let Some((of, name)) = service.split_once('.') else {
        return;
    };
    if WRITES_DOWN.contains(&of) || READS.contains(&service) || name.starts_with("get_") {
        return;
    }
    let parts = ["target", "data", "service_data", "data_template"]
        .into_iter()
        .filter_map(|key| step.get(key)?.as_object());
    let mut targeted = BTreeSet::new();
    let mut excluded = BTreeSet::new();
    for part in std::iter::once(step).chain(parts) {
        for named in part.get("entity_id").map(names).unwrap_or_default() {
            if named == "all" {
                let all = reach.entities.keys().filter(|id| reach.takes(of, name, id));
                targeted.extend(all.cloned());
            } else {
                reach.expand(&named, &mut BTreeSet::new(), &mut targeted);
            }
        }
        for key in PLACES {
            for place in part.get(key).map(names).unwrap_or_default() {
                let there = reach.at(key, &place, false);
                targeted.extend(there.filter(|id| reach.takes(of, name, id)).cloned());
            }
        }
        // What the target leaves out, since Home Assistant 2026.11: hidden entities and settings
        // too.
        if let Some(exclude) = part.get("exclude").and_then(Value::as_object) {
            for named in exclude.get("entity_id").map(names).unwrap_or_default() {
                reach.expand(&named, &mut BTreeSet::new(), &mut excluded);
            }
            for key in PLACES {
                for place in exclude.get(key).map(names).unwrap_or_default() {
                    excluded.extend(reach.at(key, &place, true).cloned());
                }
            }
        }
        for player in part
            .get("media_player_entity_id")
            .map(names)
            .unwrap_or_default()
        {
            reach.add(&player, 0, found);
        }
        // `scene.apply` sets these to the states it gives.
        if service == "scene.apply"
            && let Some(entities) = part.get("entities").and_then(Value::as_object)
        {
            for entity_id in entities.keys() {
                reach.add(entity_id, 0, found);
            }
        }
    }
    for entity_id in targeted.difference(&excluded) {
        // Home Assistant skips even an entity named outright, or held by a group, when its kind
        // has no such action. An integration's own action may be on entities of any kind, and so
        // may a script run by its name: they are what it is given.
        let by_kind = of == "homeassistant"
            || KINDS.contains(&of)
            || ["script.turn_on", "script.turn_off", "script.toggle"].contains(&service);
        if !by_kind || of_kind(of, name, entity_id) {
            reach.add(entity_id, 0, found);
        }
    }
}

/// The names in `value`: one, a list, or several in one text with commas between. One worked out
/// by a template is left out, as only Home Assistant knows what it comes to.
fn names(value: &Value) -> Vec<String> {
    match value {
        Value::String(text) if text.contains("{{") || text.contains("{%") => Vec::new(),
        Value::String(text) => text
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
        Value::Array(all) => all.iter().flat_map(names).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model;

    /// A kitchen (upstairs, labelled) with a lamp device and a loose blind, and a garage.
    fn reach() -> Reach {
        let entity = |id: &str, entity_id: &str, more: Value| {
            let mut entity = json!({ "id": id, "entity_id": entity_id });
            for (key, value) in more.as_object().expect("an object") {
                entity[key] = value.clone();
            }
            entity
        };
        let state = |entity_id: &str, members: Value| json!({ "entity_id": entity_id, "state": "on", "attributes": { "entity_id": members } });
        Reach::new(
            &Registry {
                floors: Vec::new(),
                areas: model::list(&json!([
                    { "area_id": "kitchen", "name": "Kitchen", "floor_id": "up", "labels": ["cosy"] },
                    { "area_id": "garage", "name": "Garage", "floor_id": null },
                ])),
                devices: model::list(&json!([
                    { "id": "lamp", "area_id": "kitchen", "labels": ["evening"] },
                    { "id": "door", "area_id": "garage" },
                ])),
                entities: model::list(&json!([
                    entity("r1", "light.lamp", json!({ "device_id": "lamp" })),
                    entity(
                        "r2",
                        "switch.lamp_led",
                        json!({ "device_id": "lamp", "entity_category": "config", "labels": ["led"] })
                    ),
                    entity("r3", "sensor.lamp_power", json!({ "device_id": "lamp" })),
                    entity("r4", "cover.blind", json!({ "area_id": "kitchen" })),
                    entity(
                        "r5",
                        "cover.door",
                        json!({ "device_id": "door", "labels": ["evening"] })
                    ),
                    entity(
                        "r6",
                        "light.moved",
                        json!({ "device_id": "lamp", "area_id": "garage" })
                    ),
                    entity(
                        "r7",
                        "light.gone",
                        json!({ "area_id": "kitchen", "disabled_by": "user" })
                    ),
                    entity(
                        "r8",
                        "light.hidden",
                        json!({ "area_id": "kitchen", "hidden_by": "user" })
                    ),
                    entity("r9", "media_player.radio", json!({})),
                ])),
                states: model::states(&json!([
                    state("light.group", json!(["light.lamp", "light.moved"])),
                    state(
                        "group.everything",
                        json!(["light.group", "cover.blind", "group.everything"])
                    ),
                    state("scene.evening", json!(["light.lamp"])),
                ])),
                splits: HashMap::new(),
            },
            &[],
        )
    }

    fn acted(actions: Value) -> Vec<String> {
        acted_on(&json!({ "actions": actions }), &reach())
            .into_iter()
            .collect()
    }

    #[test]
    fn what_starts_or_is_checked_by_an_automation_is_not_acted_on() {
        let setup = json!({
            "triggers": [{ "trigger": "state", "entity_id": "cover.door" }],
            "conditions": [{ "condition": "state", "entity_id": "cover.blind", "state": "open" }],
            "actions": [
                { "condition": "state", "entity_id": "media_player.radio", "state": "on" },
                { "condition": "device", "device_id": "door", "domain": "cover", "entity_id": "r5", "type": "is_open" },
                { "wait_for_trigger": [{ "trigger": "state", "entity_id": "cover.door" }] },
                { "action": "light.turn_on", "target": { "entity_id": "light.lamp" } },
            ],
        });
        assert_eq!(
            acted_on(&setup, &reach()),
            BTreeSet::from(["light.lamp".to_owned()])
        );
    }

    #[test]
    fn an_entity_is_read_wherever_an_action_may_name_it() {
        for action in [
            json!({ "action": "light.turn_on", "target": { "entity_id": "light.lamp" } }),
            json!({ "service": "light.turn_on", "entity_id": ["light.lamp"] }),
            json!({ "service": "light.turn_on", "data": { "entity_id": "light.lamp" } }),
            json!({ "service": "light.turn_on", "data_template": { "entity_id": "light.lamp", "brightness": "{{ 5 }}" } }),
            json!({ "device_id": "lamp", "domain": "light", "type": "toggle", "entity_id": "r1" }),
            json!({ "device_id": "lamp", "domain": "light", "type": "toggle", "entity_id": "light.lamp" }),
            json!({ "action": "scene.apply", "data": { "entities": { "light.lamp": "on" } } }),
        ] {
            assert_eq!(acted(json!([action.clone()])), ["light.lamp"], "{action}");
        }
        assert_eq!(
            acted(json!({ "action": "cover.open_cover", "entity_id": "cover.blind, cover.door" })),
            ["cover.blind", "cover.door"]
        );
        assert_eq!(
            acted(
                json!([{ "action": "tts.speak", "data": { "media_player_entity_id": "media_player.radio" } }])
            ),
            ["media_player.radio"]
        );
        // The older name for the list of actions.
        assert_eq!(
            acted_on(
                &json!({ "action": { "service": "light.turn_on", "entity_id": "light.lamp" } }),
                &reach()
            ),
            BTreeSet::from(["light.lamp".to_owned()])
        );
    }

    #[test]
    fn a_device_an_area_a_floor_and_a_label_reach_their_entities_of_that_kind() {
        let on =
            |target: Value, service: &str| acted(json!([{ "action": service, "target": target }]));
        // Not its setting, nor the blind; the light with an area of its own is in that one.
        assert_eq!(
            on(json!({ "device_id": "lamp" }), "light.turn_on"),
            ["light.lamp", "light.moved"]
        );
        assert_eq!(
            on(json!({ "area_id": "kitchen" }), "light.turn_on"),
            ["light.lamp"]
        );
        assert_eq!(
            on(json!({ "area_id": ["garage"] }), "light.turn_on"),
            ["light.moved"]
        );
        assert_eq!(
            on(json!({ "floor_id": "up" }), "cover.close_cover"),
            ["cover.blind"]
        );
        assert_eq!(
            on(json!({ "label_id": "evening" }), "cover.close_cover"),
            ["cover.door"]
        );
        assert_eq!(
            on(json!({ "label_id": "cosy" }), "homeassistant.turn_off"),
            ["light.lamp"]
        );
        // A setting is reached by a label of its own.
        assert_eq!(
            on(json!({ "label_id": "led" }), "switch.turn_off"),
            ["switch.lamp_led"]
        );
        assert_eq!(
            on(json!({ "entity_id": "all" }), "cover.close_cover"),
            ["cover.blind", "cover.door"]
        );
        // A device action on the whole device.
        assert_eq!(
            acted(json!([{ "device_id": "door", "domain": "cover", "type": "open" }])),
            ["cover.door"]
        );
    }

    #[test]
    fn a_group_and_a_scene_act_on_what_they_hold() {
        assert_eq!(
            acted(
                json!([{ "action": "homeassistant.turn_off", "target": { "entity_id": "group.everything" } }])
            ),
            ["light.group", "light.lamp", "light.moved"]
        );
        assert_eq!(
            acted(
                json!([{ "action": "homeassistant.toggle", "target": { "entity_id": "group.everything" } }])
            ),
            ["cover.blind", "light.group", "light.lamp", "light.moved"]
        );
        assert_eq!(
            acted(json!([{ "scene": "scene.evening" }])),
            ["light.lamp", "scene.evening"]
        );
    }

    #[test]
    fn an_action_of_a_kind_leaves_out_what_else_a_group_holds() {
        let on = |service: &str, entity_id: &str| {
            acted(json!([{ "action": service, "target": { "entity_id": entity_id } }]))
        };
        assert_eq!(
            on("light.turn_off", "group.everything"),
            ["light.group", "light.lamp", "light.moved"]
        );
        assert_eq!(on("cover.close_cover", "group.everything"), ["cover.blind"]);
        assert!(on("light.turn_off", "cover.blind").is_empty());
        assert!(on("script.turn_on", "cover.blind").is_empty());
        // These are on entities of other kinds than their own name.
        for service in ["sonos.snapshot", "tts.cloud_say", "script.announce"] {
            assert_eq!(
                on(service, "media_player.radio"),
                ["media_player.radio"],
                "{service}"
            );
        }
    }

    /// A lamp two integrations knew as one device until Home Assistant 2026.8, with a part.
    #[test]
    fn an_older_device_id_reaches_what_the_device_was_split_into() {
        let registry = Registry {
            areas: model::list(&json!([{ "area_id": "hall", "name": "Hall" }])),
            devices: model::list(&json!([
                { "id": "new1", "area_id": "hall" },
                { "id": "new2", "area_id": "hall" },
                { "id": "part", "parent_device_id": "new2" },
                { "id": "other", "area_id": "hall" },
            ])),
            entities: model::list(&json!([
                { "id": "e1", "entity_id": "light.one", "device_id": "new1", "platform": "lifx" },
                { "id": "e2", "entity_id": "light.two", "device_id": "new2", "platform": "hue" },
                { "id": "e3", "entity_id": "light.part", "device_id": "part", "platform": "hue" },
                { "id": "e4", "entity_id": "light.other", "device_id": "other", "platform": "lifx" },
            ])),
            splits: model::splits(&json!({
                "old": { "split_ids": ["new1", "new2"], "primary_id": "new1" },
            })),
            ..Registry::default()
        };
        let reach = Reach::new(&registry, &[]);
        let acted = |action: Value| -> Vec<String> {
            acted_on(&json!({ "actions": [action] }), &reach)
                .into_iter()
                .collect()
        };
        let split = ["light.one", "light.part", "light.two"];
        assert_eq!(
            acted(json!({ "action": "light.turn_on", "target": { "device_id": "old" } })),
            split
        );
        assert_eq!(
            acted(json!({ "device_id": "old", "domain": "light", "type": "toggle" })),
            split
        );
        assert_eq!(
            acted(json!({ "action": "light.turn_on", "target": {
                "area_id": "hall", "exclude": { "device_id": "old" },
            } })),
            ["light.other"]
        );
        // An integration's own action on a place is on that integration's entities.
        assert_eq!(
            acted(json!({ "action": "lifx.effect_pulse", "target": { "area_id": "hall" } })),
            ["light.one", "light.other"]
        );
    }

    #[test]
    fn what_a_target_excludes_is_not_acted_on() {
        let off = |target: Value| acted(json!([{ "action": "light.turn_off", "target": target }]));
        for exclude in [
            json!({ "entity_id": "light.lamp" }),
            json!({ "area_id": "kitchen" }),
            json!({ "label_id": ["cosy"] }),
            json!({ "floor_id": "up" }),
        ] {
            assert_eq!(
                off(json!({ "device_id": "lamp", "exclude": exclude })),
                ["light.moved"],
                "{exclude}"
            );
        }
        assert!(
            off(json!({ "area_id": "kitchen", "exclude": { "device_id": "lamp" } })).is_empty()
        );
    }

    /// A relay with a channel as a part of it, and a plug whose switch is hidden behind a light.
    #[test]
    fn a_part_of_a_device_and_a_hidden_entity_lead_to_what_was_brought_over() {
        let registry = Registry {
            floors: Vec::new(),
            areas: model::list(&json!([{ "area_id": "hall", "name": "Hall" }])),
            devices: model::list(&json!([
                { "id": "relay", "area_id": "hall", "labels": ["wired"] },
                { "id": "channel", "parent_device_id": "relay" },
                { "id": "plug" },
            ])),
            entities: model::list(&json!([
                { "id": "e1", "entity_id": "switch.channel", "device_id": "channel", "platform": "x" },
                { "id": "e2", "entity_id": "switch.plug", "device_id": "plug", "platform": "x", "hidden_by": "integration" },
                { "id": "e3", "entity_id": "light.plug", "device_id": "plug", "platform": "x" },
            ])),
            states: model::states(&json!([
                { "entity_id": "light.evening", "state": "on", "attributes": { "entity_id": ["light.plug"] } },
            ])),
            splits: HashMap::new(),
        };
        let mut reach = Reach::new(&registry, &[]);
        for id in ["switch.channel", "light.plug", "light.evening"] {
            reach.brought.insert(id.to_owned(), id.to_owned());
        }
        let off = |target: Value| {
            reach.acted_on(
                &json!({ "actions": [{ "action": "switch.turn_off", "target": target }] }),
            )
        };
        for target in [
            json!({ "device_id": "relay" }),
            json!({ "label_id": "wired" }),
            json!({ "area_id": "hall" }),
        ] {
            assert_eq!(off(target.clone()).on, ["switch.channel"], "{target}");
        }
        assert_eq!(
            off(json!({ "entity_id": "switch.plug" })),
            Acted {
                on: Vec::new(),
                beside: vec!["light.plug".to_owned()],
                within: vec!["light.evening".to_owned()],
            }
        );
    }

    #[test]
    fn steps_inside_steps_are_read_and_those_switched_off_are_not() {
        let light = |id: &str| json!({ "action": "light.turn_on", "target": { "entity_id": id } });
        assert_eq!(
            acted(json!([
                { "choose": [
                    { "conditions": [], "sequence": [light("light.a")] },
                    { "conditions": [], "sequence": light("light.b"), "enabled": false },
                  ], "default": [light("light.c")] },
                { "choose": { "conditions": [], "sequence": light("light.d") } },
                { "if": [], "then": [light("light.e")], "else": light("light.f") },
                { "parallel": [light("light.g"), { "sequence": [light("light.h")] }] },
                { "repeat": { "count": 2, "sequence": [light("light.i")] } },
                { "enabled": "false", "sequence": [light("light.off")] },
                { "enabled": "{{ maybe }}", "sequence": [light("light.j")] },
                { "stop": "done" },
                light("light.never"),
            ])),
            [
                "light.a", "light.c", "light.d", "light.e", "light.f", "light.g", "light.h",
                "light.i", "light.j"
            ]
        );
    }

    #[test]
    fn reads_and_what_a_template_decides_are_left_out() {
        assert!(
            acted(json!([
                { "action": "homeassistant.update_entity", "target": { "entity_id": "light.lamp" } },
                { "action": "logbook.log", "data": { "entity_id": "light.lamp", "message": "x" } },
                { "action": "weather.get_forecasts", "target": { "entity_id": "weather.home" } },
                { "action": "light.turn_on", "target": { "entity_id": "{{ trigger.entity_id }}" } },
                { "action": "light.turn_on", "target": "{{ target }}" },
                { "action": "script.turn_on", "target": { "entity_id": "script.night" } },
                { "delay": 5 },
            ]))
            .iter()
            .all(|id| id == "script.night")
        );
        // One Home Assistant could not set up has no setup.
        assert!(acted_on(&Value::Null, &reach()).is_empty());
    }
}
