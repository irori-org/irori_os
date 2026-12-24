//! The engine's methods, typed (`docs/specs/flows.md` §8).

use irori_flow_types::Flow;
use irori_flow_types::api::{
    ActiveRun, Backtest, FlowDetail, FlowSummary, Live, Problem, RunSummary, Saved, TestRequest,
    Timeline, VersionEntry,
};
use irori_flow_types::trace::{NearMiss, RunRecord};
use irori_types::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::bridge;

async fn call<T: DeserializeOwned>(method: &str, params: Value) -> Result<T, String> {
    bridge().rpc(method, params).await
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FileProblem {
    pub file: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Listing {
    pub flows: Vec<FlowSummary>,
    #[serde(default)]
    pub file_problems: Vec<FileProblem>,
    /// Whether this home has Home Assistant (its extension, or its devices), so its automations
    /// are offered and flows say whose they are.
    #[serde(default)]
    pub home_assistant: bool,
}

/// One of Home Assistant's own automations or scripts, as the engine lists them for bringing over.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct HaAutomation {
    pub entity_id: String,
    pub name: String,
    /// Whether it's switched on in Home Assistant; for a script, whether it is running.
    pub on: bool,
    /// Whether Home Assistant keeps a setup of it that can be read (one written in YAML without
    /// an `id` has none).
    #[serde(default)]
    pub readable: bool,
    /// The flow brought over from it, if it was.
    #[serde(default)]
    pub flow: Option<String>,
}

/// One of Home Assistant's automations Irori switched off, because its flow is on in Irori.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SwitchedOff {
    pub entity_id: String,
    pub name: String,
    /// The flow that's on in its place; absent when it's waiting to be switched back on.
    #[serde(default)]
    pub flow: Option<String>,
    /// Waiting to be switched back on: its flow is off or gone, Home Assistant hasn't yet.
    #[serde(default)]
    pub waiting: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct HaAutomations {
    pub automations: Vec<HaAutomation>,
    #[serde(default)]
    pub scripts: Vec<HaAutomation>,
    #[serde(default)]
    pub switched_off: Vec<SwitchedOff>,
}

/// Home Assistant's own automations and scripts, and those Irori switched off. Reading them changes
/// nothing in Home Assistant.
pub async fn ha_automations() -> Result<HaAutomations, String> {
    call("home_assistant.automations", json!({})).await
}

/// Switches one Irori switched off back on in Home Assistant, turning its flow off first.
pub async fn ha_restore(entity_id: &str) -> Result<Value, String> {
    call("home_assistant.restore", json!({ "entity_id": entity_id })).await
}

/// Takes one off the list without touching Home Assistant: for one switched on there by hand.
pub async fn ha_forget(entity_id: &str) -> Result<Value, String> {
    call("home_assistant.forget", json!({ "entity_id": entity_id })).await
}

/// Turns on a flow brought over from Home Assistant, once the owner read the warning: its
/// automation there is switched off first. The flow stays off if Home Assistant doesn't.
pub async fn enable_handing_over(id: &str) -> Result<Value, String> {
    call(
        "flows.enable",
        json!({ "id": id, "enabled": true, "hand_over": true }),
    )
    .await
}

/// What Home Assistant still has to do after a flow was turned off or deleted, if anything.
pub fn still_waiting(answer: &Value) -> Option<String> {
    answer["home_assistant_waiting"].as_str().map(str::to_owned)
}

/// Whether turning a flow off left its Home Assistant automation as it was, because Irori
/// hadn't switched it off: the owner had, or took it off the list.
pub fn left_alone(answer: &Value) -> bool {
    answer["home_assistant_switched_on"] == Value::Bool(false) && still_waiting(answer).is_none()
}

/// What bringing one over did: the flow it made (or had made before), or why it can't come
/// over, and then nothing was made.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct BroughtOver {
    #[serde(default)]
    pub flow: Option<String>,
    #[serde(default)]
    pub already: bool,
    /// The flows made of the scripts it runs.
    #[serde(default)]
    pub scripts: Vec<String>,
    /// What works differently in the flow.
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub untranslatable: Vec<String>,
    /// Everything else could come over, but devices it uses aren't in the home yet.
    #[serde(default)]
    pub needs_devices: Option<NeedsDevices>,
}

/// The devices something brought over needs, by the entities of theirs it uses.
#[derive(Debug, Clone, PartialEq, Deserialize, serde::Serialize)]
pub struct NeedsDevices {
    pub protocol: String,
    pub entities: Vec<String>,
}

/// Brings one over as it is: one that needs devices added says so, and nothing is made.
pub async fn bring_over(entity_id: &str) -> Result<BroughtOver, String> {
    call(
        "home_assistant.bring_over",
        json!({ "entity_id": entity_id }),
    )
    .await
}

/// How one of Home Assistant's automations or scripts would come over, as a check found it: nothing is
/// written by asking (`docs/specs/flows.md` §8, `home_assistant.check`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Checked {
    pub entity_id: String,
    /// `added`, `ready`, `needs_devices`, `refused` or `unreadable`.
    pub status: String,
    /// The flow brought over from it before, when `added`.
    #[serde(default)]
    pub flow: Option<String>,
    #[serde(default)]
    pub reasons: Vec<CheckReason>,
    /// What would work differently in the flow.
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub entities: Vec<EntityMatch>,
}

/// One reason an automation does not come over.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CheckReason {
    pub why: String,
    /// It only needs a device added.
    #[serde(default)]
    pub device: bool,
}

/// One of Home Assistant's entities an automation names, and what it is in Irori.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EntityMatch {
    pub home_assistant: String,
    /// `matched`, `needs_device` or `not_imported`.
    #[serde(rename = "match")]
    pub found: String,
    /// The Irori entity, or the flow of a script, when `matched`.
    #[serde(default)]
    pub entity: Option<String>,
}

/// Checks how one would come over. Nothing is written, in Irori or in Home Assistant.
pub async fn check(entity_id: &str) -> Result<Checked, String> {
    call("home_assistant.check", json!({ "entity_id": entity_id })).await
}

/// Asks Irori to add the devices `needs` names. Irori names them in its own window and adds
/// them only if the owner says yes; answers how many were added.
pub async fn add_devices(needs: &NeedsDevices) -> Result<usize, String> {
    let args = serde_json::to_value(needs).map_err(|e| e.to_string())?;
    let answer = bridge().call("add_devices", args).await?;
    Ok(answer["added"].as_u64().unwrap_or(0) as usize)
}

/// Brings one over, first adding the devices it uses that aren't in the home yet, once the
/// owner says yes to them.
pub async fn bring_over_adding_devices(entity_id: &str) -> Result<BroughtOver, String> {
    let first = bring_over(entity_id).await?;
    let Some(needs) = first.needs_devices.clone() else {
        return Ok(first);
    };
    add_devices(&needs).await.map_err(not_added)?;
    once_added(entity_id).await
}

/// What the owner is told when the devices weren't added (they said no, or adding failed).
pub fn not_added(why: String) -> String {
    let why = if why == DECLINED {
        "you did not add the devices it uses".to_owned()
    } else {
        format!("its devices could not be added: {why}")
    };
    format!("Not added: {why}. Home Assistant continues to run it.")
}

/// What Irori answers when the owner said no to adding the devices.
const DECLINED: &str = "the devices were not added";

/// Brings one over again after its devices were added. They reach Automations a moment after
/// the home, so it's asked again for a few seconds.
pub async fn once_added(entity_id: &str) -> Result<BroughtOver, String> {
    for _ in 0..20 {
        let answer = bring_over(entity_id).await?;
        if answer.needs_devices.is_none() {
            return Ok(answer);
        }
        gloo_timers::future::sleep(std::time::Duration::from_millis(500)).await;
    }
    Err(
        "The devices were added, but Automations has not received them yet. Select Add again shortly."
            .to_owned(),
    )
}

pub async fn list() -> Result<Listing, String> {
    call("flows.list", json!({})).await
}

pub async fn get(id: &str) -> Result<FlowDetail, String> {
    call("flows.get", json!({ "id": id })).await
}

pub async fn validate(flow: &Flow) -> Result<Vec<Problem>, String> {
    call("flows.validate", json!({ "flow": flow })).await
}

pub async fn save(flow: &Flow) -> Result<Saved, String> {
    call("flows.save", json!({ "flow": flow })).await
}

pub async fn enable(id: &str, enabled: bool) -> Result<Value, String> {
    call("flows.enable", json!({ "id": id, "enabled": enabled })).await
}

pub async fn delete(id: &str) -> Result<Value, String> {
    call("flows.delete", json!({ "id": id })).await
}

pub async fn versions(id: &str) -> Result<Vec<VersionEntry>, String> {
    call("versions.list", json!({ "id": id })).await
}

pub async fn version(id: &str, version: &str) -> Result<VersionEntry, String> {
    call("versions.get", json!({ "id": id, "version": version })).await
}

pub async fn restore(id: &str, version: &str) -> Result<Saved, String> {
    call("versions.restore", json!({ "id": id, "version": version })).await
}

pub async fn runs(id: &str) -> Result<Vec<RunSummary>, String> {
    call("runs.list", json!({ "id": id })).await
}

pub async fn run(id: &str, run_id: &str) -> Result<RunRecord, String> {
    call("runs.get", json!({ "id": id, "run_id": run_id })).await
}

pub async fn active(id: &str) -> Result<Vec<ActiveRun>, String> {
    call("runs.active", json!({ "id": id })).await
}

pub async fn cancel(run_id: &str) -> Result<bool, String> {
    call("runs.cancel", json!({ "run_id": run_id })).await
}

pub async fn near_misses(id: &str) -> Result<Vec<NearMiss>, String> {
    call("nearmiss.list", json!({ "id": id })).await
}

pub async fn timeline(id: &str, from: Timestamp, to: Timestamp) -> Result<Timeline, String> {
    call("timeline", json!({ "id": id, "from": from, "to": to })).await
}

pub async fn test(request: &TestRequest) -> Result<RunRecord, String> {
    call(
        "test",
        serde_json::to_value(request).map_err(|e| e.to_string())?,
    )
    .await
}

/// How a test of this flow was last set up, as the page left it (`null` if never).
pub async fn test_settings(id: &str) -> Result<Value, String> {
    call("tests.get", json!({ "id": id })).await
}

pub async fn save_test_settings(id: &str, settings: &Value) -> Result<Value, String> {
    call("tests.save", json!({ "id": id, "settings": settings })).await
}

pub async fn backtest(id: &str, draft: Option<&Flow>) -> Result<Backtest, String> {
    call("backtest", json!({ "id": id, "flow": draft })).await
}

/// What happened in the flow since `after`, for the canvas to play (`None`: just start watching).
pub async fn live(id: &str, after: Option<Timestamp>) -> Result<Live, String> {
    call("live", json!({ "id": id, "after": after })).await
}
