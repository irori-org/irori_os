//! A made-up monitor on this computer, for the tests and for trying the extension without a
//! device (`cargo run --example fake_monitor`). The extension itself never uses it.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

#[derive(Debug)]
pub struct State {
    /// What `GET /measures/current` returns.
    pub measures: Value,
    /// What `GET /config` returns, and `PUT /config` changes.
    pub config: Value,
    /// Close every connection without an answer, as a monitor with no power would.
    pub gone: bool,
    /// Refuse every change.
    pub refuse: bool,
}

#[derive(Debug)]
pub struct Fake {
    pub address: SocketAddr,
    state: Arc<Mutex<State>>,
    server: JoinHandle<()>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fake {
    /// Port 0 takes any free port.
    pub async fn start(port: u16) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let address = listener.local_addr()?;
        let state = Arc::new(Mutex::new(State {
            measures: json!({
                "serialno": "0a1b2c3d4e5f",
                "model": "I-9PSL",
                "firmware": "3.1.9",
                "rco2": 612,
                "pm02": 4,
                "atmp": 21.4,
                "rhum": 46,
            }),
            config: json!({ "postDataToAirGradient": true }),
            gone: false,
            refuse: false,
        }));
        let shared = Arc::clone(&state);
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let state = Arc::clone(&shared);
                tokio::spawn(async move {
                    let _ = serve(stream, &state).await;
                });
            }
        });
        Ok(Self {
            address,
            state,
            server,
        })
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One request per connection, which is all the extension needs.
async fn serve(mut stream: TcpStream, state: &Mutex<State>) -> io::Result<()> {
    let mut raw = Vec::new();
    let (head, body) = loop {
        let mut chunk = [0; 1024];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        raw.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&raw);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, length)| length.trim().parse().ok())
                .unwrap_or(0);
            if body.len() >= length {
                break (head.to_owned(), body.to_owned());
            }
        }
    };
    let (status, answer) = {
        let mut state = lock(state);
        if state.gone {
            return Ok(());
        }
        let request = head.lines().next().unwrap_or_default();
        if request.starts_with("GET /measures/current ") {
            ("200 OK", state.measures.to_string())
        } else if request.starts_with("GET /config ") {
            ("200 OK", state.config.to_string())
        } else if request.starts_with("PUT /config ") && !state.refuse {
            if let Ok(Value::Object(change)) = serde_json::from_str(&body) {
                for (name, value) in change {
                    state.config[name] = value;
                }
            }
            ("200 OK", "{}".to_owned())
        } else {
            ("400 Bad Request", "{}".to_owned())
        }
    };
    let answer = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    );
    stream.write_all(answer.as_bytes()).await
}
