//! The extension against a made-up monitor on this computer. `irori_protocol::host` stands in for
//! Irori, so neither Irori nor a device is needed.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_protocol::host::{self, HostEnd, Op};
use irori_protocol::{AvailabilityTarget, Health, Protocol, Rejected, ServiceErrorCode};
use irori_types::{
    Availability, Context, ContextId, Origin, SensorState, SensorValue, Service, ServiceCall,
    State, StateReport, SwitchState, UniqueId,
};
use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::fake::Fake;
use crate::{AirMonitor, NO_MONITORS, Settings, drive};

const SWITCH: &str = "0a1b2c3d4e5f-send_data";
const CO2: &str = "0a1b2c3d4e5f-co2";
const FIRST: &str = "0a1b2c3d4e5f";
const SECOND: &str = "0a1b2c3d4e60";

/// What Irori was told.
#[derive(Debug, Default)]
struct Told {
    entities: Vec<String>,
    availability: Vec<Availability>,
    /// Whether each device is shown as available, as Irori keeps it for a device that nobody has
    /// added yet: a new one is available, and describing it again changes nothing.
    shown: BTreeMap<String, bool>,
    health: Vec<Health>,
    states: BTreeMap<String, StateReport>,
    /// Refuse every device.
    refuse: bool,
    /// Refuse the entity with this id.
    refuse_entity: Option<&'static str>,
}

struct Irori {
    told: Arc<Mutex<Told>>,
    calls: mpsc::Sender<irori_protocol::IncomingCall>,
    stop: watch::Sender<bool>,
    run: tokio::task::JoinHandle<Result<(), irori_protocol::ProtocolError>>,
}

fn start(monitors: &[&Fake]) -> Irori {
    let settings = Settings {
        monitors: monitors.iter().map(|fake| fake.address).collect(),
        ..Settings::default()
    };
    let (
        ctx,
        HostEnd {
            mut ops,
            reports,
            calls,
            stop,
            ..
        },
    ) = host::connect();
    let told = Arc::new(Mutex::new(Told::default()));
    let log = Arc::clone(&told);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                op = ops.recv() => match op {
                    Some(Op::DescribeDevice(device, reply)) => {
                        let mut log = log.lock().expect("log");
                        let answer = if log.refuse {
                            Err(Rejected("refused by the test".to_owned()))
                        } else {
                            log.shown.entry(device.unique_id.to_string()).or_insert(true);
                            Ok(())
                        };
                        let _ = reply.send(answer);
                    }
                    Some(Op::DescribeEntity(entity, reply)) => {
                        let mut log = log.lock().expect("log");
                        let id = entity.unique_id.to_string();
                        let answer = if log.refuse_entity == Some(id.as_str()) {
                            Err(Rejected("refused by the test".to_owned()))
                        } else {
                            log.entities.push(id);
                            Ok(())
                        };
                        let _ = reply.send(answer);
                    }
                    Some(Op::SetAvailability(target, availability, reply)) => {
                        let mut log = log.lock().expect("log");
                        if let AvailabilityTarget::Device(device) = target {
                            let available = availability == Availability::Available;
                            log.shown.insert(device.to_string(), available);
                        }
                        log.availability.push(availability);
                        let _ = reply.send(Ok(()));
                    }
                    Some(Op::SetHealth(health)) => log.lock().expect("log").health.push(health),
                    // A later version of the SDK can have more operations.
                    Some(_) => {}
                    None => return,
                },
                () = reports.ready() => {
                    for report in reports.drain() {
                        let id = report.unique_id.to_string();
                        log.lock().expect("log").states.insert(id, report);
                    }
                }
            }
        }
    });
    let run = tokio::spawn(async move { drive(ctx, &settings, Duration::from_millis(50)).await });
    Irori {
        told,
        calls,
        stop,
        run,
    }
}

impl Irori {
    async fn until(&self, what: &str, check: impl Fn(&Told) -> bool) {
        for _ in 0..500 {
            if check(&self.told.lock().expect("log")) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "never happened: {what}. {:?}",
            self.told.lock().expect("log")
        );
    }

    async fn call(&self, id: &str, service: Service) -> Result<(), irori_protocol::ServiceError> {
        let (call, answer) = host::incoming_call(ServiceCall {
            unique_id: UniqueId::try_from(id.to_owned()).expect("an id"),
            service,
            context: context(),
        });
        self.calls.send(call).await.expect("the extension runs");
        answer.await.expect("every call is answered")
    }
}

fn context() -> Context {
    Context {
        id: ContextId::try_from("01JAAAAAAAAAAAAAAAAAAAAAAA".to_owned()).expect("an id"),
        parent_id: None,
        origin: Origin::System,
    }
}

fn state(told: &Told, id: &str) -> Option<State> {
    told.states.get(id).and_then(|report| report.state.clone())
}

fn number(value: f64) -> Option<State> {
    Some(State::Sensor(SensorState {
        value: SensorValue::Number(value),
    }))
}

#[test]
fn the_manifest_is_valid_and_names_this_program() {
    let manifest = irori_protocol::parse_manifest(AirMonitor::MANIFEST).expect("a valid manifest");
    let command = format!("command = \"bin/{}\"", env!("CARGO_PKG_NAME"));
    assert!(
        AirMonitor::MANIFEST.contains(&command),
        "`run` needs {command}"
    );
    assert_eq!(
        manifest.extension.version.to_string(),
        env!("CARGO_PKG_VERSION"),
        "Cargo.toml and irori-extension.toml have the same version"
    );
}

#[tokio::test]
async fn a_monitor_becomes_a_device_with_its_readings() {
    let fake = Fake::start(0).await.expect("a free port");
    let irori = start(&[&fake]);
    irori
        .until("a reading", |told| state(told, CO2) == number(612.0))
        .await;
    {
        let told = irori.told.lock().expect("log");
        assert_eq!(
            told.entities.len(),
            5,
            "four sensors and a switch: {told:?}"
        );
        assert_eq!(told.health, [Health::Running]);
    }

    // A reading that is missing later is unknown, not the last value and not zero.
    fake.state().measures["rco2"] = json!(null);
    irori
        .until("an unknown state", |told| state(told, CO2).is_none())
        .await;

    irori.stop.send(true).expect("the extension runs");
    irori.run.await.expect("no panic").expect("a clean stop");
}

#[tokio::test]
async fn a_silent_monitor_is_unavailable_until_it_answers() {
    let fake = Fake::start(0).await.expect("a free port");
    let irori = start(&[&fake]);
    irori
        .until("a reading", |told| told.states.contains_key(CO2))
        .await;

    fake.state().gone = true;
    irori
        .until("unavailable", |told| {
            told.availability.last() == Some(&Availability::Unavailable)
                && matches!(told.health.last(), Some(Health::Degraded(_)))
        })
        .await;
    let refused = irori
        .call(SWITCH, Service::SwitchTurnOff)
        .await
        .expect_err("no monitor");
    assert_eq!(refused.code, ServiceErrorCode::Unavailable);

    fake.state().gone = false;
    irori
        .until("available", |told| {
            told.availability.last() == Some(&Availability::Available)
                && told.health.last() == Some(&Health::Running)
        })
        .await;
}

#[tokio::test]
async fn a_monitor_that_returns_with_new_firmware_is_available() {
    let fake = Fake::start(0).await.expect("a free port");
    let irori = start(&[&fake]);
    irori
        .until("a reading", |told| told.states.contains_key(CO2))
        .await;
    fake.state().gone = true;
    irori
        .until("unavailable", |told| told.shown.get(FIRST) == Some(&false))
        .await;

    {
        let mut state = fake.state();
        state.measures["firmware"] = json!("9.9.9");
        state.gone = false;
    }
    irori
        .until("available", |told| told.shown.get(FIRST) == Some(&true))
        .await;
}

/// Two monitors, both described.
async fn two_monitors() -> (Fake, Fake, Irori) {
    let one = Fake::start(0).await.expect("a free port");
    let two = Fake::start(0).await.expect("a free port");
    two.state().measures["serialno"] = json!(SECOND);
    let irori = start(&[&one, &two]);
    irori
        .until("two devices", |told| {
            told.shown.get(FIRST) == Some(&true) && told.shown.get(SECOND) == Some(&true)
        })
        .await;
    (one, two, irori)
}

#[tokio::test]
async fn a_monitor_that_moves_to_another_listed_address_stays_available() {
    let (one, two, irori) = two_monitors().await;
    two.state().measures["serialno"] = json!(FIRST);
    irori
        .until("the second monitor is gone", |told| {
            told.shown.get(SECOND) == Some(&false)
        })
        .await;
    one.state().gone = true;
    irori
        .until("the first address is silent", |told| {
            matches!(told.health.last(), Some(Health::Degraded(_)))
        })
        .await;
    assert_eq!(
        irori.told.lock().expect("log").shown.get(FIRST),
        Some(&true)
    );

    // A command goes to the address that answers.
    irori
        .call(SWITCH, Service::SwitchTurnOff)
        .await
        .expect("taken");
    assert_eq!(two.state().config["postDataToAirGradient"], json!(false));
}

#[tokio::test]
async fn monitors_that_swap_addresses_stay_available() {
    let (one, two, irori) = two_monitors().await;
    one.state().measures = json!({ "serialno": SECOND, "rco2": 700 });
    two.state().measures = json!({ "serialno": FIRST, "rco2": 800 });
    irori
        .until("readings from the new addresses", |told| {
            state(told, CO2) == number(800.0)
                && state(told, &format!("{SECOND}-co2")) == number(700.0)
        })
        .await;
    irori
        .until("both available", |told| {
            told.shown.values().all(|shown| *shown)
        })
        .await;
}

#[tokio::test]
async fn a_refused_monitor_is_said_until_irori_takes_it() {
    let fake = Fake::start(0).await.expect("a free port");
    let irori = start(&[&fake]);
    irori.told.lock().expect("log").refuse = true;
    irori
        .until("the refusal", |told| {
            matches!(told.health.last(), Some(Health::Degraded(why)) if why.contains("cannot be shown"))
        })
        .await;
    irori.told.lock().expect("log").refuse = false;
    irori
        .until("running", |told| {
            told.health.last() == Some(&Health::Running)
        })
        .await;
}

#[tokio::test]
async fn a_monitor_with_a_refused_entity_still_becomes_unavailable() {
    let fake = Fake::start(0).await.expect("a free port");
    let irori = start(&[&fake]);
    irori.told.lock().expect("log").refuse_entity = Some(SWITCH);
    irori
        .until("the refusal", |told| {
            matches!(told.health.last(), Some(Health::Degraded(why)) if why.contains("cannot be shown"))
        })
        .await;
    fake.state().gone = true;
    irori
        .until("unavailable", |told| told.shown.get(FIRST) == Some(&false))
        .await;
}

#[tokio::test]
async fn a_command_changes_the_monitor_or_says_why_not() {
    let fake = Fake::start(0).await.expect("a free port");
    let irori = start(&[&fake]);
    irori
        .until("a reading", |told| told.states.contains_key(SWITCH))
        .await;

    let (_, sent) = tokio::join!(
        irori.until("the change", |told| {
            told.states.get(SWITCH).is_some_and(|report| {
                report.state == Some(State::Switch(SwitchState { on: false }))
            })
        }),
        irori.call(SWITCH, Service::SwitchTurnOff)
    );
    sent.expect("taken");
    assert_eq!(fake.state().config["postDataToAirGradient"], json!(false));

    fake.state().refuse = true;
    let refused = irori
        .call(SWITCH, Service::SwitchTurnOn)
        .await
        .expect_err("refused");
    assert_eq!(refused.code, ServiceErrorCode::Failed);
    assert!(refused.message.contains("400"), "{}", refused.message);
    assert!(
        irori.call(CO2, Service::SwitchTurnOn).await.is_err(),
        "a sensor takes no command"
    );
}

#[test]
fn a_report_after_a_command_names_the_command() {
    let reading = crate::monitor::Reading {
        serial: "0a1b2c3d4e5f".to_owned(),
        model: None,
        firmware: None,
        values: BTreeMap::new(),
        sends_data: Some(true),
    };
    let changed = UniqueId::try_from(SWITCH.to_owned()).expect("an id");
    let answers = (changed, context().id);
    let reports = crate::map::reports(&reading, &Default::default(), Some(&answers)).expect("ids");
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].caused_by.as_ref(), Some(&answers.1));
}

#[tokio::test]
async fn no_monitors_is_said_and_is_not_an_error() {
    let irori = start(&[]);
    irori
        .until("the reason", |told| {
            told.health == [Health::Degraded(NO_MONITORS.to_owned())]
        })
        .await;
}
