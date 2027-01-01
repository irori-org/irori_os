//! The whole extension against a stand-in for Forecast.Solar on this machine.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_protocol::host::{self, Op, Reports};
use irori_protocol::{Health, IncomingAction, IncomingCall, ProtocolError};
use irori_types::{Availability, HomeSettings, Location, SensorValue, State};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

use crate::service::Service;
use crate::settings::Settings;
use crate::{Timing, drive};

/// 2026-06-10 06:00 in Oslo, which is two hours ahead of UTC.
const MORNING: i64 = 1_781_064_000;
const HOUR: i64 = 3600;

/// What the stand-in answers next, and every request it got.
#[derive(Default)]
pub(crate) struct StandIn {
    status: u16,
    headers: String,
    body: String,
    requests: Vec<String>,
}

pub(crate) type Shared<T> = Arc<Mutex<T>>;

pub(crate) async fn stand_in() -> (String, Shared<StandIn>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let base = format!("http://{}", listener.local_addr().expect("bound"));
    let state = Arc::new(Mutex::new(StandIn::default()));
    let shared = Arc::clone(&state);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") {
                if stream.read_exact(&mut byte).await.is_err() {
                    break;
                }
                head.push(byte[0]);
            }
            let response = {
                let mut state = shared.lock().expect("state");
                state
                    .requests
                    .push(String::from_utf8_lossy(&head).to_lowercase());
                format!(
                    "HTTP/1.1 {} X\r\n{}content-length: {}\r\nconnection: close\r\n\r\n{}",
                    state.status,
                    state.headers,
                    state.body.len(),
                    state.body
                )
            };
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (base, state)
}

pub(crate) fn forecast(days: [(&str, f64); 2]) -> String {
    let days: serde_json::Map<String, Value> = days
        .into_iter()
        .map(|(day, wh)| (day.to_owned(), json!(wh)))
        .collect();
    json!({ "result": { "watt_hours_day": days }, "message": { "code": 0 } }).to_string()
}

fn sunny() -> String {
    forecast([("2026-06-10", 12_345.0), ("2026-06-11", 4_000.0)])
}

#[derive(Default)]
struct Heard {
    entities: Vec<String>,
    health: Vec<Health>,
    available: Vec<Availability>,
}

struct World {
    heard: Shared<Heard>,
    stored: Shared<Option<Value>>,
    home: Shared<HomeSettings>,
    clock: Arc<AtomicI64>,
    reports: Reports,
    states: Mutex<std::collections::BTreeMap<String, Option<State>>>,
    /// Held open: a core that lets go of these is one that is stopping.
    _calls: mpsc::Sender<IncomingCall>,
    _actions: mpsc::Sender<IncomingAction>,
    _stop: watch::Sender<bool>,
    running: tokio::task::JoinHandle<Result<(), ProtocolError>>,
}

fn oslo() -> HomeSettings {
    HomeSettings {
        time_zone: Some("Europe/Oslo".try_into().expect("a zone")),
        // The documentation's own example.
        location: Some(Location::new(60.101_23, 9.579_87, None).expect("a location")),
    }
}

fn start(base: &str, home: HomeSettings, stored: Shared<Option<Value>>, now: i64) -> World {
    let (ctx, host) = host::connect();
    let heard: Shared<Heard> = Shared::default();
    let home = Arc::new(Mutex::new(home));
    let clock = Arc::new(AtomicI64::new(now));
    let mut ops = host.ops;
    let (hears, keeps, place) = (Arc::clone(&heard), Arc::clone(&stored), Arc::clone(&home));
    tokio::spawn(async move {
        while let Some(op) = ops.recv().await {
            let mut heard = hears.lock().expect("heard");
            match op {
                Op::DescribeDevice(_, reply) => drop(reply.send(Ok(()))),
                Op::DescribeEntity(entity, reply) => {
                    heard.entities.push(entity.unique_id.to_string());
                    let _ = reply.send(Ok(()));
                }
                Op::SetAvailability(_, availability, reply) => {
                    heard.available.push(availability);
                    let _ = reply.send(Ok(()));
                }
                Op::SetHealth(health) => heard.health.push(health),
                Op::Load(_, reply) => {
                    drop(reply.send(Ok(keeps.lock().expect("kept").clone())));
                }
                Op::Store(_, value, reply) => {
                    *keeps.lock().expect("kept") = value;
                    let _ = reply.send(Ok(()));
                }
                Op::Place(reply) => {
                    drop(reply.send(Ok(place.lock().expect("a place").clone().into())));
                }
                other => panic!("not expected: {other:?}"),
            }
        }
    });
    let reads = Arc::clone(&clock);
    let timing = Timing {
        tick: Duration::from_millis(10),
        place_every: 1,
        now: Arc::new(move || reads.load(Ordering::SeqCst)),
        jitter: 0,
    };
    let settings: Settings = serde_json::from_value(json!({
        "tilt": 10, "direction": 90, "peak_power": 2.5,
        "second_tilt": 15, "second_direction": 270, "second_peak_power": 3.0
    }))
    .expect("settings");
    let service = Service::new(base).expect("a client");
    let running = tokio::spawn(drive(settings, ctx, service, timing));
    World {
        heard,
        stored,
        home,
        clock,
        reports: host.reports,
        states: Mutex::default(),
        _calls: host.calls,
        _actions: host.actions,
        _stop: host.stop,
        running,
    }
}

impl World {
    async fn until(&self, what: &str, check: impl Fn(&Self) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            for report in self.reports.drain() {
                self.states
                    .lock()
                    .expect("states")
                    .insert(report.unique_id.to_string(), report.state);
            }
            if check(self) {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "never: {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn number(&self, id: &str) -> Option<f64> {
        match self.states.lock().expect("states").get(id)? {
            Some(State::Sensor(sensor)) => match sensor.value {
                SensorValue::Number(number) => Some(number),
                SensorValue::Text(_) => None,
            },
            _ => None,
        }
    }

    fn health(&self) -> Option<Health> {
        self.heard.lock().expect("heard").health.last().cloned()
    }

    fn available(&self) -> Option<Availability> {
        self.heard.lock().expect("heard").available.last().copied()
    }
}

pub(crate) fn answers(service: &Shared<StandIn>, status: u16, headers: &str, body: String) {
    let mut service = service.lock().expect("state");
    service.status = status;
    service.headers = headers.to_owned();
    service.body = body;
}

fn requests(service: &Shared<StandIn>) -> Vec<String> {
    service.lock().expect("state").requests.clone()
}

#[tokio::test]
async fn both_arrays_count_and_at_midnight_tomorrow_is_today() {
    let (base, service) = stand_in().await;
    answers(&service, 200, "", sunny());
    let world = start(&base, oslo(), Shared::default(), MORNING);
    world
        .until("the forecast", |w| w.number("energy_tomorrow").is_some())
        .await;
    // Two arrays, each expected to make 12.345 kWh.
    assert_eq!(world.number("energy_today"), Some(24.69));
    assert_eq!(world.number("energy_tomorrow"), Some(8.0));
    let asked = requests(&service);
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(
        asked[0].starts_with("get /estimate/60.10/9.58/10/-90/2.5 "),
        "{asked:?}"
    );
    assert!(
        asked[1].starts_with("get /estimate/60.10/9.58/15/90/3 "),
        "{asked:?}"
    );
    assert!(
        asked[0].contains("user-agent: irori-forecast-solar/"),
        "{asked:?}"
    );

    // Within the hour nothing more is asked, nor by a restart.
    let again = start(
        &base,
        oslo(),
        Arc::clone(&world.stored),
        MORNING + HOUR - 60,
    );
    again
        .until("shown from what was kept", |w| {
            w.number("energy_today") == Some(24.69)
        })
        .await;
    assert_eq!(requests(&service).len(), 2);

    // Past midnight, with the service away: the new today is known and the new tomorrow isn't.
    answers(&service, 503, "", String::new());
    again.clock.store(MORNING + 19 * HOUR, Ordering::SeqCst);
    again
        .until("a new day", |w| {
            w.number("energy_today") == Some(8.0) && w.number("energy_tomorrow").is_none()
        })
        .await;
    assert_eq!(again.available(), Some(Availability::Available));

    again.clock.store(MORNING + 26 * HOUR, Ordering::SeqCst);
    again
        .until("a day old is too old", |w| {
            w.available() == Some(Availability::Unavailable)
        })
        .await;
}

#[tokio::test]
async fn at_the_request_limit_it_waits_as_long_as_it_is_told() {
    let (base, service) = stand_in().await;
    // 08:00 in Oslo, two hours on.
    answers(
        &service,
        429,
        "x-ratelimit-retry-at: 2026-06-10T08:00:00+02:00\r\n",
        String::new(),
    );
    let world = start(&base, oslo(), Shared::default(), MORNING);
    world
        .until("it says so", |w| {
            matches!(w.health(), Some(Health::Degraded(why))
                if why.contains("limit") && !why.contains("60.1"))
        })
        .await;
    world.clock.store(MORNING + 2 * HOUR - 60, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(requests(&service).len(), 1);

    answers(&service, 200, "", sunny());
    world.clock.store(MORNING + 2 * HOUR, Ordering::SeqCst);
    world
        .until("the forecast", |w| {
            w.number("energy_today").is_some() && w.health() == Some(Health::Running)
        })
        .await;
    assert!(!world.running.is_finished());
}

/// Forecast.Solar's real answer while its solar database was out of service, with the location of
/// these tests. Its status is the one for wrong settings, which must not be blamed.
#[tokio::test]
async fn a_location_without_solar_data_is_not_blamed_on_the_settings() {
    let (base, service) = stand_in().await;
    let refused = |code: i64, text: &str| {
        json!({ "result": text, "message": { "code": code, "type": "error", "text": text } })
            .to_string()
    };
    answers(
        &service,
        422,
        "",
        refused(601, "No PVGIS database available for 60.1, 9.58 (776)"),
    );
    let world = start(&base, oslo(), Shared::default(), MORNING);
    world
        .until("it says so", |w| {
            matches!(w.health(), Some(Health::Degraded(why))
                if why.contains("no solar data") && !why.contains("settings") && !why.contains("60.1"))
        })
        .await;
    world.clock.store(MORNING + 6 * HOUR - 60, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(requests(&service).len(), 1);

    // Any other refusal is about what was asked.
    answers(&service, 422, "", refused(1, "Invalid plane"));
    world.clock.store(MORNING + 6 * HOUR, Ordering::SeqCst);
    world
        .until(
            "it names the settings",
            |w| matches!(w.health(), Some(Health::Degraded(why)) if why.contains("array settings")),
        )
        .await;

    answers(&service, 200, "", sunny());
    world.clock.store(MORNING + 12 * HOUR, Ordering::SeqCst);
    world
        .until("the forecast", |w| {
            w.number("energy_today").is_some() && w.health() == Some(Health::Running)
        })
        .await;
}

#[tokio::test]
async fn half_an_answer_is_no_answer() {
    let (base, service) = stand_in().await;
    answers(&service, 200, "", "{\"result\":".to_owned());
    let world = start(&base, oslo(), Shared::default(), MORNING);
    world
        .until(
            "it says so",
            |w| matches!(w.health(), Some(Health::Degraded(why)) if why.contains("cannot be read")),
        )
        .await;
    assert!(world.heard.lock().expect("heard").entities.is_empty());
}

#[tokio::test]
async fn without_a_location_nothing_is_asked() {
    let (base, service) = stand_in().await;
    answers(&service, 200, "", sunny());
    let world = start(&base, HomeSettings::default(), Shared::default(), MORNING);
    world
        .until("it says so", |w| {
            matches!(w.health(), Some(Health::Degraded(why)) if why.contains("Location and time zone"))
        })
        .await;
    assert!(requests(&service).is_empty());
    *world.home.lock().expect("home") = oslo();
    world
        .until("the forecast", |w| w.number("energy_today").is_some())
        .await;
}
