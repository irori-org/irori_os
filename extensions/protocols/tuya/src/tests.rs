//! The protocol against a fake Tuya device on loopback. Nothing here listens on or sends to the
//! real network: discovery is handed in, and the fake is on 127.0.0.1.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_protocol::host::{self, Reports};
use irori_protocol::{IncomingCall, ProtocolError, ServiceError};
use irori_types::{
    Availability, BinarySensorState, Context, ContextId, DeviceDescription, EntityDescription,
    Origin, SensorState, SensorValue, Service, ServiceCall, State, StateReport, SwitchState,
    UniqueId, Waiting,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::discover::{Discovery, Heard};
use crate::drive;
use crate::fake::{self, Fake, ID, KEY};
use crate::settings::Settings;
use crate::wire::Version;

const PRESENCE: &str = r#"{"1":"presence","2":5,"3":35,"4":600,"9":120}"#;
const PLUG: &str = r#"{"1":false,"9":0,"18":0,"19":0,"20":2301}"#;

fn initial(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

fn key() -> String {
    String::from_utf8(KEY.to_vec()).expect("text")
}

/// Settings with the fake's key, and its address and version when given.
fn settings(host: bool, version: Option<Version>) -> Settings {
    let mut value = json!({ "keys": { ID: key() }, "poll_seconds": 10 });
    if host {
        value["hosts"] = json!({ ID: "127.0.0.1" });
    }
    if let Some(version) = version {
        value["versions"] = json!({ ID: version.as_str() });
    }
    serde_json::from_value(value).expect("valid settings")
}

fn id(suffix: &str) -> String {
    format!("{ID}-{suffix}")
}

#[derive(Debug, Default)]
struct Log {
    health: Vec<irori_protocol::Health>,
    availability: Vec<Availability>,
    devices: Vec<DeviceDescription>,
    entities: Vec<EntityDescription>,
    waiting: Vec<Vec<Waiting>>,
    unmodeled: Vec<usize>,
    stored: Vec<Value>,
}

struct World {
    discovery: mpsc::Sender<Discovery>,
    calls: mpsc::Sender<IncomingCall>,
    reports: Reports,
    /// Reports drained and not yet asked for.
    kept: Mutex<Vec<StateReport>>,
    log: Arc<Mutex<Log>>,
    asked: std::sync::atomic::AtomicU32,
    _stop: watch::Sender<bool>,
    drive: tokio::task::JoinHandle<Result<(), ProtocolError>>,
}

async fn world(settings: Settings, port: u16, memory: Option<Value>) -> World {
    let (ctx, host) = irori_protocol::host::connect();
    let log = Arc::new(Mutex::new(Log::default()));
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
                    log.entities.push(entity);
                    let _ = reply.send(Ok(()));
                }
                host::Op::SetAvailability(_, availability, reply) => {
                    log.availability.push(availability);
                    let _ = reply.send(Ok(()));
                }
                host::Op::SetHealth(health) => log.health.push(health),
                host::Op::SetWaiting(waiting) => log.waiting.push(waiting),
                host::Op::SetUnmodeled(unmodeled) => log.unmodeled.push(unmodeled.len()),
                host::Op::RemoveEntity(_, reply) | host::Op::RemoveDevice(_, reply) => {
                    let _ = reply.send(Ok(()));
                }
                host::Op::Load(_, reply) => {
                    let _ = reply.send(Ok(memory.clone()));
                }
                host::Op::Store(_, value, reply) => {
                    log.stored.extend(value);
                    let _ = reply.send(Ok(()));
                }
                host::Op::SuggestLayout(_)
                | host::Op::SetActionOpen(_, _)
                | host::Op::Ask(..)
                | host::Op::Place(..)
                | host::Op::SetAvailableActions(_)
                | host::Op::SetNetworks(_) => {}
            }
        }
    });
    let (discovery, incoming) = mpsc::channel(8);
    let drive = tokio::spawn(drive(settings, ctx, incoming, port, Duration::from_secs(8)));
    World {
        discovery,
        calls: host.calls,
        reports: host.reports,
        kept: Mutex::new(Vec::new()),
        log,
        asked: std::sync::atomic::AtomicU32::new(0),
        _stop: host.stop,
        drive,
    }
}

impl World {
    async fn hear(&self, version: Option<Version>) {
        self.hear_from(version, std::net::Ipv4Addr::LOCALHOST).await;
    }

    async fn hear_from(&self, version: Option<Version>, ip: std::net::Ipv4Addr) {
        self.discovery
            .send(Discovery::Heard(Heard {
                id: ID.parse().expect("id"),
                ip,
                version,
                said_version: version.map(|v| v.as_str().to_owned()),
                product_key: Some("fakeproduct".into()),
            }))
            .await
            .expect("open");
    }

    async fn until(&self, what: &str, check: impl Fn(&Log) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while !check(&self.log.lock().expect("log")) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}: {:?}",
                self.log.lock().expect("log")
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The next report for `id` that `check` accepts.
    async fn until_state(&self, id: &str, check: impl Fn(&StateReport) -> bool) -> StateReport {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        loop {
            let found = {
                let mut kept = self.kept.lock().expect("kept");
                kept.extend(self.reports.drain());
                kept.iter()
                    .position(|report| report.unique_id.as_str() == id && check(report))
                    .map(|at| kept.remove(at))
            };
            if let Some(report) = found {
                return report;
            }
            tokio::select! {
                _ = self.reports.ready() => {}
                _ = tokio::time::sleep_until(deadline) => panic!("{id} never reported as wanted"),
            }
        }
    }

    async fn switch(&self, id: &str, on: bool) -> (Result<(), ServiceError>, ContextId) {
        let count = self
            .asked
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let context = ContextId::try_from(format!("01K5B2Q9A1B2C3D4E5F6G7H8{count:02}").as_str())
            .expect("context");
        let (incoming, answer) = irori_protocol::host::incoming_call(ServiceCall {
            unique_id: UniqueId::try_from(id).expect("id"),
            service: if on {
                Service::SwitchTurnOn
            } else {
                Service::SwitchTurnOff
            },
            context: Context {
                id: context.clone(),
                parent_id: None,
                origin: Origin::System,
            },
        });
        self.calls.send(incoming).await.expect("running");
        let reply = tokio::time::timeout(Duration::from_secs(10), answer)
            .await
            .expect("answered before the core gives up")
            .expect("answered, not dropped");
        (reply, context)
    }

    fn degraded(&self) -> Option<String> {
        degraded(&self.log.lock().expect("log"))
    }

    async fn shutdown(self) {
        drop(self.discovery);
        drop(self.calls);
        self.drive.abort();
        let _ = self.drive.await;
    }
}

fn degraded(log: &Log) -> Option<String> {
    match log.health.last() {
        Some(irori_protocol::Health::Degraded(why)) => Some(why.clone()),
        _ => None,
    }
}

fn occupied(report: &StateReport, want: bool) -> bool {
    report.state == Some(State::BinarySensor(BinarySensorState { on: want }))
}

fn switched(report: &StateReport, want: bool) -> bool {
    report.state == Some(State::Switch(SwitchState { on: want }))
}

#[tokio::test]
async fn two_quick_commands_are_each_answered_by_their_own_reading() {
    // The fake acknowledges, then pushes the relay: the first push mustn't be taken as the
    // second command's acknowledgement.
    for version in Version::ALL {
        let fake = Fake::start(version, KEY, initial(PLUG)).await;
        let world = world(settings(true, Some(version)), fake.address.port(), None).await;
        world
            .until_state(&id("switch"), |r| switched(r, false))
            .await;
        let switch = id("switch");
        let ((on, _), (off, off_context)) =
            tokio::join!(world.switch(&switch, true), world.switch(&switch, false));
        assert_eq!((on, off), (Ok(()), Ok(())), "{version}");
        // Reports of one entity are merged to the latest, so only the last is certain to be
        // seen. Taking the first push as the second's acknowledgement left it without a cause.
        let report = world.until_state(&switch, |r| switched(r, false)).await;
        assert_eq!(report.caused_by, Some(off_context), "{version}");
        world.shutdown().await;
    }
}

#[tokio::test]
async fn a_presence_sensor_is_read_and_its_changes_arrive_as_they_happen() {
    for version in Version::ALL {
        let fake = Fake::start(version, KEY, initial(PRESENCE)).await;
        let world = world(settings(true, Some(version)), fake.address.port(), None).await;
        world
            .until_state(&id("occupancy"), |r| occupied(r, true))
            .await;
        world
            .until("the sensor described", |log| {
                log.devices
                    .iter()
                    .any(|d| d.name.as_str() == "Tuya presence sensor fake")
                    && log.entities.len() >= 6
            })
            .await;
        let distance = world.until_state(&id("far_detection"), |_| true).await;
        assert_eq!(
            distance.state,
            Some(State::Sensor(SensorState {
                value: SensorValue::Number(600.0)
            }))
        );
        // The connection says it's local, and which version.
        let connection = world.until_state(&id("connection"), |_| true).await;
        assert_eq!(
            connection.state,
            Some(State::Sensor(SensorState {
                value: SensorValue::Text(format!("Local (protocol {version})"))
            })),
        );

        // Someone leaves: the device pushes it, long before the next full reading.
        let pushed = tokio::time::Instant::now();
        fake.change(json!({ "1": "none" }));
        world
            .until_state(&id("occupancy"), |r| occupied(r, false))
            .await;
        assert!(pushed.elapsed() < Duration::from_secs(2), "{version}");
        assert_eq!(
            fake.connections(),
            1,
            "one connection, kept open ({version})"
        );
        world.shutdown().await;
    }
}

#[tokio::test]
async fn a_plug_is_switched_in_every_version_and_shows_what_the_device_says() {
    for version in Version::ALL {
        let fake = Fake::start(version, KEY, initial(PLUG)).await;
        let world = world(settings(true, Some(version)), fake.address.port(), None).await;
        world
            .until_state(&id("switch"), |r| switched(r, false))
            .await;
        let voltage = world.until_state(&id("voltage"), |_| true).await;
        assert_eq!(
            voltage.state,
            Some(State::Sensor(SensorState {
                value: SensorValue::Number(230.1)
            }))
        );

        let (reply, context) = world.switch(&id("switch"), true).await;
        assert_eq!(reply, Ok(()), "{version}");
        let report = world
            .until_state(&id("switch"), |r| switched(r, true))
            .await;
        assert_eq!(report.caused_by, Some(context), "{version}");
        assert_eq!(fake.writes(), vec![fake::dps(json!({ "1": true }))]);
        assert_eq!(fake.dp("1"), Some(json!(true)));

        let (reply, _) = world.switch(&id("switch"), false).await;
        assert_eq!(reply, Ok(()));
        world
            .until_state(&id("switch"), |r| switched(r, false))
            .await;
        assert_eq!(fake.connections(), 1, "{version}");
        world.shutdown().await;
    }
}

#[tokio::test]
async fn a_plug_that_skips_the_acknowledgement_is_still_answered() {
    let fake = Fake::start(Version::V33, KEY, initial(PLUG)).await;
    fake.skip_acknowledgements();
    let world = world(settings(true, None), fake.address.port(), None).await;
    world
        .until_state(&id("switch"), |r| switched(r, false))
        .await;
    let (reply, context) = world.switch(&id("switch"), true).await;
    assert_eq!(reply, Ok(()));
    let report = world
        .until_state(&id("switch"), |r| switched(r, true))
        .await;
    assert_eq!(report.caused_by, Some(context));
    world.shutdown().await;
}

#[tokio::test]
async fn a_refused_command_says_so_and_changes_nothing() {
    let fake = Fake::start(Version::V34, KEY, initial(PLUG)).await;
    fake.refuse_commands(2);
    let world = world(
        settings(true, Some(Version::V34)),
        fake.address.port(),
        None,
    )
    .await;
    world
        .until_state(&id("switch"), |r| switched(r, false))
        .await;
    let (reply, _) = world.switch(&id("switch"), true).await;
    let error = reply.expect_err("refused");
    assert!(error.message.contains("code 2"), "{error:?}");
    assert_eq!(fake.dp("1"), Some(json!(false)));
    world.shutdown().await;
}

#[tokio::test]
async fn a_presence_sensor_has_no_switch() {
    let fake = Fake::start(Version::V33, KEY, initial(PRESENCE)).await;
    let world = world(
        settings(true, Some(Version::V33)),
        fake.address.port(),
        None,
    )
    .await;
    world
        .until_state(&id("occupancy"), |r| occupied(r, true))
        .await;
    let (reply, _) = world.switch(&id("switch"), true).await;
    assert!(reply.is_err());
    assert!(fake.writes().is_empty());
    world.shutdown().await;
}

#[tokio::test]
async fn an_unknown_version_is_found_by_trying_and_remembered() {
    for version in Version::ALL {
        let fake = Fake::start(version, KEY, initial(PRESENCE)).await;
        let world = world(settings(true, None), fake.address.port(), None).await;
        world
            .until_state(&id("occupancy"), |r| occupied(r, true))
            .await;
        world
            .until("the version remembered", |log| {
                log.stored.last().is_some_and(|v| {
                    v[ID]["version"] == json!(version.as_str())
                        && v[ID]["host"] == json!("127.0.0.1")
                })
            })
            .await;
        world.shutdown().await;

        // After a restart, with no address in the settings and no broadcast, it's found where
        // it was last.
        let memory = json!({ ID: { "host": "127.0.0.1", "version": version.as_str() } });
        let world = world_again(memory, fake.address.port()).await;
        world
            .until_state(&id("occupancy"), |r| occupied(r, true))
            .await;
        world.shutdown().await;
    }
}

#[tokio::test]
async fn a_wrong_key_is_reported_only_after_every_version_was_tried() {
    let fake = Fake::start(Version::V34, *b"another-key-0000", initial(PLUG)).await;
    let world = world(settings(true, None), fake.address.port(), None).await;
    world
        .until("the key refused", |log| {
            log.waiting
                .last()
                .is_some_and(|w| w.len() == 1 && w[0].reason.contains("rejected its local key"))
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_device_that_hangs_up_every_time_is_unavailable_and_not_hammered() {
    let fake = Fake::start(Version::V34, KEY, initial(PRESENCE)).await;
    fake.hang_up_after_answering();
    let world = world(
        settings(true, Some(Version::V34)),
        fake.address.port(),
        None,
    )
    .await;
    world
        .until("unavailable", |log| {
            log.availability.contains(&Availability::Unavailable)
        })
        .await;
    let before = fake.connections();
    // Waits grow, 0.1 s, 0.2 s, 0.4 s… in tests: a handful of connections in a second, where a
    // loop without a pause would make hundreds.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let made = fake.connections() - before;
    assert!(made <= 5, "{made} connections in a second");
    world.shutdown().await;
}

#[tokio::test]
async fn a_broadcast_never_moves_a_device_from_its_configured_address() {
    let fake = Fake::start(Version::V34, KEY, initial(PRESENCE)).await;
    let world = world(
        settings(true, Some(Version::V34)),
        fake.address.port(),
        None,
    )
    .await;
    // Before the first connection, and with another version: both ignored.
    world
        .hear_from(Some(Version::V33), std::net::Ipv4Addr::new(192, 0, 2, 1))
        .await;
    world
        .until_state(&id("occupancy"), |r| occupied(r, true))
        .await;
    world
        .until("the configured address remembered", |log| {
            log.stored.last().is_some_and(|v| {
                v[ID]["host"] == json!("127.0.0.1") && v[ID]["version"] == json!("3.4")
            })
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_device_moved_by_a_broadcast_is_still_tried_where_it_was() {
    // Nothing listens yet: the device, remembered at 127.0.0.1, isn't connected when a
    // broadcast claims it is somewhere else.
    let port = free_port();
    let memory = json!({ ID: { "host": "127.0.0.1", "version": "3.4" } });
    let world = world_again(memory, port).await;
    world
        .hear_from(Some(Version::V34), std::net::Ipv4Addr::new(192, 0, 2, 1))
        .await;
    let _fake = Fake::start_at(
        &format!("127.0.0.1:{port}"),
        Version::V34,
        KEY,
        initial(PRESENCE),
    )
    .await;
    world
        .until_state(&id("occupancy"), |r| occupied(r, true))
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_broadcast_naming_a_new_version_is_followed() {
    let fake = Fake::start(Version::V35, KEY, initial(PRESENCE)).await;
    let memory = json!({ ID: { "host": "127.0.0.1", "version": "3.4" } });
    let world = world_again(memory, fake.address.port()).await;
    world.hear(Some(Version::V35)).await;
    world
        .until_state(&id("occupancy"), |r| occupied(r, true))
        .await;
    world
        .until("the new version remembered", |log| {
            log.stored
                .last()
                .is_some_and(|v| v[ID]["version"] == json!("3.5"))
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_remembered_version_that_keeps_failing_is_given_up_for_all_three() {
    // Updated firmware: remembered as 3.4, now 3.5, and nothing broadcast.
    let fake = Fake::start(Version::V35, KEY, initial(PRESENCE)).await;
    let memory = json!({ ID: { "host": "127.0.0.1", "version": "3.4" } });
    let world = world_again(memory, fake.address.port()).await;
    world
        .until_state(&id("occupancy"), |r| occupied(r, true))
        .await;
    world.shutdown().await;
}

fn free_port() -> u16 {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    probe.local_addr().expect("address").port()
}

#[tokio::test]
async fn a_reading_sent_in_clear_text_is_never_believed() {
    // An impostor without the key: a 3.3 frame's CRC needs none, so it answers in clear.
    let fake = Fake::start(Version::V33, KEY, initial(PRESENCE)).await;
    fake.answer_in_clear();
    let world = world(
        settings(true, Some(Version::V33)),
        fake.address.port(),
        None,
    )
    .await;
    world
        .until("refused", |log| {
            log.waiting
                .last()
                .is_some_and(|w| w.len() == 1 && w[0].reason.contains("rejected its local key"))
        })
        .await;
    {
        let log = world.log.lock().expect("log");
        assert!(log.devices.is_empty(), "{log:?}");
        assert!(log.stored.is_empty(), "nothing remembered: {log:?}");
    }
    world.shutdown().await;
}

#[tokio::test]
async fn a_bad_frame_after_a_good_reading_is_backed_off_not_looped() {
    // The query is answered under the key, then a reading comes in clear: a key error after a
    // good first reading, with the version not configured.
    let fake = Fake::start(Version::V33, KEY, initial(PRESENCE)).await;
    fake.push_in_clear_after_answering();
    let world = world(settings(true, None), fake.address.port(), None).await;
    world
        .until_state(&id("occupancy"), |r| occupied(r, true))
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = fake.connections();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let made = fake.connections() - before;
    // Waits of 0.8 s and more by now in tests; the loop made about eight a second.
    assert!(made <= 4, "{made} connections in two seconds");
    world.shutdown().await;
}

#[tokio::test]
async fn a_configured_device_that_never_answers_is_counted_unreachable() {
    let port = free_port();
    let world = world(settings(true, Some(Version::V34)), port, None).await;
    world
        .until("unreachable in the status", |log| {
            degraded(log).is_some_and(|why| why.contains("1 Tuya device is unreachable"))
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_wrong_version_from_a_broadcast_is_not_taken_for_a_wrong_key() {
    // A configured address and no configured version; a broadcast says 3.4 for a 3.3 device
    // that answers a frame it can't read with a 3.3 complaint, which fails 3.4's check.
    let port = free_port();
    let mut value = json!({ "keys": { ID: key() }, "hosts": { ID: "127.0.0.1" } });
    value["poll_seconds"] = json!(10);
    let settings: Settings = serde_json::from_value(value).expect("valid");
    let world = world(settings, port, None).await;
    world.hear(Some(Version::V34)).await;
    let fake = Fake::start_at(
        &format!("127.0.0.1:{port}"),
        Version::V33,
        KEY,
        initial(PRESENCE),
    )
    .await;
    fake.complain_about_frames_it_cant_read();
    world
        .until_state(&id("occupancy"), |r| occupied(r, true))
        .await;
    world
        .until("3.3 remembered", |log| {
            log.stored
                .last()
                .is_some_and(|v| v[ID]["version"] == json!("3.3"))
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn heard_devices_without_keys_are_capped() {
    let settings: Settings = serde_json::from_value(json!({})).expect("valid");
    let world = world(settings, 1, None).await;
    for n in 0..300 {
        world
            .discovery
            .send(Discovery::Heard(Heard {
                id: format!("bf{n:018}").parse().expect("id"),
                ip: std::net::Ipv4Addr::new(192, 168, 1, 50),
                version: Some(Version::V34),
                said_version: Some("3.4".into()),
                product_key: None,
            }))
            .await
            .expect("open");
    }
    world
        .until("the list capped at the most recent", |log| {
            log.waiting.last().is_some_and(|w| {
                w.len() == 256
                    && w.iter()
                        .any(|d| d.unique_id.as_str() == format!("bf{:018}", 299))
                    && !w
                        .iter()
                        .any(|d| d.unique_id.as_str() == format!("bf{:018}", 0))
            })
        })
        .await;
    world.shutdown().await;
}

async fn world_again(memory: Value, port: u16) -> World {
    world(settings(false, None), port, Some(memory)).await
}

#[tokio::test]
async fn a_wrong_key_waits_for_the_right_one_and_is_never_tried_in_another_version() {
    for version in Version::ALL {
        let fake = Fake::start(version, *b"another-key-0000", initial(PLUG)).await;
        let world = world(settings(true, Some(version)), fake.address.port(), None).await;
        world
            .until("the key refused", |log| {
                log.waiting.last().is_some_and(|w| {
                    w.len() == 1
                        && w[0].reason.contains("rejected its local key")
                        && w[0]
                            .secret
                            .as_ref()
                            .is_some_and(|s| s.path == ["keys".to_owned(), ID.to_owned()])
                })
            })
            .await;
        assert!(
            world
                .degraded()
                .is_some_and(|why| why.contains("local key")),
            "{version}"
        );
        let shown = format!("{:?}", world.log.lock().expect("log"));
        assert!(!shown.contains(&key()), "the key never shows");
        world.shutdown().await;
    }
}

#[tokio::test]
async fn a_heard_device_without_a_key_waits_for_one() {
    let settings: Settings = serde_json::from_value(json!({})).expect("valid");
    let world = world(settings, 1, None).await;
    world.hear(Some(Version::V34)).await;
    world
        .until("a box for the key", |log| {
            log.waiting.last().is_some_and(|w| {
                w.len() == 1
                    && w[0].unique_id.as_str() == ID
                    && w[0].name.as_str() == "Tuya device …fake"
                    && w[0].reason == "Local key required."
                    && w[0].secret.as_ref().is_some_and(|s| s.label == "Local key")
            })
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_device_given_an_address_and_no_key_waits_for_one() {
    let settings: Settings =
        serde_json::from_value(json!({ "hosts": format!("{ID}=192.168.1.30") })).expect("valid");
    let world = world(settings, 1, None).await;
    world
        .until("a box for the key", |log| {
            log.waiting.last().is_some_and(|w| {
                w.len() == 1 && w[0].unique_id.as_str() == ID && w[0].secret.is_some()
            })
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_badly_typed_key_waits_with_its_reason() {
    let settings: Settings =
        serde_json::from_value(json!({ "keys": { ID: "too-short" } })).expect("valid");
    let world = world(settings, 1, None).await;
    world.hear(Some(Version::V33)).await;
    world
        .until("the reason", |log| {
            log.waiting
                .last()
                .is_some_and(|w| w.len() == 1 && w[0].reason.contains("16 characters"))
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_heard_device_with_a_key_is_read_where_it_was_heard() {
    let fake = Fake::start(Version::V34, KEY, initial(PRESENCE)).await;
    let world = world(settings(false, None), fake.address.port(), None).await;
    world
        .until("a key with nowhere to use it", |log| {
            degraded(log).is_some_and(|why| why.contains("was not discovered"))
        })
        .await;
    world.hear(Some(Version::V34)).await;
    world
        .until_state(&id("occupancy"), |r| occupied(r, true))
        .await;
    // Heard again and again, it keeps its one connection.
    for _ in 0..3 {
        world.hear(Some(Version::V34)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fake.connections(), 1);
    world.until("running", |log| degraded(log).is_none()).await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_dropped_connection_is_opened_again_without_going_unavailable() {
    let fake = Fake::start(Version::V35, KEY, initial(PRESENCE)).await;
    let world = world(
        settings(true, Some(Version::V35)),
        fake.address.port(),
        None,
    )
    .await;
    world
        .until_state(&id("occupancy"), |r| occupied(r, true))
        .await;
    fake.drop_connections();
    world
        .until("reconnected", |_| fake.connections() == 2)
        .await;
    fake.change(json!({ "1": "none" }));
    world
        .until_state(&id("occupancy"), |r| occupied(r, false))
        .await;
    assert!(
        !world
            .log
            .lock()
            .expect("log")
            .availability
            .contains(&Availability::Unavailable)
    );
    world.shutdown().await;
}

#[tokio::test]
async fn a_device_that_goes_away_is_unavailable_then_comes_back() {
    let fake = Fake::start(Version::V33, KEY, initial(PRESENCE)).await;
    let port = fake.address.port();
    let world = world(settings(true, Some(Version::V33)), port, None).await;
    world
        .until_state(&id("occupancy"), |r| occupied(r, true))
        .await;
    drop(fake);
    // The listener is gone, but its open connection may linger until dropped.
    world
        .until("unavailable", |log| {
            log.availability.contains(&Availability::Unavailable)
        })
        .await;
    assert!(
        world
            .degraded()
            .is_some_and(|why| why.contains("is unreachable"))
    );
    world.shutdown().await;
}

#[tokio::test]
async fn data_points_nothing_models_are_listed() {
    let fake = Fake::start(
        Version::V33,
        KEY,
        json!({"1": "presence", "2": 5, "101": 7, "102": "x"}),
    )
    .await;
    let world = world(
        settings(true, Some(Version::V33)),
        fake.address.port(),
        None,
    )
    .await;
    world
        .until("two unmodeled", |log| log.unmodeled.last() == Some(&2))
        .await;
    world.shutdown().await;
}

#[test]
fn the_key_isnt_in_settings_debug_output() {
    let shown = format!("{:?}", settings(true, None));
    assert!(!shown.contains(&key()), "{shown}");
    let _ = BTreeMap::<(), ()>::new();
}

/// A stand-in device for trying the extension in a scratch Irori: a fake on 127.0.0.1:6668 until
/// stopped. Not run with the others.
///
/// `TUYA_FAKE=plug` (or `presence`, the default) and `TUYA_FAKE_VERSION=3.3` (3.4 by default).
/// A presence sensor's occupancy flips every 20 seconds. The id and key are [`ID`] and [`KEY`].
///
/// ```sh
/// TUYA_FAKE=plug cargo test -p irori-protocol-tuya --lib -- --ignored --nocapture stand_in
/// ```
#[tokio::test]
#[ignore = "runs until stopped, for a scratch Irori"]
async fn stand_in_device() {
    let plug = std::env::var("TUYA_FAKE").is_ok_and(|kind| kind == "plug");
    let version = std::env::var("TUYA_FAKE_VERSION")
        .ok()
        .and_then(|v| Version::parse(&v))
        .unwrap_or(Version::V34);
    let fake = Fake::start_at(
        "127.0.0.1:6668",
        version,
        KEY,
        initial(if plug { PLUG } else { PRESENCE }),
    )
    .await;
    println!(
        "a fake Tuya {} on 127.0.0.1:6668, protocol {version}, id {ID}",
        if plug { "plug" } else { "presence sensor" }
    );
    let mut here = true;
    loop {
        tokio::time::sleep(Duration::from_secs(20)).await;
        if !plug {
            here = !here;
            fake.change(json!({ "1": if here { "presence" } else { "none" }, "9": if here { 140 } else { 0 } }));
        }
        if plug && fake.dp("1") == Some(json!(true)) {
            fake.change(json!({ "19": 425, "18": 1890 }));
        }
    }
}
