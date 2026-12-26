//! Runs `cloudflared` and asks it how it's doing.
//!
//! The tunnel's own settings (which public address leads where) are kept by Cloudflare and sent
//! to `cloudflared` when it connects. It answers for both on a small HTTP server that only this
//! machine can reach: `/ready` says how many connections to Cloudflare it has, and `/config` the
//! addresses.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use irori_cloud::{Secret, reqwest};
use irori_node_runtime::child::{self, LogStyle, Spawned};
use serde::Deserialize;
use tokio::process::Command;

/// The settings file `cloudflared` is pointed at. Without one it reads `~/.cloudflared` or
/// `/etc/cloudflared`, which may belong to another tunnel on the same machine.
const CONFIG: &str = "cloudflared.yml";

const STYLE: LogStyle = LogStyle {
    name: "cloudflared",
    error: error_sentence,
    ordinary: below_error,
    clean: without_webhook_secrets,
};

/// Blanks the secret in each webhook address (`/api/webhooks/<extension>/<secret>`) of a line:
/// `cloudflared` logs the whole address of a request that failed.
fn without_webhook_secrets(line: String) -> String {
    const WEBHOOKS: &str = "/api/webhooks/";
    let mut out = String::with_capacity(line.len());
    let mut rest = line.as_str();
    while let Some(at) = rest.find(WEBHOOKS) {
        let (before, address) = rest.split_at(at + WEBHOOKS.len());
        out.push_str(before);
        let end = address
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\\'))
            .unwrap_or(address.len());
        let (address, after) = address.split_at(end);
        match address.split_once('/') {
            Some((extension, _)) => {
                out.push_str(extension);
                out.push_str("/…");
            }
            None => out.push_str(address),
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// A line of its log is `<time> <level> <message>`.
fn level(line: &str) -> Option<(&str, &str)> {
    let (_, rest) = line.split_once(' ')?;
    let (level, message) = rest.trim_start().split_once(' ')?;
    matches!(level, "DBG" | "INF" | "WRN" | "ERR" | "FTL").then_some((level, message.trim()))
}

fn error_sentence(line: &str) -> Option<String> {
    level(line)
        .filter(|(level, _)| matches!(*level, "ERR" | "FTL"))
        .map(|(_, message)| message.to_owned())
}

fn below_error(line: &str) -> bool {
    level(line).is_some_and(|(level, _)| !matches!(level, "ERR" | "FTL"))
}

/// A port on this machine nobody is using.
pub fn free_address() -> std::io::Result<SocketAddr> {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()
}

/// Starts `program` for the tunnel of `token`, answering on `status`. `dir` is where its
/// settings file goes.
///
/// The token goes in the environment, which only this user and root can read. On the command
/// line, every user of the machine could.
pub fn start(
    program: &Path,
    dir: &Path,
    token: &Secret,
    status: SocketAddr,
) -> Result<Spawned, String> {
    let config = dir.join(CONFIG);
    std::fs::write(&config, "no-autoupdate: true\n")
        .map_err(|e| format!("could not write {}: {e}", config.display()))?;
    let mut command = Command::new(program);
    // Irori may itself have been started with settings for some other tunnel.
    for (name, _) in std::env::vars_os() {
        if name
            .to_str()
            .is_some_and(|name| name.starts_with("TUNNEL_"))
        {
            command.env_remove(name);
        }
    }
    command
        .args(["tunnel", "--no-autoupdate", "--config"])
        .arg(&config)
        .arg("--metrics")
        .arg(status.to_string())
        .arg("run")
        .env("TUNNEL_TOKEN", token.expose());
    child::spawn(command, STYLE)
}

/// What `cloudflared` says of itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub connected: bool,
    /// Where each public address leads, once Cloudflare has said.
    pub routes: Option<Vec<Route>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub hostname: String,
    /// The address on this side it is passed on to, such as `http://localhost:8480`.
    pub service: String,
    /// Whether an https service's certificate is taken as it is.
    pub any_certificate: bool,
    /// What a visitor's path has to match (a regular expression), when not every path does.
    pub path: Option<String>,
}

#[derive(Deserialize)]
struct Ready {
    #[serde(rename = "readyConnections")]
    connections: u32,
}

#[derive(Deserialize)]
struct Versioned {
    /// -1 until Cloudflare has sent the settings.
    version: i64,
    config: Config,
}

#[derive(Deserialize)]
struct Config {
    #[serde(default)]
    ingress: Option<Vec<Rule>>,
}

#[derive(Deserialize)]
struct Rule {
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    service: String,
    #[serde(default, rename = "originRequest")]
    origin: Origin,
}

#[derive(Deserialize, Default)]
struct Origin {
    #[serde(default, rename = "noTLSVerify")]
    any_certificate: bool,
}

fn routes_in(config: Versioned) -> Option<Vec<Route>> {
    (config.version >= 0).then(|| {
        let rules = config.config.ingress.unwrap_or_default();
        rules
            .into_iter()
            // The last rule has no address: it answers for whatever no other does.
            .filter(|rule| !rule.hostname.is_empty())
            .map(|rule| Route {
                hostname: rule.hostname,
                service: rule.service,
                any_certificate: rule.origin.any_certificate,
                path: rule
                    .path
                    .filter(|path| !matches!(path.as_str(), "" | "/" | "^/")),
            })
            .collect()
    })
}

/// Asks the `cloudflared` at `status`. One that doesn't answer isn't connected.
#[derive(Debug, Clone)]
pub struct Asker {
    http: reqwest::Client,
    status: SocketAddr,
}

impl Asker {
    pub fn new(status: SocketAddr) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            // Never through a proxy: it's this machine.
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|e| format!("no HTTP client: {e}"))?;
        Ok(Self { http, status })
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Option<T> {
        let url = format!("http://{}{path}", self.status);
        // `/ready` answers 503 while there is no connection, with the same body.
        let answer = self.http.get(url).send().await.ok()?;
        answer.json().await.ok()
    }

    pub async fn ask(&self) -> Report {
        let connected = self
            .get::<Ready>("/ready")
            .await
            .is_some_and(|ready| ready.connections > 0);
        let routes = match connected {
            true => self.get::<Versioned>("/config").await.and_then(routes_in),
            false => None,
        };
        Report { connected, routes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_log_says_what_went_wrong() {
        let line = "2026-12-24T01:02:03Z ERR Register tunnel error from server side error=\"Unauthorized: Invalid tunnel secret\"";
        let said = error_sentence(line).expect("an error");
        assert!(said.starts_with("Register tunnel error"), "{said}");
        assert!(!below_error(line));
        let line = "2026-12-24T01:02:03Z INF Registered tunnel connection connIndex=0";
        assert_eq!(error_sentence(line), None);
        assert!(below_error(line));
        // Not in its format: a crash.
        assert!(!below_error("panic: runtime error"));
    }

    #[test]
    fn a_webhooks_secret_stays_out_of_the_log() {
        let secret = "0123456789abcdef".repeat(4);
        let line = |address: &str| {
            format!(
                "2026-12-24T01:02:03Z ERR Request failed error=\"stream closed\" dest={address} type=http"
            )
        };
        let before = line(&format!(
            "https://home.example.com/api/webhooks/switchbot/{secret}?a={secret}"
        ));
        let after = line("https://home.example.com/api/webhooks/switchbot/…");
        assert_eq!(without_webhook_secrets(before.clone()), after);
        assert_eq!(
            without_webhook_secrets(format!("{before} {before}")),
            format!("{after} {after}")
        );
        let quoted = format!("Post \"http://localhost:8480/api/webhooks/a/{secret}\": EOF");
        assert_eq!(
            without_webhook_secrets(quoted),
            "Post \"http://localhost:8480/api/webhooks/a/…\": EOF"
        );
        let other = line("https://home.example.com/api/home");
        assert_eq!(without_webhook_secrets(other.clone()), other);
        let bare = "at /api/webhooks/".to_owned();
        assert_eq!(without_webhook_secrets(bare.clone()), bare);
    }

    /// The shape `cloudflared` 2026.12.2 answers `/config` with (`orchestration/orchestrator.go`,
    /// `ingress/rule.go`).
    #[test]
    fn the_routes_are_the_rules_with_an_address() {
        let config = serde_json::json!({
            "version": 3,
            "config": {
                "ingress": [
                    {
                        "hostname": "home.example.com", "path": null,
                        "service": "http://localhost:8480", "Handlers": null,
                        "originRequest": { "noTLSVerify": false, "connectTimeout": 30 }
                    },
                    { "hostname": "", "path": null, "service": "http_status:404",
                      "originRequest": { "noTLSVerify": false } }
                ],
                "warp-routing": {},
                "originRequest": {}
            }
        });
        let routes = routes_in(serde_json::from_value(config).expect("read")).expect("sent");
        assert_eq!(
            routes,
            [Route {
                hostname: "home.example.com".into(),
                service: "http://localhost:8480".into(),
                any_certificate: false,
                path: None,
            }]
        );
        let some = serde_json::json!({ "version": 1, "config": { "ingress": [
            { "hostname": "a.example.com", "path": "^/app", "service": "http://localhost:8480" },
            { "hostname": "b.example.com", "path": "/", "service": "http://localhost:8480" },
        ] } });
        let routes = routes_in(serde_json::from_value(some).expect("read")).expect("sent");
        let paths: Vec<_> = routes.iter().map(|route| route.path.as_deref()).collect();
        assert_eq!(paths, [Some("^/app"), None], "`/` is every path");
        let before = serde_json::json!({ "version": -1, "config": { "ingress": [] } });
        assert_eq!(
            routes_in(serde_json::from_value(before).expect("read")),
            None
        );
    }
}
