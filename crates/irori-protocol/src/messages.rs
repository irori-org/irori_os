//! The messages between the core and an extension's process, each a line of JSON, and how a line
//! is read and written (`docs/specs/extensions.md`).
//!
//! Nothing here needs a process, so an engine can also be built for a browser, where the page is
//! its core (`demo/automations`).

use irori_types::{
    Availability, ContextId, DeviceDescription, EntityDescription, EntityId, EntityState,
    ServiceCall, StateReport, Timestamp, UniqueId, Unmodeled, Waiting,
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::{AvailabilityTarget, Health, Picture, ServiceError, ServiceErrorCode};

/// A message from the extension process to the host. Its JSON Schema is
/// `schemas/extension-to-core.schema.json` (`docs/specs/protocols.md` §10).
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromExt {
    DescribeDevice {
        id: u64,
        device: DeviceDescription,
    },
    DescribeEntity {
        id: u64,
        entity: EntityDescription,
    },
    RemoveDevice {
        id: u64,
        unique_id: UniqueId,
    },
    RemoveEntity {
        id: u64,
        unique_id: UniqueId,
    },
    SetAvailability {
        id: u64,
        target: AvailabilityTarget,
        availability: Availability,
    },
    SetHealth {
        health: Health,
    },
    SetWaiting {
        waiting: Vec<Waiting>,
    },
    SetUnmodeled {
        unmodeled: Vec<Unmodeled>,
    },
    /// The floors and rooms it proposes (`docs/specs/protocols.md` §6.9), replacing the last
    /// proposal. Both lists empty withdraws it.
    SuggestLayout {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        floors: Vec<irori_types::SuggestedFloor>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        areas: Vec<irori_types::SuggestedArea>,
    },
    SetNetworks {
        networks: Vec<irori_types::Network>,
    },
    SetAvailableActions {
        actions: Vec<String>,
    },
    /// One of its timed actions is open for `closes_in_ms` more, or closed when that's absent.
    SetActionOpen {
        action_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        closes_in_ms: Option<u64>,
    },
    Load {
        id: u64,
        key: String,
    },
    Store {
        id: u64,
        key: String,
        #[serde(default)]
        value: Option<serde_json::Value>,
    },
    StateReport {
        report: StateReport,
    },
    ServiceResult {
        id: u64,
        #[serde(default)]
        error: Option<WireServiceError>,
    },
    ActionResult {
        id: u64,
        #[serde(default)]
        error: Option<String>,
        /// What the page shows, when there is something to say beyond "done".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<crate::ActionAnswer>,
    },
    /// The answer to `camera_picture`: the picture, or why there's none.
    PictureResult {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        picture: Option<WirePicture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The answer to `past_history` (`docs/specs/protocols.md` §5.7): the changes, or the hours
    /// when hours were asked for, oldest first; or why there's none. Empty lists when the
    /// system kept nothing for that stretch.
    PastHistoryResult {
        id: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        changes: Vec<crate::PastChange>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hours: Vec<crate::PastHour>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// A live stream's init segment (`docs/specs/protocols.md` §5.3), base64.
    LiveInit {
        stream: u64,
        mime: String,
        data: String,
    },
    /// Some of a live stream's video, base64. `key` when it starts at a keyframe.
    LiveFragment {
        stream: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        key: bool,
        data: String,
    },
    /// A live stream is over, with why when it failed.
    LiveEnd {
        stream: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The camera is listening on a talk (`docs/specs/protocols.md` §5.4).
    TalkReady {
        stream: u64,
    },
    /// A talk is over, with why when it failed.
    TalkEnd {
        stream: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    // --- Engine operations (`docs/specs/automations.md` §B2). Each needs an API scope and is
    // answered with `ToExt::Answer`.
    /// Every entity, and whether time and sun triggers can be armed. `registry:read`.
    GetRegistry {
        id: u64,
    },
    /// Every entity's current state. `states:read`.
    GetStates {
        id: u64,
    },
    /// The recent changes of these entities since `since`, oldest first. `history:read`.
    GetHistory {
        id: u64,
        entities: Vec<EntityId>,
        since: Timestamp,
    },
    /// What a person can see and may do now, for checking a flow of theirs. Only an extension
    /// whose manifest says `users = true` is answered (`docs/specs/access.md` §4.1).
    GetReach {
        id: u64,
        user: irori_types::UserId,
    },
    /// Something the engine did to the home, for the activity log. No answer. The core takes
    /// only `flow_turned_off` and `flow_handed_over`, and only from an extension that limits
    /// what people can do.
    Note {
        action: String,
        target: String,
        detail: String,
    },
    /// Start receiving `state_changed` and/or `registry_changed`. `events:read`.
    Subscribe {
        id: u64,
        #[serde(default)]
        states: bool,
        #[serde(default)]
        registry: bool,
    },
    /// Ask an entity to do something, as a run of this engine. `services:call`.
    CallService {
        id: u64,
        entity_id: EntityId,
        /// The action: `turn_on`, `set_value`, … or `toggle`, which the core resolves.
        command: WireCommand,
        /// The action's data, as its service takes it (`docs/specs/protocols.md` §7.1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Map<String, serde_json::Value>>,
        run_id: ContextId,
        /// What the run is called, for people: the flow's name. A device's activity says it
        /// beside the change the call made.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_id: Option<ContextId>,
    },
    /// Ask another extension something it answers this one (its manifest names this one in
    /// `answers`): a protocol bridging another system, say. Answered with `ToExt::Answer`
    /// (`docs/specs/protocols.md` §5.5). Needs no scope: the one asked decides.
    AskExtension {
        id: u64,
        extension: irori_types::ExtensionId,
        method: String,
        #[serde(default)]
        params: serde_json::Value,
    },
    /// The answer to a `ping`, and, sent once after a `hello` that offers pings, word that this
    /// extension answers them. The core pings only an extension that has said so.
    Pong {},
    /// The answer to an `app_request`: from the extension's page, or from another extension.
    AppAnswer {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// What a `call_service` asks for: an action of the entity's kind, the part of a service name
/// after the dot (`turn_on`), or `toggle`. The core checks it against the entity, so the wire
/// doesn't need to know every kind's actions, and an engine built before a kind existed still
/// talks to a core that has it.
pub type WireCommand = String;

/// A message from the host to the extension process. Its JSON Schema is
/// `schemas/core-to-extension.schema.json` (`docs/specs/protocols.md` §10).
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToExt {
    Hello {
        settings: serde_json::Value,
        /// The core will ping this extension if it answers `pong`. Absent from a core that
        /// doesn't ping, and ignored by an extension that doesn't answer, so neither side has
        /// to be the newer one.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pings: bool,
    },
    /// Are you still there? Answered with `pong`. Sent only to an extension that said, after
    /// `hello`, that it answers.
    Ping {},
    Reply {
        id: u64,
        #[serde(default)]
        error: Option<String>,
    },
    Loaded {
        id: u64,
        #[serde(default)]
        value: Option<serde_json::Value>,
        #[serde(default)]
        error: Option<String>,
    },
    ServiceCall {
        id: u64,
        call: ServiceCall,
    },
    ActionCall {
        id: u64,
        action_id: String,
        /// End the action's open window early instead of starting it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stop: bool,
        /// Which of the action's ways the person picked, and what they typed into its fields.
        /// Absent for a plain button, so older extensions read the message unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        way: Option<String>,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        fields: std::collections::BTreeMap<String, String>,
        /// The page shows the QR code this action answered with, and waits for how it ends.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wait: bool,
    },
    /// Take a device off the protocol's network. Only sent to a protocol whose manifest says
    /// `unpairs`. Answered with `action_result`.
    UnpairDevice {
        id: u64,
        unique_id: UniqueId,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
    },
    /// Irori is about to remove this extension: undo what only it can undo outside Irori. Only
    /// sent to an extension whose manifest says `tidies_up`. Answered with `action_result`; an
    /// error keeps it installed (`docs/specs/protocols.md` §5.6).
    Removing {
        id: u64,
    },
    /// A vendor's cloud sent a message to the extension's webhook address. Only sent to a
    /// protocol whose manifest says `webhook`, which checks `token` before it believes `body`
    /// (`docs/specs/protocols.md` §5.8). Answered with `action_result`; an error answers the
    /// sender as if there was nothing at the address.
    Webhook {
        id: u64,
        token: String,
        body: String,
    },
    /// A page wants a picture from one of its cameras. Answered with `picture_result`.
    CameraPicture {
        id: u64,
        unique_id: UniqueId,
    },
    /// A page or an engine wants an entity's history from before Irori recorded it, from
    /// `since` up to (not including) `until`: its changes, or with `hourly` its hourly
    /// summaries. Only sent to a protocol whose manifest says `history`
    /// (`docs/specs/protocols.md` §5.7). Answered with `past_history_result`.
    PastHistory {
        id: u64,
        unique_id: UniqueId,
        since: Timestamp,
        until: Timestamp,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hourly: bool,
    },
    /// A page wants to watch one of its cameras live. Answered with `live_init`, then
    /// `live_fragment`s, until `live_end` or `live_stop`.
    LiveStart {
        stream: u64,
        unique_id: UniqueId,
        quality: irori_types::LiveQuality,
        #[serde(default)]
        accepts: Vec<String>,
    },
    /// Nobody watches that stream any more: stop it. Nothing more is read for it.
    LiveStop {
        stream: u64,
    },
    /// A page wants to talk through one of its cameras (`docs/specs/protocols.md` §5.4).
    /// Answered with `talk_ready`, then `talk_end` when it's over.
    TalkStart {
        stream: u64,
        unique_id: UniqueId,
    },
    /// Some of a talk's sound: 16-bit little-endian PCM at 8 kHz, one channel, base64.
    TalkAudio {
        stream: u64,
        data: String,
    },
    /// The page has stopped talking: close the camera's speaker. Nothing more is read for it.
    TalkStop {
        stream: u64,
    },
    Stop,
    /// The answer to an engine operation. `error` starts with a code for `call_service`
    /// (`unavailable: …`).
    Answer {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// A state changed somewhere in the home (after `subscribe { states: true }`).
    StateChanged {
        entity_id: EntityId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old_state: Option<Box<EntityState>>,
        new_state: Box<EntityState>,
    },
    /// An entity or device was added, changed or removed (after `subscribe { registry: true }`).
    /// Ask again with `get_registry`. Also sent when the engine fell behind the home's events:
    /// then `missed` says how many it wasn't sent, and it should read the states again too.
    RegistryChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        missed: Option<u64>,
    },
    /// The extension's page asked it something.
    AppRequest {
        id: u64,
        method: String,
        #[serde(default)]
        params: serde_json::Value,
        /// Who asked, put there by the core. Left out for the home's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caller: Option<crate::engine::Caller>,
        /// Set when it isn't a page asking but another extension, by its id, put there by the
        /// core: only sent to a protocol whose manifest names that extension in `answers`
        /// (`docs/specs/protocols.md` §5.5).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
}

/// The JSON Schemas of the two directions of the wire, for `cargo xtask schemas`: what someone
/// writing an extension in another language checks their messages against.
pub fn schemas() -> Vec<irori_types::SchemaDoc> {
    vec![
        irori_types::SchemaDoc::for_type::<FromExt>("extension-to-core"),
        irori_types::SchemaDoc::for_type::<ToExt>("core-to-extension"),
    ]
}

/// A picture on the wire: its type, and its bytes as base64.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WirePicture {
    pub content_type: String,
    pub data: String,
}

impl From<&Picture> for WirePicture {
    fn from(picture: &Picture) -> Self {
        use base64::Engine;
        Self {
            content_type: picture.content_type.clone(),
            data: base64::engine::general_purpose::STANDARD.encode(&picture.bytes),
        }
    }
}

impl TryFrom<WirePicture> for Picture {
    type Error = String;

    fn try_from(wire: WirePicture) -> Result<Self, String> {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(wire.data.as_bytes())
            .map_err(|e| format!("the picture is not base64: {e}"))?;
        Ok(Self {
            content_type: wire.content_type,
            bytes,
        })
    }
}

/// A failed service call on the wire (`docs/specs/protocols.md` §7.3).
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct WireServiceError {
    pub code: String,
    pub message: String,
}

impl From<ServiceError> for WireServiceError {
    fn from(error: ServiceError) -> Self {
        Self {
            code: match error.code {
                ServiceErrorCode::Unavailable => "unavailable".into(),
                ServiceErrorCode::Failed => "failed".into(),
            },
            message: error.message,
        }
    }
}

impl From<WireServiceError> for ServiceError {
    fn from(error: WireServiceError) -> Self {
        match error.code.as_str() {
            "unavailable" => ServiceError::unavailable(error.message),
            _ => ServiceError::failed(error.message),
        }
    }
}

/// The longest line either side reads off the pipe, in bytes, not counting the newline that ends
/// it. The biggest message there is a fragment of live video, base64 inside JSON; the room left
/// over is for anything a fragment's own fields or a future message need. A longer line ends the
/// link rather than being held in memory whole.
pub const MAX_LINE: usize = 8 * 1024 * 1024;
const _: () = assert!(crate::live::MAX_FRAGMENT.div_ceil(3) * 4 + 64 * 1024 <= MAX_LINE);
const _: () = assert!(crate::MAX_PICTURE.div_ceil(3) * 4 + 64 * 1024 <= MAX_LINE);

pub(crate) async fn read_json<T: for<'de> Deserialize<'de>>(
    reader: &mut BufReader<impl tokio::io::AsyncRead + Unpin>,
) -> Result<T, String> {
    use tokio::io::AsyncReadExt as _;
    // Bytes, so a line cut at the bound inside a character is too long rather than bad UTF-8;
    // the JSON reader checks the UTF-8 of a line that fits.
    let mut line = Vec::new();
    // One byte past the bound: the newline after a line of exactly the bound, or the first byte
    // that makes a line too long.
    let n = (&mut *reader)
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("the host closed the connection".into());
    }
    if n > MAX_LINE && line.last() != Some(&b'\n') {
        return Err(format!("a message longer than {MAX_LINE} bytes"));
    }
    serde_json::from_slice(line.trim_ascii()).map_err(|e| format!("invalid message: {e}"))
}

pub(crate) async fn write_json<T: Serialize>(
    stdout: &tokio::sync::Mutex<impl AsyncWriteExt + Unpin>,
    value: &T,
) -> Result<(), String> {
    let mut line = serde_json::to_string(value).map_err(|e| e.to_string())?;
    line.push('\n');
    let mut out = stdout.lock().await;
    out.write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    out.flush().await.map_err(|e| e.to_string())
}
