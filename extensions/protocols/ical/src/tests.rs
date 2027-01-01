//! The whole extension against a stand-in for a calendar server on this machine.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_protocol::host::{self, Op, Reports};
use irori_protocol::{AvailabilityTarget, Health, IncomingAction, IncomingCall, ProtocolError};
use irori_types::{Availability, CalendarState, HomeSettings, State, Waiting};
use jiff::Timestamp;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

use crate::{STALE, Timing, drive};

/// 2026-11-20 08:00 in Oslo.
const MORNING: i64 = 1_795_158_000;
const TOKEN: &str = "s3cret-token";

const FAMILY: &str = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1\r\nSUMMARY:Dentist\r\n\
    DTSTART;TZID=Europe/Oslo:20261120T090000\r\nDTEND;TZID=Europe/Oslo:20261120T093000\r\n\
    END:VEVENT\r\nBEGIN:VEVENT\r\nUID:2\r\nSUMMARY:Dinner\r\n\
    DTSTART;TZID=Europe/Oslo:20261120T180000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

const WORK_MOST: Duration = Duration::from_secs(2);

pub(crate) type Shared<T> = Arc<Mutex<T>>;

/// What the stand-in answers for each path, and every request it got.
#[derive(Default)]
pub(crate) struct StandIn {
    /// Status, more headers, and the body.
    pages: BTreeMap<String, (u16, String, String)>,
    requests: Vec<String>,
}

pub(crate) async fn stand_in() -> (String, Shared<StandIn>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let base = format!("http://{}", listener.local_addr().expect("bound"));
    let state: Shared<StandIn> = Shared::default();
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
            let head = String::from_utf8_lossy(&head).into_owned();
            let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
            let response = {
                let mut state = shared.lock().expect("state");
                state.requests.push(head.to_lowercase());
                let (status, headers, body) =
                    state
                        .pages
                        .get(&path)
                        .cloned()
                        .unwrap_or((404, String::new(), String::new()));
                format!(
                    "HTTP/1.1 {status} X\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len(),
                )
            };
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (base, state)
}

pub(crate) fn page(stand_in: &Shared<StandIn>, path: &str, status: u16, headers: &str, body: &str) {
    stand_in.lock().expect("state").pages.insert(
        path.to_owned(),
        (status, headers.to_owned(), body.to_owned()),
    );
}

#[derive(Default)]
struct Heard {
    entities: Vec<String>,
    removed: Vec<String>,
    health: Vec<Health>,
    available: BTreeMap<String, Availability>,
    waiting: Vec<Waiting>,
}

struct World {
    heard: Shared<Heard>,
    clock: Arc<AtomicI64>,
    /// How many times it looked at the clock.
    looks: Arc<AtomicUsize>,
    reports: Reports,
    states: Mutex<BTreeMap<String, CalendarState>>,
    /// Held open: a core that lets go of these is one that is stopping.
    _calls: mpsc::Sender<IncomingCall>,
    _actions: mpsc::Sender<IncomingAction>,
    _stop: watch::Sender<bool>,
    running: tokio::task::JoinHandle<Result<(), ProtocolError>>,
}

fn start(settings: Value, zone: Option<&str>, stored: Shared<Option<Value>>) -> World {
    start_looking(Duration::from_millis(10), settings, zone, stored)
}

fn start_looking(
    look: Duration,
    settings: Value,
    zone: Option<&str>,
    stored: Shared<Option<Value>>,
) -> World {
    let (ctx, host) = host::connect();
    let heard: Shared<Heard> = Shared::default();
    let clock = Arc::new(AtomicI64::new(MORNING));
    let home = HomeSettings {
        time_zone: zone.map(|zone| zone.parse().expect("a zone")),
        location: None,
    };
    let mut ops = host.ops;
    let hears = Arc::clone(&heard);
    tokio::spawn(async move {
        while let Some(op) = ops.recv().await {
            let mut heard = hears.lock().expect("heard");
            match op {
                Op::DescribeDevice(_, reply) => drop(reply.send(Ok(()))),
                Op::DescribeEntity(entity, reply) => {
                    heard.entities.push(format!(
                        "{} {}",
                        entity.unique_id,
                        entity.suggested_object_id.expect("an id")
                    ));
                    let _ = reply.send(Ok(()));
                }
                Op::RemoveEntity(unique_id, reply) => {
                    heard.removed.push(unique_id.to_string());
                    let _ = reply.send(Ok(()));
                }
                Op::SetAvailability(AvailabilityTarget::Entities(all), availability, reply) => {
                    for one in all {
                        heard.available.insert(one.to_string(), availability);
                    }
                    let _ = reply.send(Ok(()));
                }
                Op::SetHealth(health) => heard.health.push(health),
                Op::SetWaiting(waiting) => heard.waiting = waiting,
                Op::Load(_, reply) => {
                    drop(reply.send(Ok(stored.lock().expect("kept").clone())));
                }
                Op::Store(_, value, reply) => {
                    *stored.lock().expect("kept") = value;
                    let _ = reply.send(Ok(()));
                }
                Op::Place(reply) => drop(reply.send(Ok(home.clone().into()))),
                other => panic!("not expected: {other:?}"),
            }
        }
    });
    let reads = Arc::clone(&clock);
    let looks = Arc::new(AtomicUsize::new(0));
    let counts = Arc::clone(&looks);
    let timing = Timing {
        look,
        zone_every: 0,
        work_most: WORK_MOST,
        now: Arc::new(move || {
            counts.fetch_add(1, Ordering::SeqCst);
            Timestamp::from_second(reads.load(Ordering::SeqCst)).expect("a moment")
        }),
    };
    let settings = serde_json::from_value(settings).expect("settings");
    let running = tokio::spawn(drive(settings, ctx, timing));
    World {
        heard,
        clock,
        looks,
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
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            for report in self.reports.drain() {
                if let Some(State::Calendar(calendar)) = report.state {
                    calendar.validate().expect("a valid state");
                    self.states
                        .lock()
                        .expect("states")
                        .insert(report.unique_id.to_string(), calendar);
                }
            }
            if check(self) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline && !self.running.is_finished(),
                "never: {what}; {:?}",
                self.heard.lock().expect("heard").health
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// What a calendar says: whether an event is on, that event, and the one after it.
    fn says(&self, name: &str) -> Option<(bool, String, String)> {
        let states = self.states.lock().expect("states");
        let state = states.get(&format!("calendar-{name}"))?;
        let one = |event: Option<&irori_types::CalendarEvent>| {
            event.map(|event| event.summary.clone()).unwrap_or_default()
        };
        Some((
            state.on,
            one(state.event.as_ref()),
            one(state.next.as_deref()),
        ))
    }

    fn health(&self) -> Option<Health> {
        self.heard.lock().expect("heard").health.last().cloned()
    }

    fn degraded(&self, with: &str) -> bool {
        matches!(self.health(), Some(Health::Degraded(why)) if why.contains(with))
    }

    fn available(&self, name: &str) -> Option<Availability> {
        self.heard
            .lock()
            .expect("heard")
            .available
            .get(&format!("calendar-{name}"))
            .copied()
    }

    fn to(&self, seconds: i64) {
        self.clock.store(MORNING + seconds, Ordering::SeqCst);
    }
}

fn is(on: bool, event: &str, next: &str) -> Option<(bool, String, String)> {
    Some((on, event.to_owned(), next.to_owned()))
}

fn family(base: &str) -> Value {
    json!({
        "calendars": ["Family"],
        "links": { "Family": format!("{base}/{TOKEN}/basic.ics") }
    })
}

#[tokio::test]
async fn an_event_begins_and_ends_with_the_clock_and_without_another_read() {
    let (base, server) = stand_in().await;
    page(&server, &format!("/{TOKEN}/basic.ics"), 200, "", FAMILY);
    let world = start(family(&base), Some("Europe/Oslo"), Shared::default());
    world
        .until("the next event", |w| {
            w.says("Family") == is(false, "Dentist", "")
        })
        .await;
    assert_eq!(
        world.heard.lock().expect("heard").entities,
        ["calendar-Family family"]
    );
    world
        .until("running", |w| w.health() == Some(Health::Running))
        .await;

    // Within the read interval, so nothing is asked again.
    server.lock().expect("state").pages.clear();
    world.to(3600 - 14 * 60);
    world
        .until("asked again", |_| {
            server.lock().expect("state").requests.len() == 2
        })
        .await;
    world.to(3600);
    world
        .until("the dentist", |w| {
            w.says("Family") == is(true, "Dentist", "Dinner")
        })
        .await;
    world.to(3600 + 1800);
    world
        .until("dinner", |w| w.says("Family") == is(false, "Dinner", ""))
        .await;
}

#[tokio::test]
async fn one_calendar_failing_leaves_the_others_and_never_shows_its_link() {
    let (base, server) = stand_in().await;
    page(&server, "/family.ics", 200, "", FAMILY);
    page(&server, "/page", 200, "", "<html>Sign in</html>");
    let world = start(
        json!({
            "calendars": ["Family", "Bins", "Work"],
            "links": {
                "Family": format!("{base}/family.ics"),
                "Bins": format!("{base}/{TOKEN}.ics"),
                "Work": format!("{base}/page"),
            }
        }),
        Some("Europe/Oslo"),
        Shared::default(),
    );
    world
        .until("both problems", |w| {
            w.degraded("Bins: the server refused the link (HTTP 404)")
                && w.degraded("Work: the link does not lead to an iCalendar file")
                && w.says("Family").is_some()
        })
        .await;
    let heard = world.heard.lock().expect("heard");
    assert!(!format!("{:?}", heard.health).contains(TOKEN));
    // Both can be given another link.
    let asked: Vec<_> = heard.waiting.iter().map(|one| one.name.as_str()).collect();
    assert_eq!(asked, ["Bins", "Work"]);
    assert!(!format!("{:?}", heard.waiting).contains(TOKEN));
    // One that was never read isn't made.
    assert_eq!(heard.entities, ["calendar-Family family"]);
}

/// A small file that takes far longer than allowed: each event looks for 30 February up to the
/// last year there is.
#[tokio::test]
async fn a_calendar_that_takes_too_long_holds_up_no_other() {
    let (base, server) = stand_in().await;
    let never = "BEGIN:VEVENT\r\nDTSTART:20260101T080000Z\r\n\
        RRULE:FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30\r\nEND:VEVENT\r\n";
    let heavy = format!("BEGIN:VCALENDAR\r\n{}END:VCALENDAR\r\n", never.repeat(3000));
    page(&server, "/family.ics", 200, "", FAMILY);
    page(&server, "/heavy.ics", 200, "", &heavy);
    let world = start(
        json!({
            "calendars": ["Heavy", "Family"],
            "links": {
                "Family": format!("{base}/family.ics"),
                "Heavy": format!("{base}/heavy.ics"),
            }
        }),
        Some("Europe/Oslo"),
        Shared::default(),
    );
    let given_up = "Heavy: not shown, its repeating events cannot be worked out in time";
    world
        .until("the other one", |w| {
            w.says("Family") == is(false, "Dentist", "")
        })
        .await;
    world.to(3600);
    world
        .until("the dentist", |w| {
            w.says("Family") == is(true, "Dentist", "Dinner")
        })
        .await;
    assert!(!world.degraded(given_up), "it waited");
    world.until("given up", |w| w.degraded(given_up)).await;
    assert_eq!(world.available("Heavy"), None);
    assert_eq!(world.available("Family"), Some(Availability::Available));
}

#[tokio::test]
async fn an_unknown_time_zone_is_said() {
    let (base, server) = stand_in().await;
    let calendar = FAMILY.replacen("Europe/Oslo", "Nowhere", 2);
    page(&server, &format!("/{TOKEN}/basic.ics"), 200, "", &calendar);
    let world = start(family(&base), Some("Europe/Oslo"), Shared::default());
    world
        .until("told", |w| {
            w.degraded("Family: 1 event is in an unknown time zone and is shown in the home's")
        })
        .await;
    assert_eq!(world.says("Family"), is(false, "Dentist", ""));
}

#[tokio::test]
async fn an_unchanged_calendar_is_not_sent_again_and_a_lost_one_goes_after_a_day() {
    let (base, server) = stand_in().await;
    let path = format!("/{TOKEN}/basic.ics");
    page(&server, &path, 200, "etag: \"one\"\r\n", FAMILY);
    let world = start(family(&base), Some("Europe/Oslo"), Shared::default());
    world.until("read", |w| w.says("Family").is_some()).await;

    page(&server, &path, 304, "", "");
    world.to(16 * 60);
    world
        .until("asked whether it changed", |_| {
            server
                .lock()
                .expect("state")
                .requests
                .iter()
                .any(|request| request.contains("if-none-match: \"one\""))
        })
        .await;
    assert_eq!(world.health(), Some(Health::Running));

    page(&server, &path, 500, "", "");
    world.to(3 * 3600);
    // The answer before may only be taken in now, and the next read is counted from then: the
    // clock goes on until that read has happened too.
    world
        .until("the failure", |w| {
            w.clock.fetch_add(20, Ordering::SeqCst);
            w.degraded("HTTP 500")
        })
        .await;
    assert_eq!(world.available("Family"), Some(Availability::Available));
    // Its link worked, so it isn't asked for again.
    assert!(world.heard.lock().expect("heard").waiting.is_empty());
    world.to(2 * STALE);
    world
        .until("gone", |w| {
            w.available("Family") == Some(Availability::Unavailable)
        })
        .await;

    page(&server, &path, 200, "", FAMILY);
    world.to(2 * STALE + 4 * 3600);
    world
        .until("back", |w| {
            // As above: a failed read may still be on its way in.
            w.clock.fetch_add(20, Ordering::SeqCst);
            w.available("Family") == Some(Availability::Available)
                && w.says("Family") == is(false, "", "")
                && w.health() == Some(Health::Running)
        })
        .await;
}

/// The moment it was to be worked out again has passed, and isn't waited for over and over.
#[tokio::test]
async fn a_lost_calendar_is_not_looked_at_without_pause() {
    let (base, server) = stand_in().await;
    let path = format!("/{TOKEN}/basic.ics");
    page(&server, &path, 200, "", FAMILY);
    let world = start_looking(
        Duration::from_millis(100),
        family(&base),
        Some("Europe/Oslo"),
        Shared::default(),
    );
    world.until("read", |w| w.says("Family").is_some()).await;
    page(&server, &path, 500, "", "");
    world.to(2 * STALE);
    world
        .until("gone", |w| {
            w.available("Family") == Some(Availability::Unavailable) && w.degraded("HTTP 500")
        })
        .await;

    let before = world.looks.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let looks = world.looks.load(Ordering::SeqCst) - before;
    // Ten, and one or two more for a read; hundreds without the pause.
    assert!(looks < 30, "looked {looks} times in a second");
}

/// One link can't be put into a text that holds them all, so no box is offered that would fail.
#[tokio::test]
async fn links_typed_in_the_settings_are_corrected_there() {
    let world = start(
        json!({ "calendars": ["Family"], "links": "Bins=http://127.0.0.1:9/b.ics" }),
        Some("Europe/Oslo"),
        Shared::default(),
    );
    world
        .until("asked", |w| w.degraded("1 calendar needs a link"))
        .await;
    let heard = world.heard.lock().expect("heard");
    assert!(heard.waiting[0].secret.is_none());
    assert!(heard.waiting[0].reason.contains("under Links"));
}

#[tokio::test]
async fn a_calendar_without_a_link_asks_for_one_and_a_removed_one_goes() {
    let stored = Arc::new(Mutex::new(Some(json!(["calendar-Old", "calendar-Family"]))));
    let world = start(
        json!({ "calendars": ["Family"] }),
        Some("Europe/Oslo"),
        Arc::clone(&stored),
    );
    world
        .until("asked", |w| w.degraded("1 calendar needs a link"))
        .await;
    let heard = world.heard.lock().expect("heard");
    let secret = heard.waiting[0].secret.clone().expect("a box for the link");
    assert_eq!(secret.path, ["links", "Family"]);
    assert_eq!(heard.removed, ["calendar-Old"]);
    assert_eq!(
        *stored.lock().expect("kept"),
        Some(json!(["calendar-Family"]))
    );
}

#[tokio::test]
async fn a_home_without_a_time_zone_is_told_so() {
    let (base, server) = stand_in().await;
    page(&server, &format!("/{TOKEN}/basic.ics"), 200, "", FAMILY);
    let world = start(family(&base), None, Shared::default());
    world
        .until("told", |w| w.degraded("Set the home's time zone"))
        .await;
    assert_eq!(world.says("Family"), None);
}
