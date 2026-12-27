//! The launcher: two short-lived roles of one program, around the extension.
//!
//! 1. **Outside** ([`LAUNCH`]) enters the new namespaces and starts the second role in them.
//! 2. **Inside** ([`INSIDE`]) is the first process of the new process namespace. It builds what the
//!    extension sees, gives up every right it used for that, starts the extension, and forwards its
//!    connections to Irori's proxy.
//!
//! When either ends, by itself or killed, the kernel ends everything inside.

use std::ffi::OsString;

use crate::{CHECK, LAUNCH};

const INSIDE: &str = "sandbox-inside";

/// Whether these arguments (without the program's name) are for [`launcher_main`]. Asked before
/// anything else is done with them, and before the program starts a thread.
pub fn is_launcher(args: &[OsString]) -> bool {
    args.first()
        .is_some_and(|first| [LAUNCH, INSIDE, CHECK].iter().any(|known| first == known))
}

/// Runs as the launcher and answers with the exit code.
#[cfg(not(target_os = "linux"))]
pub fn launcher_main(_args: &[OsString]) -> i32 {
    eprintln!("Irori can limit extensions only on Linux");
    crate::NOT_ISOLATED
}

/// Runs as the launcher and answers with the exit code. `args` are the program's, without its own
/// name. Nothing may have started a thread: a process with several can't enter a user namespace.
#[cfg(target_os = "linux")]
pub fn launcher_main(args: &[OsString]) -> i32 {
    let done = match args {
        [check] if check == CHECK => return 0,
        [role, spec, dashes, program, rest @ ..] if dashes == "--" => {
            linux::Start::read(spec, program, rest).and_then(|start| {
                if role == LAUNCH {
                    linux::outside(&start)
                } else {
                    linux::inside(&start)
                }
            })
        }
        _ => Err("the launcher was started with the wrong arguments".to_owned()),
    };
    done.unwrap_or_else(|why| {
        eprintln!("could not isolate this extension: {why}");
        crate::NOT_ISOLATED
    })
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::{OsStr, OsString};
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::ExitStatusExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus};

    use rustix::process::{Signal, WaitOptions};

    use super::INSIDE;
    use crate::{Network, Spec, sys, view};

    /// What to start, and how.
    pub struct Start<'a> {
        json: &'a OsStr,
        spec: Spec,
        program: &'a OsStr,
        args: &'a [OsString],
    }

    impl<'a> Start<'a> {
        pub fn read(
            json: &'a OsStr,
            program: &'a OsStr,
            args: &'a [OsString],
        ) -> Result<Self, String> {
            let text = json.to_str().ok_or("its settings are not text")?;
            let spec = serde_json::from_str(text).map_err(|e| format!("its settings: {e}"))?;
            Ok(Self {
                json,
                spec,
                program,
                args,
            })
        }
    }

    pub fn outside(start: &Start<'_>) -> Result<i32, String> {
        sys::close_inherited().map_err(|e| format!("closing inherited files: {e}"))?;
        let own_network = !matches!(start.spec.network, Network::Host { .. });
        sys::enter_namespaces(own_network)?;
        let child = Command::new("/proc/self/exe")
            .args([
                OsStr::new(INSIDE),
                start.json,
                OsStr::new("--"),
                start.program,
            ])
            .args(start.args)
            .spawn()
            .map_err(|e| format!("starting inside the new namespaces: {e}"))?;
        // It lives as long as the extension and holds rights over its namespaces.
        crate::hide_this_process().map_err(|e| e.to_string())?;
        sys::drop_rights().map_err(|e| format!("giving up rights: {e}"))?;
        let_go_of_the_pipes()?;
        wait_for(child)
    }

    pub fn inside(start: &Start<'_>) -> Result<i32, String> {
        rustix::process::set_parent_process_death_signal(Some(Signal::KILL))
            .map_err(|e| format!("following the launcher: {e}"))?;
        let here = std::env::current_dir().map_err(|e| format!("its working directory: {e}"))?;
        view::build(&start.spec)?;
        std::env::set_current_dir(&here)
            .map_err(|e| format!("entering {}: {e}", here.display()))?;
        let mut command = Command::new(start.program);
        command.args(start.args);
        let forward = if let Network::Proxy(socket) = &start.spec.network {
            sys::loopback_up().map_err(|e| format!("turning on its loopback interface: {e}"))?;
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .map_err(|e| format!("listening for its connections: {e}"))?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            let proxy = format!("http://127.0.0.1:{port}");
            for name in ["HTTPS_PROXY", "https_proxy"] {
                command.env(name, &proxy);
            }
            Some((listener, socket.clone()))
        } else {
            if matches!(start.spec.network, Network::None) {
                sys::loopback_up()
                    .map_err(|e| format!("turning on its loopback interface: {e}"))?;
            }
            None
        };
        // From here on this process can do no more than the extension. Before the first thread,
        // because these are each thread's own.
        sys::drop_rights().map_err(|e| format!("giving up rights: {e}"))?;
        // It keeps the only way back to Irori's files, through `/proc/<this>/root`.
        crate::hide_this_process().map_err(|e| e.to_string())?;
        if let Network::Host {
            unix_sockets: false,
        } = start.spec.network
        {
            sys::refuse_unix_sockets().map_err(|e| format!("refusing Unix sockets: {e}"))?;
        }
        if let Some((listener, socket)) = forward {
            std::thread::spawn(move || forward_all(&listener, &socket));
        }
        let child = command
            .spawn()
            .map_err(|e| format!("starting {}: {e}", Path::new(start.program).display()))?;
        let_go_of_the_pipes()?;
        wait_for(child)
    }

    /// The extension's stdin and stdout are its conversation with Irori. A copy held open here
    /// would hide that the extension closed its own.
    fn let_go_of_the_pipes() -> Result<(), String> {
        let null = std::fs::File::options()
            .read(true)
            .write(true)
            .open("/dev/null")
            .map_err(|e| format!("opening /dev/null: {e}"))?;
        rustix::stdio::dup2_stdin(&null).map_err(|e| e.to_string())?;
        rustix::stdio::dup2_stdout(&null).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Waits for `child` and answers with its exit code, collecting whatever else ends meanwhile:
    /// the first process of a namespace inherits every process that lost its parent.
    fn wait_for(child: Child) -> Result<i32, String> {
        let id = i32::try_from(child.id()).map_err(|e| e.to_string())?;
        loop {
            match rustix::process::wait(WaitOptions::empty()) {
                Ok(Some((pid, status))) if pid.as_raw_nonzero().get() == id => {
                    let status = ExitStatus::from_raw(status.as_raw());
                    // As a shell says it: 137 for one that was killed.
                    return Ok(status
                        .code()
                        .unwrap_or_else(|| 128 + status.signal().unwrap_or_default()));
                }
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(format!("waiting for it: {e}")),
            }
        }
    }

    fn forward_all(listener: &TcpListener, socket: &PathBuf) {
        for connection in listener.incoming() {
            // A failed one is the extension's to see, as a closed connection.
            let Ok(connection) = connection else { continue };
            let Ok(proxy) = UnixStream::connect(socket) else {
                continue;
            };
            let (Ok(from), Ok(to)) = (connection.try_clone(), proxy.try_clone()) else {
                continue;
            };
            std::thread::spawn(move || {
                copy(from, &to);
                let _ = to.shutdown(Shutdown::Write);
            });
            std::thread::spawn(move || {
                let connection: TcpStream = connection;
                copy(proxy, &connection);
                let _ = connection.shutdown(Shutdown::Write);
            });
        }
    }

    fn copy(mut from: impl Read, mut to: impl Write) {
        let _ = std::io::copy(&mut from, &mut to);
    }
}
