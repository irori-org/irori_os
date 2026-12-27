//! Starts an extension so that it reaches only what its manifest declares
//! (`docs/specs/extension-access.md`).
//!
//! - [`Spec`] says what one extension may see. Irori hands it to a copy of its own binary, the
//!   **launcher** ([`launcher_main`]), which isolates itself with Linux namespaces and then starts
//!   the extension.
//! - [`proxy`] is the only way to the internet for an extension that declares hosts.
//!
//! Only Linux can do this. Everywhere else [`check`] says so, and nothing pretends otherwise.

mod launcher;
pub mod proxy;
#[cfg(target_os = "linux")]
mod sys;
#[cfg(target_os = "linux")]
mod view;

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::Command;

pub use launcher::{is_launcher, launcher_main};

/// The first argument that makes a program run [`launcher_main`].
pub const LAUNCH: &str = "sandbox-run";
/// What the launcher runs to prove that an isolated program starts.
pub const CHECK: &str = "sandbox-check";
/// What the launcher exits with when it could not isolate the extension. The extension was then
/// not started. Its reason is on stderr.
pub const NOT_ISOLATED: i32 = 125;

/// What an isolated extension may see, beside the system's libraries and certificates (read-only),
/// an empty `/tmp` and its own processes. Paths are absolute, and the same inside as outside.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spec {
    /// Files and folders it may read.
    pub read_only: Vec<PathBuf>,
    /// Files and folders it may read and change.
    pub read_write: Vec<PathBuf>,
    /// Device files, and Unix sockets, it may use. One that is not there is left out: a dongle can
    /// be unplugged, and the extension's own error says so better.
    pub nodes: Vec<PathBuf>,
    /// A folder with `resolv.conf` and `hosts`, which `/etc` inside links to. A folder and not the
    /// files: they are replaced when the network changes.
    pub names: Option<PathBuf>,
    pub network: Network,
}

/// The network an isolated extension has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Network {
    /// None at all.
    #[default]
    None,
    /// None of its own. `HTTPS_PROXY` leads to the [`proxy`] at this Unix socket.
    Proxy(PathBuf),
    /// The machine's.
    Host {
        /// Whether it may open Unix sockets. The machine's network comes with its abstract ones,
        /// which hiding files does not hide.
        unix_sockets: bool,
    },
}

/// How to start the launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launcher {
    program: PathBuf,
}

impl Launcher {
    /// The program that is running now, which has to pass its arguments to [`launcher_main`].
    /// Named through `/proc`, so an update that replaces the file on disk changes nothing.
    pub fn this_program() -> Self {
        Self::at(PathBuf::from("/proc/self/exe"))
    }

    pub fn at(program: PathBuf) -> Self {
        Self { program }
    }

    /// The command that starts `program` with `args`, isolated as `spec` says. The caller sets its
    /// environment and its working directory as it would for `program` itself.
    pub fn command(
        &self,
        spec: &Spec,
        program: &std::path::Path,
        args: &[String],
    ) -> Result<Command, String> {
        let spec = serde_json::to_string(spec).map_err(|e| e.to_string())?;
        let mut command = Command::new(&self.program);
        command.args([LAUNCH, &spec, "--"]).arg(program).args(args);
        Ok(command)
    }

    /// Whether an isolated program can start here: the whole setup is done, with each kind of
    /// network, up to a running program. `Err` says why not, as one sentence.
    pub async fn check(&self) -> Result<(), String> {
        if !cfg!(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )) {
            return Err("Irori can limit extensions only on Linux".to_owned());
        }
        let program =
            std::env::current_exe().map_err(|e| format!("could not find Irori's program: {e}"))?;
        self.check_with(&program).await
    }

    /// [`Self::check`], running `program`, which has to pass its arguments to [`launcher_main`].
    pub async fn check_with(&self, program: &std::path::Path) -> Result<(), String> {
        for network in [
            Network::None,
            Network::Host {
                unix_sockets: false,
            },
        ] {
            let spec = Spec {
                read_only: vec![program.to_path_buf()],
                network,
                ..Spec::default()
            };
            let mut command = self.command(&spec, program, &[CHECK.to_owned()])?;
            command
                .env_clear()
                .current_dir("/")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let output = tokio::time::timeout(Duration::from_secs(10), command.output())
                .await
                .map_err(|_| "an isolated program did not start within 10 seconds".to_owned())?
                .map_err(|e| format!("could not start the launcher: {e}"))?;
            if !output.status.success() {
                let said = String::from_utf8_lossy(&output.stderr);
                let said = said.lines().last().unwrap_or_default().trim();
                return Err(if said.is_empty() {
                    format!("an isolated program did not run: {}", output.status)
                } else {
                    said.to_owned()
                });
            }
        }
        Ok(())
    }
}

/// Makes this process unreadable to other programs of the same user: its memory and environment,
/// and the way to its files through `/proc`. A no-op where there is no such setting.
pub fn hide_this_process() -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)?;
    Ok(())
}
