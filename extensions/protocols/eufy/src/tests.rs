//! The extension's loop against a script played by the test, and, at the end, against the real
//! script with the stand-in library.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_cloud::Secret;
use irori_protocol::Filled;
use irori_protocol::host::{self, Reports};
use irori_protocol::{
    AvailabilityTarget, Health, IncomingAction, IncomingCall, LiveChunk, ProtocolError,
    ServiceError,
};
use irori_types::{
    Availability, BinarySensorState, CameraStatus, Context, ContextId, DeviceDescription,
    LiveQuality, Origin, SelectOption, SelectState, Service, ServiceCall, State, UniqueId,
    Unmodeled,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::link::{Link, Message, Request};
use crate::settings::Account;
use crate::{Ended, Timing, drive};

const PORCH: &str = "T8134FAKE000000A1";
const GARDEN: &str = "T8134FAKE000000A2";
const WALL: &str = "T81A0FAKE000000A3";

const FAST: Timing = Timing {
    sign_in_gap: Duration::from_secs(900),
    hold: Duration::from_millis(150),
    events_away: Duration::from_millis(100),
    read_again: Duration::from_millis(50),
    now: || 1_798_200_000,
};
const LIMIT: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
struct Log {
    health: Vec<Health>,
    actions: Vec<String>,
    devices: Vec<DeviceDescription>,
    entities: Vec<UniqueId>,
    removed: Vec<UniqueId>,
    availability: Vec<(AvailabilityTarget, Availability)>,
    unmodeled: Vec<Unmodeled>,
    stored: BTreeMap<String, Value>,
}

struct World {
    calls: mpsc::Sender<IncomingCall>,
    actions: mpsc::Sender<IncomingAction>,
    reports: Reports,
    log: Arc<Mutex<Log>>,
    states: Vec<(String, Option<State>)>,
    stop: watch::Sender<bool>,
    drive: tokio::task::JoinHandle<Result<Ended, ProtocolError>>,
}

/// The test's end of the link: what the extension asked, and what the script says.
struct Script {
    asked: mpsc::UnboundedReceiver<Request>,
    say: mpsc::Sender<Message>,
}

fn account() -> Account {
    Account {
        email: "cam@example.com".into(),
        password: Secret::from("hunter2".to_owned()),
        country: "JP".into(),
    }
}

/// Runs the loop on `link`, with `stored` from an earlier run.
fn run(
    link: Link,
    account: Account,
    limit: Duration,
    stored: BTreeMap<String, Value>,
    data: &Path,
) -> World {
    run_with(link, account, limit, stored, data, FAST)
}

fn run_with(
    mut link: Link,
    account: Account,
    limit: Duration,
    stored: BTreeMap<String, Value>,
    data: &Path,
    timing: Timing,
) -> World {
    let (ctx, host) = host::connect();
    let log = Arc::new(Mutex::new(Log {
        stored,
        ..Log::default()
    }));
    let recorded = Arc::clone(&log);
    let mut ops = host.ops;
    tokio::spawn(async move {
        while let Some(op) = ops.recv().await {
            let mut log = recorded.lock().expect("log");
            match op {
                host::Op::DescribeDevice(device, reply) => {
                    log.devices.push(device);
                    let _ = reply.send(Ok(()));
                }
                host::Op::DescribeEntity(entity, reply) => {
                    log.entities.push(entity.unique_id);
                    let _ = reply.send(Ok(()));
                }
                host::Op::SetAvailability(target, availability, reply) => {
                    log.availability.push((target, availability));
                    let _ = reply.send(Ok(()));
                }
                host::Op::SetHealth(health) => log.health.push(health),
                host::Op::RemoveDevice(id, reply) | host::Op::RemoveEntity(id, reply) => {
                    log.removed.push(id);
                    let _ = reply.send(Ok(()));
                }
                host::Op::SetUnmodeled(unmodeled) => log.unmodeled = unmodeled,
                host::Op::SetAvailableActions(actions) => log.actions = actions,
                host::Op::Load(key, reply) => {
                    let _ = reply.send(Ok(log.stored.get(&key).cloned()));
                }
                host::Op::Store(key, value, reply) => {
                    match value {
                        Some(value) => log.stored.insert(key, value),
                        None => log.stored.remove(&key),
                    };
                    let _ = reply.send(Ok(()));
                }
                _ => {}
            }
        }
    });
    let data = data.to_owned();
    let drive =
        tokio::spawn(async move { drive(&account, limit, data, ctx, &mut link, timing).await });
    World {
        calls: host.calls,
        actions: host.actions,
        reports: host.reports,
        log,
        states: Vec::new(),
        stop: host.stop,
        drive,
    }
}

fn world_with(limit: Duration, stored: BTreeMap<String, Value>) -> (World, Script) {
    let (link, asked, say) = Link::to_test();
    let world = run(link, account(), limit, stored, Path::new("/nowhere"));
    (world, Script { asked, say })
}

/// One that is signed in, with its cameras listed.
async fn signed_in(limit: Duration) -> (World, Script) {
    let (mut world, mut script) = world_with(limit, BTreeMap::new());
    script.sign_in().await;
    script.list().await;
    world.state(PORCH, "guard_mode", |_| true).await;
    world.running().await;
    (world, script)
}

impl Script {
    async fn next(&mut self) -> Request {
        tokio::time::timeout(Duration::from_secs(5), self.asked.recv())
            .await
            .expect("a request in time")
            .expect("the loop runs")
    }

    async fn nothing(&mut self) {
        let asked = tokio::time::timeout(Duration::from_millis(100), self.asked.recv()).await;
        assert!(asked.is_err(), "asked {asked:?}");
    }

    async fn say(&self, message: Value) {
        let message = serde_json::from_value(message).expect("a message");
        self.say.send(message).await.expect("the loop runs");
    }

    async fn sign_in(&mut self) {
        assert!(matches!(self.next().await, Request::Start { .. }));
        self.say(json!({ "type": "ready", "signed_in": false }))
            .await;
        assert_eq!(self.next().await, Request::Login);
        self.say(json!({ "type": "login", "status": "ok" })).await;
    }

    async fn list(&self) {
        self.say(json!({ "type": "devices", "devices": [porch(), {
            "sn": WALL, "name": "Side door", "model": "T81A0", "category": "eufy_security",
            "station": WALL, "guest": true, "capabilities": ["camera", "arming", "battery"],
            "events": ["motion"], "properties": { "battery": 97, "armingMode": 1 }
        }, {
            "sn": "T9999FAKE000000B1", "name": "Robot", "model": "T9999",
            "category": "eufy_home", "station": null, "capabilities": ["vacuum"]
        }] }))
        .await;
    }

    fn video(&self, stream: u32) -> Message {
        let clip = include_bytes!("../bridge/fake-sdk/big.h264");
        Message::Video(crate::link::Video {
            stream,
            key: true,
            codec: Some(crate::h26x::Codec::H264),
            width: 640,
            height: 360,
            at_ms: 0.0,
            data: clip.to_vec(),
        })
    }
}

fn porch() -> Value {
    json!({
        "sn": PORCH, "name": "Porch", "model": "T8134", "category": "eufy_security",
        "station": PORCH, "guest": false,
        "capabilities": ["camera", "arming", "battery", "motion"],
        "events": ["motion", "personDetected"],
        "properties": { "battery": 81, "armingMode": 1 }
    })
}

impl World {
    async fn until<T>(&self, what: &str, mut check: impl FnMut(&Log) -> Option<T>) -> T {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(found) = check(&self.log.lock().expect("log")) {
                return found;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "never saw {what}: {:?}",
                self.log.lock().expect("log").health
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn degraded(&self, containing: &str) {
        self.until(containing, |log| match log.health.last() {
            Some(Health::Degraded(why)) if why.contains(containing) => Some(()),
            _ => None,
        })
        .await;
    }

    async fn running(&self) {
        self.until("running", |log| {
            (log.health.last() == Some(&Health::Running)).then_some(())
        })
        .await;
    }

    fn collect(&mut self) {
        for report in self.reports.drain() {
            self.states
                .push((report.unique_id.as_str().to_owned(), report.state));
        }
    }

    /// Waits until the entity's latest state is one that `check` accepts.
    async fn state(&mut self, sn: &str, key: &str, check: impl Fn(&State) -> bool) {
        let id = format!("{sn}:{key}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            self.collect();
            let last = self.states.iter().rev().find(|(of, _)| *of == id);
            if let Some((_, Some(state))) = last
                && check(state)
            {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "{id} is {last:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until the entity's latest report says that its state is not known.
    async fn unknown(&mut self, sn: &str, key: &str) {
        let id = format!("{sn}:{key}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            self.collect();
            let last = self.states.iter().rev().find(|(of, _)| *of == id);
            if matches!(last, Some((_, None))) {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "{id} is {last:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn press(&self, action: &str, code: Option<&str>) -> Result<(), String> {
        let filled = Filled {
            way: code.map(|_| "code".into()),
            fields: code
                .map(|code| ("code".into(), code.into()))
                .into_iter()
                .collect(),
        };
        let (incoming, answer) = host::incoming_action_with(action.into(), filled);
        self.actions.send(incoming).await.expect("the loop runs");
        tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .expect("in time")
            .expect("answered")
    }

    async fn guard(
        &self,
        sn: &str,
        option: &str,
    ) -> tokio::sync::oneshot::Receiver<Result<(), ServiceError>> {
        let (incoming, answer) = host::incoming_call(ServiceCall {
            unique_id: UniqueId::try_from(format!("{sn}:guard_mode")).expect("an id"),
            service: Service::SelectSelectOption(SelectOption {
                option: option.into(),
            }),
            context: Context {
                id: ContextId::try_from("01K5B2Q9A1B2C3D4E5F6G7H8J9").expect("context"),
                parent_id: None,
                origin: Origin::System,
            },
        });
        self.calls.send(incoming).await.expect("the loop runs");
        answer
    }

    async fn watch(&self, sn: &str, accepts: &[&str]) -> mpsc::Receiver<LiveChunk> {
        let (incoming, chunks) = host::incoming_live(
            UniqueId::try_from(format!("{sn}:camera")).expect("an id"),
            LiveQuality::High,
            accepts.iter().map(|codec| (*codec).to_owned()).collect(),
        );
        self.actions.send(incoming).await.expect("the loop runs");
        chunks
    }
}

fn is_on(state: &State) -> bool {
    matches!(state, State::BinarySensor(BinarySensorState { on: true }))
}

fn is_off(state: &State) -> bool {
    matches!(state, State::BinarySensor(BinarySensorState { on: false }))
}

fn camera_is(status: CameraStatus) -> impl Fn(&State) -> bool {
    move |state| matches!(state, State::Camera(camera) if camera.state == status)
}

fn mode_is(option: &'static str) -> impl Fn(&State) -> bool {
    move |state| matches!(state, State::Select(SelectState { option: is }) if is == option)
}

/// The reason a stream ended with.
async fn end_of(chunks: &mut mpsc::Receiver<LiveChunk>) -> Option<String> {
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(5), chunks.recv())
            .await
            .expect("in time");
        match chunk {
            Some(LiveChunk::End { error }) => return error,
            Some(_) => {}
            None => panic!("ended without a word"),
        }
    }
}

#[tokio::test]
async fn cameras_are_listed_and_what_is_not_one_is_named() {
    let (world, _script) = signed_in(LIMIT).await;
    let log = world.log.lock().expect("log");
    let names: Vec<&str> = log.devices.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["Porch", "Side door"]);
    assert_eq!(log.unmodeled.len(), 1);
    assert!(log.actions.is_empty());
    assert_eq!(log.stored["devices"], json!([PORCH, WALL]));
    let stored = serde_json::to_string(&log.stored).expect("json");
    assert!(
        !stored.contains("hunter2") && !stored.contains("example.com"),
        "{stored}"
    );
}

#[tokio::test]
async fn a_stored_session_is_used_without_a_sign_in() {
    let (world, mut script) = world_with(LIMIT, BTreeMap::new());
    script.next().await;
    script
        .say(json!({ "type": "ready", "signed_in": true }))
        .await;
    assert_eq!(script.next().await, Request::Resume);
    script.say(json!({ "type": "login", "status": "ok" })).await;
    script.list().await;
    world.running().await;
    let stored = world.log.lock().expect("log").stored["sign_ins"].clone();
    assert_eq!(stored["tried_at"], Value::Null);
}

#[tokio::test]
async fn a_code_is_entered_with_the_button_and_a_wrong_one_can_be_corrected() {
    let (world, mut script) = world_with(LIMIT, BTreeMap::new());
    script.next().await;
    script
        .say(json!({ "type": "ready", "signed_in": false }))
        .await;
    assert_eq!(script.next().await, Request::Login);
    script
        .say(json!({ "type": "login", "status": "code", "method": "email" }))
        .await;
    world.degraded("verification code").await;
    assert_eq!(
        world.log.lock().expect("log").actions,
        ["enter_code", "sign_in"]
    );

    for (code, sent, answer) in [
        (
            "000000",
            "000000",
            json!({ "type": "login", "status": "refused", "detail": "no" }),
        ),
        (
            "123 456",
            "123456",
            json!({ "type": "login", "status": "ok" }),
        ),
    ] {
        let right = answer["status"] == "ok";
        let (pressed, ()) = tokio::join!(world.press("enter_code", Some(code)), async {
            assert_eq!(script.next().await, Request::Code { code: sent.into() });
            script.say(answer).await;
        });
        assert_eq!(pressed.is_ok(), right, "{pressed:?}");
        if !right {
            world.degraded("verification code").await;
        }
    }
    world.running().await;
    assert!(world.log.lock().expect("log").actions.is_empty());
}

#[tokio::test]
async fn a_restart_does_not_send_the_person_another_code() {
    let (world, mut script) = world_with(LIMIT, BTreeMap::new());
    script.next().await;
    script
        .say(json!({ "type": "ready", "signed_in": false }))
        .await;
    script.next().await;
    script
        .say(json!({ "type": "login", "status": "code", "method": "email" }))
        .await;
    world.degraded("verification code").await;
    let stored = world.log.lock().expect("log").stored.clone();

    let (world, mut script) = world_with(LIMIT, stored);
    script.next().await;
    script
        .say(json!({ "type": "ready", "signed_in": false }))
        .await;
    world.degraded("Sign in to get a new code").await;
    script.nothing().await;
    // The person asks for one.
    let (pressed, ()) = tokio::join!(world.press("sign_in", None), async {
        assert_eq!(script.next().await, Request::Login);
        script
            .say(json!({ "type": "login", "status": "code", "method": "email" }))
            .await;
    });
    assert_eq!(pressed, Ok(()));
}

#[tokio::test]
async fn a_refused_password_is_not_tried_again_and_the_gap_holds_after_a_restart() {
    let (world, mut script) = world_with(LIMIT, BTreeMap::new());
    script.next().await;
    script
        .say(json!({ "type": "ready", "signed_in": false }))
        .await;
    script.next().await;
    script
        .say(json!({ "type": "login", "status": "refused", "detail": "wrong password" }))
        .await;
    world
        .degraded("Check the email address, password and country")
        .await;
    script.nothing().await;
    let stored = world.log.lock().expect("log").stored.clone();

    let (world, mut script) = world_with(LIMIT, stored);
    script.next().await;
    script
        .say(json!({ "type": "ready", "signed_in": false }))
        .await;
    world.degraded("about 15 minutes").await;
    script.nothing().await;
}

#[tokio::test]
async fn a_sign_in_that_may_have_reached_eufy_counts_and_one_that_reached_nobody_does_not() {
    for (answer, spent) in [
        (json!({ "sent": false }), false),
        (json!({ "sent": true }), true),
        (json!({}), true),
    ] {
        let (world, mut script) = world_with(LIMIT, BTreeMap::new());
        script.next().await;
        script
            .say(json!({ "type": "ready", "signed_in": false }))
            .await;
        assert_eq!(script.next().await, Request::Login);
        let fresh = world.log.lock().expect("log").stored["sign_ins"].clone();
        let mut message = json!({ "type": "login", "status": "unreachable", "detail": "no" });
        message
            .as_object_mut()
            .expect("an object")
            .extend(answer.as_object().expect("an object").clone());
        script.say(message).await;
        world.degraded("Irori tries again").await;
        // The record is stored right after the state is told apart from it.
        let expected = fresh["sign_ins"].clone();
        script.nothing().await;
        let after = world.log.lock().expect("log").stored["sign_ins"]["sign_ins"].clone();
        assert_eq!(after == expected, spent, "{answer}: {expected} {after}");
    }
}

#[tokio::test]
async fn an_answer_that_comes_late_cancels_the_next_sign_in() {
    for late in [
        json!({ "type": "login", "status": "ok" }),
        json!({ "type": "login", "status": "code", "method": "email" }),
    ] {
        let (link, mut asked, say) = Link::to_test();
        let timing = Timing {
            sign_in_gap: Duration::from_millis(300),
            now: || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("a clock")
                    .as_secs()
            },
            ..FAST
        };
        let world = run_with(
            link,
            account(),
            LIMIT,
            BTreeMap::new(),
            Path::new("/nowhere"),
            timing,
        );
        let say_it = async |message: Value| {
            let message = serde_json::from_value(message).expect("a message");
            say.send(message).await.expect("the loop runs");
        };
        asked.recv().await.expect("start");
        say_it(json!({ "type": "ready", "signed_in": false })).await;
        assert_eq!(asked.recv().await, Some(Request::Login));
        say_it(json!({ "type": "login", "status": "unreachable", "detail": "late" })).await;
        world.degraded("did not finish").await;
        say_it(late).await;
        let next = tokio::time::timeout(Duration::from_millis(700), asked.recv()).await;
        assert!(next.is_err(), "asked {next:?}");
    }
}

#[tokio::test]
async fn a_guard_mode_that_is_not_known_any_more_does_not_stay() {
    let (mut world, script) = signed_in(LIMIT).await;
    let mut unknown = porch();
    unknown["properties"]["armingMode"] = json!(99);
    let mut missing = porch();
    missing["properties"] = json!({ "battery": 81 });
    for again in [unknown, missing] {
        world.state(PORCH, "guard_mode", mode_is("home")).await;
        script
            .say(json!({ "type": "device", "device": again }))
            .await;
        world.unknown(PORCH, "guard_mode").await;
        script
            .say(json!({ "type": "device", "device": porch() }))
            .await;
    }
}

#[tokio::test]
async fn a_captcha_is_explained() {
    let (world, mut script) = world_with(LIMIT, BTreeMap::new());
    script.next().await;
    script
        .say(json!({ "type": "ready", "signed_in": false }))
        .await;
    script.next().await;
    script
        .say(json!({ "type": "login", "status": "captcha" }))
        .await;
    world.degraded("CAPTCHA").await;
    script.nothing().await;
}

#[tokio::test]
async fn a_session_another_program_ends_is_not_fought_over() {
    let (mut world, mut script) = signed_in(LIMIT).await;
    let mut chunks = world.watch(PORCH, &["avc1"]).await;
    assert!(matches!(script.next().await, Request::Live { .. }));
    script.say(json!({ "type": "signed_out" })).await;
    world.degraded("Another program").await;
    assert!(matches!(script.next().await, Request::Stop { .. }));
    assert!(
        end_of(&mut chunks)
            .await
            .expect("why")
            .contains("signed out")
    );
    script.nothing().await;
    let last = world.log.lock().expect("log").availability.last().cloned();
    assert_eq!(last.map(|(_, a)| a), Some(Availability::Unavailable));
    let refused = world.guard(PORCH, "away").await.await.expect("answered");
    assert!(refused.is_err());
    world
        .state(PORCH, "camera", camera_is(CameraStatus::Idle))
        .await;
}

#[tokio::test]
async fn motion_and_person_turn_on_and_off_and_old_events_do_nothing() {
    let (mut world, script) = signed_in(LIMIT).await;
    world.state(PORCH, "motion", is_off).await;
    script
        .say(json!({ "type": "event", "sn": PORCH, "name": "motion", "age_ms": 600_000.0 }))
        .await;
    script
        .say(json!({ "type": "event", "sn": PORCH, "name": "strangerDetected" }))
        .await;
    world.state(PORCH, "person", is_on).await;
    world.state(PORCH, "motion", is_on).await;
    world.state(PORCH, "person", is_off).await;
    world.state(PORCH, "motion", is_off).await;
    let ons = |world: &World, key: &str| {
        let id = format!("{PORCH}:{key}");
        world
            .states
            .iter()
            .filter(|(of, state)| *of == id && state.as_ref().is_some_and(is_on))
            .count()
    };
    assert_eq!((ons(&world, "motion"), ons(&world, "person")), (1, 1));
}

#[tokio::test]
async fn a_lost_event_service_is_told_after_a_while_and_forgotten_when_it_is_back() {
    let (world, script) = signed_in(LIMIT).await;
    script
        .say(json!({ "type": "events", "connected": false }))
        .await;
    world
        .degraded("motion and person events do not arrive")
        .await;
    script
        .say(json!({ "type": "events", "connected": true }))
        .await;
    world.running().await;
}

#[tokio::test]
async fn a_guard_mode_is_reported_once_the_camera_confirms_it() {
    let (mut world, mut script) = signed_in(LIMIT).await;
    let answer = world.guard(PORCH, "away").await;
    let Request::SetMode { id, sn, mode } = script.next().await else {
        panic!("a guard mode");
    };
    assert_eq!((sn.as_str(), mode), (PORCH, 0));
    world.state(PORCH, "guard_mode", mode_is("home")).await;
    let second = world.guard(PORCH, "home").await.await.expect("answered");
    assert!(second.expect_err("busy").message.contains("last change"));
    script.say(json!({ "type": "reply", "id": id })).await;
    assert_eq!(answer.await.expect("answered"), Ok(()));
    world.state(PORCH, "guard_mode", mode_is("away")).await;
}

#[tokio::test]
async fn a_guard_mode_that_fails_is_not_sent_again_and_the_old_one_stays() {
    let (mut world, mut script) = signed_in(LIMIT).await;
    for (code, says) in [
        ("silent", "may or may not have changed"),
        ("refused", "administrator"),
        ("unreachable", "could not be reached"),
    ] {
        let answer = world.guard(PORCH, "disarmed").await;
        let Request::SetMode { id, mode: 63, .. } = script.next().await else {
            panic!("a guard mode");
        };
        script
            .say(json!({ "type": "reply", "id": id, "error": { "code": code } }))
            .await;
        let error = answer.await.expect("answered").expect_err("failed");
        assert!(error.message.contains(says), "{}", error.message);
        script.nothing().await;
    }
    world.state(PORCH, "guard_mode", mode_is("home")).await;
    // A camera shared as a guest is refused before anything is sent.
    let refused = world.guard(WALL, "away").await.await.expect("answered");
    assert!(refused.expect_err("a guest").message.contains("guest"));
    script.nothing().await;
}

#[tokio::test]
async fn two_pages_share_one_stream_and_both_stop_at_the_limit() {
    let (mut world, mut script) = signed_in(Duration::from_millis(700)).await;
    let mut first = world.watch(PORCH, &["avc1"]).await;
    let Request::Live {
        stream, limit_ms, ..
    } = script.next().await
    else {
        panic!("live");
    };
    assert_eq!(
        limit_ms, 10_700,
        "the script's own limit is a little longer"
    );
    world
        .state(PORCH, "camera", camera_is(CameraStatus::Streaming))
        .await;
    script.say.send(script.video(stream)).await.expect("said");
    assert!(matches!(first.recv().await, Some(LiveChunk::Init { .. })));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut second = world.watch(PORCH, &["avc1", "hvc1"]).await;
    script.nothing().await;
    script.say.send(script.video(stream)).await.expect("said");
    for chunks in [&mut first, &mut second] {
        let why = end_of(chunks).await.expect("why");
        assert!(why.contains("saves the camera's battery"), "{why}");
    }
    assert_eq!(script.next().await, Request::Stop { stream });
    script.nothing().await;
    world
        .state(PORCH, "camera", camera_is(CameraStatus::Idle))
        .await;
}

#[tokio::test]
async fn a_page_that_leaves_while_the_camera_wakes_up_stops_it() {
    let (world, mut script) = signed_in(LIMIT).await;
    let chunks = world.watch(PORCH, &["avc1"]).await;
    let Request::Live { stream, .. } = script.next().await else {
        panic!("live");
    };
    drop(chunks);
    assert_eq!(script.next().await, Request::Stop { stream });
}

#[tokio::test]
async fn a_camera_that_is_turned_off_is_explained() {
    let (world, mut script) = signed_in(LIMIT).await;
    let mut chunks = world.watch(PORCH, &["avc1"]).await;
    let Request::Live { stream, .. } = script.next().await else {
        panic!("live");
    };
    script
        .say(json!({ "type": "live_end", "stream": stream, "error": { "code": "disabled" } }))
        .await;
    assert!(
        end_of(&mut chunks)
            .await
            .expect("why")
            .contains("turned off")
    );
}

#[tokio::test]
async fn a_camera_that_left_the_account_is_removed_and_an_empty_account_removes_none() {
    let stored = BTreeMap::from([("devices".to_owned(), json!([PORCH, GARDEN]))]);
    let (world, mut script) = world_with(LIMIT, stored);
    script.sign_in().await;
    script
        .say(json!({ "type": "devices", "devices": [] }))
        .await;
    world.degraded("has no cameras").await;
    assert!(world.log.lock().expect("log").removed.is_empty());
    script
        .say(json!({ "type": "devices", "devices": [porch()] }))
        .await;
    world.running().await;
    let removed = world.log.lock().expect("log").removed.clone();
    assert_eq!(
        removed.iter().map(UniqueId::as_str).collect::<Vec<_>>(),
        [GARDEN]
    );
}

#[tokio::test]
async fn an_old_session_that_ends_is_renewed_once_and_counted() {
    let (world, mut script) = world_with(LIMIT, BTreeMap::new());
    script.next().await;
    script
        .say(json!({ "type": "ready", "signed_in": true }))
        .await;
    assert_eq!(script.next().await, Request::Resume);
    script.say(json!({ "type": "login", "status": "ok" })).await;
    // Two requests found out.
    for _ in 0..2 {
        script.say(json!({ "type": "signed_out" })).await;
    }
    assert_eq!(script.next().await, Request::Login);
    script.nothing().await;
    let stored = world.log.lock().expect("log").stored["sign_ins"].clone();
    assert_eq!(stored["tried_at"], json!(1_798_200_000));
}

#[tokio::test]
async fn a_partial_list_removes_none_and_is_asked_for_again() {
    let stored = BTreeMap::from([("devices".to_owned(), json!([PORCH, GARDEN]))]);
    let (world, mut script) = world_with(LIMIT, stored);
    script.sign_in().await;
    for devices in [json!([]), json!([porch()])] {
        script
            .say(json!({ "type": "devices", "devices": devices, "partial": true }))
            .await;
        world.degraded("only a part").await;
        assert_eq!(script.next().await, Request::List);
    }
    {
        let log = world.log.lock().expect("log");
        assert!(log.removed.is_empty());
        assert_eq!(log.stored["devices"], json!([PORCH, GARDEN]));
    }
    script
        .say(json!({ "type": "devices", "devices": [porch()], "partial": false }))
        .await;
    world.running().await;
    script.nothing().await;
    let removed = world.log.lock().expect("log").removed.clone();
    assert_eq!(
        removed.iter().map(UniqueId::as_str).collect::<Vec<_>>(),
        [GARDEN]
    );
}

#[tokio::test]
async fn a_camera_that_does_not_answer_stays_and_is_read_again_alone() {
    let stored = BTreeMap::from([("devices".to_owned(), json!([PORCH, GARDEN, WALL]))]);
    let (world, mut script) = world_with(LIMIT, stored);
    script.sign_in().await;
    // One can't be read, and the library knows nothing about what another can do.
    let mut unknown = porch();
    unknown["sn"] = json!(GARDEN);
    unknown["capabilities"] = json!([]);
    script
        .say(json!({ "type": "devices", "devices": [unknown], "unread": [PORCH] }))
        .await;
    world.degraded("1 camera did not answer").await;
    let porch_is = |world: &World| {
        let log = world.log.lock().expect("log");
        let of_porch = |target: &AvailabilityTarget| matches!(target, AvailabilityTarget::Device(id) if id.as_str() == PORCH);
        let last = log.availability.iter().rev().find(|(t, _)| of_porch(t));
        last.map(|(_, availability)| *availability)
    };
    assert_eq!(porch_is(&world), Some(Availability::Unavailable));
    for _ in 0..2 {
        assert_eq!(
            script.next().await,
            Request::Read {
                serials: vec![PORCH.into()]
            }
        );
        script
            .say(json!({ "type": "unread", "serials": [PORCH] }))
            .await;
    }
    {
        let log = world.log.lock().expect("log");
        let removed: Vec<&str> = log.removed.iter().map(UniqueId::as_str).collect();
        assert_eq!(removed, [WALL], "only the one that left the account");
    }
    assert!(matches!(script.next().await, Request::Read { .. }));
    script
        .say(json!({ "type": "device", "device": porch() }))
        .await;
    world.running().await;
    script.nothing().await;
    assert_eq!(porch_is(&world), Some(Availability::Available));
    let log = world.log.lock().expect("log");
    assert_eq!(log.stored["devices"], json!([PORCH, GARDEN]));
}

#[tokio::test]
async fn a_reading_that_comes_late_gets_its_entity() {
    let (mut world, script) = signed_in(LIMIT).await;
    let signal = format!("{PORCH}:wifi_signal");
    let described = |world: &World| {
        let log = world.log.lock().expect("log");
        log.entities
            .iter()
            .filter(|id| id.as_str() == signal)
            .count()
    };
    assert_eq!(described(&world), 0);
    for value in [-61, -60] {
        script
            .say(json!({ "type": "property", "sn": PORCH, "name": "wifiRssi", "value": value }))
            .await;
        world
            .state(PORCH, "wifi_signal", |state| {
                *state
                    == State::Sensor(irori_types::SensorState {
                        value: irori_types::SensorValue::Number(value.into()),
                    })
            })
            .await;
    }
    assert_eq!(described(&world), 1);
}

#[tokio::test]
async fn a_stopped_extension_tells_its_viewers_and_a_lost_library_is_an_error() {
    let (world, mut script) = signed_in(LIMIT).await;
    let mut chunks = world.watch(PORCH, &["avc1"]).await;
    script.next().await;
    world.stop.send(true).expect("running");
    assert_eq!(
        world.drive.await.expect("no panic").expect("no error"),
        Ended::Stopped
    );
    assert!(end_of(&mut chunks).await.is_some());

    let (world, script) = signed_in(LIMIT).await;
    drop(script.say);
    let ended = world.drive.await.expect("no panic").expect("no error");
    assert_eq!(ended, Ended::LostLibrary);
}

/// The real script and the stand-in library, on the Node.js this machine has. No download.
#[tokio::test]
async fn the_real_script_signs_in_streams_and_dies_with_the_extension() {
    let node = std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("node"))
                .find(|node| node.is_file())
        })
        .or_else(|| {
            assert!(std::env::var_os("CI").is_none(), "CI has Node.js");
            None
        });
    let Some(node) = node else {
        eprintln!("skipped: no Node.js on PATH");
        return;
    };
    let dir = tempfile::tempdir().expect("a temp dir");
    let sdk = dir.path().join("node_modules/@mega-yfue/eufy-sdk");
    std::fs::create_dir_all(&sdk).expect("created");
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("bridge/fake-sdk");
    for file in std::fs::read_dir(fake).expect("the stand-in") {
        let file = file.expect("a file");
        std::fs::copy(file.path(), sdk.join(file.file_name())).expect("copied");
    }
    let bridge = crate::install::start_in(&node, dir.path())
        .await
        .expect("starts");
    let (link, rest) = bridge.split();
    let mut world = run(link, account(), LIMIT, BTreeMap::new(), dir.path());
    world.running().await;
    world.state(PORCH, "battery", |_| true).await;

    let changed = world.guard(PORCH, "disarmed").await;
    assert_eq!(changed.await.expect("answered"), Ok(()));
    world.state(PORCH, "guard_mode", mode_is("disarmed")).await;

    let mut chunks = world.watch(PORCH, &["avc1"]).await;
    assert!(matches!(chunks.recv().await, Some(LiveChunk::Init { .. })));
    for _ in 0..5 {
        assert!(matches!(
            chunks.recv().await,
            Some(LiveChunk::Fragment { .. })
        ));
    }
    world.stop.send(true).expect("running");
    world.drive.await.expect("no panic").expect("no error");
    rest.exited().await;
    let calls = std::fs::read_to_string(sdk.join("calls.log")).expect("a log");
    assert!(
        calls.contains("live_stop") && calls.contains("disconnect"),
        "{calls}"
    );
    assert!(!calls.contains("hunter2"));
}
