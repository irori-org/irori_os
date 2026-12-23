use super::*;

use irori_flow_types::{Node, Trigger};
use irori_types::EntityId;

/// A home Home Assistant's devices came into: a hall light, a motion sensor, a lux sensor and a
/// media player, by their registry ids; and a kitchen light Home Assistant has that isn't added.
fn registry() -> MapRegistry {
    let entity = |json: Value| -> (EntityId, Entity) {
        let entity: Entity = serde_json::from_value(json).expect("an entity");
        (entity.id.clone(), entity)
    };
    MapRegistry {
        entities: [
            entity(json!({
                "id": "light.hall", "protocol": "homeassistant", "unique_id": "r-hall-light",
                "name": "Hall light",
                "capabilities": { "kind": "light", "brightness": true, "rgb": false },
            })),
            entity(json!({
                "id": "binary_sensor.hall_motion", "protocol": "homeassistant",
                "unique_id": "r-hall-motion", "name": "Hall motion",
                "capabilities": { "kind": "binary_sensor", "device_class": "motion" },
            })),
            entity(json!({
                "id": "sensor.hall_lux", "protocol": "homeassistant", "unique_id": "r-hall-lux",
                "name": "Hall lux",
                "capabilities": { "kind": "sensor", "value_type": "number", "device_class": "illuminance", "unit": "lx" },
            })),
            entity(json!({
                "id": "switch.lamp_plug", "protocol": "homeassistant", "unique_id": "r-lamp-plug",
                "name": "Lamp plug",
                "capabilities": { "kind": "switch" },
            })),
            entity(json!({
                "id": "event.hall_button", "protocol": "homeassistant", "unique_id": "r-hall-button",
                "name": "Hall button",
                "capabilities": { "kind": "event", "event_types": ["single", "double"], "device_class": "button" },
            })),
            // The same kind of thing from elsewhere: never taken for Home Assistant's.
            entity(json!({
                "id": "light.hall_native", "protocol": "esphome", "unique_id": "r-kitchen",
                "name": "Native light",
                "capabilities": { "kind": "light", "brightness": true, "rgb": false },
            })),
        ]
        .into_iter()
        .collect(),
        timezone: true,
        location: true,
    }
}

fn brought() -> BTreeMap<String, String> {
    [
        ("light.hall_ceiling", "r-hall-light"),
        ("binary_sensor.hall_motion", "r-hall-motion"),
        ("sensor.hall_lux", "r-hall-lux"),
        ("light.kitchen", "r-kitchen"),
        ("event.hall_button", "r-hall-button"),
        ("switch.lamp_plug", "r-lamp-plug"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_owned(), b.to_owned()))
    .collect()
}

fn automation() -> Listed {
    Listed {
        entity_id: "automation.hall_light_on_motion".into(),
        name: "Hall light on motion".into(),
        on: true,
        id: Some("1700000000001".into()),
    }
}

fn bring(setup: Value) -> Result<Flow, Vec<String>> {
    let registry = registry();
    let home = Home::new(&registry, brought());
    translate(
        &setup,
        &automation(),
        RuleId::try_from("hall_light_on_motion").expect("an id"),
        &home,
    )
    .map_err(reasons)
}

/// What the owner is told, whichever way it wasn't translated.
fn reasons(not: NotTranslated) -> Vec<String> {
    match not {
        NotTranslated::Untranslatable(why) => why,
        NotTranslated::NeedsDevices(entities) => vec![format!("needs devices: {entities:?}")],
    }
}

#[test]
fn an_automation_waiting_only_on_held_devices_says_which() {
    let registry = registry();
    let home = Home::new(&registry, brought());
    let setup = json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.kitchen" } }],
    });
    let id = || RuleId::try_from("x").expect("an id");
    assert_eq!(
        translate(&setup, &automation(), id(), &home).expect_err("the kitchen light is held"),
        NotTranslated::NeedsDevices(vec!["r-kitchen".to_owned()])
    );
    // With something else in the way too, adding devices wouldn't be enough: all is said.
    let mut both = setup.clone();
    both["actions"]
        .as_array_mut()
        .expect("actions")
        .push(json!({ "action": "light.turn_on", "target": { "area_id": "hall" } }));
    let said = reasons(translate(&both, &automation(), id(), &home).expect_err("refused"));
    assert!(
        said.iter()
            .any(|why| why.contains("`light.kitchen` is not in this home yet")),
        "{said:?}"
    );
    assert!(
        said.iter().any(|why| why.contains("whole area")),
        "{said:?}"
    );
}

#[test]
fn a_motion_light_comes_over_switched_off_and_remembering_its_twin() {
    let flow = bring(json!({
        "id": "1700000000001",
        "alias": "Hall light on motion",
        "description": "Light the hall when someone walks in after dark.",
        "mode": "restart",
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "conditions": [
            { "condition": "numeric_state", "entity_id": "sensor.hall_lux", "below": 30 },
            { "condition": "sun", "after": "sunset", "after_offset": "-00:30:00" },
        ],
        "actions": [
            { "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" }, "data": { "brightness_pct": 60 } },
            { "delay": { "minutes": 2 } },
            { "action": "light.turn_off", "target": { "entity_id": "light.hall_ceiling" } },
        ],
    }))
    .expect("a flow");
    assert!(!flow.enabled, "it arrives switched off");
    assert_eq!(flow.name.as_str(), "Hall light on motion");
    assert_eq!(
        flow.home_assistant,
        Some(irori_flow_types::HomeAssistantTwin {
            entity_id: "automation.hall_light_on_motion".into(),
            id: "1700000000001".into(),
        })
    );
    let value = serde_json::to_value(&flow).expect("json");
    assert_eq!(value["mode"], "restart");
    assert_eq!(
        value["nodes"],
        json!({
            "when_1": { "type": "trigger", "trigger": { "type": "state", "entity": "binary_sensor.hall_motion", "to": true } },
            "check_1": { "type": "gate", "condition": { "type": "expr", "expr": "num('sensor.hall_lux') < 30" } },
            "check_2": { "type": "gate", "condition": { "type": "sun", "after": "sunset", "after_offset": "-30m" } },
            "do_1": { "type": "call", "service": "light.turn_on", "entity": "light.hall", "data": { "brightness_pct": 60 } },
            "wait_1": { "type": "delay", "for": "2m" },
            "do_2": { "type": "call", "service": "light.turn_off", "entity": "light.hall" },
        })
    );
    assert_eq!(
        value["wires"],
        json!([
            ["when_1", "check_1"],
            ["check_1:yes", "check_2"],
            ["check_2:yes", "do_1"],
            ["do_1", "wait_1"],
            ["wait_1", "do_2"],
        ])
    );
    // The twin isn't part of what the flow does.
    let mut without = flow.clone();
    without.home_assistant = None;
    assert_eq!(flow.version(), without.version());
}

#[test]
fn the_older_way_of_writing_an_automation_reads_the_same() {
    let flow = bring(json!({
        "alias": "Hall light on motion",
        "trigger": { "platform": "state", "entity_id": ["binary_sensor.hall_motion"], "to": "on", "for": "00:00:05" },
        "condition": [],
        "action": [{ "service": "light.turn_on", "entity_id": "light.hall_ceiling" }],
    }))
    .expect("a flow");
    let value = serde_json::to_value(&flow).expect("json");
    assert_eq!(
        value["nodes"]["when_1"]["trigger"],
        json!({ "type": "state", "entity": "binary_sensor.hall_motion", "to": true, "for": "5s" })
    );
    assert_eq!(value["nodes"]["do_1"]["service"], "light.turn_on");
}

#[test]
fn device_triggers_and_actions_come_over_by_registry_id() {
    let flow = bring(json!({
        "triggers": [
            { "trigger": "device", "device_id": "d1", "domain": "binary_sensor", "entity_id": "r-hall-motion", "type": "motion" },
            { "trigger": "device", "device_id": "d1", "domain": "binary_sensor", "entity_id": "r-hall-motion", "type": "no_motion", "for": { "minutes": 5 } },
        ],
        "actions": [
            { "device_id": "d2", "domain": "light", "entity_id": "r-hall-light", "type": "toggle" },
        ],
    }))
    .expect("a flow");
    let value = serde_json::to_value(&flow).expect("json");
    assert_eq!(value["nodes"]["when_1"]["trigger"]["to"], true);
    assert_eq!(value["nodes"]["when_2"]["trigger"]["to"], false);
    assert_eq!(value["nodes"]["when_2"]["trigger"]["for"], "5m");
    assert_eq!(value["nodes"]["do_1"]["service"], "light.toggle");
    assert_eq!(
        value["wires"],
        json!([["when_1", "do_1"], ["when_2", "do_1"]])
    );
}

#[test]
fn times_sun_and_a_time_pattern_come_over() {
    let flow = bring(json!({
        "triggers": [
            { "trigger": "time", "at": "07:30:00", "weekday": ["mon", "fri"] },
            { "trigger": "sun", "event": "sunset", "offset": "-00:15:00" },
            { "trigger": "time_pattern", "minutes": "/10" },
            { "trigger": "homeassistant", "event": "start" },
        ],
        "conditions": [{ "condition": "time", "after": "06:00", "before": "23:00:00" }],
        "actions": [{ "action": "homeassistant.turn_on", "target": { "entity_id": ["light.hall_ceiling"] } }],
    }))
    .expect("a flow");
    let value = serde_json::to_value(&flow).expect("json");
    assert_eq!(
        value["nodes"]["when_1"]["trigger"],
        json!({ "type": "time", "at": "07:30", "weekday": ["mon", "fri"] })
    );
    assert_eq!(
        value["nodes"]["when_2"]["trigger"],
        json!({ "type": "sun", "event": "sunset", "offset": "-15m" })
    );
    assert_eq!(
        value["nodes"]["when_3"]["trigger"],
        json!({ "type": "time", "cron": "*/10 * * * *" })
    );
    assert!(matches!(
        &flow.nodes[&irori_types::ObjectId::try_from("when_4").expect("id")],
        Node::Trigger {
            trigger: Trigger::Startup {}
        }
    ));
    assert_eq!(
        value["nodes"]["check_1"]["condition"],
        json!({ "type": "time", "after": "06:00", "before": "23:00" })
    );
    assert_eq!(value["nodes"]["do_1"]["service"], "light.turn_on");
}

/// Issue #198: when anything can't be said as a flow, nothing comes over, and every such part
/// is listed.
#[test]
fn what_cant_come_over_is_listed_and_nothing_is_made() {
    let missing = bring(json!({
        "triggers": [
            { "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" },
            { "trigger": "mqtt", "topic": "hall/button" },
            { "trigger": "template", "value_template": "{{ is_state('sun.sun', 'below_horizon') }}" },
        ],
        "conditions": [{ "condition": "zone", "entity_id": "person.ana", "zone": "zone.home" }],
        "actions": [
            { "choose": [] },
            { "action": "light.turn_on", "target": { "entity_id": "light.kitchen" } },
            { "action": "light.turn_on", "target": { "area_id": "hall" } },
            { "action": "notify.mobile_app", "data": { "message": "hi" } },
        ],
    }))
    .expect_err("nothing comes over");
    let said = missing.join("\n");
    for part in [
        "`mqtt` trigger",
        "template",
        "`zone` condition",
        "a `choose` with 0 options",
        "`light.kitchen` is not in this home yet",
        "on a whole area",
        "`notify.mobile_app` on no entity",
    ] {
        assert!(said.contains(part), "{part} is not said in:\n{said}");
    }
}

#[test]
fn an_entity_home_assistant_didnt_bring_over_is_named() {
    let missing = bring(json!({
        "triggers": [{ "trigger": "state", "entity_id": "person.ana", "to": "home" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
    }))
    .expect_err("not brought over");
    assert_eq!(
        missing,
        ["`person.ana` is not imported from Home Assistant"]
    );
}

#[test]
fn a_state_irori_cant_watch_for_is_said() {
    let missing = bring(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "unavailable" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
    }))
    .expect_err("unavailable is not a value");
    assert!(missing[0].contains("`unavailable`"), "{missing:?}");
}

#[test]
fn settings_a_light_doesnt_take_are_said() {
    let missing = bring(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" }, "data": { "flash": "long" } }],
    }))
    .expect_err("flash");
    assert!(missing[0].contains("settings"), "{missing:?}");
}

#[test]
fn one_written_in_yaml_without_an_id_cant_come_over() {
    let registry = registry();
    let home = Home::new(&registry, brought());
    let mut yaml = automation();
    yaml.id = None;
    let missing = translate(
        &json!({}),
        &yaml,
        RuleId::try_from("x").expect("an id"),
        &home,
    )
    .map_err(reasons)
    .expect_err("no id");
    assert!(missing[0].contains("without an `id`"), "{missing:?}");
}

#[test]
fn durations_read_as_irori_writes_them() {
    for (ha, irori) in [
        (json!("00:05:00"), Some("5m")),
        (json!("01:30"), Some("1h30m")),
        (json!("-00:30:00"), Some("-30m")),
        (json!(90), Some("1m30s")),
        (json!({ "hours": 1, "seconds": 5 }), Some("1h5s")),
        (json!({ "milliseconds": 500 }), Some("500ms")),
        (json!("00:00:00"), None),
        (Value::Null, None),
    ] {
        assert_eq!(duration(&ha).expect("a duration").as_deref(), irori, "{ha}");
    }
    assert!(duration(&json!("{{ states('input_number.x') }}")).is_err());
    assert!(duration(&json!({ "weeks": 1 })).is_err());
}

#[test]
fn a_time_pattern_on_seconds_cant_come_over() {
    assert_eq!(
        cron(&json!({ "hours": "/2" })).as_deref(),
        Ok("0 */2 * * *")
    );
    assert_eq!(cron(&json!({ "minutes": 15 })).as_deref(), Ok("15 * * * *"));
    assert!(cron(&json!({ "seconds": "/30" })).is_err());
}

#[test]
fn a_flow_id_is_free_and_a_slug() {
    let taken = |id: &RuleId| id.as_str() == "hall_light";
    assert_eq!(
        free_id("automation.hall_light", taken)
            .expect("free")
            .as_str(),
        "hall_light_2"
    );
    assert_eq!(
        free_id("automation.Hall--Light (new)", |_| false)
            .expect("free")
            .as_str(),
        "hall_light_new"
    );
    assert_eq!(
        free_id("automation.__", |_| false).expect("free").as_str(),
        "home_assistant"
    );
}

#[test]
fn a_sun_condition_with_both_sides_needs_both() {
    // In Home Assistant `after: sunset, before: sunrise` is never true; it mustn't become a
    // window over the night.
    let flow = bring(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "conditions": [{ "condition": "sun", "after": "sunset", "before": "sunrise", "before_offset": "01:00:00" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
    }))
    .expect("it comes over");
    let gate = serde_json::to_value(
        &flow.nodes[&irori_flow_types::NodeId::try_from("check_1").expect("an id")],
    )
    .expect("json");
    assert_eq!(
        gate["condition"],
        json!({ "type": "all", "conditions": [
            { "type": "sun", "after": "sunset" },
            { "type": "sun", "before": "sunrise", "before_offset": "1h" },
        ] })
    );
}

#[test]
fn a_numeric_condition_on_no_entity_is_said_not_dropped() {
    let missing = bring(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "conditions": [{ "condition": "numeric_state", "below": 30 }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
    }))
    .expect_err("no entity");
    assert!(missing[0].contains("numeric_state"), "{missing:?}");
}

#[test]
fn settings_beside_an_action_are_said_not_dropped() {
    let device = bring(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [{ "device_id": "d1", "domain": "light", "type": "turn_on",
                      "entity_id": "r-hall-light", "brightness_pct": 30 }],
    }))
    .expect_err("a brightness on a device action");
    assert!(device[0].contains("brightness_pct"), "{device:?}");

    let call = bring(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" }, "brightness": 30 }],
    }))
    .expect_err("a key Home Assistant's call does not have");
    assert!(call[0].contains("brightness"), "{call:?}");

    // The older `data_template`, without a template, is read like `data`.
    let flow = bring(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [{ "service": "light.turn_on", "entity_id": "light.hall_ceiling", "data_template": { "brightness_pct": 40 } }],
    }))
    .expect("it comes over");
    let call = serde_json::to_value(
        &flow.nodes[&irori_flow_types::NodeId::try_from("do_1").expect("an id")],
    )
    .expect("json");
    assert!(call.to_string().contains("40"), "{call}");
}

#[test]
fn a_lock_sensor_is_on_when_unlocked() {
    // Home Assistant pairs a lock sensor's types the other way round: `locked` is the turned-off
    // one, and `is_not_locked` holds while it's on.
    let flow = bring(json!({
        "triggers": [{ "trigger": "device", "device_id": "d1", "domain": "binary_sensor", "entity_id": "r-hall-motion", "type": "locked" }],
        "conditions": [{ "condition": "device", "device_id": "d1", "domain": "binary_sensor", "entity_id": "r-hall-motion", "type": "is_not_locked" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
    }));
    let value = serde_json::to_value(flow.expect("a flow")).expect("json");
    assert_eq!(
        value["nodes"]["when_1"]["trigger"]["to"], false,
        "locked is the off side"
    );
    assert_eq!(
        value["nodes"]["check_1"]["condition"]["is"], true,
        "is_not_locked is the on side"
    );

    // Every pair Home Assistant has comes over; a type it doesn't have is refused, not guessed.
    let open = bring(json!({
        "triggers": [{ "trigger": "device", "device_id": "d1", "domain": "binary_sensor", "entity_id": "r-hall-motion", "type": "opened" }],
        "conditions": [{ "condition": "device", "device_id": "d1", "domain": "binary_sensor", "entity_id": "r-hall-motion", "type": "is_not_open" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
    }));
    let value = serde_json::to_value(open.expect("a flow")).expect("json");
    assert_eq!(value["nodes"]["when_1"]["trigger"]["to"], true);
    assert_eq!(value["nodes"]["check_1"]["condition"]["is"], false);
    let made_up = bring(json!({
        "triggers": [{ "trigger": "device", "device_id": "d1", "domain": "binary_sensor", "entity_id": "r-hall-motion", "type": "not_wobbly" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
    }))
    .expect_err("not a type Home Assistant has");
    assert!(made_up[0].contains("not_wobbly"), "{made_up:?}");
}

#[test]
fn not_home_isnt_away() {
    // `not_home` is outside every zone; Irori's away is anywhere but home, zones included.
    let mut registry = registry();
    let tracker: Entity = serde_json::from_value(json!({
        "id": "device_tracker.phone", "protocol": "homeassistant", "unique_id": "r-phone",
        "name": "Phone", "capabilities": { "kind": "device_tracker" },
    }))
    .expect("an entity");
    registry.entities.insert(tracker.id.clone(), tracker);
    let mut brought = brought();
    brought.insert("device_tracker.phone".into(), "r-phone".into());
    let home = Home::new(&registry, brought);
    let setup = |to: &str| {
        json!({
            "triggers": [{ "trigger": "state", "entity_id": "device_tracker.phone", "to": to }],
            "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
        })
    };
    let id = || RuleId::try_from("x").expect("an id");
    let missing = translate(&setup("not_home"), &automation(), id(), &home)
        .map_err(reasons)
        .expect_err("refused");
    assert!(missing[0].contains("zones"), "{missing:?}");
    translate(&setup("false"), &automation(), id(), &home)
        .expect_err("not a state Home Assistant has");
    let flow = translate(&setup("home"), &automation(), id(), &home).expect("home is exact");
    let value = serde_json::to_value(flow).expect("json");
    assert_eq!(value["nodes"]["when_1"]["trigger"]["to"], true);
}

#[test]
fn a_blueprint_says_so() {
    let missing = bring(
        json!({ "alias": "x", "use_blueprint": { "path": "motion_light.yaml", "input": {} } }),
    )
    .expect_err("refused");
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert!(missing[0].contains("blueprint"), "{missing:?}");
}

#[test]
fn data_and_data_template_are_merged_and_a_name_set_twice_is_refused() {
    let flow = bring(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" },
                      "data": {}, "data_template": { "brightness_pct": 40 } }],
    }))
    .expect("it comes over");
    let call = serde_json::to_value(
        &flow.nodes[&irori_flow_types::NodeId::try_from("do_1").expect("an id")],
    )
    .expect("json");
    assert!(call.to_string().contains("40"), "{call}");

    let twice = bring(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" },
                      "data": { "brightness_pct": 40 }, "data_template": { "brightness_pct": 60 } }],
    }))
    .expect_err("which one?");
    assert!(twice[0].contains("twice"), "{twice:?}");
}

#[test]
fn a_mode_max_is_said_as_written_and_each_reason_once() {
    let missing = bring(json!({
        "mode": "queued", "max": 0,
        "triggers": [
            { "trigger": "state", "entity_id": "binary_sensor.nowhere", "to": "on" },
            { "trigger": "state", "entity_id": "binary_sensor.nowhere", "to": "off" },
        ],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
    }))
    .expect_err("refused");
    assert!(
        missing.iter().any(|why| why.contains("`max` of 0")),
        "{missing:?}"
    );
    let nowhere = missing
        .iter()
        .filter(|why| why.contains("binary_sensor.nowhere"))
        .count();
    assert_eq!(nowhere, 1, "{missing:?}");
}

/// What a check reports: each entity with what it matched, and each reason with whether it only
/// waits for something.
fn report(setup: Value) -> (Result<Flow, NotTranslated>, Report) {
    let registry = registry();
    let home = Home::new(&registry, brought());
    translate_reporting(
        &setup,
        &automation(),
        RuleId::try_from("hall_light_on_motion").expect("an id"),
        &home,
    )
}

#[test]
fn a_check_names_each_entity_and_what_it_matched() {
    let (result, report) = report(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [
            { "action": "light.turn_on", "target": { "entity_id": ["light.hall_ceiling", "light.kitchen", "light.porch"] } },
        ],
    }));
    assert!(result.is_err());
    assert_eq!(
        report.entities,
        BTreeMap::from([
            (
                "binary_sensor.hall_motion".to_owned(),
                Match::Matched("binary_sensor.hall_motion".to_owned())
            ),
            (
                "light.hall_ceiling".to_owned(),
                Match::Matched("light.hall".to_owned())
            ),
            ("light.kitchen".to_owned(), Match::NeedsDevice),
            ("light.porch".to_owned(), Match::NotImported),
        ])
    );
    // The held one only needs its device; the one never brought over is in the way.
    assert!(!report.only_waiting(), "{:?}", report.reasons);
    assert!(
        report
            .reasons
            .iter()
            .any(|reason| reason.device && reason.why.contains("light.kitchen"))
    );
}

#[test]
fn scripts_and_repeats_wait_for_flows_that_call_flows() {
    let (result, report) = report(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [
            { "action": "script.turn_on", "target": { "entity_id": "script.announce" } },
            { "action": "script.feed", "data": { "portion": "{{ 2 }}" } },
            { "repeat": { "count": 3, "sequence": [{ "action": "light.toggle", "target": { "entity_id": "light.hall_ceiling" } }] } },
        ],
    }));
    let Err(NotTranslated::Untranslatable(said)) = result else {
        panic!("refused");
    };
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(report.only_waiting(), "{:?}", report.reasons);
    assert!(
        report
            .reasons
            .iter()
            .all(|reason| reason.waits == Some(Waits::ReusableFlows))
    );
    assert_eq!(
        report.entities.get("script.announce"),
        Some(&Match::Waiting(Waits::ReusableFlows))
    );
    assert_eq!(
        report.entities.get("script.feed"),
        Some(&Match::Waiting(Waits::ReusableFlows))
    );
    // Something refused besides: no longer only waiting.
    let (_, report) = self::report(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [
            { "action": "script.announce" },
            { "action": "light.turn_on", "target": { "area_id": "hall" } },
        ],
    }));
    assert!(!report.only_waiting(), "{:?}", report.reasons);
}

/// The flow's nodes and wires, once the checker has found no error in it.
fn graph(flow: &Flow) -> (Value, Value) {
    let errors: Vec<_> = irori_flows::validate::check(flow, &registry())
        .into_iter()
        .filter(|problem| problem.is_error())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    let value = serde_json::to_value(flow).expect("json");
    (value["nodes"].clone(), value["wires"].clone())
}

const MOTION: &str =
    r#"{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }"#;

fn on_motion(actions: Value) -> Value {
    json!({
        "triggers": [serde_json::from_str::<Value>(MOTION).expect("json")],
        "actions": actions,
    })
}

#[test]
fn a_choose_is_a_switch_whose_paths_meet_again() {
    let flow = bring(on_motion(json!([
        { "choose": [
            {
                "conditions": [{ "condition": "numeric_state", "entity_id": "sensor.hall_lux", "below": 30 }],
                "sequence": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
            },
            {
                "conditions": [
                    { "condition": "state", "entity_id": "light.hall_ceiling", "state": "on" },
                    { "condition": "time", "after": "22:00:00" },
                ],
                "sequence": [{ "action": "light.turn_off", "target": { "entity_id": "light.hall_ceiling" } }],
            },
        ],
        "default": [{ "delay": "00:00:05" }] },
        { "action": "light.toggle", "target": { "entity_id": "light.hall_ceiling" } },
    ])))
    .expect("a flow");
    let (nodes, wires) = graph(&flow);
    assert_eq!(
        nodes["choose_1"],
        json!({ "type": "switch", "cases": [
            { "type": "expr", "expr": "num('sensor.hall_lux') < 30" },
            { "type": "all", "conditions": [
                { "type": "state", "entity": "light.hall", "is": true },
                { "type": "time", "after": "22:00" },
            ] },
        ] })
    );
    assert_eq!(
        wires,
        json!([
            ["when_1", "choose_1"],
            ["choose_1:case_1", "do_1"],
            ["choose_1:case_2", "do_2"],
            ["choose_1:else", "wait_1"],
            ["do_1", "do_3"],
            ["do_2", "do_3"],
            ["wait_1", "do_3"],
        ])
    );
    // Without a default, nothing chosen goes straight on.
    let flow = bring(on_motion(json!([
        { "choose": [{
            "conditions": { "condition": "state", "entity_id": "binary_sensor.hall_motion", "state": "on" },
            "sequence": { "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } },
        }] },
        { "action": "light.turn_off", "target": { "entity_id": "light.hall_ceiling" } },
    ])))
    .expect("a flow");
    let (_, wires) = graph(&flow);
    assert_eq!(
        wires,
        json!([
            ["when_1", "choose_1"],
            ["choose_1:case_1", "do_1"],
            ["do_1", "do_2"],
            ["choose_1:else", "do_2"],
        ])
    );
}

#[test]
fn an_if_is_a_gate_with_then_and_else() {
    let flow = bring(on_motion(json!([
        { "if": [{ "condition": "state", "entity_id": "light.hall_ceiling", "state": "off" }],
          "then": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
          "else": [{ "stop": "already on" }] },
        { "delay": { "seconds": 30 } },
    ])))
    .expect("a flow");
    let (nodes, wires) = graph(&flow);
    assert_eq!(
        nodes["check_1"],
        json!({ "type": "gate", "condition": { "type": "state", "entity": "light.hall", "is": false } })
    );
    assert_eq!(
        wires,
        json!([
            ["when_1", "check_1"],
            ["check_1:yes", "do_1"],
            ["check_1:no", "end_1"],
            ["do_1", "wait_1"],
        ])
    );
    // Without an else, the no goes on to what follows.
    let flow = bring(on_motion(json!([
        { "if": { "condition": "state", "entity_id": "light.hall_ceiling", "state": "off" },
          "then": { "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } } },
        { "delay": { "seconds": 30 } },
    ])))
    .expect("a flow");
    let (_, wires) = graph(&flow);
    assert_eq!(
        wires,
        json!([
            ["when_1", "check_1"],
            ["check_1:yes", "do_1"],
            ["do_1", "wait_1"],
            ["check_1:no", "wait_1"],
        ])
    );
}

#[test]
fn parallel_branches_meet_at_a_join() {
    let flow = bring(on_motion(json!([
        { "parallel": [
            { "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } },
            { "sequence": [
                { "delay": { "seconds": 5 } },
                { "if": [{ "condition": "numeric_state", "entity_id": "sensor.hall_lux", "below": 10 }],
                  "then": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" }, "data": { "brightness_pct": 100 } }] },
            ] },
        ] },
        { "action": "light.turn_off", "target": { "entity_id": "light.hall_ceiling" } },
    ])))
    .expect("a flow");
    let (nodes, wires) = graph(&flow);
    assert_eq!(
        nodes["together_1"],
        json!({ "type": "join", "mode": "all", "timeout": "7d" })
    );
    assert_eq!(nodes["merge_1"], json!({ "type": "join", "mode": "first" }));
    assert_eq!(
        wires,
        json!([
            ["when_1", "do_1"],
            ["when_1", "wait_1"],
            ["wait_1", "check_1"],
            ["check_1:yes", "do_2"],
            ["do_2", "merge_1"],
            ["check_1:no", "merge_1"],
            ["do_1", "together_1"],
            ["merge_1", "together_1"],
            ["together_1", "do_3"],
        ])
    );
    // A condition or a stop in a branch is refused: whether the others go on is not settled.
    let said = bring(on_motion(json!([
        { "parallel": [
            { "condition": "state", "entity_id": "light.hall_ceiling", "state": "on" },
            { "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } },
        ] },
    ])))
    .expect_err("refused");
    assert!(said[0].contains("inside `parallel`"), "{said:?}");
}

#[test]
fn fixed_variables_are_set_and_templated_ones_are_said() {
    let flow = bring(json!({
        "triggers": [serde_json::from_str::<Value>(MOTION).expect("json")],
        "variables": { "level": 40, "room": "hall's", "worked_out": "{{ 1 + 1 }}" },
        "actions": [
            { "variables": { "late": true } },
            { "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } },
        ],
    }))
    .expect("a flow");
    let (nodes, wires) = graph(&flow);
    assert_eq!(
        nodes["var_1"],
        json!({ "type": "set", "name": "level", "expr": "40" })
    );
    assert_eq!(
        nodes["var_2"],
        json!({ "type": "set", "name": "room", "expr": "'hall\\'s'" })
    );
    assert_eq!(
        nodes["var_3"],
        json!({ "type": "set", "name": "late", "expr": "true" })
    );
    assert_eq!(
        wires,
        json!([
            ["when_1", "var_1"],
            ["var_1", "var_2"],
            ["var_2", "var_3"],
            ["var_3", "do_1"],
        ])
    );
    let said = bring(on_motion(json!([
        { "variables": { "later": "{{ now() }}", "list": [1, 2] } },
        { "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } },
    ])))
    .expect_err("refused");
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(
        said[0].contains("`later` is worked out by a template"),
        "{said:?}"
    );
    assert!(said[1].contains("`list` holds [1,2]"), "{said:?}");
}

#[test]
fn a_button_press_is_a_trigger_on_its_event_entity() {
    let flow = bring(json!({
        "triggers": [
            { "trigger": "state", "entity_id": "event.hall_button", "attribute": "event_type", "to": "double" },
            { "trigger": "state", "entity_id": "event.hall_button", "not_from": ["unavailable", "unknown"] },
        ],
        "actions": [{ "action": "light.toggle", "target": { "entity_id": "light.hall_ceiling" } }],
    }))
    .expect("a flow");
    let (nodes, _) = graph(&flow);
    assert_eq!(
        nodes["when_1"],
        json!({ "type": "trigger", "trigger": { "type": "state", "entity": "event.hall_button", "to": "double" } })
    );
    assert_eq!(
        nodes["when_2"],
        json!({ "type": "trigger", "trigger": { "type": "state", "entity": "event.hall_button" } })
    );
    // An event type it doesn't have, or its state (a time), is said.
    for trigger in [
        json!({ "trigger": "state", "entity_id": "event.hall_button", "attribute": "event_type", "to": "triple" }),
        json!({ "trigger": "state", "entity_id": "event.hall_button", "to": "2026-12-17T10:00:00+00:00" }),
        json!({ "trigger": "state", "entity_id": "event.hall_button", "not_from": "single" }),
        json!({ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "attribute": "event_type" }),
    ] {
        let said = bring(json!({
            "triggers": [trigger],
            "actions": [{ "action": "light.toggle", "target": { "entity_id": "light.hall_ceiling" } }],
        }));
        assert!(said.is_err(), "{trigger} came over");
    }
}

/// The expression a template condition comes over as, checked by the flow checker.
fn template_condition(template: &str) -> Result<String, Vec<String>> {
    let flow = bring(json!({
        "triggers": [serde_json::from_str::<Value>(MOTION).expect("json")],
        "variables": { "limit": 30, "label": "dim" },
        "conditions": [{ "condition": "template", "value_template": template }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
    }))?;
    let (nodes, _) = graph(&flow);
    Ok(nodes["check_1"]["condition"]["expr"]
        .as_str()
        .expect("an expression")
        .to_owned())
}

#[test]
fn a_simple_template_condition_comes_over_as_an_expression() {
    for (template, expr) in [
        (
            "{{ states('sensor.hall_lux') | float < 30 and is_state('light.hall_ceiling', 'off') }}",
            "(num('sensor.hall_lux') < 30) && (!on('light.hall'))",
        ),
        (
            "{{ states('light.hall_ceiling') == 'on' or is_state('binary_sensor.hall_motion', 'off') }}",
            "(on('light.hall')) || (!on('binary_sensor.hall_motion'))",
        ),
        ("{{ not (now().hour > 6) }}", "!(hour() > 6)"),
        ("{{ now().hour >= 22 }}", "hour() >= 22"),
        (
            "{{ states('sensor.hall_lux')|float < limit - 5 }}",
            "num('sensor.hall_lux') < ((var('limit')) - (5))",
        ),
        (
            "{{ (true or false) == false }}",
            "((true) || (false)) == false",
        ),
        ("{{ false == (now().hour > 6) }}", "false == (hour() > 6)"),
        (
            "{{ now().hour >= 22 or states('sensor.hall_lux') | float < 30 }}",
            "(hour() >= 22) || (num('sensor.hall_lux') < 30)",
        ),
        ("{{ label != 'bright' }}", "var('label') != 'bright'"),
    ] {
        match template_condition(template) {
            Ok(said) => assert_eq!(said, expr, "{template}"),
            Err(why) => panic!("{template} refused: {why:?}"),
        }
    }
}

#[test]
fn templates_outside_the_subset_are_refused_and_said() {
    for (template, said) in [
        (
            "{{ states('sensor.hall_lux') | float(0) < 30 }}",
            "default for an unavailable entity",
        ),
        ("{{ states('sensor.hall_lux') | int < 30 }}", "`int`"),
        (
            "{{ trigger.to_state.state == 'on' }}",
            "`trigger.to_state.state`",
        ),
        ("{% if true %}yes{% endif %}", "`{% … %}`"),
        ("{{ states('sensor.hall_lux') < 30 }}", "not numbers"),
        (
            "{{ states('sensor.hall_lux') | float }}",
            "not true or false",
        ),
        (
            "{{ is_state('light.porch', 'on') }}",
            "`light.porch` is not imported",
        ),
        (
            "{{ is_state('light.hall_ceiling', 'dim') }}",
            "Irori cannot detect",
        ),
        (
            "{{ states.light.hall_ceiling.state == 'on' }}",
            "`states.light.hall_ceiling.state`",
        ),
        ("{{ 'on' in ['on'] }}", "`in`"),
        (
            "{{ is_state('event.hall_button', 'double') }}",
            "the time of its last event",
        ),
        (
            "{{ states('event.hall_button') == 'double' }}",
            "the time of its last event",
        ),
        (
            "{{ is_state('light.hall_ceiling', 'on') == false }}",
            "while it is unavailable",
        ),
        (
            "{{ states('sensor.hall_lux') | float < 30 or now().hour >= 22 }}",
            "while it is unavailable",
        ),
        ("{{ 1 / 0 > 1 }}", "a number other than 0"),
        (
            "{{ not is_state('light.hall_ceiling', 'on') }}",
            "while it is unavailable",
        ),
        (
            "{{ states('light.hall_ceiling') != 'on' }}",
            "while it is unavailable",
        ),
        (
            "{{ states('sensor.hall_lux') | float != 3 }}",
            "while it is unavailable",
        ),
    ] {
        let why = template_condition(template).expect_err(template).join("\n");
        assert!(
            why.contains(said),
            "{template}: {said} is not said in {why}"
        );
    }
}

#[test]
fn a_wait_template_is_a_wait_on_its_expression() {
    let flow = bring(on_motion(json!([
        { "wait_template": "{{ is_state('binary_sensor.hall_motion', 'off') }}", "timeout": "00:10:00", "continue_on_timeout": false },
        { "action": "light.turn_off", "target": { "entity_id": "light.hall_ceiling" } },
        { "wait_template": "{{ is_state('binary_sensor.hall_motion', 'on') }}" },
        { "condition": "{{ states('sensor.hall_lux') | float > 5 }}" },
    ])))
    .expect("a flow");
    let (nodes, wires) = graph(&flow);
    assert_eq!(
        nodes["until_1"],
        json!({ "type": "wait", "until": { "type": "expr", "expr": "!on('binary_sensor.hall_motion')" }, "timeout": "10m" })
    );
    assert_eq!(nodes["until_2"]["timeout"], "7d");
    assert_eq!(
        nodes["check_1"],
        json!({ "type": "gate", "condition": { "type": "expr", "expr": "num('sensor.hall_lux') > 5" } })
    );
    assert_eq!(
        wires,
        json!([
            ["when_1", "until_1"],
            ["until_1:matched", "do_1"],
            ["do_1", "until_2"],
            ["until_2:matched", "check_1"],
            ["until_2:timeout", "check_1"],
        ])
    );
}

#[test]
fn steps_after_a_trigger_that_cant_be_read_are_still_reported() {
    let (result, report) = report(json!({
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.garden", "to": "on" }],
        "actions": [
            { "action": "light.turn_on", "target": { "entity_id": "light.kitchen" } },
            { "action": "script.announce" },
        ],
    }));
    assert!(result.is_err());
    assert_eq!(
        report.entities.keys().collect::<Vec<_>>(),
        ["binary_sensor.garden", "light.kitchen", "script.announce"]
    );
}

#[test]
fn a_light_command_to_a_switch_waits_for_switches_shown_as_lights() {
    let (result, report) = report(on_motion(json!([
        { "action": "light.turn_on", "target": { "entity_id": "switch.lamp_plug" } },
    ])));
    assert!(result.is_err());
    assert!(report.only_waiting(), "{:?}", report.reasons);
    assert_eq!(report.reasons[0].waits, Some(Waits::SwitchAsLight));
    assert_eq!(
        report.entities.get("switch.lamp_plug"),
        Some(&Match::Waiting(Waits::SwitchAsLight))
    );
    // A switch's own command still comes over.
    bring(on_motion(json!([
        { "action": "switch.turn_on", "target": { "entity_id": "switch.lamp_plug" } },
    ])))
    .expect("a flow");
}

/// What the flow of `actions` asks for when the motion trigger fires at 20:00 UTC: each call's
/// service, in order. Waits run their full time, as in the page's dry run.
fn commands(actions: Value) -> Vec<String> {
    let flow = bring(on_motion(actions)).expect("a flow");
    graph(&flow);
    let run = irori_flows::sim::dry_run(
        &flow,
        &"when_1".parse().expect("a node id"),
        Vec::new(),
        &BTreeMap::new(),
        Some(irori_rules::clock::Place::new("UTC", None).expect("a place")),
        "2026-09-29T20:00:00Z".parse().expect("a time"),
    )
    .expect("runs");
    run.steps
        .iter()
        .filter(|step| step.call.is_some())
        .map(|step| {
            let node =
                serde_json::to_value(&flow).expect("json")["nodes"][step.node.as_str()].clone();
            node["service"].as_str().expect("a call").to_owned()
        })
        .collect()
}

fn light(service: &str) -> Value {
    json!({ "action": service, "target": { "entity_id": "light.hall_ceiling" } })
}

/// A condition that does not hold at 20:00 UTC.
fn never() -> Value {
    json!({ "condition": "template", "value_template": "{{ now().hour < 1 }}" })
}

#[test]
fn a_part_switched_by_a_template_is_refused_wherever_it_is() {
    let guard = "{{ false }}";
    let on = light("light.turn_on");
    let always = json!({ "condition": "template", "value_template": "{{ true }}" });
    let mut guarded_condition = always.clone();
    guarded_condition["enabled"] = json!(guard);
    let mut guarded_call = on.clone();
    guarded_call["enabled"] = json!(guard);
    for action in [
        guarded_call,
        guarded_condition.clone(),
        json!({ "enabled": guard, "sequence": [on] }),
        json!({ "enabled": guard, "parallel": [on, on] }),
        json!({ "enabled": guard, "if": [always], "then": [on] }),
        json!({ "enabled": guard, "choose": [{ "conditions": [always], "sequence": [on] }] }),
        json!({ "enabled": guard, "variables": { "level": 1 } }),
        json!({ "enabled": guard, "wait_template": "{{ true }}" }),
        json!({ "enabled": guard, "delay": 5 }),
        json!({ "if": [guarded_condition], "then": [on] }),
        json!({ "parallel": [{ "enabled": guard, "sequence": [on] }, on] }),
    ] {
        let said = bring(on_motion(json!([action, on]))).expect_err("refused");
        assert!(
            said.iter()
                .any(|why| why.contains("only a fixed true or false")),
            "{action}: {said:?}"
        );
    }
    // Fixed, however Home Assistant takes it.
    for (enabled, sent) in [
        (json!(false), 0),
        (json!("off"), 0),
        (json!(0), 0),
        (json!(true), 1),
        (json!("yes"), 1),
        (Value::Null, 1),
    ] {
        let sent_now = commands(json!([
            { "enabled": enabled, "sequence": [on] },
            light("light.toggle"),
        ]));
        assert_eq!(sent_now.len(), sent + 1, "{enabled}: {sent_now:?}");
    }
}

#[test]
fn a_comparison_keeps_its_parentheses() {
    let none: [String; 0] = [];
    assert_eq!(
        commands(json!([
            { "condition": "template", "value_template": "{{ (true or false) == false }}" },
            light("light.turn_on"),
        ])),
        none
    );
}

#[test]
fn a_parallel_branch_that_gives_up_ends_the_run() {
    let wait = |goes_on: bool| {
        json!([
            { "parallel": [
                { "sequence": [{ "delay": 1 }, light("light.toggle")] },
                { "wait_template": "{{ is_state('binary_sensor.hall_motion', 'on') }}", "timeout": 2, "continue_on_timeout": goes_on },
            ] },
            light("light.turn_on"),
        ])
    };
    assert_eq!(commands(wait(false)), ["light.toggle"]);
    assert_eq!(commands(wait(true)), ["light.toggle", "light.turn_on"]);
    // Inside a choice in a branch, and with one `parallel` in another.
    assert_eq!(
        commands(json!([
            { "parallel": [
                light("light.toggle"),
                { "if": [{ "condition": "template", "value_template": "{{ true }}" }], "then": wait(false) },
            ] },
            light("light.turn_off"),
        ])),
        ["light.toggle", "light.toggle"]
    );
}

#[test]
fn a_condition_step_ends_only_the_steps_it_is_in() {
    let always = json!({ "condition": "template", "value_template": "{{ true }}" });
    let steps = json!([never(), light("light.turn_on")]);
    for block in [
        json!({ "choose": [{ "conditions": [always], "sequence": steps }] }),
        json!({ "choose": [{ "conditions": [never()], "sequence": [] }], "default": steps }),
        json!({ "if": [always], "then": steps }),
        json!({ "if": [never()], "then": [], "else": steps }),
        json!({ "sequence": steps }),
        json!({ "sequence": [{ "sequence": steps }] }),
    ] {
        assert_eq!(
            commands(json!([block, light("light.turn_off")])),
            ["light.turn_off"],
            "{block}"
        );
    }
    // A step after the inner block still runs, and the outer condition ends the outer one.
    assert_eq!(
        commands(json!([
            { "sequence": [
                { "sequence": steps },
                light("light.toggle"),
                never(),
                light("light.turn_on"),
            ] },
            light("light.turn_off"),
        ])),
        ["light.toggle", "light.turn_off"]
    );
    // Outside any block it ends the run, as a stop inside one does.
    assert!(commands(json!([never(), light("light.turn_on")])).is_empty());
    assert!(
        commands(json!([
            { "sequence": [{ "stop": "done" }] },
            light("light.turn_on"),
        ]))
        .is_empty()
    );
}

#[test]
fn every_branch_is_read_even_when_its_condition_cant_come_over() {
    let held = json!({ "condition": "state", "entity_id": "light.porch", "state": "on" });
    let inside = json!([light("light.turn_on"), { "action": "script.announce" }]);
    let elsewhere =
        json!([{ "action": "light.turn_on", "target": { "entity_id": "light.kitchen" } }]);
    for action in [
        json!({ "if": [held], "then": inside, "else": elsewhere }),
        json!({ "choose": [
            { "conditions": [held], "sequence": inside },
            { "conditions": [never()], "sequence": elsewhere },
        ] }),
        json!({ "choose": [{ "conditions": [held], "sequence": inside }], "default": elsewhere }),
        json!({ "repeat": { "while": [held], "sequence": [
            light("light.turn_on"), { "action": "script.announce" }, elsewhere[0],
        ] } }),
    ] {
        let (result, report) = report(on_motion(json!([action])));
        assert!(result.is_err());
        let named: Vec<&str> = report.entities.keys().map(String::as_str).collect();
        for ha in [
            "light.porch",
            "light.kitchen",
            "light.hall_ceiling",
            "script.announce",
        ] {
            assert!(named.contains(&ha), "{ha} is not in {named:?} of {action}");
        }
        assert!(
            report.reasons.iter().any(|reason| reason.waits.is_some()),
            "{:?}",
            report.reasons
        );
    }
    // Every entity of one condition, and every condition of a list.
    let (_, report) = report(on_motion(json!([
        { "condition": "and", "conditions": [
            { "condition": "state", "entity_id": ["light.porch", "light.kitchen"], "state": "on" },
            { "condition": "numeric_state", "entity_id": ["sensor.attic", "sensor.shed"], "below": 3 },
        ] },
    ])));
    assert_eq!(report.reasons.len(), 4, "{:?}", report.reasons);
}
