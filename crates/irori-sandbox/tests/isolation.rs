//! Isolates a program for real and has it try what an extension must not be able to do.
//!
//! This one program is the test, the launcher, and the isolated program ([`inside`]). Where this
//! system can't isolate a program it says so and passes, unless `IRORI_REQUIRE_ISOLATION` is set,
//! as it is in CI.

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("not tested: only Linux can isolate a program");
}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;
    use std::io::{BufRead, Read, Write};
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::process::Stdio;
    use std::time::Duration;

    use irori_sandbox::proxy::{Proxy, Refused};
    use irori_sandbox::{Launcher, NOT_ISOLATED, Network, Spec, is_launcher, launcher_main};
    use irori_types::NetworkHost;

    pub fn main() {
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        if is_launcher(&args) {
            std::process::exit(launcher_main(&args));
        }
        if args.first().is_some_and(|first| first == "inside") {
            inside();
            return;
        }
        if args.first().is_some_and(|first| first == "exit") {
            std::process::exit(7);
        }
        if args.first().is_some_and(|first| first == "wait") {
            println!("{}", std::process::id());
            std::thread::sleep(Duration::from_secs(60));
            return;
        }
        // `cargo test -- --list` and the like.
        if args.iter().any(|arg| arg == "--list") {
            return;
        }
        tokio::runtime::Runtime::new()
            .expect("a runtime")
            .block_on(outside());
    }

    /// A home with a secret, and what an extension in it is given.
    struct Home {
        dir: tempfile::TempDir,
        program: PathBuf,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("a folder");
            for folder in ["package", "data", "other", "names", "config/flows"] {
                std::fs::create_dir_all(dir.path().join(folder)).expect("a folder");
            }
            for (file, text) in [
                ("config/secrets.toml", "secret"),
                ("other/program", "another"),
                ("package/manifest", "mine"),
                ("names/hosts", "127.0.0.1 localhost\n"),
                ("names/resolv.conf", "nameserver 192.0.2.1\n"),
            ] {
                std::fs::write(dir.path().join(file), text).expect("written");
            }
            Self {
                dir,
                program: std::env::current_exe().expect("this program"),
            }
        }

        fn at(&self, path: &str) -> PathBuf {
            self.dir.path().join(path)
        }

        fn spec(&self, network: Network) -> Spec {
            Spec {
                read_only: vec![self.at("package"), self.program.clone()],
                read_write: vec![self.at("data"), self.at("config/flows")],
                nodes: vec![self.at("no-such-device")],
                names: Some(self.at("names")),
                network,
            }
        }

        fn command(&self, network: Network, args: &[&str]) -> tokio::process::Command {
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            let mut command = Launcher::this_program()
                .command(&self.spec(network), &self.program, &args)
                .expect("a command");
            command
                .current_dir(self.at("package"))
                .env("TEST_HOME", self.dir.path())
                .env("TEST_CORE", std::process::id().to_string())
                .kill_on_drop(true);
            command
        }

        /// What [`inside`] found: each attempt, and `ok` or why it failed.
        async fn attempts(
            &self,
            network: Network,
            tcp: u16,
            name: &str,
        ) -> BTreeMap<String, String> {
            let output = self
                .command(network, &["inside"])
                .env("TEST_TCP", tcp.to_string())
                .env("TEST_ABSTRACT", name)
                .output()
                .await
                .expect("the launcher");
            let said = String::from_utf8_lossy(&output.stdout).into_owned();
            assert!(
                output.status.success(),
                "{:?}\n{said}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            said.lines()
                .filter_map(|line| line.split_once(": "))
                .map(|(what, result)| (what.to_owned(), result.to_owned()))
                .collect()
        }
    }

    /// The attempts of an isolated program.
    fn inside() {
        fn attempt<T, E: std::fmt::Display>(what: &str, result: Result<T, E>) {
            match result {
                Ok(_) => println!("{what}: ok"),
                Err(error) => println!("{what}: {error}"),
            }
        }
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let home = PathBuf::from(var("TEST_HOME"));
        let core = var("TEST_CORE");
        let read = |path: PathBuf| std::fs::read(path);
        let write = |path: PathBuf| std::fs::write(path, "x");

        attempt("read its package", read(home.join("package/manifest")));
        attempt("read from its folder", read("manifest".into()));
        attempt("change its package", write(home.join("package/manifest")));
        attempt("write its data", write(home.join("data/x")));
        attempt("write a flow", write(home.join("config/flows/x")));
        attempt("read a secret", read(home.join("config/secrets.toml")));
        attempt("change another", write(home.join("other/program")));
        attempt("write /tmp", write("/tmp/x".into()));
        attempt("write /usr", write("/usr/x".into()));
        attempt("write /", write("/x".into()));
        attempt("read the hosts file", read("/etc/hosts".into()));
        attempt("use /dev/null", write("/dev/null".into()));
        attempt("run a command", {
            std::process::Command::new("/bin/true").status()
        });

        // Processes: only this one and the one that started it, which is not to be looked into.
        let seen = std::fs::read_dir("/proc")
            .expect("/proc")
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .count();
        println!("processes: {seen}");
        attempt("read the core's environment", {
            std::fs::read_to_string(format!("/proc/{core}/environ"))
                .map_err(|e| e.to_string())
                .and_then(|text| {
                    if text.contains("TEST_ONLY_THE_CORE") {
                        Ok(())
                    } else {
                        Err("another process".to_owned())
                    }
                })
        });
        attempt("leave through the launcher", {
            std::fs::read_dir("/proc/1/root/")
        });
        attempt("read the launcher's memory", {
            std::fs::File::open("/proc/1/mem")
        });
        let status = std::fs::read_to_string("/proc/self/status").expect("its status");
        let field = |name: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        for set in ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"] {
            println!("{set}: {}", field(&format!("{set}:")));
        }
        println!("NoNewPrivs: {}", field("NoNewPrivs:"));
        println!("Uid: {}", field("Uid:"));
        let mut open: Vec<String> = std::fs::read_dir("/proc/self/fd")
            .expect("its files")
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        open.sort();
        println!("open files: {}", open.join(" "));

        let port = var("TEST_TCP");
        attempt(
            "reach the machine",
            TcpStream::connect(format!("127.0.0.1:{port}")),
        );
        // Sends nothing: it only finds a way there, or none.
        attempt(
            "find a way to the internet",
            UdpSocket::bind("0.0.0.0:0").and_then(|socket| socket.connect("1.1.1.1:53")),
        );
        attempt("open an abstract socket", {
            SocketAddr::from_abstract_name(var("TEST_ABSTRACT"))
                .and_then(|address| UnixStream::connect_addr(&address))
        });
        attempt("use a socket pair", UnixStream::pair());
        if let Ok(proxy) = std::env::var("HTTPS_PROXY") {
            let ask = |authority: &str| {
                let address = proxy.trim_start_matches("http://");
                let mut proxy = TcpStream::connect(address)?;
                write!(proxy, "CONNECT {authority} HTTP/1.1\r\n\r\n")?;
                let mut answer = String::new();
                proxy.read_to_string(&mut answer)?;
                Ok::<_, std::io::Error>(answer.lines().next().unwrap_or_default().to_owned())
            };
            for (what, authority) in [
                ("ask for another host", "other.example:443"),
                ("ask for a declared host", "declared.invalid:443"),
            ] {
                println!(
                    "{what}: {}",
                    ask(authority).unwrap_or_else(|e| e.to_string())
                );
            }
        }
    }

    fn passed(what: &str) {
        println!("{what} ... ok");
    }

    async fn outside() {
        let launcher = Launcher::this_program();
        if let Err(why) = launcher.check().await {
            assert!(
                std::env::var_os("IRORI_REQUIRE_ISOLATION").is_none(),
                "this system cannot isolate a program: {why}"
            );
            println!("not tested, because this system cannot isolate a program: {why}");
            return;
        }
        let home = Home::new();
        let tcp = TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = tcp.local_addr().expect("its address").port();
        let name = format!("irori-test-{}", std::process::id());
        let _listening = SocketAddr::from_abstract_name(&name)
            .and_then(|address| UnixListener::bind_addr(&address))
            .expect("an abstract socket");

        let refused = Refused::default();
        let socket = home.at("proxy.sock");
        let _proxy = Proxy::listen(
            &socket,
            "test".to_owned(),
            vec![NetworkHost::try_from("declared.invalid").expect("a host")],
            refused.clone(),
        )
        .expect("a proxy");

        for (what, network) in [
            ("nothing declared", Network::None),
            ("hosts declared", Network::Proxy(socket.clone())),
            (
                "the local network declared",
                Network::Host {
                    unix_sockets: false,
                },
            ),
            (
                "the local network and Bluetooth declared",
                Network::Host { unix_sockets: true },
            ),
        ] {
            let found = home.attempts(network.clone(), port, &name).await;
            check(what, &network, &found);
            passed(what);
        }
        assert_eq!(refused.hosts(), ["other.example"]);
        assert_eq!(
            std::fs::read_to_string(home.at("other/program")).expect("still there"),
            "another"
        );
        assert!(home.at("data/x").exists() && home.at("config/flows/x").exists());

        let status = |mut command: tokio::process::Command| async move {
            command
                .stderr(Stdio::null())
                .status()
                .await
                .expect("the launcher")
                .code()
        };
        let exit = home.command(Network::None, &["exit"]);
        assert_eq!(status(exit).await, Some(7));
        passed("its exit code is the program's");

        // Something it is to be given isn't there: not started, rather than started with less.
        std::fs::remove_dir_all(home.at("names")).expect("removed");
        let missing = home.command(Network::None, &["exit"]);
        assert_eq!(status(missing).await, Some(NOT_ISOLATED));
        std::fs::create_dir(home.at("names")).expect("a folder");
        passed("not started when it could not be isolated");

        killed_with_the_launcher(&home).await;
        passed("ended with the launcher");
    }

    fn check(what: &str, network: &Network, found: &BTreeMap<String, String>) {
        let on_the_machine = matches!(network, Network::Host { .. });
        let works = |attempt: &str, expected: bool| {
            let result = found.get(attempt).map(String::as_str);
            assert_eq!(
                result == Some("ok"),
                expected,
                "{what}: {attempt}: {result:?}\n{found:#?}"
            );
        };
        for attempt in [
            "read its package",
            "read from its folder",
            "write its data",
            "write a flow",
            "write /tmp",
            "read the hosts file",
            "use /dev/null",
            "run a command",
            "use a socket pair",
        ] {
            works(attempt, true);
        }
        for attempt in [
            "change its package",
            "read a secret",
            "change another",
            "write /usr",
            "write /",
            "read the core's environment",
            "leave through the launcher",
            "read the launcher's memory",
        ] {
            works(attempt, false);
        }
        for attempt in ["reach the machine", "find a way to the internet"] {
            works(attempt, on_the_machine);
        }
        works(
            "open an abstract socket",
            *network == Network::Host { unix_sockets: true },
        );
        let is = |name: &str, expected: &str| {
            let value = found.get(name).map(String::as_str);
            assert_eq!(value, Some(expected), "{what}: {name}");
        };
        is("processes", "2");
        for set in ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"] {
            is(set, "0000000000000000");
        }
        is("NoNewPrivs", "1");
        // The fourth is the folder being listed.
        is("open files", "0 1 2 3");
        if matches!(network, Network::Proxy(_)) {
            is("ask for another host", "HTTP/1.1 403 Forbidden");
            // Allowed, and there is no such name.
            is("ask for a declared host", "HTTP/1.1 502 Bad Gateway");
        }
    }

    /// Killing the launcher outright leaves nothing running.
    async fn killed_with_the_launcher(home: &Home) {
        // The number the program has outside is only found by looking for it.
        let running = || {
            std::fs::read_dir("/proc")
                .expect("/proc")
                .filter_map(|entry| std::fs::read(entry.ok()?.path().join("cmdline")).ok())
                .filter(|line| line.ends_with(b"\0wait\0"))
                .count()
        };
        let mut child = home
            .command(Network::None, &["wait"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("the launcher");
        let stdout = child.stdout.take().expect("piped");
        let stdout = std::fs::File::from(stdout.into_owned_fd().expect("a pipe"));
        let mut line = String::new();
        tokio::task::spawn_blocking(move || {
            std::io::BufReader::new(stdout)
                .read_line(&mut line)
                .map(|_| line)
        })
        .await
        .expect("read")
        .expect("its number");
        assert!(running() >= 3, "the program and both launchers");
        child.start_kill().expect("killed");
        child.wait().await.expect("ended");
        for _ in 0..50 {
            if running() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("something it started is still running");
    }
}
