//! The protocol against a fake SwitchBot cloud on a local port.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_cloud::Secret;
use irori_protocol::host::{self, Reports};
use irori_protocol::{
    ActionAnswer, AvailabilityTarget, Filled, Health, IncomingCall, ProtocolError, ServiceError,
};
use irori_types::{
    Availability, Context, ContextId, DeviceDescription, LockCode, LockStatus, Origin, SensorValue,
    Service, ServiceCall, State, StateReport, UniqueId, Unmodeled,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::ble::control::tests::{FakeLock, Trouble};
use crate::fake::{Answer, Fake};
use crate::settings::{Account, Settings};
use crate::signin::SignIn;
use crate::{RadioState, Timing, drive, no_source, sign};

const HUB: &str = "AABBCCDDEE01";
const METER: &str = "AABBCCDDEE02";
const LOCK: &str = "AABBCCDDEE03";

const FAST: Timing = Timing {
    recheck: Duration::from_millis(50),
    relist: Duration::from_secs(3600),
    min_gap: Duration::from_millis(20),
    per_device: Duration::ZERO,
    refused: Duration::from_secs(3600),
    heard: Duration::from_secs(600),
    reach: Duration::from_secs(60),
    confirm: Duration::from_secs(3600),
    told: Duration::from_secs(3600),
    connect: Duration::from_millis(300),
    connect_only: Duration::from_millis(300),
    answer: Duration::from_millis(300),
    follow: Duration::from_millis(20),
    stays: Duration::from_secs(3600),
    redraw: Duration::from_millis(50),
    now: noon,
};

/// 2026-10-24T12:00:00Z: the time of day doesn't change how the tests pace.
fn noon() -> u64 {
    1_792_843_200
}

#[derive(Debug, Default)]
struct Log {
    health: Vec<Health>,
    devices: Vec<DeviceDescription>,
    entities: Vec<UniqueId>,
    removed: Vec<UniqueId>,
    availability: Vec<(AvailabilityTarget, Availability)>,
    unmodeled: Vec<Unmodeled>,
    stored: BTreeMap<String, Value>,
    /// The actions it offers now.
    offered: Vec<String>,
    /// The network map, as last drawn.
    networks: Vec<irori_types::Network>,
}

struct World {
    calls: mpsc::Sender<IncomingCall>,
    actions: mpsc::Sender<irori_protocol::IncomingAction>,
    reports: Reports,
    log: Arc<Mutex<Log>>,
    states: BTreeMap<String, StateReport>,
    _stop: watch::Sender<bool>,
    drive: tokio::task::JoinHandle<Result<(), ProtocolError>>,
}

fn account() -> Account {
    Account {
        token: Secret::from("the-token".to_owned()),
        secret: Secret::from("the-secret".to_owned()),
    }
}

fn settings() -> Settings {
    Settings {
        token: Some(account().token),
        secret: Some(account().secret),
        daily_calls: 5_000,
        bluetooth: false,
        bluetooth_adapter: 0,
        bluetooth_proxies: false,
        lock_keys: BTreeMap::new(),
        remote_buttons: BTreeMap::new(),
        webhook_address: None,
    }
}

/// Starts the protocol against `fake`, with `stored` as what an earlier run kept.
async fn world(fake: Option<&Fake>, stored: BTreeMap<String, Value>, timing: Timing) -> World {
    world_hearing(fake, stored, timing, None).await
}

/// The same, with `radio` as its Bluetooth.
async fn world_hearing(
    fake: Option<&Fake>,
    stored: BTreeMap<String, Value>,
    timing: Timing,
    radio: Option<mpsc::Receiver<crate::ble::Radio>>,
) -> World {
    world_reaching(fake, stored, timing, radio, None, |_| {}).await
}

/// The same, with `lock` as the lock its Bluetooth reaches, and `change` made to its settings.
async fn world_reaching(
    fake: Option<&Fake>,
    stored: BTreeMap<String, Value>,
    timing: Timing,
    radio: Option<mpsc::Receiver<crate::ble::Radio>>,
    lock: Option<FakeLock>,
    change: impl FnOnce(&mut Settings),
) -> World {
    let (ctx, host) = host::connect();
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
                host::Op::SetNetworks(networks) => log.networks = networks,
                host::Op::SetWaiting(_)
                | host::Op::SuggestLayout(_)
                | host::Op::SetActionOpen(_, _)
                | host::Op::Ask(..)
                | host::Op::Place(..) => {}
                host::Op::SetAvailableActions(actions) => log.offered = actions,
                host::Op::Load(key, reply) => {
                    let _ = reply.send(Ok(stored.get(&key).cloned()));
                }
                host::Op::Store(key, value, reply) => {
                    match value {
                        Some(value) => log.stored.insert(key, value),
                        None => log.stored.remove(&key),
                    };
                    let _ = reply.send(Ok(()));
                }
            }
        }
    });
    // Nothing listens on port 1: a world without a stand-in reaches nothing.
    let signin = SignIn::at(fake.map_or("http://127.0.0.1:1", |fake| fake.base.as_str()));
    let settings = if fake.is_some() {
        settings()
    } else {
        Settings {
            token: None,
            secret: None,
            daily_calls: 5_000,
            bluetooth: false,
            bluetooth_adapter: 0,
            bluetooth_proxies: false,
            lock_keys: BTreeMap::new(),
            remote_buttons: BTreeMap::new(),
            webhook_address: None,
        }
    };
    // The test is the radio: a world given one hears through it.
    let mut settings = Settings {
        bluetooth: radio.is_some(),
        bluetooth_proxies: radio.is_some(),
        ..settings
    };
    change(&mut settings);
    let connector = lock.map(|lock| Arc::new(lock) as Arc<dyn crate::ble::link::Connector>);
    let drive = tokio::spawn(drive(settings, ctx, signin, radio, connector, timing));
    World {
        calls: host.calls,
        actions: host.actions,
        reports: host.reports,
        log,
        states: BTreeMap::new(),
        _stop: host.stop,
        drive,
    }
}

impl World {
    async fn until<T>(&self, what: &str, mut check: impl FnMut(&Log) -> Option<T>) -> T {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(found) = check(&self.log.lock().expect("log")) {
                return found;
            }
            assert!(tokio::time::Instant::now() < deadline, "never saw {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn health(&self, containing: &str) {
        self.until(&format!("health saying {containing:?}"), |log| {
            match log.health.last() {
                Some(Health::Degraded(why)) if why.contains(containing) => Some(()),
                _ => None,
            }
        })
        .await;
    }

    /// Waits for a state of the entity `id` that `check` accepts.
    async fn state(
        &mut self,
        id: &str,
        mut check: impl FnMut(&StateReport) -> bool,
    ) -> StateReport {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            for report in self.reports.drain() {
                self.states
                    .insert(report.unique_id.as_str().to_owned(), report);
            }
            if let Some(report) = self.states.get(id)
                && check(report)
            {
                return report.clone();
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "never saw a state for {id}"
            );
            tokio::select! {
                _ = self.reports.ready() => {}
                _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }
    }

    async fn ask(&self, entity: &str, service: Service) -> Result<(), ServiceError> {
        let (incoming, answer) = host::incoming_call(ServiceCall {
            unique_id: UniqueId::try_from(entity).expect("an entity id"),
            service,
            context: Context {
                id: context(),
                parent_id: None,
                origin: Origin::System,
            },
        });
        self.calls
            .send(incoming)
            .await
            .expect("the protocol is running");
        tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .expect("a reply in time")
            .expect("the reply was sent")
    }

    /// Sends `body` to the webhook address ending in `token`, as SwitchBot would.
    async fn send_event(&self, token: &str, body: Value) -> Result<(), String> {
        let (incoming, answer) = host::incoming_webhook(token.to_owned(), body.to_string());
        self.actions.send(incoming).await.expect("running");
        answer.await.expect("a reply")
    }

    /// Presses `action` as the page does. `wait` is the page asking what came of a code.
    async fn press(
        &self,
        action: &str,
        way: Option<&str>,
        typed: &[(&str, &str)],
        wait: bool,
    ) -> Result<ActionAnswer, String> {
        let filled = Filled {
            way: way.map(str::to_owned),
            fields: typed
                .iter()
                .map(|(id, text)| ((*id).to_owned(), (*text).to_owned()))
                .collect(),
        };
        let (incoming, answer) = host::incoming_action_told(action.to_owned(), filled, wait);
        assert!(!format!("{incoming:?}").contains(PASSWORD));
        self.actions.send(incoming).await.expect("running");
        tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .expect("a reply in time")
            .expect("the reply was sent")
    }

    async fn with_password(&self, password: &str) -> Result<ActionAnswer, String> {
        let typed = [("email", EMAIL), ("password", password)];
        self.press("sign_in", Some("password"), &typed, false).await
    }

    async fn offers(&self, actions: &[&str]) {
        self.until(&format!("the actions {actions:?}"), |log| {
            (log.offered == actions).then_some(())
        })
        .await;
    }

    /// Tells it that it's about to be removed.
    async fn remove(&self) -> Result<(), String> {
        let (incoming, answer) = host::incoming_removing();
        self.actions.send(incoming).await.expect("running");
        answer.await.expect("a reply")
    }

    async fn shutdown(self) {
        drop(self._stop);
        drop(self.calls);
        drop(self.actions);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.drive).await;
    }
}

fn context() -> ContextId {
    ContextId::try_from("01K5B2Q9A1B2C3D4E5F6G7H8J9").expect("context")
}

fn listing() -> Answer {
    Answer::ok(json!({
        "deviceList": [
            { "deviceId": METER.to_ascii_lowercase(), "deviceName": "Bedroom", "deviceType": "Meter", "hubDeviceId": HUB },
            { "deviceId": HUB, "deviceName": "Hall hub", "deviceType": "Hub Mini", "hubDeviceId": "000000000000" },
            { "deviceId": LOCK, "deviceName": "Front door", "deviceType": "Smart Lock Pro", "hubDeviceId": HUB },
            { "deviceId": "AABBCCDDEE04", "deviceName": "Desk lamp", "deviceType": "Color Bulb", "hubDeviceId": "000000000000" }
        ],
        "infraredRemoteList": [
            { "deviceId": "01-202310", "deviceName": "Living room TV", "remoteType": "TV", "hubDeviceId": HUB }
        ]
    }))
}

async fn home() -> Fake {
    let fake = Fake::start().await;
    fake.with(|state| {
        state.devices = Some(listing());
        state.status.insert(
            METER.into(),
            Answer::ok(
                json!({ "temperature": 21.5, "humidity": 40, "battery": 90, "version": "V2.1" }),
            ),
        );
        state.status.insert(
            LOCK.into(),
            Answer::ok(json!({ "lockState": "unlocked", "doorState": "closed", "battery": 80 })),
        );
    });
    fake
}

fn lock_status(report: &StateReport) -> Option<LockStatus> {
    match &report.state {
        Some(State::Lock(lock)) => Some(lock.state),
        _ => None,
    }
}

#[tokio::test]
async fn devices_in_the_account_are_described_through_their_hub_and_read() {
    let fake = home().await;
    let mut world = world(Some(&fake), BTreeMap::new(), FAST).await;

    let devices = world
        .until("the devices", |log| {
            (log.devices.len() >= 4).then(|| log.devices.clone())
        })
        .await;
    assert_eq!(
        devices[0].unique_id.as_str(),
        HUB,
        "the hub is described first"
    );
    let meter = devices
        .iter()
        .find(|d| d.unique_id.as_str() == METER)
        .expect("the meter, its id upper case");
    assert_eq!(
        meter.via_device_unique_id.as_ref().map(UniqueId::as_str),
        Some(HUB)
    );
    assert_eq!(meter.manufacturer.as_deref(), Some("SwitchBot"));

    let temperature = world
        .state(&format!("{METER}:temperature"), |r| r.state.is_some())
        .await;
    assert!(matches!(
        temperature.state,
        Some(State::Sensor(ref sensor)) if sensor.value == SensorValue::Number(21.5)
    ));
    assert!(!temperature.replayed);
    let lock = world
        .state(&format!("{LOCK}:main"), |r| lock_status(r).is_some())
        .await;
    assert_eq!(lock_status(&lock), Some(LockStatus::Unlocked));

    // The bulb is listed as found but not usable.
    let unmodeled = world
        .until("one unmodeled", |log| {
            (log.unmodeled.len() == 1).then(|| log.unmodeled.clone())
        })
        .await;
    assert_eq!(unmodeled[0].platform.as_str(), "color_bulb");

    // Every request is signed: the token, the time, a nonce, and their HMAC.
    let request = fake.requests().into_iter().next().expect("a request");
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        Some("the-token")
    );
    let t: u128 = request.headers["t"].parse().expect("t in milliseconds");
    let expected = sign::sign(&account(), t, &request.headers["nonce"]);
    assert_eq!(request.headers.get("sign"), Some(&expected.sign));

    // The hub has nothing to read and isn't polled.
    assert!(!fake.requests().iter().any(|r| r.path.contains(HUB)));
    world
        .until("running", |log| {
            (log.health.last() == Some(&Health::Running)).then_some(())
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_command_goes_out_and_the_device_is_read_again_on_its_behalf() {
    let fake = home().await;
    let mut world = world(Some(&fake), BTreeMap::new(), FAST).await;
    let lock = format!("{LOCK}:main");
    world
        .state(&lock, |r| lock_status(r) == Some(LockStatus::Unlocked))
        .await;

    fake.with(|state| {
        state.status.insert(
            LOCK.into(),
            Answer::ok(json!({ "lockState": "locked", "doorState": "closed", "battery": 80 })),
        );
    });
    world
        .ask(&lock, Service::LockLock(LockCode::default()))
        .await
        .expect("SwitchBot took it");
    let command = fake
        .requests()
        .into_iter()
        .find(|r| r.method == "POST")
        .expect("a command");
    assert_eq!(command.path, format!("/v1.1/devices/{LOCK}/commands"));
    assert_eq!(
        command.body,
        json!({ "commandType": "command", "command": "lock", "parameter": "default" })
    );

    let report = world
        .state(&lock, |r| lock_status(r) == Some(LockStatus::Locked))
        .await;
    assert_eq!(
        report.caused_by,
        Some(context()),
        "the re-read is on behalf of the call"
    );
    world.shutdown().await;
}

#[tokio::test]
async fn an_offline_device_is_unavailable_and_its_command_says_so() {
    let fake = home().await;
    fake.with(|state| {
        state.status.insert(LOCK.into(), Answer::code(161));
        state.commands.insert(LOCK.into(), Answer::code(161));
    });
    let world = world(Some(&fake), BTreeMap::new(), FAST).await;
    world
        .until("the lock unavailable", |log| {
            log.availability
                .iter()
                .any(|(target, availability)| {
                    matches!(target, AvailabilityTarget::Device(id) if id.as_str() == LOCK)
                        && *availability == Availability::Unavailable
                })
                .then_some(())
        })
        .await;
    let error = world
        .ask(
            &format!("{LOCK}:main"),
            Service::LockLock(LockCode::default()),
        )
        .await
        .expect_err("the lock is offline");
    assert_eq!(error, ServiceError::unavailable("the device is offline"));
    world.shutdown().await;
}

#[tokio::test]
async fn a_token_that_never_worked_is_reported_as_refused() {
    let fake = Fake::start().await;
    fake.with(|state| state.devices = Some(Answer::http(401)));
    let world = world(Some(&fake), BTreeMap::new(), FAST).await;
    world.health("Sign in to SwitchBot again").await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_refusal_after_the_token_worked_today_means_the_calls_ran_out() {
    let fake = Fake::start().await;
    fake.with(|state| state.devices = Some(Answer::http(401)));
    let today = noon() / 86_400;
    let ledger = json!({
        "budget": irori_cloud::Budget::new(irori_cloud::Period::Day, 5_000, noon()),
        "worked_on": today,
    });
    let world = world(
        Some(&fake),
        BTreeMap::from([("ledger".into(), ledger)]),
        FAST,
    )
    .await;
    world.health("used up").await;
    let stored = world
        .until("the ledger stored", |log| log.stored.get("ledger").cloned())
        .await;
    assert_eq!(
        stored["budget"]["spent"],
        json!(5_000),
        "the day counts as spent"
    );
    world.shutdown().await;
}

#[tokio::test]
async fn without_an_account_it_asks_for_the_token() {
    let world = world(None, BTreeMap::new(), FAST).await;
    world.health("Sign in to SwitchBot").await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_restart_on_a_spent_day_still_shows_the_last_readings() {
    // Home Assistant used up the day's calls, and Irori starts again: SwitchBot refuses even the
    // device list until midnight UTC. The devices and readings the last run kept show meanwhile.
    let fake = Fake::start().await;
    fake.with(|state| state.devices = Some(Answer::http(401)));
    let stored = BTreeMap::from([
        (
            "ledger".to_owned(),
            json!({
                "budget": irori_cloud::Budget::new(irori_cloud::Period::Day, 5_000, noon()),
                "worked_on": noon() / 86_400,
            }),
        ),
        (
            "devices".to_owned(),
            json!([
                {
                    "listed": { "id": METER, "name": "Bedroom", "device_type": "Meter", "hub": HUB },
                    "reading": { "temperature": 19.0 }
                },
                {
                    "listed": { "id": HUB, "name": "Hall hub", "device_type": "Hub Mini", "hub": null },
                    "reading": {}
                }
            ]),
        ),
    ]);
    let mut world = world(Some(&fake), stored, FAST).await;
    let report = world
        .state(&format!("{METER}:temperature"), |r| r.state.is_some())
        .await;
    assert!(report.replayed);
    let devices = world
        .until("both devices", |log| {
            (log.devices.len() == 2).then(|| log.devices.clone())
        })
        .await;
    assert_eq!(
        devices[0].unique_id.as_str(),
        HUB,
        "the hub first, as at a listing"
    );
    world.health("used up").await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_hub_going_offline_takes_its_devices_with_it_and_says_so() {
    let fake = home().await;
    fake.with(|state| {
        state.status.insert(METER.into(), Answer::code(171));
        state.status.insert(LOCK.into(), Answer::code(171));
    });
    let world = world(Some(&fake), BTreeMap::new(), FAST).await;
    let down = |log: &Log, id: &str| {
        log.availability.iter().any(|(target, availability)| {
            matches!(target, AvailabilityTarget::Device(device) if device.as_str() == id)
                && *availability == Availability::Unavailable
        })
    };
    world
        .until("the meter and its hub unavailable", |log| {
            (down(log, METER) && down(log, HUB)).then_some(())
        })
        .await;
    world.health("The hub Hall hub is offline").await;

    // The hub is back: its devices answer again.
    fake.with(|state| {
        state.status.insert(
            METER.into(),
            Answer::ok(json!({ "temperature": 21.5, "humidity": 40, "battery": 90 })),
        );
        state.status.insert(
            LOCK.into(),
            Answer::ok(json!({ "lockState": "locked", "doorState": "closed", "battery": 80 })),
        );
    });
    world
        .until("running again", |log| {
            (log.health.last() == Some(&Health::Running)).then_some(())
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_device_deleted_in_the_app_is_removed_at_the_next_listing() {
    let fake = home().await;
    let world = world(
        Some(&fake),
        BTreeMap::new(),
        Timing {
            relist: Duration::from_millis(200),
            ..FAST
        },
    )
    .await;
    world
        .until("the meter", |log| {
            log.devices
                .iter()
                .any(|d| d.unique_id.as_str() == METER)
                .then_some(())
        })
        .await;
    fake.with(|state| {
        state.devices = Some(Answer::ok(json!({
            "deviceList": [
                { "deviceId": HUB, "deviceName": "Hall hub", "deviceType": "Hub Mini", "hubDeviceId": "000000000000" },
                { "deviceId": LOCK, "deviceName": "Front door", "deviceType": "Smart Lock Pro", "hubDeviceId": HUB }
            ]
        })));
    });
    world
        .until("the meter removed", |log| {
            log.removed
                .iter()
                .any(|id| id.as_str() == METER)
                .then_some(())
        })
        .await;
    world.shutdown().await;
}

/// An advert from a Meter Pro CO2 with `mac`, saying 22.9 °C.
fn meter_advert(mac: &str) -> crate::ble::Advert {
    let mut data: Vec<u8> = (0..6)
        .map(|i| u8::from_str_radix(&mac[i * 2..i * 2 + 2], 16).expect("hex"))
        .collect();
    data.extend([0x3f, 0x4c, 0x09, 0x96, 0x3c, 0x00, 0x1a, 0x04, 0x4d, 0x20]);
    crate::ble::Advert {
        address: Some([0; 6]),
        manufacturer: BTreeMap::from([(crate::ble::advert::COMPANY, data)]),
        service: BTreeMap::from([(
            crate::ble::advert::SERVICE.to_owned(),
            vec![0x35, 0x00, 0x4c],
        )]),
        rssi: Some(-70),
    }
}

#[tokio::test]
async fn a_device_heard_nearby_is_read_from_its_adverts_and_not_polled() {
    let fake = home().await;
    fake.with(|state| {
        let mut list = listing();
        list.body["deviceList"]
            .as_array_mut()
            .expect("a list")
            .push(json!({ "deviceId": "AABBCCDDEE05", "deviceName": "Office", "deviceType": "MeterPro(CO2)", "hubDeviceId": "000000000000" }));
        state.devices = Some(list);
        state.status_delay = Duration::from_millis(200);
    });
    let (radio, heard) = mpsc::channel(8);
    let mut world = world_hearing(Some(&fake), BTreeMap::new(), FAST, Some(heard)).await;
    world
        .until("the office meter", |log| {
            log.devices
                .iter()
                .any(|d| d.unique_id.as_str() == "AABBCCDDEE05")
                .then_some(())
        })
        .await;
    radio
        .send(crate::ble::Radio::Advert(meter_advert("AABBCCDDEE05")))
        .await
        .expect("listening");
    // A neighbour's meter, not in the account, is theirs.
    radio
        .send(crate::ble::Radio::Advert(meter_advert("FFEEDDCCBB99")))
        .await
        .expect("listening");
    let co2 = world.state("AABBCCDDEE05:co2", |r| r.state.is_some()).await;
    assert!(matches!(
        co2.state,
        Some(State::Sensor(ref sensor)) if sensor.value == SensorValue::Number(1101.0)
    ));
    // The sweep reads the listed devices one at a time, each answer taking 200 ms; the office
    // meter, listed last and heard long before its turn, isn't asked.
    world
        .state(&format!("{LOCK}:main"), |r| lock_status(r).is_some())
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !fake
            .requests()
            .iter()
            .any(|r| r.path.contains("AABBCCDDEE05")),
        "a device heard nearby is not polled"
    );
    let neighbour = world
        .log
        .lock()
        .expect("log")
        .devices
        .iter()
        .any(|d| d.unique_id.as_str() == "FFEEDDCCBB99");
    assert!(!neighbour, "a neighbour's device is not taken");
    world.shutdown().await;
}

#[tokio::test]
async fn without_an_account_bluetooth_alone_finds_and_reads_devices() {
    let (radio, heard) = mpsc::channel(8);
    let mut world = world_hearing(None, BTreeMap::new(), FAST, Some(heard)).await;
    radio
        .send(crate::ble::Radio::Advert(meter_advert("AABBCCDDEE07")))
        .await
        .expect("listening");
    let temperature = world
        .state("AABBCCDDEE07:temperature", |r| r.state.is_some())
        .await;
    assert!(matches!(
        temperature.state,
        Some(State::Sensor(ref sensor)) if sensor.value == SensorValue::Number(22.9)
    ));
    let device = world
        .until("the meter described", |log| log.devices.first().cloned())
        .await;
    assert_eq!(device.model.as_deref(), Some("Meter Pro CO2"));
    world
        .until("running", |log| {
            (log.health.last() == Some(&Health::Running)).then_some(())
        })
        .await;

    // Bluetooth failing, with no account to fall back on, is trouble.
    radio
        .send(crate::ble::Radio::Failed(
            "no Bluetooth adapter found".into(),
        ))
        .await
        .expect("listening");
    world
        .health("Bluetooth is not working (no Bluetooth adapter found)")
        .await;
    // Both other ways to reach the devices are offered.
    world.health("sign in to SwitchBot").await;
    world.health("or list a Bluetooth proxy").await;

    // A retry that scans again is working again, before anything is heard.
    radio
        .send(crate::ble::Radio::Listening)
        .await
        .expect("listening");
    world
        .until("running again", |log| {
            (log.health.last() == Some(&Health::Running)).then_some(())
        })
        .await;
    world.shutdown().await;
}

/// Out of this machine's range, a device heard through an ESPHome Bluetooth proxy is found and
/// read the same way, and the extension works with no radio of its own.
#[tokio::test]
async fn a_device_heard_through_a_proxy_is_read_without_a_radio_of_its_own() {
    let (radio, heard) = mpsc::channel(8);
    let mut world = world_hearing(None, BTreeMap::new(), FAST, Some(heard)).await;
    radio
        .send(crate::ble::Radio::Failed(
            "no Bluetooth adapter found".into(),
        ))
        .await
        .expect("listening");
    world
        .health("Bluetooth is not working (no Bluetooth adapter found)")
        .await;

    radio
        .send(crate::ble::Radio::Proxies(vec![crate::ble::Proxy {
            device: "11:22:33:44:55:66".into(),
            name: "Hall proxy".into(),
            host: Some("hall-proxy.local".into()),
            online: true,
        }]))
        .await
        .expect("listening");
    // A proxy gives the radio's real address, which must be the one the advert names.
    let mut advert = meter_advert("AABBCCDDEE08");
    advert.address = Some([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x08]);
    radio
        .send(crate::ble::Radio::Proxied {
            advert,
            proxy: "11:22:33:44:55:66".into(),
            age: Duration::ZERO,
        })
        .await
        .expect("listening");
    let temperature = world
        .state("AABBCCDDEE08:temperature", |r| r.state.is_some())
        .await;
    assert!(matches!(
        temperature.state,
        Some(State::Sensor(ref sensor)) if sensor.value == SensorValue::Number(22.9)
    ));
    world
        .until("running, through the proxy", |log| {
            (log.health.last() == Some(&Health::Running)).then_some(())
        })
        .await;

    // The proxy going offline is what's wrong then, not that none is listed.
    let hall = |online| {
        crate::ble::Radio::Proxies(vec![crate::ble::Proxy {
            device: "11:22:33:44:55:66".into(),
            name: "Hall proxy".into(),
            host: Some("hall-proxy.local".into()),
            online,
        }])
    };
    radio.send(hall(false)).await.expect("listening");
    world
        .health("The ESPHome Bluetooth proxies are offline")
        .await;
    radio.send(hall(true)).await.expect("listening");

    // An advert naming one device from another's address is refused through a proxy too.
    let mut impostor = meter_advert("AABBCCDDEE09");
    impostor.address = Some([0x02, 0, 0, 0, 0, 0x09]);
    radio
        .send(crate::ble::Radio::Proxied {
            advert: impostor,
            proxy: "11:22:33:44:55:66".into(),
            age: Duration::ZERO,
        })
        .await
        .expect("listening");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !world
            .log
            .lock()
            .expect("log")
            .devices
            .iter()
            .any(|d| d.unique_id.as_str() == "AABBCCDDEE09")
    );
    world.shutdown().await;
}

/// A proxy's advert is dated by the age ESPHome reports: one older than a device counts as
/// nearby is dropped, and one older than the reading already taken in doesn't replace it.
#[tokio::test]
async fn a_proxied_advert_is_dated_by_its_age() {
    let (radio, heard) = mpsc::channel(8);
    let mut world = world_hearing(None, BTreeMap::new(), FAST, Some(heard)).await;
    let proxied = |mac: &str, address: [u8; 6], tenths: u8, whole: u8, age: Duration| {
        let mut advert = meter_advert(mac);
        advert.address = Some(address);
        let data = advert
            .manufacturer
            .get_mut(&crate::ble::advert::COMPANY)
            .expect("manufacturer data");
        data[8] = tenths;
        data[9] = whole | 0x80;
        crate::ble::Radio::Proxied {
            advert,
            proxy: "11:22:33:44:55:66".into(),
            age,
        }
    };
    let address = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x10];
    // 21.4 °C, just heard.
    radio
        .send(proxied("AABBCCDDEE10", address, 4, 21, Duration::ZERO))
        .await
        .expect("listening");
    world
        .state("AABBCCDDEE10:temperature", |r| {
            matches!(r.state, Some(State::Sensor(ref s)) if s.value == SensorValue::Number(21.4))
        })
        .await;
    // 21.3 °C from a second earlier arrives after it: the reading stays.
    radio
        .send(proxied(
            "AABBCCDDEE10",
            address,
            3,
            21,
            Duration::from_secs(1),
        ))
        .await
        .expect("listening");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let temperature = world.state("AABBCCDDEE10:temperature", |_| true).await;
    assert!(
        matches!(temperature.state, Some(State::Sensor(ref s)) if s.value == SensorValue::Number(21.4)),
        "{temperature:?}"
    );

    // A device last heard longer ago than `heard` isn't found at all.
    radio
        .send(proxied(
            "AABBCCDDEE11",
            [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x11],
            0,
            20,
            FAST.heard + Duration::from_secs(1),
        ))
        .await
        .expect("listening");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !world
            .log
            .lock()
            .expect("log")
            .devices
            .iter()
            .any(|d| d.unique_id.as_str() == "AABBCCDDEE11")
    );
    world.shutdown().await;
}

/// A proxy repeating an advert older than one it already gave doesn't change that proxy's link
/// on the map: the newer signal stays.
#[tokio::test]
async fn an_older_repeat_from_a_proxy_leaves_its_newer_signal_on_the_map() {
    let (radio, heard) = mpsc::channel(8);
    let world = world_hearing(None, BTreeMap::new(), FAST, Some(heard)).await;
    radio
        .send(crate::ble::Radio::Proxies(vec![crate::ble::Proxy {
            device: "11:22:33:44:55:66".into(),
            name: "Hall proxy".into(),
            host: Some("hall-proxy.local".into()),
            online: true,
        }]))
        .await
        .expect("listening");
    let proxied = |rssi: i16, age: Duration| {
        let mut advert = meter_advert("AABBCCDDEE12");
        advert.address = Some([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x12]);
        advert.rssi = Some(rssi);
        crate::ble::Radio::Proxied {
            advert,
            proxy: "11:22:33:44:55:66".into(),
            age,
        }
    };
    let signal = |log: &Log| {
        log.networks
            .iter()
            .flat_map(|network| &network.links)
            .find(|link| link.from.contains("AABBCCDDEE12") || link.to.contains("AABBCCDDEE12"))
            .and_then(|link| link.reading.clone())
    };
    radio
        .send(proxied(-55, Duration::ZERO))
        .await
        .expect("listening");
    world
        .until("the proxy's link drawn at -55 dBm", |log| {
            (signal(log).as_deref() == Some("-55 dBm")).then_some(())
        })
        .await;
    // From two seconds earlier, much weaker: a different quality, so it would be redrawn.
    radio
        .send(proxied(-95, Duration::from_secs(2)))
        .await
        .expect("listening");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        signal(&world.log.lock().expect("log")).as_deref(),
        Some("-55 dBm")
    );
    world.shutdown().await;
}

/// Two proxies hear one meter, and each in turn is the one that passes a change on. The map lists
/// that proxy's link first, and has it before the change is reported.
#[tokio::test]
async fn the_map_says_which_proxy_passed_the_last_change_on() {
    let (radio, heard) = mpsc::channel(8);
    let world = world_hearing(None, BTreeMap::new(), FAST, Some(heard)).await;
    let proxy = |device: &str| crate::ble::Proxy {
        device: device.into(),
        name: format!("Proxy {device}"),
        host: None,
        online: true,
    };
    radio
        .send(crate::ble::Radio::Proxies(vec![proxy("aa"), proxy("bb")]))
        .await
        .expect("listening");
    let first = |log: &Log| {
        log.networks
            .iter()
            .flat_map(|network| &network.links)
            .find(|link| link.from == "AABBCCDDEE12")
            .map(|link| link.to.clone())
    };
    // A battery level, and who passes it on. The same level again, by the other, is no change.
    for (battery, by, way) in [
        (76, "aa", "proxy:aa"),
        (76, "bb", "proxy:aa"),
        (75, "bb", "proxy:bb"),
        (74, "aa", "proxy:aa"),
    ] {
        let mut advert = meter_advert("AABBCCDDEE12");
        advert.address = Some([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x12]);
        advert.service.insert(
            crate::ble::advert::SERVICE.to_owned(),
            vec![0x35, 0, battery],
        );
        radio
            .send(crate::ble::Radio::Proxied {
                advert,
                proxy: by.into(),
                age: Duration::ZERO,
            })
            .await
            .expect("listening");
        world
            .until("the way the change came", |log| {
                (first(log).as_deref() == Some(way)).then_some(())
            })
            .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = first(&world.log.lock().expect("log"));
        assert_eq!(now.as_deref(), Some(way), "battery {battery} by {by}");
    }
    world.shutdown().await;
}

/// Adverts aren't signed, so anything in range can announce any number of devices. The list
/// of devices only Bluetooth knows stops at `MAX_HEARD`, and the first ones heard are kept.
#[tokio::test]
async fn devices_heard_over_bluetooth_stop_at_the_most_that_are_kept() {
    let (radio, heard) = mpsc::channel(8);
    let world = world_hearing(None, BTreeMap::new(), FAST, Some(heard)).await;
    for n in 0..crate::MAX_HEARD + 20 {
        radio
            .send(crate::ble::Radio::Advert(meter_advert(&format!(
                "AABBCC{n:06X}"
            ))))
            .await
            .expect("listening");
    }
    // Handled in order, so once this is reported every advert before it has been taken in.
    radio
        .send(crate::ble::Radio::Failed("stopped for the test".into()))
        .await
        .expect("listening");
    world
        .health("Bluetooth is not working (stopped for the test)")
        .await;
    let described: std::collections::BTreeSet<String> = world
        .until("devices described", |log| {
            Some(
                log.devices
                    .iter()
                    .map(|device| device.unique_id.as_str().to_owned())
                    .collect(),
            )
        })
        .await;
    assert_eq!(described.len(), crate::MAX_HEARD);
    assert!(
        described.contains("AABBCC000000"),
        "the first heard is kept"
    );
    world.shutdown().await;
}

/// A set kept so each device is logged once says yes once per address, and stops at
/// `MAX_NOTED`: then nothing more is noted or logged, however many addresses come.
#[test]
fn the_log_once_sets_stop_at_the_most_they_hold() {
    let mut set = std::collections::BTreeSet::new();
    for n in 0..crate::MAX_NOTED {
        let mac = format!("AABBCC{n:06X}");
        assert!(crate::noted(&mut set, &mac, "test devices"), "{mac} is new");
        assert!(!crate::noted(&mut set, &mac, "test devices"), "{mac} again");
    }
    assert!(
        !crate::noted(&mut set, "112233445566", "test devices"),
        "full"
    );
    assert_eq!(set.len(), crate::MAX_NOTED);
    assert!(set.contains("AABBCC000000"), "the first is still there");
}

/// `count` devices only Bluetooth knows, as an earlier run saved them, last heard `ago` seconds
/// before noon: `AABBCC000000` onwards.
fn heard_devices(count: usize, ago: u64) -> Vec<Value> {
    (0..count)
        .map(|n| {
            json!({
                "listed": { "id": format!("AABBCC{n:06X}"), "name": "Meter", "device_type": "Meter", "hub": null },
                "reading": {},
                "from_cloud": false,
                "heard_at": noon() - ago
            })
        })
        .collect()
}

/// Sends each advert, then waits until every one has been taken in.
async fn hear_all(world: &World, radio: &mpsc::Sender<crate::ble::Radio>, macs: &[&str]) {
    for mac in macs {
        radio
            .send(crate::ble::Radio::Advert(meter_advert(mac)))
            .await
            .expect("listening");
    }
    // Handled in order, so once this is reported every advert before it has been taken in.
    radio
        .send(crate::ble::Radio::Failed("stopped for the test".into()))
        .await
        .expect("listening");
    world
        .health("Bluetooth is not working (stopped for the test)")
        .await;
    let mut log = world.log.lock().expect("log");
    log.health.clear();
}

/// How many times the device `id` was described.
fn times_described(world: &World, id: &str) -> usize {
    let log = world.log.lock().expect("log");
    log.devices
        .iter()
        .filter(|device| device.unique_id.as_str() == id)
        .count()
}

/// Devices the account lists, here as an earlier run saved them, don't count towards the most
/// devices kept that only Bluetooth knows.
#[tokio::test]
async fn devices_the_account_lists_dont_count_towards_the_most_heard() {
    let listed: Vec<Value> = (0..crate::MAX_HEARD + 44)
        .map(|n| {
            json!({
                "listed": { "id": format!("FFEEDD{n:06X}"), "name": "Meter", "device_type": "Meter", "hub": null },
                "reading": {},
                "from_cloud": true
            })
        })
        .collect();
    let stored = BTreeMap::from([("devices".to_owned(), json!(listed))]);
    let (radio, heard) = mpsc::channel(8);
    let world = world_hearing(None, stored, FAST, Some(heard)).await;
    let macs: Vec<String> = (0..crate::MAX_HEARD + 1)
        .map(|n| format!("AABBCC{n:06X}"))
        .collect();
    let macs: Vec<&str> = macs.iter().map(String::as_str).collect();
    hear_all(&world, &radio, &macs).await;
    let heard = {
        let log = world.log.lock().expect("log");
        log.devices
            .iter()
            .filter(|device| device.unique_id.as_str().starts_with("AABBCC"))
            .count()
    };
    assert_eq!(heard, crate::MAX_HEARD);
    world.shutdown().await;
}

/// A device someone added and the extension forgot while it wasn't running comes back when
/// heard again, even with the list full.
#[tokio::test]
async fn a_device_forgotten_before_a_restart_is_let_back_in_when_the_list_is_full() {
    let mut devices = heard_devices(crate::MAX_HEARD, 3_600);
    devices.push(json!({
        "listed": { "id": "AABBCCDDEEFF", "name": "Meter EEFF", "device_type": "Meter", "hub": null },
        "reading": {},
        "from_cloud": false,
        "heard_at": noon() - 2 * 86_400
    }));
    let stored = BTreeMap::from([("devices".to_owned(), json!(devices))]);
    let (radio, heard) = mpsc::channel(8);
    let world = world_hearing(None, stored, FAST, Some(heard)).await;
    hear_all(&world, &radio, &["AABBCCDDEEFF", "112233445566"]).await;
    assert_eq!(times_described(&world, "AABBCCDDEEFF"), 1, "let back in");
    assert_eq!(
        times_described(&world, "112233445566"),
        0,
        "a new one is not"
    );
    world.shutdown().await;
}

/// The list of forgotten devices is kept between runs.
#[tokio::test]
async fn forgotten_devices_are_let_back_in_after_a_restart() {
    let stored = BTreeMap::from([
        (
            "devices".to_owned(),
            json!(heard_devices(crate::MAX_HEARD, 3_600)),
        ),
        ("let_back".to_owned(), json!(["AABBCCDDEEFF"])),
    ]);
    let (radio, heard) = mpsc::channel(8);
    let world = world_hearing(None, stored, FAST, Some(heard)).await;
    hear_all(&world, &radio, &["AABBCCDDEEFF", "112233445566"]).await;
    assert_eq!(times_described(&world, "AABBCCDDEEFF"), 1, "let back in");
    assert_eq!(
        times_described(&world, "112233445566"),
        0,
        "a new one is not"
    );
    let log = Arc::clone(&world.log);
    world.shutdown().await;
    let log = log.lock().expect("log");
    assert_eq!(log.stored["let_back"], json!([]), "taken off once back");
}

/// The clock for the next test, which moves it on.
static LATER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn later() -> u64 {
    noon() + LATER.load(std::sync::atomic::Ordering::Relaxed)
}

/// With the list full, a device forgotten while running frees its place for a new one, and is
/// still let back in when heard again with the list full once more.
#[tokio::test]
async fn a_device_forgotten_while_running_frees_a_place_and_is_let_back_in() {
    // All heard an hour ago, the first a day less ten minutes ago.
    let mut devices = heard_devices(crate::MAX_HEARD, 3_600);
    devices[0]["heard_at"] = json!(noon() - 86_400 + 600);
    let stored = BTreeMap::from([("devices".to_owned(), json!(devices))]);
    let (radio, heard) = mpsc::channel(8);
    let timing = Timing { now: later, ..FAST };
    let world = world_hearing(None, stored, timing, Some(heard)).await;
    hear_all(&world, &radio, &["112233445566"]).await;
    assert_eq!(times_described(&world, "112233445566"), 0, "full");
    // Twenty minutes on, the first is past a day unheard and is forgotten at the next redraw,
    // every ten seconds.
    LATER.store(1_200, std::sync::atomic::Ordering::Relaxed);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while times_described(&world, "112233445566") == 0 {
        assert!(tokio::time::Instant::now() < deadline, "no room came back");
        tokio::time::sleep(Duration::from_millis(200)).await;
        hear_all(&world, &radio, &["112233445566"]).await;
    }
    hear_all(&world, &radio, &["AABBCC000000", "665544332211"]).await;
    assert_eq!(times_described(&world, "AABBCC000000"), 2, "let back in");
    assert_eq!(times_described(&world, "665544332211"), 0, "full again");
    world.shutdown().await;
}

#[tokio::test]
async fn a_device_only_bluetooth_knew_is_forgotten_after_a_day_unheard() {
    let now = noon();
    let stored = BTreeMap::from([(
        "devices".to_owned(),
        json!([
            {
                "listed": { "id": "AABBCCDDEE08", "name": "Meter 0008", "device_type": "Meter", "hub": null },
                "reading": { "temperature": 21.0 },
                "from_cloud": false,
                "heard_at": now - 3_600
            },
            {
                "listed": { "id": "AABBCCDDEE09", "name": "Meter 0009", "device_type": "Meter", "hub": null },
                "reading": { "temperature": 18.0 },
                "from_cloud": false,
                "heard_at": now - 2 * 86_400
            }
        ]),
    )]);
    let (_radio, heard) = mpsc::channel(8);
    let mut world = world_hearing(None, stored, FAST, Some(heard)).await;
    world
        .state("AABBCCDDEE08:temperature", |r| r.state.is_some())
        .await;
    let log = Arc::clone(&world.log);
    world.shutdown().await;
    let log = log.lock().expect("log");
    let described: Vec<&str> = log.devices.iter().map(|d| d.unique_id.as_str()).collect();
    assert_eq!(
        described,
        ["AABBCCDDEE08"],
        "the one unheard for two days is not replayed"
    );
    let kept = &log.stored["devices"];
    assert_eq!(kept.as_array().map(Vec::len), Some(1), "{kept:#}");
    assert_eq!(kept[0]["listed"]["id"], "AABBCCDDEE08");
}

#[tokio::test]
async fn a_device_that_keeps_answering_152_asks_for_one_fresh_list_not_one_each_time() {
    let fake = home().await;
    fake.with(|state| {
        state.status.insert(LOCK.into(), Answer::code(152));
    });
    let world = world(Some(&fake), BTreeMap::new(), FAST).await;
    let lock = format!("{LOCK}:main");
    let reads = || {
        fake.requests()
            .iter()
            .filter(|r| r.method == "GET" && r.path.contains(LOCK))
            .count()
    };
    world
        .until("the first read", |_| (reads() >= 1).then_some(()))
        .await;
    // Each command is followed by a read, which SwitchBot answers with 152 again.
    for _ in 0..3 {
        world
            .ask(&lock, Service::LockLock(LockCode::default()))
            .await
            .expect("SwitchBot took it");
    }
    world
        .until("the re-reads", |_| (reads() >= 4).then_some(()))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let lists = fake
        .requests()
        .iter()
        .filter(|r| r.path == "/v1.1/devices")
        .count();
    assert_eq!(
        lists, 2,
        "the first list, and one more for the missing device"
    );
    world.shutdown().await;
}

/// An advert from the front door's Lock Pro saying it's locked and the door closed, from no
/// address the radio could check: what anyone nearby could broadcast on a Mac.
fn locked_advert() -> crate::ble::Advert {
    let mut data: Vec<u8> = (0..6)
        .map(|i| u8::from_str_radix(&LOCK[i * 2..i * 2 + 2], 16).expect("hex"))
        .collect();
    data.extend([0x1d, 0x82, 0x08, 0x64, 0x00, 0x00]);
    crate::ble::Advert {
        address: Some([0; 6]),
        manufacturer: BTreeMap::from([(crate::ble::advert::COMPANY, data)]),
        service: BTreeMap::from([(
            crate::ble::advert::SERVICE.to_owned(),
            vec![0x24, 0x80, 0x64],
        )]),
        rssi: Some(-60),
    }
}

#[tokio::test]
async fn a_lock_whose_adverts_the_cloud_contradicts_goes_by_the_cloud() {
    // The cloud says the front door is unlocked.
    let fake = home().await;
    let (radio, heard) = mpsc::channel(8);
    // Ten seconds before midnight UTC, so the day's calls allow polling every few milliseconds.
    fn late() -> u64 {
        noon() + 43_190
    }
    let timing = Timing {
        confirm: Duration::from_millis(300),
        now: late,
        ..FAST
    };
    let nearby = FakeLock::default();
    let mut world = world_reaching(
        Some(&fake),
        BTreeMap::new(),
        timing,
        Some(heard),
        Some(nearby.clone()),
        |settings| {
            settings
                .lock_keys
                .insert(LOCK.into(), Ok(LOCK_KEY.parse().expect("a key")));
        },
    )
    .await;
    let lock = format!("{LOCK}:main");
    world
        .state(&lock, |r| lock_status(r) == Some(LockStatus::Unlocked))
        .await;

    // Something nearby says it's locked: believed at first.
    radio
        .send(crate::ble::Radio::Advert(locked_advert()))
        .await
        .expect("listening");
    world
        .state(&lock, |r| lock_status(r) == Some(LockStatus::Locked))
        .await;
    // Though heard nearby, the lock is still read from the cloud, which wins.
    world
        .state(&lock, |r| lock_status(r) == Some(LockStatus::Unlocked))
        .await;

    // The same advert again changes nothing now. (The cloud is slowed down so that only the
    // advert could change what's reported meanwhile.)
    fake.with(|state| state.status_delay = Duration::from_secs(2));
    tokio::time::sleep(Duration::from_millis(100)).await;
    radio
        .send(crate::ble::Radio::Advert(locked_advert()))
        .await
        .expect("listening");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let reports = world.reports.drain();
    assert!(
        !reports
            .iter()
            .any(|r| r.unique_id.as_str() == lock && lock_status(r) == Some(LockStatus::Locked)),
        "an advert the cloud contradicted is left out"
    );
    // What sends such adverts gets no commands either.
    world
        .ask(&lock, Service::LockLock(LockCode::default()))
        .await
        .expect("SwitchBot took it");
    assert_eq!(commands_to_the_cloud(&fake), 1);
    assert_eq!(nearby.0.lock().expect("the lock").connects, 0);
    world.shutdown().await;
}

/// SwitchBot is a moment behind a lock that was just turned: one answer that disagrees is no
/// reason to stop believing the lock, or to stop commanding it over Bluetooth.
#[tokio::test]
async fn one_late_answer_does_not_make_a_lock_distrusted() {
    let fake = home().await;
    fake.with(|state| state.status_delay = Duration::from_millis(300));
    let (radio, heard) = mpsc::channel(8);
    let nearby = FakeLock::default();
    let mut world = world_reaching(
        Some(&fake),
        BTreeMap::new(),
        FAST,
        Some(heard),
        Some(nearby.clone()),
        |settings| {
            settings
                .lock_keys
                .insert(LOCK.into(), Ok(LOCK_KEY.parse().expect("a key")));
        },
    )
    .await;
    // The answer on its way says it's unlocked. The lock itself says it's locked.
    world
        .until("the question", |_| {
            (reads_of(&fake, LOCK) > 0).then_some(())
        })
        .await;
    radio
        .send(crate::ble::Radio::Advert(locked_advert()))
        .await
        .expect("listening");
    fake.with(|state| {
        state.status.insert(
            LOCK.into(),
            Answer::ok(json!({ "lockState": "locked", "doorState": "closed", "battery": 80 })),
        );
    });
    let lock = format!("{LOCK}:main");
    world
        .state(&lock, |r| lock_status(r) == Some(LockStatus::Locked))
        .await;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            world.reports.drain().iter().all(
                |r| r.unique_id.as_str() != lock || lock_status(r) == Some(LockStatus::Locked)
            )
        );
    }
    world
        .ask(&lock, Service::LockLock(LockCode::default()))
        .await
        .expect("the lock took it");
    assert_eq!(nearby.0.lock().expect("the lock").commands.len(), 1);
    assert_eq!(commands_to_the_cloud(&fake), 0);
    world.shutdown().await;
}

/// With nothing to read devices through, the message says only what would help: a proxy isn't
/// offered as if listing it were enough while the setting is off, nor when one is already listed.
#[test]
fn no_device_source_says_what_would_help() {
    let failed = RadioState::Failed("no adapter".into());
    for radio in [&RadioState::Off, &failed] {
        let on = no_source(radio, true, false);
        assert!(on.contains("ign in to SwitchBot"), "{on}");
        assert!(on.contains("or list a Bluetooth proxy"), "{on}");
        assert!(on.contains("requires the ESPHome extension"), "{on}");

        // Off: proxies ESPHome named don't matter, and the setting has to come on first.
        for known in [false, true] {
            let off = no_source(radio, false, known);
            assert!(
                off.contains("turn on \"Use ESPHome Bluetooth proxies\" and list"),
                "{off}"
            );
        }

        let offline = no_source(radio, true, true);
        assert!(offline.contains("proxies are offline"), "{offline}");
        assert!(!offline.contains("list a Bluetooth proxy"), "{offline}");
    }
    assert!(no_source(&failed, true, true).contains("no adapter"));
    assert!(no_source(&RadioState::Off, true, false).contains("enable Bluetooth"));
}

const LOCK_KEY: &str = "5a:000102030405060708090a0b0c0d0e0f";

/// A home whose front door lock is heard nearby and reached over Bluetooth, its bolt at `bolt`.
async fn near_the_lock(
    fake: Option<&Fake>,
    trouble: Trouble,
    key: bool,
) -> (World, FakeLock, mpsc::Sender<crate::ble::Radio>) {
    near_the_lock_at(fake, trouble, key, FAST).await
}

async fn near_the_lock_at(
    fake: Option<&Fake>,
    trouble: Trouble,
    key: bool,
    timing: Timing,
) -> (World, FakeLock, mpsc::Sender<crate::ble::Radio>) {
    let lock = FakeLock::default();
    lock.0.lock().expect("the lock").trouble = trouble;
    let (radio, heard) = mpsc::channel(8);
    let mut world = world_reaching(
        fake,
        BTreeMap::new(),
        timing,
        Some(heard),
        Some(lock.clone()),
        |settings| {
            if key {
                settings
                    .lock_keys
                    .insert(LOCK.into(), Ok(LOCK_KEY.parse().expect("a key")));
            }
        },
    )
    .await;
    if let Some(fake) = fake {
        world
            .state(&format!("{LOCK}:main"), |r| lock_status(r).is_some())
            .await;
        // From here the cloud says nothing of the bolt, so no answer already on its way
        // contradicts the advert.
        fake.with(|state| {
            state
                .status
                .insert(LOCK.into(), Answer::ok(json!({ "battery": 80 })));
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    radio
        .send(crate::ble::Radio::Advert(locked_advert()))
        .await
        .expect("listening");
    world
        .state(&format!("{LOCK}:main"), |r| {
            lock_status(r) == Some(LockStatus::Locked)
        })
        .await;
    (world, lock, radio)
}

fn commands_to_the_cloud(fake: &Fake) -> usize {
    fake.requests()
        .iter()
        .filter(|request| request.path.ends_with("/commands"))
        .count()
}

/// With no account at all, so nothing of SwitchBot's is reached, a lock near this machine is
/// unlocked and locked, and says itself where its bolt is, on the call's behalf.
#[tokio::test]
async fn a_lock_nearby_is_unlocked_and_locked_without_the_internet() {
    let (mut world, lock, _radio) = near_the_lock(None, Trouble::None, true).await;
    let main = format!("{LOCK}:main");
    for (service, bolt, action) in [
        (
            Service::LockUnlock(LockCode::default()),
            LockStatus::Unlocked,
            0xa0,
        ),
        (
            Service::LockLock(LockCode::default()),
            LockStatus::Locked,
            0x00,
        ),
        (
            Service::LockOpen(LockCode::default()),
            LockStatus::Unlocked,
            0x80,
        ),
    ] {
        world.ask(&main, service).await.expect("the lock took it");
        let report = world.state(&main, |r| lock_status(r) == Some(bolt)).await;
        assert_eq!(report.caused_by, Some(context()));
        let sent = lock.0.lock().expect("the lock").commands.last().cloned();
        assert_eq!(sent.and_then(|frame| frame.last().copied()), Some(action));
    }
    world
        .until("the lock let go of", |_| {
            (!lock.0.lock().expect("the lock").connected).then_some(())
        })
        .await;
    world.shutdown().await;
}

#[tokio::test]
async fn a_lock_nearby_spends_no_call_on_a_command() {
    let fake = home().await;
    let (world, lock, _radio) = near_the_lock(Some(&fake), Trouble::None, true).await;
    world
        .ask(
            &format!("{LOCK}:main"),
            Service::LockUnlock(LockCode::default()),
        )
        .await
        .expect("the lock took it");
    assert_eq!(lock.0.lock().expect("the lock").commands.len(), 1);
    assert_eq!(commands_to_the_cloud(&fake), 0);
    world.shutdown().await;
}

/// The cloud is used when the lock surely did nothing, and when Irori has no key for it.
#[tokio::test]
async fn a_lock_bluetooth_did_not_reach_is_commanded_through_the_cloud_once() {
    for (trouble, key) in [
        (Trouble::Unreachable, true),
        (Trouble::Silent, true),
        (Trouble::Refuses(3), true),
        (Trouble::Refuses(5), true),
        (Trouble::None, false),
    ] {
        let fake = home().await;
        let (world, lock, _radio) = near_the_lock(Some(&fake), trouble, key).await;
        world
            .ask(
                &format!("{LOCK}:main"),
                Service::LockUnlock(LockCode::default()),
            )
            .await
            .expect("SwitchBot took it");
        assert_eq!(commands_to_the_cloud(&fake), 1, "{trouble:?}");
        if !key {
            assert_eq!(lock.0.lock().expect("the lock").connects, 0);
        }
        world.shutdown().await;
    }
}

/// A command that only the cloud can carry out waits for the one before it, which is still trying
/// Bluetooth: they arrive in the order they were given.
#[tokio::test]
async fn a_command_through_the_cloud_waits_for_the_one_over_bluetooth() {
    let fake = home().await;
    let (world, _lock, _radio) = near_the_lock(Some(&fake), Trouble::Silent, true).await;
    let main = format!("{LOCK}:main");
    let (locked, opened) = tokio::join!(
        world.ask(&main, Service::LockLock(LockCode::default())),
        world.ask(&main, Service::LockOpen(LockCode::default())),
    );
    locked.expect("SwitchBot took it");
    opened.expect("SwitchBot took it");
    let sent: Vec<_> = fake
        .requests()
        .into_iter()
        .filter(|request| request.path.ends_with("/commands"))
        .map(|request| request.body["command"].clone())
        .collect();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], "lock");
    world.shutdown().await;
}

/// SwitchBot has a command and takes its time to answer. A later one doesn't overtake it over
/// Bluetooth: "open" could then be carried out after "lock".
#[tokio::test]
async fn a_command_does_not_overtake_one_switchbot_may_have() {
    let fake = home().await;
    let (world, lock, _radio) = near_the_lock(Some(&fake), Trouble::None, true).await;
    fake.with(|state| state.command_delay = Duration::from_secs(1));
    let main = format!("{LOCK}:main");
    let (opened, locked) = tokio::join!(
        world.ask(&main, Service::LockOpen(LockCode::default())),
        world.ask(&main, Service::LockLock(LockCode::default())),
    );
    opened.expect("SwitchBot took it");
    let why = locked.expect_err("the first one isn't done");
    assert!(why.message.contains("an earlier command"), "{why:?}");
    assert!(lock.0.lock().expect("the lock").commands.is_empty());
    world.shutdown().await;
}

/// With no connection to SwitchBot nothing was sent, so a lock nearby isn't kept waiting.
#[tokio::test]
async fn a_cloud_that_cannot_be_connected_to_keeps_no_lock_waiting() {
    let mut fake = home().await;
    let before = world(Some(&fake), BTreeMap::new(), FAST).await;
    before
        .until("the devices", |log| (log.devices.len() >= 4).then_some(()))
        .await;
    let log = Arc::clone(&before.log);
    before.shutdown().await;
    let stored = log.lock().expect("log").stored.clone();
    // It takes connections and never says a word, so the encryption is never set up.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    fake.base = format!("https://{}", silent.local_addr().expect("bound"));

    let lock = FakeLock::default();
    let (radio, heard) = mpsc::channel(8);
    let timing = Timing {
        connect: Duration::from_millis(4_500),
        ..FAST
    };
    let mut world = world_reaching(
        Some(&fake),
        stored,
        timing,
        Some(heard),
        Some(lock.clone()),
        |settings| {
            settings
                .lock_keys
                .insert(LOCK.into(), Ok(LOCK_KEY.parse().expect("a key")));
        },
    )
    .await;
    radio
        .send(crate::ble::Radio::Advert(locked_advert()))
        .await
        .expect("listening");
    let main = format!("{LOCK}:main");
    world
        .state(&main, |r| lock_status(r) == Some(LockStatus::Locked))
        .await;
    let (opened, locked) = tokio::join!(
        world.ask(&main, Service::LockOpen(LockCode::default())),
        world.ask(&main, Service::LockLock(LockCode::default())),
    );
    let why = opened.expect_err("no connection");
    assert!(why.message.contains("no connection"), "{why:?}");
    locked.expect("the lock took it");
    assert_eq!(lock.0.lock().expect("the lock").commands.len(), 1);
    world.shutdown().await;
}

/// The extension stops while it follows a bolt: it lets go of the lock first.
#[tokio::test]
async fn a_lock_is_let_go_of_when_the_extension_stops() {
    let timing = Timing {
        follow: Duration::from_secs(10),
        ..FAST
    };
    let (mut world, lock, _radio) = near_the_lock_at(None, Trouble::None, true, timing).await;
    let main = format!("{LOCK}:main");
    world
        .ask(&main, Service::LockUnlock(LockCode::default()))
        .await
        .expect("the lock took it");
    world
        .state(&main, |r| lock_status(r) == Some(LockStatus::Unlocking))
        .await;
    assert!(lock.0.lock().expect("the lock").connected);
    world.shutdown().await;
    assert!(!lock.0.lock().expect("the lock").connected);
}

/// The lock's own answers can't be authenticated, so they don't put off checking it in the cloud.
#[tokio::test]
async fn commands_over_bluetooth_do_not_put_off_the_check_in_the_cloud() {
    let fake = home().await;
    let timing = Timing {
        confirm: Duration::from_millis(500),
        now: just_before_midnight,
        ..FAST
    };
    let (world, _lock, _radio) = near_the_lock_at(Some(&fake), Trouble::None, true, timing).await;
    let main = format!("{LOCK}:main");
    let before = reads_of(&fake, LOCK);
    for _ in 0..8 {
        let _ = world
            .ask(&main, Service::LockLock(LockCode::default()))
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(reads_of(&fake, LOCK) > before);
    world.shutdown().await;
}

/// A command the lock may have carried out isn't sent again by any way.
#[tokio::test]
async fn a_lock_that_did_not_confirm_is_not_commanded_again() {
    let fake = home().await;
    let (world, lock, _radio) = near_the_lock(Some(&fake), Trouble::LostAfterCommand, true).await;
    let error = world
        .ask(
            &format!("{LOCK}:main"),
            Service::LockUnlock(LockCode::default()),
        )
        .await
        .expect_err("nobody knows");
    assert!(error.message.contains("did not confirm"), "{error:?}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(lock.0.lock().expect("the lock").commands.len(), 1);
    assert_eq!(commands_to_the_cloud(&fake), 0);
    world.shutdown().await;
}

/// Each failure says what to do next when there is no account to fall back on.
#[tokio::test]
async fn without_an_account_a_command_says_what_is_missing() {
    let (world, _lock, _radio) = near_the_lock(None, Trouble::None, false).await;
    let main = format!("{LOCK}:main");
    let ask = || world.ask(&main, Service::LockLock(LockCode::default()));
    let error = ask().await.expect_err("no key");
    assert!(
        error
            .message
            .contains("needs this lock's key: sign in to SwitchBot"),
        "{error:?}"
    );
    world.shutdown().await;
    let (world, _lock, _radio) = near_the_lock(None, Trouble::Unreachable, true).await;
    let error = world
        .ask(&main, Service::LockLock(LockCode::default()))
        .await
        .expect_err("out of reach");
    assert!(
        error.message.contains("could not be connected"),
        "{error:?}"
    );
    world.shutdown().await;
}

/// A hub going offline doesn't take away a lock this machine hears itself.
#[tokio::test]
async fn a_lock_heard_nearby_stays_available_when_its_hub_is_offline() {
    let fake = home().await;
    fake.with(|state| {
        state.status.insert(LOCK.into(), Answer::code(171));
        state.status.insert(METER.into(), Answer::code(171));
    });
    let (radio, heard) = mpsc::channel(8);
    let timing = Timing {
        confirm: Duration::from_millis(50),
        now: just_before_midnight,
        ..FAST
    };
    let mut world = world_hearing(Some(&fake), BTreeMap::new(), timing, Some(heard)).await;
    world.health("The hub Hall hub is offline").await;
    radio
        .send(crate::ble::Radio::Advert(locked_advert()))
        .await
        .expect("listening");
    world
        .state(&format!("{LOCK}:main"), |r| {
            lock_status(r) == Some(LockStatus::Locked)
        })
        .await;
    // Read again through the hub that is down, more than once.
    let before = reads_of(&fake, LOCK);
    world
        .until("the lock read again", |_| {
            (reads_of(&fake, LOCK) > before + 2).then_some(())
        })
        .await;
    let last = world
        .log
        .lock()
        .expect("log")
        .availability
        .iter()
        .rev()
        .find(|(target, _)| matches!(target, AvailabilityTarget::Device(id) if id.as_str() == LOCK))
        .map(|(_, availability)| *availability);
    // Never marked at all when it was heard before it was first read.
    assert_ne!(last, Some(Availability::Unavailable));
    world.shutdown().await;
}

const DOOR: &str = "AABBCCDDEE06";

/// An advert from the contact sensor `DOOR`.
fn contact_advert(open: bool) -> crate::ble::Advert {
    let mut data = vec![0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x06, 0x01];
    data.push(if open { 0x10 } else { 0x00 });
    data.extend([0; 5]);
    crate::ble::Advert {
        address: Some([0; 6]),
        manufacturer: BTreeMap::from([(crate::ble::advert::COMPANY, data)]),
        service: BTreeMap::from([(
            crate::ble::advert::SERVICE.to_owned(),
            vec![0x64, 0x00, 0x64],
        )]),
        rssi: Some(-60),
    }
}

async fn home_with_a_contact_sensor() -> Fake {
    let fake = home().await;
    fake.with(|state| {
        let mut list = listing();
        list.body["deviceList"]
            .as_array_mut()
            .expect("a list")
            .push(json!({ "deviceId": DOOR, "deviceName": "Back door", "deviceType": "Contact Sensor", "hubDeviceId": HUB }));
        state.devices = Some(list);
        state
            .status
            .insert(DOOR.into(), Answer::ok(json!({ "openState": "close", "battery": 100 })));
    });
    fake
}

fn reads_of(fake: &Fake, id: &str) -> usize {
    fake.requests()
        .iter()
        .filter(|request| request.path.contains(id) && request.path.ends_with("/status"))
        .count()
}

/// Ten seconds before midnight UTC, so the day's calls allow polling every few milliseconds.
fn just_before_midnight() -> u64 {
    noon() + 43_190
}

/// Unlike a lock, a contact sensor heard nearby is never read from the cloud, however long it
/// has been since the last time.
#[tokio::test]
async fn a_contact_sensor_heard_nearby_spends_no_calls() {
    let fake = home_with_a_contact_sensor().await;
    let (radio, heard) = mpsc::channel(8);
    let timing = Timing {
        confirm: Duration::from_millis(50),
        now: just_before_midnight,
        ..FAST
    };
    let mut world = world_hearing(Some(&fake), BTreeMap::new(), timing, Some(heard)).await;
    let contact = format!("{DOOR}:contact");
    world.state(&contact, |r| r.state.is_some()).await;
    for advert in [contact_advert(true), locked_advert()] {
        radio
            .send(crate::ble::Radio::Advert(advert))
            .await
            .expect("listening");
    }
    world
        .state(
            &contact,
            |r| matches!(&r.state, Some(State::BinarySensor(s)) if s.on),
        )
        .await;
    // Let a read already on its way arrive.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (door, lock) = (reads_of(&fake, DOOR), reads_of(&fake, LOCK));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(reads_of(&fake, DOOR), door);
    assert!(reads_of(&fake, LOCK) > lock, "the lock is still checked");
    world.shutdown().await;
}

const TV: &str = "01-202310";

/// The hub's remotes are devices with their buttons, behind the hub, and nothing ever asks
/// SwitchBot for their status.
#[tokio::test]
async fn an_infrared_remote_is_a_device_with_its_buttons() {
    let fake = home().await;
    let world = world(Some(&fake), BTreeMap::new(), FAST).await;
    let remote = world
        .until("the TV", |log| {
            log.devices
                .iter()
                .find(|d| d.unique_id.as_str() == TV)
                .cloned()
        })
        .await;
    assert_eq!(remote.name.as_str(), "Living room TV");
    assert_eq!(
        remote.via_device_unique_id.as_ref().map(UniqueId::as_str),
        Some(HUB)
    );
    let volume = format!("{TV}:volumeAdd");
    world
        .until("its buttons", |log| {
            log.entities
                .iter()
                .any(|id| id.as_str() == volume)
                .then_some(())
        })
        .await;
    world
        .ask(&volume, Service::ButtonPress)
        .await
        .expect("pressed");
    let sent = fake
        .requests()
        .into_iter()
        .find(|r| r.path == format!("/v1.1/devices/{TV}/commands"))
        .expect("a command");
    assert_eq!(
        sent.body,
        json!({ "commandType": "command", "command": "volumeAdd", "parameter": "default" })
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(reads_of(&fake, TV), 0);
    world.shutdown().await;
}

/// "Something went wrong" may still have sent the light: a power button pressed twice does
/// nothing.
#[tokio::test]
async fn an_infrared_button_is_never_pressed_twice() {
    let fake = home().await;
    fake.with(|state| {
        state.commands.insert(TV.into(), Answer::code(190));
    });
    let world = world(Some(&fake), BTreeMap::new(), FAST).await;
    let on = format!("{TV}:turnOn");
    world
        .until("its buttons", |log| {
            log.entities
                .iter()
                .any(|id| id.as_str() == on)
                .then_some(())
        })
        .await;
    world
        .ask(&on, Service::ButtonPress)
        .await
        .expect_err("SwitchBot failed");
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(commands_to_the_cloud(&fake), 1);
    world.shutdown().await;
}

/// SwitchBot lists no buttons for a remote of the type "Others". The settings name them, and a
/// button no longer named is removed after the restart that a change of settings is.
#[tokio::test]
async fn a_remotes_own_buttons_come_from_the_settings() {
    const LIGHTS: &str = "02-202310";
    let fake = home().await;
    fake.with(|state| {
        let mut list = listing();
        list.body["infraredRemoteList"] = json!([
            { "deviceId": LIGHTS, "deviceName": "Shelf lights", "remoteType": "Others", "hubDeviceId": HUB }
        ]);
        state.devices = Some(list);
    });
    let unnamed = world(Some(&fake), BTreeMap::new(), FAST).await;
    unnamed
        .until("why it has no buttons", |log| {
            log.unmodeled
                .iter()
                .any(|u| {
                    u.platform.as_str() == "infrared_remote"
                        && u.reason
                            .as_deref()
                            .is_some_and(|why| why.contains("Infrared remote buttons"))
                })
                .then_some(())
        })
        .await;
    unnamed.shutdown().await;

    let named = |names: &'static [&'static str], stored| {
        world_reaching(Some(&fake), stored, FAST, None, None, move |settings| {
            settings.remote_buttons.insert(
                "shelf lights".into(),
                names.iter().map(|name| (*name).to_owned()).collect(),
            );
        })
    };
    let first = named(&["Warm", "Cool"], BTreeMap::new()).await;
    let buttons = first
        .until("two buttons", |log| {
            let ours: Vec<UniqueId> = log
                .entities
                .iter()
                .filter(|id| id.as_str().starts_with(LIGHTS))
                .cloned()
                .collect();
            (ours.len() == 2).then_some(ours)
        })
        .await;
    first
        .ask(buttons[0].as_str(), Service::ButtonPress)
        .await
        .expect("pressed");
    let sent = fake.requests().into_iter().find(|r| r.method == "POST");
    assert_eq!(
        sent.expect("a command").body,
        json!({ "commandType": "customize", "command": "Warm", "parameter": "default" })
    );
    let log = Arc::clone(&first.log);
    first.shutdown().await;
    let stored = log.lock().expect("log").stored.clone();

    let second = named(&["Warm"], stored).await;
    second
        .until("the other button removed", |log| {
            log.removed.contains(&buttons[1]).then_some(())
        })
        .await;
    second.shutdown().await;
}

const ELSEWHERE: &str = "https://ha.example.com/api/webhook/abc";

/// A home opened at `https://home.example.com`.
async fn opened(fake: &Fake, stored: BTreeMap<String, Value>, timing: Timing) -> World {
    world_reaching(Some(fake), stored, timing, None, None, |settings| {
        settings.webhook_address = Some("https://home.example.com/".into());
    })
    .await
}

/// The end of the address SwitchBot was given, once it has it.
async fn registered(world: &World, fake: &Fake) -> String {
    let mut found = String::new();
    world
        .until("the address registered", |_| {
            fake.with(|state| found = state.webhooks.first().cloned().unwrap_or_default());
            found
                .strip_prefix("https://home.example.com/api/webhooks/switchbot/")
                .map(str::to_owned)
        })
        .await
}

fn door_event(open: bool, at: u64) -> Value {
    json!({ "eventType": "changeReport", "eventVersion": "1", "context": {
        "deviceType": "WoContact", "deviceMac": DOOR, "detectionState": "NOT_DETECTED",
        "openState": if open { "open" } else { "close" }, "timeOfSample": at
    } })
}

/// SwitchBot's events reach a contact sensor at the secret address only, in their order, and it
/// is no longer read from the cloud.
#[tokio::test]
async fn a_contact_sensor_reports_through_the_webhook_and_spends_no_calls() {
    let fake = home_with_a_contact_sensor().await;
    let timing = Timing {
        now: just_before_midnight,
        ..FAST
    };
    let mut world = opened(&fake, BTreeMap::new(), timing).await;
    let secret = registered(&world, &fake).await;
    assert_eq!(secret.len(), 64);
    let contact = format!("{DOOR}:contact");
    let open = |r: &StateReport| matches!(&r.state, Some(State::BinarySensor(s)) if s.on);
    world
        .state(&contact, |r| r.state.is_some() && !open(r))
        .await;

    for wrong in ["", "x", &"0".repeat(64)] {
        assert!(world.send_event(wrong, door_event(true, 5)).await.is_err());
    }
    world
        .send_event(&secret, door_event(true, 2_000))
        .await
        .expect("taken");
    world.state(&contact, open).await;
    let reads = {
        tokio::time::sleep(Duration::from_millis(100)).await;
        reads_of(&fake, DOOR)
    };
    // An older event that arrives late changes nothing, and neither does nonsense.
    for body in [
        door_event(false, 1_000),
        json!("nonsense"),
        json!({ "eventType": 1 }),
    ] {
        world.send_event(&secret, body).await.expect("taken");
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(reads_of(&fake, DOOR), reads);
    world.state(&contact, open).await;
    world
        .send_event(&secret, door_event(false, 3_000))
        .await
        .expect("taken");
    world
        .state(&contact, |r| r.state.is_some() && !open(r))
        .await;
    world.shutdown().await;
}

/// An account that already sends its events somewhere keeps doing so.
#[tokio::test]
async fn another_apps_webhook_is_never_replaced() {
    let fake = home().await;
    fake.with(|state| state.webhooks = vec![ELSEWHERE.into()]);
    let world = opened(&fake, BTreeMap::new(), FAST).await;
    world
        .health("already sends its events to another address")
        .await;
    world.remove().await.expect("nothing of Irori's to delete");
    fake.with(|state| assert_eq!(state.webhooks, [ELSEWHERE]));
    assert!(
        !fake
            .requests()
            .iter()
            .any(|r| { r.path.ends_with("/deleteWebhook") || r.path.ends_with("/setupWebhook") })
    );
    world.shutdown().await;
}

/// Not knowing whether another app has the webhook is no reason to take it.
#[tokio::test]
async fn nothing_is_registered_when_switchbot_does_not_say_who_has_the_webhook() {
    let fake = home().await;
    fake.with(|state| state.webhook_query = Some(Answer::code(190)));
    let world = opened(&fake, BTreeMap::new(), FAST).await;
    world.health("registered nothing").await;
    fake.with(|state| assert!(state.webhooks.is_empty()));
    world.shutdown().await;
}

/// Turned off in the settings, or removed, the extension takes back its own address, and only
/// that one. Its secret stays the same between runs.
#[tokio::test]
async fn the_webhook_is_taken_back_when_it_is_turned_off_or_removed() {
    let fake = home().await;
    let first = opened(&fake, BTreeMap::new(), FAST).await;
    let secret = registered(&first, &fake).await;
    let log = Arc::clone(&first.log);
    first.shutdown().await;
    let stored = log.lock().expect("log").stored.clone();
    assert!(!format!("{:?}", log.lock().expect("log").health).contains(&secret));

    let second = opened(&fake, stored.clone(), FAST).await;
    assert_eq!(registered(&second, &fake).await, secret);
    fake.with(|state| state.webhooks.push(ELSEWHERE.into()));
    second.remove().await.expect("deleted");
    fake.with(|state| {
        assert_eq!(state.webhooks, [ELSEWHERE]);
        state.webhooks = vec![format!(
            "https://home.example.com/api/webhooks/switchbot/{secret}"
        )];
    });
    second.shutdown().await;

    let off = world(Some(&fake), stored, FAST).await;
    off.until("the address deleted", |_| {
        let mut gone = false;
        fake.with(|state| gone = state.webhooks.is_empty());
        gone.then_some(())
    })
    .await;
    assert!(off.send_event(&secret, door_event(true, 1)).await.is_err());
    let log = Arc::clone(&off.log);
    off.shutdown().await;

    // Turned on again, it has another secret.
    let stored = log.lock().expect("log").stored.clone();
    let again = opened(&fake, stored, FAST).await;
    assert_ne!(registered(&again, &fake).await, secret);
    again.shutdown().await;
}

/// The home has an account, but the internet is unplugged: what is known from before is enough to
/// unlock and lock the door.
#[tokio::test]
async fn a_lock_nearby_works_with_the_internet_unplugged() {
    let fake = home().await;
    let before = world(Some(&fake), BTreeMap::new(), FAST).await;
    before
        .until("the devices", |log| (log.devices.len() >= 4).then_some(()))
        .await;
    let log = Arc::clone(&before.log);
    before.shutdown().await;
    let stored = log.lock().expect("log").stored.clone();
    fake.with(|state| {
        let down = Answer::http(503);
        state.devices = Some(down.clone());
        state.status.insert(LOCK.into(), down.clone());
        state.commands.insert(LOCK.into(), down);
    });

    let lock = FakeLock::default();
    let (radio, heard) = mpsc::channel(8);
    let mut world = world_reaching(
        Some(&fake),
        stored,
        FAST,
        Some(heard),
        Some(lock.clone()),
        |settings| {
            settings
                .lock_keys
                .insert(LOCK.into(), Ok(LOCK_KEY.parse().expect("a key")));
        },
    )
    .await;
    radio
        .send(crate::ble::Radio::Advert(locked_advert()))
        .await
        .expect("listening");
    world.health("Cannot reach SwitchBot's cloud").await;
    let main = format!("{LOCK}:main");
    for (service, bolt) in [
        (
            Service::LockUnlock(LockCode::default()),
            LockStatus::Unlocked,
        ),
        (Service::LockLock(LockCode::default()), LockStatus::Locked),
    ] {
        world.ask(&main, service).await.expect("the lock took it");
        world
            .state(&main, |r| {
                lock_status(r) == Some(bolt) && r.caused_by.is_some()
            })
            .await;
    }
    assert_eq!(commands_to_the_cloud(&fake), 0);
    world.shutdown().await;
}

/// An event shows what a command did before the device is read back, on the call's behalf.
#[tokio::test]
async fn an_event_after_a_command_is_on_its_behalf() {
    let fake = home().await;
    let timing = Timing {
        recheck: Duration::from_secs(60),
        ..FAST
    };
    let mut world = opened(&fake, BTreeMap::new(), timing).await;
    let secret = registered(&world, &fake).await;
    let main = format!("{LOCK}:main");
    world.state(&main, |r| lock_status(r).is_some()).await;
    world
        .ask(&main, Service::LockUnlock(LockCode::default()))
        .await
        .expect("SwitchBot took it");
    // The loop takes the command's end in before the event.
    tokio::time::sleep(Duration::from_millis(50)).await;
    world
        .send_event(
            &secret,
            json!({ "eventType": "changeReport", "context": {
                "deviceType": "WoLockPro", "deviceMac": LOCK, "lockState": "UNLOCKED",
                "timeOfSample": 5
            } }),
        )
        .await
        .expect("taken");
    let report = world
        .state(&main, |r| lock_status(r) == Some(LockStatus::Unlocked))
        .await;
    assert_eq!(report.caused_by, Some(context()));
    world.shutdown().await;
}

/// The door was opened and closed again, which Bluetooth heard. SwitchBot's word that it was
/// opened comes after that, and must not open it again.
#[tokio::test]
async fn a_late_event_does_not_undo_what_bluetooth_heard() {
    let fake = home_with_a_contact_sensor().await;
    let (radio, heard) = mpsc::channel(8);
    let mut world = world_reaching(
        Some(&fake),
        BTreeMap::new(),
        FAST,
        Some(heard),
        None,
        |settings| settings.webhook_address = Some("https://home.example.com".into()),
    )
    .await;
    let secret = registered(&world, &fake).await;
    let contact = format!("{DOOR}:contact");
    let on = |r: &StateReport| match &r.state {
        Some(State::BinarySensor(s)) => Some(s.on),
        _ => None,
    };
    world.state(&contact, |r| on(r).is_some()).await;
    for open in [true, false] {
        radio
            .send(crate::ble::Radio::Advert(contact_advert(open)))
            .await
            .expect("listening");
        world.state(&contact, |r| on(r) == Some(open)).await;
    }
    world
        .send_event(&secret, door_event(true, 5))
        .await
        .expect("taken");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        world
            .reports
            .drain()
            .iter()
            .all(|r| { r.unique_id.as_str() != contact || on(r) != Some(true) })
    );
    // The two disagreed, so the cloud was asked: once when the sensor was found, and now.
    assert_eq!(reads_of(&fake, DOOR), 2);

    // Its adverts since then were missed: what happened after the last one is believed at once.
    world
        .send_event(&secret, door_event(true, noon() * 1_000))
        .await
        .expect("taken");
    world.state(&contact, |r| on(r) == Some(true)).await;
    world.shutdown().await;
}

/// An event arrives while SwitchBot answers a question asked before it: the older answer doesn't
/// undo it, and SwitchBot is asked again.
#[tokio::test]
async fn an_answer_from_before_an_event_does_not_undo_it() {
    let fake = home_with_a_contact_sensor().await;
    fake.with(|state| state.status_delay = Duration::from_millis(500));
    let mut world = opened(&fake, BTreeMap::new(), FAST).await;
    let secret = registered(&world, &fake).await;
    world
        .until("the question", |_| {
            (reads_of(&fake, DOOR) == 1).then_some(())
        })
        .await;
    world
        .send_event(&secret, door_event(true, 1_000))
        .await
        .expect("taken");
    fake.with(|state| {
        state
            .status
            .insert(DOOR.into(), Answer::ok(json!({ "openState": "open" })));
    });
    let contact = format!("{DOOR}:contact");
    let on = |r: &StateReport| match &r.state {
        Some(State::BinarySensor(s)) => Some(s.on),
        _ => None,
    };
    world.state(&contact, |r| on(r) == Some(true)).await;
    world
        .until("the second question", |_| {
            (reads_of(&fake, DOOR) == 2).then_some(())
        })
        .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        world
            .reports
            .drain()
            .iter()
            .all(|r| r.unique_id.as_str() != contact || on(r) == Some(true))
    );
    world.shutdown().await;
}

/// Such an answer says nothing of the adverts either: ones the cloud contradicted stay left out.
#[tokio::test]
async fn an_answer_from_before_an_event_does_not_clear_a_lock() {
    let fake = home().await;
    let (radio, heard) = mpsc::channel(8);
    let timing = Timing {
        confirm: Duration::from_millis(300),
        now: just_before_midnight,
        ..FAST
    };
    let mut world = world_reaching(
        Some(&fake),
        BTreeMap::new(),
        timing,
        Some(heard),
        None,
        |settings| settings.webhook_address = Some("https://home.example.com".into()),
    )
    .await;
    let secret = registered(&world, &fake).await;
    let lock = format!("{LOCK}:main");
    for (advert, bolt) in [
        (false, LockStatus::Unlocked),
        (true, LockStatus::Locked),
        (false, LockStatus::Unlocked),
    ] {
        if advert {
            radio
                .send(crate::ble::Radio::Advert(locked_advert()))
                .await
                .expect("listening");
        }
        world.state(&lock, |r| lock_status(r) == Some(bolt)).await;
    }

    fake.with(|state| state.status_delay = Duration::from_millis(500));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let event = json!({ "eventType": "changeReport", "eventVersion": "1", "context": {
        "deviceType": "WoLockPro", "deviceMac": LOCK, "lockState": "UNLOCKED", "timeOfSample": 1_000
    } });
    world.send_event(&secret, event).await.expect("taken");
    world.reports.drain();
    for _ in 0..50 {
        radio
            .send(crate::ble::Radio::Advert(locked_advert()))
            .await
            .expect("listening");
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Only the latest report is kept, so each is looked at as it comes.
        assert!(
            world.reports.drain().iter().all(
                |r| r.unique_id.as_str() != lock || lock_status(r) != Some(LockStatus::Locked)
            )
        );
    }
    world.shutdown().await;
}

/// The core gave a removal up after the address was deleted, so the extension stays: it registers
/// its address again.
#[tokio::test]
async fn events_come_back_when_the_extension_was_not_removed_after_all() {
    let fake = home().await;
    let timing = Timing {
        stays: Duration::from_millis(200),
        ..FAST
    };
    let world = opened(&fake, BTreeMap::new(), timing).await;
    let secret = registered(&world, &fake).await;
    world.remove().await.expect("deleted");
    fake.with(|state| assert!(state.webhooks.is_empty()));
    assert_eq!(registered(&world, &fake).await, secret);
    world.shutdown().await;
}

/// Removed while its address is on its way to SwitchBot, the extension leaves none behind.
#[tokio::test]
async fn removal_waits_for_an_address_being_registered() {
    let fake = home().await;
    fake.with(|state| state.webhook_delay = Duration::from_millis(100));
    let world = opened(&fake, BTreeMap::new(), FAST).await;
    world
        .until("the address on its way", |_| {
            fake.requests()
                .iter()
                .any(|r| r.path.ends_with("/setupWebhook"))
                .then_some(())
        })
        .await;
    world.remove().await.expect("deleted");
    fake.with(|state| assert!(state.webhooks.is_empty()));
    world.shutdown().await;

    // Asked before the address is sent at all, nothing is.
    fake.with(|state| state.requests.clear());
    let world = opened(&fake, BTreeMap::new(), FAST).await;
    world.remove().await.expect("nothing to delete");
    tokio::time::sleep(Duration::from_millis(300)).await;
    fake.with(|state| assert!(state.webhooks.is_empty()));
    world.shutdown().await;
}

const EMAIL: &str = "someone@example.com";
const PASSWORD: &str = " not a real password ";
const TOKEN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff0001";
const SECRET: &str = "ffeeddccbbaa99887766554433221100";

/// A SwitchBot account to sign in to, with a hub, a meter and a lock.
async fn account_to_sign_in_to() -> Fake {
    let fake = home().await;
    fake.with(|state| {
        state.login = Some((EMAIL.into(), PASSWORD.into()));
        state.token = TOKEN.into();
        state.secret = SECRET.into();
        let (id, key) = LOCK_KEY.split_once(':').expect("an id and a key");
        state.lock_keys.insert(LOCK.into(), (id.into(), key.into()));
    });
    fake
}

/// A home where nothing was typed in the settings.
async fn not_signed_in(fake: &Fake, stored: BTreeMap<String, Value>) -> World {
    world_reaching(Some(fake), stored, FAST, None, None, |settings| {
        settings.token = None;
        settings.secret = None;
    })
    .await
}

/// The email address and password are all it takes: the devices come in, and the lock is commanded
/// over Bluetooth with the key the account gave.
#[tokio::test]
async fn signing_in_with_a_password_sets_everything_up() {
    let fake = account_to_sign_in_to().await;
    let lock = FakeLock::default();
    let (radio, heard) = mpsc::channel(8);
    let mut world = world_reaching(
        Some(&fake),
        BTreeMap::new(),
        FAST,
        Some(heard),
        Some(lock.clone()),
        |settings| {
            settings.token = None;
            settings.secret = None;
        },
    )
    .await;
    world.offers(&["sign_in"]).await;
    assert!(fake.requests().is_empty(), "nothing is asked before");

    let said = world.with_password(PASSWORD).await.expect("signed in");
    let text = said.text.expect("how it went");
    assert!(
        text.contains("3 devices") || text.contains("4 devices"),
        "{text}"
    );
    assert!(text.contains("the Bluetooth key of 1 lock"), "{text}");
    assert_eq!(said.qr, None);
    world.offers(&["sign_out"]).await;
    world.state(&format!("{METER}:temperature"), |_| true).await;

    // The API is called with the account's own token, as the app shows it.
    let requests = fake.requests();
    let listed = requests
        .iter()
        .find(|request| request.path == "/v1.1/devices")
        .expect("the devices were listed");
    assert_eq!(listed.headers["authorization"], TOKEN);

    // The sign-in is kept, the password is not.
    let stored = format!("{:?}", world.log.lock().expect("log").stored);
    assert!(stored.contains(TOKEN) && stored.contains(LOCK), "kept");
    assert!(!stored.contains(PASSWORD) && !stored.contains(EMAIL));

    radio
        .send(crate::ble::Radio::Advert(locked_advert()))
        .await
        .expect("listening");
    let main = format!("{LOCK}:main");
    world
        .state(&main, |r| lock_status(r) == Some(LockStatus::Locked))
        .await;
    world
        .ask(&main, Service::LockUnlock(LockCode::default()))
        .await
        .expect("the lock took it");
    assert_eq!(lock.0.lock().expect("the lock").commands.len(), 1);
    assert_eq!(commands_to_the_cloud(&fake), 0);
    world.shutdown().await;
}

/// The page shows the code, asks what came of it, and gets a new one when it ran out.
#[tokio::test]
async fn signing_in_with_the_app_shows_a_code_until_it_is_confirmed() {
    let fake = account_to_sign_in_to().await;
    fake.with(|state| state.token_needs_access = true);
    let mut world = not_signed_in(&fake, BTreeMap::new()).await;

    let first = world
        .press("sign_in", Some("app"), &[], false)
        .await
        .expect("a code");
    let code = first.qr.clone().expect("a code to scan");
    assert!(!format!("{first:?}").contains(&code), "never printed");
    // Shown, then scanned and not confirmed: the same code.
    for scan in [1, 2] {
        fake.with(|state| state.scan = scan);
        let again = world.press("sign_in", Some("app"), &[], true).await;
        assert_eq!(again.expect("still waiting").qr, Some(code.clone()));
    }
    fake.with(|state| state.scan = 4);
    let next = world
        .press("sign_in", Some("app"), &[], true)
        .await
        .expect("another code");
    assert!(next.qr.is_some_and(|next| next != code));

    fake.with(|state| state.scan = 3);
    let said = world
        .press("sign_in", Some("app"), &[], true)
        .await
        .expect("signed in");
    assert_eq!(said.qr, None);
    assert!(
        said.text
            .expect("how it went")
            .contains("the Bluetooth key of 1 lock")
    );
    world.state(&format!("{METER}:temperature"), |_| true).await;
    world.shutdown().await;
}

/// An answer to something asked with the account before says nothing about the one signed in to.
#[tokio::test]
async fn a_late_refusal_of_the_account_before_is_not_held_against_the_new_one() {
    let fake = account_to_sign_in_to().await;
    let world = not_signed_in(&fake, BTreeMap::new()).await;
    let normal = fake.state.lock().expect("state").status.clone();
    fake.with(|state| {
        for answer in state.status.values_mut() {
            *answer = Answer::http(401);
        }
        state.status_delay = Duration::from_millis(400);
    });
    world.with_password(PASSWORD).await.expect("signed in");
    let read = |request: &crate::fake::Request| request.path.ends_with("/status");
    for _ in 0..200 {
        if fake.requests().iter().any(read) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(fake.requests().iter().any(read), "a device is being read");
    // Signed in again before SwitchBot refused that.
    fake.with(|state| {
        state.status = normal;
        state.status_delay = Duration::ZERO;
    });
    world.with_password(PASSWORD).await.expect("signed in");
    tokio::time::sleep(Duration::from_millis(700)).await;
    let health = world.log.lock().expect("log").health.clone();
    assert!(
        !health
            .iter()
            .any(|health| format!("{health:?}").contains("used up")),
        "{health:?}"
    );
    world.shutdown().await;
}

#[tokio::test]
async fn a_refused_sign_in_says_why_and_keeps_nothing() {
    let fake = account_to_sign_in_to().await;
    let world = not_signed_in(&fake, BTreeMap::new()).await;
    let why = world.with_password("wrong").await.expect_err("refused");
    assert!(why.contains("two-step") && why.contains("app"), "{why}");
    assert!(!why.contains("wrong"));
    let logins = |fake: &Fake| {
        fake.requests()
            .iter()
            .filter(|request| request.path.ends_with("/user/login"))
            .count()
    };
    assert_eq!(logins(&fake), 1, "one attempt only");

    world
        .press("sign_in", Some("app"), &[], false)
        .await
        .expect("a code");
    fake.with(|state| state.scan = 5);
    let why = world
        .press("sign_in", Some("app"), &[], true)
        .await
        .expect_err("cancelled");
    assert!(why.contains("cancelled"), "{why}");

    assert!(
        !world
            .log
            .lock()
            .expect("log")
            .stored
            .contains_key("account")
    );
    world.offers(&["sign_in"]).await;
    world.shutdown().await;
}

/// The API token is given for the token of an app sign-in only, and one lock is someone else's:
/// the sign-in works all the same, and names the lock.
#[tokio::test]
async fn a_lock_without_a_key_does_not_stop_the_sign_in() {
    let fake = account_to_sign_in_to().await;
    fake.with(|state| {
        state.token_needs_access = true;
        state.lock_keys.clear();
    });
    let world = not_signed_in(&fake, BTreeMap::new()).await;
    let said = world.with_password(PASSWORD).await.expect("signed in");
    let text = said.text.expect("how it went");
    assert!(text.contains("no key for: Front door"), "{text}");
    world.offers(&["sign_out"]).await;
    world.shutdown().await;
}

/// The day's calls being used up looks like a refused token. The sign-in is kept, and the devices
/// come later.
#[tokio::test]
async fn a_sign_in_on_a_spent_day_is_kept() {
    let fake = account_to_sign_in_to().await;
    fake.with(|state| state.devices = Some(Answer::http(401)));
    let world = not_signed_in(&fake, BTreeMap::new()).await;
    let said = world.with_password(PASSWORD).await.expect("signed in");
    assert!(said.text.expect("how it went").contains("used up"));
    assert!(
        world
            .log
            .lock()
            .expect("log")
            .stored
            .contains_key("account")
    );
    world.shutdown().await;
}

/// The next run uses the sign-in, over a token typed in the settings; signing out deletes it, and
/// Irori's address from the account.
#[tokio::test]
async fn a_sign_in_lasts_until_signing_out() {
    let fake = account_to_sign_in_to().await;
    let first = not_signed_in(&fake, BTreeMap::new()).await;
    first.with_password(PASSWORD).await.expect("signed in");
    let stored = first.log.lock().expect("log").stored.clone();
    first.shutdown().await;

    let asked = fake.requests().len();
    let second = opened(&fake, stored, FAST).await;
    registered(&second, &fake).await;
    second.offers(&["sign_out"]).await;
    for request in &fake.requests()[asked..] {
        assert_eq!(request.headers["authorization"], TOKEN, "{}", request.path);
    }
    second
        .until("the address kept as registered", |log| {
            log.stored["webhook"]["registered"]
                .is_string()
                .then_some(())
        })
        .await;
    let mut signed_out = second.press("sign_out", None, &[], false).await;
    while matches!(&signed_out, Err(why) if why.contains("Try again in a moment")) {
        tokio::time::sleep(Duration::from_millis(20)).await;
        signed_out = second.press("sign_out", None, &[], false).await;
    }
    signed_out.expect("signed out");
    assert!(
        !second
            .log
            .lock()
            .expect("log")
            .stored
            .contains_key("account")
    );
    second.offers(&["sign_in"]).await;
    // The token typed in the settings is used again.
    second
        .until("a call with the typed token", |_| {
            fake.requests()
                .last()
                .is_some_and(|request| request.headers["authorization"] == "the-token")
                .then_some(())
        })
        .await;
    second.shutdown().await;
}

#[tokio::test]
async fn devices_are_unavailable_after_signing_out_and_back_after_signing_in() {
    let fake = account_to_sign_in_to().await;
    let world = not_signed_in(&fake, BTreeMap::new()).await;
    let last = |log: &Log, id: &str| {
        log.availability
            .iter()
            .rev()
            .find(|(target, _)| {
                matches!(target, AvailabilityTarget::Device(device) if device.as_str() == id)
            })
            .map(|(_, availability)| *availability)
    };
    world.with_password(PASSWORD).await.expect("signed in");
    world
        .press("sign_out", None, &[], false)
        .await
        .expect("signed out");
    for id in [HUB, METER] {
        assert_eq!(
            last(&world.log.lock().expect("log"), id),
            Some(Availability::Unavailable)
        );
    }
    world.with_password(PASSWORD).await.expect("signed in");
    for id in [HUB, METER] {
        world
            .until("it available again", |log| {
                (last(log, id) == Some(Availability::Available)).then_some(())
            })
            .await;
    }
    world.shutdown().await;
}

/// What the device `id` was last said to be.
fn last_said(log: &Log, id: &str) -> Option<Availability> {
    log.availability
        .iter()
        .rev()
        .find(|(target, _)| {
            matches!(target, AvailabilityTarget::Device(device) if device.as_str() == id)
        })
        .map(|(_, availability)| *availability)
}

/// Nothing reads the account's devices after signing out, so one that falls silent is not shown as
/// it last was.
#[tokio::test]
async fn a_device_that_falls_silent_after_signing_out_is_unavailable() {
    let fake = account_to_sign_in_to().await;
    let (radio, heard) = mpsc::channel(8);
    let timing = Timing {
        heard: Duration::from_millis(600),
        ..FAST
    };
    let mut world = world_reaching(
        Some(&fake),
        BTreeMap::new(),
        timing,
        Some(heard),
        None,
        |settings| {
            settings.token = None;
            settings.secret = None;
        },
    )
    .await;
    world.with_password(PASSWORD).await.expect("signed in");
    radio
        .send(crate::ble::Radio::Advert(locked_advert()))
        .await
        .expect("listening");
    world
        .state(&format!("{LOCK}:main"), |r| {
            lock_status(r) == Some(LockStatus::Locked)
        })
        .await;
    world
        .press("sign_out", None, &[], false)
        .await
        .expect("signed out");
    world
        .until("the silent lock unavailable", |log| {
            (last_said(log, LOCK) == Some(Availability::Unavailable)).then_some(())
        })
        .await;

    // Neither does the next run show it as it was.
    let log = Arc::clone(&world.log);
    world.shutdown().await;
    let stored = log.lock().expect("log").stored.clone();
    let world = not_signed_in(&fake, stored).await;
    world
        .until("the lock unavailable in the next run", |log| {
            (last_said(log, LOCK) == Some(Availability::Unavailable)).then_some(())
        })
        .await;
    world.shutdown().await;
}

/// The devices could not be listed at the sign-in, so no lock was known to ask a key for. Once they
/// are, the hub and its remotes are back, and the owner is told to sign in again for the key.
#[tokio::test]
async fn a_device_list_that_comes_later_brings_everything_back() {
    let fake = account_to_sign_in_to().await;
    let (_radio, heard) = mpsc::channel(8);
    let timing = Timing {
        relist: Duration::from_millis(200),
        ..FAST
    };
    let world = world_reaching(
        Some(&fake),
        BTreeMap::new(),
        timing,
        Some(heard),
        None,
        |settings| {
            settings.token = None;
            settings.secret = None;
        },
    )
    .await;
    world.with_password(PASSWORD).await.expect("signed in");
    world.offers(&["sign_out"]).await;
    world
        .press("sign_out", None, &[], false)
        .await
        .expect("signed out");
    assert_eq!(
        last_said(&world.log.lock().expect("log"), HUB),
        Some(Availability::Unavailable)
    );

    fake.with(|state| state.devices = Some(Answer::http(500)));
    let said = world.with_password(PASSWORD).await.expect("signed in");
    let text = said.text.expect("how it went");
    assert!(text.contains("sign in again"), "{text}");
    fake.with(|state| state.devices = Some(listing()));
    world
        .until("the hub available", |log| {
            (last_said(log, HUB) == Some(Availability::Available)).then_some(())
        })
        .await;
    world.health("no Bluetooth key for: Front door").await;
    world.offers(&["sign_in", "sign_out"]).await;

    world.with_password(PASSWORD).await.expect("signed in");
    world.offers(&["sign_out"]).await;
    world.shutdown().await;
}

/// Each account has calls of its own: those of the account before being used up does not stop the
/// one signed in to.
#[tokio::test]
async fn another_account_starts_with_calls_of_its_own() {
    let fake = account_to_sign_in_to().await;
    let first = world(Some(&fake), BTreeMap::new(), FAST).await;
    let mut stored = first
        .until("the count kept", |log| {
            log.stored
                .get("ledger")
                .is_some_and(|ledger| ledger["account"].is_string())
                .then(|| log.stored.clone())
        })
        .await;
    first.shutdown().await;
    stored.get_mut("ledger").expect("the count")["budget"]["spent"] = json!(5_000);

    let read_with = |token: &str| {
        fake.requests().iter().any(|request| {
            request.path.ends_with("/status") && request.headers["authorization"] == token
        })
    };
    fake.with(|state| state.requests.clear());
    let world = world(Some(&fake), stored, FAST).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!read_with("the-token"), "its calls are used up");
    world.with_password(PASSWORD).await.expect("signed in");
    world
        .until("a device read with the new account", |_| {
            read_with(TOKEN).then_some(())
        })
        .await;
    world.shutdown().await;
}

/// Signing in to another account deletes Irori's address from the one used before, with that one's
/// token.
#[tokio::test]
async fn another_account_takes_the_address_off_the_one_before() {
    let fake = account_to_sign_in_to().await;
    let world = opened(&fake, BTreeMap::new(), FAST).await;
    registered(&world, &fake).await;
    world.with_password(PASSWORD).await.expect("signed in");
    let asked = |action: &str, token: &str| {
        fake.requests().iter().any(|request| {
            request.path.ends_with(action) && request.headers["authorization"] == token
        })
    };
    assert!(asked("/deleteWebhook", "the-token"));
    world
        .until("the address on the new account", |_| {
            asked("/setupWebhook", TOKEN).then_some(())
        })
        .await;
    registered(&world, &fake).await;
    assert!(!asked("/deleteWebhook", TOKEN));

    // Signing in to the same account again leaves it.
    world.with_password(PASSWORD).await.expect("signed in");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!asked("/deleteWebhook", TOKEN));
    world.shutdown().await;
}

/// A busy server is asked again, and when it stays busy, that is what the page says.
#[tokio::test]
async fn a_busy_key_server_is_not_taken_for_a_refusal() {
    let fake = account_to_sign_in_to().await;
    fake.with(|state| state.keys_busy = 2);
    let (_radio, heard) = mpsc::channel(8);
    let world = world_reaching(
        Some(&fake),
        BTreeMap::new(),
        FAST,
        Some(heard),
        None,
        |settings| {
            settings.token = None;
            settings.secret = None;
        },
    )
    .await;
    let said = world.with_password(PASSWORD).await.expect("signed in");
    let text = said.text.expect("how it went");
    assert!(text.contains("the Bluetooth key of 1 lock"), "{text}");

    fake.with(|state| state.keys_busy = usize::MAX);
    let said = world.with_password(PASSWORD).await.expect("signed in");
    let text = said.text.expect("how it went");
    assert!(
        text.contains("could not reach SwitchBot for the key of: Front door")
            && !text.contains("owner"),
        "{text}"
    );
    world.offers(&["sign_in", "sign_out"]).await;

    // Someone else's lock: signing in again would not help, so it isn't offered.
    fake.with(|state| {
        state.keys_busy = 0;
        state.lock_keys.clear();
    });
    let said = world.with_password(PASSWORD).await.expect("signed in");
    let text = said.text.expect("how it went");
    assert!(text.contains("no key for: Front door"), "{text}");
    world.offers(&["sign_out"]).await;
    world.shutdown().await;
}

/// A hub with only infrared remotes behind it is never read, so nothing but the list itself says
/// it is there again.
#[tokio::test]
async fn a_hub_with_only_remotes_is_back_with_a_list_that_comes_later() {
    let fake = account_to_sign_in_to().await;
    let only_a_remote = || {
        Answer::ok(json!({
            "deviceList": [
                { "deviceId": HUB, "deviceName": "Hall hub", "deviceType": "Hub Mini", "hubDeviceId": "000000000000" }
            ],
            "infraredRemoteList": [
                { "deviceId": "01-202310", "deviceName": "Living room TV", "remoteType": "TV", "hubDeviceId": HUB }
            ]
        }))
    };
    fake.with(|state| state.devices = Some(only_a_remote()));
    let timing = Timing {
        relist: Duration::from_millis(200),
        ..FAST
    };
    let world = world_reaching(
        Some(&fake),
        BTreeMap::new(),
        timing,
        None,
        None,
        |settings| {
            settings.token = None;
            settings.secret = None;
        },
    )
    .await;
    let is = |log: &Log, availability: Availability| {
        [HUB, "01-202310"]
            .iter()
            .all(|id| last_said(log, id) == Some(availability))
    };
    world.with_password(PASSWORD).await.expect("signed in");
    world
        .press("sign_out", None, &[], false)
        .await
        .expect("signed out");
    assert!(is(
        &world.log.lock().expect("log"),
        Availability::Unavailable
    ));

    fake.with(|state| state.devices = Some(Answer::http(500)));
    world.with_password(PASSWORD).await.expect("signed in");
    fake.with(|state| state.devices = Some(only_a_remote()));
    world
        .until("the hub and its remote available", |log| {
            is(log, Availability::Available).then_some(())
        })
        .await;
    world.shutdown().await;
}

/// With no device known yet, the next poll is a long way off. A list that takes longer than that
/// first moment is read from at once all the same.
#[tokio::test]
async fn devices_of_a_slow_list_are_read_at_once() {
    let fake = home().await;
    fake.with(|state| state.devices_delay = Duration::from_millis(300));
    let mut world = world(Some(&fake), BTreeMap::new(), FAST).await;
    world
        .state(&format!("{LOCK}:main"), |r| lock_status(r).is_some())
        .await;
    world.shutdown().await;
}
