//! The extension against a fake core on the other end of the wire: it arms the flows it finds,
//! calls services as its runs, and answers its page.

use std::collections::BTreeMap;

use irori_engine_automations::store::Store;
use irori_engine_automations::{Service, rpc};
use irori_protocol::engine::{Caller, Incoming};
use irori_protocol::{FromExt, ToExt};
use irori_types::{
    Availability, BinarySensorCapabilities, BinarySensorState, Capabilities, Context, ContextId,
    Entity, EntityId, EntityState, LightCapabilities, LightState, LockCapabilities, LockState,
    LockStatus, Name, Origin, SensorCapabilities, SensorState, SensorValue, SensorValueType, State,
    Timestamp, UniqueId,
};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

const MOTION: &str = "binary_sensor.demo_movement_motion";
const LUX: &str = "sensor.demo_luminosity_illuminance";
const OCCUPANCY: &str = "binary_sensor.demo_mmwave_occupancy";
const LIGHT: &str = "light.demo_hall_light";
const LOCK: &str = "lock.demo_front_door";

fn id(s: &str) -> EntityId {
    s.parse().expect("an entity id")
}

fn stamp() -> Timestamp {
    "2026-09-29T20:00:00Z".parse().expect("a time")
}

fn state(entity: &str, value: State) -> EntityState {
    EntityState {
        entity_id: id(entity),
        availability: Availability::Available,
        state: Some(value),
        attributes: BTreeMap::default(),
        last_changed: stamp(),
        last_updated: stamp(),
        last_reported: stamp(),
        context: Context {
            id: ContextId::try_from("01K5B2Q9A1B2C3D4E5F6G7H8J9").expect("valid"),
            parent_id: None,
            origin: Origin::System,
        },
    }
}

fn binary(entity: &str, on: bool) -> EntityState {
    state(entity, State::BinarySensor(BinarySensorState { on }))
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

fn home() -> (Vec<Entity>, Vec<EntityState>) {
    let flag = || Capabilities::BinarySensor(BinarySensorCapabilities { device_class: None });
    (
        vec![
            entity(MOTION, flag()),
            entity(OCCUPANCY, flag()),
            entity(
                LUX,
                Capabilities::Sensor(SensorCapabilities {
                    value_type: SensorValueType::Number,
                    device_class: None,
                    unit: None,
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
                LOCK,
                Capabilities::Lock(LockCapabilities {
                    open: false,
                    requires_code: true,
                    code_format: Some("^\\d{4}$".into()),
                }),
            ),
        ],
        vec![
            binary(MOTION, false),
            binary(OCCUPANCY, true),
            state(
                LUX,
                State::Sensor(SensorState {
                    value: SensorValue::Number(8.0),
                }),
            ),
            state(
                LIGHT,
                State::Light(LightState {
                    on: false,
                    brightness: None,
                    color_mode: None,
                    color_temp_kelvin: None,
                    rgb: None,
                }),
            ),
            state(
                LOCK,
                State::Lock(LockState {
                    state: LockStatus::Locked,
                }),
            ),
        ],
    )
}

/// What the fake core says of each person, by id, as `get_reach` answers it. A test changes it
/// to move a person's rooms.
type People = std::sync::Arc<std::sync::Mutex<BTreeMap<String, serde_json::Value>>>;

/// What the engine told the core to write down: the action, what it was about, and why.
type Notes = mpsc::UnboundedSender<(String, String, String)>;

/// The core's side: answers every request, and reports the calls it was asked to make.
async fn fake_core(stream: tokio::io::DuplexStream, calls: mpsc::UnboundedSender<FromExt>) {
    fake_core_with(
        stream,
        calls,
        People::default(),
        mpsc::unbounded_channel().0,
    )
    .await;
}

async fn fake_core_with(
    stream: tokio::io::DuplexStream,
    calls: mpsc::UnboundedSender<FromExt>,
    people: People,
    notes: Notes,
) {
    let (read, mut write) = tokio::io::split(stream);
    let (entities, states) = home();
    write
        .write_all(b"{\"type\":\"hello\",\"settings\":{}}\n")
        .await
        .expect("hello");
    let mut lines = tokio::io::BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let message: FromExt = serde_json::from_str(&line).expect("a message");
        let (id, value) = match &message {
            FromExt::Subscribe { id, .. } => (*id, serde_json::Value::Null),
            FromExt::GetStates { id } => (*id, serde_json::json!(states)),
            FromExt::GetRegistry { id } => (
                *id,
                serde_json::json!({ "entities": entities, "timezone": false, "location": false }),
            ),
            FromExt::GetHistory { id, .. } => (*id, serde_json::json!({})),
            FromExt::CallService { id, .. } => (*id, serde_json::Value::Null),
            FromExt::GetReach { id, user } => {
                let said = people
                    .lock()
                    .expect("people")
                    .get(user.as_str())
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({ "here": false }));
                // A person recorded as `{ "fails": true }` is one the core can't answer for.
                if said.get("fails").is_some() {
                    let reply = ToExt::Answer {
                        id: *id,
                        value: None,
                        error: Some("the core could not tell".to_owned()),
                    };
                    let mut text = serde_json::to_string(&reply).expect("serializes");
                    text.push('\n');
                    write.write_all(text.as_bytes()).await.expect("write");
                    continue;
                }
                (*id, said)
            }
            FromExt::Note {
                action,
                target,
                detail,
            } => {
                let _ = notes.send((action.clone(), target.clone(), detail.clone()));
                continue;
            }
            _ => continue,
        };
        if matches!(message, FromExt::CallService { .. }) {
            let _ = calls.send(message);
        }
        let reply = ToExt::Answer {
            id,
            value: Some(value),
            error: None,
        };
        let mut text = serde_json::to_string(&reply).expect("serializes");
        text.push('\n');
        write.write_all(text.as_bytes()).await.expect("write");
    }
}

/// A run cut off by a stop that gave no warning (a crash, a kill) is recorded at the next
/// start as interrupted, instead of never having been (issue #93).
#[tokio::test]
async fn a_run_cut_off_without_warning_is_recorded_at_the_next_start() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    std::fs::write(
        dir.path().join("flows/hallway_motion_light.json"),
        include_str!("../../../fixtures/types/flow/valid/hallway.json"),
    )
    .expect("wrote the flow");
    let flow: irori_types::RuleId = "hallway_motion_light".parse().expect("an id");
    let running = dir.path().join("data/running.json");

    let start = || async {
        let (core_end, engine_end) = tokio::io::duplex(1 << 20);
        let (calls_tx, calls) = mpsc::unbounded_channel();
        tokio::spawn(fake_core(core_end, calls_tx));
        let (read, write) = tokio::io::split(engine_end);
        let (_, client, _incoming) = irori_protocol::engine::connect(read, write)
            .await
            .expect("connects");
        let store = Store::open(dir.path().join("flows"), dir.path().join("data"));
        let (service, answers) = Service::start(client, store).await.expect("starts");
        (service, answers, calls)
    };

    let (mut service, _answers, mut calls) = start().await;
    let mut moved = binary(MOTION, true);
    moved.last_updated =
        Timestamp::from_jiff(stamp().as_jiff() + jiff::SignedDuration::from_secs(1));
    moved.last_changed = moved.last_updated;
    assert!(
        service
            .incoming(Incoming::StateChanged {
                entity_id: id(MOTION),
                old_state: Some(Box::new(binary(MOTION, false))),
                new_state: Box::new(moved),
            })
            .await
    );
    calls.recv().await.expect("the light is asked to come on");
    assert!(running.exists(), "the run in progress is kept on disk");
    let run_id = service.engine.in_progress()[0].run_id.clone();

    // Gone without `shutdown`: nothing got to say the run ended.
    drop(service);

    let (service, _answers, _calls) = start().await;
    let runs = service.store.runs(&flow);
    let cut = runs
        .iter()
        .find(|run| run.run_id == run_id)
        .expect("the cut-off run is on the record");
    assert_eq!(
        cut.outcome,
        Some(irori_flow_types::trace::Outcome::Aborted {
            reason: irori_flow_types::trace::AbortReason::Interrupted,
        })
    );
    assert!(cut.finished_at.is_some());
    assert!(!running.exists(), "it is answered once");
    drop(service);

    // A stop with warning records the run itself, and leaves nothing to answer again.
    let (mut service, _answers, mut calls) = start().await;
    let mut moved = binary(MOTION, true);
    moved.last_updated =
        Timestamp::from_jiff(stamp().as_jiff() + jiff::SignedDuration::from_secs(5));
    moved.last_changed = moved.last_updated;
    assert!(
        service
            .incoming(Incoming::StateChanged {
                entity_id: id(MOTION),
                old_state: Some(Box::new(binary(MOTION, false))),
                new_state: Box::new(moved),
            })
            .await
    );
    calls.recv().await.expect("the light is asked to come on");
    assert!(running.exists());
    service.engine.shutdown(irori_engine_automations::now());
    service.apply_effects();
    assert!(!running.exists(), "nothing left in progress");
}

/// A run that is only waiting carries on across a stop, with warning or without: it's kept on
/// disk as it goes, and taken back at the next start (issue #93).
#[tokio::test]
async fn a_waiting_run_carries_on_across_a_stop() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    std::fs::write(
        dir.path().join("flows/hallway_motion_light.json"),
        include_str!("../../../fixtures/types/flow/valid/hallway.json"),
    )
    .expect("wrote the flow");
    let flow: irori_types::RuleId = "hallway_motion_light".parse().expect("an id");
    let running = dir.path().join("data/running.json");

    let start = || async {
        let (core_end, engine_end) = tokio::io::duplex(1 << 20);
        let (calls_tx, calls) = mpsc::unbounded_channel();
        tokio::spawn(fake_core(core_end, calls_tx));
        let (read, write) = tokio::io::split(engine_end);
        let (_, client, _incoming) = irori_protocol::engine::connect(read, write)
            .await
            .expect("connects");
        let store = Store::open(dir.path().join("flows"), dir.path().join("data"));
        let (service, answers) = Service::start(client, store).await.expect("starts");
        (service, answers, calls)
    };

    let (mut service, mut answers, mut calls) = start().await;
    let mut moved = binary(MOTION, true);
    moved.last_updated =
        Timestamp::from_jiff(stamp().as_jiff() + jiff::SignedDuration::from_secs(1));
    moved.last_changed = moved.last_updated;
    assert!(
        service
            .incoming(Incoming::StateChanged {
                entity_id: id(MOTION),
                old_state: Some(Box::new(binary(MOTION, false))),
                new_state: Box::new(moved),
            })
            .await
    );
    calls.recv().await.expect("the light is asked to come on");
    // On disk as calling by the time the call reaches the core.
    let kept = std::fs::read_to_string(&running).expect("kept on disk");
    assert!(kept.contains("\"doing\":\"call\""), "{kept}");
    let (call_id, result) = answers.recv().await.expect("the call's answer");
    service
        .engine
        .call_finished(call_id, result, irori_engine_automations::now());
    service.apply_effects();
    // The hall is still occupied: waiting for it to clear.
    let run_id = service.engine.in_progress()[0].run_id.clone();
    let kept = std::fs::read_to_string(&running).expect("kept on disk");
    assert!(kept.contains("\"resume\""), "{kept}");

    // Gone without warning, then back: the run goes on, and isn't on the record as ended.
    drop(service);
    let (mut service, _answers, mut calls) = start().await;
    let active = service.engine.active(None);
    assert_eq!(active.len(), 1, "{active:?}");
    assert_eq!(active[0].record.run_id, run_id);
    assert_eq!(active[0].at[0].node.as_str(), "clear");
    assert_eq!(active[0].at[0].doing, "waiting");
    assert!(service.store.runs(&flow).is_empty());
    assert!(calls.try_recv().is_err(), "the light isn't asked again");

    // A stop with warning keeps it too.
    service.engine.shutdown(irori_engine_automations::now());
    service.apply_effects();
    assert!(running.exists());
    drop(service);
    let (service, _answers, _calls) = start().await;
    assert_eq!(service.engine.in_progress()[0].run_id, run_id);
    assert!(service.store.runs(&flow).is_empty());

    // Stopped after its end was recorded and before the file was written again: it isn't
    // taken back a second time.
    let mut ended = service.engine.in_progress()[0].clone();
    ended.outcome = Some(irori_flow_types::trace::Outcome::Completed);
    service.store.add_run(&ended);
    drop(service);
    let (service, _answers, _calls) = start().await;
    assert!(service.engine.idle());
    assert_eq!(service.store.runs(&flow).len(), 1);
    assert!(!running.exists());
}

/// A run kept waiting whose next save fails doesn't send its call: the file still shows it
/// waiting, and a restart would make the call again (issue #93).
#[tokio::test]
async fn a_call_isnt_sent_when_its_runs_progress_couldnt_be_saved() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    std::fs::write(
        dir.path().join("flows/soon.json"),
        serde_json::json!({
            "id": "soon", "name": "Soon",
            "nodes": {
                "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
                "later": { "type": "delay", "for": "1s" },
                "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
            },
            "wires": [["motion", "later"], ["later", "on"]]
        })
        .to_string(),
    )
    .expect("wrote the flow");
    let flow: irori_types::RuleId = "soon".parse().expect("an id");
    let running = dir.path().join("data/running.json");

    let (core_end, engine_end) = tokio::io::duplex(1 << 20);
    let (calls_tx, mut calls) = mpsc::unbounded_channel();
    tokio::spawn(fake_core(core_end, calls_tx));
    let (read, write) = tokio::io::split(engine_end);
    let (_, client, _incoming) = irori_protocol::engine::connect(read, write)
        .await
        .expect("connects");
    let store = Store::open(dir.path().join("flows"), dir.path().join("data"));
    let (mut service, _answers) = Service::start(client, store).await.expect("starts");

    let mut moved = binary(MOTION, true);
    moved.last_updated =
        Timestamp::from_jiff(stamp().as_jiff() + jiff::SignedDuration::from_secs(1));
    moved.last_changed = moved.last_updated;
    assert!(
        service
            .incoming(Incoming::StateChanged {
                entity_id: id(MOTION),
                old_state: Some(Box::new(binary(MOTION, false))),
                new_state: Box::new(moved),
            })
            .await
    );
    assert!(running.is_file(), "kept waiting at the delay");

    // The disk stops taking the file: a folder where it goes refuses the rename.
    std::fs::remove_file(&running).expect("removed");
    std::fs::create_dir_all(running.join("in_the_way")).expect("a folder in the way");
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    service.engine.advance(irori_engine_automations::now());
    service.apply_effects();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(calls.try_recv().is_err(), "the light isn't asked");
    let runs = service.store.runs(&flow);
    let call = runs[0]
        .steps
        .iter()
        .find_map(|step| step.call.as_ref())
        .expect("the call's step");
    assert!(
        matches!(&call.result, Some(Err(e)) if e.contains("could not save")),
        "{call:?}"
    );
}

#[tokio::test]
async fn it_arms_what_it_finds_calls_as_its_runs_and_answers_its_page() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    std::fs::write(
        dir.path().join("flows/hallway_motion_light.json"),
        include_str!("../../../fixtures/types/flow/valid/hallway.json"),
    )
    .expect("wrote the flow");

    let (core_end, engine_end) = tokio::io::duplex(1 << 20);
    let (calls_tx, mut calls) = mpsc::unbounded_channel();
    tokio::spawn(fake_core(core_end, calls_tx));
    let (read, write) = tokio::io::split(engine_end);
    let (_, client, _incoming) = irori_protocol::engine::connect(read, write)
        .await
        .expect("connects");
    let store = Store::open(dir.path().join("flows"), dir.path().join("data"));
    let (mut service, mut answers) = Service::start(client, store).await.expect("starts");

    let list = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.list",
        serde_json::json!({}),
    )
    .await
    .expect("lists");
    assert_eq!(list["flows"][0]["state"], "armed", "{list}");

    // Motion in the dark: the light is asked to come on, at 60% as the core counts it.
    let mut moved = binary(MOTION, true);
    moved.last_updated =
        Timestamp::from_jiff(stamp().as_jiff() + jiff::SignedDuration::from_secs(1));
    moved.last_changed = moved.last_updated;
    assert!(
        service
            .incoming(Incoming::StateChanged {
                entity_id: id(MOTION),
                old_state: Some(Box::new(binary(MOTION, false))),
                new_state: Box::new(moved),
            })
            .await
    );
    let call = calls.recv().await.expect("a call");
    let FromExt::CallService {
        entity_id,
        command,
        data,
        ..
    } = call
    else {
        panic!("a service call");
    };
    assert_eq!(entity_id, id(LIGHT));
    assert_eq!(command, "turn_on");
    assert_eq!(
        data.and_then(|d| d.get("brightness").cloned()),
        Some(153.into())
    );
    let (call_id, result) = answers.recv().await.expect("the answer");
    service
        .engine
        .call_finished(call_id, result, irori_engine_automations::now());
    service.apply_effects();

    // Waiting on occupancy: the page can see where.
    let active = rpc::handle(
        &mut service,
        &Caller::owner(),
        "runs.active",
        serde_json::json!({ "id": "hallway_motion_light" }),
    )
    .await
    .expect("answers");
    assert_eq!(active[0]["at"][0]["node"], "clear", "{active}");

    // The assistant is handed the logic, what each entity reports now, and the run under way.
    let brief = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flow.brief",
        serde_json::json!({ "id": "hallway_motion_light" }),
    )
    .await
    .expect("a brief");
    let text = brief["text"].as_str().expect("words");
    for said in [
        "It is armed",
        "- None. Nothing in its definition stops it running.",
        "`motion` — trigger",
        "num('sensor.demo_luminosity_illuminance') < 30",
        "yes → `on`",
        "matched → `off`",
        "x (`sensor.demo_luminosity_illuminance`) = ",
        "x (`light.demo_hall_light`) = ",
        "A run is going right now. started",
        "called light.turn_on on x (`light.demo_hall_light`)",
        "it worked",
        "`clear` (wait until) is still going",
    ] {
        assert!(text.contains(said), "no {said:?} in:\n{text}");
    }

    // A dry run of a draft sends nothing.
    let dry = rpc::handle(
        &mut service,
        &Caller::owner(),
        "test",
        serde_json::json!({ "id": "hallway_motion_light", "trigger": "motion", "dry": true }),
    )
    .await
    .expect("a dry run");
    assert_eq!(dry["test"], "dry");
    assert!(calls.try_recv().is_err(), "nothing was called for real");

    // Saving a draft that names a missing light keeps it, unarmed, with the problem pinned.
    let mut broken: serde_json::Value = serde_json::from_str(include_str!(
        "../../../fixtures/types/flow/valid/hallway.json"
    ))
    .expect("json");
    broken["nodes"]["off"]["entity"] = serde_json::json!("light.nope");
    let saved = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.save",
        serde_json::json!({ "flow": broken }),
    )
    .await
    .expect("saves");
    assert_eq!(saved["problems"][0]["node"], "off", "{saved}");
    let list = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.list",
        serde_json::json!({}),
    )
    .await
    .expect("lists");
    assert_eq!(list["flows"][0]["state"], "unarmed", "{list}");
    let versions = rpc::handle(
        &mut service,
        &Caller::owner(),
        "versions.list",
        serde_json::json!({ "id": "hallway_motion_light" }),
    )
    .await
    .expect("versions");
    assert_eq!(
        versions.as_array().map(Vec::len),
        Some(2),
        "the file as found, and the edit"
    );

    // The run the edit cut short was kept, and says why.
    let runs = rpc::handle(
        &mut service,
        &Caller::owner(),
        "runs.list",
        serde_json::json!({ "id": "hallway_motion_light" }),
    )
    .await
    .expect("runs");
    assert_eq!(runs[0]["outcome"], "aborted", "{runs}");

    // What stops it running is told with where it is, and so is how the last run ended.
    let brief = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flow.brief",
        serde_json::json!({ "id": "hallway_motion_light" }),
    )
    .await
    .expect("a brief");
    let text = brief["text"].as_str().expect("words");
    for said in [
        "It is NOT armed and cannot run until this is fixed",
        "- Error (stops it running), at step `off`",
        "`light.nope` = no such entity in the home",
        "The last run that was not a test: started",
        "was aborted from outside (\"changed\")",
    ] {
        assert!(text.contains(said), "no {said:?} in:\n{text}");
    }
    let short = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flow.brief",
        serde_json::json!({ "id": "hallway_motion_light", "budget": 900 }),
    )
    .await
    .expect("a short brief");
    let short = short["text"].as_str().expect("words");
    assert!(short.chars().count() <= 900, "{}", short.chars().count());
    assert!(short.contains("at step `off`"), "{short}");

    // The canvas asks what happened since it last looked: nothing, the first time; since a
    // moment it names, the run that just ended.
    let first = rpc::handle(
        &mut service,
        &Caller::owner(),
        "live",
        serde_json::json!({ "id": "hallway_motion_light" }),
    )
    .await
    .expect("live");
    assert_eq!(first["runs"], serde_json::json!([]), "{first}");
    let since = rpc::handle(
        &mut service,
        &Caller::owner(),
        "live",
        serde_json::json!({ "id": "hallway_motion_light", "after": "2000-01-01T00:00:00Z" }),
    )
    .await
    .expect("live");
    assert_eq!(since["runs"][0]["outcome"], "aborted", "{since}");
    assert!(since["now"].is_string());

    let backtest = rpc::handle(
        &mut service,
        &Caller::owner(),
        "backtest",
        serde_json::json!({ "id": "hallway_motion_light" }),
    )
    .await
    .expect("a backtest");
    assert_eq!(backtest["changes"], 0);

    // How a test was set up is kept, as the page gave it, and goes when the flow does.
    let id = serde_json::json!({ "id": "hallway_motion_light" });
    let none = rpc::handle(&mut service, &Caller::owner(), "tests.get", id.clone())
        .await
        .expect("nothing kept yet");
    assert!(none.is_null(), "{none}");
    let settings = serde_json::json!({ "mode": "dry", "pretend": { "sensor.lux": 20 } });
    rpc::handle(
        &mut service,
        &Caller::owner(),
        "tests.save",
        serde_json::json!({ "id": "hallway_motion_light", "settings": settings }),
    )
    .await
    .expect("kept");
    let kept = rpc::handle(&mut service, &Caller::owner(), "tests.get", id.clone())
        .await
        .expect("read back");
    assert_eq!(kept, settings);
    let huge = "x".repeat(20_000);
    assert!(
        rpc::handle(
            &mut service,
            &Caller::owner(),
            "tests.save",
            serde_json::json!({ "id": "hallway_motion_light", "settings": huge }),
        )
        .await
        .is_err()
    );
    rpc::handle(&mut service, &Caller::owner(), "flows.delete", id.clone())
        .await
        .expect("deleted");
    assert!(
        rpc::handle(
            &mut service,
            &Caller::owner(),
            "tests.save",
            serde_json::json!({ "id": "hallway_motion_light", "settings": settings }),
        )
        .await
        .is_err(),
        "no settings for a flow that is not there"
    );
    let gone = rpc::handle(&mut service, &Caller::owner(), "tests.get", id)
        .await
        .expect("asked");
    assert!(gone.is_null(), "{gone}");

    // Windows are told by the engine's clock, and say why when they can't be.
    let windows = serde_json::json!({ "conditions": [
        { "type": "time", "after": "00:00" },
        { "type": "sun", "after": "sunset", "before": "sunrise", "after_offset": "-30m" },
        { "type": "sun", "after": "sunset", "offset": "1h", "after_offset": "-30m" },
    ] });
    let unset = rpc::handle(
        &mut service,
        &Caller::owner(),
        "clock.holds",
        windows.clone(),
    )
    .await
    .expect("asked");
    assert!(unset.get("time_zone").is_none(), "{unset}");
    assert!(
        unset["holds"][0]["why"]
            .as_str()
            .is_some_and(|why| why.contains("time zone")),
        "{unset}"
    );
    let brussels =
        irori_rules::clock::Place::new("Europe/Brussels", Some((50.8467, 4.3525))).expect("a zone");
    service.engine.set_place(Some(brussels), stamp());
    let told = rpc::handle(&mut service, &Caller::owner(), "clock.holds", windows)
        .await
        .expect("asked");
    assert_eq!(told["time_zone"], "Europe/Brussels");
    assert_eq!(told["location"], true);
    // After midnight is every moment of the day.
    assert_eq!(told["holds"][0]["holds"], true, "{told}");
    assert!(told["holds"][1]["holds"].is_boolean(), "{told}");
    assert!(
        told["holds"][2]["why"]
            .as_str()
            .is_some_and(|why| why.contains("not both")),
        "{told}"
    );
    assert!(told["sun"]["sunset"].is_string(), "{told}");
}

/// A suggestion is checked and handed back to draw. The file stays as it was.
#[tokio::test]
async fn a_suggestion_is_checked_and_not_written() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    std::fs::write(
        dir.path().join("flows/hallway_motion_light.json"),
        include_str!("../../../fixtures/types/flow/valid/hallway.json"),
    )
    .expect("wrote the flow");

    let (core_end, engine_end) = tokio::io::duplex(1 << 20);
    let (calls_tx, _calls) = mpsc::unbounded_channel();
    tokio::spawn(fake_core(core_end, calls_tx));
    let (read, write) = tokio::io::split(engine_end);
    let (_, client, _incoming) = irori_protocol::engine::connect(read, write)
        .await
        .expect("connects");
    let store = Store::open(dir.path().join("flows"), dir.path().join("data"));
    let (mut service, _answers) = Service::start(client, store).await.expect("starts");

    let source = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flow.source",
        serde_json::json!({ "id": "hallway_motion_light" }),
    )
    .await
    .expect("the source");
    let source = &source["flow"];
    assert!(source.get("layout").is_none(), "{source}");
    assert!(source.get("groups").is_none(), "{source}");
    assert!(source.get("enabled").is_none(), "{source}");
    assert!(source["nodes"]["motion"].is_object(), "{source}");

    rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.enable",
        serde_json::json!({ "id": "hallway_motion_light", "enabled": false }),
    )
    .await
    .expect("turned off");
    let mut kept = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.get",
        serde_json::json!({ "id": "hallway_motion_light" }),
    )
    .await
    .expect("the saved flow");
    kept["flow"]["groups"] = serde_json::json!({ "motion": "Night" });
    rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.save",
        serde_json::json!({ "flow": kept["flow"] }),
    )
    .await
    .expect("groups kept");

    let mut suggested = source.clone();
    suggested["nodes"]["on"]["data"]["brightness_pct"] = serde_json::json!(40);
    suggested["nodes"]["pause"] = serde_json::json!({ "type": "delay", "for": "5s" });
    suggested["enabled"] = serde_json::json!(true);
    let proposed = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.propose",
        serde_json::json!({ "id": "hallway_motion_light", "flow": suggested }),
    )
    .await
    .expect("a suggestion");
    assert_eq!(proposed["ok"], true, "{proposed}");
    assert_eq!(
        proposed["flow"]["enabled"], false,
        "the switch stays as saved"
    );
    assert_eq!(proposed["flow"]["groups"]["motion"], "Night");
    assert_eq!(
        proposed["flow"]["layout"]["on"],
        serde_json::json!([560.0, 0.0])
    );
    assert_eq!(
        proposed["flow"]["layout"]["pause"],
        serde_json::json!([1400.0, 0.0]),
        "a new node sits to the right"
    );
    assert!(
        proposed["problems"]
            .as_array()
            .is_some_and(|problems| problems.iter().any(|problem| {
                problem["severity"] == "warning"
                    && problem["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("never runs"))
            })),
        "{proposed}"
    );

    let saved = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.get",
        serde_json::json!({ "id": "hallway_motion_light" }),
    )
    .await
    .expect("still the file");
    assert_eq!(saved["flow"]["nodes"]["on"]["data"]["brightness_pct"], 60);
    assert!(saved["flow"]["nodes"].get("pause").is_none(), "{saved}");

    let mut omitted = source.clone();
    omitted.as_object_mut().expect("an object").remove("id");
    let filled = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.propose",
        serde_json::json!({ "id": "hallway_motion_light", "flow": omitted }),
    )
    .await
    .expect("the id filled in");
    assert_eq!(filled["ok"], true, "{filled}");
    assert_eq!(filled["flow"]["id"], "hallway_motion_light");

    let mut other = source.clone();
    other["id"] = serde_json::json!("other");
    let refused = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.propose",
        serde_json::json!({ "id": "hallway_motion_light", "flow": other }),
    )
    .await
    .expect("refused");
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["problems"][0]["message"]
            .as_str()
            .is_some_and(|message| message.contains("keep that id")),
        "{refused}"
    );

    let mut coded = source.clone();
    coded["nodes"]["open"] = serde_json::json!({
        "type": "call",
        "service": "lock.unlock",
        "entity": "lock.front_door",
        "data": { "code": "1234" },
    });
    let refused = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.propose",
        serde_json::json!({ "id": "hallway_motion_light", "flow": coded }),
    )
    .await
    .expect("refused");
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused.to_string().contains("code"),
        "a code is refused: {refused}"
    );
    assert!(refused.get("flow").is_none(), "{refused}");

    let refused = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.propose",
        serde_json::json!({ "id": "hallway_motion_light", "flow": { "name": "Nope" } }),
    )
    .await
    .expect("refused");
    assert_eq!(refused["ok"], false, "{refused}");
}

/// A suggestion for a flow nobody has saved yet is checked, laid out left to right, and
/// not written.
#[tokio::test]
async fn a_suggestion_for_a_new_flow_is_laid_out_and_not_written() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");

    let (core_end, engine_end) = tokio::io::duplex(1 << 20);
    let (calls_tx, _calls) = mpsc::unbounded_channel();
    tokio::spawn(fake_core(core_end, calls_tx));
    let (read, write) = tokio::io::split(engine_end);
    let (_, client, _incoming) = irori_protocol::engine::connect(read, write)
        .await
        .expect("connects");
    let store = Store::open(dir.path().join("flows"), dir.path().join("data"));
    let (mut service, _answers) = Service::start(client, store).await.expect("starts");

    let proposed = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.propose",
        serde_json::json!({ "flow": {
            "name": "Morning",
            "nodes": {
                "at": { "type": "trigger", "trigger": { "type": "startup" } },
                "pause": { "type": "delay", "for": "5s" },
                "stop": { "type": "stop" }
            },
            "wires": [["at", "pause"], ["pause", "stop"]]
        }}),
    )
    .await
    .expect("answers");
    assert_eq!(proposed["ok"], true, "{proposed}");
    let layout = &proposed["flow"]["layout"];
    let x = |node: &str| layout[node][0].as_f64().expect("placed");
    assert!(x("at") < x("pause") && x("pause") < x("stop"), "{layout}");
    assert!(
        std::fs::read_dir(dir.path().join("flows"))
            .expect("flows")
            .next()
            .is_none(),
        "nothing was written"
    );
}

fn person(name: &str, entities: &[&str]) -> serde_json::Value {
    serde_json::json!({ "here": true, "name": name, "owner": false, "entities": entities })
}

fn leo() -> Caller {
    Caller {
        user: Some("leo".parse().expect("a user id")),
        owner: false,
    }
}

/// A flow in the hall: motion turns the light on.
fn leos_flow(id: &str, sensor: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": "Leo's light",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": sensor, "to": true } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT }
        },
        "wires": [["motion", "on"]]
    })
}

/// A regular user has flows of their own, and only what they can reach: someone else's flow is
/// no flow, what they cannot see is unknown to a flow of theirs, and a flow that stops being
/// theirs to run is turned off once, with the reason.
#[tokio::test]
async fn a_regular_user_has_their_own_flows_and_only_what_they_can_reach() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    std::fs::write(
        dir.path().join("flows/hallway_motion_light.json"),
        include_str!("../../../fixtures/types/flow/valid/hallway.json"),
    )
    .expect("wrote the flow");

    let people = People::default();
    people
        .lock()
        .expect("people")
        .insert("leo".into(), person("Leo", &[MOTION, LIGHT]));
    let (notes_tx, mut notes) = mpsc::unbounded_channel();
    let (core_end, engine_end) = tokio::io::duplex(1 << 20);
    let (calls_tx, _calls) = mpsc::unbounded_channel();
    tokio::spawn(fake_core_with(core_end, calls_tx, people.clone(), notes_tx));
    let (read, write) = tokio::io::split(engine_end);
    let (_, client, _incoming) = irori_protocol::engine::connect(read, write)
        .await
        .expect("connects");
    let store = Store::open(dir.path().join("flows"), dir.path().join("data"));
    let (mut service, _answers) = Service::start(client, store).await.expect("starts");

    // Leo is shown nothing of the home's. The owner is shown the home's.
    let list = rpc::handle(&mut service, &leo(), "flows.list", serde_json::json!({}))
        .await
        .expect("lists");
    assert_eq!(list["flows"], serde_json::json!([]), "{list}");
    let list = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.list",
        serde_json::json!({}),
    )
    .await
    .expect("lists");
    assert_eq!(list["flows"][0]["id"], "hallway_motion_light");

    // Somebody else's flow is no flow, to read, to change, to run, or to delete.
    for method in [
        "flows.get",
        "flow.brief",
        "flow.source",
        "flows.delete",
        "versions.list",
        "runs.list",
        "nearmiss.list",
        "tests.get",
    ] {
        let said = rpc::handle(
            &mut service,
            &leo(),
            method,
            serde_json::json!({ "id": "hallway_motion_light" }),
        )
        .await
        .expect_err(method);
        assert_eq!(said, "there is no flow `hallway_motion_light`", "{method}");
    }
    let missing = rpc::handle(
        &mut service,
        &leo(),
        "flows.get",
        serde_json::json!({ "id": "zq_nothing_here" }),
    )
    .await
    .expect_err("there is none");
    assert_eq!(
        missing.replace("zq_nothing_here", "ID"),
        "there is no flow `ID`",
        "a flow of someone else's answers as one that was never there"
    );
    let overwritten = rpc::handle(
        &mut service,
        &leo(),
        "flows.save",
        serde_json::json!({ "flow": leos_flow("hallway_motion_light", MOTION) }),
    )
    .await
    .expect_err("not his to write over");
    assert!(overwritten.contains("already exists"), "{overwritten}");
    assert!(
        service
            .store
            .flow(&"hallway_motion_light".parse().expect("id"))
            .is_some_and(|flow| flow.owner.is_none())
    );

    // His own: saved, his, and armed because he has both the sensor and the light.
    let saved = rpc::handle(
        &mut service,
        &leo(),
        "flows.save",
        serde_json::json!({ "flow": leos_flow("hall_light", MOTION) }),
    )
    .await
    .expect("saves");
    assert_eq!(saved["problems"], serde_json::json!([]), "{saved}");
    let list = rpc::handle(&mut service, &leo(), "flows.list", serde_json::json!({}))
        .await
        .expect("lists");
    assert_eq!(list["flows"][0]["id"], "hall_light", "{list}");
    assert_eq!(list["flows"][0]["state"], "armed", "{list}");
    assert_eq!(list["flows"].as_array().map(Vec::len), Some(1), "{list}");
    // The page cannot say whose it is: Leo naming someone else as the owner is not heard.
    let mut forged = leos_flow("hall_light_2", MOTION);
    forged["owner"] = serde_json::json!("nico");
    rpc::handle(
        &mut service,
        &leo(),
        "flows.save",
        serde_json::json!({ "flow": forged }),
    )
    .await
    .expect("saves");
    assert_eq!(
        service
            .store
            .flow(&"hall_light_2".parse().expect("id"))
            .and_then(|flow| flow.owner.as_ref().map(ToString::to_string))
            .as_deref(),
        Some("leo")
    );
    // The owner is told whose each is.
    let list = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.list",
        serde_json::json!({}),
    )
    .await
    .expect("lists");
    let whose: Vec<_> = list["flows"]
        .as_array()
        .expect("flows")
        .iter()
        .map(|flow| {
            (
                flow["id"].as_str().unwrap_or(""),
                flow["owner"]["name"].as_str(),
            )
        })
        .collect();
    assert!(whose.contains(&("hall_light", Some("Leo"))), "{whose:?}");
    assert!(whose.contains(&("hallway_motion_light", None)), "{whose:?}");

    // What he cannot see is unknown to a flow of his, and says no more than a missing one.
    let hidden = rpc::handle(
        &mut service,
        &leo(),
        "flows.validate",
        serde_json::json!({ "flow": leos_flow("probe", OCCUPANCY) }),
    )
    .await
    .expect("answers");
    let missing = rpc::handle(
        &mut service,
        &leo(),
        "flows.validate",
        serde_json::json!({ "flow": leos_flow("probe", "binary_sensor.zq_nothing_here") }),
    )
    .await
    .expect("answers");
    assert!(hidden.to_string().contains("no such entity"), "{hidden}");
    assert!(hidden.to_string().contains("in your rooms"), "{hidden}");
    assert_eq!(
        hidden.to_string().replace(OCCUPANCY, "ID"),
        missing
            .to_string()
            .replace("binary_sensor.zq_nothing_here", "ID"),
        "a hidden sensor is told as a missing one is"
    );
    // A draft that names it cannot read it either: a dry run is told nothing of it.
    let dry = rpc::handle(
        &mut service,
        &leo(),
        "test",
        serde_json::json!({
            "id": "probe",
            "dry": true,
            "trigger": "start",
            "flow": {
                "id": "probe",
                "name": "Probe",
                "nodes": {
                    "start": { "type": "trigger", "trigger": { "type": "startup" } },
                    "gate": { "type": "gate", "condition": { "type": "expr", "expr": "num('sensor.demo_luminosity_illuminance') < 30" } }
                },
                "wires": [["start", "gate"]]
            }
        }),
    )
    .await;
    let dry = dry.expect("a dry run of his own draft");
    assert!(
        dry.to_string().contains("no such entity") && !dry.to_string().contains("\"value\":8"),
        "a dry run read a sensor outside his rooms: {dry}"
    );

    // A draft that carries the id of a flow that is not his is not run as that flow's owner: it
    // would be read as the home, which sees everything.
    for method in ["test", "backtest"] {
        let taken = rpc::handle(
            &mut service,
            &leo(),
            method,
            serde_json::json!({
                "id": "probe",
                "dry": true,
                "trigger": "start",
                "flow": {
                    "id": "hallway_motion_light",
                    "name": "Probe",
                    "nodes": {
                        "start": { "type": "trigger", "trigger": { "type": "startup" } },
                        "gate": { "type": "gate", "condition": { "type": "expr", "expr": "num('sensor.demo_luminosity_illuminance') < 30" } }
                    },
                    "wires": [["start", "gate"]]
                }
            }),
        )
        .await
        .expect_err(method);
        assert!(taken.contains("already exists"), "{method}: {taken}");
    }

    // His motion sensor leaves his rooms: the flow is turned off, and the log is told once.
    people
        .lock()
        .expect("people")
        .insert("leo".into(), person("Leo", &[LIGHT]));
    assert!(service.incoming(Incoming::RegistryChanged).await);
    let list = rpc::handle(&mut service, &leo(), "flows.list", serde_json::json!({}))
        .await
        .expect("lists");
    // Both flows of his name that sensor: both are off now, not only unable to run.
    for flow in list["flows"].as_array().expect("flows") {
        assert_eq!(flow["state"], "disabled", "{list}");
        assert_eq!(flow["enabled"], false, "{list}");
    }
    let detail = rpc::handle(
        &mut service,
        &leo(),
        "flows.get",
        serde_json::json!({ "id": "hall_light" }),
    )
    .await
    .expect("his own flow");
    assert!(
        detail["problems"][0]["message"]
            .as_str()
            .is_some_and(|why| why.contains("no such entity") && why.contains("in your rooms")),
        "{detail}"
    );
    let mut told = Vec::new();
    while let Ok(note) = notes.try_recv() {
        told.push(note);
    }
    let for_hall_light: Vec<_> = told
        .iter()
        .filter(|(_, target, _)| target == "hall_light")
        .collect();
    assert_eq!(for_hall_light.len(), 1, "{told:?}");
    assert_eq!(for_hall_light[0].0, "flow_turned_off");
    // Nothing changed since, so nothing more is said.
    assert!(service.incoming(Incoming::RegistryChanged).await);
    assert!(notes.try_recv().is_err(), "said again with nothing new");

    // The sensor comes back to his rooms: the flow stays off. He turns it on when he wants it.
    people
        .lock()
        .expect("people")
        .insert("leo".into(), person("Leo", &[MOTION, LIGHT]));
    assert!(service.incoming(Incoming::RegistryChanged).await);
    let list = rpc::handle(&mut service, &leo(), "flows.list", serde_json::json!({}))
        .await
        .expect("lists");
    assert_eq!(list["flows"][0]["state"], "disabled", "{list}");
    assert_eq!(list["flows"][0]["problems"], 0, "{list}");
    rpc::handle(
        &mut service,
        &leo(),
        "flows.enable",
        serde_json::json!({ "id": "hall_light", "enabled": true }),
    )
    .await
    .expect("his to turn on");
    let list = rpc::handle(&mut service, &leo(), "flows.list", serde_json::json!({}))
        .await
        .expect("lists");
    assert_eq!(list["flows"][0]["state"], "armed", "{list}");

    // The core can't say where he stands: nothing is assumed of him, and nothing of his is
    // turned off either. It is checked when the core can say.
    people
        .lock()
        .expect("people")
        .insert("leo".into(), serde_json::json!({ "fails": true }));
    assert!(service.incoming(Incoming::RegistryChanged).await);
    let list = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.list",
        serde_json::json!({}),
    )
    .await
    .expect("lists");
    let hall = list["flows"]
        .as_array()
        .expect("flows")
        .iter()
        .find(|flow| flow["id"] == "hall_light")
        .expect("his flow");
    assert_eq!(
        hall["state"], "unarmed",
        "not armed on an old answer: {list}"
    );
    assert_eq!(
        hall["enabled"], true,
        "and not turned off for want of one: {list}"
    );
    let said = rpc::handle(&mut service, &leo(), "flows.list", serde_json::json!({}))
        .await
        .expect_err("he is told nothing he cannot be told");
    assert!(said.contains("could not be told"), "{said}");
    people
        .lock()
        .expect("people")
        .insert("leo".into(), person("Leo", &[LIGHT]));
    assert!(service.incoming(Incoming::RegistryChanged).await);
    while notes.try_recv().is_ok() {}

    // He is removed: his flows are kept, off, and the home's own.
    people
        .lock()
        .expect("people")
        .insert("leo".into(), serde_json::json!({ "here": false }));
    assert!(service.incoming(Incoming::RegistryChanged).await);
    let kept = service
        .store
        .flow(&"hall_light".parse().expect("id"))
        .cloned()
        .expect("still there");
    assert!(kept.owner.is_none() && !kept.enabled, "{kept:?}");
    let mut handed = Vec::new();
    while let Ok(note) = notes.try_recv() {
        handed.push(note);
    }
    assert!(
        handed
            .iter()
            .any(|(action, target, _)| action == "flow_handed_over" && target == "hall_light"),
        "{handed:?}"
    );
}

/// Starts the extension on `dir` with `people` as the core's answers to who can reach what.
async fn started_on(
    dir: &std::path::Path,
    people: &People,
) -> (Service, mpsc::UnboundedReceiver<(String, String, String)>) {
    let (notes_tx, notes) = mpsc::unbounded_channel();
    let (core_end, engine_end) = tokio::io::duplex(1 << 20);
    let (calls_tx, _calls) = mpsc::unbounded_channel();
    tokio::spawn(fake_core_with(core_end, calls_tx, people.clone(), notes_tx));
    let (read, write) = tokio::io::split(engine_end);
    let (_, client, _incoming) = irori_protocol::engine::connect(read, write)
        .await
        .expect("connects");
    let store = Store::open(dir.join("flows"), dir.join("data"));
    let (service, _answers) = Service::start(client, store).await.expect("starts");
    (service, notes)
}

/// What a deleted flow left behind, and a flow file that does not read, are not up for the
/// taking: a regular user can't find the old definition or what it read, can't tell the id from
/// one that never was, and can't save over it to become its owner.
#[tokio::test]
async fn a_regular_user_cannot_take_what_a_deleted_or_unreadable_flow_left() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    let people = People::default();
    people
        .lock()
        .expect("people")
        .insert("leo".into(), person("Leo", &[MOTION, LIGHT]));
    let (mut service, _notes) = started_on(dir.path(), &people).await;
    let owner = Caller::owner();

    // The home's own flow, saved and then deleted.
    let saved = rpc::handle(
        &mut service,
        &owner,
        "flows.save",
        serde_json::json!({ "flow": leos_flow("cellar_freezer_alarm", MOTION) }),
    )
    .await
    .expect("saves");
    let version = saved["version"].as_str().expect("a version").to_owned();
    rpc::handle(
        &mut service,
        &owner,
        "flows.delete",
        serde_json::json!({ "id": "cellar_freezer_alarm" }),
    )
    .await
    .expect("deletes");

    let ask = |method: &'static str, id: &str| serde_json::json!({ "method": method, "params": { "id": id, "version": version, "run_id": "r", "after": null } });
    for method in [
        "flows.get",
        "flow.brief",
        "flow.source",
        "versions.list",
        "versions.get",
        "versions.restore",
        "runs.list",
        "runs.get",
        "nearmiss.list",
        "tests.get",
        "tests.save",
        "live",
    ] {
        let params = ask(method, "cellar_freezer_alarm")["params"].clone();
        let gone = rpc::handle(&mut service, &leo(), method, params)
            .await
            .expect_err(method);
        let params = ask(method, "zq_never_was")["params"].clone();
        let never = rpc::handle(&mut service, &leo(), method, params)
            .await
            .expect_err(method);
        assert_eq!(
            gone.replace("cellar_freezer_alarm", "ID"),
            never.replace("zq_never_was", "ID"),
            "{method}: a deleted flow reads as one that never was"
        );
    }
    // Nor does he become its owner by saving over the name.
    let taken = rpc::handle(
        &mut service,
        &leo(),
        "flows.save",
        serde_json::json!({ "flow": leos_flow("cellar_freezer_alarm", MOTION) }),
    )
    .await
    .expect_err("not free");
    assert!(taken.contains("already exists"), "{taken}");
    assert!(
        service
            .store
            .flow(&"cellar_freezer_alarm".parse().expect("id"))
            .is_none()
    );
    // The home can still look back on it, and bring it back.
    let versions = rpc::handle(
        &mut service,
        &owner,
        "versions.list",
        serde_json::json!({ "id": "cellar_freezer_alarm" }),
    )
    .await
    .expect("the home's own look back");
    assert_eq!(versions.as_array().map(Vec::len), Some(1), "{versions}");

    // A file that does not read is not in the store, and its name is not free either.
    std::fs::write(dir.path().join("flows/broken_one.json"), "{ not json").expect("wrote");
    service.store.reload();
    assert!(
        service
            .store
            .flow(&"broken_one".parse().expect("id"))
            .is_none()
    );
    for method in ["flows.save", "flows.validate"] {
        let taken = rpc::handle(
            &mut service,
            &leo(),
            method,
            serde_json::json!({ "flow": leos_flow("broken_one", MOTION) }),
        )
        .await
        .expect_err(method);
        assert!(taken.contains("already exists"), "{method}: {taken}");
    }
    // A name nothing has used is free, and a dry run of a draft that is not saved yet works.
    rpc::handle(
        &mut service,
        &leo(),
        "flows.save",
        serde_json::json!({ "flow": leos_flow("hall_light", MOTION) }),
    )
    .await
    .expect("a free name");
}

/// A flow whose owner lost its room while Irori was stopped is found out at start-up and turned
/// off, once; one whose owner the core can't answer for is left as it is until it can.
#[tokio::test]
async fn a_change_made_while_stopped_turns_the_flow_off_at_start() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    for (id, owner) in [("hall_light", "leo"), ("porch_light", "mia")] {
        let mut flow = leos_flow(id, MOTION);
        flow["owner"] = serde_json::json!(owner);
        flow["enabled"] = serde_json::json!(true);
        std::fs::write(
            dir.path().join(format!("flows/{id}.json")),
            serde_json::to_string(&flow).expect("json"),
        )
        .expect("wrote");
    }
    let people = People::default();
    // Leo has the light and lost the sensor; the core can't say anything of Mia.
    people
        .lock()
        .expect("people")
        .insert("leo".into(), person("Leo", &[LIGHT]));
    people
        .lock()
        .expect("people")
        .insert("mia".into(), serde_json::json!({ "fails": true }));
    let (mut service, mut notes) = started_on(dir.path(), &people).await;
    let list = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.list",
        serde_json::json!({}),
    )
    .await
    .expect("lists");
    let find = |id: &str| {
        list["flows"]
            .as_array()
            .expect("flows")
            .iter()
            .find(|flow| flow["id"] == id)
            .cloned()
            .expect("there")
    };
    assert_eq!(find("hall_light")["enabled"], false, "{list}");
    assert_eq!(find("porch_light")["enabled"], true, "{list}");
    // The note goes to the core as a message of its own, which gets there a moment after.
    let mut told = Vec::new();
    if let Ok(Some(note)) =
        tokio::time::timeout(std::time::Duration::from_secs(2), notes.recv()).await
    {
        told.push(note);
    }
    while let Ok(note) = notes.try_recv() {
        told.push(note);
    }
    assert_eq!(
        told.iter()
            .filter(|(action, target, _)| action == "flow_turned_off" && target == "hall_light")
            .count(),
        1,
        "{told:?}"
    );
    assert!(
        !told.iter().any(|(_, target, _)| target == "porch_light"),
        "{told:?}"
    );
}

async fn list_as_owner(service: &mut Service) -> serde_json::Value {
    rpc::handle(
        service,
        &Caller::owner(),
        "flows.list",
        serde_json::json!({}),
    )
    .await
    .expect("lists")
}

/// The list says whose flows these are only in a home Home Assistant's devices came into: a home
/// without it is answered exactly as before, with nothing added.
#[tokio::test]
async fn the_list_says_so_only_in_a_home_with_home_assistant() {
    let dir = tempfile::tempdir().expect("a directory");
    let (mut service, _notes) = started_on(dir.path(), &People::default()).await;
    let native = list_as_owner(&mut service).await;
    assert!(native.get("home_assistant").is_none(), "{native}");

    let mut bridged = entity("light.lamp", Capabilities::Light(Default::default()));
    bridged.protocol = "homeassistant".parse().expect("valid");
    service
        .registry
        .entities
        .insert(bridged.id.clone(), bridged);
    let listed = list_as_owner(&mut service).await;
    assert_eq!(listed["home_assistant"], true, "{listed}");
}

/// A core in a home Home Assistant's devices came into: its light and motion sensor came through
/// the Home Assistant extension. It plays that extension too, answering the engine's two
/// questions about Home Assistant's automations, and passes on what the test sends the engine
/// (`to_engine`) and the engine's answers to it (`answers`).
async fn home_assistant_core(
    stream: tokio::io::DuplexStream,
    mut to_engine: mpsc::UnboundedReceiver<ToExt>,
    answers: mpsc::UnboundedSender<FromExt>,
    asked: mpsc::UnboundedSender<String>,
) {
    let (read, mut write) = tokio::io::split(stream);
    let bridged = |name: &str, unique: &str, capabilities: Capabilities| {
        let mut entity = entity(name, capabilities);
        entity.protocol = "homeassistant".parse().expect("valid");
        entity.unique_id = UniqueId::try_from(unique).expect("valid");
        entity
    };
    let entities = vec![
        bridged(
            LIGHT,
            "r-hall-light",
            Capabilities::Light(LightCapabilities {
                brightness: true,
                color_temp_kelvin: None,
                rgb: false,
            }),
        ),
        bridged(
            MOTION,
            "r-hall-motion",
            Capabilities::BinarySensor(BinarySensorCapabilities { device_class: None }),
        ),
    ];
    let list = serde_json::json!({
        "automations": [
            { "entity_id": "automation.hall_light", "name": "Hall light", "on": true, "id": "1700000000001" },
            { "entity_id": "automation.morning", "name": "Morning", "on": true, "id": "1700000000002" },
        ],
        "scripts": [
            { "entity_id": "script.if_moving", "name": "If moving", "on": false, "id": "if_moving" },
        ],
        "entities": { "light.hall_ceiling": "r-hall-light", "binary_sensor.hall_motion": "r-hall-motion" },
    });
    let scripts = serde_json::json!({
        "sequence": [
            { "condition": "state", "entity_id": "binary_sensor.hall_motion", "state": "on" },
            { "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } },
        ],
    });
    let setup = serde_json::json!({
        "id": "1700000000001",
        "alias": "Hall light",
        "triggers": [{ "trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on" }],
        "actions": [{ "action": "light.turn_on", "target": { "entity_id": "light.hall_ceiling" } }],
    });
    let runs = serde_json::json!({
        "alias": "Morning",
        "triggers": [{ "trigger": "homeassistant", "event": "start" }],
        "actions": [{ "action": "script.if_moving" }],
    });
    let send = |message: &ToExt| {
        let mut text = serde_json::to_string(message).expect("serializes");
        text.push('\n');
        text
    };
    write
        .write_all(b"{\"type\":\"hello\",\"settings\":{}}\n")
        .await
        .expect("hello");
    let mut lines = tokio::io::BufReader::new(read).lines();
    loop {
        let line = tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => line,
                _ => return,
            },
            Some(message) = to_engine.recv() => {
                write.write_all(send(&message).as_bytes()).await.expect("write");
                continue;
            }
        };
        let message: FromExt = serde_json::from_str(&line).expect("a message");
        let (id, value) = match &message {
            FromExt::GetRegistry { id } => (
                *id,
                serde_json::json!({ "entities": entities, "timezone": false, "location": false }),
            ),
            FromExt::GetStates { id } => (*id, serde_json::json!([])),
            FromExt::AskExtension {
                id,
                extension,
                method,
                params,
            } => {
                assert_eq!(extension.as_str(), "homeassistant");
                let _ = asked.send(method.clone());
                match method.as_str() {
                    "automations.list" => (*id, list.clone()),
                    "automation.setup" if params["id"] == "1700000000002" => (*id, runs.clone()),
                    "automation.setup" => (*id, setup.clone()),
                    "script.setup" => (*id, scripts.clone()),
                    "twins.list" => (*id, serde_json::json!([])),
                    other => panic!("asked `{other}`"),
                }
            }
            FromExt::AppAnswer { .. } => {
                let _ = answers.send(message);
                continue;
            }
            FromExt::Subscribe { id, .. }
            | FromExt::GetHistory { id, .. }
            | FromExt::CallService { id, .. } => (*id, serde_json::Value::Null),
            _ => continue,
        };
        let reply = ToExt::Answer {
            id,
            value: Some(value),
            error: None,
        };
        write
            .write_all(send(&reply).as_bytes())
            .await
            .expect("write");
    }
}

/// Bringing a Home Assistant automation over, from the page's request to the flow on disk
/// (issue #198): only the owner may, it arrives switched off and remembering its twin, a second
/// time answers `already` and makes nothing, and the twin survives the page saving the flow and
/// a suggestion leaving it out.
#[tokio::test]
async fn a_home_assistant_automation_is_brought_over_once_and_keeps_its_twin() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    let (core_end, engine_end) = tokio::io::duplex(1 << 20);
    let (to_engine, to_engine_rx) = mpsc::unbounded_channel();
    let (answers_tx, mut answers) = mpsc::unbounded_channel();
    let (asked_tx, mut asked) = mpsc::unbounded_channel();
    tokio::spawn(home_assistant_core(
        core_end,
        to_engine_rx,
        answers_tx,
        asked_tx,
    ));
    let (read, write) = tokio::io::split(engine_end);
    let (_, client, mut incoming) = irori_protocol::engine::connect(read, write)
        .await
        .expect("connects");
    let store = Store::open(dir.path().join("flows"), dir.path().join("data"));
    let (mut service, _answers) = Service::start(client, store).await.expect("starts");

    // The page asks; the request reaches the service as its loop would hand it over.
    let mut ask =
        async |service: &mut Service, id: u64, caller: Caller, method: &str| -> serde_json::Value {
            to_engine
                .send(ToExt::AppRequest {
                    id,
                    method: method.into(),
                    params: serde_json::json!({ "entity_id": "automation.hall_light" }),
                    caller: Some(caller.clone()),
                    from: None,
                })
                .expect("sent");
            let request = incoming.recv().await.expect("the request");
            assert!(service.incoming(request).await);
            if caller.owner {
                assert!(
                    service.finish_one_fetched().await,
                    "Home Assistant answered"
                );
            }
            match answers.recv().await.expect("an answer") {
                FromExt::AppAnswer {
                    id: answered,
                    value,
                    error,
                } => {
                    assert_eq!(answered, id);
                    match error {
                        Some(error) => serde_json::json!({ "error": error }),
                        None => value.unwrap_or_default(),
                    }
                }
                other => panic!("answered with {other:?}"),
            }
        };

    // Someone who isn't the owner is turned away, and Home Assistant isn't asked.
    const BRING: &str = "home_assistant.bring_over";
    const CHECK: &str = "home_assistant.check";
    let refused = ask(&mut service, 1, leo(), BRING).await;
    assert!(
        refused["error"].as_str().unwrap_or("").contains("owner"),
        "{refused}"
    );
    assert!(
        asked.try_recv().is_err(),
        "nothing was asked of Home Assistant"
    );

    // A check reads it as bringing over would, and writes nothing.
    let checked = ask(&mut service, 10, Caller::owner(), CHECK).await;
    assert_eq!(
        checked,
        serde_json::json!({
            "entity_id": "automation.hall_light",
            "status": "ready",
            "reasons": [],
            "entities": [
                { "home_assistant": "binary_sensor.hall_motion", "match": "matched", "entity": MOTION },
                { "home_assistant": "light.hall_ceiling", "match": "matched", "entity": LIGHT },
            ],
        })
    );
    // The list is asked for once and used again for a moment; the setup is read each time.
    assert_eq!(asked.recv().await.as_deref(), Some("automations.list"));
    assert_eq!(asked.recv().await.as_deref(), Some("automation.setup"));
    assert_eq!(
        std::fs::read_dir(dir.path().join("flows"))
            .expect("the flows")
            .count(),
        0,
        "a check writes nothing"
    );
    let refused = ask(&mut service, 11, leo(), CHECK).await;
    assert!(
        refused["error"].as_str().unwrap_or("").contains("owner"),
        "{refused}"
    );

    let made = ask(&mut service, 2, Caller::owner(), BRING).await;
    assert_eq!(made, serde_json::json!({ "flow": "hall_light" }));
    assert_eq!(asked.recv().await.as_deref(), Some("automation.setup"));
    // Checked again, it says it was added.
    let checked = ask(&mut service, 12, Caller::owner(), CHECK).await;
    assert_eq!(checked["status"], "added", "{checked}");
    assert_eq!(checked["flow"], "hall_light", "{checked}");
    assert_eq!(asked.recv().await.as_deref(), Some("automation.setup"));
    let flow = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.get",
        serde_json::json!({ "id": "hall_light" }),
    )
    .await
    .expect("the flow");
    let flow = &flow["flow"];
    assert_eq!(flow["enabled"], false, "{flow}");
    assert_eq!(
        flow["home_assistant"],
        serde_json::json!({ "entity_id": "automation.hall_light", "id": "1700000000001" })
    );

    // A second time makes nothing.
    let again = ask(&mut service, 3, Caller::owner(), BRING).await;
    assert_eq!(
        again,
        serde_json::json!({ "flow": "hall_light", "already": true })
    );
    assert_eq!(
        std::fs::read_dir(dir.path().join("flows"))
            .expect("the flows")
            .count(),
        1,
        "one flow on disk"
    );

    // The page saves the flow without saying where it came from: the twin is kept.
    let mut edited = flow.clone();
    edited
        .as_object_mut()
        .expect("an object")
        .remove("home_assistant");
    edited["name"] = serde_json::json!("Hall light, from Irori");
    rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.save",
        serde_json::json!({ "flow": edited }),
    )
    .await
    .expect("saves");
    // A suggestion naming a twin of its own isn't taken: the one kept stays.
    let mut suggested = edited.clone();
    suggested["home_assistant"] = serde_json::json!({ "entity_id": "automation.other", "id": "9" });
    let proposed = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.propose",
        serde_json::json!({ "id": "hall_light", "flow": suggested }),
    )
    .await
    .expect("a suggestion");
    assert_eq!(
        proposed["flow"]["home_assistant"]["entity_id"], "automation.hall_light",
        "{proposed}"
    );
    let kept = rpc::handle(
        &mut service,
        &Caller::owner(),
        "flows.get",
        serde_json::json!({ "id": "hall_light" }),
    )
    .await
    .expect("the flow");
    assert_eq!(kept["flow"]["name"], "Hall light, from Irori");
    assert_eq!(
        kept["flow"]["home_assistant"]["entity_id"],
        "automation.hall_light"
    );
}

/// An automation that runs a script comes over with it (issue #149): both flows are written, a
/// check beforehand writes neither, and the script's own flow turns on and off like any other,
/// with nothing asked of Home Assistant.
#[tokio::test]
async fn a_script_is_brought_over_with_the_automation_that_runs_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    let (core_end, engine_end) = tokio::io::duplex(1 << 20);
    let (to_engine, to_engine_rx) = mpsc::unbounded_channel();
    let (answers_tx, mut answers) = mpsc::unbounded_channel();
    let (asked_tx, mut asked) = mpsc::unbounded_channel();
    tokio::spawn(home_assistant_core(
        core_end,
        to_engine_rx,
        answers_tx,
        asked_tx,
    ));
    let (read, write) = tokio::io::split(engine_end);
    let (_, client, mut incoming) = irori_protocol::engine::connect(read, write)
        .await
        .expect("connects");
    let store = Store::open(dir.path().join("flows"), dir.path().join("data"));
    let (mut service, _answers) = Service::start(client, store).await.expect("starts");
    let mut ask = async |service: &mut Service, method: &str, entity_id: &str| {
        to_engine
            .send(ToExt::AppRequest {
                id: 1,
                method: format!("home_assistant.{method}"),
                params: serde_json::json!({ "entity_id": entity_id }),
                caller: Some(Caller::owner()),
                from: None,
            })
            .expect("sent");
        let request = incoming.recv().await.expect("the request");
        assert!(service.incoming(request).await);
        assert!(service.finish_one_fetched().await, "it answered");
        match answers.recv().await.expect("an answer") {
            FromExt::AppAnswer {
                value, error: None, ..
            } => value.unwrap_or_default(),
            other => panic!("answered with {other:?}"),
        }
    };
    let written = || {
        std::fs::read_dir(dir.path().join("flows"))
            .expect("the flows")
            .count()
    };

    let listed = ask(&mut service, "automations", "").await;
    assert_eq!(
        listed["scripts"],
        serde_json::json!([
            { "entity_id": "script.if_moving", "name": "If moving", "on": false, "readable": true },
        ])
    );
    let checked = ask(&mut service, "check", "automation.morning").await;
    assert_eq!(checked["status"], "ready", "{checked}");
    assert_eq!(
        checked["entities"],
        serde_json::json!([
            { "home_assistant": "binary_sensor.hall_motion", "match": "matched", "entity": MOTION },
            { "home_assistant": "light.hall_ceiling", "match": "matched", "entity": LIGHT },
            { "home_assistant": "script.if_moving", "match": "matched", "entity": "if_moving" },
        ])
    );
    assert_eq!(written(), 0, "a check writes nothing");

    // A flow's file is written before its version is kept: when that fails, neither stays.
    let versions = dir.path().join("data").join("versions");
    std::fs::create_dir_all(dir.path().join("data")).expect("mkdir");
    std::fs::write(&versions, "in the way").expect("written");
    let failed = ask(&mut service, "bring_over", "automation.morning").await;
    assert!(failed["untranslatable"][0].is_string(), "{failed}");
    assert_eq!(written(), 0, "nothing is left behind");
    std::fs::remove_file(&versions).expect("removed");

    let made = ask(&mut service, "bring_over", "automation.morning").await;
    assert_eq!(
        made,
        serde_json::json!({ "flow": "morning", "scripts": ["if_moving"] })
    );
    assert_eq!(written(), 2);
    let flow = |id: &str| service.store.flow(&id.parse().expect("an id")).cloned();
    let (morning, script) = (flow("morning").expect("it"), flow("if_moving").expect("it"));
    assert!(!morning.enabled && script.enabled);
    let again = ask(&mut service, "bring_over", "script.if_moving").await;
    assert_eq!(
        again,
        serde_json::json!({ "flow": "if_moving", "already": true })
    );

    while asked.try_recv().is_ok() {}
    for enabled in [false, true] {
        rpc::handle(
            &mut service,
            &Caller::owner(),
            "flows.enable",
            serde_json::json!({ "id": "if_moving", "enabled": enabled }),
        )
        .await
        .expect("switches");
    }
    assert!(asked.try_recv().is_err(), "Home Assistant was not asked");
}

/// Access codes from `secrets.toml` must be loaded before `Service::start_with_codes` resumes
/// waiting runs or fires startup triggers, so neither kind of call fails looking up its code.
#[tokio::test]
async fn codes_are_in_place_before_startup_and_resumed_calls_run() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    let resumed_flow = serde_json::json!({
        "id": "unlock_when_clear",
        "name": "Unlock when motion clears",
        "enabled": true,
        "mode": "single",
        "nodes": {
            "moved": {
                "type": "trigger",
                "trigger": { "type": "state", "entity": MOTION, "to": true }
            },
            "clear": {
                "type": "wait",
                "until": { "type": "state", "entity": MOTION, "is": false },
                "timeout": "10m"
            },
            "unlock": {
                "type": "call",
                "service": "lock.unlock",
                "entity": LOCK,
                "data": { "code": { "secret": "side_door" } }
            }
        },
        "wires": [
            ["moved", "clear"],
            ["clear:matched", "unlock"]
        ]
    });
    std::fs::write(
        dir.path().join("flows/unlock_when_clear.json"),
        serde_json::to_string_pretty(&resumed_flow).expect("json"),
    )
    .expect("wrote resumed flow");

    let start = |codes: BTreeMap<String, String>| async {
        let (core_end, engine_end) = tokio::io::duplex(1 << 20);
        let (calls_tx, calls) = mpsc::unbounded_channel();
        tokio::spawn(fake_core(core_end, calls_tx));
        let (read, write) = tokio::io::split(engine_end);
        let (_, client, _incoming) = irori_protocol::engine::connect(read, write)
            .await
            .expect("connects");
        let store = Store::open(dir.path().join("flows"), dir.path().join("data"));
        assert!(store.problems().is_empty(), "{:?}", store.problems());
        let (service, answers) = Service::start_with_codes(client, store, codes)
            .await
            .expect("starts");
        (service, answers, calls)
    };

    // First start: put `unlock_when_clear` into its waiting state on disk, then stop.
    let (mut first, _answers, _calls) = start(BTreeMap::new()).await;
    let mut moved = binary(MOTION, true);
    moved.last_updated =
        Timestamp::from_jiff(stamp().as_jiff() + jiff::SignedDuration::from_secs(1));
    moved.last_changed = moved.last_updated;
    assert!(
        first
            .incoming(Incoming::StateChanged {
                entity_id: id(MOTION),
                old_state: Some(Box::new(binary(MOTION, false))),
                new_state: Box::new(moved),
            })
            .await
    );
    assert_eq!(first.engine.active(None).len(), 1);
    drop(first);

    // Add a startup-triggered flow too, then restart with both codes supplied up front.
    // `home()` reports `MOTION` as off, so the resumed run's wait is met immediately on start.
    let startup_flow = serde_json::json!({
        "id": "unlock_on_start",
        "name": "Unlock on start",
        "enabled": true,
        "mode": "single",
        "nodes": {
            "boot": { "type": "trigger", "trigger": { "type": "startup" } },
            "unlock": {
                "type": "call",
                "service": "lock.unlock",
                "entity": LOCK,
                "data": { "code": { "secret": "front_door" } }
            }
        },
        "wires": [["boot", "unlock"]]
    });
    std::fs::write(
        dir.path().join("flows/unlock_on_start.json"),
        serde_json::to_string_pretty(&startup_flow).expect("json"),
    )
    .expect("wrote startup flow");

    // Not digits: the times and ids in a saved run can contain any four of those by chance.
    let codes = BTreeMap::from([
        ("front_door".to_owned(), "front-code".to_owned()),
        ("side_door".to_owned(), "side-code".to_owned()),
    ]);
    let (mut service, mut answers, mut calls) = start(codes).await;

    // Both calls must have been dispatched during `Service::start_with_codes` with resolved codes.
    let mut sent_codes = std::collections::BTreeSet::new();
    for _ in 0..2 {
        match calls.recv().await.expect("call dispatched during start") {
            FromExt::CallService {
                entity_id,
                command,
                data,
                ..
            } => {
                assert_eq!(entity_id, id(LOCK));
                assert_eq!(command, "unlock");
                let code = data
                    .as_ref()
                    .and_then(|d| d.get("code"))
                    .and_then(serde_json::Value::as_str)
                    .expect("resolved code on the wire")
                    .to_owned();
                sent_codes.insert(code);
            }
            other => panic!("unexpected message: {other:?}"),
        }
    }
    assert_eq!(
        sent_codes,
        std::collections::BTreeSet::from(["front-code".to_owned(), "side-code".to_owned()])
    );

    // Finish both calls and verify neither code ever hits disk in traces or running state.
    for _ in 0..2 {
        let (call_id, result) = answers.recv().await.expect("call answer");
        service
            .engine
            .call_finished(call_id, result, irori_engine_automations::now());
        service.apply_effects();
    }
    for flow_id in ["unlock_on_start", "unlock_when_clear"] {
        let runs = service.store.runs(&flow_id.parse().expect("valid flow id"));
        assert_eq!(runs.len(), 1, "{flow_id} recorded one run");
        let saved = serde_json::to_string(&runs).expect("json");
        assert!(
            !saved.contains("front-code"),
            "{flow_id} leaked front_door code"
        );
        assert!(
            !saved.contains("side-code"),
            "{flow_id} leaked side_door code"
        );
    }
}

/// A callable flow: turns the hall light on, at `level`.
fn glow(id: &str, owner: Option<&str>) -> serde_json::Value {
    let mut flow = serde_json::json!({
        "id": id,
        "name": "Glow",
        "callable": { "inputs": { "level": "number" } },
        "nodes": {
            "called": { "type": "trigger", "trigger": { "type": "called" } },
            "on": { "type": "call", "service": "light.turn_on", "entity": LIGHT,
                    "data": { "brightness_pct": { "expr": "var('level')" } } }
        },
        "wires": [["called", "on"]]
    });
    if let Some(owner) = owner {
        flow["owner"] = owner.into();
    }
    flow
}

/// Motion runs `target` at 30.
fn runs(id: &str, target: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": "Runs a flow",
        "nodes": {
            "motion": { "type": "trigger", "trigger": { "type": "state", "entity": MOTION, "to": true } },
            "glow": { "type": "run", "flow": target, "inputs": { "level": 30 } }
        },
        "wires": [["motion", "glow"]]
    })
}

async fn errors_of(service: &mut Service, who: &Caller, flow: serde_json::Value) -> Vec<String> {
    let problems = rpc::handle(
        service,
        who,
        "flows.validate",
        serde_json::json!({ "flow": flow }),
    )
    .await
    .expect("checks");
    problems
        .as_array()
        .expect("a list")
        .iter()
        .filter(|p| p["severity"] == "error")
        .map(|p| p["message"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// A person's flow runs only their own flows: the home's reads as no flow at all, exactly as
/// one that was never there. The home's flow runs anyone's. A called flow is checked as its own
/// owner, and a dry run of its caller runs it dry too.
#[tokio::test]
async fn a_person_runs_only_their_own_flows_and_a_dry_run_runs_the_called_flow_too() {
    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    for (id, owner) in [("glow", None), ("leos_glow", Some("leo"))] {
        std::fs::write(
            dir.path().join(format!("flows/{id}.json")),
            glow(id, owner).to_string(),
        )
        .expect("wrote the flow");
    }
    let people = People::default();
    people
        .lock()
        .expect("people")
        .insert("leo".into(), person("Leo", &[MOTION, LIGHT]));
    let (mut service, _notes) = started_on(dir.path(), &people).await;

    let homes = errors_of(&mut service, &leo(), runs("mine", "glow")).await;
    let nowhere = errors_of(&mut service, &leo(), runs("mine", "zq_nothing")).await;
    assert_eq!(homes, ["there is no flow `glow` to run"]);
    assert_eq!(
        nowhere
            .iter()
            .map(|e| e.replace("zq_nothing", "glow"))
            .collect::<Vec<_>>(),
        homes,
        "the home's flow reads as one that isn't there"
    );
    assert!(
        errors_of(&mut service, &leo(), runs("mine", "leos_glow"))
            .await
            .is_empty()
    );
    let owner = Caller::owner();
    assert!(
        errors_of(&mut service, &owner, runs("hall", "leos_glow"))
            .await
            .is_empty(),
        "the home's flow runs a person's"
    );

    // Leo can't reach the light any more: his callable flow can't run, and so neither can the
    // home's flow that runs it.
    people
        .lock()
        .expect("people")
        .insert("leo".into(), person("Leo", &[MOTION]));
    service.refresh_people().await;
    let errors = errors_of(&mut service, &owner, runs("hall", "leos_glow")).await;
    assert!(
        errors
            .iter()
            .any(|e| e.starts_with("`leos_glow` can't run: on: ")),
        "{errors:?}"
    );

    // A dry run of the home's caller runs `glow` dry, inside its step.
    let record = rpc::handle(
        &mut service,
        &owner,
        "test",
        serde_json::json!({ "id": "hall", "trigger": "motion", "dry": true, "flow": runs("hall", "glow") }),
    )
    .await
    .expect("a dry run");
    let called = &record["steps"][1]["called"][0];
    assert_eq!(called["flow_id"], "glow");
    assert_eq!(called["inputs"], serde_json::json!({ "level": 30 }));
    assert_eq!(called["steps"][1]["call"]["simulated"], true);
    assert_eq!(called["steps"][1]["call"]["data"]["brightness_pct"], 30);

    // And the callable flow fired by hand takes its inputs.
    let record = rpc::handle(
        &mut service,
        &owner,
        "test",
        serde_json::json!({ "id": "glow", "trigger": "called", "dry": true, "inputs": { "level": 12 } }),
    )
    .await
    .expect("a dry run");
    assert_eq!(record["steps"][1]["call"]["data"]["brightness_pct"], 12);
}
