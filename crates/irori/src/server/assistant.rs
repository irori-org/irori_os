//! `/api/assistant`: whether a model is ready, and one turn of a remembered conversation.
//!
//! The key never leaves this process. A turn is a stream of server-sent events. The scope is a
//! path segment (`general`, `device:<id>`, `automation:<id>`, `floorplan:<floor>`), not a query: this server's axum
//! does not enable query parsing.

use std::convert::Infallible;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt as _;
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::assistant::{self, ChatEvent, Turn};

use super::auth::Actor;
use super::{AppState, refused};

/// Whether a model is ready. The owner is told how it is set up; anybody else is told whether
/// they can ask, and whether what they ask leaves the house.
pub async fn get(
    State(state): State<AppState>,
    axum::Extension(who): axum::Extension<Actor>,
) -> Json<assistant::Status> {
    if who.owner {
        return Json(assistant::read_status(turn(&state), data_dir(&state)).await);
    }
    Json(state.0.readiness.of(turn(&state), data_dir(&state)).await)
}

/// Where `scope` is kept for whoever is asking, or why they have no such conversation. Settings,
/// the helper builder and dashboards belong to an owner. Anybody else's chats are their own.
fn conversation(who: &Actor, scope: &str) -> Result<String, String> {
    assistant::check_scope(scope)?;
    if !who.owner && assistant::owners_only(scope) {
        return Err("the conversation does not exist".to_owned());
    }
    Ok(assistant::remembered_in(
        scope,
        !who.owner,
        who.user.as_ref().map(|user| &user.id),
    ))
}

pub async fn put(State(state): State<AppState>, Json(body): Json<serde_json::Value>) -> Response {
    state.0.readiness.forget();
    match assistant::save(&state.0.config, &state.0.core, data_dir(&state), &body).await {
        Ok(_) => Json(assistant::read_status(turn(&state), data_dir(&state)).await).into_response(),
        Err(error) => refused(StatusCode::BAD_REQUEST, error),
    }
}

/// Whether the cloud model that is set up answers. Asked by the Settings card after a save, so
/// a wrong key or a misspelt model is found out there and not by the first question.
pub async fn check(State(state): State<AppState>) -> Response {
    match assistant::check(&state.0.config).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refused(StatusCode::BAD_REQUEST, error),
    }
}

/// The models the cloud provider in the card's fields offers, to suggest as the model is
/// typed. Asked by the core so the key never reaches the page; anything that goes wrong is an
/// empty list.
pub async fn models(
    State(state): State<AppState>,
    Json(body): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    let models = assistant::models(&state.0.config, &body).await;
    Json(serde_json::json!({ "models": models }))
}

#[derive(Debug, Deserialize)]
pub struct Ask {
    scope: String,
    message: String,
    /// The floorplan the person is editing, sent by the Floorplan page while they are. The
    /// model may draw on it and the page is sent the result; nothing here saves it.
    #[serde(default)]
    plan: Option<irori_types::Floorplan>,
    /// A picture or PDF of a floorplan to draw from. Read for this answer and not kept.
    #[serde(default)]
    attachment: Option<assistant::Attachment>,
    /// Which set-up connection answers. Without one, the default does.
    #[serde(default)]
    connection: Option<irori_assist::Mode>,
    /// How hard the model thinks, from the connection's own list. Without one, its default.
    #[serde(default)]
    effort: Option<String>,
}

/// The most a question may weigh: the words, the plan being edited, and a file of the size
/// [`assistant::Attachment`] allows, with room to spare.
pub const MOST_ASKED: usize = 14 * 1024 * 1024;

/// Takes a question and streams its answer. The answer is Irori's to finish from here: the
/// page leaving stops the stream, not the answer.
pub async fn turns(
    State(state): State<AppState>,
    axum::Extension(who): axum::Extension<Actor>,
    axum::Extension(reach): axum::Extension<irori_core::Reach>,
    Json(ask): Json<Ask>,
) -> impl IntoResponse {
    let pending = conversation(&who, &ask.scope)
        .and_then(|key| Ok((state.0.turns.begin(&key, &ask.message)?, key)));
    let (pending, key) = match pending {
        Ok(begun) => begun,
        Err(error) => {
            let (tx, rx) = mpsc::channel(1);
            let _ = tx.try_send(ChatEvent::Error(error));
            return events(rx, super::live::PING_EVERY);
        }
    };
    let following = pending.follow();
    tokio::spawn(async move {
        let scope = ask.scope;
        state
            .0
            .turns
            .run(&key, pending, |tx| {
                assistant::take_turn(
                    Turn {
                        owner: who.owner,
                        user: who.user.as_ref().map(|user| user.id.clone()),
                        reach,
                        ..turn(&state)
                    },
                    scope.clone(),
                    ask.message,
                    ask.plan,
                    ask.attachment,
                    assistant::Choice {
                        connection: ask.connection,
                        effort: ask.effort,
                    },
                    tx,
                )
            })
            .await;
    });
    events(following, super::live::PING_EVERY)
}

/// The answer `scope` is in the middle of, from its first word, for a page that wasn't there
/// when it was asked. Ends at once when nothing is being answered.
pub async fn follow(
    State(state): State<AppState>,
    axum::Extension(who): axum::Extension<Actor>,
    Path(scope): Path<String>,
) -> impl IntoResponse {
    let pending = conversation(&who, &scope)
        .ok()
        .and_then(|key| state.0.turns.pending(&key));
    match pending {
        Some(pending) => events(pending.follow(), super::live::PING_EVERY),
        None => {
            let (tx, rx) = mpsc::channel(1);
            let _ = tx.try_send(ChatEvent::Done);
            events(rx, super::live::PING_EVERY)
        }
    }
}

/// Stops the answer `scope` is in the middle of. Neither it nor its question is kept.
pub async fn stop(
    State(state): State<AppState>,
    axum::Extension(who): axum::Extension<Actor>,
    Path(scope): Path<String>,
) -> StatusCode {
    if let Ok(key) = conversation(&who, &scope) {
        state.0.turns.stop(&key);
    }
    StatusCode::NO_CONTENT
}

#[derive(Debug, Deserialize)]
pub struct Pull {
    tag: String,
}

pub async fn pull(State(state): State<AppState>, Json(body): Json<Pull>) -> impl IntoResponse {
    let (tx, rx) = mpsc::channel(32);
    let config = state.0.config.clone();
    let data = data_dir(&state).to_owned();
    tokio::spawn(async move {
        assistant::pull(&config, &data, &body.tag, tx).await;
    });
    events(rx, super::live::PING_EVERY)
}

pub async fn install(State(state): State<AppState>) -> impl IntoResponse {
    let (tx, rx) = mpsc::channel(32);
    let data = data_dir(&state).to_owned();
    tokio::spawn(async move {
        assistant::install(&data, tx).await;
    });
    events(rx, super::live::PING_EVERY)
}

/// Looks at Claude Code again, sign-in included, and says how it stands. Asked by the Settings
/// card when it is opened and by its Check again button.
pub async fn claude_check(State(state): State<AppState>) -> Response {
    state.0.readiness.forget();
    crate::claude::forget();
    crate::claude::inspect(true).await;
    Json(assistant::read_status(turn(&state), data_dir(&state)).await).into_response()
}

/// Installs Claude Code with Anthropic's installer, and streams what it prints. The Settings
/// card shows the steps and asks first; this is only reached by the person confirming.
pub async fn claude_install(State(state): State<AppState>) -> impl IntoResponse {
    let (tx, rx) = mpsc::channel(32);
    let work = data_dir(&state).join("claude-install");
    state.0.readiness.forget();
    tokio::spawn(async move {
        let sender = tx.clone();
        let mut report = move |line: String| {
            let _ = sender.try_send(ChatEvent::Delta(
                serde_json::json!({ "status": line }).to_string(),
            ));
        };
        let installed = crate::claude::install(&work, &mut report).await;
        // Asked for while the installer ran, "not ready" must not be kept.
        state.0.readiness.forget();
        match installed {
            Ok(()) => {
                let _ = tx.send(ChatEvent::Done).await;
            }
            Err(error) => {
                let _ = tx.send(ChatEvent::Error(error)).await;
            }
        }
    });
    events(rx, super::live::PING_EVERY)
}

/// Deletes one downloaded model. A body, not a path: a tag has colons and slashes in it.
pub async fn forget(State(state): State<AppState>, Json(body): Json<Pull>) -> Response {
    state.0.readiness.forget();
    match assistant::forget(&state.0.config, &body.tag).await {
        Ok(()) => {
            Json(assistant::read_status(turn(&state), data_dir(&state)).await).into_response()
        }
        Err(error) => refused(StatusCode::BAD_REQUEST, error),
    }
}

pub async fn load(State(state): State<AppState>, Json(body): Json<Pull>) -> Response {
    hold(&state, &body.tag, true).await
}

pub async fn unload(State(state): State<AppState>, Json(body): Json<Pull>) -> Response {
    hold(&state, &body.tag, false).await
}

async fn hold(state: &AppState, tag: &str, load: bool) -> Response {
    state.0.readiness.forget();
    // Loading a model is choosing it: it becomes the one in use, in place of a cloud model
    // or another local one. Unloading leaves the choice alone.
    let done = if load {
        assistant::choose(&state.0.config, data_dir(state), tag).await
    } else {
        // Letting go takes no context: that is only said when a model is loaded.
        assistant::hold(data_dir(state), tag, false, 0).await
    };
    match done {
        Ok(()) => Json(assistant::read_status(turn(state), data_dir(state)).await).into_response(),
        Err(error) => refused(StatusCode::BAD_REQUEST, error),
    }
}

/// What Irori's own Ollama has said lately, in the shape the log window reads.
pub async fn model_log(State(state): State<AppState>) -> Response {
    Json(serde_json::json!({ "lines": assistant::model_log(data_dir(&state)) })).into_response()
}

pub async fn uninstall(State(state): State<AppState>) -> Response {
    state.0.readiness.forget();
    match assistant::uninstall(&state.0.config, data_dir(&state)).await {
        Ok(()) => {
            Json(assistant::read_status(turn(&state), data_dir(&state)).await).into_response()
        }
        Err(error) => refused(StatusCode::BAD_REQUEST, error),
    }
}

pub async fn transcript(
    State(state): State<AppState>,
    axum::Extension(who): axum::Extension<Actor>,
    axum::Extension(reach): axum::Extension<irori_core::Reach>,
    Path(scope): Path<String>,
) -> Response {
    let key = match conversation(&who, &scope) {
        Ok(key) => key,
        Err(error) => return refused(StatusCode::BAD_REQUEST, error),
    };
    // What they were told in these chats may no longer be theirs to read.
    if !who.owner
        && let Some(user) = &who.user
        && let Err(error) = assistant::keep_to_reach(&state.0.db.path, &user.id, &reach).map(drop)
    {
        return refused(StatusCode::INTERNAL_SERVER_ERROR, error);
    }
    match assistant::transcript(&state.0.db.path, &key) {
        Ok((turns, context)) => {
            let turns: Vec<Stored> = turns
                .iter()
                .map(|turn| Stored {
                    role: turn.role.as_str(),
                    body: turn.body.clone(),
                })
                .collect();
            let pending = state.0.turns.pending(&key).map(|pending| pending.view());
            Json(serde_json::json!({ "turns": turns, "pending": pending, "context": context }))
                .into_response()
        }
        Err(error) => refused(StatusCode::BAD_REQUEST, error),
    }
}

pub async fn clear(
    State(state): State<AppState>,
    axum::Extension(who): axum::Extension<Actor>,
    Path(scope): Path<String>,
) -> Response {
    let key = match conversation(&who, &scope) {
        Ok(key) => key,
        Err(error) => return refused(StatusCode::BAD_REQUEST, error),
    };
    state.0.turns.stop(&key);
    match assistant::clear(&state.0.db.path, &key) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refused(StatusCode::BAD_REQUEST, error),
    }
}

#[derive(Debug, Serialize)]
struct Stored<'a> {
    role: &'a str,
    body: String,
}

fn events(
    rx: mpsc::Receiver<ChatEvent>,
    ping_every: std::time::Duration,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>> + Send> {
    Sse::new(ReceiverStream::new(rx).map(|event| {
        let data = match event {
            ChatEvent::Delta(text) => serde_json::json!({ "delta": text }),
            ChatEvent::Error(text) => serde_json::json!({ "error": text }),
            ChatEvent::Step(tool) => serde_json::json!({ "step": tool }),
            ChatEvent::Plan(plan) => serde_json::json!({ "plan": plan }),
            ChatEvent::Confirm(removals) => serde_json::json!({ "confirm": removals }),
            ChatEvent::Helper(helper) => serde_json::json!({ "helper": helper }),
            ChatEvent::Flow(flow) => serde_json::json!({ "flow": flow }),
            ChatEvent::Dashboard(draft) => serde_json::json!({ "dashboard": draft }),
            ChatEvent::Building(building) => serde_json::json!({ "building": building }),
            ChatEvent::Done => serde_json::json!({ "done": true }),
        };
        Ok(Event::default().data(data.to_string()))
    }))
    // A small machine can read a question for minutes and say nothing, and Cloudflare, which
    // somebody outside the home comes through, closes an answer that is quiet for that long.
    .keep_alive(KeepAlive::new().interval(ping_every))
}

fn turn(state: &AppState) -> Turn<'_> {
    Turn {
        core: &state.0.core,
        config: &state.0.config,
        history: &state.0.history,
        db: &state.0.db.path,
        log: &state.0.log,
        owner: false,
        user: None,
        reach: irori_core::Reach::nothing(),
    }
}

fn data_dir(state: &AppState) -> &std::path::Path {
    state.0.db.path.parent().unwrap_or(&state.0.db.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A model that says nothing for minutes doesn't leave the connection silent, or what is in
    /// between closes it, and the turn is given up on.
    #[tokio::test]
    async fn an_answer_that_is_slow_to_start_keeps_its_connection() {
        let (_tx, rx) = mpsc::channel(1);
        let mut body = events(rx, std::time::Duration::from_millis(20))
            .into_response()
            .into_body()
            .into_data_stream();
        let sent = tokio::time::timeout(std::time::Duration::from_secs(60), body.next()).await;
        let sent = sent.expect("in time").expect("open").expect("sent");
        // A comment: the page reads only the lines that start with `data:`.
        assert!(sent.starts_with(b":"), "{sent:?}");
    }
}
