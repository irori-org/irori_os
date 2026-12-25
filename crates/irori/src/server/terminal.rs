//! `/api/terminal`: a shell on the machine Irori runs on, shown in a window of the page.
//!
//! A shell can do everything that the account Irori runs as can do. It is therefore given only to
//! an owner who is signed in with a password, never to an access token, and only after the owner
//! types the password again. That gives a ticket that works one time, for a short time, for the
//! same sign-in. The socket takes the ticket in its first message, not in the address, so the
//! ticket is not written to a log. `[server] terminal` in `irori.toml` says from where: by default
//! only this machine or HTTPS, because keys typed over plain HTTP can be read on the network, and
//! never from the internet through a tunnel.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use irori_config::TerminalAccess;
use irori_types::UserId;
use serde::Deserialize;

use super::auth::{Actor, cookies_over_tls, right_for};
use super::client::Client;
use super::trail::Trail;
use super::{AppState, refused};

/// How long a ticket is good for.
const TICKET_LIFE: Duration = Duration::from_secs(30);
/// The most terminals open at one time.
const MOST_OPEN: usize = 3;
/// A terminal that nobody types in and that prints nothing for this long is closed.
const QUIET: Duration = Duration::from_secs(30 * 60);

static ACCESS: AtomicU8 = AtomicU8::new(0);

pub(super) fn allow(access: TerminalAccess) {
    let code = match access {
        TerminalAccess::Local => 0,
        TerminalAccess::Any => 1,
        TerminalAccess::Off => 2,
    };
    ACCESS.store(code, Ordering::Relaxed);
}

fn access() -> TerminalAccess {
    match ACCESS.load(Ordering::Relaxed) {
        1 => TerminalAccess::Any,
        2 => TerminalAccess::Off,
        _ => TerminalAccess::Local,
    }
}

/// Why a terminal can't be opened from here, if it can't.
fn refusal(access: TerminalAccess, from: Client, tls: bool) -> Option<&'static str> {
    if !cfg!(unix) {
        return Some("The terminal works only on macOS and Linux.");
    }
    match access {
        TerminalAccess::Off => Some(
            "The terminal is off. To turn it on, remove `terminal = \"off\"` from the [server] \
             part of irori.toml. Then start Irori again.",
        ),
        TerminalAccess::Local if from.outside => Some(
            "For safety, the terminal does not open from the internet. To allow it, set \
             `terminal = \"any\"` in the [server] part of irori.toml. Then start Irori again.",
        ),
        TerminalAccess::Local if !from.at_the_machine() && !tls => Some(
            "For safety, the terminal opens only on the Irori machine or over HTTPS. To allow \
             plain HTTP on your network, set `terminal = \"any\"` in the [server] part of \
             irori.toml. Then start Irori again.",
        ),
        _ => None,
    }
}

#[derive(Debug)]
struct Ticket {
    user: UserId,
    session: String,
    made: Instant,
}

#[derive(Debug, Default)]
pub(super) struct Terminals {
    tickets: Mutex<HashMap<String, Ticket>>,
    open: Arc<AtomicUsize>,
}

impl Terminals {
    /// A new ticket, or `None` when the machine gives no random bytes.
    fn issue(&self, user: UserId, session: String) -> Option<String> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).ok()?;
        let ticket: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let mut tickets = self.tickets.lock().unwrap_or_else(PoisonError::into_inner);
        tickets.retain(|_, ticket| ticket.made.elapsed() < TICKET_LIFE);
        tickets.insert(
            ticket.clone(),
            Ticket {
                user,
                session,
                made: Instant::now(),
            },
        );
        Some(ticket)
    }

    /// Whether `ticket` is good for this sign-in. It is used up either way.
    fn take(&self, ticket: &str, user: &UserId, session: &str) -> bool {
        let mut tickets = self.tickets.lock().unwrap_or_else(PoisonError::into_inner);
        tickets.remove(ticket).is_some_and(|ticket| {
            ticket.made.elapsed() < TICKET_LIFE && ticket.user == *user && ticket.session == session
        })
    }

    fn seat(&self) -> Option<Seat> {
        let open = self.open.clone();
        // A compare-and-swap loop: the update helper was renamed between Rust releases.
        let mut now = open.load(Ordering::SeqCst);
        loop {
            if now >= MOST_OPEN {
                return None;
            }
            match open.compare_exchange(now, now + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(Seat(open)),
                Err(seen) => now = seen,
            }
        }
    }
}

struct Seat(Arc<AtomicUsize>);

impl Drop for Seat {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    password: String,
}

/// `POST /api/terminal`: the owner's password, for a ticket.
pub async fn ticket(
    State(state): State<AppState>,
    axum::Extension(from): axum::Extension<Client>,
    axum::Extension(who): axum::Extension<Actor>,
    axum::Extension(trail): axum::Extension<Trail>,
    headers: HeaderMap,
    Json(ask): Json<Ask>,
) -> Response {
    if let Some(why) = refusal(access(), from, cookies_over_tls()) {
        trail.detail("not allowed from there");
        return refused(StatusCode::FORBIDDEN, why.to_owned());
    }
    let (Some(user), None, true) = (who.user.as_ref(), who.token.as_ref(), who.owner) else {
        return refused(
            StatusCode::FORBIDDEN,
            "Only an owner who is signed in can open a terminal.".to_owned(),
        );
    };
    let Some(session) = state.0.auth.live_session(&headers) else {
        return refused(StatusCode::UNAUTHORIZED, "Sign in again.".to_owned());
    };
    let trier = from.trier(user.id.as_str(), Some(user.id.clone()));
    if let Err(wait) = state.0.auth.try_now(&trier) {
        trail.detail("too many wrong passwords");
        return super::auth::too_many(wait);
    }
    let hash = state.0.config.people().await.hashes.get(&user.id).cloned();
    if !right_for(ask.password, hash).await {
        trail.detail("wrong password");
        return refused(
            StatusCode::UNAUTHORIZED,
            "The password is not correct.".to_owned(),
        );
    }
    state.0.auth.got_in(&trier);
    let Some(ticket) = state.0.terminals.issue(user.id.clone(), session) else {
        return refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Irori could not make a terminal ticket.".to_owned(),
        );
    };
    Json(serde_json::json!({ "ticket": ticket })).into_response()
}

/// The first message on the socket.
#[derive(Deserialize)]
struct Start {
    ticket: String,
    cols: u16,
    rows: u16,
}

/// A later text message from the page. Keys are sent as binary messages.
#[derive(Deserialize)]
struct Resize {
    cols: u16,
    rows: u16,
}

/// `GET /api/terminal/ws`: the shell itself.
pub async fn socket(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    axum::Extension(from): axum::Extension<Client>,
    axum::Extension(who): axum::Extension<Actor>,
    headers: HeaderMap,
) -> Response {
    // A browser always says where a socket comes from. No answer to that is not good enough
    // for a shell, unlike for the other sockets.
    if headers.get(header::ORIGIN).is_none() {
        return refused(
            StatusCode::FORBIDDEN,
            "The terminal is only for Irori's own page.".to_owned(),
        );
    }
    if let Err(response) = super::live::same_server(&headers) {
        return *response;
    }
    if let Some(why) = refusal(access(), from, cookies_over_tls()) {
        return refused(StatusCode::FORBIDDEN, why.to_owned());
    }
    let (Some(user), None, true) = (who.user.clone(), who.token.as_ref(), who.owner) else {
        return refused(
            StatusCode::FORBIDDEN,
            "Only an owner who is signed in can open a terminal.".to_owned(),
        );
    };
    let Some(session) = state.0.auth.live_session(&headers) else {
        return refused(StatusCode::UNAUTHORIZED, "Sign in again.".to_owned());
    };
    ws.on_upgrade(move |socket| serve(socket, state, user.id, session))
}

async fn say(socket: &mut WebSocket, value: serde_json::Value) {
    let _ = socket.send(Message::Text(value.to_string().into())).await;
}

async fn serve(mut socket: WebSocket, state: AppState, user: UserId, session: String) {
    let start = tokio::time::timeout(Duration::from_secs(10), socket.recv()).await;
    let Ok(Some(Ok(Message::Text(start)))) = start else {
        return;
    };
    let Ok(start) = serde_json::from_str::<Start>(&start) else {
        return;
    };
    if !state.0.terminals.take(&start.ticket, &user, &session) {
        say(
            &mut socket,
            serde_json::json!({ "error": "The terminal ticket is not valid. Open it again." }),
        )
        .await;
        return;
    }
    let Some(_seat) = state.0.terminals.seat() else {
        say(
            &mut socket,
            serde_json::json!({ "error": "Too many terminals are open. Close one first." }),
        )
        .await;
        return;
    };
    let closed = state.0.sockets.open_for_session(session, user.clone());
    tracing::info!(user = %user, "a terminal opened");
    #[cfg(unix)]
    shell::run(&mut socket, &state, &user, closed, start.cols, start.rows).await;
    #[cfg(not(unix))]
    drop(closed);
    tracing::info!(user = %user, "a terminal closed");
}

#[cfg(unix)]
mod shell {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::sync::watch;

    use super::*;

    enum Input {
        Keys(Vec<u8>),
        Size(pty_process::Size),
    }

    fn size(cols: u16, rows: u16) -> pty_process::Size {
        pty_process::Size::new(rows.clamp(2, 500), cols.clamp(10, 500))
    }

    /// The person's shell, or `bash`, or `sh`.
    fn program() -> std::path::PathBuf {
        std::env::var_os("SHELL")
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_file())
            .or_else(|| {
                ["/bin/bash", "/bin/sh"]
                    .map(std::path::PathBuf::from)
                    .into_iter()
                    .find(|path| path.is_file())
            })
            .unwrap_or_else(|| "sh".into())
    }

    fn start(
        cols: u16,
        rows: u16,
    ) -> Result<(pty_process::Pty, tokio::process::Child), pty_process::Error> {
        let (pty, pts) = pty_process::open()?;
        pty.resize(size(cols, rows))?;
        let mut command = pty_process::Command::new(program())
            .arg("-l")
            .env("TERM", "xterm-256color")
            .kill_on_drop(true);
        if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
            // Where the Claude Code installer puts `claude`.
            let mut folders = vec![home.join(".local/bin")];
            if let Some(path) = std::env::var_os("PATH") {
                folders.extend(std::env::split_paths(&path));
            }
            if let Ok(path) = std::env::join_paths(folders) {
                command = command.env("PATH", path);
            }
            command = command.current_dir(home);
        }
        let child = command.spawn(pts)?;
        Ok((pty, child))
    }

    pub(super) async fn run(
        socket: &mut WebSocket,
        state: &AppState,
        user: &UserId,
        mut closed: watch::Receiver<bool>,
        cols: u16,
        rows: u16,
    ) {
        let (pty, mut child) = match start(cols, rows) {
            Ok(started) => started,
            Err(error) => {
                say(
                    socket,
                    serde_json::json!({ "error": format!("Irori could not start a shell: {error}") }),
                )
                .await;
                return;
            }
        };
        // Keys are written by a task of their own. A large paste makes the shell print while it
        // is still being written, and one loop that does both would stop there for ever.
        let (mut output, mut input) = pty.into_split();
        let (keys_in, mut keys_out) = tokio::sync::mpsc::unbounded_channel::<Input>();
        let writer = tokio::spawn(async move {
            while let Some(next) = keys_out.recv().await {
                match next {
                    Input::Keys(keys) => {
                        if input.write_all(&keys).await.is_err() {
                            break;
                        }
                    }
                    Input::Size(size) => {
                        let _ = input.resize(size);
                    }
                }
            }
            // Kept until the loop below ends, so that the shell is not hung up early.
            std::future::pending::<()>().await;
        });
        let mut buffer = vec![0u8; 8 * 1024];
        // Roles and passwords can change in the files while the terminal is open.
        let mut look = tokio::time::interval(Duration::from_secs(3));
        let mut ping = crate::server::live::pings();
        let quiet = tokio::time::sleep(QUIET);
        tokio::pin!(quiet);
        loop {
            tokio::select! {
                changed = closed.changed() => {
                    if changed.is_err() || *closed.borrow() {
                        break;
                    }
                }
                _ = look.tick() => {
                    let people = state.0.config.people().await;
                    let owner = people
                        .users
                        .iter()
                        .any(|known| known.id == *user && known.role.runs_the_home());
                    if !owner {
                        break;
                    }
                }
                _ = ping.tick() => {
                    if socket.send(Message::Ping(Default::default())).await.is_err() {
                        break;
                    }
                }
                () = &mut quiet => {
                    say(socket, serde_json::json!({ "error": "Irori closed the terminal because it was not in use." })).await;
                    break;
                }
                read = output.read(&mut buffer) => {
                    // A read error is how Linux says that the shell has gone.
                    let n = read.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    if socket.send(Message::Binary(buffer[..n].to_vec().into())).await.is_err() {
                        break;
                    }
                    quiet.as_mut().reset(tokio::time::Instant::now() + QUIET);
                }
                message = socket.recv() => {
                    match message {
                        Some(Ok(Message::Binary(keys))) => {
                            let _ = keys_in.send(Input::Keys(keys.to_vec()));
                            quiet.as_mut().reset(tokio::time::Instant::now() + QUIET);
                        }
                        Some(Ok(Message::Text(text))) => {
                            if let Ok(asked) = serde_json::from_str::<Resize>(&text) {
                                let _ = keys_in.send(Input::Size(size(asked.cols, asked.rows)));
                            }
                        }
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                        _ => break,
                    }
                }
            }
        }
        // Closing the pty hangs up the shell and what it started; then it is made sure of.
        drop(output);
        writer.abort();
        let _ = writer.await;
        // A shell that stopped by itself (`exit`) keeps its own exit code: it is killed only
        // when it is still there after a short wait.
        let ended = match tokio::time::timeout(Duration::from_millis(500), child.wait()).await {
            Ok(ended) => ended,
            Err(_) => {
                let _ = child.start_kill();
                child.wait().await
            }
        };
        let status = ended.ok().and_then(|status| status.code());
        say(socket, serde_json::json!({ "exit": status })).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(address: &str) -> Client {
        Client {
            ip: address.parse().ok(),
            outside: false,
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_is_only_for_this_machine_or_https_unless_allowed() {
        let local = TerminalAccess::Local;
        assert!(refusal(local, from("127.0.0.1"), false).is_none());
        assert!(refusal(local, from("::ffff:127.0.0.1"), false).is_none());
        assert!(refusal(local, from("192.0.2.7"), false).is_some());
        assert!(refusal(local, from("192.0.2.7"), true).is_none());
        assert!(refusal(local, Client::default(), false).is_some());
        assert!(refusal(TerminalAccess::Any, from("192.0.2.7"), false).is_none());
        // From the internet, even with https of Irori's own, only when it's allowed by name.
        let outside = Client {
            outside: true,
            ..from("127.0.0.1")
        };
        assert!(refusal(local, outside, true).is_some());
        assert!(refusal(TerminalAccess::Any, outside, false).is_none());
        assert!(refusal(TerminalAccess::Off, from("127.0.0.1"), true).is_some());
    }

    #[test]
    fn a_ticket_works_once_and_for_its_own_sign_in() {
        let terminals = Terminals::default();
        let user: UserId = "tester".parse().unwrap_or_else(|_| unreachable!());
        let ticket = terminals
            .issue(user.clone(), "session".to_owned())
            .unwrap_or_default();
        assert!(!terminals.take(&ticket, &user, "another"));
        assert!(!terminals.take(&ticket, &user, "session"), "used up");
        let ticket = terminals
            .issue(user.clone(), "session".to_owned())
            .unwrap_or_default();
        assert!(terminals.take(&ticket, &user, "session"));
        assert!(!terminals.take(&ticket, &user, "session"));
    }

    #[test]
    fn only_a_few_can_be_open() {
        let terminals = Terminals::default();
        let held: Vec<_> = (0..MOST_OPEN).filter_map(|_| terminals.seat()).collect();
        assert_eq!(held.len(), MOST_OPEN);
        assert!(terminals.seat().is_none());
        drop(held);
        assert!(terminals.seat().is_some());
    }
}
