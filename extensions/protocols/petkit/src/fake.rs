//! A stand-in for PetKit's cloud on a local port: the passport server and one gateway, answered
//! from what a test sets, every request kept for the test to look at.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A request the fake received.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    /// Without the query.
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    /// The form, decoded.
    pub form: BTreeMap<String, String>,
}

/// An answer: an HTTP status and, for 200, a `result` or an error code.
#[derive(Debug, Clone)]
pub enum Answer {
    Ok(Value),
    Error(i64),
    Http(u16),
}

#[derive(Debug, Default)]
pub struct State {
    /// The session ids handed out, the last one current. A request with another is refused
    /// with code 5, as when the account signed in elsewhere.
    pub sessions: Vec<String>,
    /// What signing in answers instead of a session.
    pub login: Option<Answer>,
    /// The groups `group/family/list` answers.
    pub groups: Value,
    /// What `discovery/device_roster_v2` answers, by group id.
    pub rosters: BTreeMap<String, Value>,
    /// What `{type}/device_detail` answers, by device id.
    pub details: BTreeMap<String, Answer>,
    /// What a feed answers. Ok when not set.
    pub feed: Option<Answer>,
    pub requests: Vec<Request>,
}

#[derive(Debug, Clone)]
pub struct Fake {
    /// The passport server's address, ending in `/`.
    pub passport: String,
    pub state: Arc<Mutex<State>>,
}

impl Fake {
    pub async fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a local port");
        let addr: SocketAddr = listener.local_addr().expect("its address");
        let state = Arc::new(Mutex::new(State {
            groups: json!([]),
            ..State::default()
        }));
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, Arc::clone(&shared), addr));
            }
        });
        Fake {
            passport: format!("http://{addr}/"),
            state,
        }
    }

    pub fn with(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().expect("fake state"));
    }

    pub fn requests(&self) -> Vec<Request> {
        self.state.lock().expect("fake state").requests.clone()
    }

    /// The requests to `path` (under the gateway, e.g. `user/login`).
    pub fn to(&self, path: &str) -> Vec<Request> {
        self.requests()
            .into_iter()
            .filter(|r| r.path.trim_start_matches("/latest/") == path)
            .collect()
    }

    /// Ends the current session, as signing in from another app does.
    pub fn sign_out(&self) {
        self.with(|state| state.sessions.push("someone-else".into()));
    }
}

async fn serve(mut stream: TcpStream, state: Arc<Mutex<State>>, addr: SocketAddr) {
    let mut buffer = Vec::new();
    loop {
        let Some(request) = read_request(&mut stream, &mut buffer).await else {
            return;
        };
        let answer = {
            let mut state = state.lock().expect("fake state");
            let answer = answer(&mut state, &request, addr);
            state.requests.push(request);
            answer
        };
        let (status, body) = match answer {
            Answer::Ok(result) => (200, json!({ "result": result }).to_string()),
            Answer::Error(code) => (
                200,
                json!({ "error": { "code": code, "msg": "no" } }).to_string(),
            ),
            Answer::Http(status) => (status, String::new()),
        };
        let response = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        if stream.write_all(response.as_bytes()).await.is_err() {
            return;
        }
    }
}

fn answer(state: &mut State, request: &Request, addr: SocketAddr) -> Answer {
    if request.path == "/v1/regionservers" {
        return Answer::Ok(json!({ "list": [
            { "id": "US", "name": "United States", "gateway": "https://api.petkt.com/latest/" },
            { "id": "JP", "name": "Japan", "gateway": format!("http://{addr}/latest/") },
        ]}));
    }
    let Some(path) = request.path.strip_prefix("/latest/") else {
        return Answer::Http(404);
    };
    if path == "user/login" {
        if let Some(answer) = state.login.clone() {
            return answer;
        }
        let id = format!("session-{}", state.sessions.len() + 1);
        state.sessions.push(id.clone());
        return Answer::Ok(json!({ "session": {
            "id": id, "userId": "42", "expiresIn": 604_800,
            "createdAt": "2026-10-24T12:00:00.000Z"
        }}));
    }
    let current = state.sessions.last();
    if current.is_none() || request.headers.get("x-session") != current {
        return Answer::Error(5);
    }
    match path {
        "group/family/list" => Answer::Ok(state.groups.clone()),
        "discovery/device_roster_v2" => {
            let group = request.form.get("groupId").cloned().unwrap_or_default();
            Answer::Ok(
                state
                    .rosters
                    .get(&group)
                    .cloned()
                    .unwrap_or(json!({ "devices": [] })),
            )
        }
        _ if path.ends_with("/device_detail") => {
            let id = request.query.get("id").cloned().unwrap_or_default();
            state
                .details
                .get(&id)
                .cloned()
                .unwrap_or(Answer::Error(703))
        }
        _ if path.ends_with("/save_dailyfeed") => {
            state.feed.clone().unwrap_or(Answer::Ok(json!("success")))
        }
        _ if path.ends_with("/controlDevice") => Answer::Ok(json!("success")),
        _ => Answer::Http(404),
    }
}

fn decode(text: &str) -> BTreeMap<String, String> {
    text.split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| pair.split_once('=').or(Some((pair, ""))))
        .map(|(key, value)| (unescape(key), unescape(value)))
        .collect()
}

fn unescape(text: &str) -> String {
    let bytes = text.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = bytes.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(&String::from_utf8_lossy(hex), 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One request off the connection, or `None` when it closed.
async fn read_request(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> Option<Request> {
    let head_end = loop {
        if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?.to_owned();
    let headers: BTreeMap<String, String> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length: usize = headers
        .get("content-length")
        .and_then(|length| length.parse().ok())
        .unwrap_or(0);
    let start = head_end + 4;
    while buffer.len() < start + length {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let form = decode(&String::from_utf8_lossy(&buffer[start..start + length]));
    buffer.drain(..start + length);
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    Some(Request {
        method,
        path: path.to_owned(),
        query: decode(query),
        headers,
        form,
    })
}
