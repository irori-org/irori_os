//! The flow engine against a scripted home, on a virtual clock.

use std::collections::BTreeMap;

use irori_flow_types::Flow;
use irori_flow_types::api::Severity;
use irori_flow_types::trace::{AbortReason, NearMissKind, Outcome, RunRecord};
use irori_flows::{Arm, CountingIds, Effect, Engine, sim, validate};
use irori_rules::MapRegistry;
use irori_types::{
    Availability, BinarySensorCapabilities, BinarySensorState, Capabilities, Context, ContextId,
    Entity, EntityId, EntityState, LightCapabilities, LightState, MediaPlayerCapabilities,
    MediaPlayerClass, MediaPlayerState, Name, Origin, Playback, SensorCapabilities, SensorState,
    SensorValue, SensorValueType, State, SwitchCapabilities, SwitchState, Timestamp, UniqueId,
};

const TV: &str = "media_player.demo_tv";
const MOTION: &str = "binary_sensor.demo_movement_motion";
const LUX: &str = "sensor.demo_luminosity_illuminance";
const OCCUPANCY: &str = "binary_sensor.demo_mmwave_occupancy";
const LIGHT: &str = "light.demo_hall_light";
const GUESTS: &str = "switch.guests_over";

fn id(s: &str) -> EntityId {
    s.parse().expect("an entity id")
}

fn at(seconds: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_second(1_790_000_000 + seconds).expect("a time"))
}

fn context() -> Context {
    Context {
        id: ContextId::try_from("01K5B2Q9A1B2C3D4E5F6G7H8J9").expect("valid"),
        parent_id: None,
        origin: Origin::System,
    }
}

fn state(entity: &str, value: State, seconds: i64) -> EntityState {
    EntityState {
        entity_id: id(entity),
        availability: Availability::Available,
        state: Some(value),
        attributes: BTreeMap::default(),
        last_changed: at(seconds),
        last_updated: at(seconds),
        last_reported: at(seconds),
        context: context(),
    }
}

fn flag(entity: &str, on: bool, seconds: i64) -> EntityState {
    let value = match id(entity).kind() {
        irori_types::EntityKind::Switch => State::Switch(SwitchState { on }),
        irori_types::EntityKind::Light => State::Light(LightState {
            on,
            brightness: None,
            color_mode: None,
            color_temp_kelvin: None,
            rgb: None,
        }),
        _ => State::BinarySensor(BinarySensorState { on }),
    };
    state(entity, value, seconds)
}

fn lux(value: f64, seconds: i64) -> EntityState {
    state(
        LUX,
        State::Sensor(SensorState {
            value: SensorValue::Number(value),
        }),
        seconds,
    )
}

fn entity(entity: &str, capabilities: Capabilities) -> Entity {
    Entity {
        table: None,
        description: None,
        id: id(entity),
        protocol: "demo".parse().expect("valid"),
        unique_id: UniqueId::try_from(entity.replace('.', "-")).expect("valid"),
        name: Name::try_from("x").expect("valid"),
        device_id: None,
        area_id: None,
        capabilities,
        entity_category: None,
    }
}

fn registry() -> MapRegistry {
    let binary = || Capabilities::BinarySensor(BinarySensorCapabilities { device_class: None });
    MapRegistry {
        entities: [
            entity(MOTION, binary()),
            entity(OCCUPANCY, binary()),
            entity(
                LUX,
                Capabilities::Sensor(SensorCapabilities {
                    value_type: SensorValueType::Number,
                    device_class: None,
                    unit: Some("lx".into()),
                    state_class: None,
                    options: Vec::new(),
                }),
            ),
            entity(
                LIGHT,
                Capabilities::Light(LightCapabilities {
                    brightness: true,
                    color_temp_kelvin: None,
                    rgb: false,
                }),
            ),
            entity(
                GUESTS,
                Capabilities::Switch(SwitchCapabilities { device_class: None }),
            ),
        ]
        .into_iter()
        .map(|e| (e.id.clone(), e))
        .collect(),
        timezone: false,
        location: false,
    }
}

fn hallway() -> Flow {
    serde_json::from_str(include_str!(
        "../../../fixtures/types/flow/valid/hallway.json"
    ))
    .expect("the hallway fixture")
}

fn flow(json: serde_json::Value) -> Flow {
    serde_json::from_value(json).expect("a flow")
}

/// An engine running `flow` in a dark, empty hallway.
fn engine_with(flow: Flow) -> Engine {
    let mut engine = Engine::new(Box::new(CountingIds::default()));
    engine.load_states([
        flag(MOTION, false, 0),
        flag(OCCUPANCY, false, 0),
        lux(8.0, 0),
        flag(LIGHT, false, 0),
        flag(GUESTS, false, 0),
    ]);
    let problems = validate::check(&flow, &registry());
    engine.set_flows(vec![Arm { flow, problems }], at(0));
    engine
}

fn change(engine: &mut Engine, new: EntityState) {
    let now = new.last_updated;
    engine.advance(now);
    let old = engine.state(&new.entity_id).cloned();
    engine.state_changed(old, new, now);
}

/// Answers every call the engine asked for with `ok`, and returns what it asked and what
/// finished.
fn effects(
    engine: &mut Engine,
    now: Timestamp,
) -> (
    Vec<(EntityId, String)>,
    Vec<RunRecord>,
    Vec<irori_flow_types::trace::NearMiss>,
) {
    let mut calls = Vec::new();
    let mut done = Vec::new();
    let mut misses = Vec::new();
    loop {
        let effects = engine.take_effects();
        if effects.is_empty() {
            break;
        }
        for effect in effects {
            match effect {
                Effect::Call {
                    call_id,
                    entity,
                    service,
                    ..
                } => {
                    calls.push((entity, service.to_string()));
                    engine.call_finished(call_id, Ok(()), now);
                }
                Effect::Finished(record) => done.push(*record),
                Effect::NearMiss(miss) => misses.push(miss),
            }
        }
    }
    (calls, done, misses)
}

#[test]
fn the_hallway_fixture_has_no_problems_at_all() {
    let problems = validate::check(&hallway(), &registry());
    assert!(problems.is_empty(), "{problems:#?}");
}

/// A stop on one path ends the run in the same step another path calls: the call still says which
/// flow it is from.
#[test]
fn a_call_names_its_flow_when_the_run_ends_with_it() {
    let flow: Flow = serde_json::from_value(serde_json::json!({
        "id": "on_and_stop", "name": "On and stop",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT },
            "stop": { "type": "stop" },
        },
        "wires": [["motion", "on"], ["motion", "stop"]],
    }))
    .expect("a flow");
    let mut engine = engine_with(flow);
    change(&mut engine, flag(MOTION, true, 10));
    let asked = engine.take_effects();
    assert!(
        asked
            .iter()
            .any(|effect| matches!(effect, Effect::Finished(_))),
        "the run ended: {asked:?}"
    );
    let names: Vec<&str> = asked
        .iter()
        .filter_map(|effect| match effect {
            Effect::Call { run_name, .. } => Some(run_name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["On and stop"]);
}

#[test]
fn motion_in_the_dark_turns_the_light_on_until_the_hall_is_clear() {
    let mut engine = engine_with(hallway());
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done, _) = effects(&mut engine, at(10));
    assert_eq!(calls, [(id(LIGHT), "light.turn_on".to_owned())]);
    assert!(done.is_empty(), "still waiting for the hall to clear");

    // Waiting: the live view says where and until when.
    let active = engine.active(None);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].at[0].node.as_str(), "clear");
    assert_eq!(active[0].at[0].doing, "waiting");
    // Occupancy is already clear, so it's holding: two minutes from when it started looking.
    assert!(active[0].at[0].holding_since.is_some());

    engine.advance(at(10 + 120));
    let (calls, done, _) = effects(&mut engine, at(130));
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
    let run = &done[0];
    assert_eq!(run.outcome, Some(Outcome::Completed));
    let path: Vec<&str> = run.steps.iter().map(|s| s.node.as_str()).collect();
    assert_eq!(path, ["motion", "dark", "on", "clear", "off"]);
    assert_eq!(run.steps[1].reads[0].entity_id, id(LUX));
    assert_eq!(run.steps[1].reads[0].value, serde_json::json!(8.0));
    assert!(
        run.steps[0]
            .note
            .as_deref()
            .is_some_and(|n| n.contains("off → on"))
    );
    // What started it is on the record, and every call is made as this run.
    assert_eq!(run.cause, Some(context().id));

    // A record goes to the page and to disk and comes back the same.
    let written = serde_json::to_string(run).expect("serializes");
    let read: RunRecord = serde_json::from_str(&written).expect("reads back");
    assert_eq!(&read, run);
}

#[test]
fn too_bright_ends_at_the_gate_and_says_what_it_read() {
    let mut engine = engine_with(hallway());
    change(&mut engine, lux(42.0, 5));
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done, _) = effects(&mut engine, at(10));
    assert!(calls.is_empty());
    let run = &done[0];
    assert_eq!(run.outcome, Some(Outcome::Completed));
    assert_eq!(run.summary().summary, "ended at dark → no");
    assert_eq!(run.steps[1].reads[0].value, serde_json::json!(42.0));
}

/// Changes the engine was never sent can't fire anything, and the trigger can't tell; the
/// near-miss log says so, so "why didn't it fire?" has an answer (issue #97).
#[test]
fn missed_changes_are_a_near_miss_for_every_watching_trigger() {
    let mut engine = engine_with(hallway());
    engine.missed(37, at(10));
    let (calls, done, misses) = effects(&mut engine, at(10));
    assert!(calls.is_empty() && done.is_empty(), "nothing runs");
    assert_eq!(misses.len(), 1, "{misses:?}");
    assert_eq!(misses[0].kind, NearMissKind::Missed);
    assert!(
        misses[0].message.contains("37 events") && misses[0].message.contains(MOTION),
        "{}",
        misses[0].message
    );
    // It goes to disk and comes back the same.
    let written = serde_json::to_string(&misses[0]).expect("serializes");
    assert!(written.contains(r#""kind":"missed""#), "{written}");
}

#[test]
fn an_unavailable_sensor_fails_closed_and_is_a_near_miss_for_its_trigger() {
    let mut engine = engine_with(hallway());
    let mut offline = lux(8.0, 5);
    offline.availability = Availability::Unavailable;
    change(&mut engine, offline);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done, _) = effects(&mut engine, at(10));
    assert!(calls.is_empty(), "an unavailable lux reading is not dark");
    assert!(
        done[0].steps[1]
            .note
            .as_deref()
            .is_some_and(|n| n.contains("unavailable")),
        "{:?}",
        done[0].steps[1].note
    );

    let mut gone = flag(MOTION, false, 20);
    gone.availability = Availability::Unavailable;
    change(&mut engine, gone);
    let (_, _, misses) = effects(&mut engine, at(20));
    assert_eq!(misses[0].kind, NearMissKind::Unavailable);
    assert!(misses[0].message.contains("became unavailable"));
}

#[test]
fn restart_starts_over_and_single_refuses_with_a_near_miss() {
    let mut engine = engine_with(hallway());
    change(&mut engine, flag(OCCUPANCY, true, 1));
    change(&mut engine, flag(MOTION, true, 10));
    change(&mut engine, flag(MOTION, false, 12));
    change(&mut engine, flag(MOTION, true, 14));
    let (calls, done, _) = effects(&mut engine, at(14));
    assert_eq!(calls.len(), 2, "turned on twice: once per run");
    assert_eq!(done[0].outcome, Some(Outcome::Superseded));
    assert_eq!(engine.active(None).len(), 1);

    let mut single = hallway();
    single.mode = irori_flow_types::Mode::default();
    let mut engine = engine_with(single);
    change(&mut engine, flag(OCCUPANCY, true, 1));
    change(&mut engine, flag(MOTION, true, 10));
    change(&mut engine, flag(MOTION, false, 12));
    change(&mut engine, flag(MOTION, true, 14));
    let (_, _, misses) = effects(&mut engine, at(14));
    assert_eq!(misses.len(), 1);
    assert_eq!(misses[0].kind, NearMissKind::Dropped);
    assert!(
        misses[0].message.contains("mode is single"),
        "{}",
        misses[0].message
    );
}

#[test]
fn a_hold_that_resets_is_a_near_miss_and_one_that_lasts_fires() {
    let held = flow(serde_json::json!({
        "id": "held", "name": "Held",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true, "for": "5s" } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["motion", "on"]]
    }));
    let mut engine = engine_with(held);
    change(&mut engine, flag(MOTION, true, 10));
    change(&mut engine, flag(MOTION, false, 12));
    let (calls, _, misses) = effects(&mut engine, at(12));
    assert!(calls.is_empty());
    assert_eq!(misses[0].kind, NearMissKind::HoldReset);

    change(&mut engine, flag(MOTION, true, 20));
    engine.advance(at(25));
    let (calls, done, _) = effects(&mut engine, at(25));
    assert_eq!(calls.len(), 1);
    assert!(
        done[0].steps[0]
            .note
            .as_deref()
            .is_some_and(|n| n.contains("held on for 5s"))
    );
}

#[test]
fn a_hold_starts_again_when_its_entity_comes_back_with_the_value_it_had() {
    let held = || {
        flow(serde_json::json!({
            "id": "held", "name": "Held",
            "nodes": {
                "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true, "for": "5s" } },
                "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
            },
            "wires": [["motion", "on"]]
        }))
    };
    // As after a restart: the motion sensor is back in the home, unavailable, still "on".
    let mut engine = engine_with(held());
    let mut restored = flag(MOTION, true, 1);
    restored.availability = Availability::Unavailable;
    change(&mut engine, restored);
    let _ = effects(&mut engine, at(1));

    change(&mut engine, flag(MOTION, true, 10));
    engine.advance(at(15));
    let (calls, done, _) = effects(&mut engine, at(15));
    assert_eq!(calls.len(), 1, "the hold counted from when it came back");
    assert!(
        done[0].steps[0]
            .note
            .as_deref()
            .is_some_and(|n| n.contains("held on for 5s")),
        "{:?}",
        done[0].steps[0].note
    );

    // A trigger without a hold doesn't take coming back for a change.
    let plain = flow(serde_json::json!({
        "id": "plain", "name": "Plain",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["motion", "on"]]
    }));
    let mut engine = engine_with(plain);
    let mut restored = flag(MOTION, true, 1);
    restored.availability = Availability::Unavailable;
    change(&mut engine, restored);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, _, _) = effects(&mut engine, at(10));
    assert!(calls.is_empty());
}

#[test]
fn at_start_a_hold_counts_from_when_its_value_last_changed() {
    let held = || {
        flow(serde_json::json!({
            "id": "held", "name": "Held",
            "nodes": {
                "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true, "for": "10s" } },
                "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
            },
            "wires": [["motion", "on"]]
        }))
    };
    let started = |motion: EntityState, now: i64| {
        let mut engine = Engine::new(Box::new(CountingIds::default()));
        engine.load_states([motion, flag(LIGHT, false, 0)]);
        let flow = held();
        let problems = validate::check(&flow, &registry());
        engine.set_flows(vec![Arm { flow, problems }], at(now));
        engine.start(at(now));
        engine
    };

    // Back on 3 s before the engine was listening, as after a restart: fires 10 s after that.
    let mut engine = started(flag(MOTION, true, 7), 10);
    engine.advance(at(16));
    assert!(effects(&mut engine, at(16)).0.is_empty(), "not yet");
    engine.advance(at(17));
    let (calls, done, _) = effects(&mut engine, at(17));
    assert_eq!(calls.len(), 1);
    assert!(
        done[0].steps[0]
            .note
            .as_deref()
            .is_some_and(|n| n.contains("held on for 10s")),
        "{:?}",
        done[0].steps[0].note
    );

    // On for longer than the hold before the engine started: nothing to fire.
    let mut engine = started(flag(MOTION, true, 0), 30);
    engine.advance(at(60));
    assert!(effects(&mut engine, at(60)).0.is_empty());

    // Not the value it wants: nothing counts.
    let mut engine = started(flag(MOTION, false, 7), 10);
    engine.advance(at(60));
    assert!(effects(&mut engine, at(60)).0.is_empty());

    // Unavailable (restored, its extension not back yet): nothing counts.
    let mut restored = flag(MOTION, true, 7);
    restored.availability = Availability::Unavailable;
    let mut engine = started(restored, 10);
    engine.advance(at(60));
    assert!(effects(&mut engine, at(60)).0.is_empty());
}

#[test]
fn a_number_compared_with_a_converted_sensor_gets_a_warning_naming_it() {
    let warm = flow(serde_json::json!({
        "id": "warm", "name": "Warm",
        "nodes": {
            "hot": { "type": "trigger", "trigger": { "type": "state", "entity": LUX, "above": 70 } },
            "still": { "type": "gate", "condition": { "type": "expr", "expr": format!("num('{LUX}') > 65") } },
            "moving": { "type": "gate", "condition": { "type": "state", "entity": MOTION, "is": true } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["hot", "still"], ["still:yes", "moving"], ["moving:yes", "on"]]
    }));
    let registry = registry();
    assert!(validate::converted(&warm, &registry, &BTreeMap::new()).is_empty());

    let native = BTreeMap::from([(id(LUX), "°F".to_owned())]);
    let problems = validate::converted(&warm, &registry, &native);
    let at: Vec<&str> = problems
        .iter()
        .map(|p| p.node.as_ref().expect("a node").as_str())
        .collect();
    // The trigger and the expression compare numbers with it; the motion gate doesn't.
    assert_eq!(at, ["hot", "still"]);
    assert!(problems.iter().all(|p| p.severity == Severity::Warning));
    assert!(
        problems[0].message.contains("says °F") && problems[0].message.contains("70 here is °C"),
        "{}",
        problems[0].message
    );
}

fn lit(brightness: u8, seconds: i64) -> EntityState {
    state(
        LIGHT,
        State::Light(LightState {
            on: true,
            brightness: Some(brightness),
            color_mode: None,
            color_temp_kelvin: None,
            rgb: None,
        }),
        seconds,
    )
}

#[test]
fn a_trigger_can_watch_one_of_an_entitys_other_values() {
    let bright = flow(serde_json::json!({
        "id": "bright", "name": "Bright",
        "nodes": {
            "up": { "type": "trigger", "trigger": { "type": "state", "entity": LIGHT, "field": "brightness", "above": 200 } },
            "on": { "type": "call", "service": "switch.turn_on", "entity": GUESTS }
        },
        "wires": [["up", "on"]]
    }));
    let mut engine = engine_with(bright);
    change(&mut engine, lit(120, 10));
    // Still on, and brighter, but not past the line: the main value didn't change and the
    // watched one didn't cross.
    change(&mut engine, lit(180, 11));
    let (calls, ..) = effects(&mut engine, at(11));
    assert!(calls.is_empty());

    change(&mut engine, lit(230, 12));
    let (calls, done, _) = effects(&mut engine, at(12));
    assert_eq!(calls.len(), 1);
    let read = &done[0].steps[0].reads[0];
    assert_eq!(read.field.as_ref().map(|f| f.as_str()), Some("brightness"));
    assert_eq!(read.value, serde_json::json!(230.0));
    assert!(
        done[0].steps[0]
            .note
            .as_deref()
            .is_some_and(|n| n.contains("'s brightness went 180 → 230")),
        "{:?}",
        done[0].steps[0].note
    );
}

fn joined(mode: &str) -> Flow {
    flow(serde_json::json!({
        "id": "joined", "name": "Joined",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "slow": { "type": "delay", "for": "3s" },
            "dark": { "type": "gate", "condition": { "type": "expr", "expr": format!("num('{LUX}') < 30") } },
            "both": if mode == "all" {
                serde_json::json!({ "type": "join", "mode": "all", "timeout": "1m" })
            } else {
                serde_json::json!({ "type": "join", "mode": "first" })
            },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["motion", "slow"], ["motion", "dark"], ["slow", "both"], ["dark:yes", "both"], ["both", "on"]]
    }))
}

#[test]
fn a_join_waits_for_every_path_or_lets_the_first_through() {
    let mut engine = engine_with(joined("all"));
    assert!(validate::check(&joined("all"), &registry()).is_empty());
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, _, _) = effects(&mut engine, at(10));
    assert!(calls.is_empty(), "the slow path is not here yet");
    engine.advance(at(13));
    let (calls, done, _) = effects(&mut engine, at(13));
    assert_eq!(calls.len(), 1, "once, not once per path");
    assert_eq!(done[0].outcome, Some(Outcome::Completed));

    let mut engine = engine_with(joined("first"));
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, _, _) = effects(&mut engine, at(10));
    assert_eq!(calls.len(), 1, "the dark path got there first");
    engine.advance(at(13));
    let (calls, done, _) = effects(&mut engine, at(13));
    assert!(calls.is_empty(), "the slow path ends at the join");
    assert!(
        done[0]
            .steps
            .iter()
            .any(|s| s.note.as_deref() == Some("another branch reached this step first"))
    );
}

#[test]
fn a_join_whose_other_path_ended_gives_up_at_once_saying_which() {
    let mut engine = engine_with(joined("all"));
    change(&mut engine, lux(400.0, 5));
    change(&mut engine, flag(MOTION, true, 10));
    engine.advance(at(13));
    let (calls, done, _) = effects(&mut engine, at(13));
    assert!(calls.is_empty());
    let join = done[0]
        .steps
        .iter()
        .rev()
        .find(|s| s.node.as_str() == "both")
        .expect("reached the join");
    assert_eq!(join.port, Some(irori_flow_types::Port::Timeout));
    assert!(
        join.note.as_deref().is_some_and(|n| n.contains("dark")),
        "{:?}",
        join.note
    );
}

#[test]
fn a_failed_call_ends_the_run_with_an_error_unless_its_error_port_is_wired() {
    let mut engine = engine_with(hallway());
    change(&mut engine, flag(MOTION, true, 10));
    let effects = engine.take_effects();
    let Some(Effect::Call { call_id, .. }) = effects.first() else {
        panic!("a call");
    };
    engine.call_finished(*call_id, Err("unavailable: no answer".into()), at(11));
    let done: Vec<RunRecord> = engine
        .take_effects()
        .into_iter()
        .filter_map(|e| match e {
            Effect::Finished(r) => Some(*r),
            _ => None,
        })
        .collect();
    assert!(matches!(&done[0].outcome, Some(Outcome::Error { node, .. }) if node.as_str() == "on"));
}

#[test]
fn editing_or_disabling_a_flow_aborts_its_runs() {
    let mut engine = engine_with(hallway());
    change(&mut engine, flag(OCCUPANCY, true, 1));
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    let mut edited = hallway();
    edited.name = Name::try_from("Hall").expect("valid");
    engine.set_flows(
        vec![Arm {
            flow: edited,
            problems: Vec::new(),
        }],
        at(20),
    );
    let (_, done, _) = effects(&mut engine, at(20));
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Changed
        })
    );
}

#[test]
fn a_dry_run_sends_nothing_and_says_what_it_assumed() {
    let states = vec![
        flag(MOTION, false, 0),
        flag(OCCUPANCY, true, 0),
        lux(400.0, 0),
        flag(LIGHT, false, 0),
    ];
    let overrides = BTreeMap::from([(id(LUX), serde_json::json!(20))]);
    let record = sim::dry_run(
        &hallway(),
        &"motion".parse().expect("valid"),
        states,
        &overrides,
        None,
        at(0),
    )
    .expect("runs");
    let path: Vec<&str> = record.steps.iter().map(|s| s.node.as_str()).collect();
    assert_eq!(
        path,
        ["motion", "dark", "on", "clear", "off"],
        "pretending it is dark"
    );
    assert!(record.steps[2].call.as_ref().is_some_and(|c| c.simulated));
    assert!(
        record
            .assumptions
            .iter()
            .any(|a| a.contains("waited its full time")),
        "{:?}",
        record.assumptions
    );
    // It took ten minutes of pretend time, and no time at all.
    assert_eq!(record.finished_at, Some(at(600)));
}

#[test]
fn a_backtest_replays_history_into_the_runs_it_would_have_made() {
    let history = BTreeMap::from([
        (
            id(MOTION),
            vec![
                flag(MOTION, false, 0),
                flag(MOTION, true, 100),
                flag(MOTION, false, 110),
                flag(MOTION, true, 5000),
                flag(MOTION, false, 5010),
            ],
        ),
        (id(LUX), vec![lux(8.0, 0), lux(300.0, 4000)]),
        (id(OCCUPANCY), vec![flag(OCCUPANCY, false, 0)]),
    ]);
    let (runs, changes) = sim::backtest(&hallway(), &history, &[], None, at(10_000));
    assert_eq!(changes, 5);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].started_at, at(100));
    assert!(
        runs[0].steps.iter().any(|s| s.node.as_str() == "off"),
        "dark then: on, and off again"
    );
    assert_eq!(
        runs[1].summary().summary,
        "ended at dark → no",
        "bright by then"
    );
}

#[test]
fn the_graph_is_checked_where_a_canvas_can_go_wrong() {
    let bad = flow(serde_json::json!({
        "id": "bad", "name": "Bad",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "a": { "type": "call", "service": "light.turn_on", "entity": LIGHT },
            "b": { "type": "call", "service": "light.turn_off", "entity": LIGHT },
            "lonely": { "type": "delay", "for": "1s" },
            "check": { "type": "gate", "condition": { "type": "expr", "expr": "var('level') > 3" } },
            "level": { "type": "set", "name": "level", "expr": "4" },
            "nope": { "type": "call", "service": "light.turn_on", "entity": "light.nope" }
        },
        "wires": [
            ["motion", "a"], ["motion", "b"], ["a", "check"], ["b", "check"],
            ["a", "level"], ["level", "nope"]
        ]
    }));
    let problems = validate::check(&bad, &registry());
    let about = |node: &str| {
        problems
            .iter()
            .filter(|p| p.node.as_ref().is_some_and(|n| n.as_str() == node))
            .map(|p| (p.severity, p.message.clone()))
            .collect::<Vec<_>>()
    };
    assert!(
        about("check")
            .iter()
            .any(|(s, m)| *s == Severity::Warning && m.contains("meet again")),
        "{problems:#?}"
    );
    assert!(
        about("check")
            .iter()
            .any(|(s, m)| *s == Severity::Error && m.contains("var('level')")),
        "{problems:#?}"
    );
    assert!(
        about("lonely")
            .iter()
            .any(|(_, m)| m.contains("never runs")),
        "{problems:#?}"
    );
    assert!(
        about("nope")
            .iter()
            .any(|(s, m)| *s == Severity::Error && m.contains("no such entity")),
        "{problems:#?}"
    );

    // Paths that part at a gate's two ports never both run: they meet freely.
    assert!(validate::check(&hallway(), &registry()).is_empty());

    let circle = flow(serde_json::json!({
        "id": "circle", "name": "Circle",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "a": { "type": "delay", "for": "1s" },
            "b": { "type": "delay", "for": "1s" }
        },
        "wires": [["motion", "a"], ["a", "b"], ["b", "a"], ["b", "motion"]]
    }));
    let problems = validate::check(&circle, &registry());
    assert!(
        problems
            .iter()
            .any(|p| p.message.contains("into a trigger")),
        "{problems:#?}"
    );
    let circle = flow(serde_json::json!({
        "id": "circle", "name": "Circle",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "a": { "type": "delay", "for": "1s" },
            "b": { "type": "delay", "for": "1s" }
        },
        "wires": [["motion", "a"], ["a", "b"], ["b", "a"]]
    }));
    // Going round with no way out is allowed (F1), but only the step limit would end it.
    let problems = validate::check(&circle, &registry());
    assert!(
        problems.iter().any(|p| p.severity == Severity::Warning
            && p.message
                .starts_with("these steps go round in a circle with no way out (a, b)")),
        "{problems:#?}"
    );
    assert!(
        problems.iter().all(|p| p.severity != Severity::Error),
        "{problems:#?}"
    );
}

#[test]
fn queued_runs_take_their_turn() {
    let mut queued = hallway();
    queued.mode =
        serde_json::from_value(serde_json::json!({ "type": "queued", "max": 1 })).expect("a mode");
    let mut engine = engine_with(queued);
    change(&mut engine, flag(OCCUPANCY, true, 1));
    change(&mut engine, flag(MOTION, true, 10));
    change(&mut engine, flag(MOTION, false, 11));
    change(&mut engine, flag(MOTION, true, 12));
    change(&mut engine, flag(MOTION, false, 13));
    change(&mut engine, flag(MOTION, true, 14));
    let (calls, _, misses) = effects(&mut engine, at(14));
    assert_eq!(calls.len(), 1, "one running, one waiting");
    assert_eq!(misses.len(), 1, "the third had nowhere to wait");
    // The first run's call was answered at 14, so its ten-minute wait ends at 614.
    engine.advance(at(14 + 600));
    let (calls, done, _) = effects(&mut engine, at(614));
    assert_eq!(done.len(), 1);
    assert_eq!(
        calls.len(),
        2,
        "the first turns off, the queued one turns on"
    );
}

/// A test a person started waits its turn in a queued flow; when it starts, the run still says
/// who asked for it.
#[test]
fn a_test_that_waited_its_turn_still_says_who_started_it() {
    let mut queued = hallway();
    queued.mode =
        serde_json::from_value(serde_json::json!({ "type": "queued", "max": 1 })).expect("a mode");
    let flow_id = queued.id.clone();
    let mut engine = engine_with(queued);
    change(&mut engine, flag(OCCUPANCY, true, 1));
    change(&mut engine, flag(MOTION, true, 10));
    let leo: irori_types::UserId = "leo".parse().expect("a user id");
    let motion = irori_flow_types::NodeId::try_from("motion").expect("a node id");
    engine
        .fire_by(
            &flow_id,
            &motion,
            Some(irori_flow_types::trace::TestKind::Live),
            Some(leo.clone()),
            at(11),
        )
        .expect("it waits");
    let _ = effects(&mut engine, at(14));
    engine.advance(at(14 + 600));
    let _ = effects(&mut engine, at(614));
    let started: Vec<_> = engine
        .active(None)
        .into_iter()
        .map(|run| run.record.started_by)
        .collect();
    assert_eq!(started, [Some(leo)], "the queued test is the one running");
}

#[test]
fn a_join_that_timed_out_doesnt_go_on_again_when_the_late_path_arrives() {
    let late = flow(serde_json::json!({
        "id": "late", "name": "Late",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "slow": { "type": "delay", "for": "2m" },
            "dark": { "type": "gate", "condition": { "type": "expr", "expr": format!("num('{LUX}') < 30") } },
            "both": { "type": "join", "mode": "all", "timeout": "1m" },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT },
            "off": { "type": "call", "service": "light.turn_off", "entity": LIGHT }
        },
        "wires": [["motion", "slow"], ["motion", "dark"], ["slow", "both"], ["dark:yes", "both"],
                  ["both", "on"], ["both:timeout", "off"]]
    }));
    let mut engine = engine_with(late);
    change(&mut engine, flag(MOTION, true, 10));
    engine.advance(at(70));
    let (calls, _, _) = effects(&mut engine, at(70));
    assert_eq!(
        calls,
        [(id(LIGHT), "light.turn_off".to_owned())],
        "it timed out"
    );
    engine.advance(at(130));
    let (calls, done, _) = effects(&mut engine, at(130));
    assert!(
        calls.is_empty(),
        "the late path ends at the join: {calls:?}"
    );
    assert!(
        done[0]
            .steps
            .iter()
            .any(|s| s.note.as_deref() == Some("arrived after the join had already gone on"))
    );
}

#[test]
fn cancelling_a_queued_flows_run_lets_the_next_one_start() {
    let mut queued = hallway();
    queued.mode =
        serde_json::from_value(serde_json::json!({ "type": "queued", "max": 2 })).expect("a mode");
    let mut engine = engine_with(queued);
    change(&mut engine, flag(OCCUPANCY, true, 1));
    change(&mut engine, flag(MOTION, true, 10));
    change(&mut engine, flag(MOTION, false, 11));
    change(&mut engine, flag(MOTION, true, 12));
    let (calls, _, _) = effects(&mut engine, at(12));
    assert_eq!(calls.len(), 1, "one running, one waiting");
    let first = engine.active(None)[0].record.run_id.clone();
    assert!(engine.cancel(&first, at(20)));
    let (calls, done, _) = effects(&mut engine, at(20));
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Cancelled
        })
    );
    assert_eq!(calls.len(), 1, "the waiting one started");
    assert_eq!(engine.active(None).len(), 1);
}

#[test]
fn a_resync_looks_at_every_wait_again() {
    let mut engine = engine_with(flow(serde_json::json!({
        "id": "waits", "name": "Waits",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "clear": { "type": "wait", "until": { "type": "state", "entity": OCCUPANCY, "is": false }, "timeout": "10m" },
            "off": { "type": "call", "service": "light.turn_off", "entity": LIGHT }
        },
        "wires": [["motion", "clear"], ["clear:matched", "off"]]
    })));
    change(&mut engine, flag(OCCUPANCY, true, 1));
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, _, _) = effects(&mut engine, at(10));
    assert!(calls.is_empty());
    // The change to clear was missed; a resync with the home as it is now still sees it.
    let mut home = engine.states();
    home.retain(|s| s.entity_id != id(OCCUPANCY));
    home.push(flag(OCCUPANCY, false, 30));
    engine.resync(home, at(40));
    let (calls, _, _) = effects(&mut engine, at(40));
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
}

/// Motion works out a brightness from the light level, and the light takes it.
fn worked_out(level: &str) -> Flow {
    flow(serde_json::json!({
        "id": "worked_out", "name": "Worked out",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "level": { "type": "set", "name": "level", "expr": level },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT,
                    "data": { "brightness_pct": { "expr": "var('level')" } } }
        },
        "wires": [["motion", "level"], ["level", "on"]]
    }))
}

#[test]
fn a_call_takes_a_setting_worked_out_earlier_in_the_run() {
    let level = format!("round(clamp(70 - num('{LUX}') / 600 * 25, 45, 70))");
    let flow = worked_out(&level);
    assert!(validate::check(&flow, &registry()).is_empty());
    let mut engine = engine_with(flow);
    change(&mut engine, lux(300.0, 5));
    change(&mut engine, flag(MOTION, true, 10));
    let asked = engine.take_effects();
    let Some(Effect::Call { call_id, data, .. }) = asked.first() else {
        panic!("a call, not {asked:?}");
    };
    let Some(light) = data else {
        panic!("light settings");
    };
    // 70 - 300 / 600 * 25 = 57.5, rounded.
    assert_eq!(light.0["brightness_pct"], 58);
    engine.call_finished(*call_id, Ok(()), at(10));
    let (_, done, _) = effects(&mut engine, at(10));
    let on = done[0]
        .steps
        .iter()
        .find(|s| s.node.as_str() == "on")
        .expect("as written");
    assert_eq!(
        on.call.as_ref().expect("as written").data,
        Some(serde_json::json!({ "brightness_pct": 58 }))
    );
}

const DOOR: &str = "lock.front_door";

/// Motion locks the front door with the code kept under `front_door`.
fn locks_the_door() -> (Flow, MapRegistry) {
    let flow = flow(serde_json::json!({
        "id": "locks_the_door", "name": "Locks the door",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "lock": { "type": "call", "service": "lock.lock", "entity": DOOR,
                      "data": { "code": { "secret": "front_door" } } }
        },
        "wires": [["motion", "lock"]]
    }));
    let mut registry = registry();
    let door = entity(
        DOOR,
        Capabilities::Lock(irori_types::LockCapabilities {
            open: false,
            requires_code: true,
            code_format: Some("^\\d{4}$".into()),
        }),
    );
    registry.entities.insert(door.id.clone(), door);
    (flow, registry)
}

fn door_engine(engine: Engine) -> Engine {
    let (flow, registry) = locks_the_door();
    let problems = validate::check(&flow, &registry);
    assert!(problems.is_empty(), "{problems:#?}");
    let mut engine = engine;
    engine.load_states([flag(MOTION, false, 0)]);
    engine.set_flows(vec![Arm { flow, problems }], at(0));
    engine
}

#[test]
fn a_code_is_read_from_secrets_and_its_trace_keeps_only_its_name() {
    let mut engine = door_engine(Engine::new(Box::new(CountingIds::default())));
    engine.set_codes(BTreeMap::from([(
        "front_door".to_owned(),
        "4321".to_owned(),
    )]));
    change(&mut engine, flag(MOTION, true, 10));
    let asked = engine.take_effects();
    let Some(Effect::Call {
        call_id,
        data: Some(sent),
        ..
    }) = asked.first()
    else {
        panic!("a call with its code");
    };
    assert_eq!(sent.0["code"], "4321", "the code goes to the lock");
    // What's kept on disk while the call is out, so a restart can tell what happened.
    let saved = serde_json::to_string(&engine.saved()).expect("as JSON");
    assert!(saved.contains("front_door"), "{saved}");
    assert!(!saved.contains("4321"), "{saved}");
    engine.call_finished(*call_id, Ok(()), at(10));
    let (_, done, _) = effects(&mut engine, at(10));
    let step = done[0]
        .steps
        .iter()
        .find(|s| s.node.as_str() == "lock")
        .expect("as written");
    assert_eq!(
        step.call.as_ref().expect("as written").data,
        Some(serde_json::json!({ "code": { "secret": "front_door" } }))
    );
    assert!(
        step.note
            .as_deref()
            .is_some_and(|note| note.contains("code from secret front_door")),
        "{:?}",
        step.note
    );
    let record = serde_json::to_string(&done[0]).expect("as JSON");
    assert!(!record.contains("4321"), "the code is nowhere in the trace");
}

#[test]
fn a_code_missing_from_secrets_fails_the_call_and_nothing_is_sent() {
    let mut engine = door_engine(Engine::new(Box::new(CountingIds::default())));
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done, _) = effects(&mut engine, at(10));
    assert!(calls.is_empty(), "nothing is sent");
    assert!(
        matches!(&done[0].outcome, Some(Outcome::Error { node, message })
            if node.as_str() == "lock" && message.contains("front_door") && message.contains("secrets.toml")),
        "{:?}",
        done[0].outcome
    );
}

/// A dry run sends nothing, so it needs no code: one with none in `secrets.toml` runs through.
#[test]
fn a_dry_run_never_reads_a_code() {
    let mut engine = door_engine(Engine::dry(Box::new(CountingIds::default())));
    change(&mut engine, flag(MOTION, true, 10));
    let (_, done, _) = effects(&mut engine, at(10));
    assert!(
        matches!(done[0].outcome, Some(Outcome::Completed)),
        "{:?}",
        done[0].outcome
    );
    let step = done[0]
        .steps
        .iter()
        .find(|s| s.node.as_str() == "lock")
        .expect("as written");
    assert_eq!(
        step.call.as_ref().expect("as written").data,
        Some(serde_json::json!({ "code": { "secret": "front_door" } }))
    );
}

#[test]
fn a_worked_out_setting_is_checked_like_any_expression() {
    // Text where a number belongs.
    let problems = validate::check(&worked_out("'bright'"), &registry());
    assert!(
        problems
            .iter()
            .any(|p| p.node.as_ref().is_some_and(|n| n.as_str() == "on")
                && p.message.contains("work out to a number")),
        "{problems:#?}"
    );
    // A variable nothing sets before the call.
    let mut unset = worked_out("50");
    unset.wires.retain(|w| w.to.as_str() != "on");
    unset
        .wires
        .push(serde_json::from_value(serde_json::json!(["motion", "on"])).expect("as written"));
    let problems = validate::check(&unset, &registry());
    assert!(
        problems.iter().any(|p| p.message.contains("var('level')")),
        "{problems:#?}"
    );
}

#[test]
fn a_setting_that_cant_be_worked_out_is_a_failed_call() {
    let mut direct = worked_out("1");
    direct.nodes.remove(&"level".parse().expect("as written"));
    direct.wires =
        vec![serde_json::from_value(serde_json::json!(["motion", "on"])).expect("as written")];
    if let Some(irori_flow_types::Node::Call {
        data: Some(data), ..
    }) = direct.nodes.get_mut(&"on".parse().expect("as written"))
    {
        data.0.insert(
            "brightness_pct".into(),
            serde_json::from_value(serde_json::json!({ "expr": format!("num('{LUX}')") }))
                .expect("as written"),
        );
    }
    assert!(validate::check(&direct, &registry()).is_empty());
    let mut engine = engine_with(direct);
    let mut offline = lux(8.0, 5);
    offline.availability = Availability::Unavailable;
    change(&mut engine, offline);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done, _) = effects(&mut engine, at(10));
    assert!(calls.is_empty(), "nothing is sent");
    assert!(
        matches!(&done[0].outcome, Some(Outcome::Error { node, message }) if node.as_str() == "on" && message.contains("unavailable")),
        "{:?}",
        done[0].outcome
    );
}

#[test]
fn a_no_from_several_checks_says_which_one_and_reads_them_all() {
    let checks = flow(serde_json::json!({
        "id": "checks", "name": "Checks",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "wanted": { "type": "gate", "condition": { "type": "all", "conditions": [
                { "type": "state", "entity": OCCUPANCY, "is": true },
                { "type": "expr", "expr": format!("num('{LUX}') < 30") },
                { "type": "state", "entity": GUESTS, "is": false }
            ] } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["motion", "wanted"], ["wanted:yes", "on"]]
    }));
    let mut engine = engine_with(checks);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done, _) = effects(&mut engine, at(10));
    assert!(calls.is_empty());
    let gate = &done[0].steps[1];
    let note = gate.note.as_deref().unwrap_or_default();
    // Occupancy is what said no; the dark and the guests were fine.
    assert!(note.contains(&format!("{OCCUPANCY} is on ✗")), "{note}");
    assert!(note.contains(&format!("num('{LUX}') < 30 ✓")), "{note}");
    assert!(note.ends_with("→ no"), "{note}");
    assert_eq!(gate.reads.len(), 3, "every check's reading is kept");
}

/// A light that comes on when the hall gets dark and stays dark for 30s.
fn got_dark() -> Flow {
    flow(serde_json::json!({
        "id": "got_dark", "name": "Got dark",
        "nodes": {
            "dark": { "type": "trigger", "trigger": { "type": "state", "entity": LUX, "below": 30, "for": "30s" } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["dark", "on"]]
    }))
}

#[test]
fn a_level_trigger_fires_once_it_has_held_below_and_not_while_it_wobbles() {
    assert!(validate::check(&got_dark(), &registry()).is_empty());
    let mut engine = engine_with(got_dark());
    change(&mut engine, lux(300.0, 1));
    // Down below 30, then about inside the range: the hold keeps going.
    change(&mut engine, lux(25.0, 10));
    change(&mut engine, lux(22.0, 20));
    change(&mut engine, lux(28.0, 30));
    let (calls, _, misses) = effects(&mut engine, at(30));
    assert!(calls.is_empty(), "30s have not passed yet");
    assert!(misses.is_empty(), "{misses:?}");
    engine.advance(at(40));
    let (calls, done, _) = effects(&mut engine, at(40));
    assert_eq!(calls, [(id(LIGHT), "light.turn_on".to_owned())]);
    assert_eq!(done.len(), 1);
    // Already below: another dark reading isn't another crossing.
    change(&mut engine, lux(10.0, 50));
    engine.advance(at(90));
    let (calls, _, _) = effects(&mut engine, at(90));
    assert!(calls.is_empty());
}

#[test]
fn a_level_trigger_that_goes_back_up_before_its_hold_is_a_near_miss() {
    let mut engine = engine_with(got_dark());
    change(&mut engine, lux(300.0, 1));
    change(&mut engine, lux(20.0, 10));
    change(&mut engine, lux(80.0, 20));
    engine.advance(at(60));
    let (calls, _, misses) = effects(&mut engine, at(60));
    assert!(calls.is_empty());
    assert_eq!(misses.len(), 1);
    assert_eq!(misses[0].kind, NearMissKind::HoldReset);
}

#[test]
fn a_trigger_can_wait_for_any_of_several_values() {
    let tv = flow(serde_json::json!({
        "id": "stopped", "name": "Stopped",
        "nodes": {
            "stopped": { "type": "trigger", "trigger": { "type": "state", "entity": GUESTS, "to": [true, false] } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["stopped", "on"]]
    }));
    assert!(validate::check(&tv, &registry()).is_empty());
    let written = serde_json::to_value(&tv).expect("serializes");
    assert_eq!(
        written["nodes"]["stopped"]["trigger"]["to"],
        serde_json::json!([true, false])
    );
    let mut engine = engine_with(tv);
    change(&mut engine, flag(GUESTS, true, 5));
    let (first, _, _) = effects(&mut engine, at(5));
    change(&mut engine, flag(GUESTS, false, 6));
    let (second, _, _) = effects(&mut engine, at(6));
    assert_eq!((first.len(), second.len()), (1, 1));
}

#[test]
fn levels_and_value_lists_are_checked() {
    let bad = |trigger: serde_json::Value| {
        serde_json::from_value::<Flow>(serde_json::json!({
            "id": "x", "name": "X",
            "nodes": { "t": { "type": "trigger", "trigger": trigger } }
        }))
    };
    assert!(
        bad(serde_json::json!({ "type": "state", "entity": LUX, "below": 30, "to": 5 })).is_err()
    );
    assert!(
        bad(serde_json::json!({ "type": "state", "entity": LUX, "above": 30, "below": 10 }))
            .is_err()
    );
    assert!(
        bad(serde_json::json!({ "type": "state", "entity": GUESTS, "to": [true, true] })).is_err()
    );
    assert!(bad(serde_json::json!({ "type": "state", "entity": GUESTS, "to": [] })).is_err());
    assert!(
        bad(serde_json::json!({ "type": "state", "entity": GUESTS, "from": [true, true] }))
            .is_err()
    );
    assert!(bad(serde_json::json!({ "type": "state", "entity": GUESTS, "from": [] })).is_err());
    assert!(
        bad(serde_json::json!({ "type": "state", "entity": LUX, "below": 30, "from": [5, 6] }))
            .is_err()
    );
    let on_a_switch = bad(serde_json::json!({ "type": "state", "entity": GUESTS, "below": 3 }))
        .expect("the file is fine");
    let problems = validate::check(&on_a_switch, &registry());
    assert!(
        problems
            .iter()
            .any(|p| p.message.contains("sensor with numbers")),
        "{problems:#?}"
    );
}

fn playback(word: Playback, seconds: i64) -> EntityState {
    state(
        TV,
        State::MediaPlayer(MediaPlayerState {
            state: word,
            volume: None,
            muted: None,
            title: None,
            artist: None,
            album: None,
            app: None,
            content_type: None,
            duration: None,
            position: None,
        }),
        seconds,
    )
}

fn home_with_tv() -> MapRegistry {
    let mut home = registry();
    home.entities.insert(
        id(TV),
        entity(
            TV,
            Capabilities::MediaPlayer(MediaPlayerCapabilities {
                device_class: Some(MediaPlayerClass::Tv),
                volume: true,
                mute: true,
                seek: false,
                play_media: true,
                queue: false,
                turn_on: true,
                turn_off: true,
            }),
        ),
    );
    home
}

/// Playing turns the light on, once the check agrees it is playing. Paused turns it off.
fn tv_lights() -> Flow {
    flow(serde_json::json!({
        "id": "tv_lights", "name": "TV lights",
        "nodes": {
            "playing": { "type": "trigger", "trigger": { "type": "state", "entity": TV, "to": "playing" } },
            "paused": { "type": "trigger", "trigger": { "type": "state", "entity": TV, "to": "paused" } },
            "is_playing": { "type": "gate", "condition": { "type": "state", "entity": TV, "is": "playing" } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT },
            "off": { "type": "call", "service": "light.turn_off", "entity": LIGHT }
        },
        "wires": [
            ["playing", "is_playing"],
            ["paused", "is_playing"],
            ["is_playing:yes", "on"],
            ["is_playing:no", "off"]
        ]
    }))
}

fn engine_with_tv(flow: Flow) -> Engine {
    let mut engine = Engine::new(Box::new(CountingIds::default()));
    engine.load_states([
        flag(MOTION, false, 0),
        flag(OCCUPANCY, false, 0),
        lux(8.0, 0),
        flag(LIGHT, false, 0),
        flag(GUESTS, false, 0),
        playback(Playback::Idle, 0),
    ]);
    let problems = validate::check(&flow, &home_with_tv());
    assert!(problems.is_empty(), "{problems:#?}");
    engine.set_flows(vec![Arm { flow, problems }], at(0));
    engine
}

#[test]
fn a_media_player_fires_when_it_changes_to_playing_and_a_check_can_ask_if_it_is() {
    let mut engine = engine_with_tv(tv_lights());

    change(&mut engine, playback(Playback::Playing, 10));
    let (calls, done, _) = effects(&mut engine, at(10));
    assert_eq!(calls, [(id(LIGHT), "light.turn_on".to_owned())]);
    assert!(
        done[0].steps[0]
            .note
            .as_deref()
            .is_some_and(|note| note.contains("\"idle\" → \"playing\"")),
        "{:?}",
        done[0].steps[0].note
    );
    assert!(
        done[0].steps[1]
            .note
            .as_deref()
            .is_some_and(|note| note.contains("→ yes")),
        "{:?}",
        done[0].steps[1].note
    );

    change(&mut engine, playback(Playback::Paused, 20));
    let (calls, done, _) = effects(&mut engine, at(20));
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
    assert!(
        done[0].steps[1]
            .note
            .as_deref()
            .is_some_and(|note| note.contains("→ no")),
        "{:?}",
        done[0].steps[1].note
    );

    // Idle is a playback word this flow leaves alone.
    change(&mut engine, playback(Playback::Idle, 30));
    let (calls, _, _) = effects(&mut engine, at(30));
    assert!(calls.is_empty());

    let unknown = flow(serde_json::json!({
        "id": "bad_word", "name": "Bad word",
        "nodes": {
            "playing": { "type": "trigger", "trigger": { "type": "state", "entity": TV, "to": "on" } }
        }
    }));
    let problems = validate::check(&unknown, &home_with_tv());
    assert!(
        problems
            .iter()
            .any(|problem| problem.message.contains("never")),
        "{problems:#?}"
    );
}

/// The light goes on when the TV does what `trigger` says.
fn tv_trigger(trigger: serde_json::Value) -> Flow {
    flow(serde_json::json!({
        "id": "tv_stopped", "name": "TV stopped",
        "nodes": {
            "tv": { "type": "trigger", "trigger": trigger },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["tv", "on"]]
    }))
}

/// How many runs the TV changing to `word` started.
fn runs_after(engine: &mut Engine, word: Playback, seconds: i64) -> usize {
    change(engine, playback(word, seconds));
    effects(engine, at(seconds)).0.len()
}

#[test]
fn a_trigger_can_say_what_it_changes_from_and_leave_out_what_to() {
    let mut engine = engine_with_tv(tv_trigger(serde_json::json!({
        "type": "state", "entity": TV, "from": "playing"
    })));

    // Idle → playing isn't a change from playing.
    assert_eq!(runs_after(&mut engine, Playback::Playing, 10), 0);
    // Playing → anything else is.
    assert_eq!(runs_after(&mut engine, Playback::Paused, 20), 1);
    assert_eq!(runs_after(&mut engine, Playback::Idle, 30), 0);
    assert_eq!(runs_after(&mut engine, Playback::Playing, 40), 0);
    assert_eq!(runs_after(&mut engine, Playback::Off, 50), 1);
}

#[test]
fn a_trigger_with_from_and_to_fires_on_that_change_only() {
    let stopped = tv_trigger(serde_json::json!({
        "type": "state", "entity": TV, "from": ["playing", "paused"], "to": ["idle", "off"]
    }));
    // A list is written back as a list.
    let written = serde_json::to_value(&stopped).expect("writes");
    assert_eq!(
        written["nodes"]["tv"]["trigger"]["from"],
        serde_json::json!(["playing", "paused"])
    );
    let mut engine = engine_with_tv(stopped);

    assert_eq!(runs_after(&mut engine, Playback::Playing, 10), 0);
    assert_eq!(runs_after(&mut engine, Playback::Paused, 20), 0);
    // Paused → idle: from one of them, to one of them.
    assert_eq!(runs_after(&mut engine, Playback::Idle, 30), 1);
    // Idle → off goes to the right place, but not from the right one.
    assert_eq!(runs_after(&mut engine, Playback::Off, 40), 0);
    assert_eq!(runs_after(&mut engine, Playback::Buffering, 50), 0);
    assert_eq!(runs_after(&mut engine, Playback::Idle, 60), 0);
    assert_eq!(runs_after(&mut engine, Playback::Playing, 70), 0);
    assert_eq!(runs_after(&mut engine, Playback::Off, 80), 1);
}

#[test]
fn a_hold_keeps_going_while_the_value_stays_where_the_trigger_wants_it() {
    let mut engine = engine_with_tv(tv_trigger(serde_json::json!({
        "type": "state", "entity": TV, "from": "playing", "to": ["paused", "idle"], "for": "10s"
    })));
    change(&mut engine, playback(Playback::Playing, 10));
    change(&mut engine, playback(Playback::Paused, 20));
    // Paused → idle isn't from playing, but it's still stopped: the ten seconds keep counting.
    change(&mut engine, playback(Playback::Idle, 25));
    let (calls, _, misses) = effects(&mut engine, at(25));
    assert!(calls.is_empty());
    assert!(misses.is_empty(), "{misses:#?}");
    engine.advance(at(30));
    let (calls, _, _) = effects(&mut engine, at(30));
    assert_eq!(calls.len(), 1);

    // Going somewhere else before the time is up is a near-miss, as it always was.
    change(&mut engine, playback(Playback::Playing, 40));
    change(&mut engine, playback(Playback::Paused, 50));
    change(&mut engine, playback(Playback::Playing, 55));
    engine.advance(at(70));
    let (calls, _, misses) = effects(&mut engine, at(70));
    assert!(calls.is_empty());
    assert_eq!(misses[0].kind, NearMissKind::HoldReset);
}

#[test]
fn a_hold_from_a_value_ends_when_it_goes_back_to_it() {
    let mut engine = engine_with_tv(tv_trigger(serde_json::json!({
        "type": "state", "entity": TV, "from": "playing", "for": "10s"
    })));
    change(&mut engine, playback(Playback::Playing, 10));
    change(&mut engine, playback(Playback::Paused, 20));
    change(&mut engine, playback(Playback::Playing, 25));
    engine.advance(at(40));
    let (calls, _, misses) = effects(&mut engine, at(40));
    assert!(calls.is_empty());
    assert_eq!(misses[0].kind, NearMissKind::HoldReset);

    // Away from playing and staying away, wherever it wanders, fires.
    change(&mut engine, playback(Playback::Paused, 50));
    change(&mut engine, playback(Playback::Idle, 55));
    engine.advance(at(60));
    let (calls, _, _) = effects(&mut engine, at(60));
    assert_eq!(calls.len(), 1);
}

#[test]
fn what_a_trigger_changes_from_is_checked_like_what_it_changes_to() {
    let problems_of = |trigger: serde_json::Value, home: &MapRegistry| {
        validate::check(&tv_trigger(trigger), home)
            .into_iter()
            .map(|problem| format!("{:?}: {}", problem.field, problem.message))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let unknown_word = problems_of(
        serde_json::json!({ "type": "state", "entity": TV, "from": ["playing", "on"] }),
        &home_with_tv(),
    );
    assert!(unknown_word.contains("from"), "{unknown_word}");
    assert!(unknown_word.contains("never \"on\""), "{unknown_word}");

    let wrong_shape = problems_of(
        serde_json::json!({ "type": "state", "entity": TV, "from": true }),
        &home_with_tv(),
    );
    assert!(wrong_shape.contains("from"), "{wrong_shape}");
    assert!(wrong_shape.contains("a boolean"), "{wrong_shape}");

    let nowhere = problems_of(
        serde_json::json!({ "type": "state", "entity": TV, "from": "playing", "to": ["playing"] }),
        &home_with_tv(),
    );
    assert!(nowhere.contains("never fires"), "{nowhere}");
    // Lists that share a value still have somewhere to go.
    let somewhere = problems_of(
        serde_json::json!({
            "type": "state", "entity": TV, "from": ["playing", "paused"], "to": ["paused", "idle"]
        }),
        &home_with_tv(),
    );
    assert!(somewhere.is_empty(), "{somewhere}");
}

const BUTTON: &str = "event.desk_button_action";
const BLIND: &str = "cover.study_blind";

fn press(event_type: &str, seconds: i64) -> EntityState {
    state(
        BUTTON,
        State::Event(irori_types::EventState {
            event_type: event_type.to_owned(),
        }),
        seconds,
    )
}

/// A home with a smart button (a Tuya IH-K663: `single` and `double`) and a blind that can be
/// sent to a position but has no slats.
fn home_with_button() -> MapRegistry {
    let mut home = registry();
    home.entities.insert(
        id(BUTTON),
        entity(
            BUTTON,
            Capabilities::Event(irori_types::EventCapabilities {
                event_types: vec!["single".into(), "double".into()],
                device_class: None,
            }),
        ),
    );
    home.entities.insert(
        id(BLIND),
        entity(
            BLIND,
            Capabilities::Cover(irori_types::CoverCapabilities {
                device_class: None,
                position: true,
                tilt: false,
                stop: true,
            }),
        ),
    );
    home
}

/// One press toggles the light; a double press sends the blind half way.
fn button_flow() -> Flow {
    flow(serde_json::json!({
        "id": "desk_button", "name": "Desk button",
        "nodes": {
            "single": { "type": "trigger", "trigger": { "type": "state", "entity": BUTTON, "to": "single" } },
            "double": { "type": "trigger", "trigger": { "type": "state", "entity": BUTTON, "to": "double" } },
            "toggle": { "type": "call", "service": "light.toggle", "entity": LIGHT },
            "half": { "type": "call", "service": "cover.set_position", "entity": BLIND,
                      "data": { "position": 50 } }
        },
        "wires": [["single", "toggle"], ["double", "half"]]
    }))
}

fn engine_with_button(flow: Flow) -> Engine {
    let mut engine = Engine::new(Box::new(CountingIds::default()));
    engine.load_states([flag(LIGHT, false, 0), press("single", 0)]);
    let problems = validate::check(&flow, &home_with_button());
    assert!(problems.is_empty(), "{problems:#?}");
    engine.set_flows(vec![Arm { flow, problems }], at(0));
    engine
}

#[test]
fn every_press_of_a_button_fires_even_the_same_one_twice() {
    let mut engine = engine_with_button(button_flow());

    // The value it already had, pressed again: a change of nothing, and still a press.
    change(&mut engine, press("single", 10));
    let (calls, done, _) = effects(&mut engine, at(10));
    assert_eq!(calls, [(id(LIGHT), "light.toggle".to_owned())]);
    assert!(
        done[0].steps[0]
            .note
            .as_deref()
            .is_some_and(|note| note.contains("\"single\"")),
        "{:?}",
        done[0].steps[0].note
    );
    change(&mut engine, press("single", 20));
    let (calls, _, _) = effects(&mut engine, at(20));
    assert_eq!(calls, [(id(LIGHT), "light.toggle".to_owned())]);

    // Another kind of press starts the other path, and the call carries its setting.
    change(&mut engine, press("double", 30));
    let asked = engine.take_effects();
    let Some(Effect::Call {
        entity,
        service,
        data,
        ..
    }) = asked.first()
    else {
        panic!("a call, not {asked:?}");
    };
    assert_eq!(entity, &id(BLIND));
    assert_eq!(service.to_string(), "cover.set_position");
    assert_eq!(data.as_ref().expect("its position").0["position"], 50);
}

#[test]
fn a_button_going_out_of_reach_and_back_is_not_a_press() {
    let mut engine = engine_with_button(button_flow());
    change(&mut engine, press("single", 10));
    let _ = effects(&mut engine, at(10));

    // Unavailable, then back: reported again, but nothing happened. The core leaves
    // `last_changed` where the press put it.
    let mut gone = press("single", 10);
    gone.availability = Availability::Unavailable;
    gone.last_updated = at(20);
    change(&mut engine, gone);
    let mut back = press("single", 10);
    back.last_updated = at(30);
    change(&mut engine, back);

    let (calls, _, _) = effects(&mut engine, at(30));
    assert!(calls.is_empty(), "{calls:?}");
}

#[test]
fn a_press_is_not_something_to_check_or_wait_for_and_a_blind_is_asked_only_what_it_can_do() {
    let problems_of = |nodes: serde_json::Value| {
        let flow = flow(serde_json::json!({ "id": "odd", "name": "Odd", "nodes": nodes }));
        validate::check(&flow, &home_with_button())
            .into_iter()
            .map(|problem| problem.message)
            .collect::<Vec<_>>()
            .join("\n")
    };

    let unknown_press = problems_of(serde_json::json!({
        "t": { "type": "trigger", "trigger": { "type": "state", "entity": BUTTON, "to": "hold" } }
    }));
    assert!(unknown_press.contains("never"), "{unknown_press}");

    let held = problems_of(serde_json::json!({
        "t": { "type": "trigger", "trigger": { "type": "state", "entity": BUTTON, "to": "single", "for": "5s" } }
    }));
    assert!(held.contains("cannot hold"), "{held}");

    let checked = problems_of(serde_json::json!({
        "t": { "type": "trigger", "trigger": { "type": "state", "entity": BUTTON } },
        "g": { "type": "gate", "condition": { "type": "state", "entity": BUTTON, "is": "single" } }
    }));
    assert!(checked.contains("trigger instead"), "{checked}");

    // No slats, so nothing to tilt; a position past the end; a word that isn't a number.
    let tilted = problems_of(serde_json::json!({
        "t": { "type": "trigger", "trigger": { "type": "state", "entity": BUTTON } },
        "c": { "type": "call", "service": "cover.set_tilt", "entity": BLIND, "data": { "tilt": 40 } }
    }));
    assert!(tilted.contains("tilt"), "{tilted}");

    // A setting worked out when it runs is checked by its range, not a stand-in's luck.
    let worked = problems_of(serde_json::json!({
        "t": { "type": "trigger", "trigger": { "type": "state", "entity": BUTTON } },
        "c": { "type": "call", "service": "cover.set_position", "entity": BLIND,
               "data": { "position": { "expr": format!("num('{LUX}') / 10") } } }
    }));
    assert!(
        !worked.contains("position"),
        "a worked-out position is fine: {worked}"
    );

    // Past the end of what a position can be: the blind itself says so.
    let past = problems_of(serde_json::json!({
        "t": { "type": "trigger", "trigger": { "type": "state", "entity": BUTTON } },
        "c": { "type": "call", "service": "cover.set_position", "entity": BLIND,
               "data": { "position": 140 } }
    }));
    assert!(past.contains("140"), "{past}");

    for (service, data, said) in [
        ("cover.set_position", serde_json::json!({}), "position"),
        (
            "cover.open",
            serde_json::json!({ "position": 10 }),
            "does not take data",
        ),
        ("lock.unlock", serde_json::json!({ "code": "1234" }), "code"),
    ] {
        let refused = serde_json::from_value::<Flow>(serde_json::json!({
            "id": "odd", "name": "Odd",
            "nodes": { "c": { "type": "call", "service": service, "entity": BLIND, "data": data } }
        }))
        .expect_err("refused as it is read");
        assert!(refused.to_string().contains(said), "{service}: {refused}");
    }
}

/// A lamp takes a narrower band of colour temperatures than lights in general. A temperature
/// worked out when the call runs can't be checked against it beforehand, and mustn't be
/// refused for where a stand-in happened to fall; a lamp with no colour temperature at all
/// still is.
#[test]
fn a_worked_out_setting_is_not_refused_for_where_a_stand_in_falls() {
    const LAMP: &str = "light.reading_lamp";
    let with_lamp = |color_temp_kelvin| {
        let mut home = registry();
        home.entities.insert(
            id(LAMP),
            entity(
                LAMP,
                Capabilities::Light(irori_types::LightCapabilities {
                    brightness: true,
                    color_temp_kelvin,
                    rgb: false,
                }),
            ),
        );
        home
    };
    let warm = flow(serde_json::json!({
        "id": "warm", "name": "Warm",
        "nodes": {
            "t": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LAMP,
                    "data": { "color_temp_kelvin": { "expr": format!("2200 + num('{LUX}')") } } }
        },
        "wires": [["t", "on"]]
    }));

    let narrow = with_lamp(Some(irori_types::ColorTempRange {
        min: 2200,
        max: 4000,
    }));
    let problems = validate::check(&warm, &narrow);
    assert!(problems.is_empty(), "{problems:#?}");

    let problems = validate::check(&warm, &with_lamp(None));
    assert!(
        problems
            .iter()
            .any(|problem| problem.message.contains("color temperature")),
        "{problems:#?}"
    );
}

// ---- the clock (flows.md §3: `time`, `sun`) -------------------------------------------------

fn moment(text: &str) -> Timestamp {
    Timestamp::from_jiff(text.parse().expect("a time"))
}

fn brussels() -> irori_rules::clock::Place {
    irori_rules::clock::Place::new("Europe/Brussels", Some((50.8467, 4.3525))).expect("a place")
}

fn at_seven() -> Flow {
    serde_json::from_str(include_str!(
        "../../../fixtures/types/flow/valid/hall_light_at_seven.json"
    ))
    .expect("a flow")
}

fn before_sunset() -> Flow {
    serde_json::from_str(include_str!(
        "../../../fixtures/types/flow/valid/hall_light_before_sunset.json"
    ))
    .expect("a flow")
}

fn armed(flow: Flow) -> Vec<Arm> {
    vec![Arm {
        flow,
        problems: Vec::new(),
    }]
}

fn finished(engine: &mut Engine) -> Vec<irori_flow_types::trace::RunRecord> {
    engine
        .take_effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Finished(record) => Some(*record),
            _ => None,
        })
        .collect()
}

#[test]
fn a_time_of_day_fires_at_its_minute_and_again_the_next_day_it_is_for() {
    let mut engine = Engine::dry(Box::new(CountingIds::default()));
    engine.load_states([flag(LIGHT, false, 0)]);
    // Friday 3 July 2026, 06:00 in Brussels.
    let start = moment("2026-07-03T04:00:00Z");
    engine.set_place(Some(brussels()), start);
    engine.set_flows(armed(at_seven()), start);

    let seven = moment("2026-07-03T05:00:00Z");
    assert_eq!(engine.next_deadline(), Some(seven));
    // A minute early, nothing.
    engine.advance(moment("2026-07-03T04:59:00Z"));
    assert!(finished(&mut engine).is_empty());

    engine.advance(seven);
    let runs = finished(&mut engine);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].started_at, seven);
    assert_eq!(runs[0].trigger.as_str(), "seven");
    let note = runs[0].steps[0].note.clone().unwrap_or_default();
    assert_eq!(note, "it is 07:00 on Friday");

    // Weekdays only: the weekend is skipped, and Monday is next.
    let flow = at_seven().id;
    let next = engine.next_clock(&flow);
    assert_eq!(
        next.values().copied().collect::<Vec<_>>(),
        [moment("2026-07-06T05:00:00Z")]
    );
}

#[test]
fn without_a_place_nothing_is_on_the_clock_and_saying_one_winds_it() {
    let mut engine = Engine::dry(Box::new(CountingIds::default()));
    let start = moment("2026-07-03T04:00:00Z");
    engine.set_flows(armed(at_seven()), start);
    assert_eq!(engine.next_deadline(), None);

    engine.set_place(Some(brussels()), start);
    assert_eq!(engine.next_deadline(), Some(moment("2026-07-03T05:00:00Z")));

    // The home moves: seven o'clock is seven o'clock there.
    let tokyo = irori_rules::clock::Place::new("Asia/Tokyo", None).expect("a place");
    engine.set_place(Some(tokyo), start);
    assert_eq!(engine.next_deadline(), Some(moment("2026-07-05T22:00:00Z")));

    engine.set_place(None, start);
    assert_eq!(engine.next_deadline(), None);
}

#[test]
fn a_flow_turned_off_comes_off_the_clock() {
    let mut engine = Engine::dry(Box::new(CountingIds::default()));
    let start = moment("2026-07-03T04:00:00Z");
    engine.set_place(Some(brussels()), start);
    let mut flow = at_seven();
    flow.enabled = false;
    engine.set_flows(armed(flow), start);
    assert_eq!(engine.next_deadline(), None);
}

#[test]
fn half_an_hour_before_sunset_fires_then_and_says_so() {
    let mut engine = Engine::dry(Box::new(CountingIds::default()));
    engine.load_states([flag(LIGHT, false, 0)]);
    let start = moment("2026-06-21T10:00:00Z");
    engine.set_place(Some(brussels()), start);
    engine.set_flows(armed(before_sunset()), start);

    // Sunset in Brussels on 21 June is 22:00 at home, so this is 21:30 — 19:30Z.
    let due = engine.next_deadline().expect("on the clock");
    let off =
        (due.as_jiff().as_second() - moment("2026-06-21T19:30:00Z").as_jiff().as_second()).abs();
    assert!(off < 120, "{due:?}");

    engine.advance(due);
    let runs = finished(&mut engine);
    assert_eq!(runs.len(), 1);
    let note = runs[0].steps[0].note.clone().unwrap_or_default();
    assert!(note.starts_with("30m before sunset (21:"), "{note}");
    // And tomorrow's is already waiting.
    assert!(engine.next_deadline().is_some_and(|next| next > due));
}

#[test]
fn the_sun_without_a_location_is_not_on_the_clock() {
    let mut engine = Engine::dry(Box::new(CountingIds::default()));
    let start = moment("2026-06-21T10:00:00Z");
    let zone_only = irori_rules::clock::Place::new("Europe/Brussels", None).expect("a place");
    engine.set_place(Some(zone_only), start);
    engine.set_flows(armed(before_sunset()), start);
    assert_eq!(engine.next_deadline(), None);
}

#[test]
fn the_checks_say_where_to_set_what_is_missing() {
    let mut home = registry();
    let problems = validate::check(&at_seven(), &home);
    assert!(
        problems
            .iter()
            .any(|p| p.message.contains("Settings → Location and time zone")),
        "{problems:?}"
    );
    home.timezone = true;
    assert!(
        validate::check(&at_seven(), &home)
            .iter()
            .all(|p| !p.is_error())
    );
    // The sun wants the location too.
    assert!(
        validate::check(&before_sunset(), &home)
            .iter()
            .any(|p| p.is_error())
    );
    home.location = true;
    assert!(
        validate::check(&before_sunset(), &home)
            .iter()
            .all(|p| !p.is_error())
    );
}

#[test]
fn a_backtest_finds_the_run_a_time_of_day_would_have_made() {
    // Nothing watched, so the day before is replayed on the clock alone. Friday 3 July, noon.
    let to = moment("2026-07-03T10:00:00Z");
    let (runs, changes) = sim::backtest(
        &at_seven(),
        &BTreeMap::new(),
        &[flag(LIGHT, false, 0)],
        Some(brussels()),
        to,
    );
    assert_eq!(changes, 0);
    // Thursday's 07:00 was more than a day ago; Friday's is inside the window.
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].started_at, moment("2026-07-03T05:00:00Z"));
}

#[test]
fn a_dry_run_of_a_time_trigger_ends() {
    let record = sim::dry_run(
        &at_seven(),
        &"seven".parse().expect("valid"),
        vec![flag(LIGHT, false, 0)],
        &BTreeMap::new(),
        Some(brussels()),
        moment("2026-07-03T10:00:00Z"),
    )
    .expect("runs");
    assert!(record.finished_at.is_some());
}

#[test]
fn a_machine_that_slept_through_three_mornings_fires_once_when_it_wakes() {
    let mut engine = Engine::dry(Box::new(CountingIds::default()));
    engine.load_states([flag(LIGHT, false, 0)]);
    // Monday 6 July 2026, 06:00 in Brussels: seven o'clock is an hour away.
    let start = moment("2026-07-06T04:00:00Z");
    engine.set_place(Some(brussels()), start);
    engine.set_flows(armed(at_seven()), start);

    // Nothing looks at the clock again until Thursday at noon.
    let woke = moment("2026-07-09T10:00:00Z");
    engine.advance(woke);
    let runs = finished(&mut engine);
    assert_eq!(
        runs.len(),
        1,
        "one run, not one for every morning missed: {runs:?}"
    );
    assert_eq!(runs[0].started_at, woke);
    // And the next is the next real seven o'clock, not one already gone by.
    assert_eq!(engine.next_deadline(), Some(moment("2026-07-10T05:00:00Z")));
}

#[test]
fn a_backtest_over_days_still_finds_every_morning() {
    // A light that changed four days ago makes the window four days long.
    let to = moment("2026-07-10T10:00:00Z"); // Friday noon
    let first = EntityState {
        last_changed: moment("2026-07-06T10:00:00Z"),
        last_updated: moment("2026-07-06T10:00:00Z"),
        last_reported: moment("2026-07-06T10:00:00Z"),
        ..flag(LIGHT, false, 0)
    };
    let history = BTreeMap::from([(id(LIGHT), vec![first])]);
    let (runs, _) = sim::backtest(&at_seven(), &history, &[], Some(brussels()), to);
    let mornings: Vec<_> = runs.iter().map(|run| run.started_at).collect();
    assert_eq!(
        mornings,
        [
            moment("2026-07-07T05:00:00Z"),
            moment("2026-07-08T05:00:00Z"),
            moment("2026-07-09T05:00:00Z"),
            moment("2026-07-10T05:00:00Z"),
        ]
    );
}

/// A regular user's flow may not do what only an owner may do, however it is written: install an
/// update, or wait for an event (which is not about any one room). The owner's may, and the
/// checks are the same ones (`docs/specs/access.md` §4).
#[test]
fn a_regular_users_flow_may_not_install_an_update_or_wait_for_an_event() {
    let mut home = registry();
    let update = entity(
        "update.irori",
        Capabilities::Update(irori_types::UpdateCapabilities {
            device_class: None,
            install: true,
            check: false,
        }),
    );
    home.entities.insert(update.id.clone(), update);
    let installs = flow(serde_json::json!({
        "id": "updater", "name": "Updater",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "install": { "type": "call", "service": "update.install", "entity": "update.irori" }
        },
        "wires": [["motion", "install"]]
    }));
    assert!(
        validate::check_for(&installs, &home, true).is_empty(),
        "an owner's flow may"
    );
    let problems = validate::check_for(&installs, &home, false);
    assert!(
        problems.iter().any(|problem| problem.is_error()
            && problem
                .node
                .as_ref()
                .is_some_and(|node| node.as_str() == "install")
            && problem.message.contains("only an owner")),
        "{problems:#?}"
    );
    // The plain check is the owner's.
    assert_eq!(
        validate::check(&installs, &home),
        validate::check_for(&installs, &home, true)
    );

    let waits = flow(serde_json::json!({
        "id": "waits", "name": "Waits",
        "nodes": {
            "event": { "type": "trigger", "trigger": { "type": "event", "event": "mqtt.message" } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["event", "on"]]
    }));
    let problems = validate::check_for(&waits, &home, false);
    assert!(
        problems
            .iter()
            .any(|problem| problem.is_error() && problem.message.contains("wait for an event")),
        "{problems:#?}"
    );
    assert!(
        validate::check_for(&waits, &home, true)
            .iter()
            .all(|problem| !problem.is_error()),
        "an owner's may"
    );
    // The trigger does not fire, so the warning names what to use instead: buttons have event
    // entities, and camera detections are binary sensors.
    assert!(
        validate::check_for(&waits, &home, true)
            .iter()
            .any(|problem| problem.message.contains("will not fire")
                && problem.message.contains("event.* entity")
                && problem.message.contains("binary sensor with to: true")),
        "the warning names both state triggers"
    );
}

// --- Across a restart (issue #93, flows.md §6.1) ---------------------------------------------

/// Guests arrive: the light comes on, and goes off two hours later.
fn two_hours() -> Flow {
    flow(serde_json::json!({
        "id": "two_hours", "name": "Two hours",
        "nodes": {
            "guests": { "type": "trigger", "trigger": { "type": "state", "entity": GUESTS, "to": true } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT },
            "later": { "type": "delay", "for": "2h" },
            "off": { "type": "call", "service": "light.turn_off", "entity": LIGHT }
        },
        "wires": [["guests", "on"], ["on", "later"], ["later", "off"]]
    }))
}

const TWO_HOURS: i64 = 2 * 3600;

/// The runs a stopped engine kept, through JSON as they're kept on disk.
fn kept(engine: &mut Engine, now: Timestamp) -> Vec<irori_flows::SavedRun> {
    engine.shutdown(now);
    let text = serde_json::to_string(&engine.saved()).expect("serializes");
    serde_json::from_str(&text).expect("reads back")
}

/// A new engine on `flow`, with the home as `states`, taking back `saved` at `now`.
fn restarted(
    flow: Option<Flow>,
    states: Vec<EntityState>,
    saved: Vec<irori_flows::SavedRun>,
    now: Timestamp,
) -> Engine {
    let mut engine = Engine::new(Box::new(CountingIds::default()));
    engine.load_states(states);
    let arms = flow
        .map(|flow| {
            let problems = validate::check(&flow, &registry());
            vec![Arm { flow, problems }]
        })
        .unwrap_or_default();
    engine.set_flows(arms, now);
    engine.resume(saved, now);
    engine.start(now);
    engine
}

fn home(light_available: bool) -> Vec<EntityState> {
    let mut light = flag(LIGHT, true, 0);
    if !light_available {
        light.availability = Availability::Unavailable;
    }
    vec![
        flag(MOTION, false, 0),
        flag(OCCUPANCY, false, 0),
        lux(8.0, 0),
        light,
        flag(GUESTS, true, 0),
    ]
}

/// Guests arrived at 10 s; the light is on and the delay runs until 10 s + 2 h.
fn two_hours_going() -> (Engine, ContextId) {
    let mut engine = engine_with(two_hours());
    change(&mut engine, flag(GUESTS, true, 10));
    let (calls, done, _) = effects(&mut engine, at(10));
    assert_eq!(calls, [(id(LIGHT), "light.turn_on".to_owned())]);
    assert!(done.is_empty());
    let run = engine.in_progress()[0].run_id.clone();
    (engine, run)
}

#[test]
fn a_delay_carries_on_across_a_restart_and_nothing_runs_twice() {
    let (mut engine, run) = two_hours_going();
    let saved = kept(&mut engine, at(100));
    assert!(
        engine.take_effects().is_empty(),
        "a run that is only waiting isn't ended by a stop"
    );

    // Back after 50 minutes: still delaying, until the same moment.
    let mut engine = restarted(Some(two_hours()), home(true), saved, at(3000));
    let (calls, done, _) = effects(&mut engine, at(3000));
    assert!(calls.is_empty() && done.is_empty(), "{calls:?} {done:?}");
    let active = engine.active(None);
    assert_eq!(active[0].record.run_id, run);
    assert_eq!(active[0].at[0].doing, "delaying");
    assert_eq!(active[0].at[0].until, Some(at(10 + TWO_HOURS)));

    engine.advance(at(10 + TWO_HOURS));
    let (calls, done, _) = effects(&mut engine, at(10 + TWO_HOURS));
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
    let record = &done[0];
    assert_eq!(record.run_id, run);
    assert_eq!(record.outcome, Some(Outcome::Completed));
    let path: Vec<&str> = record.steps.iter().map(|s| s.node.as_str()).collect();
    assert_eq!(
        path,
        ["guests", "on", "later", "off"],
        "the light isn't turned on again"
    );
    assert!(
        record.steps[2]
            .note
            .as_deref()
            .is_some_and(|n| n.contains("resumed after a restart")),
        "{:?}",
        record.steps[2].note
    );
    assert_eq!(record.steps[3].at, at(10 + TWO_HOURS));
}

#[test]
fn a_delay_that_ended_while_stopped_goes_on_late_but_not_too_late() {
    // 58 minutes late: goes on now, and the trace says when it really did.
    let (mut engine, _) = two_hours_going();
    let saved = kept(&mut engine, at(100));
    let back = at(10 + TWO_HOURS + 58 * 60);
    let mut engine = restarted(Some(two_hours()), home(true), saved, back);
    let (calls, done, _) = effects(&mut engine, back);
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
    assert_eq!(done[0].outcome, Some(Outcome::Completed));
    assert_eq!(done[0].steps[3].at, back);

    // Just over an hour late: it ends there, and says why.
    let (mut engine, _) = two_hours_going();
    let saved = kept(&mut engine, at(100));
    let back = at(10 + TWO_HOURS + 3601);
    let mut engine = restarted(Some(two_hours()), home(true), saved, back);
    let (calls, done, _) = effects(&mut engine, back);
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Overdue
        })
    );
    let note = done[0].steps[2].note.clone().unwrap_or_default();
    assert!(
        note.contains("the delay ended") && note.contains("The limit for a late run is 1h."),
        "{note}"
    );
    assert!(engine.idle());
}

#[test]
fn what_fell_due_waits_for_the_home_to_come_back() {
    // The light's extension hasn't described it yet: the step that calls it waits.
    let (mut engine, _) = two_hours_going();
    let saved = kept(&mut engine, at(100));
    let back = at(10 + TWO_HOURS + 60);
    let mut engine = restarted(Some(two_hours()), home(false), saved, back);
    let (calls, _, _) = effects(&mut engine, back);
    assert!(
        calls.is_empty(),
        "nothing is sent to a light that isn't back"
    );
    let mut light = flag(LIGHT, true, 0);
    light.last_updated = at(10 + TWO_HOURS + 75);
    change(&mut engine, light);
    let (calls, done, _) = effects(&mut engine, at(10 + TWO_HOURS + 75));
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
    assert_eq!(done[0].steps[3].at, at(10 + TWO_HOURS + 75));

    // One that never comes back is waited for two minutes at most.
    let (mut engine, _) = two_hours_going();
    let saved = kept(&mut engine, at(100));
    let mut engine = restarted(Some(two_hours()), home(false), saved, back);
    let _ = effects(&mut engine, back);
    engine.advance(at(10 + TWO_HOURS + 60 + 119));
    assert!(effects(&mut engine, back).0.is_empty());
    engine.advance(at(10 + TWO_HOURS + 60 + 120));
    let (calls, _, _) = effects(&mut engine, back);
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
}

#[test]
fn a_run_isnt_resumed_on_a_flow_that_changed_was_turned_off_or_deleted() {
    let mut edited = two_hours();
    edited.name = Name::try_from("Two whole hours").expect("valid");
    let mut off = two_hours();
    off.enabled = false;
    for (flow, reason, words) in [
        (Some(edited), AbortReason::Changed, "edited"),
        (Some(off), AbortReason::Disabled, "disabled"),
        (None, AbortReason::Removed, "deleted"),
    ] {
        let (mut engine, _) = two_hours_going();
        let saved = kept(&mut engine, at(100));
        let mut engine = restarted(flow, home(true), saved, at(200));
        let (calls, done, _) = effects(&mut engine, at(200));
        assert!(calls.is_empty());
        assert_eq!(done[0].outcome, Some(Outcome::Aborted { reason }));
        let note = done[0].steps[2].note.clone().unwrap_or_default();
        assert!(
            note.contains(words) && note.contains("Not resumed"),
            "{note}"
        );
    }
}

#[test]
fn a_call_under_way_at_a_stop_is_never_made_again() {
    let mut engine = engine_with(two_hours());
    change(&mut engine, flag(GUESTS, true, 10));
    // Asked for, never answered: the stop came first.
    assert!(
        engine
            .take_effects()
            .iter()
            .any(|e| matches!(e, Effect::Call { .. }))
    );
    let saved = engine.saved();
    assert_eq!(saved.len(), 1);

    // Gone without warning: the next start records it, without making the call.
    let mut again = restarted(Some(two_hours()), home(true), saved, at(30));
    let (calls, done, _) = effects(&mut again, at(30));
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Interrupted
        })
    );
    let note = done[0].steps[1].note.clone().unwrap_or_default();
    assert!(note.contains("Steps are not repeated"), "{note}");

    // A stop with warning ends it as `shutdown`, and keeps nothing to resume.
    engine.shutdown(at(20));
    let (_, done, _) = effects(&mut engine, at(20));
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Shutdown
        })
    );
    assert!(engine.saved().is_empty());
}

#[test]
fn a_wait_carries_on_and_hears_the_home_after_a_restart() {
    let mut engine = engine_with(hallway());
    change(&mut engine, flag(OCCUPANCY, true, 1));
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    // Only reading the home again isn't a step: nothing new to keep.
    let before = engine.progress();
    let mut still = flag(OCCUPANCY, true, 1);
    still.last_updated = at(20);
    change(&mut engine, still);
    assert_eq!(engine.progress(), before);
    let saved = kept(&mut engine, at(30));

    let mut states = home(true);
    states[1] = flag(OCCUPANCY, true, 1);
    let mut engine = restarted(Some(hallway()), states, saved, at(60));
    assert!(effects(&mut engine, at(60)).0.is_empty());
    change(&mut engine, flag(OCCUPANCY, false, 70));
    // The wait's note changes as it reads the home, and still says it was resumed.
    let note = engine.active(None)[0].record.steps[3].note.clone();
    assert!(
        note.as_deref()
            .is_some_and(|n| n.ends_with("holding · resumed after a restart")),
        "{note:?}"
    );
    engine.advance(at(70 + 119));
    assert!(
        effects(&mut engine, at(189)).0.is_empty(),
        "it holds for 2m"
    );
    engine.advance(at(70 + 120));
    let (calls, done, _) = effects(&mut engine, at(190));
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
    assert_eq!(done[0].outcome, Some(Outcome::Completed));
}

#[test]
fn a_wait_that_timed_out_while_stopped_looks_at_the_home_once_more() {
    let mut engine = engine_with(hallway());
    change(&mut engine, flag(OCCUPANCY, true, 1));
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    let saved = kept(&mut engine, at(30));
    // Back 15 minutes later: the 10 minute timeout passed while Irori was stopped. The hall is
    // empty now, but a `for` counts again from now, so the timeout wins, late.
    let mut engine = restarted(Some(hallway()), home(true), saved, at(10 + 900));
    let (calls, done, _) = effects(&mut engine, at(910));
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
    let wait = &done[0].steps[3];
    assert_eq!(wait.port, Some(irori_flow_types::Port::Timeout));
    assert_eq!(wait.finished_at, Some(at(910)));
}

#[test]
fn runs_kept_before_they_could_be_resumed_are_recorded_as_interrupted() {
    let (mut engine, run) = two_hours_going();
    // What `running.json` held until now: the records alone.
    let old = serde_json::to_string(&engine.in_progress()).expect("serializes");
    engine.shutdown(at(100));
    let saved: Vec<irori_flows::SavedRun> = serde_json::from_str(&old).expect("still reads");
    assert!(!saved[0].resumable());
    let mut engine = restarted(Some(two_hours()), home(true), saved, at(200));
    let (calls, done, _) = effects(&mut engine, at(200));
    assert!(calls.is_empty());
    assert_eq!(done[0].run_id, run);
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Interrupted
        })
    );
    assert_eq!(done[0].finished_at, Some(at(200)));
}

#[test]
fn a_join_carries_on_across_a_restart_and_one_that_timed_out_long_ago_is_overdue() {
    // Motion goes straight to the join and, two hours later, along the slow path too. The join
    // gives up after a minute and goes on by `timeout`.
    let slow_join = || {
        flow(serde_json::json!({
            "id": "slow_join", "name": "Slow join",
            "nodes": {
                "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
                "slow": { "type": "delay", "for": "2h" },
                "both": { "type": "join", "mode": "all", "timeout": "1m" },
                "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
            },
            "wires": [["motion", "slow"], ["motion", "both"], ["slow", "both"], ["both", "on"], ["both:timeout", "on"]]
        }))
    };
    let going = || {
        let mut engine = engine_with(slow_join());
        change(&mut engine, flag(MOTION, true, 10));
        let (calls, _, _) = effects(&mut engine, at(10));
        assert!(calls.is_empty(), "{calls:?}");
        kept(&mut engine, at(20))
    };

    // Back before the join's minute is up: it times out when it always would have.
    let mut engine = restarted(Some(slow_join()), home(true), going(), at(40));
    assert!(effects(&mut engine, at(40)).0.is_empty());
    engine.advance(at(70));
    let (calls, _, _) = effects(&mut engine, at(70));
    assert_eq!(calls, [(id(LIGHT), "light.turn_on".to_owned())]);
    let record = &engine.in_progress()[0];
    let join = record
        .steps
        .iter()
        .find(|s| s.node.as_str() == "both" && s.port.is_some())
        .expect("the join's step");
    assert_eq!(join.port, Some(irori_flow_types::Port::Timeout));

    // Back more than an hour after the join timed out: overdue, and it says it was the join.
    let back = at(70 + 3601);
    let mut engine = restarted(Some(slow_join()), home(true), going(), back);
    let (calls, done, _) = effects(&mut engine, back);
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Overdue
        })
    );
    assert!(
        done[0].steps.iter().any(|s| s
            .note
            .as_deref()
            .is_some_and(|n| n.contains("the join timed out"))),
        "{:?}",
        done[0].steps
    );
}

#[test]
fn a_run_resumed_twice_still_runs_each_step_once() {
    let (mut engine, run) = two_hours_going();
    let saved = kept(&mut engine, at(100));
    let back = at(10 + TWO_HOURS + 60);
    // Restarted again while it waits for the light to come back.
    let mut engine = restarted(Some(two_hours()), home(false), saved, back);
    assert!(effects(&mut engine, back).0.is_empty());
    let saved = kept(&mut engine, at(10 + TWO_HOURS + 70));
    assert!(engine.take_effects().is_empty());

    let again = at(10 + TWO_HOURS + 90);
    let mut engine = restarted(Some(two_hours()), home(true), saved, again);
    let (calls, done, _) = effects(&mut engine, again);
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
    assert_eq!(done[0].run_id, run);
    assert_eq!(done[0].outcome, Some(Outcome::Completed));
    let path: Vec<&str> = done[0].steps.iter().map(|s| s.node.as_str()).collect();
    assert_eq!(path, ["guests", "on", "later", "off"]);
    let note = done[0].steps[2].note.clone().unwrap_or_default();
    assert_eq!(note.matches("resumed after a restart").count(), 1, "{note}");
}

/// The home without the light: a flow that calls it can't arm.
fn registry_without_light() -> MapRegistry {
    let mut registry = registry();
    registry.entities.remove(&id(LIGHT));
    registry
}

#[test]
fn a_run_waits_for_its_flow_to_arm_after_a_restart() {
    let unarmed = || {
        let flow = two_hours();
        let problems = validate::check(&flow, &registry_without_light());
        assert!(problems.iter().any(|p| p.is_error()));
        vec![Arm { flow, problems }]
    };
    let armed = || {
        let flow = two_hours();
        let problems = validate::check(&flow, &registry());
        vec![Arm { flow, problems }]
    };

    // It can't arm for a moment, then it can: the run goes on.
    let (mut engine, run) = two_hours_going();
    let saved = kept(&mut engine, at(100));
    let mut engine = Engine::new(Box::new(CountingIds::default()));
    engine.load_states(home(true));
    engine.set_flows(unarmed(), at(3000));
    engine.resume(saved, at(3000));
    engine.start(at(3000));
    // Read again while still unarmed: still waiting.
    engine.set_flows(unarmed(), at(3010));
    let (_, done, _) = effects(&mut engine, at(3010));
    assert!(done.is_empty(), "{done:?}");
    engine.set_flows(armed(), at(3020));
    assert!(effects(&mut engine, at(3020)).1.is_empty());
    assert_eq!(engine.in_progress()[0].run_id, run);
    engine.advance(at(10 + TWO_HOURS));
    let (calls, done, _) = effects(&mut engine, at(10 + TWO_HOURS));
    assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())]);
    assert_eq!(done[0].outcome, Some(Outcome::Completed));

    // It never arms: after the settle limit the run ends, saying why.
    let (mut engine, _) = two_hours_going();
    let saved = kept(&mut engine, at(100));
    let mut engine = Engine::new(Box::new(CountingIds::default()));
    engine.load_states(home(true));
    engine.set_flows(unarmed(), at(3000));
    engine.resume(saved, at(3000));
    engine.advance(at(3119));
    assert!(effects(&mut engine, at(3119)).1.is_empty());
    engine.advance(at(3120));
    let (calls, done, _) = effects(&mut engine, at(3120));
    assert!(calls.is_empty());
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Interrupted
        })
    );
    let note = done[0].steps[2].note.clone().unwrap_or_default();
    assert!(note.contains("could not run within 2m"), "{note}");
}

#[test]
fn a_resumed_step_that_falls_due_more_than_an_hour_late_is_overdue() {
    // A board with no battery clock starts with about the time it stopped, so nothing looks
    // late; then the network sets the clock six hours on.
    let (mut engine, _) = two_hours_going();
    let saved = kept(&mut engine, at(100));
    let mut engine = restarted(Some(two_hours()), home(true), saved, at(110));
    assert!(effects(&mut engine, at(110)).1.is_empty());
    let set = at(10 + TWO_HOURS + 6 * 3600);
    engine.advance(set);
    let (calls, done, _) = effects(&mut engine, set);
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Overdue
        })
    );
    let note = done[0].steps[2].note.clone().unwrap_or_default();
    assert!(note.contains("Overdue: the delay ended"), "{note}");
}

/// The door (the motion sensor here) open for 5 minutes: the light comes on, and goes off
/// when it closes.
fn door(mode: serde_json::Value) -> Flow {
    flow(serde_json::json!({
        "id": "door", "name": "Door", "mode": mode,
        "nodes": {
            "open": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true, "for": "5m" } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT },
            "shut": { "type": "wait", "until": { "type": "state", "entity": MOTION, "is": false }, "timeout": "1h" },
            "off": { "type": "call", "service": "light.turn_off", "entity": LIGHT }
        },
        "wires": [["open", "on"], ["on", "shut"], ["shut:matched", "off"], ["shut:timeout", "off"]]
    }))
}

#[test]
fn a_firing_only_the_restart_caused_doesnt_start_a_second_run_in_any_mode() {
    for mode in [
        serde_json::json!("single"),
        serde_json::json!("restart"),
        serde_json::json!({ "type": "parallel", "max": 4 }),
        serde_json::json!({ "type": "queued", "max": 4 }),
    ] {
        let mut engine = engine_with(door(mode.clone()));
        change(&mut engine, flag(MOTION, true, 1));
        engine.advance(at(301));
        let (calls, _, _) = effects(&mut engine, at(301));
        assert_eq!(calls, [(id(LIGHT), "light.turn_on".to_owned())], "{mode}");
        let run = engine.in_progress()[0].run_id.clone();
        let saved = kept(&mut engine, at(400));

        // Irori restarts; the door sensor comes back still open, so its hold counts again.
        let mut states = home(true);
        states[0] = flag(MOTION, true, 1);
        states[0].availability = Availability::Unavailable;
        let mut engine = restarted(Some(door(mode.clone())), states, saved, at(410));
        let _ = effects(&mut engine, at(410));
        let mut back = flag(MOTION, true, 1);
        back.last_updated = at(420);
        change(&mut engine, back);
        engine.advance(at(420 + 300));
        let (calls, done, misses) = effects(&mut engine, at(720));
        assert!(calls.is_empty(), "{mode}: no second \"on\": {calls:?}");
        assert!(
            done.is_empty(),
            "{mode}: the resumed run isn't superseded: {done:?}"
        );
        assert!(
            misses.iter().any(|m| m.kind == NearMissKind::Dropped
                && m.message
                    .contains("only because it came back after a restart")),
            "{mode}: {misses:?}"
        );

        // The door closes: the light goes off once, from the resumed run.
        change(&mut engine, flag(MOTION, false, 800));
        let (calls, done, _) = effects(&mut engine, at(800));
        assert_eq!(calls, [(id(LIGHT), "light.turn_off".to_owned())], "{mode}");
        assert_eq!(done.len(), 1, "{mode}");
        assert_eq!(done[0].run_id, run);
        assert_eq!(done[0].outcome, Some(Outcome::Completed));
        assert!(engine.idle(), "{mode}: nothing queued behind it");
    }
}

#[test]
fn a_startup_trigger_doesnt_supersede_a_resumed_run() {
    let at_start = flow(serde_json::json!({
        "id": "at_start", "name": "At start", "mode": "restart",
        "nodes": {
            "start": { "type": "trigger", "trigger": { "type": "startup" } },
            "later": { "type": "delay", "for": "2h" },
            "off": { "type": "call", "service": "light.turn_off", "entity": LIGHT }
        },
        "wires": [["start", "later"], ["later", "off"]]
    }));
    let mut engine = engine_with(at_start.clone());
    engine.start(at(0));
    let _ = effects(&mut engine, at(0));
    let run = engine.in_progress()[0].run_id.clone();
    let saved = kept(&mut engine, at(100));

    let mut engine = restarted(Some(at_start), home(true), saved, at(200));
    let (calls, done, misses) = effects(&mut engine, at(200));
    assert!(calls.is_empty() && done.is_empty(), "{calls:?} {done:?}");
    assert_eq!(engine.in_progress().len(), 1);
    assert_eq!(engine.in_progress()[0].run_id, run);
    assert!(
        misses.iter().any(|m| m
            .message
            .contains("A resumed run of this flow is in progress")),
        "{misses:?}"
    );
}
