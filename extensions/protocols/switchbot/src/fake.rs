//! A stand-in for SwitchBot's cloud on a local port: signing in, the device list, each device's status, and
//! commands, answered from what a test sets, and every request kept for the test to look at.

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
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
}

/// An answer: an HTTP status, and the envelope's `statusCode` and `body`.
#[derive(Debug, Clone)]
pub struct Answer {
    pub http: u16,
    pub code: i64,
    pub body: Value,
}

impl Answer {
    pub fn ok(body: Value) -> Self {
        Self {
            http: 200,
            code: 100,
            body,
        }
    }

    pub fn code(code: i64) -> Self {
        Self {
            http: 200,
            code,
            body: json!({}),
        }
    }

    pub fn http(http: u16) -> Self {
        Self {
            http,
            code: 0,
            body: json!({}),
        }
    }
}

#[derive(Debug, Default)]
pub struct State {
    /// What `GET /v1.1/devices` answers.
    pub devices: Option<Answer>,
    /// What `GET /v1.1/devices/{id}/status` answers, by id.
    pub status: BTreeMap<String, Answer>,
    /// What `POST /v1.1/devices/{id}/commands` answers, by id. Ok when not set.
    pub commands: BTreeMap<String, Answer>,
    /// How long a status answer takes, so a test can be sure of what happens first.
    pub status_delay: std::time::Duration,
    /// How long the answer to a command takes.
    pub command_delay: std::time::Duration,
    /// The addresses the account sends its events to.
    pub webhooks: Vec<String>,
    /// What a question about them answers, when not the list.
    pub webhook_query: Option<Answer>,
    /// How long an answer about them takes.
    pub webhook_delay: std::time::Duration,
    /// How long the device list takes.
    pub devices_delay: std::time::Duration,
    pub requests: Vec<Request>,
    /// The account's email address and password. Any other is refused.
    pub login: Option<(String, String)>,
    /// The API token and secret key of the account, as the app shows them.
    pub token: String,
    pub secret: String,
    /// The API token is only given for the token of an app sign-in.
    pub token_needs_access: bool,
    /// Each lock's key ID and key.
    pub lock_keys: BTreeMap<String, (String, String)>,
    /// How many requests for a lock's key are answered with a busy server first.
    pub keys_busy: usize,
    /// How the scan of the last code is going (1 shown, 2 scanned, 3 confirmed, 4 run out, 5
    /// cancelled).
    pub scan: i64,
    /// How many codes were given.
    pub codes: usize,
}

#[derive(Debug, Clone)]
pub struct Fake {
    pub base: String,
    pub state: Arc<Mutex<State>>,
}

impl Fake {
    pub async fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a local port");
        let addr: SocketAddr = listener.local_addr().expect("its address");
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, Arc::clone(&shared)));
            }
        });
        Fake {
            base: format!("http://{addr}"),
            state,
        }
    }

    pub fn with(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().expect("fake state"));
    }

    pub fn requests(&self) -> Vec<Request> {
        self.state.lock().expect("fake state").requests.clone()
    }
}

async fn serve(mut stream: TcpStream, state: Arc<Mutex<State>>) {
    let mut buffer = Vec::new();
    loop {
        let Some(request) = read_request(&mut stream, &mut buffer).await else {
            return;
        };
        let (answer, delay) = {
            let mut state = state.lock().expect("fake state");
            let answer = answer(&mut state, &request);
            let delay = if request.path.ends_with("/status") {
                state.status_delay
            } else if request.path.ends_with("/commands") {
                state.command_delay
            } else if request.path == "/v1.1/devices" {
                state.devices_delay
            } else if request.path.contains("/webhook/") {
                state.webhook_delay
            } else {
                std::time::Duration::ZERO
            };
            state.requests.push(request);
            (answer, delay)
        };
        tokio::time::sleep(delay).await;
        let body = if answer.http == 200 && answer.code == PLAIN {
            answer.body.to_string()
        } else if answer.http == 200 {
            json!({ "statusCode": answer.code, "body": answer.body, "message": "" }).to_string()
        } else {
            String::new()
        };
        let response = format!(
            "HTTP/1.1 {} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            answer.http,
            body.len()
        );
        if stream.write_all(response.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// An answer without SwitchBot's envelope.
const PLAIN: i64 = -1;

/// SwitchBot's account and home servers, as signing in uses them. `None` for any other path.
fn signing_in(state: &mut State, request: &Request) -> Option<Answer> {
    let (path, query) = request.path.split_once('?').unwrap_or((&request.path, ""));
    let authorized = |tokens: &[&str]| {
        let given = request.headers.get("authorization").map(String::as_str);
        given.is_some_and(|given| tokens.contains(&given))
    };
    Some(match path {
        "/account/api/v1/user/login" => {
            let given = |key: &str| request.body[key].as_str().unwrap_or_default().to_owned();
            if state.login == Some((given("username"), given("password"))) {
                Answer::ok(json!({ "access_token": "direct" }))
            } else {
                Answer::code(174)
            }
        }
        "/account/api/v1/scanlogin/qrcode" => {
            state.codes += 1;
            state.scan = 1;
            Answer::ok(json!({
                "qrContent": format!("https://switchbot.invalid?t=code{}", state.codes),
                "qrToken": format!("code{}", state.codes),
                "expiresIn": 120,
                "pollInterval": 2,
            }))
        }
        "/account/api/v1/scanlogin/status" if query == format!("qrToken=code{}", state.codes) => {
            Answer::ok(json!({ "status": state.scan, "authCode": "approved" }))
        }
        "/account/api/v1/scanlogin/token" if request.body["authCode"] == "approved" => {
            Answer::ok(json!({ "accessToken": "direct" }))
        }
        "/merchant/v1/oauth/code" if authorized(&["direct"]) => {
            Answer::ok(json!({ "code": "granted" }))
        }
        "/merchant/v1/oauth/token" => Answer {
            code: PLAIN,
            ..Answer::ok(json!({ "access_token": "access", "expires_in": 3600 }))
        },
        "/account/api/v1/user/userinfo" if authorized(&["direct", "access"]) => {
            Answer::ok(json!({ "botRegion": "ap" }))
        }
        "/ap/wonder/openapi/openUser/token" => {
            let taken: &[&str] = if state.token_needs_access {
                &["access"]
            } else {
                &["direct", "access"]
            };
            // Any other operation could replace the token other apps use.
            if !authorized(taken) || request.body["operation"] != "get" {
                return Some(Answer::code(401));
            }
            let sent = |hex: &str| {
                let bytes: Vec<u8> = (0..hex.len() / 2)
                    .map(|at| u8::from_str_radix(&hex[at * 2..at * 2 + 2], 16).expect("hex"))
                    .collect();
                crate::signin::tests::encrypted(&bytes)
            };
            Answer::ok(json!({ "token": sent(&state.token), "secretKey": sent(&state.secret) }))
        }
        "/ap/wonder/keys/v1/communicate" if authorized(&["direct", "access"]) => {
            if state.keys_busy > 0 {
                state.keys_busy -= 1;
                return Some(Answer::http(503));
            }
            let mac = request.body["device_mac"].as_str().unwrap_or_default();
            match state.lock_keys.get(mac) {
                Some((id, key)) => {
                    Answer::ok(json!({ "communicationKey": { "keyId": id, "key": key } }))
                }
                None => Answer::code(190),
            }
        }
        _ => return None,
    })
}

fn answer(state: &mut State, request: &Request) -> Answer {
    if let Some(answer) = signing_in(state, request) {
        return answer;
    }
    let parts: Vec<&str> = request.path.trim_start_matches('/').split('/').collect();
    match (request.method.as_str(), parts.as_slice()) {
        ("GET", ["v1.1", "devices"]) => state
            .devices
            .clone()
            .unwrap_or_else(|| Answer::ok(json!({ "deviceList": [], "infraredRemoteList": [] }))),
        ("GET", ["v1.1", "devices", id, "status"]) => state
            .status
            .get(*id)
            .cloned()
            .unwrap_or_else(|| Answer::code(152)),
        ("POST", ["v1.1", "devices", id, "commands"]) => state
            .commands
            .get(*id)
            .cloned()
            .unwrap_or_else(|| Answer::ok(json!({}))),
        ("POST", ["v1.1", "webhook", action]) => {
            let url = request.body["url"].as_str().unwrap_or_default().to_owned();
            match *action {
                "queryWebhook" => state
                    .webhook_query
                    .clone()
                    .unwrap_or_else(|| Answer::ok(json!({ "urls": state.webhooks }))),
                "setupWebhook" => {
                    state.webhooks.push(url);
                    Answer::ok(json!({}))
                }
                "deleteWebhook" if state.webhooks.contains(&url) => {
                    state.webhooks.retain(|known| *known != url);
                    Answer::ok(json!({}))
                }
                _ => Answer::code(190),
            }
        }
        _ => Answer::http(404),
    }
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
    let path = first.next()?.to_owned();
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
    let body = serde_json::from_slice(&buffer[start..start + length]).unwrap_or(Value::Null);
    buffer.drain(..start + length);
    Some(Request {
        method,
        path,
        headers,
        body,
    })
}
