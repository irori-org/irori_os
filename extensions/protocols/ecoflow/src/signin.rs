//! Signing in to an EcoFlow account, once, for the user ID a power station checks a login
//! against. Nothing else is asked of EcoFlow's servers. The password goes to EcoFlow and is not
//! kept, and neither is the token EcoFlow answers with.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use irori_cloud::reqwest;
use serde_json::{Value, json};

use crate::settings::UserId;

/// The most of an answer that's read, in bytes.
const MOST_ANSWER: usize = 64 * 1024;
/// The most of EcoFlow's own words that's passed on, in characters.
const MOST_SAID: usize = 200;

#[derive(Debug, Clone)]
pub struct SignIn {
    http: reqwest::Client,
    base: String,
}

impl SignIn {
    pub fn new() -> Result<Self, reqwest::Error> {
        Self::at("https://api.ecoflow.com")
    }

    pub fn at(base: &str) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: irori_cloud::client(concat!("irori-ecoflow/", env!("CARGO_PKG_VERSION")))?,
            base: base.to_owned(),
        })
    }

    /// The user ID of the account. One attempt: a service may lock an account that fails several.
    /// The error is for the person who typed the password, and never repeats it.
    pub async fn with_password(&self, email: &str, password: &str) -> Result<UserId, String> {
        let body = json!({
            "scene": "IOT_APP",
            "appVersion": "1.0.0",
            "email": email,
            "password": STANDARD.encode(password),
            "oauth": { "bundleId": "com.ef.EcoFlow" },
            "userType": "ECOFLOW",
        });
        let request = self.http.post(format!("{}/auth/login", self.base));
        let response = request
            .json(&body)
            .send()
            .await
            .map_err(|_| "EcoFlow's servers cannot be reached. Try again later")?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!(
                "EcoFlow's servers did not accept the request (HTTP {}). Try again later",
                status.as_u16()
            ));
        }
        let answer = irori_cloud::read_up_to(response, MOST_ANSWER).await;
        let answer: Value = answer
            .and_then(|body| serde_json::from_slice(&body).ok())
            .ok_or(STRANGE)?;
        if plain(&answer["code"]).as_deref() != Some("0") {
            let said = answer["message"].as_str().unwrap_or("no reason given");
            // In case it repeats what it was sent.
            let said = said.replace(password, "…");
            let said: String = said
                .chars()
                .filter(|c| !c.is_control())
                .take(MOST_SAID)
                .collect();
            return Err(format!(
                "EcoFlow did not accept the email address and password: {said}. For an account that signs in with Apple or Google, enter the user ID in the settings instead"
            ));
        }
        plain(&answer["data"]["user"]["userId"])
            .and_then(|id| UserId::new(&id))
            .ok_or_else(|| STRANGE.to_owned())
    }
}

const STRANGE: &str = "EcoFlow's servers sent an answer that Irori cannot read";

/// A text, or a whole number as one.
fn plain(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

#[cfg(test)]
pub mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    use super::*;

    /// A stand-in for EcoFlow's servers on this machine: answers every request with `body`, and
    /// passes on what it was sent.
    pub async fn servers(status: &str, body: &str) -> (String, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let base = format!("http://{}", listener.local_addr().expect("bound"));
        let (heard, requests) = mpsc::unbounded_channel();
        let answer = format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut part = [0; 1024];
                while !whole(&request) {
                    match stream.read(&mut part).await {
                        Ok(read) if read > 0 => request.extend_from_slice(&part[..read]),
                        _ => break,
                    }
                }
                let _ = heard.send(String::from_utf8_lossy(&request).into_owned());
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        (base, requests)
    }

    fn whole(request: &[u8]) -> bool {
        let text = String::from_utf8_lossy(request);
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            return false;
        };
        let length = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        });
        body.len() >= length.unwrap_or(0)
    }

    async fn sign_in(status: &str, body: &str) -> (Result<UserId, String>, String) {
        let (base, mut requests) = servers(status, body).await;
        let sign_in = SignIn::at(&base).expect("a client");
        let done = sign_in
            .with_password("me@example.com", " open sesame")
            .await;
        (done, requests.recv().await.expect("asked"))
    }

    #[tokio::test]
    async fn the_user_id_comes_from_the_account() {
        for id in [r#""1234567890""#, "1234567890"] {
            let body = format!(
                r#"{{"code":"0","message":"Success","data":{{"token":"t","user":{{"userId":{id}}}}}}}"#
            );
            let (user, asked) = sign_in("200 OK", &body).await;
            assert_eq!(user.expect("signed in").expose(), "1234567890");
            assert!(asked.starts_with("POST /auth/login "), "{asked}");
            let sent: Value = serde_json::from_str(asked.split_once("\r\n\r\n").expect("a body").1)
                .expect("JSON");
            assert_eq!(sent["email"], "me@example.com");
            assert_eq!(sent["password"], STANDARD.encode(" open sesame"));
        }
    }

    #[tokio::test]
    async fn a_refusal_says_why_and_never_repeats_the_password() {
        for (status, body, says) in [
            (
                "200 OK",
                r#"{"code":"2026","message":"Wrong password:  open sesame"}"#,
                "Wrong password",
            ),
            ("503 Busy", "", "HTTP 503"),
            ("200 OK", "<html>", "cannot read"),
            ("200 OK", r#"{"code":"0","data":{}}"#, "cannot read"),
            (
                "200 OK",
                r#"{"code":"0","data":{"user":{"userId":"not an id"}}}"#,
                "cannot read",
            ),
        ] {
            let error = sign_in(status, body).await.0.expect_err("refused");
            assert!(error.contains(says), "{error}");
            assert!(!error.contains("open sesame"), "{error}");
        }
    }

    #[tokio::test]
    async fn servers_that_cannot_be_reached_are_said_to_be() {
        let nowhere = SignIn::at("http://127.0.0.1:1").expect("a client");
        let error = nowhere.with_password("me@example.com", "x").await;
        assert!(error.expect_err("fails").contains("cannot be reached"));
    }
}
