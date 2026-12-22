//! Flows that run flows, repeats, and steps that go round in a circle (`docs/specs/flows.md`
//! F1 and §2.2.2, issue #151): checks, runs, traces, dry runs and restarts.

use std::collections::BTreeMap;

use irori_flow_types::Flow;
use irori_flow_types::api::{Problem, Severity};
use irori_flow_types::trace::{AbortReason, Outcome, RunRecord, TestKind};
use irori_flows::{Arm, CountingIds, Effect, Engine, sim, validate};
use irori_rules::MapRegistry;
use irori_types::{
    Availability, BinarySensorCapabilities, BinarySensorState, Capabilities, Context, ContextId,
    Entity, EntityId, EntityState, LightCapabilities, LightState, Name, Origin, RuleId, State,
    SwitchCapabilities, SwitchState, Timestamp, UniqueId,
};
use serde_json::json;

const MOTION: &str = "binary_sensor.demo_movement_motion";
const LIGHT: &str = "light.demo_hall_light";
const GUESTS: &str = "switch.guests_over";

fn id(s: &str) -> EntityId {
    s.parse().expect("an entity id")
}

fn rule(s: &str) -> RuleId {
    s.parse().expect("a flow id")
}

fn at(seconds: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_second(1_790_000_000 + seconds).expect("a time"))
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
    EntityState {
        entity_id: id(entity),
        availability: Availability::Available,
        state: Some(value),
        attributes: BTreeMap::default(),
        last_changed: at(seconds),
        last_updated: at(seconds),
        last_reported: at(seconds),
        context: Context {
            id: ContextId::try_from("01K5B2Q9A1B2C3D4E5F6G7H8J9").expect("valid"),
            parent_id: None,
            origin: Origin::System,
        },
    }
}

fn home() -> Vec<EntityState> {
    vec![
        flag(MOTION, false, 0),
        flag(LIGHT, false, 0),
        flag(GUESTS, false, 0),
    ]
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
    MapRegistry {
        entities: [
            entity(
                MOTION,
                Capabilities::BinarySensor(BinarySensorCapabilities { device_class: None }),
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

fn flow(json: serde_json::Value) -> Flow {
    serde_json::from_value(json).expect("a flow")
}

/// Callable: turns the hall light on at `level`, waits `for`, and turns it off.
fn glow(wait: &str) -> Flow {
    flow(json!({
        "id": "glow", "name": "Glow",
        "callable": { "inputs": { "level": "number", "note": { "type": "text", "default": "-" } } },
        "nodes": {
            "called": { "type": "trigger", "trigger": { "type": "called" } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT,
                    "data": { "brightness_pct": { "expr": "var('level') + var('round')" } } },
            "pause": { "type": "delay", "for": wait },
            "off": { "type": "call", "service": "light.turn_off", "entity": LIGHT }
        },
        "wires": [["called", "on"], ["on", "pause"], ["pause", "off"]]
    }))
}

/// Motion runs `glow` at 40, then turns the guests switch on; if `glow` fails, off.
fn motion_glow() -> Flow {
    flow(json!({
        "id": "motion_glow", "name": "Motion glow",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "glow": { "type": "run", "flow": "glow", "inputs": { "level": 40 } },
            "done": { "type": "call", "service": "switch.turn_on", "entity": GUESTS },
            "oops": { "type": "call", "service": "switch.turn_off", "entity": GUESTS }
        },
        "wires": [["motion", "glow"], ["glow", "done"], ["glow:error", "oops"]]
    }))
}

fn flows(list: &[Flow]) -> BTreeMap<RuleId, Flow> {
    list.iter().map(|f| (f.id.clone(), f.clone())).collect()
}

fn check(target: &Flow, others: &[Flow]) -> Vec<Problem> {
    validate::check_with(target, &registry(), true, &flows(others))
}

fn errors(problems: &[Problem]) -> Vec<String> {
    problems
        .iter()
        .filter(|p| p.severity == Severity::Error)
        .map(|p| p.message.clone())
        .collect()
}

/// An engine running `list`, each checked against the others.
fn engine_on(list: &[Flow]) -> Engine {
    let mut engine = Engine::new(Box::new(CountingIds::default()));
    engine.load_states(home());
    let all = flows(list);
    let arms = list
        .iter()
        .map(|f| Arm {
            flow: f.clone(),
            problems: validate::check_with(f, &registry(), true, &all),
        })
        .collect();
    engine.set_flows(arms, at(0));
    engine
}

fn change(engine: &mut Engine, new: EntityState) {
    let now = new.last_updated;
    engine.advance(now);
    let old = engine.state(&new.entity_id).cloned();
    engine.state_changed(old, new, now);
}

/// Answers every call with `answer(service)`, and returns the calls made and the runs ended.
fn effects_with(
    engine: &mut Engine,
    now: Timestamp,
    answer: impl Fn(&str) -> Result<(), String>,
) -> (Vec<(String, Option<serde_json::Value>)>, Vec<RunRecord>) {
    let mut calls = Vec::new();
    let mut done = Vec::new();
    loop {
        let effects = engine.take_effects();
        if effects.is_empty() {
            break;
        }
        for effect in effects {
            match effect {
                Effect::Call {
                    call_id,
                    service,
                    data,
                    ..
                } => {
                    let service = service.to_string();
                    calls.push((
                        service.clone(),
                        data.map(|d| serde_json::to_value(d).expect("json")),
                    ));
                    engine.call_finished(call_id, answer(&service), now);
                }
                Effect::Finished(record) => done.push(*record),
                Effect::NearMiss(_) => {}
            }
        }
    }
    (calls, done)
}

fn effects(
    engine: &mut Engine,
    now: Timestamp,
) -> (Vec<(String, Option<serde_json::Value>)>, Vec<RunRecord>) {
    effects_with(engine, now, |_| Ok(()))
}

fn services(calls: &[(String, Option<serde_json::Value>)]) -> Vec<&str> {
    calls.iter().map(|(s, _)| s.as_str()).collect()
}

#[test]
fn a_callable_flow_and_its_caller_have_no_problems() {
    assert!(
        check(&glow("1m"), &[]).is_empty(),
        "{:?}",
        check(&glow("1m"), &[])
    );
    let problems = check(&motion_glow(), &[glow("1m")]);
    assert!(problems.is_empty(), "{problems:?}");
}

#[test]
fn a_run_step_is_checked_against_the_flow_it_runs() {
    let caller = |inputs: serde_json::Value, target: &str| {
        flow(json!({
            "id": "caller", "name": "Caller",
            "nodes": {
                "go": { "type": "trigger", "trigger": { "type": "startup" } },
                "level": { "type": "set", "name": "level", "expr": "'bright'" },
                "run": { "type": "run", "flow": target, "inputs": inputs }
            },
            "wires": [["go", "level"], ["level", "run"]]
        }))
    };
    let plain = flow(json!({
        "id": "plain", "name": "Plain",
        "nodes": { "go": { "type": "trigger", "trigger": { "type": "startup" } } }
    }));
    let cases: [(serde_json::Value, &str, &str); 7] = [
        (
            json!({ "level": 1 }),
            "nowhere",
            "there is no flow `nowhere` to run",
        ),
        (
            json!({}),
            "plain",
            "`plain` can't be run from another flow: it isn't callable",
        ),
        (
            json!({}),
            "glow",
            "`glow` needs level (a number), and it has no default",
        ),
        (
            json!({ "level": 1, "colour": 2 }),
            "glow",
            "`glow` has no input called colour",
        ),
        (
            json!({ "level": "high" }),
            "glow",
            "level has to be a number, not \"high\"",
        ),
        (
            json!({ "level": { "expr": "var('level')" } }),
            "glow",
            "level has to be a number, but this gives text",
        ),
        (
            json!({ "level": { "expr": "num('sensor.nowhere')" } }),
            "glow",
            "no such entity",
        ),
    ];
    for (inputs, target, wanted) in cases {
        let problems = check(
            &caller(inputs.clone(), target),
            &[glow("1m"), plain.clone()],
        );
        let errors = errors(&problems);
        assert!(
            errors.iter().any(|e| e.contains(wanted)),
            "{inputs} → {target}: wanted {wanted:?}, got {errors:?}"
        );
        assert!(
            problems
                .iter()
                .all(|p| p.node.as_ref().is_some_and(|n| n.as_str() == "run")
                    || p.severity == Severity::Warning),
            "{problems:?}"
        );
    }
    // The note has a default, so leaving it out is fine.
    assert!(
        errors(&check(
            &caller(json!({ "level": 3 }), "glow"),
            &[glow("1m")]
        ))
        .is_empty()
    );
}

#[test]
fn flows_that_run_each_other_in_a_ring_are_refused_naming_the_ring() {
    let calling = |me: &str, next: &str| {
        flow(json!({
            "id": me, "name": me,
            "callable": {},
            "nodes": {
                "called": { "type": "trigger", "trigger": { "type": "called" } },
                "next": { "type": "run", "flow": next }
            },
            "wires": [["called", "next"]]
        }))
    };
    let (a, b, c) = (calling("a", "b"), calling("b", "c"), calling("c", "a"));
    let errors = errors(&check(&a, &[b.clone(), c.clone()]));
    assert!(
        errors.contains(&"these flows run each other in a ring: a → b → c → a".to_owned()),
        "{errors:?}"
    );
    // A flow that runs itself is the smallest ring.
    let itself = calling("a", "a");
    assert!(
        errors_of(&itself, &[]).contains(&"these flows run each other in a ring: a → a".into())
    );
    // A draft that no longer runs `b` breaks the ring, whatever the saved `a` did.
    let mut fixed = a.clone();
    fixed.nodes.remove(&"next".parse().expect("valid"));
    fixed.wires.clear();
    assert!(errors_of(&fixed, &[a, b, c]).is_empty());
}

fn errors_of(target: &Flow, others: &[Flow]) -> Vec<String> {
    errors(&check(target, others))
}

#[test]
fn flows_run_at_most_five_deep() {
    // f0 runs f1, … up to f{n}, which runs nothing.
    let chain = |n: usize| -> Vec<Flow> {
        (0..=n)
            .map(|i| {
                let mut nodes = json!({
                    "go": { "type": "trigger", "trigger": { "type": if i == 0 { "startup" } else { "called" } } }
                });
                let mut wires = json!([]);
                if i < n {
                    nodes["next"] = json!({ "type": "run", "flow": format!("f{}", i + 1) });
                    wires = json!([["go", "next"]]);
                }
                let mut f = json!({ "id": format!("f{i}"), "name": format!("F{i}"), "nodes": nodes, "wires": wires });
                if i > 0 {
                    f["callable"] = json!({});
                }
                flow(f)
            })
            .collect()
    };
    let five = chain(5);
    assert!(errors_of(&five[0], &five[1..]).is_empty());
    let six = chain(6);
    let errors = errors_of(&six[0], &six[1..]);
    assert!(
        errors.contains(
            &"this runs flows 6 deep; at most 5 flows can run one inside another".to_owned()
        ),
        "{errors:?}"
    );
}

#[test]
fn a_called_trigger_belongs_to_a_callable_flow_and_its_inputs_to_its_paths() {
    // A `called` trigger on a flow that isn't callable, and a callable flow without one.
    let mut not_callable = glow("1m");
    not_callable.callable = None;
    assert!(
        errors_of(&not_callable, &[])
            .iter()
            .any(|e| e.starts_with("only a callable flow can be run by another flow"))
    );
    let lonely = flow(json!({
        "id": "lonely", "name": "Lonely", "callable": {},
        "nodes": { "go": { "type": "trigger", "trigger": { "type": "startup" } } }
    }));
    assert!(
        errors_of(&lonely, &[])
            .iter()
            .any(|e| e.starts_with("a callable flow needs a `called` trigger"))
    );
    // An input is set only on the paths from the `called` trigger.
    let both = flow(json!({
        "id": "both", "name": "Both",
        "callable": { "inputs": { "level": "number" } },
        "nodes": {
            "called": { "type": "trigger", "trigger": { "type": "called" } },
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT,
                    "data": { "brightness_pct": { "expr": "var('level')" } } }
        },
        "wires": [["called", "on"], ["motion", "on"]]
    }));
    assert!(
        errors_of(&both, &[])
            .iter()
            .any(|e| e.starts_with("var('level') is not set on every path")),
        "{:?}",
        errors_of(&both, &[])
    );
    // `round` is the round's; nothing else may take its name.
    let mut renamed = glow("1m");
    renamed.nodes.insert(
        "r".parse().expect("valid"),
        serde_json::from_value(json!({ "type": "set", "name": "round", "expr": "2" }))
            .expect("a node"),
    );
    renamed
        .wires
        .push(serde_json::from_value(json!(["called", "r"])).expect("a wire"));
    assert!(
        errors_of(&renamed, &[])
            .iter()
            .any(|e| e.starts_with("`round` is the number of the round")),
    );
    let as_input = serde_json::from_value::<Flow>(json!({
        "id": "x", "name": "X", "callable": { "inputs": { "round": "number" } },
        "nodes": { "called": { "type": "trigger", "trigger": { "type": "called" } } }
    }));
    assert!(as_input.is_err());
    let wrong_default = serde_json::from_value::<Flow>(json!({
        "id": "x", "name": "X", "callable": { "inputs": { "n": { "type": "number", "default": "two" } } },
        "nodes": { "called": { "type": "trigger", "trigger": { "type": "called" } } }
    }));
    assert!(wrong_default.is_err());
    // A rule document can't be called.
    let rule = serde_json::from_value::<irori_rules::Rule>(json!({
        "id": "r", "name": "R", "triggers": [{ "type": "called" }],
        "actions": [{ "type": "call", "service": "switch.turn_on", "entity": GUESTS }]
    }));
    assert!(rule.is_err());
}

/// A flow lookup that says `glow` is broken or off.
struct Broken(BTreeMap<RuleId, Flow>);

impl validate::Flows for Broken {
    fn flow(&self, id: &RuleId) -> Option<&Flow> {
        self.0.get(id)
    }
    fn broken(&self, _: &RuleId) -> Option<String> {
        Some("on: no such entity".into())
    }
}

#[test]
fn a_called_flow_that_cant_run_fails_its_caller_closed_and_one_turned_off_is_a_warning() {
    let problems = validate::check_with(
        &motion_glow(),
        &registry(),
        true,
        &Broken(flows(&[glow("1m")])),
    );
    assert!(
        errors(&problems).contains(&"`glow` can't run: on: no such entity".to_owned()),
        "{problems:?}"
    );
    let mut off = glow("1m");
    off.enabled = false;
    let problems = check(&motion_glow(), &[off]);
    assert!(errors(&problems).is_empty());
    assert!(problems.iter().any(|p| p.severity == Severity::Warning
        && p.message == "`glow` is turned off, so this step fails until it is turned on"));
}

#[test]
fn a_run_step_runs_the_flow_and_keeps_its_run_inside_the_step() {
    let mut engine = engine_on(&[glow("1m"), motion_glow()]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done) = effects(&mut engine, at(10));
    assert_eq!(services(&calls), ["light.turn_on"]);
    // The input, plus the round: 40 + 1.
    assert_eq!(calls[0].1, Some(json!({ "brightness_pct": 41 })));
    assert!(
        done.is_empty(),
        "the called run isn't a run of its own: {done:?}"
    );
    assert_eq!(engine.running(&rule("glow")), 0);
    assert_eq!(engine.running(&rule("motion_glow")), 1);
    // While it goes, the caller's step holds it as far as it got.
    let active = engine.active(None);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].at[0].doing, "running");
    let step = &active[0].record.steps[1];
    assert_eq!(step.node.as_str(), "glow");
    assert_eq!(step.called.len(), 1);
    assert_eq!(step.called[0].flow_id.as_str(), "glow");
    assert_eq!(step.called[0].inputs["level"], json!(40));
    assert_eq!(step.called[0].inputs["note"], json!("-"));

    engine.advance(at(70));
    let (calls, done) = effects(&mut engine, at(70));
    assert_eq!(services(&calls), ["light.turn_off", "switch.turn_on"]);
    assert_eq!(done.len(), 1);
    let record = &done[0];
    assert_eq!(record.flow_id.as_str(), "motion_glow");
    assert_eq!(record.outcome, Some(Outcome::Completed));
    let path: Vec<&str> = record.steps.iter().map(|s| s.node.as_str()).collect();
    assert_eq!(path, ["motion", "glow", "done"]);
    let called = &record.steps[1].called;
    assert_eq!(called.len(), 1);
    assert_eq!(called[0].outcome, Some(Outcome::Completed));
    let inner: Vec<&str> = called[0].steps.iter().map(|s| s.node.as_str()).collect();
    assert_eq!(inner, ["called", "on", "pause", "off"]);
    assert_eq!(record.steps[1].note.as_deref(), Some("glow completed"));
    assert_eq!(record.steps[1].port, Some(irori_flow_types::Port::Out));
}

#[test]
fn a_called_flow_that_fails_sends_its_caller_by_error() {
    let mut engine = engine_on(&[glow("1m"), motion_glow()]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done) = effects_with(&mut engine, at(10), |s| {
        if s == "light.turn_on" {
            Err("no answer".into())
        } else {
            Ok(())
        }
    });
    assert_eq!(services(&calls), ["light.turn_on", "switch.turn_off"]);
    let record = &done[0];
    assert_eq!(
        record.outcome,
        Some(Outcome::Completed),
        "the error port is wired"
    );
    let note = record.steps[1].note.clone().unwrap_or_default();
    assert_eq!(note, "`glow` ended in an error at on: no answer");
    assert!(matches!(
        record.steps[1].called[0].outcome,
        Some(Outcome::Error { .. })
    ));

    // Unwired, the caller ends with the error.
    let mut bare = motion_glow();
    bare.nodes.remove(&"oops".parse().expect("valid"));
    bare.wires.retain(|w| w.to.as_str() != "oops");
    let mut engine = engine_on(&[glow("1m"), bare]);
    change(&mut engine, flag(MOTION, true, 10));
    let (_, done) = effects_with(&mut engine, at(10), |s| {
        if s == "light.turn_on" {
            Err("no answer".into())
        } else {
            Ok(())
        }
    });
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Error {
            node: "glow".parse().expect("valid"),
            message: "`glow` ended in an error at on: no answer".into()
        })
    );
}

#[test]
fn a_called_flows_own_mode_doesnt_turn_callers_away() {
    // Two callers at once, of a `single` flow: each gets its own run.
    let mut second = motion_glow();
    second.id = rule("guests_glow");
    second.nodes.insert(
        "motion".parse().expect("valid"),
        serde_json::from_value(json!({ "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } })).expect("node"),
    );
    let mut engine = engine_on(&[glow("1m"), motion_glow(), second]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, _) = effects(&mut engine, at(10));
    assert_eq!(services(&calls), ["light.turn_on", "light.turn_on"]);
    assert_eq!(engine.active(None).len(), 2);
}

#[test]
fn a_called_flow_turned_off_or_edited_while_it_runs_sends_its_caller_by_error() {
    let mut engine = engine_on(&[glow("1m"), motion_glow()]);
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    let mut off = glow("1m");
    off.enabled = false;
    let all = flows(&[off.clone(), motion_glow()]);
    engine.set_flows(
        [off, motion_glow()]
            .into_iter()
            .map(|f| Arm {
                problems: validate::check_with(&f, &registry(), true, &all),
                flow: f,
            })
            .collect(),
        at(20),
    );
    let (calls, done) = effects(&mut engine, at(20));
    assert_eq!(services(&calls), ["switch.turn_off"]);
    assert_eq!(
        done[0].steps[1].note.as_deref(),
        Some("`glow` was turned off while it ran")
    );
    assert_eq!(
        done[0].steps[1].called[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Disabled
        })
    );
    // Run again while off: it can't, and says so.
    change(&mut engine, flag(MOTION, false, 30));
    change(&mut engine, flag(MOTION, true, 40));
    let (calls, done) = effects(&mut engine, at(40));
    assert_eq!(services(&calls), ["switch.turn_off"]);
    assert_eq!(
        done[0].steps[1].note.as_deref(),
        Some("`glow` is turned off")
    );
    assert!(done[0].steps[1].called.is_empty());
}

#[test]
fn cancelling_a_caller_ends_the_run_it_called_inside_its_step() {
    let mut engine = engine_on(&[glow("1m"), motion_glow()]);
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    let active = engine.active(None);
    let child = active[0].record.steps[1].called[0].run_id.clone();
    assert!(
        !engine.cancel(&child, at(20)),
        "only the caller can be cancelled"
    );
    assert!(engine.cancel(&active[0].record.run_id, at(20)));
    let (calls, done) = effects(&mut engine, at(20));
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(done.len(), 1);
    let called = &done[0].steps[1].called[0];
    assert_eq!(
        called.outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Cancelled
        })
    );
    assert!(engine.idle());
}

#[test]
fn a_dry_run_runs_the_called_flow_dry_too() {
    let record = sim::dry_run_with(
        &motion_glow(),
        &"motion".parse().expect("valid"),
        home(),
        &BTreeMap::new(),
        None,
        at(0),
        sim::With {
            callees: &[glow("10m")],
            inputs: BTreeMap::new(),
        },
    )
    .expect("a run");
    assert_eq!(record.outcome, Some(Outcome::Completed));
    let called = &record.steps[1].called[0];
    assert_eq!(called.test, Some(TestKind::Dry));
    assert!(
        called
            .steps
            .iter()
            .all(|s| s.call.as_ref().is_none_or(|c| c.simulated))
    );
    assert!(
        record
            .assumptions
            .iter()
            .any(|a| a.starts_with("on in glow: light.turn_on light.demo_hall_light was recorded")),
        "{:?}",
        record.assumptions
    );
    // A callable flow fired by hand at its `called` trigger takes its inputs.
    let fired = |inputs: serde_json::Value| {
        sim::dry_run_with(
            &glow("1m"),
            &"called".parse().expect("valid"),
            home(),
            &BTreeMap::new(),
            None,
            at(0),
            sim::With {
                callees: &[],
                inputs: serde_json::from_value(inputs).expect("inputs"),
            },
        )
    };
    let record = fired(json!({ "level": 10 })).expect("a run");
    assert_eq!(
        record.steps[1].call.as_ref().and_then(|c| c.data.clone()),
        Some(json!({ "brightness_pct": 11 }))
    );
    assert_eq!(
        fired(json!({})).expect_err("no level"),
        "the input level has no value"
    );
    assert_eq!(
        fired(json!({ "level": "loud" })).expect_err("not a number"),
        "the input level has to be a number, not \"loud\""
    );
}

/// The runs in progress as a restart keeps them.
fn kept(engine: &mut Engine, now: Timestamp) -> Vec<irori_flows::SavedRun> {
    engine.shutdown(now);
    let text = serde_json::to_string(&engine.saved()).expect("serializes");
    serde_json::from_str(&text).expect("reads back")
}

fn restarted(list: &[Flow], saved: Vec<irori_flows::SavedRun>, now: Timestamp) -> Engine {
    let mut engine = engine_on(list);
    engine.resume(saved, now);
    engine.start(now);
    engine
}

#[test]
fn a_caller_waiting_on_a_called_run_carries_on_across_a_restart() {
    let mut engine = engine_on(&[glow("10m"), motion_glow()]);
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    let run = engine.active(None)[0].record.run_id.clone();
    let saved = kept(&mut engine, at(100));
    assert_eq!(saved.len(), 2, "the caller and the run it called");
    assert!(engine.take_effects().is_empty());
    assert!(saved.iter().any(|s| s.parent() == Some(&run)));
    assert!(saved.iter().any(irori_flows::SavedRun::waiting));

    let mut engine = restarted(&[glow("10m"), motion_glow()], saved, at(300));
    let (calls, done) = effects(&mut engine, at(300));
    assert!(calls.is_empty() && done.is_empty(), "{calls:?} {done:?}");
    engine.advance(at(610));
    let (calls, done) = effects(&mut engine, at(610));
    assert_eq!(services(&calls), ["light.turn_off", "switch.turn_on"]);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].run_id, run);
    assert_eq!(done[0].outcome, Some(Outcome::Completed));
    let inner = &done[0].steps[1].called[0];
    assert!(
        inner.steps[2]
            .note
            .as_deref()
            .is_some_and(|n| n.contains("resumed after a restart")),
        "{:?}",
        inner.steps[2].note
    );
}

#[test]
fn a_called_run_caught_in_a_call_ends_its_caller_too_and_nothing_runs_twice() {
    let mut engine = engine_on(&[glow("10m"), motion_glow()]);
    change(&mut engine, flag(MOTION, true, 10));
    // The light's answer never comes: the called run is in the middle of a call.
    let _ = engine.take_effects();
    let saved = serde_json::from_str::<Vec<irori_flows::SavedRun>>(
        &serde_json::to_string(&engine.saved()).expect("json"),
    )
    .expect("reads");
    let mut engine = restarted(&[glow("10m"), motion_glow()], saved, at(300));
    let (calls, done) = effects(&mut engine, at(300));
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(
        done.len(),
        1,
        "one record: the caller's, with the called run inside"
    );
    assert_eq!(done[0].flow_id.as_str(), "motion_glow");
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Interrupted
        })
    );
    let called = &done[0].steps[1].called[0];
    assert!(
        called.steps[1]
            .note
            .as_deref()
            .is_some_and(|n| n.contains("Steps are not repeated")),
        "{:?}",
        called.steps[1].note
    );

    // And a stop with warning ends the whole tree, without sending its caller on.
    let mut engine = engine_on(&[glow("10m"), motion_glow()]);
    change(&mut engine, flag(MOTION, true, 10));
    let _ = engine.take_effects();
    engine.shutdown(at(20));
    let (calls, done) = effects(&mut engine, at(20));
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(done.len(), 1);
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Shutdown
        })
    );
    assert!(engine.idle());
}

#[test]
fn a_called_flow_edited_while_irori_was_stopped_ends_its_caller() {
    let mut engine = engine_on(&[glow("10m"), motion_glow()]);
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    let saved = kept(&mut engine, at(100));
    let mut engine = restarted(&[glow("20m"), motion_glow()], saved, at(300));
    let (calls, done) = effects(&mut engine, at(300));
    assert!(calls.is_empty());
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Changed
        })
    );
    assert_eq!(done[0].steps[1].called.len(), 1);
    assert!(engine.idle());
}

// --- Repeat ---------------------------------------------------------------------------------

/// Callable: turns the hall light on at `level`, and that's all.
fn blink() -> Flow {
    flow(json!({
        "id": "blink", "name": "Blink",
        "callable": { "inputs": { "level": "number" } },
        "nodes": {
            "called": { "type": "trigger", "trigger": { "type": "called" } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT,
                    "data": { "brightness_pct": { "expr": "var('level')" } } }
        },
        "wires": [["called", "on"]]
    }))
}

/// Motion runs `target` with `repeat`, giving `level` 10 × the round; `error` turns the
/// guests switch off.
fn repeating(target: &str, repeat: serde_json::Value) -> Flow {
    flow(json!({
        "id": "repeating", "name": "Repeating",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "again": { "type": "run", "flow": target,
                       "inputs": { "level": { "expr": "var('round') * 10" } }, "repeat": repeat },
            "done": { "type": "call", "service": "switch.turn_on", "entity": GUESTS },
            "oops": { "type": "call", "service": "switch.turn_off", "entity": GUESTS }
        },
        "wires": [["motion", "again"], ["again", "done"], ["again:error", "oops"]]
    }))
}

fn levels(calls: &[(String, Option<serde_json::Value>)]) -> Vec<serde_json::Value> {
    calls
        .iter()
        .filter(|(s, _)| s == "light.turn_on")
        .map(|(_, data)| data.clone().unwrap_or_default()["brightness_pct"].clone())
        .collect()
}

#[test]
fn a_repeat_is_checked() {
    let parse = |repeat: serde_json::Value| {
        serde_json::from_value::<Flow>(
            serde_json::to_value(repeating("blink", repeat)).expect("json"),
        )
    };
    let refused = |repeat: serde_json::Value| {
        let mut value =
            serde_json::to_value(repeating("blink", json!({ "times": 2 }))).expect("json");
        value["nodes"]["again"]["repeat"] = repeat;
        serde_json::from_value::<Flow>(value)
            .expect_err("refused")
            .to_string()
    };
    assert!(parse(json!({ "times": 3 })).is_ok());
    assert!(refused(json!({ "times": 0 })).contains("a repeat runs 1 to 100 rounds, not 0"));
    assert!(refused(json!({ "times": 101 })).contains("not 101"));
    assert!(
        refused(json!({ "until": { "type": "expr", "expr": "true" } }))
            .contains("a repeat with `until` needs `at_most`")
    );
    assert!(
        refused(json!({ "times": 2, "until": { "type": "expr", "expr": "true" }, "at_most": 3 }))
            .contains("a repeat is {\"times\": n} or {\"until\": …, \"at_most\": n}")
    );

    // `round` is the step's round, in its inputs and `until`; without a repeat there is none.
    let fine = repeating(
        "blink",
        json!({ "until": { "type": "expr", "expr": "var('round') >= 2" }, "at_most": 5 }),
    );
    assert!(
        errors(&check(&fine, &[blink()])).is_empty(),
        "{:?}",
        check(&fine, &[blink()])
    );
    let mut once = serde_json::to_value(repeating("blink", json!({ "times": 2 }))).expect("json");
    once["nodes"]["again"]
        .as_object_mut()
        .expect("a node")
        .remove("repeat");
    let once: Flow = serde_json::from_value(once).expect("a flow");
    assert_eq!(
        errors_of(&once, &[blink()]),
        ["var('round') is never set in this flow"]
    );
    // An `until` is checked against the home like a condition.
    let unknown = repeating(
        "blink",
        json!({ "until": { "type": "state", "entity": "switch.not_here", "is": true }, "at_most": 5 }),
    );
    assert!(
        errors_of(&unknown, &[blink()])
            .iter()
            .any(|e| e.contains("switch.not_here")),
        "{:?}",
        errors_of(&unknown, &[blink()])
    );
    // A flow that repeats can't `set` a variable called round.
    let mut named = serde_json::to_value(repeating("blink", json!({ "times": 2 }))).expect("json");
    named["nodes"]["round"] = json!({ "type": "set", "name": "round", "expr": "1" });
    named["wires"] = json!([
        ["motion", "round"],
        ["round", "again"],
        ["again", "done"],
        ["again:error", "oops"]
    ]);
    let named: Flow = serde_json::from_value(named).expect("a flow");
    assert!(
        errors_of(&named, &[blink()])
            .iter()
            .any(|e| e.contains("`round` is the number of the round")),
        "{:?}",
        errors_of(&named, &[blink()])
    );
}

#[test]
fn a_repeat_runs_its_flow_a_number_of_times_each_round_inside_the_step() {
    let mut engine = engine_on(&[blink(), repeating("blink", json!({ "times": 3 }))]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done) = effects(&mut engine, at(10));
    assert_eq!(levels(&calls), [json!(10), json!(20), json!(30)]);
    assert_eq!(services(&calls).last(), Some(&"switch.turn_on"));
    let record = &done[0];
    assert_eq!(record.outcome, Some(Outcome::Completed));
    let step = &record.steps[1];
    let rounds: Vec<Option<u32>> = step.called.iter().map(|r| r.round).collect();
    assert_eq!(rounds, [Some(1), Some(2), Some(3)]);
    assert_eq!(step.called[2].inputs["level"], json!(30));
    assert_eq!(step.note.as_deref(), Some("ran 3 times"));
    assert_eq!(step.port, Some(irori_flow_types::Port::Out));
}

#[test]
fn a_repeat_until_stops_when_its_condition_holds_and_fails_at_its_limit() {
    let until = |expr: &str, at_most: u32| {
        repeating(
            "blink",
            json!({ "until": { "type": "expr", "expr": expr }, "at_most": at_most }),
        )
    };
    let mut engine = engine_on(&[blink(), until("var('round') >= 2", 5)]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done) = effects(&mut engine, at(10));
    assert_eq!(levels(&calls), [json!(10), json!(20)]);
    let step = &done[0].steps[1];
    assert_eq!(step.called.len(), 2);
    assert!(
        step.note
            .as_deref()
            .is_some_and(|n| n.ends_with("held after round 2")),
        "{:?}",
        step.note
    );
    assert_eq!(step.port, Some(irori_flow_types::Port::Out));

    // Still not holding after `at_most` rounds: an error, by the `error` port.
    let mut engine = engine_on(&[blink(), until("var('round') > 10", 3)]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done) = effects(&mut engine, at(10));
    assert_eq!(levels(&calls).len(), 3);
    assert_eq!(services(&calls).last(), Some(&"switch.turn_off"));
    let step = &done[0].steps[1];
    assert_eq!(step.port, Some(irori_flow_types::Port::Error));
    assert!(
        step.note
            .as_deref()
            .is_some_and(|n| n.ends_with("still did not hold after 3 rounds")),
        "{:?}",
        step.note
    );
}

#[test]
fn a_round_that_fails_ends_the_repeat_by_error() {
    let mut engine = engine_on(&[blink(), repeating("blink", json!({ "times": 5 }))]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done) = effects_with(&mut engine, at(10), |s| {
        if s == "light.turn_on" {
            Err("no answer".into())
        } else {
            Ok(())
        }
    });
    assert_eq!(services(&calls), ["light.turn_on", "switch.turn_off"]);
    let step = &done[0].steps[1];
    assert_eq!(step.called.len(), 1);
    assert_eq!(
        step.note.as_deref(),
        Some("round 1: `blink` ended in an error at on: no answer")
    );
}

#[test]
fn a_repeat_shares_the_runs_step_budget() {
    // 30 steps a round, 100 rounds: more than the 2,048 a run and its called runs may take.
    let mut nodes = serde_json::Map::new();
    nodes.insert(
        "called".into(),
        json!({ "type": "trigger", "trigger": { "type": "called" } }),
    );
    let mut wires = Vec::new();
    let mut before = "called".to_owned();
    for i in 0..30 {
        let name = format!("s{i}");
        nodes.insert(
            name.clone(),
            json!({ "type": "set", "name": "x", "expr": "1" }),
        );
        wires.push(json!([before, name]));
        before = name;
    }
    let long = flow(json!({
        "id": "long", "name": "Long",
        "callable": { "inputs": { "level": "number" } },
        "nodes": nodes, "wires": wires
    }));
    assert!(
        errors(&check(&long, &[])).is_empty(),
        "{:?}",
        check(&long, &[])
    );
    let mut engine = engine_on(&[long, repeating("long", json!({ "times": 100 }))]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done) = effects(&mut engine, at(10));
    // The budget is the whole run's: with it spent, not even `error` has a step left.
    assert!(calls.is_empty(), "{calls:?}");
    let Some(Outcome::Error { message, .. }) = &done[0].outcome else {
        panic!("{:?}", done[0].outcome);
    };
    assert!(
        message.contains("took more than 2048 steps together"),
        "{message}"
    );
    let called = done[0].steps[1].called.len();
    assert!((60..100).contains(&called), "{called}");
}

#[test]
fn a_repeat_carries_on_from_its_round_across_a_restart() {
    let caller = || {
        let mut f = repeating("glow", json!({ "times": 2 }));
        // glow takes `level`; the repeat gives 10 × round.
        f.id = rule("repeating");
        f
    };
    let mut engine = engine_on(&[glow("10m"), caller()]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, _) = effects(&mut engine, at(10));
    // glow adds its own round (1, as a called run of its own) to the level.
    assert_eq!(levels(&calls), [json!(11)]);
    engine.advance(at(610));
    let (calls, _) = effects(&mut engine, at(610));
    assert_eq!(services(&calls), ["light.turn_off", "light.turn_on"]);
    assert_eq!(levels(&calls), [json!(22)]);

    // Stopped in round 2, it finishes round 2 after the restart and goes on.
    let saved = kept(&mut engine, at(700));
    let mut engine = restarted(&[glow("10m"), caller()], saved, at(800));
    let (calls, done) = effects(&mut engine, at(800));
    assert!(calls.is_empty() && done.is_empty(), "{calls:?} {done:?}");
    engine.advance(at(1210));
    let (calls, done) = effects(&mut engine, at(1210));
    assert_eq!(services(&calls), ["light.turn_off", "switch.turn_on"]);
    let step = &done[0].steps[1];
    let rounds: Vec<Option<u32>> = step.called.iter().map(|r| r.round).collect();
    assert_eq!(rounds, [Some(1), Some(2)]);
    assert_eq!(step.note.as_deref(), Some("ran 2 times"));
}

#[test]
fn a_dry_run_repeats_dry() {
    let record = sim::dry_run_with(
        &repeating("glow", json!({ "times": 3 })),
        &"motion".parse().expect("valid"),
        home(),
        &BTreeMap::new(),
        None,
        at(0),
        sim::With {
            callees: &[glow("10m")],
            inputs: BTreeMap::new(),
        },
    )
    .expect("a run");
    assert_eq!(record.outcome, Some(Outcome::Completed));
    let step = &record.steps[1];
    assert_eq!(step.called.len(), 3);
    assert!(step.called.iter().all(|r| r.test == Some(TestKind::Dry)));
    assert_eq!(step.note.as_deref(), Some("ran 3 times"));
}

// --- Circles --------------------------------------------------------------------------------

/// Blinks the hall light `times` times by going round a circle: on, wait, off, wait, count, and
/// back to on while the count is below `times`.
fn blinking(times: u32) -> Flow {
    flow(json!({
        "id": "blinking", "name": "Blinking",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "start": { "type": "set", "name": "count", "expr": "0" },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT },
            "lit": { "type": "delay", "for": "1s" },
            "off": { "type": "call", "service": "light.turn_off", "entity": LIGHT },
            "dark": { "type": "delay", "for": "1s" },
            "count": { "type": "set", "name": "count", "expr": "var('count') + 1" },
            "more": { "type": "gate", "condition": { "type": "expr", "expr": format!("var('count') < {times}") } },
            "done": { "type": "call", "service": "switch.turn_on", "entity": GUESTS }
        },
        "wires": [["motion", "start"], ["start", "on"], ["on", "lit"], ["lit", "off"],
                  ["off", "dark"], ["dark", "count"], ["count", "more"], ["more:yes", "on"],
                  ["more:no", "done"]]
    }))
}

#[test]
fn steps_can_go_round_a_circle_that_has_a_way_out() {
    assert!(
        check(&blinking(3), &[]).is_empty(),
        "{:?}",
        check(&blinking(3), &[])
    );

    // No way out: every port leads back round.
    let mut stuck = serde_json::to_value(blinking(3)).expect("json");
    stuck["wires"] = json!([
        ["motion", "start"],
        ["start", "on"],
        ["on", "lit"],
        ["lit", "off"],
        ["off", "dark"],
        ["dark", "on"]
    ]);
    for gone in ["count", "more", "done"] {
        stuck["nodes"].as_object_mut().expect("nodes").remove(gone);
    }
    let stuck: Flow = serde_json::from_value(stuck).expect("a flow");
    // Only the step limit would end it: a warning, not a refusal.
    let problems = check(&stuck, &[]);
    assert!(errors(&problems).is_empty(), "{problems:?}");
    let errors: Vec<String> = problems.iter().map(|p| p.message.clone()).collect();
    assert!(
        errors.iter().any(|e| e
            .starts_with("these steps go round in a circle with no way out (dark, lit, off, on)")),
        "{errors:?}"
    );
    // A failure isn't a way out: an unwired `error` port only ends the run when a call fails.
    assert!(errors.iter().all(|e| !e.contains("join")), "{errors:?}");

    // A join can't sit in a circle.
    let mut joined = serde_json::to_value(blinking(3)).expect("json");
    joined["nodes"]["meet"] = json!({ "type": "join", "mode": "first" });
    joined["wires"] = json!([
        ["motion", "start"],
        ["start", "meet"],
        ["meet", "on"],
        ["on", "lit"],
        ["lit", "off"],
        ["off", "dark"],
        ["dark", "count"],
        ["count", "more"],
        ["more:yes", "meet"],
        ["more:no", "done"]
    ]);
    let joined: Flow = serde_json::from_value(joined).expect("a flow");
    assert!(
        errors_of(&joined, &[])
            .iter()
            .any(|e| e.starts_with("a join can't be part of a circle of steps")),
        "{:?}",
        errors_of(&joined, &[])
    );

    // A second way into the circle comes back round to `a` without passing `set_x`. The walk
    // starts at `motion`, so the wire from `g` back to `a` is the one closing the circle; a run
    // from `zone` still takes it, and reads x unset.
    let two_ways = flow(json!({
        "id": "two_ways", "name": "Two ways in",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "zone": { "type": "trigger", "trigger": { "type": "state", "entity": GUESTS, "to": true } },
            "set_x": { "type": "set", "name": "x", "expr": "40" },
            "a": { "type": "call", "service": "light.turn_on", "entity": LIGHT,
                   "data": { "brightness_pct": { "expr": "var('x')" } } },
            "b": { "type": "delay", "for": "1s" },
            "g": { "type": "gate", "condition": { "type": "expr", "expr": "true" } }
        },
        "wires": [["motion", "set_x"], ["set_x", "a"], ["a", "b"], ["b", "g"], ["g:yes", "a"],
                  ["zone", "b"]]
    }));
    assert_eq!(
        errors_of(&two_ways, &[]),
        ["var('x') is not set on every path that reaches here; set it earlier on each of them"]
    );

    // A variable set only further round the circle isn't set the first time round.
    let mut late = serde_json::to_value(blinking(3)).expect("json");
    late["nodes"]["on"] = json!({ "type": "call", "service": "light.turn_on", "entity": LIGHT,
                                  "data": { "brightness_pct": { "expr": "var('level')" } } });
    late["nodes"]["count"] = json!({ "type": "set", "name": "level", "expr": "50" });
    late["nodes"]["more"] =
        json!({ "type": "gate", "condition": { "type": "expr", "expr": "var('count') < 3" } });
    let late: Flow = serde_json::from_value(late).expect("a flow");
    assert!(
        errors_of(&late, &[]).contains(
            &"var('level') is not set on every path that reaches here; set it earlier on each of them"
                .to_owned()
        ),
        "{:?}",
        errors_of(&late, &[])
    );
}

#[test]
fn a_run_goes_round_its_circle_until_the_way_out() {
    let mut engine = engine_on(&[blinking(3)]);
    change(&mut engine, flag(MOTION, true, 10));
    let mut calls = Vec::new();
    let mut done = Vec::new();
    for second in 10..20 {
        engine.advance(at(second));
        let (c, d) = effects(&mut engine, at(second));
        calls.extend(c);
        done.extend(d);
    }
    assert_eq!(
        services(&calls),
        [
            "light.turn_on",
            "light.turn_off",
            "light.turn_on",
            "light.turn_off",
            "light.turn_on",
            "light.turn_off",
            "switch.turn_on"
        ]
    );
    let record = &done[0];
    assert_eq!(record.outcome, Some(Outcome::Completed));
    // Each time round is in the trace, in order.
    let ons = record
        .steps
        .iter()
        .filter(|s| s.node.as_str() == "on")
        .count();
    assert_eq!(ons, 3);
    assert_eq!(record.steps.last().map(|s| s.node.as_str()), Some("done"));
}

#[test]
fn a_circle_that_never_takes_its_way_out_ends_at_the_step_limit() {
    // The way out is there, but the count never reaches it.
    let mut endless = serde_json::to_value(blinking(3)).expect("json");
    endless["nodes"]["count"] = json!({ "type": "set", "name": "count", "expr": "0" });
    endless["nodes"]["lit"] = json!({ "type": "set", "name": "x", "expr": "1" });
    endless["nodes"]["dark"] = json!({ "type": "set", "name": "y", "expr": "1" });
    let endless: Flow = serde_json::from_value(endless).expect("a flow");
    let mut engine = engine_on(&[endless]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, done) = effects(&mut engine, at(10));
    assert!(calls.len() > 50, "{}", calls.len());
    let Some(Outcome::Error { message, .. }) = &done[0].outcome else {
        panic!("{:?}", done[0].outcome);
    };
    assert_eq!(
        message,
        "the run took more than 256 steps; paths multiply, or go round a circle, too many times"
    );
}

#[test]
fn a_run_waiting_partway_round_a_circle_carries_on_across_a_restart() {
    let mut engine = engine_on(&[blinking(2)]);
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    engine.advance(at(11));
    let _ = effects(&mut engine, at(11));
    engine.advance(at(12));
    let (calls, _) = effects(&mut engine, at(12));
    // Second time round: on again, then waiting at `lit`.
    assert_eq!(services(&calls), ["light.turn_on"]);
    let saved = kept(&mut engine, at(12));
    let mut engine = restarted(&[blinking(2)], saved, at(12));
    let mut calls = Vec::new();
    let mut done = Vec::new();
    for second in 12..20 {
        engine.advance(at(second));
        let (c, d) = effects(&mut engine, at(second));
        calls.extend(c);
        done.extend(d);
    }
    assert_eq!(services(&calls), ["light.turn_off", "switch.turn_on"]);
    assert_eq!(done[0].outcome, Some(Outcome::Completed));
}

#[test]
fn a_caller_whose_called_run_wasnt_kept_ends_instead_of_waiting_for_ever() {
    let mut engine = engine_on(&[glow("10m"), motion_glow()]);
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    let mut saved = kept(&mut engine, at(100));
    // Only the caller is read back: the run it called is missing.
    saved.retain(|s| s.parent().is_none());
    assert_eq!(saved.len(), 1);

    let mut engine = restarted(&[glow("10m"), motion_glow()], saved, at(300));
    let (calls, done) = effects(&mut engine, at(300));
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(done.len(), 1);
    assert_eq!(
        done[0].outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Interrupted
        })
    );
    assert!(engine.active(None).is_empty());
}

#[test]
fn a_wide_fan_of_calls_is_checked_quickly() {
    // Seven flows, each of the first six running the next from 100 steps: 100^6 paths, so the
    // depth check has to look at each flow once, not once per path.
    let mut flows = Vec::new();
    for level in 0..7 {
        let mut nodes = serde_json::Map::new();
        let mut wires = Vec::new();
        nodes.insert(
            "start".into(),
            if level == 0 {
                json!({ "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } })
            } else {
                json!({ "type": "trigger", "trigger": { "type": "called" } })
            },
        );
        if level < 6 {
            for i in 0..100 {
                let id = format!("run_{i}");
                nodes.insert(
                    id.clone(),
                    json!({ "type": "run", "flow": format!("level_{}", level + 1) }),
                );
                wires.push(json!(["start", id]));
            }
        } else {
            nodes.insert("wait".into(), json!({ "type": "delay", "for": "1s" }));
            wires.push(json!(["start", "wait"]));
        }
        let mut value = json!({
            "id": format!("level_{level}"), "name": format!("Level {level}"),
            "nodes": nodes, "wires": wires
        });
        if level > 0 {
            value["callable"] = json!({});
        }
        flows.push(flow(value));
    }
    let started = std::time::Instant::now();
    let errors = errors_of(&flows[0], &flows[1..]);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert!(
        errors
            .iter()
            .any(|e| e.contains("at most 5 flows can run one inside another")),
        "{errors:?}"
    );
}

#[test]
fn a_stop_on_another_path_keeps_the_record_of_the_run_it_cut_short() {
    let caller = flow(json!({
        "id": "stopper", "name": "Stopper",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "glow": { "type": "run", "flow": "glow", "inputs": { "level": 40 } },
            "soon": { "type": "delay", "for": "1s" },
            "halt": { "type": "stop" }
        },
        "wires": [["motion", "glow"], ["motion", "soon"], ["soon", "halt"]]
    }));
    let mut engine = engine_on(&[glow("10m"), caller]);
    change(&mut engine, flag(MOTION, true, 10));
    let (calls, _) = effects(&mut engine, at(10));
    assert_eq!(calls.len(), 1, "glow turned the light on: {calls:?}");
    engine.advance(at(11));
    let (_, done) = effects(&mut engine, at(11));
    assert_eq!(done.len(), 1);
    assert!(matches!(done[0].outcome, Some(Outcome::Stopped { .. })));
    let step = done[0]
        .steps
        .iter()
        .find(|step| step.node.as_str() == "glow")
        .expect("the run step");
    assert_eq!(step.called.len(), 1, "the cut-short run's record is kept");
    let called = &step.called[0];
    assert_eq!(
        called.outcome,
        Some(Outcome::Aborted {
            reason: AbortReason::Cancelled
        })
    );
    assert!(
        called.steps.iter().any(|step| step.call.is_some()),
        "{called:?}"
    );
}

#[test]
fn a_called_run_waits_for_its_caller_to_settle_after_a_restart() {
    let mut engine = engine_on(&[glow("4m"), motion_glow()]);
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    let saved = kept(&mut engine, at(100));

    // The caller's switch isn't back yet; the light glow uses is.
    let mut engine = engine_on(&[glow("4m"), motion_glow()]);
    let mut away = flag(GUESTS, false, 0);
    away.availability = Availability::Unavailable;
    away.state = None;
    engine.load_states(
        home()
            .into_iter()
            .filter(|state| state.entity_id != id(GUESTS))
            .chain([away]),
    );
    engine.resume(saved, at(300));
    engine.start(at(300));
    // glow's wait fell due while Irori was stopped, but its caller is still settling.
    let (calls, done) = effects(&mut engine, at(300));
    assert!(calls.is_empty() && done.is_empty(), "{calls:?} {done:?}");

    // The switch comes back: the whole tree goes on.
    change(&mut engine, flag(GUESTS, false, 310));
    let (calls, done) = effects(&mut engine, at(310));
    let services: Vec<&str> = calls.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(services, ["light.turn_off", "switch.turn_on"], "{done:?}");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].outcome, Some(Outcome::Completed));
}

/// The home, with `gone` not back yet.
fn home_without(gone: &str) -> Vec<EntityState> {
    home()
        .into_iter()
        .map(|mut state| {
            if state.entity_id == id(gone) {
                state.availability = Availability::Unavailable;
                state.state = None;
            }
            state
        })
        .collect()
}

/// `list` with `glow` turned off.
fn arms_with_glow_off(wait: &str) -> Vec<Arm> {
    let mut off = glow(wait);
    off.enabled = false;
    [off, motion_glow()]
        .into_iter()
        .map(|flow| Arm {
            flow,
            problems: Vec::new(),
        })
        .collect()
}

/// `motion_glow` waiting for `glow`, taken back at 110 with `gone` not back yet.
fn settling_without(gone: &str) -> Engine {
    let list = [glow("10m"), motion_glow()];
    let mut engine = engine_on(&list);
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    let saved = kept(&mut engine, at(100));
    let mut engine = engine_on(&list);
    engine.load_states(home_without(gone));
    engine.resume(saved, at(110));
    engine.start(at(110));
    engine
}

#[test]
fn turning_off_a_called_flow_doesnt_send_its_settling_caller_on() {
    let mut engine = settling_without(MOTION);
    engine.set_flows(arms_with_glow_off("10m"), at(115));
    let (calls, done) = effects(&mut engine, at(115));
    assert!(calls.is_empty() && done.is_empty(), "{calls:?} {done:?}");

    // The sensor is back: the caller goes on, by `error`, once.
    change(&mut engine, flag(MOTION, true, 120));
    let (calls, done) = effects(&mut engine, at(120));
    assert_eq!(calls, [("switch.turn_off".to_owned(), None)]);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].outcome, Some(Outcome::Completed));

    // Or it never comes back, and the 2 minutes run out.
    let mut engine = settling_without(MOTION);
    engine.set_flows(arms_with_glow_off("10m"), at(115));
    engine.advance(at(229));
    assert!(effects(&mut engine, at(229)).0.is_empty());
    engine.advance(at(230));
    let (calls, _) = effects(&mut engine, at(230));
    assert_eq!(calls, [("switch.turn_off".to_owned(), None)]);
}

#[test]
fn a_caller_goes_on_at_once_when_the_run_it_was_settling_for_is_turned_off() {
    // Only `glow` uses the light, so with `glow` gone nothing is left to wait for.
    let mut engine = settling_without(LIGHT);
    assert!(effects(&mut engine, at(110)).0.is_empty());
    engine.set_flows(arms_with_glow_off("10m"), at(115));
    let (calls, done) = effects(&mut engine, at(115));
    assert_eq!(calls, [("switch.turn_off".to_owned(), None)]);
    assert_eq!(done.len(), 1);
}

#[test]
fn a_resumed_repeat_waits_for_the_entity_its_until_reads() {
    let caller = flow(json!({
        "id": "until_guests", "name": "Until guests",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "glow": { "type": "run", "flow": "glow", "inputs": { "level": 40 },
                      "repeat": { "until": { "type": "state", "entity": GUESTS, "is": true },
                                  "at_most": 3 } }
        },
        "wires": [["motion", "glow"]]
    }));
    let list = [glow("4m"), caller];
    let mut engine = engine_on(&list);
    change(&mut engine, flag(MOTION, true, 10));
    let _ = effects(&mut engine, at(10));
    let saved = kept(&mut engine, at(100));

    let mut engine = engine_on(&list);
    engine.load_states(home_without(GUESTS));
    engine.resume(saved, at(300));
    engine.start(at(300));
    let (calls, done) = effects(&mut engine, at(300));
    assert!(calls.is_empty() && done.is_empty(), "{calls:?} {done:?}");

    change(&mut engine, flag(GUESTS, true, 310));
    let (calls, done) = effects(&mut engine, at(310));
    assert_eq!(calls, [("light.turn_off".to_owned(), None)]);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].outcome, Some(Outcome::Completed));
}

#[test]
fn a_simulated_call_takes_the_path_a_live_one_does_at_a_join() {
    let both = flow(json!({
        "id": "both", "name": "Both", "callable": {},
        "nodes": {
            "called": { "type": "trigger", "trigger": { "type": "called" } },
            "boot": { "type": "trigger", "trigger": { "type": "startup" } },
            "moved": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "all": { "type": "join", "mode": "all", "timeout": "5s" },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT },
            "off": { "type": "call", "service": "light.turn_off", "entity": LIGHT }
        },
        "wires": [["called", "all"], ["boot", "all"], ["moved", "all"], ["all", "on"],
                  ["all:timeout", "off"]]
    }));
    let caller = flow(json!({
        "id": "caller", "name": "Caller",
        "nodes": {
            "guests": { "type": "trigger", "trigger": { "type": "state", "entity": GUESTS, "to": true } },
            "run": { "type": "run", "flow": "both" }
        },
        "wires": [["guests", "run"]]
    }));
    let services = |record: &RunRecord| -> Vec<String> {
        record
            .nested()
            .iter()
            .flat_map(|run| &run.steps)
            .filter_map(|step| step.call.as_ref())
            .map(|call| call.service.to_string())
            .collect()
    };

    let mut engine = engine_on(&[both.clone(), caller.clone()]);
    change(&mut engine, flag(GUESTS, true, 10));
    let (mut calls, _) = effects(&mut engine, at(10));
    engine.advance(at(20));
    calls.extend(effects(&mut engine, at(20)).0);
    assert_eq!(calls, [("light.turn_off".to_owned(), None)], "live");

    let dry = sim::dry_run_with(
        &caller,
        &"guests".parse().expect("a node id"),
        home(),
        &BTreeMap::new(),
        None,
        at(10),
        sim::With {
            callees: std::slice::from_ref(&both),
            inputs: BTreeMap::new(),
        },
    )
    .expect("runs");
    assert_eq!(services(&dry), ["light.turn_off"], "dry run");

    // Motion in the window doesn't start `both` by itself, which would turn the call away.
    let history = BTreeMap::from([
        (
            id(GUESTS),
            vec![flag(GUESTS, false, 0), flag(GUESTS, true, 10)],
        ),
        (
            id(MOTION),
            vec![flag(MOTION, false, 0), flag(MOTION, true, 9)],
        ),
    ]);
    let (runs, _) = sim::backtest_with(&caller, &history, &home(), None, at(60), &[both]);
    assert_eq!(runs.len(), 1);
    assert_eq!(services(&runs[0]), ["light.turn_off"], "backtest");
}

#[test]
fn a_circle_that_reaches_a_join_twice_by_one_wire_doesnt_leave_the_run_stuck() {
    let twice = flow(json!({
        "id": "twice", "name": "Twice",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "start": { "type": "set", "name": "count", "expr": "0" },
            "add": { "type": "set", "name": "count", "expr": "var('count') + 1" },
            "more": { "type": "gate", "condition": { "type": "expr", "expr": "var('count') < 2" } },
            "all": { "type": "join", "mode": "all", "timeout": "5s" },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["motion", "start"], ["start", "add"], ["add", "more"], ["add", "all"],
                  ["more:yes", "add"], ["more:no", "all"], ["all", "on"]]
    }));
    let mut engine = engine_on(&[twice]);
    for seconds in [10, 30] {
        change(&mut engine, flag(MOTION, true, seconds));
        let (calls, done) = effects(&mut engine, at(seconds));
        assert_eq!(calls, [("light.turn_on".to_owned(), None)]);
        assert_eq!(done.len(), 1, "the run ends, so the next firing starts one");
        assert_eq!(done[0].outcome, Some(Outcome::Completed));
        assert!(done[0].steps.iter().any(|step| {
            step.note.as_deref() == Some("a path from the same step is already waiting here")
        }));
        change(&mut engine, flag(MOTION, false, seconds + 10));
    }
}
