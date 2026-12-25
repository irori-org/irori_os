//! The extension against a stand-in proxy and power station. Nothing here uses Bluetooth or the
//! network.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_protocol::host::{self, Op, Reports};
use irori_protocol::{Health, IncomingCall, ProtocolError, ServiceError, ServiceErrorCode};
use irori_types::{
    Availability, Context, ContextId, HomeSettings, NumberSetValue, Origin, SensorState,
    SensorValue, Service, ServiceCall, State, StateReport, SwitchState, UniqueId,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::fake::{Fake, SERIAL, USER};
use crate::wire::{float, whole};
use crate::{Timing, drive, key};

const QUICK: Timing = Timing {
    poll: Duration::from_millis(20),
    idle: Duration::from_millis(20),
    heard: Duration::from_secs(5),
    retry: Duration::from_millis(30),
    longest_retry: Duration::from_millis(100),
    steady: Duration::from_secs(60),
    tick: Duration::from_millis(10),
    clock: Duration::from_secs(30),
    confirm: Duration::from_millis(300),
    silent: Duration::from_secs(30),
    check: Duration::from_millis(50),
    now: || jiff::Timestamp::UNIX_EPOCH,
};

#[derive(Debug, Default)]
struct Log {
    health: Option<Health>,
    availability: Vec<Availability>,
    devices: Vec<irori_types::DeviceDescription>,
    entities: Vec<String>,
    waiting: Vec<irori_types::Waiting>,
    networks: Vec<irori_types::Network>,
}

struct World {
    fake: Fake,
    calls: mpsc::Sender<IncomingCall>,
    reports: Reports,
    kept: Mutex<Vec<StateReport>>,
    log: Arc<Mutex<Log>>,
    stop: watch::Sender<bool>,
    drive: tokio::task::JoinHandle<Result<(), ProtocolError>>,
    config: tempfile::TempDir,
}

fn settings(more: Value) -> Value {
    let mut settings = json!({ "user_id": USER, "stations": [SERIAL], "bluetooth": false });
    let fields = settings.as_object_mut().expect("an object");
    for (field, value) in more.as_object().expect("an object") {
        fields.insert(field.clone(), value.clone());
    }
    settings
}

/// `table` is what's in the key table's place.
fn world(fake: Fake, settings: Value, table: Option<Vec<u8>>) -> World {
    let config = tempfile::tempdir().expect("a folder");
    let file = key::path(config.path());
    std::fs::create_dir_all(file.parent().expect("a folder")).expect("made");
    if let Some(table) = table {
        std::fs::write(&file, table).expect("written");
    }
    let (ctx, host) = host::connect();
    let log = Arc::new(Mutex::new(Log::default()));
    let (recorded, asked) = (Arc::clone(&log), fake.clone());
    let mut ops = host.ops;
    tokio::spawn(async move {
        while let Some(op) = ops.recv().await {
            let mut log = recorded.lock().expect("log");
            match op {
                Op::Ask(extension, method, params, reply) => {
                    assert_eq!(extension.as_str(), "esphome");
                    let fake = asked.clone();
                    tokio::spawn(async move {
                        let _ = reply.send(fake.answer(&method, &params).await);
                    });
                }
                Op::DescribeDevice(device, reply) => {
                    log.devices.push(device);
                    let _ = reply.send(Ok(()));
                }
                Op::DescribeEntity(entity, reply) => {
                    entity.capabilities.validate().expect("valid capabilities");
                    log.entities.push(entity.unique_id.to_string());
                    let _ = reply.send(Ok(()));
                }
                Op::SetAvailability(_, availability, reply) => {
                    log.availability.push(availability);
                    let _ = reply.send(Ok(()));
                }
                Op::SetHealth(health) => log.health = Some(health),
                Op::SetWaiting(waiting) => log.waiting = waiting,
                Op::SetNetworks(networks) => log.networks = networks,
                Op::Place(reply) => {
                    let _ = reply.send(Ok(HomeSettings {
                        time_zone: Some("Asia/Tokyo".try_into().expect("a zone")),
                        ..HomeSettings::default()
                    }));
                }
                other => panic!("not expected: {other:?}"),
            }
        }
    });
    let settings = serde_json::from_value(settings).expect("valid settings");
    let folder = config.path().to_owned();
    World {
        fake,
        calls: host.calls,
        reports: host.reports,
        kept: Mutex::new(Vec::new()),
        log,
        stop: host.stop,
        drive: tokio::spawn(drive(settings, ctx, Some(folder), QUICK)),
        config,
    }
}

fn normal() -> World {
    world(Fake::new(), settings(json!({})), Some(key::made_up()))
}

fn watts(value: f64) -> State {
    State::Sensor(SensorState {
        value: SensorValue::Number(value),
    })
}

impl World {
    async fn until(&self, what: &str, check: impl Fn(&Log) -> bool) {
        for _ in 0..1000 {
            if check(&self.log.lock().expect("log")) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what}: {:?}", self.log.lock().expect("log"));
    }

    async fn unhealthy(&self, says: &str) {
        self.until(
            says,
            |log| matches!(&log.health, Some(Health::Degraded(why)) if why.contains(says)),
        )
        .await;
    }

    /// The next report of the entity with `key` that says `state`.
    async fn reported(&self, key: &str, state: &State) -> StateReport {
        let id = format!("{SERIAL}:{key}");
        for _ in 0..1000 {
            if let Some(report) = self.take(&id, state) {
                return report;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{key} is never {state:?}: {:?}", self.kept.lock());
    }

    fn take(&self, id: &str, state: &State) -> Option<StateReport> {
        let mut kept = self.kept.lock().expect("kept");
        kept.extend(self.reports.drain());
        let at = kept
            .iter()
            .position(|r| r.unique_id.as_str() == id && r.state.as_ref() == Some(state))?;
        Some(kept.remove(at))
    }

    async fn call(&self, key: &str, service: Service) -> (ContextId, Result<(), ServiceError>) {
        let context = Context {
            id: ContextId::try_from("01JZ8Q4M7N3Y6T0V5W2X9A1BCD").expect("an id"),
            parent_id: None,
            origin: Origin::System,
        };
        let id = context.id.clone();
        let (call, answer) = host::incoming_call(ServiceCall {
            unique_id: UniqueId::try_from(format!("{SERIAL}:{key}")).expect("an id"),
            service,
            context,
        });
        self.calls.send(call).await.expect("running");
        let answer = tokio::time::timeout(Duration::from_secs(10), answer);
        (id, answer.await.expect("in time").expect("answered"))
    }
}

#[tokio::test]
async fn a_station_is_read_through_a_proxy() {
    let world = normal();
    world
        .reported("ac_output", &State::Switch(SwitchState { on: true }))
        .await;
    world
        .until("healthy", |log| log.health == Some(Health::Running))
        .await;
    {
        let log = world.log.lock().expect("log");
        assert_eq!(log.devices.len(), 1);
        assert_eq!(log.devices[0].model.as_deref(), Some("River 3"));
        assert_eq!(log.entities.len(), 11);
        assert_eq!(log.availability, [Availability::Available]);
        assert!(
            log.networks[0]
                .links
                .iter()
                .any(|link| link.from == SERIAL && link.reading.as_deref() == Some("-60 dBm"))
        );
    }
    // Only what changed is reported.
    drop(world.reports.drain());
    world.kept.lock().expect("kept").clear();
    world
        .fake
        .update([float(3, 0.0), float(262, 74.0)].concat());
    world.reported("input_power", &watts(0.0)).await;
    world.reported("battery", &watts(74.0)).await;
    let more = world.reports.drain();
    let kept = world.kept.lock().expect("kept").clone();
    assert!(kept.is_empty() && more.is_empty(), "{kept:?} {more:?}");
    // It asked for the time, and was told once: UTC, then Tokyo's.
    let clock = world.fake.with(|state| state.clock.clone());
    assert_eq!(
        clock.iter().map(|p| p.id).collect::<Vec<_>>(),
        [0x55, 0x52, 0x53]
    );
    assert_eq!(clock[1].payload, [0, 0, 0, 0, 9, 0]);
}

#[tokio::test]
async fn settings_are_changed_and_the_result_is_the_calls_doing() {
    let world = normal();
    world.reported("battery", &watts(73.0)).await;
    let (id, done) = world.call("ac_output", Service::SwitchTurnOff).await;
    done.expect("done");
    let off = State::Switch(SwitchState { on: false });
    assert_eq!(world.reported("ac_output", &off).await.caused_by, Some(id));
    let set = |value| Service::NumberSetValue(NumberSetValue { value });
    for (key, value) in [
        ("max_charge", 80.0),
        ("min_discharge", 5.0),
        ("charging_power", 200.0),
    ] {
        world.call(key, set(value)).await.1.expect("done");
    }
    let changes = world.fake.with(|state| state.changes.clone());
    assert_eq!(
        changes,
        [whole(76, 0), whole(33, 80), whole(34, 5), whole(54, 200)]
    );
    // Above what the station takes: never sent.
    let error = world
        .call("charging_power", set(400.0))
        .await
        .1
        .expect_err("refused");
    assert!(
        error.message.contains("maximum charging power"),
        "{error:?}"
    );
    assert_eq!(world.fake.with(|state| state.changes.len()), 4);
}

/// A command that isn't confirmed fails, and isn't sent again.
#[tokio::test]
async fn an_unconfirmed_change_fails_and_is_sent_once() {
    let world = normal();
    world.reported("battery", &watts(73.0)).await;
    world.fake.with(|state| state.confirms = false);
    let error = world
        .call("ac_output", Service::SwitchTurnOff)
        .await
        .1
        .expect_err("fails");
    assert_eq!(
        error.message,
        "the power station did not confirm the change"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(world.fake.with(|state| state.changes.len()), 1);
}

#[tokio::test]
async fn a_lost_station_is_unavailable_and_comes_back() {
    let world = normal();
    world.reported("battery", &watts(73.0)).await;
    world.fake.drop_connection();
    let there = [
        Availability::Available,
        Availability::Unavailable,
        Availability::Available,
    ];
    world.until("back", |log| log.availability == there).await;
    world.reported("battery", &watts(73.0)).await;
    assert_eq!(world.fake.with(|state| state.connections), 2);
    assert_eq!(
        world.log.lock().expect("log").devices.len(),
        1,
        "described once"
    );
}

#[tokio::test]
async fn a_refused_account_is_not_tried_again() {
    let world = world(
        Fake::new(),
        settings(json!({ "user_id": "42" })),
        Some(key::made_up()),
    );
    world.unhealthy("does not accept the user ID").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    world.fake.with(|state| {
        assert_eq!(
            (state.connections, state.disconnections),
            (1, 1),
            "the way is free again"
        );
    });
    let error = world
        .call("ac_output", Service::SwitchTurnOn)
        .await
        .1
        .expect_err("refused");
    assert_eq!(error.code, ServiceErrorCode::Unavailable);
}

#[tokio::test]
async fn a_station_that_refuses_for_now_is_tried_again() {
    let fake = Fake::new();
    fake.with(|state| state.refuses = Some(7));
    let world = world(fake, settings(json!({})), Some(key::made_up()));
    world.unhealthy("maximum number of users").await;
    world.fake.with(|state| state.refuses = None);
    world.reported("battery", &watts(73.0)).await;
}

/// Connecting takes a station from the EcoFlow app, so it waits for its owner to list it.
#[tokio::test]
async fn a_station_not_listed_is_shown_and_left_alone() {
    let world = world(
        Fake::new(),
        settings(json!({ "stations": [] })),
        Some(key::made_up()),
    );
    world
        .until(
            "waiting",
            |log| matches!(log.waiting.as_slice(), [one] if one.reason.contains(SERIAL)),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(world.fake.with(|state| state.connections), 0);
}

#[tokio::test]
async fn without_an_account_nothing_is_asked() {
    let world = world(
        Fake::new(),
        json!({ "stations": [SERIAL], "bluetooth": false }),
        Some(key::made_up()),
    );
    world.unhealthy("Enter the user ID").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(world.fake.with(|state| state.asked), 0);
}

#[tokio::test]
async fn a_key_table_put_in_place_later_is_used() {
    let world = world(Fake::new(), settings(json!({})), None);
    world.unhealthy("Key table not found").await;
    assert_eq!(world.fake.with(|state| state.connections), 0);
    std::fs::write(key::path(world.config.path()), key::made_up()).expect("written");
    world.reported("battery", &watts(73.0)).await;
}

#[tokio::test]
async fn an_esphome_that_cannot_connect_is_said_to_be() {
    let fake = Fake::new();
    fake.with(|state| state.connects = false);
    let world = world(fake, settings(json!({})), Some(key::made_up()));
    world.unhealthy("Update the ESPHome extension").await;
    assert_eq!(world.fake.with(|state| state.connections), 0);
}

/// A connection left open would keep the EcoFlow app out.
#[tokio::test]
async fn stopping_closes_the_connection() {
    let world = normal();
    world.reported("battery", &watts(73.0)).await;
    world.stop.send(true).expect("running");
    world.drive.await.expect("no panic").expect("stops well");
    assert_eq!(world.fake.with(|state| state.disconnections), 1);
}

/// As when the whole home stops, and ESPHome before this.
#[tokio::test]
async fn an_esphome_that_does_not_answer_holds_nothing_up() {
    let world = normal();
    world.reported("battery", &watts(73.0)).await;
    world.fake.with(|state| state.never_closes = true);
    world.fake.drop_connection();
    let gone = [Availability::Available, Availability::Unavailable];
    let unavailable = world.until("gone", |log| log.availability.starts_with(&gone));
    tokio::time::timeout(Duration::from_millis(500), unavailable)
        .await
        .expect("said before the connection is closed");
    world.until("back", |log| log.availability.len() == 3).await;
    world.stop.send(true).expect("running");
    tokio::time::timeout(Duration::from_millis(2500), world.drive)
        .await
        .expect("sooner than it is stopped by force")
        .expect("no panic")
        .expect("stops well");
}

/// A login still going on when the extension stops, or its settings are saved.
#[tokio::test]
async fn stopping_during_a_login_closes_the_connection() {
    // The station can't read a login made with another key table, so it doesn't answer.
    let other = Some(vec![0; key::SIZE]);
    let world = world(Fake::new(), settings(json!({})), other);
    for _ in 0..1000 {
        if world.fake.with(|state| state.connections) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    world.stop.send(true).expect("running");
    world.drive.await.expect("no panic").expect("stops well");
    world.fake.with(|state| {
        assert_eq!((state.connections, state.disconnections), (1, 1));
    });
}

/// Anyone near can advertise made-up serial numbers.
#[tokio::test]
async fn only_so_many_stations_are_shown_as_found() {
    let fake = Fake::new();
    fake.with(|state| state.others = (0..100).map(|n| format!("R651TEST{n:08}")).collect());
    let world = world(
        fake,
        settings(json!({ "stations": [] })),
        Some(key::made_up()),
    );
    world
        .until("full", |log| log.waiting.len() == crate::MAX_FOUND)
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        world.log.lock().expect("log").waiting.len(),
        crate::MAX_FOUND
    );
}
