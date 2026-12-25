//! Home Assistant's own automations and scripts, read for the Automations extension so the owner
//! can bring one over as a flow (issues #198 and #149), and is warned when a flow of their own acts
//! on the same device as an automation (issue #224). Only the Automations extension may ask (this
//! extension's manifest, `answers`), and only four things, all reads:
//!
//! - [`LIST`]: the automations and the scripts, from `get_states` (each one's name, whether it's
//!   on, and the id its setup is kept under), with the Home Assistant entities this extension
//!   brought over, so the asker can tell which Irori entity each one an automation names is.
//! - [`SETUP`] and [`SCRIPT_SETUP`]: one automation's or script's setup, as Home Assistant keeps
//!   it, from its REST API (`GET /api/config/automation/config/<id>`,
//!   `GET /api/config/script/config/<key>`; see [`crate::http`]).
//! - [`ACTING`]: the automations that are on, each with what it acts on ([`crate::acts_on`]). Their
//!   setups come over the WebSocket (`automation/config`), which Home Assistant answers from
//!   memory: the REST API reads its whole file of automations again for each one. It also gives
//!   those written in YAML without an `id`, and those made from a blueprint.
//!
//! Nothing here changes Home Assistant: an automation or a script stays as it is.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::model::Bridged;

/// The extension that may ask.
pub const ASKER: &str = "automations";
/// The automations, and what was brought over.
pub const LIST: &str = "automations.list";
/// One automation's setup, by the `id` [`LIST`] gave.
pub const SETUP: &str = "automation.setup";
/// One script's setup, by the `id` [`LIST`] gave.
pub const SCRIPT_SETUP: &str = "script.setup";
/// The automations that are on, and what each acts on: `{ automations }`, each `entity_id`,
/// `name` and `acts_on`, the `unique_id`s in Irori of the entities its actions reach; when there
/// are any, `beside`, the other entities of a device it acts on through one that was not brought
/// over, and `within`, the groups and scenes that hold something it acts on. One that acts on
/// nothing in Irori is left out. `unread` lists the automations whose setup did not come in time,
/// when there are any: nothing is known about those.
pub const ACTING: &str = "automations.acting";
/// The most an automation's or a script's setup may be.
pub const SETUP_MOST: usize = 1_000_000;

/// What [`LIST`] answers: `automations` (each `entity_id`, `name`, `on`, and `id` when Home
/// Assistant keeps its setup where it can be read), `scripts` (the same; a script is `on` while
/// it runs), and `entities`, each Home Assistant `entity_id` brought over with its `unique_id` in
/// Irori. `registry` is Home Assistant's entity registry, null when it could not be read: then no
/// script has an `id`.
pub fn list(states: &Value, registry: &Value, brought: &[Bridged]) -> Value {
    let mut automations: Vec<Value> = states
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|state| {
            let entity_id = state["entity_id"].as_str()?;
            if !entity_id.starts_with("automation.") {
                return None;
            }
            let attributes = state["attributes"].as_object();
            let name = attributes
                .and_then(|a| a.get("friendly_name"))
                .and_then(Value::as_str)
                .unwrap_or(entity_id);
            let mut automation = json!({
                "entity_id": entity_id,
                "name": name,
                "on": state["state"] == "on",
            });
            // Automations written in YAML without an `id` have no setup to read.
            if let Some(id) = attributes
                .and_then(|a| a.get("id"))
                .and_then(|id| match id {
                    Value::String(id) => Some(id.clone()),
                    Value::Number(id) => Some(id.to_string()),
                    _ => None,
                })
                .filter(|id| setup_path(id).is_ok())
            {
                automation["id"] = json!(id);
            }
            Some(automation)
        })
        .collect();
    by_name(&mut automations);
    let entities: Map<String, Value> = brought
        .iter()
        .map(|b| (b.entity_id.clone(), json!(b.description.unique_id.as_str())))
        .collect();
    json!({
        "automations": automations,
        "scripts": scripts(states, registry),
        "entities": entities,
    })
}

/// Home Assistant's scripts. Each one's `id` is the key its setup is kept under, which is also
/// what its service is called (`script.<key>`). It stays when the script's entity is renamed, and
/// the entity registry holds it as the entity's `unique_id`.
fn scripts(states: &Value, registry: &Value) -> Vec<Value> {
    let keys: HashMap<&str, &str> = registry
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["platform"] == "script")
        .filter_map(|entry| Some((entry["entity_id"].as_str()?, entry["unique_id"].as_str()?)))
        .collect();
    let mut scripts: Vec<Value> = states
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|state| {
            let entity_id = state["entity_id"].as_str()?;
            let object = entity_id.strip_prefix("script.")?;
            let name = state["attributes"]["friendly_name"]
                .as_str()
                .unwrap_or(entity_id);
            let mut script = json!({
                "entity_id": entity_id,
                "name": name,
                "on": state["state"] == "on",
            });
            // Without the registry a key can't be told: after a rename, the entity's own name
            // may be another script's key.
            let key = keys
                .get(entity_id)
                .copied()
                .or_else(|| registry.is_array().then_some(object));
            if let Some(key) = key.filter(|key| script_path(key).is_ok()) {
                script["id"] = json!(key);
            }
            Some(script)
        })
        .collect();
    by_name(&mut scripts);
    scripts
}

fn by_name(all: &mut [Value]) {
    all.sort_by_key(|one| one["name"].as_str().unwrap_or("").to_lowercase());
}

/// Where an automation's setup is read from, for its `id`. Home Assistant's ids are numbers or
/// slugs; anything else is refused, so the address can't name something else.
pub fn setup_path(id: &str) -> Result<String, String> {
    if fine(id) {
        Ok(format!("/api/config/automation/config/{id}"))
    } else {
        Err(format!(
            "`{id}` is not an automation id Home Assistant gives"
        ))
    }
}

/// Where a script's setup is read from, for its key.
pub fn script_path(key: &str) -> Result<String, String> {
    if fine(key) {
        Ok(format!("/api/config/script/config/{key}"))
    } else {
        Err(format!("`{key}` is not a script key Home Assistant gives"))
    }
}

fn fine(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// The `id` a [`SETUP`] or [`SCRIPT_SETUP`] question names.
pub fn asked_id(params: &Value) -> Result<String, String> {
    params["id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "say which one: `id`".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automations_are_listed_with_where_their_setup_is() {
        let states = json!([
            { "entity_id": "automation.hall_light", "state": "on",
              "attributes": { "friendly_name": "Hall light", "id": "1700000000001" } },
            { "entity_id": "automation.yaml_one", "state": "off",
              "attributes": { "friendly_name": "A YAML one" } },
            { "entity_id": "automation.odd", "state": "on",
              "attributes": { "friendly_name": "Odd id", "id": "../services" } },
            { "entity_id": "light.hall", "state": "on", "attributes": {} },
        ]);
        let answer = list(&states, &json!([]), &[]);
        assert_eq!(
            answer["automations"],
            json!([
                { "entity_id": "automation.yaml_one", "name": "A YAML one", "on": false },
                { "entity_id": "automation.hall_light", "name": "Hall light", "on": true,
                  "id": "1700000000001" },
                { "entity_id": "automation.odd", "name": "Odd id", "on": true },
            ])
        );
        assert_eq!(answer["entities"], json!({}));
    }

    /// A script renamed in Home Assistant keeps its key, which the registry has.
    #[test]
    fn scripts_are_listed_by_the_key_their_setup_is_under() {
        let states = json!([
            { "entity_id": "script.say_it", "state": "off",
              "attributes": { "friendly_name": "Say it" } },
            { "entity_id": "script.blink", "state": "on", "attributes": {} },
        ]);
        let registry = json!([
            { "entity_id": "script.say_it", "platform": "script", "unique_id": "announce" },
            { "entity_id": "sensor.odd", "platform": "x", "unique_id": 7 },
        ]);
        assert_eq!(
            list(&states, &registry, &[])["scripts"],
            json!([
                { "entity_id": "script.say_it", "name": "Say it", "on": false, "id": "announce" },
                { "entity_id": "script.blink", "name": "script.blink", "on": true, "id": "blink" },
            ])
        );
        // The registry could not be read: `say_it` could be any script's key.
        let unread = list(&states, &Value::Null, &[]);
        for script in unread["scripts"].as_array().expect("scripts") {
            assert!(script.get("id").is_none(), "{script}");
        }
        assert!(crate::http::readable(
            &script_path("announce").expect("a path")
        ));
        for bad in ["", "..", "a/b", "a%2Fb"] {
            assert!(script_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_ids_home_assistant_gives_make_an_address() {
        assert_eq!(
            setup_path("1700000000001").as_deref(),
            Ok("/api/config/automation/config/1700000000001")
        );
        assert!(setup_path("hall_light-2").is_ok());
        for bad in ["", ".", "..", "a/b", "a?b", "a b", "a%2Fb", "a\r\nb"] {
            assert!(setup_path(bad).is_err(), "{bad:?}");
        }
        for good in ["1700000000001", "hall_light-2"] {
            assert!(
                crate::http::readable(&setup_path(good).expect("a path")),
                "{good}"
            );
        }
    }
}
