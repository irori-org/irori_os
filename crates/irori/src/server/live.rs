//! The live socket and the socket an extension dials in on (`docs/specs/api.md` §4, §6).
//!
//! `/api/ws` only pushes. The client sends nothing; commands stay on HTTP. `/api/extension`
//! carries the same messages a child process would, one JSON object per frame.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use axum::Extension;
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use irori_core::Event;
use irori_protocol::{FromExt, ToExt};
use irori_types::{ExtensionId, LiveMessage, TokenId, UserId};
use tokio::sync::{mpsc, watch};

use super::auth::Actor;
use super::{AppState, refused};

/// How often a socket is asked if it is still there. Cloudflare, which a page outside the home
/// comes through, closes one that says nothing for 100 seconds, and a quiet home has nothing to
/// say for longer than that.
pub(super) const PING_EVERY: Duration = Duration::from_secs(30);
/// How long an extension may say nothing, pongs included, before the link is given up.
const QUIET_FOR: Duration = Duration::from_secs(40);

/// Open sockets, so ending a sign-in or a token can close the ones it opened.
#[derive(Debug, Default)]
pub(super) struct Sockets {
    seats: Mutex<Vec<Seat>>,
}

#[derive(Debug)]
struct Seat {
    kind: SeatKind,
    close: watch::Sender<bool>,
}

/// What opened a socket. An open home's socket is [`SeatKind::Open`] even when a cookie
/// came along: until the home asks who is there, that cookie isn't what let it in.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SeatKind {
    Open,
    Session { hash: String, user: UserId },
    Token { id: TokenId, user: UserId },
}

impl Sockets {
    fn open(&self, kind: SeatKind) -> watch::Receiver<bool> {
        let (close, closed) = watch::channel(false);
        let mut seats = self.seats.lock().unwrap_or_else(PoisonError::into_inner);
        seats.retain(|seat| !seat.close.is_closed());
        seats.push(Seat { kind, close });
        closed
    }

    /// A socket that closes when this sign-in ends.
    pub(super) fn open_for_session(&self, hash: String, user: UserId) -> watch::Receiver<bool> {
        self.open(SeatKind::Session { hash, user })
    }

    pub(super) fn close_token(&self, id: &TokenId) {
        self.close(|kind| matches!(kind, SeatKind::Token { id: token, .. } if token == id));
    }

    pub(super) fn close_user_tokens(&self, user: &UserId) {
        self.close(|kind| matches!(kind, SeatKind::Token { user: owner, .. } if owner == user));
    }

    pub(super) fn close_all_tokens(&self) {
        self.close(|kind| matches!(kind, SeatKind::Token { .. }));
    }

    pub(super) fn close_session(&self, hash: &str) {
        self.close(|kind| {
            matches!(
                kind,
                SeatKind::Session { hash: session, .. } if session.as_str() == hash
            )
        });
    }

    /// Ends `user`'s sign-ins, apart from `except` (the screen that changed the password).
    pub(super) fn close_user_sessions(&self, user: &UserId, except: Option<&str>) {
        self.close(|kind| {
            matches!(
                kind,
                SeatKind::Session { hash, user: owner }
                    if owner == user && except != Some(hash.as_str())
            )
        });
    }

    /// The home has started asking who is there. Open sockets, and every sign-in, close.
    pub(super) fn close_open_and_sessions(&self) {
        self.close(|kind| matches!(kind, SeatKind::Open | SeatKind::Session { .. }));
    }

    fn close(&self, mut matches_kind: impl FnMut(&SeatKind) -> bool) {
        let mut seats = self.seats.lock().unwrap_or_else(PoisonError::into_inner);
        seats.retain(|seat| !seat.close.is_closed());
        for seat in seats.iter().filter(|seat| matches_kind(&seat.kind)) {
            let _ = seat.close.send(true);
        }
    }
}

/// Pushes the home, then each change, for as long as the socket stays open.
pub async fn feed(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(who): Extension<Actor>,
) -> Response {
    if let Err(response) = same_server(&headers) {
        return *response;
    }
    let seat = seat_kind(&state, &who, &headers).await;
    // A sign-in is only as good as the person it was for: whoever they are can be given other
    // rooms, or stepped down, while the page is open.
    let signed_in = matches!(seat, SeatKind::Session { .. });
    let closed = state.0.sockets.open(seat);
    ws.on_upgrade(move |socket| push(socket, state, closed, who, signed_in))
}

async fn seat_kind(state: &AppState, who: &Actor, headers: &HeaderMap) -> SeatKind {
    if let Some(token) = &who.token {
        return SeatKind::Token {
            id: token.id.clone(),
            user: who.user_id(),
        };
    }
    // Locked, and the cookie is still a sign-in. An open home is `Open` on purpose.
    if state.0.config.people().await.locked()
        && let Some(hash) = state.0.auth.live_session(headers)
    {
        return SeatKind::Session {
            hash,
            user: who.user_id(),
        };
    }
    SeatKind::Open
}

/// How often a signed-in person's socket looks at whether they are still who it was opened
/// for. Rooms and roles can be changed by editing `users.toml` as well as from the page, and a
/// file has no event.
const PEOPLE_EVERY: Duration = Duration::from_secs(3);

/// When to ping next. The first is due a while after the socket opens, not at once.
pub(super) fn pings() -> tokio::time::Interval {
    let mut pings = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    pings.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    pings
}

async fn push(
    mut socket: WebSocket,
    state: AppState,
    mut closed: watch::Receiver<bool>,
    who: Actor,
    signed_in: bool,
) {
    // Before the snapshot. A change while that frame is on its way is then in this
    // queue. One that is in both is applied twice; the page keeps the newer one.
    let mut events = state.0.core.subscribe();
    // What this person has of the home. Asked again whenever the home changes shape, so a
    // device moved into their room is theirs as soon as the page is told, and one moved out
    // is not sent another word.
    let mut reach = who.reach(&state.0.core);
    if send_snapshot(&mut socket, &state, &reach).await.is_err() {
        return;
    }
    let mut people = tokio::time::interval(PEOPLE_EVERY);
    people.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ping = pings();
    loop {
        tokio::select! {
            biased;
            changed = closed.changed() => {
                if changed.is_err() || *closed.borrow() {
                    break;
                }
            }
            _ = ping.tick() => {
                if socket.send(Message::Ping(Default::default())).await.is_err() {
                    break;
                }
            }
            // The page says nothing here. Read all the same: its pongs are, and so is its leaving.
            incoming = socket.recv() => {
                if matches!(incoming, None | Some(Err(_)) | Some(Ok(Message::Close(_)))) {
                    break;
                }
            }
            _ = people.tick(), if signed_in => {
                if !still_the_same_person(&state, &who).await {
                    break;
                }
            }
            incoming = events.recv() => {
                let event = match incoming {
                    Ok(event) => event,
                    // This client fell behind. A fresh picture, then a subscription that
                    // starts after it, so the gap is the snapshot rather than a skipped event.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        events = events.resubscribe();
                        reach = who.reach(&state.0.core);
                        if send_snapshot(&mut socket, &state, &reach).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if changes_the_home(&event) && !reach.is_whole() {
                    reach = who.reach(&state.0.core);
                }
                let Some(message) = frame(event, &reach) else {
                    continue;
                };
                if send(&mut socket, &message).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// Whether the person this socket was opened for still has the same role and the same rooms,
/// and can still sign in at all. A person who has gone, or changed, or whose password was taken
/// out of the file by hand, is not who the socket was shown the home for.
async fn still_the_same_person(state: &AppState, who: &Actor) -> bool {
    let Some(me) = &who.user else {
        return true;
    };
    let people = state.0.config.people().await;
    let can_sign_in = !people.locked() || people.hashes.contains_key(&me.id);
    can_sign_in
        && people
            .user(&me.id)
            .is_some_and(|now| now.role == me.role && now.areas == me.areas)
}

/// Whether what a person has of the home could be different after this.
fn changes_the_home(event: &Event) -> bool {
    matches!(
        event,
        Event::DeviceAdded { .. }
            | Event::DeviceUpdated { .. }
            | Event::DeviceRemoved { .. }
            | Event::EntityAdded { .. }
            | Event::EntityUpdated { .. }
            | Event::EntityRemoved { .. }
            | Event::SettingsChanged
    )
}

/// What a socket is told of an event, if anything. Written with no arm for "the rest", so an
/// event added to the core will not compile until somebody has said who is told of it.
///
/// A person with only some rooms is told when a thing in them changes and that the home has
/// changed shape (the page reads it again, and reads only what is theirs). They are not told
/// what the extensions are doing, or what they have found, or what is waiting to install.
fn frame(event: Event, reach: &irori_core::Reach) -> Option<LiveMessage> {
    match event {
        Event::StateChanged {
            entity_id,
            new_state,
            ..
        } => reach.sees_entity(&entity_id).then_some(LiveMessage::State {
            entity_id,
            state: Box::new(reach.state(*new_state)),
        }),
        Event::ServiceCalled { entity_id, .. } => reach
            .sees_entity(&entity_id)
            .then_some(LiveMessage::Changed),
        Event::DeviceAdded { .. }
        | Event::DeviceUpdated { .. }
        | Event::DeviceRemoved { .. }
        | Event::EntityAdded { .. }
        | Event::EntityUpdated { .. }
        | Event::EntityRemoved { .. }
        | Event::SettingsChanged => Some(LiveMessage::Changed),
        Event::ExtensionStatusChanged { .. }
        | Event::PlaceChanged { .. }
        | Event::FoundChanged
        | Event::InstallsChanged => reach.is_whole().then_some(LiveMessage::Changed),
    }
}

async fn send_snapshot(
    socket: &mut WebSocket,
    state: &AppState,
    reach: &irori_core::Reach,
) -> Result<(), ()> {
    let home = serde_json::to_value(super::snapshot(state, reach)).map_err(|error| {
        tracing::error!(%error, "could not write the home as JSON");
    })?;
    send(socket, &LiveMessage::Snapshot { home }).await
}

async fn send(socket: &mut WebSocket, message: &LiveMessage) -> Result<(), ()> {
    let text = serde_json::to_string(message).map_err(|error| {
        tracing::error!(%error, "could not write a live message");
    })?;
    socket
        .send(Message::Text(text.into()))
        .await
        .map_err(|_| ())
}

/// A browser sends `Origin`. Its host has to be this server's, so another website cannot
/// open the socket. A program sends no `Origin`, and that is still welcome. `null` is a
/// browser hiding its page, which is not this one.
pub(super) fn same_server(headers: &HeaderMap) -> Result<(), Box<Response>> {
    let Some(value) = headers.get(header::ORIGIN) else {
        return Ok(());
    };
    let Ok(origin) = value.to_str() else {
        return Err(page_only());
    };
    match (origin_host(origin), request_host(headers)) {
        (Some(origin), Some(host)) if origin.eq_ignore_ascii_case(host) => Ok(()),
        _ => Err(page_only()),
    }
}

fn page_only() -> Box<Response> {
    Box::new(refused(
        StatusCode::FORBIDDEN,
        "this socket is only for Irori's own page".to_owned(),
    ))
}

/// The host of an `Origin` value: what follows `://`, up to a path. `null` is none.
fn origin_host(origin: &str) -> Option<&str> {
    if !origin.is_ascii() || origin.eq_ignore_ascii_case("null") {
        return None;
    }
    let host = origin.split_once("://")?.1;
    let host = host.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() { None } else { Some(host) }
}

fn request_host(headers: &HeaderMap) -> Option<&str> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    if host.is_empty() { None } else { Some(host) }
}

/// One extension's connection. The guard has already required its token.
pub async fn extension(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(who): Extension<Actor>,
) -> Response {
    if let Err(response) = same_server(&headers) {
        return *response;
    }
    let Some(id) = who.token.as_ref().and_then(|token| token.extension.clone()) else {
        return refused(
            StatusCode::UNAUTHORIZED,
            "an extension connects with the token made for it".to_owned(),
        );
    };
    let closed = state
        .0
        .sockets
        .open(seat_kind(&state, &who, &headers).await);
    ws.on_upgrade(move |socket| connect(socket, state, id, closed))
}

async fn connect(
    mut socket: WebSocket,
    state: AppState,
    id: ExtensionId,
    closed: watch::Receiver<bool>,
) {
    // 64, the same bound the host uses for a child process's calls.
    let (outgoing, to_socket) = mpsc::channel::<ToExt>(64);
    let (from_socket, incoming) = mpsc::channel::<FromExt>(64);
    if let Err(why) = state
        .0
        .host
        .offer_inbound(&id, irori_core::InboundLink { incoming, outgoing })
    {
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code: 1008,
                reason: why.into(),
            })))
            .await;
        return;
    }
    // Reading and writing are separate tasks. One task that awaits a send while it is
    // also the only thing draining the other channel deadlocks once both buffers fill.
    let (write, read) = socket.split();
    let (halt_tx, halt_rx) = mpsc::channel(1);
    tokio::join!(
        read_extension(read, from_socket, halt_tx, closed.clone(), id.clone()),
        write_extension(write, to_socket, halt_rx, closed, id),
    );
}

async fn read_extension(
    mut read: SplitStream<WebSocket>,
    from_socket: mpsc::Sender<FromExt>,
    halt: mpsc::Sender<Option<CloseFrame>>,
    mut closed: watch::Receiver<bool>,
    id: ExtensionId,
) {
    let quiet = tokio::time::sleep(QUIET_FOR);
    tokio::pin!(quiet);
    loop {
        tokio::select! {
            biased;
            changed = closed.changed() => {
                if changed.is_err() || *closed.borrow() {
                    break;
                }
            }
            incoming = read.next() => {
                quiet.as_mut().reset(tokio::time::Instant::now() + QUIET_FOR);
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<FromExt>(&text) {
                            Ok(message) => {
                                if from_socket.send(message).await.is_err() {
                                    break;
                                }
                            }
                            Err(error) => {
                                tracing::warn!(
                                    extension = %id,
                                    %error,
                                    "an extension sent a frame that is not one of its messages"
                                );
                                let _ = halt.try_send(Some(CloseFrame {
                                    code: 1008,
                                    reason: "the frame is not a valid extension message"
                                        .to_owned()
                                        .into(),
                                }));
                                break;
                            }
                        }
                    }
                    // Protocol traffic. A pong is what resets the quiet timer, above.
                    Some(Ok(Message::Close(_) | Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        tracing::debug!(extension = %id, %error, "the extension's connection failed");
                        break;
                    }
                    None => break,
                }
            }
            () = &mut quiet => {
                tracing::info!(extension = %id, "the extension stopped answering");
                break;
            }
        }
    }
    let _ = halt.try_send(None);
}

enum Outgoing {
    Message(Option<ToExt>),
    Ping,
}

async fn write_extension(
    mut write: SplitSink<WebSocket, Message>,
    mut to_socket: mpsc::Receiver<ToExt>,
    mut halt: mpsc::Receiver<Option<CloseFrame>>,
    mut closed: watch::Receiver<bool>,
    id: ExtensionId,
) {
    let mut ping = pings();
    loop {
        tokio::select! {
            biased;
            halt = halt.recv() => {
                if let Some(Some(frame)) = halt {
                    let _ = write.send(Message::Close(Some(frame))).await;
                }
                break;
            }
            changed = closed.changed() => {
                if changed.is_err() || *closed.borrow() {
                    break;
                }
            }
            step = next_outgoing(&mut to_socket, &mut ping) => {
                match step {
                    Outgoing::Message(Some(message)) => {
                        let Ok(text) = serde_json::to_string(&message) else {
                            tracing::warn!(extension = %id, "could not write a message to the extension");
                            break;
                        };
                        if write.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Outgoing::Message(None) => break,
                    Outgoing::Ping => {
                        if write.send(Message::Ping(Default::default())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// The next message for the extension, or a ping. Neither waits behind the other: a
/// program that only listens still has to be asked if it is there.
async fn next_outgoing(
    to_socket: &mut mpsc::Receiver<ToExt>,
    ping: &mut tokio::time::Interval,
) -> Outgoing {
    tokio::select! {
        message = to_socket.recv() => Outgoing::Message(message),
        _ = ping.tick() => Outgoing::Ping,
    }
}

/// The quality `/api/entities/{id}/live` asks for: `?quality=high`, else low.
fn asked_quality(query: Option<&str>) -> Result<irori_types::LiveQuality, String> {
    let asked = query
        .unwrap_or_default()
        .split('&')
        .find_map(|pair| pair.strip_prefix("quality="));
    match asked {
        None | Some("low") => Ok(irori_types::LiveQuality::Low),
        Some("high") => Ok(irori_types::LiveQuality::High),
        Some(other) => Err(format!("the quality is `low` or `high`, not `{other}`")),
    }
}

/// The page's first word on a camera's socket: the codecs it can play.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Watching {
    accepts: Vec<String>,
}

/// What a camera's socket says in text, between the video in binary.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum CameraWord {
    /// What the video is, before its init segment.
    Playing { mime: String },
    /// The stream is over, and why.
    Ended { reason: String },
    /// On a talk: the camera is listening, so what's sent now comes out of its speaker.
    Listening,
}

/// How long the page has to say what it can play.
const ACCEPTS_WITHIN: Duration = Duration::from_secs(10);

/// A camera, live (`docs/specs/api.md`, `docs/specs/protocols.md` §5.3): the page says what it
/// can play, then gets `playing` with the video's type, the init segment and the video as binary
/// frames, and `ended` with why when it stops.
///
/// The same doors as `/api/ws`: a browser only from Irori's own page, and the socket closes when
/// the sign-in that opened it ends or the person no longer has the camera's room.
pub async fn camera(
    // Checked after what's wanted, so a plain request is told what's wrong with it first.
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(who): Extension<Actor>,
    axum::extract::Path(id): axum::extract::Path<irori_types::EntityId>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Response {
    if let Err(response) = same_server(&headers) {
        return *response;
    }
    let quality = match asked_quality(query.as_deref()) {
        Ok(quality) => quality,
        Err(why) => return refused(StatusCode::BAD_REQUEST, why),
    };
    if id.kind() != irori_types::EntityKind::Camera {
        return refused(StatusCode::NOT_FOUND, format!("`{id}` is not a camera"));
    }
    let reach = who.reach(&state.0.core);
    if state.0.core.seen(&reach).state(&id).is_none() {
        return refused(StatusCode::NOT_FOUND, format!("there is no camera `{id}`"));
    }
    // whole-home: a camera this person sees, checked just above
    let live = state.0.core.entity(&id).is_some_and(|entity| {
        matches!(
            &entity.capabilities,
            irori_types::Capabilities::Camera(camera)
                if camera.live && camera.qualities.contains(&quality)
        )
    });
    if !live {
        return refused(
            StatusCode::CONFLICT,
            format!(
                "`{id}` cannot be watched live in {} quality",
                quality.as_str()
            ),
        );
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => return axum::response::IntoResponse::into_response(rejection),
    };
    let seat = seat_kind(&state, &who, &headers).await;
    let signed_in = matches!(seat, SeatKind::Session { .. });
    let closed = state.0.sockets.open(seat);
    ws.max_message_size(CAMERA_MESSAGE_MOST)
        .max_frame_size(CAMERA_MESSAGE_MOST)
        .on_upgrade(move |socket| watch_camera(socket, state, closed, who, signed_in, id, quality))
}

/// The most a page may send in one message on a camera's sockets. A watcher sends one short list
/// of what it can play, and a talker chunks of sound of
/// [`irori_protocol::talk::MAX_TALK_CHUNK`] at most, so anything bigger is refused before it's
/// held in memory, rather than read in full and then turned down.
const CAMERA_MESSAGE_MOST: usize = 16 * 1024;
const _: () = assert!(irori_protocol::talk::MAX_TALK_CHUNK < CAMERA_MESSAGE_MOST);

async fn watch_camera(
    mut socket: WebSocket,
    state: AppState,
    mut closed: watch::Receiver<bool>,
    who: Actor,
    signed_in: bool,
    id: irori_types::EntityId,
    quality: irori_types::LiveQuality,
) {
    let accepts = match tokio::time::timeout(ACCEPTS_WITHIN, socket.recv()).await {
        Ok(Some(Ok(Message::Text(text)))) => match serde_json::from_str::<Watching>(&text) {
            Ok(watching) => watching.accepts,
            Err(error) => {
                let _ = say_ended(
                    &mut socket,
                    format!("could not read what you can play: {error}"),
                )
                .await;
                return;
            }
        },
        _ => return,
    };
    let mut chunks = match state.0.core.watch_live(&id, quality, accepts) {
        Ok(chunks) => chunks,
        Err(error) => {
            let _ = say_ended(&mut socket, error.to_string()).await;
            return;
        }
    };
    let mut people = tokio::time::interval(PEOPLE_EVERY);
    people.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ping = pings();
    let reason = loop {
        tokio::select! {
            biased;
            changed = closed.changed() => {
                if changed.is_err() || *closed.borrow() {
                    break None;
                }
            }
            _ = ping.tick() => {
                if socket.send(Message::Ping(Default::default())).await.is_err() {
                    break None;
                }
            }
            _ = people.tick() => {
                if signed_in && !still_the_same_person(&state, &who).await {
                    break None;
                }
                // The camera moved out of their rooms, or out of the home.
                let reach = who.reach(&state.0.core);
                if state.0.core.seen(&reach).state(&id).is_none() {
                    break Some("the camera is not yours to watch any more".to_owned());
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break None,
                    Some(Ok(_)) => {}
                }
            }
            chunk = chunks.recv() => {
                let sent = match chunk {
                    Some(irori_protocol::LiveChunk::Init { mime, data }) => {
                        match send_word(&mut socket, &CameraWord::Playing { mime }).await {
                            Ok(()) => socket.send(Message::Binary(data)).await.map_err(|_| ()),
                            Err(()) => Err(()),
                        }
                    }
                    Some(irori_protocol::LiveChunk::Fragment { data, .. }) => {
                        socket.send(Message::Binary(data)).await.map_err(|_| ())
                    }
                    Some(irori_protocol::LiveChunk::End { error }) => {
                        break Some(error.unwrap_or_else(|| "the stream ended".to_owned()));
                    }
                    None => break Some("the stream ended".to_owned()),
                };
                if sent.is_err() {
                    break None;
                }
            }
        }
    };
    if let Some(reason) = reason {
        let _ = say_ended(&mut socket, reason).await;
    } else {
        let _ = socket.send(Message::Close(None)).await;
    }
}

/// How long a talk may go without sound before it's ended: a page holding the button sends
/// sound all the time, silence included, so a gap means the page has gone.
const TALK_QUIET: Duration = Duration::from_secs(3);

/// The longest one talk may last.
const TALK_LONGEST: Duration = Duration::from_secs(10 * 60);

/// Talking through a camera (`docs/specs/api.md`, `docs/specs/protocols.md` §5.4): the page
/// sends its microphone as binary frames, 16-bit little-endian PCM at 8 kHz, one channel, from
/// the moment it's told `listening` until it lets go. `ended` says why it stopped.
///
/// The same doors as watching it live, and the same as a command: a browser only from Irori's
/// own page, a camera in the person's rooms, and closed when either stops being so. One person
/// at a time per camera; a second is told someone else is talking, in `ended`.
pub async fn talk(
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(who): Extension<Actor>,
    Extension(trail): Extension<super::trail::Trail>,
    axum::extract::Path(id): axum::extract::Path<irori_types::EntityId>,
) -> Response {
    if let Err(response) = same_server(&headers) {
        return *response;
    }
    if id.kind() != irori_types::EntityKind::Camera {
        return refused(StatusCode::NOT_FOUND, format!("`{id}` is not a camera"));
    }
    let reach = who.reach(&state.0.core);
    if state.0.core.seen(&reach).state(&id).is_none() {
        return refused(StatusCode::NOT_FOUND, format!("there is no camera `{id}`"));
    }
    // whole-home: a camera this person sees, checked just above
    let speaks = state.0.core.entity(&id).is_some_and(|entity| {
        matches!(
            &entity.capabilities,
            irori_types::Capabilities::Camera(camera) if camera.talk
        )
    });
    if !speaks {
        return refused(
            StatusCode::CONFLICT,
            format!("`{id}` has no speaker to talk through"),
        );
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => return axum::response::IntoResponse::into_response(rejection),
    };
    // Taken before the upgrade; when it can't be, the socket still opens and says why in its
    // `ended`, since a browser isn't told why a socket was refused.
    let talking = state
        .0
        .core
        .talk(&id)
        .await
        .map_err(|error| error.to_string());
    if let Err(why) = &talking {
        // The socket opens to say so, and it isn't written down as a talk.
        trail.outcome(irori_types::Outcome::Failed);
        trail.detail(why.clone());
    }
    let seat = seat_kind(&state, &who, &headers).await;
    let signed_in = matches!(seat, SeatKind::Session { .. });
    let closed = state.0.sockets.open(seat);
    ws.max_message_size(CAMERA_MESSAGE_MOST)
        .max_frame_size(CAMERA_MESSAGE_MOST)
        .on_upgrade(move |mut socket| async move {
            match talking {
                Ok(talking) => {
                    talk_through(socket, state, closed, who, signed_in, id, talking).await
                }
                Err(why) => {
                    let _ = say_ended(&mut socket, why).await;
                }
            }
        })
}

async fn talk_through(
    mut socket: WebSocket,
    state: AppState,
    mut closed: watch::Receiver<bool>,
    who: Actor,
    signed_in: bool,
    id: irori_types::EntityId,
    mut talking: irori_core::Talking,
) {
    let mut people = tokio::time::interval(PEOPLE_EVERY);
    people.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let started = tokio::time::Instant::now();
    let longest = tokio::time::sleep_until(started + TALK_LONGEST);
    tokio::pin!(longest);
    let mut listening = false;
    // Until the camera listens, the wait is the camera's; then it's the page's to keep talking.
    let mut quiet_until = started + irori_core::TALK_START_TIMEOUT;
    let reason = loop {
        tokio::select! {
            biased;
            changed = closed.changed() => {
                if changed.is_err() || *closed.borrow() {
                    break None;
                }
            }
            _ = people.tick() => {
                if signed_in && !still_the_same_person(&state, &who).await {
                    break None;
                }
                let reach = who.reach(&state.0.core);
                if state.0.core.seen(&reach).state(&id).is_none() {
                    break Some("the camera is not yours to talk through any more".to_owned());
                }
            }
            () = &mut longest => break Some("a talk can last ten minutes at most".to_owned()),
            () = tokio::time::sleep_until(quiet_until) => {
                break Some(if listening {
                    "nothing was said for a few seconds".to_owned()
                } else {
                    "the camera did not start listening in time".to_owned()
                });
            }
            word = talking.words.recv() => match word {
                Some(irori_protocol::TalkWord::Ready) if !listening => {
                    listening = true;
                    quiet_until = tokio::time::Instant::now() + TALK_QUIET;
                    if send_word(&mut socket, &CameraWord::Listening).await.is_err() {
                        break None;
                    }
                }
                Some(irori_protocol::TalkWord::Ready) => {}
                Some(irori_protocol::TalkWord::End { error }) => {
                    break Some(error.unwrap_or_else(|| "the camera stopped listening".to_owned()));
                }
                None => break Some("the camera stopped listening".to_owned()),
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Binary(chunk))) => {
                    // Sound from before the camera listens has nowhere to go.
                    if !listening {
                        continue;
                    }
                    if let Err(why) = irori_protocol::talk::check(&chunk) {
                        break Some(why);
                    }
                    quiet_until = tokio::time::Instant::now() + TALK_QUIET;
                    // A camera that hasn't kept up loses this bit, rather than everything after
                    // it arriving late.
                    if let Err(mpsc::error::TrySendError::Closed(_)) =
                        talking.audio.try_send(chunk.to_vec())
                    {
                        break Some("the camera stopped listening".to_owned());
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break None,
                Some(Ok(_)) => {}
            },
        }
    };
    drop(talking);
    if let Some(reason) = reason {
        let _ = say_ended(&mut socket, reason).await;
    } else {
        let _ = socket.send(Message::Close(None)).await;
    }
}

async fn send_word(socket: &mut WebSocket, word: &CameraWord) -> Result<(), ()> {
    let text = serde_json::to_string(word).map_err(|_| ())?;
    socket
        .send(Message::Text(text.into()))
        .await
        .map_err(|_| ())
}

async fn say_ended(socket: &mut WebSocket, reason: String) -> Result<(), ()> {
    send_word(socket, &CameraWord::Ended { reason }).await?;
    socket
        .send(Message::Close(Some(CloseFrame {
            code: axum::extract::ws::close_code::NORMAL,
            reason: "".into(),
        })))
        .await
        .map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use irori_types::{Availability, EntityId, EntityState};

    fn state() -> EntityState {
        serde_json::from_value(serde_json::json!({
            "entity_id": "light.hall",
            "availability": "available",
            "state": { "kind": "light", "on": true },
            "last_changed": "2026-01-01T00:00:00Z",
            "last_updated": "2026-01-01T00:00:00Z",
            "last_reported": "2026-01-01T00:00:00Z",
            "context": {
                "id": "01K5B2Q9A1B2C3D4E5F6G7H8J9",
                "origin": { "type": "system" }
            }
        }))
        .expect("a valid state")
    }

    #[test]
    fn a_camera_page_asks_for_low_or_high_and_says_what_it_plays() {
        use irori_types::LiveQuality;
        assert_eq!(asked_quality(None), Ok(LiveQuality::Low));
        assert_eq!(asked_quality(Some("quality=high")), Ok(LiveQuality::High));
        assert_eq!(asked_quality(Some("x=1&quality=low")), Ok(LiveQuality::Low));
        assert!(asked_quality(Some("quality=huge")).is_err());
        let watching: Watching =
            serde_json::from_str(r#"{"accepts":["avc1","mp4a"]}"#).expect("what it plays");
        assert_eq!(watching.accepts, ["avc1", "mp4a"]);
        assert!(
            serde_json::from_str::<Watching>(r#"{"accepts":[],"more":1}"#).is_err(),
            "nothing else"
        );
    }

    #[test]
    fn a_state_change_names_the_entity_and_anything_else_is_a_nudge() {
        let whole = irori_core::Reach::Whole;
        let entity_id = EntityId::try_from("light.hall").expect("valid");
        let state_frame = frame(
            Event::StateChanged {
                entity_id: entity_id.clone(),
                old_state: None,
                new_state: Box::new(state()),
            },
            &whole,
        );
        assert!(matches!(
            state_frame,
            Some(LiveMessage::State { entity_id: id, state })
                if id == entity_id && state.availability == Availability::Available
        ));
        assert_eq!(
            frame(Event::SettingsChanged, &whole),
            Some(LiveMessage::Changed)
        );
        assert_eq!(
            frame(Event::FoundChanged, &whole),
            Some(LiveMessage::Changed)
        );
    }

    /// A person with only some rooms is told of what is in them and that the home changed
    /// shape, and of nothing the owner's extensions are doing.
    #[test]
    fn a_person_with_rooms_is_told_only_of_theirs() {
        let nobody = irori_core::Reach::nothing();
        let entity_id = EntityId::try_from("light.hall").expect("valid");
        assert_eq!(
            frame(
                Event::StateChanged {
                    entity_id: entity_id.clone(),
                    old_state: None,
                    new_state: Box::new(state()),
                },
                &nobody,
            ),
            None,
            "a change to a thing that is not theirs is not sent"
        );
        assert_eq!(
            frame(
                Event::ServiceCalled {
                    entity_id,
                    service: irori_types::ServiceName::LightTurnOn,
                    context: state().context,
                },
                &nobody,
            ),
            None
        );
        assert_eq!(
            frame(Event::SettingsChanged, &nobody),
            Some(LiveMessage::Changed),
            "the page reads the home again, and reads only what is theirs"
        );
        assert_eq!(frame(Event::FoundChanged, &nobody), None);
        assert_eq!(frame(Event::InstallsChanged, &nobody), None);
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).expect("a header name"),
                HeaderValue::from_str(value).expect("a header"),
            );
        }
        headers
    }

    #[test]
    fn an_origin_has_to_be_this_server() {
        let here = headers(&[
            ("host", "127.0.0.1:8480"),
            ("origin", "http://127.0.0.1:8480"),
        ]);
        assert!(same_server(&here).is_ok());
        let path = headers(&[
            ("host", "home.local"),
            ("origin", "https://home.local/devices"),
        ]);
        assert!(same_server(&path).is_ok());
        let away = headers(&[
            ("host", "127.0.0.1:8480"),
            ("origin", "http://evil.example"),
        ]);
        assert_eq!(
            same_server(&away).expect_err("another site").status(),
            StatusCode::FORBIDDEN
        );
        let hidden = headers(&[("host", "127.0.0.1:8480"), ("origin", "null")]);
        assert!(same_server(&hidden).is_err());
        assert!(same_server(&headers(&[("host", "127.0.0.1:8480")])).is_ok());
        let mut opaque = headers(&[("host", "127.0.0.1:8480")]);
        opaque.insert(
            header::ORIGIN,
            HeaderValue::from_bytes(&[0xff]).expect("bytes"),
        );
        assert!(same_server(&opaque).is_err());
    }

    #[test]
    fn closing_one_token_leaves_the_other_socket() {
        let sockets = Sockets::default();
        let user = UserId::try_from("nico").expect("valid");
        let tablet = TokenId::try_from("tablet").expect("valid");
        let phone = TokenId::try_from("phone").expect("valid");
        let tablet_socket = sockets.open(SeatKind::Token {
            id: tablet.clone(),
            user: user.clone(),
        });
        let phone_socket = sockets.open(SeatKind::Token {
            id: phone,
            user: user.clone(),
        });
        let browser = sockets.open(SeatKind::Session {
            hash: "keep".to_owned(),
            user: user.clone(),
        });
        sockets.close_token(&tablet);
        assert!(tablet_socket.has_changed().expect("open"));
        assert!(*tablet_socket.borrow());
        assert!(!phone_socket.has_changed().expect("open"));
        assert!(!browser.has_changed().expect("open"));

        let other = sockets.open(SeatKind::Session {
            hash: "other".to_owned(),
            user: user.clone(),
        });
        sockets.close_user_sessions(&user, Some("keep"));
        assert!(!browser.has_changed().expect("open"));
        assert!(other.has_changed().expect("open"));
        assert!(*other.borrow());
    }
}
