//! Installs `@mega-yfue/eufy-sdk` beside a managed Node.js, through `irori-node-runtime`, and
//! runs the bridge script with it.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use irori_node_runtime::child::{self, LogStyle, Spawned};
use irori_node_runtime::install::{self, Lock, Package};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::process::Command;

use crate::link::{self, Link};

/// The version the bridge was written against. The library is young and changes often, so there
/// is no setting for another one: a new version comes with a new version of this extension. Its
/// lockfile is in `npm/`.
const VERSION: &str = "0.7.0";

const SDK: Package = Package {
    name: "@mega-yfue/eufy-sdk",
    title: "Eufy library (eufy-sdk)",
    dir: "eufy",
    project: "irori-eufy",
    entry: "package.json",
    allow_builds: &[],
    decline_builds: &[],
    lock: Lock {
        version: VERSION,
        manifest: include_str!("../npm/package.json"),
        workspace: include_str!("../npm/pnpm-workspace.yaml"),
        lockfile: include_str!("../npm/pnpm-lock.yaml"),
    },
};

const BRIDGE: &str = include_str!("../bridge/bridge.mjs");

const STYLE: LogStyle = LogStyle {
    name: "eufy-sdk",
    error: |_| None,
    // A stack frame, and the version Node prints last when it crashes, are not the reason.
    ordinary: |line| {
        let line = line.trim_start();
        line.is_empty() || line.starts_with("at ") || line.starts_with("Node.js v")
    },
    // The script keeps the account and the session out of what it writes.
    clean: std::convert::identity,
};

pub async fn ensure() -> Result<(), String> {
    install::ensure_node().await?;
    SDK.ensure(Some(VERSION)).await
}

/// How long the script has to stop its streams and close its connections.
const SHUTDOWN: Duration = Duration::from_secs(3);

/// The running script, and the connection to it.
#[derive(Debug)]
pub struct Bridge {
    pub link: Link,
    pub spawned: Spawned,
    /// Held open: the script exits when it closes.
    _input: tokio::process::ChildStdin,
}

/// Starts the script with the managed Node.js.
pub async fn start() -> Result<Bridge, String> {
    start_in(&install::node_binary(), Path::new(SDK.dir)).await
}

/// Starts it with `node`, from `dir`: Node.js looks for the library beside the script.
pub async fn start_in(node: &Path, dir: &Path) -> Result<Bridge, String> {
    let script: PathBuf = dir.join("bridge.mjs");
    let script = std::path::absolute(&script).unwrap_or(script);
    tokio::fs::write(&script, BRIDGE)
        .await
        .map_err(|e| format!("could not write {}: {e}", script.display()))?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("could not listen for the Eufy library: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = crate::random_hex()?;

    let mut command = Command::new(node);
    command.arg(&script).stdin(Stdio::piped());
    let mut spawned = child::spawn(command, STYLE)?;
    let mut input = spawned
        .child
        .stdin
        .take()
        .ok_or("the Eufy library has no standard input")?;
    let greeting = format!("{}\n", serde_json::json!({ "port": port, "token": token }));
    // One that has already exited says why below.
    let _ = input.write_all(greeting.as_bytes()).await;
    let _ = input.flush().await;

    let accepted = tokio::select! {
        accepted = link::accept(listener, &token) => accepted,
        status = spawned.child.wait() => {
            let status = status.map_or_else(|e| e.to_string(), |status| status.to_string());
            Err(format!("the Eufy library stopped ({status})"))
        }
    };
    match accepted {
        Ok(link) => Ok(Bridge {
            link,
            spawned,
            _input: input,
        }),
        Err(why) => {
            let _ = spawned.child.kill().await;
            Err(match spawned.drain_logs().await {
                Some(said) => format!("{why}: {said}"),
                None => why,
            })
        }
    }
}

/// Closes the connection, which makes the script stop every stream and exit, and waits for it.
/// Returns the last error it logged.
pub async fn stop(bridge: Bridge) -> Option<String> {
    let Bridge {
        link,
        mut spawned,
        _input: input,
    } = bridge;
    drop(link);
    drop(input);
    if tokio::time::timeout(SHUTDOWN, spawned.child.wait())
        .await
        .is_err()
    {
        let _ = spawned.child.kill().await;
    }
    spawned.drain_logs().await
}

/// The process without its connection, for a test that hands the connection over.
#[cfg(test)]
#[derive(Debug)]
pub struct Process {
    spawned: Spawned,
    _input: tokio::process::ChildStdin,
}

#[cfg(test)]
impl Bridge {
    pub fn split(self) -> (Link, Process) {
        let Self {
            link,
            spawned,
            _input,
        } = self;
        (link, Process { spawned, _input })
    }
}

#[cfg(test)]
impl Process {
    /// Waits for it to exit by itself.
    pub async fn exited(mut self) {
        let status = tokio::time::timeout(Duration::from_secs(5), self.spawned.child.wait())
            .await
            .expect("it exits when its connection closes")
            .expect("a status");
        assert!(status.success(), "{status}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lockfile_is_for_the_default_version() {
        assert_eq!(SDK.check_lock(), Ok(()));
    }
}
