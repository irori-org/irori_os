//! The protocol against a stand-in for `cloudflared`: a shell script that writes down how it was
//! started, and a small server here that answers `/ready` and `/config` in its place. Nothing
//! reaches Cloudflare.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use irori_cloud::Secret;
use irori_protocol::host;
use irori_protocol::{Health, ProtocolError};
use irori_types::State;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::settings::made_up_token;
use crate::{Run, drive};

const IRORI: &str = "http://127.0.0.1:8480";

/// What the stand-in answers: how many connections, and the tunnel's settings.
pub(crate) type Answers = Arc<Mutex<(u32, Value)>>;

pub(crate) fn leads_to(service: &str) -> Value {
    json!({ "version": 1, "config": { "ingress": [
        { "hostname": "home.example.com", "path": null, "service": service,
          "originRequest": { "noTLSVerify": false } },
        { "hostname": "", "path": null, "service": "http_status:404", "originRequest": {} },
    ] } })
}

pub(crate) async fn answer(answers: Answers) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut asked = vec![0; 4096];
            let n = stream.read(&mut asked).await.unwrap_or(0);
            let asked = String::from_utf8_lossy(&asked[..n]).into_owned();
            let (connections, config) = answers.lock().expect("answers").clone();
            let (status, body) = if asked.starts_with("GET /ready ") {
                let status = if connections > 0 { "200 OK" } else { "503 No" };
                (
                    status,
                    json!({ "status": 0, "readyConnections": connections }),
                )
            } else {
                ("200 OK", config)
            };
            let body = body.to_string();
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
        }
    });
    address
}

struct World {
    dir: tempfile::TempDir,
    answers: Answers,
    health: Arc<Mutex<Vec<Health>>>,
    reports: host::Reports,
    seen: std::collections::BTreeMap<String, Option<State>>,
    stop: tokio::sync::watch::Sender<bool>,
    /// Kept: closing them tells the extension to stop.
    _calls: tokio::sync::mpsc::Sender<irori_protocol::IncomingCall>,
    _actions: tokio::sync::mpsc::Sender<irori_protocol::IncomingAction>,
    drive: tokio::task::JoinHandle<Result<(), ProtocolError>>,
}

impl World {
    /// Runs the extension with `script` as `cloudflared`.
    async fn new(script: &str) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("a temp dir");
        let program = dir.path().join("cloudflared");
        std::fs::write(
            &program,
            format!("#!/bin/sh\ncd '{}'\n{script}", dir.path().display()),
        )
        .expect("the script");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("executable");
        let answers: Answers = Arc::new(Mutex::new((0, Value::Null)));
        let run = Run {
            program,
            dir: dir.path().to_path_buf(),
            status: answer(Arc::clone(&answers)).await,
            irori: IRORI.into(),
            ask_every: Duration::from_millis(20),
        };
        let (ctx, host) = host::connect();
        let health = Arc::new(Mutex::new(Vec::new()));
        let heard = Arc::clone(&health);
        let mut ops = host.ops;
        tokio::spawn(async move {
            while let Some(op) = ops.recv().await {
                if let host::Op::SetHealth(now) = op {
                    heard.lock().expect("health").push(now);
                }
            }
        });
        let token = Secret::from(made_up_token());
        Self {
            dir,
            answers,
            health,
            reports: host.reports,
            seen: Default::default(),
            stop: host.stop,
            _calls: host.calls,
            _actions: host.actions,
            drive: tokio::spawn(async move { drive(run, &token, ctx).await }),
        }
    }

    fn say(&self, connections: u32, config: Value) {
        *self.answers.lock().expect("answers") = (connections, config);
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
    }

    fn health(&self) -> Option<Health> {
        self.health.lock().expect("health").last().cloned()
    }

    /// The two entities as last reported: connected, and the public address.
    fn entities(&mut self) -> (Option<bool>, Option<String>) {
        for report in self.reports.drain() {
            self.seen.insert(report.unique_id.to_string(), report.state);
        }
        let connected = match self.seen.get("tunnel-connected") {
            Some(Some(State::BinarySensor(state))) => Some(state.on),
            _ => None,
        };
        let address = match self.seen.get("tunnel-address") {
            Some(Some(State::Sensor(state))) => Some(match &state.value {
                irori_types::SensorValue::Text(text) => text.clone(),
                other => panic!("not text: {other:?}"),
            }),
            _ => None,
        };
        (connected, address)
    }

    async fn until(&mut self, what: &str, check: impl Fn(&mut Self) -> bool) {
        for _ in 0..500 {
            if check(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "timed out waiting for {what}: {:?} {:?}",
            self.health(),
            self.entities()
        );
    }
}

/// Writes down its pid, arguments and token, then stays.
const STAYS: &str =
    "echo $$ > pid; echo \"$@\" > args; echo \"$TUNNEL_TOKEN\" > token\nexec sleep 1000\n";

fn alive(pid: &str) -> bool {
    std::process::Command::new("ps")
        .args(["-p", pid.trim()])
        .output()
        .is_ok_and(|output| output.status.success())
}

#[tokio::test]
async fn it_says_when_it_is_connected_and_where() {
    let mut world = World::new(STAYS).await;
    world
        .until("the start", |world| world.entities().0 == Some(false))
        .await;
    assert!(matches!(world.health(), Some(Health::Degraded(why)) if why.contains("Connecting")));

    // Connected, before Cloudflare has sent the tunnel's settings.
    world.say(4, json!({ "version": -1, "config": { "ingress": [] } }));
    world
        .until("connected", |world| world.entities() == (Some(true), None))
        .await;
    world.say(4, leads_to("http://localhost:8480"));
    let address = Some("https://home.example.com".to_owned());
    world
        .until("the address", |world| {
            world.entities() == (Some(true), address.clone())
        })
        .await;
    assert_eq!(world.health(), Some(Health::Running));

    world.say(4, leads_to("http://localhost:8123"));
    world
        .until("what is wrong", |world| {
            matches!(world.health(), Some(Health::Degraded(why)) if why.contains("http://localhost:8123"))
        })
        .await;
    assert_eq!(world.entities(), (Some(true), None));

    world.say(0, Value::Null);
    world
        .until("the loss", |world| world.entities() == (Some(false), None))
        .await;
    assert!(
        !world.drive.is_finished(),
        "cloudflared connects again by itself"
    );
}

#[tokio::test]
async fn the_token_is_kept_off_the_command_line_and_stopping_ends_the_program() {
    let mut world = World::new(STAYS).await;
    world
        .until("the program", |world| !world.file("token").is_empty())
        .await;
    let args = world.file("args");
    assert_eq!(world.file("token").trim(), made_up_token());
    assert!(!args.contains(&made_up_token()), "{args}");
    assert!(args.contains("--no-autoupdate"), "{args}");
    assert!(args.contains("--metrics 127.0.0.1:"), "{args}");
    assert!(args.trim().ends_with(" run"), "{args}");
    // Its own settings file, not one of the machine's.
    let config = world.dir.path().join("cloudflared.yml");
    assert!(
        args.contains(&format!("--config {}", config.display())),
        "{args}"
    );
    assert!(Path::new(&config).is_file());

    let pid = world.file("pid");
    assert!(alive(&pid));
    world.stop.send(true).expect("still running");
    let ended = tokio::time::timeout(Duration::from_secs(5), &mut world.drive)
        .await
        .expect("stops in time")
        .expect("no panic");
    assert!(ended.is_ok(), "{ended:?}");
    assert!(!alive(&pid), "the way in is closed when it says it stopped");
}

#[tokio::test]
async fn why_the_program_stopped_is_the_reason_shown() {
    let world = World::new(
        "echo '2026-12-24T01:02:03Z INF Starting tunnel' >&2\n\
         echo '2026-12-24T01:02:04Z ERR Unauthorized: Invalid tunnel secret' >&2\nexit 1\n",
    )
    .await;
    let ended = tokio::time::timeout(Duration::from_secs(5), world.drive)
        .await
        .expect("ends")
        .expect("no panic")
        .expect_err("a failure");
    let said = ended.to_string();
    assert!(
        said.contains("Unauthorized: Invalid tunnel secret"),
        "{said}"
    );
}
