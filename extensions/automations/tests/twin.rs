//! Issue #199: a flow brought over from Home Assistant, turned on and off, against a fake core
//! that plays the Home Assistant extension's part (its twin list and the automations' states).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_engine_automations::store::Store;
use irori_engine_automations::{Service, serve};
use irori_protocol::engine::Caller;
use irori_protocol::{FromExt, ToExt};
use irori_types::{
    Capabilities, Entity, EntityId, EntityState, LightCapabilities, LightState, Name, State,
    Timestamp, UniqueId,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

const LIGHT: &str = "light.hall";
const TWIN: &str = "automation.hall_light";

/// What the fake Home Assistant extension holds: each automation's state, the twins it switched
/// off, whether it refuses, and every ask in order.
#[derive(Debug, Default)]
struct Ha {
    on: BTreeMap<String, bool>,
    held: Vec<String>,
    refuse: bool,
    asked: Vec<String>,
    /// What each automation acts on, by its `entity_id`: a name and `unique_id`s. `None` is an
    /// extension older than the question (issue #224). Asking for it is counted apart.
    acting: Option<BTreeMap<String, (String, Vec<String>)>>,
    acting_asked: usize,
    /// More said of an automation: `beside` and `within`.
    wider: BTreeMap<String, Value>,
    /// Automations whose setup does not come in time.
    unread: Vec<String>,
    /// No Home Assistant extension in this home.
    absent: bool,
    /// More of the home's entities, and which are copies, as the core says them.
    entities: Vec<Value>,
    copies: Value,
}

type Shared = Arc<Mutex<Ha>>;

fn light() -> (Entity, EntityState) {
    let entity = Entity {
        table: None,
        description: None,
        id: EntityId::try_from(LIGHT).expect("an id"),
        protocol: "homeassistant".parse().expect("valid"),
        unique_id: UniqueId::try_from("r-hall").expect("valid"),
        name: Name::try_from("Hall light").expect("valid"),
        device_id: None,
        area_id: None,
        capabilities: Capabilities::Light(LightCapabilities {
            brightness: false,
            color_temp_kelvin: None,
            rgb: false,
        }),
        entity_category: None,
    };
    let at: Timestamp = "2026-09-29T20:00:00Z".parse().expect("a time");
    let state = EntityState {
        entity_id: entity.id.clone(),
        state: Some(State::Light(LightState {
            on: false,
            brightness: None,
            color_mode: None,
            color_temp_kelvin: None,
            rgb: None,
        })),
        attributes: BTreeMap::default(),
        availability: irori_types::Availability::Available,
        last_changed: at,
        last_updated: at,
        last_reported: at,
        context: irori_types::Context {
            id: irori_types::ContextId::try_from("01K5B2Q9A1B2C3D4E5F6G7H8J9").expect("id"),
            parent_id: None,
            origin: irori_types::Origin::System,
        },
    };
    (entity, state)
}

/// The Home Assistant extension's answer to `method`, as it would give it.
fn answer(ha: &mut Ha, method: &str, params: &Value) -> Result<Value, String> {
    if method == "automations.acting" {
        ha.acting_asked += 1;
        let Some(acting) = &ha.acting else {
            return Err(format!("this extension does not answer `{method}`"));
        };
        let on = acting
            .iter()
            .filter(|(id, _)| ha.on.get(*id) == Some(&true) && !ha.unread.contains(*id))
            .map(|(id, (name, acts_on))| {
                let mut one = json!({ "entity_id": id, "name": name, "acts_on": acts_on });
                for (key, more) in ha
                    .wider
                    .get(id)
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                {
                    one[key] = more.clone();
                }
                one
            })
            .collect::<Vec<_>>();
        return Ok(json!({ "automations": on, "unread": ha.unread }));
    }
    ha.asked.push(method.to_owned());
    if ha.absent {
        return Err("`homeassistant` is not running".to_owned());
    }
    let entity_id = params["entity_id"].as_str().unwrap_or("").to_owned();
    match method {
        "automations.list" => Ok(json!({ "automations": [], "entities": {} })),
        "twins.list" => Ok(json!({
            "twins": ha.held.iter().map(|e| json!({ "entity_id": e, "name": e })).collect::<Vec<_>>()
        })),
        "twin.hand_over" if ha.refuse => {
            Err("Home Assistant did not switch it off: locked".to_owned())
        }
        "twin.hand_over" => {
            if ha.on.get(&entity_id) == Some(&true) {
                ha.on.insert(entity_id.clone(), false);
                ha.held.push(entity_id);
                Ok(json!({ "switched_off": true }))
            } else {
                Ok(json!({ "switched_off": false, "already_off": true }))
            }
        }
        "twin.give_back" => {
            if ha.held.contains(&entity_id) {
                ha.held.retain(|e| *e != entity_id);
                ha.on.insert(entity_id, true);
                Ok(json!({ "switched_on": true }))
            } else {
                Ok(json!({ "switched_on": false }))
            }
        }
        other => Err(format!("no `{other}`")),
    }
}

/// The core: answers the engine, passes on the page's questions from `asks`, and their answers
/// back on `answers`.
async fn fake_core(
    stream: tokio::io::DuplexStream,
    ha: Shared,
    mut asks: mpsc::UnboundedReceiver<ToExt>,
    answers: mpsc::UnboundedSender<(u64, Result<Value, String>)>,
) {
    let (read, mut write) = tokio::io::split(stream);
    let (entity, state) = light();
    write
        .write_all(b"{\"type\":\"hello\",\"settings\":{}}\n")
        .await
        .expect("hello");
    let mut lines = tokio::io::BufReader::new(read).lines();
    let send = |message: ToExt| {
        let mut text = serde_json::to_string(&message).expect("serializes");
        text.push('\n');
        text
    };
    loop {
        tokio::select! {
            Some(ask) = asks.recv() => {
                write.write_all(send(ask).as_bytes()).await.expect("write");
            }
            line = lines.next_line() => {
                let Ok(Some(line)) = line else { return };
                let message: FromExt = serde_json::from_str(&line).expect("a message");
                let reply = match message {
                    FromExt::Subscribe { id, .. } | FromExt::CallService { id, .. } => {
                        ToExt::Answer { id, value: Some(Value::Null), error: None }
                    }
                    FromExt::GetStates { id } => {
                        ToExt::Answer { id, value: Some(json!([state])), error: None }
                    }
                    FromExt::GetRegistry { id } => {
                        let ha = ha.lock().expect("ha");
                        let mut home =
                            json!({ "entities": [entity], "timezone": true, "location": true });
                        if let Some(all) = home["entities"].as_array_mut() {
                            all.extend(ha.entities.iter().cloned());
                        }
                        if !ha.copies.is_null() {
                            home["copies"] = ha.copies.clone();
                        }
                        ToExt::Answer { id, value: Some(home), error: None }
                    }
                    FromExt::GetReach { id, .. } => ToExt::Answer {
                        id,
                        value: Some(json!({ "here": true, "name": "Ana", "owner": false })),
                        error: None,
                    },
                    FromExt::GetHistory { id, .. } => {
                        ToExt::Answer { id, value: Some(json!({})), error: None }
                    }
                    FromExt::AskExtension { id, extension, method, params } => {
                        assert_eq!(extension.as_str(), "homeassistant");
                        let answered = answer(&mut ha.lock().expect("ha"), &method, &params);
                        let (value, error) = match answered {
                            Ok(value) => (Some(value), None),
                            Err(why) => (None, Some(why)),
                        };
                        ToExt::Answer { id, value, error }
                    }
                    FromExt::AppAnswer { id, value, error } => {
                        let _ = answers.send((id, match error {
                            Some(why) => Err(why),
                            None => Ok(value.unwrap_or(Value::Null)),
                        }));
                        continue;
                    }
                    _ => continue,
                };
                write.write_all(send(reply).as_bytes()).await.expect("write");
            }
        }
    }
}

struct Page {
    asks: mpsc::UnboundedSender<ToExt>,
    answers: mpsc::UnboundedReceiver<(u64, Result<Value, String>)>,
    next: u64,
}

impl Page {
    async fn ask(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.ask_as(None, method, params).await
    }

    async fn ask_as(
        &mut self,
        caller: Option<Caller>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        self.asks
            .send(ToExt::AppRequest {
                id,
                method: method.to_owned(),
                params,
                caller,
                from: None,
            })
            .expect("the core");
        let (answered, result) = tokio::time::timeout(Duration::from_secs(10), self.answers.recv())
            .await
            .expect("an answer in time")
            .expect("an answer");
        assert_eq!(answered, id);
        result
    }
}

fn flow(enabled: bool) -> Value {
    json!({
        "id": "hall_light",
        "name": "Hall light",
        "enabled": enabled,
        "home_assistant": { "entity_id": TWIN, "id": "1700000000001" },
        "nodes": {
            "t": { "type": "trigger", "trigger": { "type": "state", "entity": LIGHT, "to": true } },
            "off": { "type": "call", "service": "light.turn_off", "entity": LIGHT },
        },
        "wires": [["t", "off"]],
    })
}

async fn started(dir: &std::path::Path, ha: &Shared) -> Page {
    let (core_end, engine_end) = tokio::io::duplex(1 << 20);
    let (asks_tx, asks) = mpsc::unbounded_channel();
    let (answers_tx, answers) = mpsc::unbounded_channel();
    tokio::spawn(fake_core(core_end, ha.clone(), asks, answers_tx));
    let (read, write) = tokio::io::split(engine_end);
    let (_, client, incoming) = irori_protocol::engine::connect(read, write)
        .await
        .expect("connects");
    let store = Store::open(dir.join("flows"), dir.join("data"));
    let (service, calls) = Service::start(client, store).await.expect("starts");
    // The service's loop isn't `Send`: it runs on the test's own thread.
    tokio::task::spawn_local(serve(service, incoming, calls));
    // Once it sees Home Assistant, it reads what Irori switched off there, to put it right.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !ha
        .lock()
        .expect("ha")
        .asked
        .iter()
        .any(|m| m == "twins.list")
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never read the list"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    ha.lock().expect("ha").asked.clear();
    Page {
        asks: asks_tx,
        answers,
        next: 0,
    }
}

fn enabled(dir: &std::path::Path) -> bool {
    let text = std::fs::read_to_string(dir.join("flows/hall_light.json")).expect("the flow");
    let flow: Value = serde_json::from_str(&text).expect("json");
    flow["enabled"] != json!(false)
}

#[tokio::test]
async fn turning_a_brought_over_flow_on_hands_its_twin_over_and_back() {
    tokio::task::LocalSet::new()
        .run_until(hands_over_and_back())
        .await;
}

async fn hands_over_and_back() {
    let dir = tempfile::tempdir().expect("a dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    std::fs::write(
        dir.path().join("flows/hall_light.json"),
        flow(false).to_string(),
    )
    .expect("wrote");
    let ha = Shared::default();
    ha.lock().expect("ha").on.insert(TWIN.to_owned(), true);
    let mut page = started(dir.path(), &ha).await;

    // Not without the page's warning: nothing asked of Home Assistant, the flow stays off.
    let why = page
        .ask(
            "flows.enable",
            json!({ "id": "hall_light", "enabled": true }),
        )
        .await
        .expect_err("needs the warning");
    assert!(why.contains(TWIN), "{why}");
    assert!(!enabled(dir.path()));
    // Nor by saving it turned on, or any other way round.
    page.ask("flows.save", json!({ "flow": flow(true) }))
        .await
        .expect("saved");
    assert!(!enabled(dir.path()), "a save does not turn it on");
    assert!(ha.lock().expect("ha").asked.is_empty());

    // Home Assistant refuses: the flow stays off, and the page hears why.
    ha.lock().expect("ha").refuse = true;
    let why = page
        .ask(
            "flows.enable",
            json!({ "id": "hall_light", "enabled": true, "hand_over": true }),
        )
        .await
        .expect_err("refused");
    assert!(why.contains("stays off") && why.contains("locked"), "{why}");
    assert!(!enabled(dir.path()));
    ha.lock().expect("ha").refuse = false;

    // Confirmed: the twin goes off first, then the flow comes on.
    let answered = page
        .ask(
            "flows.enable",
            json!({ "id": "hall_light", "enabled": true, "hand_over": true }),
        )
        .await
        .expect("turned on");
    assert_eq!(answered["switched_off"], true, "{answered}");
    assert!(enabled(dir.path()));
    assert!(!ha.lock().expect("ha").on[TWIN]);

    // The list shows it, with its flow; nothing is given back while the flow runs.
    let listed = page
        .ask("home_assistant.automations", json!({}))
        .await
        .expect("a list");
    assert_eq!(
        listed["switched_off"],
        json!([{ "entity_id": TWIN, "name": TWIN, "waiting": false, "flow": "hall_light" }])
    );
    assert!(!ha.lock().expect("ha").on[TWIN]);

    // Off: the flow first, then the twin back on.
    page.ask(
        "flows.enable",
        json!({ "id": "hall_light", "enabled": false }),
    )
    .await
    .expect("turned off");
    assert!(!enabled(dir.path()));
    assert!(ha.lock().expect("ha").on[TWIN]);
    assert!(ha.lock().expect("ha").held.is_empty());

    // On again, then deleted: back on in Home Assistant too.
    page.ask(
        "flows.enable",
        json!({ "id": "hall_light", "enabled": true, "hand_over": true }),
    )
    .await
    .expect("turned on");
    assert!(!ha.lock().expect("ha").on[TWIN]);
    page.ask("flows.delete", json!({ "id": "hall_light" }))
        .await
        .expect("deleted");
    assert!(ha.lock().expect("ha").on[TWIN]);

    assert_eq!(
        ha.lock().expect("ha").asked,
        vec![
            "twin.hand_over",
            // Refused: what Irori switched off is read, in case it went off after all.
            "twins.list",
            "twin.hand_over",
            "automations.list",
            "twins.list",
            "twin.give_back",
            "twin.hand_over",
            "twin.give_back",
        ]
    );
}

/// A flow whose file went while its twin was off (or Irori stopped between the twin going off
/// and its flow going on): the twin is asked back once Automations starts, without the page.
#[tokio::test]
async fn a_twin_whose_flow_is_gone_is_given_back() {
    tokio::task::LocalSet::new().run_until(orphan()).await;
}

async fn orphan() {
    let dir = tempfile::tempdir().expect("a dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    let ha = Shared::default();
    {
        let mut ha = ha.lock().expect("ha");
        ha.on.insert(TWIN.to_owned(), false);
        ha.held.push(TWIN.to_owned());
    }
    let _page = started(dir.path(), &ha).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !ha.lock().expect("ha").on[TWIN] {
        assert!(tokio::time::Instant::now() < deadline, "never given back");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A twin the owner switched off in Home Assistant before is left alone: the flow comes on, and
/// turning it off never switches the automation on.
#[tokio::test]
async fn a_twin_already_off_stays_off() {
    tokio::task::LocalSet::new().run_until(already_off()).await;
}

async fn already_off() {
    let dir = tempfile::tempdir().expect("a dir");
    std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
    std::fs::write(
        dir.path().join("flows/hall_light.json"),
        flow(false).to_string(),
    )
    .expect("wrote");
    let ha = Shared::default();
    ha.lock().expect("ha").on.insert(TWIN.to_owned(), false);
    let mut page = started(dir.path(), &ha).await;
    let answered = page
        .ask(
            "flows.enable",
            json!({ "id": "hall_light", "enabled": true, "hand_over": true }),
        )
        .await
        .expect("turned on");
    assert_eq!(answered["already_off"], true, "{answered}");
    assert!(enabled(dir.path()));
    page.ask(
        "flows.enable",
        json!({ "id": "hall_light", "enabled": false }),
    )
    .await
    .expect("turned off");
    assert!(!ha.lock().expect("ha").on[TWIN]);
}

/// Another of the home's entities: its device, the extension it comes through and its
/// `unique_id` there.
fn also(id: &str, protocol: &str, unique_id: &str, device: &str) -> Value {
    let mut entity = json!(light().0);
    entity["id"] = json!(id);
    entity["protocol"] = json!(protocol);
    entity["unique_id"] = json!(unique_id);
    entity["device_id"] = json!(device);
    entity
}

/// A flow made in Irori that starts on the hall light and turns `entity` off.
fn mine(id: &str, entity: &str) -> Value {
    json!({
        "id": id,
        "name": id,
        "enabled": false,
        "nodes": {
            "t": { "type": "trigger", "trigger": { "type": "state", "entity": LIGHT, "to": true } },
            "off": { "type": "call", "service": "light.turn_off", "entity": entity },
        },
        "wires": [["t", "off"]],
    })
}

/// A home where `automation.hall_light` acts on a lamp with two lights on one device, and
/// `automation.porch` on a lamp Irori reaches itself.
fn acted_on() -> Shared {
    let ha = Shared::default();
    {
        let mut ha = ha.lock().expect("ha");
        ha.entities = vec![
            also("light.lamp", "homeassistant", "r-lamp", "ha_lamp"),
            also("light.lamp_ring", "homeassistant", "r-ring", "ha_lamp"),
            also("light.porch", "esphome", "porch-light", "esphome_porch"),
            also("light.other", "homeassistant", "r-other", "ha_other"),
            also("light.plug", "homeassistant", "r-plug", "ha_plug"),
            also("light.evening", "homeassistant", "r-evening", "ha_evening"),
        ];
        // It also switches a plug by an entity that is hidden there, and a lamp of this group.
        ha.wider.insert(
            "automation.porch".to_owned(),
            json!({ "beside": ["r-plug"], "within": ["r-evening"] }),
        );
        // Home Assistant's own copy of the porch lamp is not in the home.
        ha.copies = json!([
            { "protocol": "homeassistant", "unique_id": "r-porch", "device_id": "esphome_porch" },
        ]);
        ha.on.insert(TWIN.to_owned(), true);
        ha.on.insert("automation.porch".to_owned(), true);
        ha.on.insert("automation.off".to_owned(), false);
        let acts = |name: &str, on: &[&str]| {
            (
                name.to_owned(),
                on.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>(),
            )
        };
        ha.acting = Some(BTreeMap::from([
            (
                TWIN.to_owned(),
                acts("Lights at night", &["r-hall", "r-lamp"]),
            ),
            (
                "automation.porch".to_owned(),
                acts("Porch at dusk", &["r-porch"]),
            ),
            (
                "automation.off".to_owned(),
                acts("Switched off", &["r-lamp", "r-other"]),
            ),
        ]));
    }
    ha
}

/// Which flows the list warns about, each with the automations it names.
async fn warned(page: &mut Page) -> BTreeMap<String, Value> {
    let listed = page.ask("flows.list", json!({})).await.expect("a list");
    listed["flows"]
        .as_array()
        .expect("flows")
        .iter()
        .filter(|flow| flow.get("also_controlled_by").is_some())
        .map(|flow| {
            (
                flow["id"].as_str().expect("an id").to_owned(),
                flow["also_controlled_by"].clone(),
            )
        })
        .collect()
}

/// Asks for the list until it warns about `expected`: what Home Assistant's automations act on is
/// read beside the answers.
async fn until_warned(page: &mut Page, expected: &[(&str, &[&str])]) {
    let expected: BTreeMap<String, Value> = expected
        .iter()
        .map(|(id, names)| ((*id).to_owned(), json!(names)))
        .collect();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let found = warned(page).await;
        if found == expected {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "{found:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The messages of the warnings on a flow, checked as the page does while it is drawn.
async fn said(page: &mut Page, caller: Option<Caller>, flow: Value) -> Vec<String> {
    let problems = page
        .ask_as(caller, "flows.validate", json!({ "flow": flow }))
        .await
        .expect("checked");
    problems
        .as_array()
        .expect("problems")
        .iter()
        .map(|problem| {
            assert_eq!(problem["severity"], "warning", "{problem}");
            assert_eq!(problem["node"], "off", "{problem}");
            problem["message"].as_str().expect("a message").to_owned()
        })
        .collect()
}

/// Issue #224: a flow made in Irori that acts on a device one of Home Assistant's automations
/// acts on is warned about, naming the automation.
#[tokio::test]
async fn a_flow_on_a_device_home_assistant_also_controls_is_warned_about() {
    tokio::task::LocalSet::new().run_until(warns()).await;
}

async fn warns() {
    let dir = tempfile::tempdir().expect("a dir");
    let flows = dir.path().join("flows");
    std::fs::create_dir_all(&flows).expect("mkdir");
    for (id, entity) in [
        ("lamp", "light.lamp"),
        ("porch", "light.porch"),
        // Started by a light an automation acts on, acting on one that none does.
        ("other", "light.other"),
    ] {
        std::fs::write(
            flows.join(format!("{id}.json")),
            mine(id, entity).to_string(),
        )
        .expect("wrote");
    }
    // Brought over and off: Home Assistant runs it, so there is nothing to warn about.
    std::fs::write(flows.join("hall_light.json"), flow(false).to_string()).expect("wrote");
    let ha = acted_on();
    let mut page = started(dir.path(), &ha).await;

    until_warned(
        &mut page,
        &[
            ("lamp", &["Lights at night"]),
            // Through the copy Home Assistant has of a device Irori reaches itself.
            ("porch", &["Porch at dusk"]),
        ],
    )
    .await;

    // On the step that acts, naming the automation and what it controls.
    assert_eq!(
        said(&mut page, None, mine("new", "light.lamp")).await,
        [
            "The Home Assistant automation “Lights at night” also controls `light.lamp`. Irori and \
          Home Assistant can send it conflicting commands."
        ]
    );
    assert_eq!(
        said(&mut page, None, mine("new", "light.lamp_ring")).await,
        [
            "The Home Assistant automation “Lights at night” also controls `light.lamp`, on the \
          same device as `light.lamp_ring`. Their commands can conflict if both control the same \
          part of the device."
        ]
    );
    assert_eq!(
        said(&mut page, None, mine("new", "light.porch")).await,
        [
            "The Home Assistant automation “Porch at dusk” also controls the device of \
          `light.porch`. Their commands can conflict if both control the same part of the device."
        ]
    );
    assert!(
        said(&mut page, None, mine("new", "light.other"))
            .await
            .is_empty()
    );
    assert_eq!(
        said(&mut page, None, mine("new", "light.plug")).await,
        [
            "The Home Assistant automation “Porch at dusk” also controls the device of \
          `light.plug`. Their commands can conflict if both control the same part of the device."
        ]
    );
    assert_eq!(
        said(&mut page, None, mine("new", "light.evening")).await,
        [
            "The Home Assistant automation “Porch at dusk” also controls a device in \
          `light.evening`. Irori and Home Assistant can send it conflicting commands."
        ]
    );
    // A regular user is not told what the rest of the home has.
    let ana = Caller {
        user: Some("ana".parse().expect("a user")),
        owner: false,
    };
    assert!(
        said(&mut page, Some(ana.clone()), mine("anas", "light.lamp"))
            .await
            .is_empty()
    );
    // Nor in the list, on a flow of their own that the owner is warned about.
    page.ask_as(
        Some(ana.clone()),
        "flows.save",
        json!({ "flow": mine("anas", "light.lamp") }),
    )
    .await
    .expect("saved");
    let theirs = page
        .ask_as(Some(ana), "flows.list", json!({}))
        .await
        .expect("a list");
    let theirs = theirs["flows"]
        .as_array()
        .expect("flows")
        .iter()
        .find(|flow| flow["id"] == "anas")
        .expect("the flow");
    assert!(theirs.get("also_controlled_by").is_none(), "{theirs}");
    assert_eq!(
        warned(&mut page).await.get("anas"),
        Some(&json!(["Lights at night"]))
    );
    page.ask("flows.delete", json!({ "id": "anas" }))
        .await
        .expect("deleted");

    // Only warned about: the flow can be turned on, and nothing in Home Assistant is switched.
    page.ask("flows.enable", json!({ "id": "lamp", "enabled": true }))
        .await
        .expect("turned on");
    let detail = page
        .ask("flows.get", json!({ "id": "lamp" }))
        .await
        .expect("the flow");
    assert_eq!(detail["state"], "armed", "{detail}");
    assert_eq!(detail["problems"].as_array().map(Vec::len), Some(1));
    assert!(ha.lock().expect("ha").on[TWIN]);
    assert!(ha.lock().expect("ha").asked.is_empty());

    // Asked for once, not at every question.
    assert_eq!(ha.lock().expect("ha").acting_asked, 1);

    // Irori runs that automation's flow now, and switched it off there: no warning, nor on the
    // flow brought over from it.
    page.ask(
        "flows.enable",
        json!({ "id": "hall_light", "enabled": true, "hand_over": true }),
    )
    .await
    .expect("turned on");
    assert_eq!(
        warned(&mut page).await.into_keys().collect::<Vec<_>>(),
        ["porch"]
    );
    // Given back: Home Assistant runs it again. It says nothing of the other one this time, and
    // what was known of that one stays.
    ha.lock().expect("ha").unread = vec!["automation.porch".to_owned()];
    page.ask(
        "flows.enable",
        json!({ "id": "hall_light", "enabled": false }),
    )
    .await
    .expect("turned off");
    until_warned(
        &mut page,
        &[
            ("lamp", &["Lights at night"]),
            ("porch", &["Porch at dusk"]),
        ],
    )
    .await;
}

/// A home without the Home Assistant extension is not asked the question, and one whose
/// extension is older than it is answered as before.
#[tokio::test]
async fn without_an_answer_nothing_is_warned_about() {
    tokio::task::LocalSet::new()
        .run_until(async {
            for absent in [true, false] {
                let dir = tempfile::tempdir().expect("a dir");
                std::fs::create_dir_all(dir.path().join("flows")).expect("mkdir");
                std::fs::write(
                    dir.path().join("flows/lamp.json"),
                    mine("lamp", "light.lamp").to_string(),
                )
                .expect("wrote");
                let ha = acted_on();
                {
                    let mut ha = ha.lock().expect("ha");
                    ha.absent = absent;
                    ha.acting = None;
                }
                let mut page = started(dir.path(), &ha).await;
                for _ in 0..5 {
                    assert!(warned(&mut page).await.is_empty());
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert_eq!(
                    ha.lock().expect("ha").acting_asked,
                    usize::from(!absent),
                    "asked once at most, and never without the extension"
                );
            }
        })
        .await;
}
