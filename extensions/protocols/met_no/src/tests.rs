//! The whole extension against a stand-in for MET Norway's service on this machine.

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
    let base = format!("http://{}/complete", listener.local_addr().expect("bound"));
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

/// A forecast from `from`: 60 hours of 0.5 mm an hour, `temperature` throughout.
fn forecast(from: i64, temperature: f64) -> String {
    let steps: Vec<Value> = (0..=60)
        .map(|hour| {
            json!({
                "time": jiff::Timestamp::from_second(from + hour * HOUR).expect("a time").to_string(),
                "data": {
                    "instant": { "details": { "air_temperature": temperature } },
                    "next_1_hours": { "summary": { "symbol_code": "lightrain" },
                        "details": { "precipitation_amount": 0.5 } }
                }
            })
        })
        .collect();
    json!({ "type": "Feature", "properties": { "timeseries": steps } }).to_string()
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
    let service = Service::new(base).expect("a client");
    let running = tokio::spawn(drive(Settings::default(), ctx, service, timing));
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
async fn todays_rain_and_tomorrows_high_are_read_and_the_terms_are_kept() {
    let (base, service) = stand_in().await;
    answers(
        &service,
        200,
        "last-modified: Wed, 10 Jun 2026 03:50:00 GMT\r\nexpires: Wed, 10 Jun 2026 08:20:00 GMT\r\n",
        forecast(MORNING, 21.0),
    );
    let world = start(&base, oslo(), Shared::default(), MORNING);
    world
        .until("the forecast", |w| w.number("high_tomorrow").is_some())
        .await;
    // 06:00 to midnight is 18 hours of half a millimetre.
    assert_eq!(world.number("rain_today"), Some(9.0));
    assert_eq!(world.number("rain_tomorrow"), Some(12.0));
    assert_eq!(world.number("high_tomorrow"), Some(21.0));
    assert_eq!(world.heard.lock().expect("heard").entities.len(), 7);

    let asked = requests(&service);
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].starts_with("get /complete?lat=60.10&lon=9.58 "),
        "{asked:?}"
    );
    let agent = format!(
        "user-agent: irori-met-no/{} github.com/irori-org/irori_os\r\n",
        irori_types::VERSION.to_lowercase()
    );
    assert!(asked[0].contains(&agent), "{asked:?}");
    assert!(
        asked[0].contains("accept-encoding: gzip"),
        "the terms ask for it: {asked:?}"
    );

    // Three hours on, the answer hasn't expired: nothing is asked. Then it has, and nothing
    // changed: the forecast stands, and midday's hour is shown from it.
    world.clock.store(MORNING + 4 * HOUR, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(requests(&service).len(), 1);
    answers(&service, 304, "", String::new());
    world.clock.store(MORNING + 5 * HOUR, Ordering::SeqCst);
    world
        .until("asking again", |_| requests(&service).len() == 2)
        .await;
    assert!(
        requests(&service)[1].contains("if-modified-since: wed, 10 jun 2026 03:50:00 gmt"),
        "{:?}",
        requests(&service)
    );
    world
        .until("it is well", |w| w.health() == Some(Health::Running))
        .await;

    // Past midnight tomorrow is today, without a new forecast; the new tomorrow isn't covered.
    world.clock.store(MORNING + 18 * HOUR, Ordering::SeqCst);
    world
        .until("a new day", |w| w.number("rain_today") == Some(12.0))
        .await;
    assert!(!world.running.is_finished());
}

#[tokio::test]
async fn a_restart_does_not_ask_again_and_the_mornings_rain_still_counts() {
    let (base, service) = stand_in().await;
    answers(&service, 200, "", forecast(MORNING, 21.0));
    let kept: Shared<Option<Value>> = Shared::default();
    let world = start(&base, oslo(), Arc::clone(&kept), MORNING);
    world
        .until("it is kept", |w| {
            w.stored.lock().expect("kept").is_some() && w.number("rain_today").is_some()
        })
        .await;
    world.running.abort();
    let bytes = serde_json::to_string(&*kept.lock().expect("kept"))
        .expect("json")
        .len();
    assert!(bytes < irori_protocol::MAX_STORED_VALUE, "{bytes} bytes");

    let again = start(&base, oslo(), Arc::clone(&kept), MORNING + HOUR);
    again
        .until("shown from what was kept", |w| {
            w.number("rain_today") == Some(9.0)
        })
        .await;
    assert_eq!(requests(&service).len(), 1);

    // At noon the rest of the day is forecast again: the six hours gone by still count.
    let noon = MORNING + 6 * HOUR;
    answers(&service, 200, "", forecast(noon, 25.0));
    again.clock.store(noon, Ordering::SeqCst);
    again
        .until("the new forecast", |w| w.number("high_today") == Some(25.0))
        .await;
    assert_eq!(again.number("rain_today"), Some(9.0));
    assert_eq!(again.number("low_today"), Some(21.0));
}

#[tokio::test]
async fn without_a_location_it_says_where_to_set_it_and_starts_when_it_is() {
    let (base, service) = stand_in().await;
    answers(&service, 200, "", forecast(MORNING, 21.0));
    let world = start(&base, HomeSettings::default(), Shared::default(), MORNING);
    world
        .until("it says so", |w| {
            matches!(w.health(), Some(Health::Degraded(why)) if why.contains("Location and time zone"))
        })
        .await;
    assert!(requests(&service).is_empty());
    assert!(world.heard.lock().expect("heard").entities.is_empty());

    *world.home.lock().expect("home") = oslo();
    world
        .until("the forecast", |w| w.number("rain_today") == Some(9.0))
        .await;

    // The home moves: the old forecast says nothing about the new place.
    answers(&service, 500, "", String::new());
    world.home.lock().expect("home").location =
        Some(Location::new(-16.51, -68.16, None).expect("a location"));
    world
        .until("it is gone", |w| {
            w.available() == Some(Availability::Unavailable)
        })
        .await;
}

#[tokio::test]
async fn trouble_keeps_the_forecast_for_a_day_slows_down_and_never_says_where_the_home_is() {
    let (base, service) = stand_in().await;
    answers(&service, 200, "", forecast(MORNING, 21.0));
    let world = start(&base, oslo(), Shared::default(), MORNING);
    world
        .until("the forecast", |w| {
            w.available() == Some(Availability::Available)
        })
        .await;

    answers(&service, 429, "", String::new());
    let limited = MORNING + 3 * HOUR;
    world.clock.store(limited, Ordering::SeqCst);
    world
        .until(
            "it says so",
            |w| matches!(w.health(), Some(Health::Degraded(why)) if why.contains("429")),
        )
        .await;
    world.clock.store(limited + 2 * HOUR, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(requests(&service).len(), 2, "it does not press on");
    assert_eq!(world.available(), Some(Availability::Available));

    world.clock.store(MORNING + 25 * HOUR, Ordering::SeqCst);
    world
        .until("a day old is too old", |w| {
            w.available() == Some(Availability::Unavailable)
        })
        .await;

    let nobody = start(
        "http://127.0.0.1:1/complete",
        oslo(),
        Shared::default(),
        MORNING,
    );
    nobody
        .until("it says so", |w| {
            matches!(w.health(), Some(Health::Degraded(why))
                if why.contains("cannot be reached") && !why.contains("60.1"))
        })
        .await;
}

#[test]
fn a_changed_setting_does_not_cut_short_the_wait_met_norway_asked_for() {
    use crate::{EVERY, Saved, service::Trouble};
    let spot = irori_forecast::Spot::of(&oslo()).expect("a spot");
    let after = |trouble| {
        let mut saved = Saved::default();
        saved.settle(&spot, None);
        saved.take(Err(trouble), MORNING, MORNING, 0);
        saved.settle(&spot, Some(90));
        (saved.next_at, saved.trouble)
    };
    for trouble in [Trouble::Refused, Trouble::Busy] {
        assert_eq!(after(trouble), (MORNING + EVERY, Some(trouble)));
    }
    // Any other failure may have been about what was asked: the new question goes out at once.
    assert_eq!(after(Trouble::Failed(422)), (0, None));
}

#[test]
fn another_altitude_asks_again_and_keeps_the_forecast_but_another_place_does_not() {
    use crate::{Saved, service::Answer};
    let spot = irori_forecast::Spot::of(&oslo()).expect("a spot");
    let mut saved = Saved::default();
    saved.settle(&spot, None);
    let steps = crate::forecast::read(forecast(MORNING, 21.0).as_bytes(), MORNING);
    let answer = Answer {
        steps,
        last_modified: Some("then".to_owned()),
        expires: None,
    };
    saved.take(Ok(answer), MORNING, MORNING, 0);
    let steps = saved.steps.clone();
    assert!(!steps.is_empty());

    saved.settle(&spot, Some(90));
    assert_eq!((&saved.steps, saved.confirmed_at), (&steps, MORNING));
    assert_eq!((saved.next_at, &saved.last_modified), (0, &None));

    let mut away = oslo();
    away.location = Some(Location::new(10.0, 20.0, None).expect("a location"));
    let away = irori_forecast::Spot::of(&away).expect("a spot");
    saved.settle(&away, Some(90));
    assert!(saved.steps.is_empty());
}
