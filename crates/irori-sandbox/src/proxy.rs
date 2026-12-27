//! The way to the internet of an extension that declares hosts: an HTTP proxy that only opens
//! tunnels (`CONNECT`), only to those hosts, and never to anything in the home.
//!
//! It listens on a Unix socket of the extension's own, so which hosts are allowed never depends on
//! what the extension says about itself.

use std::collections::BTreeSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use irori_types::NetworkHost;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::task::JoinSet;

/// The most of a request that is read. A tunnel's is a line and a few headers.
const LONGEST_REQUEST: usize = 8 * 1024;
/// How long the extension has to say where it wants to go, and the other end to answer.
const PATIENCE: Duration = Duration::from_secs(15);
/// The most tunnels one extension has open at once.
const MOST_TUNNELS: usize = 256;
/// How many refused hosts are kept to show. An extension can make up as many as it likes.
const MOST_REFUSED: usize = 20;

/// The hosts one extension was refused, for its card.
#[derive(Debug, Clone, Default)]
pub struct Refused(Arc<Mutex<BTreeSet<String>>>);

impl Refused {
    pub fn hosts(&self) -> Vec<String> {
        let hosts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        hosts.iter().cloned().collect()
    }

    /// Whether it is the first time.
    fn add(&self, host: &str) -> bool {
        let mut hosts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        hosts.len() < MOST_REFUSED && hosts.insert(host.to_owned())
    }
}

/// A proxy that works until this is dropped, with every tunnel it opened.
#[derive(Debug)]
pub struct Proxy {
    task: tokio::task::JoinHandle<()>,
    socket: PathBuf,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

impl Proxy {
    /// Listens at `socket` for `extension`, which may reach `allowed`. Hosts it asks for beyond
    /// those are added to `refused`.
    pub fn listen(
        socket: &Path,
        extension: String,
        allowed: Vec<NetworkHost>,
        refused: Refused,
    ) -> io::Result<Self> {
        // One left by an Irori that was killed.
        match std::fs::remove_file(socket) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let listener = UnixListener::bind(socket)?;
        let rules = Arc::new(Rules {
            extension,
            allowed,
            refused,
            home: HomeProxy::from_env(),
        });
        let task = tokio::spawn(async move {
            // Dropped with this task, and every tunnel in it then ends.
            let mut tunnels = JoinSet::new();
            loop {
                tokio::select! {
                    connection = listener.accept(), if tunnels.len() < MOST_TUNNELS => {
                        match connection {
                            Ok((connection, _)) => {
                                tunnels.spawn(serve(connection, rules.clone()));
                            }
                            // Out of open files, say: later is better than never again.
                            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                        }
                    }
                    Some(_) = tunnels.join_next() => {}
                }
            }
        });
        Ok(Self {
            task,
            socket: socket.to_owned(),
        })
    }
}

#[derive(Debug)]
struct Rules {
    extension: String,
    allowed: Vec<NetworkHost>,
    refused: Refused,
    home: Option<HomeProxy>,
}

/// Why no tunnel was opened: a status line for the extension, and the reason in words.
#[derive(Debug, PartialEq, Eq)]
struct No(&'static str, String);

async fn serve(mut extension: UnixStream, rules: Arc<Rules>) {
    let opened = tokio::time::timeout(PATIENCE * 2, open(&mut extension, &rules)).await;
    let opened = opened.unwrap_or_else(|_| {
        Err(No(
            "504 Gateway Timeout",
            "it took too long to connect".to_owned(),
        ))
    });
    match opened {
        Ok((mut there, early)) => {
            if extension
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await
                .is_err()
                || there.write_all(&early).await.is_err()
            {
                return;
            }
            let _ = tokio::io::copy_bidirectional(&mut extension, &mut there).await;
        }
        Err(No(status, why)) => {
            tracing::debug!(extension = %rules.extension, "no connection: {why}");
            let body = format!("Irori: {why}\n");
            let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = extension.write_all(answer.as_bytes()).await;
        }
    }
}

/// Reads the request and connects. Answers with the connection, and what the extension already
/// sent for the other end.
async fn open(extension: &mut UnixStream, rules: &Rules) -> Result<(TcpStream, Vec<u8>), No> {
    let bad = |why: &str| No("400 Bad Request", why.to_owned());
    let (head, early) = read_head(extension)
        .await
        .map_err(|_| bad("the request could not be read"))?;
    let (host, port) = target(&head)?;
    if !rules.allowed.iter().any(|allowed| allows(allowed, &host)) {
        if rules.refused.add(&host) {
            tracing::warn!(
                extension = %rules.extension,
                %host,
                "refused a connection to a host the extension does not declare"
            );
        }
        return Err(No(
            "403 Forbidden",
            format!("the extension does not declare the host {host}"),
        ));
    }
    let unreachable = |e: io::Error| No("502 Bad Gateway", format!("cannot reach {host}: {e}"));
    let found = tokio::net::lookup_host((host.as_str(), port)).await;
    if let Some(home) = rules.home.as_ref().filter(|home| home.is_for(&host)) {
        // The home's own proxy looks the name up again, so this can't promise that both find the
        // same address. In such a home names may not be known here at all.
        if let Ok(found) = found {
            allowed_addresses(&host, found.collect()).await?;
        }
        let there = home.tunnel(&host, port).await.map_err(unreachable)?;
        return Ok((there, early));
    }
    let found = found.map_err(unreachable)?.collect();
    let mut last = None;
    // The very addresses that were checked: looking the name up again could find another.
    for address in allowed_addresses(&host, found).await? {
        match tokio::time::timeout(PATIENCE, TcpStream::connect(address)).await {
            Ok(Ok(there)) => {
                let _ = there.set_nodelay(true);
                return Ok((there, early));
            }
            Ok(Err(error)) => last = Some(error),
            Err(_) => last = Some(io::ErrorKind::TimedOut.into()),
        }
    }
    Err(unreachable(
        last.unwrap_or_else(|| io::ErrorKind::NotFound.into()),
    ))
}

/// Reads up to the empty line, and answers with what is before it and what came after it.
async fn read_head(from: &mut (impl AsyncRead + Unpin)) -> io::Result<(String, Vec<u8>)> {
    let mut read = Vec::new();
    loop {
        if let Some(end) = read.windows(4).position(|four| four == b"\r\n\r\n") {
            let after = read.split_off(end + 4);
            let head = String::from_utf8(read).map_err(|_| io::ErrorKind::InvalidData)?;
            return Ok((head, after));
        }
        if read.len() > LONGEST_REQUEST || from.read_buf(&mut read).await? == 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
}

/// The host and port a `CONNECT` asks for, the host in lower case and without a final dot.
fn target(head: &str) -> Result<(String, u16), No> {
    let mut words = head.lines().next().unwrap_or_default().split(' ');
    if words.next() != Some("CONNECT") {
        return Err(No(
            "405 Method Not Allowed",
            "only https connections are possible".to_owned(),
        ));
    }
    let (host, port) = words
        .next()
        .and_then(|authority| authority.rsplit_once(':'))
        .and_then(|(host, port)| Some((host, port.parse().ok()?)))
        .ok_or_else(|| No("400 Bad Request", "the address has no port".to_owned()))?;
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    Ok((host, port))
}

/// `*.example.com` is every name below `example.com`, and not that name itself.
fn allows(allowed: &NetworkHost, host: &str) -> bool {
    match allowed.as_str().strip_prefix("*.") {
        Some(domain) => host
            .strip_suffix(domain)
            .and_then(|start| start.strip_suffix('.'))
            .is_some_and(|label| !label.is_empty()),
        None => allowed.as_str() == host,
    }
}

/// The addresses to try, or a refusal when any of them is in the home: a name can be made to lead
/// anywhere, by whoever holds its domain.
async fn allowed_addresses(host: &str, found: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, No> {
    let connected = connected_networks();
    for address in &found {
        let ip = address.ip().to_canonical();
        if !is_on_the_internet(ip)
            || connected.iter().any(|network| network.contains(ip))
            || is_this_machine(ip).await
        {
            return Err(No(
                "403 Forbidden",
                format!("{host} leads to {ip}, which is not on the internet"),
            ));
        }
    }
    Ok(found)
}

/// Whether an address is one of the public internet, by what the address is.
fn is_on_the_internet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_documentation()
                || a == 0
                || a >= 240
                // Shared by a provider's customers, and by Tailscale.
                || (a == 100 && (64..128).contains(&b))
                || (a, b, c) == (192, 0, 0)
                || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(ip) => {
            let parts = ip.segments();
            let v4 = |high: u16, low: u16| {
                let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
                is_on_the_internet(Ipv4Addr::new(a, b, c, d).into())
            };
            match parts {
                // An IPv4 address behind NAT64, and 6to4.
                [0x64, 0xff9b, 0, 0, 0, 0, high, low] => v4(high, low),
                [0x2002, high, low, ..] => v4(high, low),
                // Teredo, and the examples in documents.
                [0x2001, 0, ..] | [0x2001, 0xdb8, ..] => false,
                // Everything public is in 2000::/3.
                [first, ..] => first & 0xe000 == 0x2000,
            }
        }
    }
}

/// Whether an address is this machine's: a packet to it leaves from that same address.
async fn is_this_machine(ip: IpAddr) -> bool {
    let any: IpAddr = match ip {
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    // Connecting a UDP socket sends nothing. It only picks the address to send from.
    let Ok(socket) = tokio::net::UdpSocket::bind((any, 0)).await else {
        return false;
    };
    socket.connect((ip, 9)).await.is_ok() && socket.local_addr().is_ok_and(|from| from.ip() == ip)
}

/// A range of addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    start: IpAddr,
    bits: u32,
}

impl Range {
    fn contains(self, ip: IpAddr) -> bool {
        match (self.start, ip) {
            (IpAddr::V4(start), IpAddr::V4(ip)) => {
                (u32::from(start) ^ u32::from(ip)).leading_zeros() >= self.bits
            }
            (IpAddr::V6(start), IpAddr::V6(ip)) => {
                (u128::from(start) ^ u128::from(ip)).leading_zeros() >= self.bits
            }
            _ => false,
        }
    }
}

/// The networks this machine reaches without a router, from the kernel's tables. With IPv6, the
/// devices of a home usually have public addresses, so what an address looks like isn't enough.
fn connected_networks() -> Vec<Range> {
    let read = |file: &str| std::fs::read_to_string(file).unwrap_or_default();
    let mut networks = networks_v4(&read("/proc/net/route"));
    networks.extend(networks_v6(&read("/proc/net/ipv6_route")));
    networks
}

/// `/proc/net/route`: interface, destination, gateway, flags, …, mask (the eighth), in the
/// machine's byte order.
fn networks_v4(table: &str) -> Vec<Range> {
    let line = |line: &str| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let number = |at: usize| u32::from_str_radix(fields.get(at)?, 16).ok();
        let (start, gateway, mask) = (number(1)?, number(2)?, number(7)?);
        // Without a mask it is the way to everything else.
        (gateway == 0 && mask != 0).then(|| Range {
            start: Ipv4Addr::from(start.to_ne_bytes()).into(),
            bits: mask.count_ones(),
        })
    };
    table.lines().skip(1).filter_map(line).collect()
}

/// `/proc/net/ipv6_route`: destination and its length, source and its length, next hop, metric,
/// two counters, flags, interface.
fn networks_v6(table: &str) -> Vec<Range> {
    const REJECT: u32 = 0x0200;
    let line = |line: &str| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let start = u128::from_str_radix(fields.first()?, 16).ok()?;
        let bits = u32::from_str_radix(fields.get(1)?, 16).ok()?;
        let next_hop = u128::from_str_radix(fields.get(4)?, 16).ok()?;
        let flags = u32::from_str_radix(fields.get(8)?, 16).ok()?;
        (next_hop == 0 && bits != 0 && flags & REJECT == 0).then(|| Range {
            start: Ipv6Addr::from(start).into(),
            bits,
        })
    };
    table.lines().filter_map(line).collect()
}

/// The proxy this home reaches the internet through, when there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HomeProxy {
    /// `host:port`.
    address: String,
    /// `user:password`.
    login: Option<String>,
    /// Names it isn't for, as `NO_PROXY` lists them.
    except: Vec<String>,
}

impl HomeProxy {
    fn from_env() -> Option<Self> {
        let first = |names: &[&str]| {
            let mut set = names.iter().filter_map(|name| std::env::var(name).ok());
            set.find(|value| !value.is_empty())
        };
        let proxy = first(&["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"])?;
        let except = first(&["NO_PROXY", "no_proxy"]).unwrap_or_default();
        let read = Self::read(&proxy, &except);
        if read.is_none() {
            tracing::warn!(
                "extensions cannot use this machine's proxy setting: only an http:// proxy is \
                 supported. They connect directly instead"
            );
        }
        read
    }

    fn read(proxy: &str, except: &str) -> Option<Self> {
        let rest = match proxy.split_once("://") {
            Some(("http", rest)) => rest,
            Some(_) => return None,
            None => proxy,
        };
        let rest = rest.split('/').next()?;
        let (login, address) = match rest.rsplit_once('@') {
            Some((login, address)) => (Some(unescape(login)), address),
            None => (None, rest),
        };
        let has_port =
            (address.rsplit_once(':')).is_some_and(|(_, port)| port.parse::<u16>().is_ok());
        Some(Self {
            address: if has_port {
                address.to_owned()
            } else {
                format!("{address}:80")
            },
            login,
            except: except
                .split(',')
                .map(|name| name.trim().trim_start_matches("*.").trim_start_matches('.'))
                .filter(|name| !name.is_empty())
                .map(str::to_ascii_lowercase)
                .collect(),
        })
    }

    fn is_for(&self, host: &str) -> bool {
        !self.except.iter().any(|name| {
            name == "*"
                || host == name
                || (host.strip_suffix(name)).is_some_and(|start| start.ends_with('.'))
        })
    }

    async fn tunnel(&self, host: &str, port: u16) -> io::Result<TcpStream> {
        let mut proxy = TcpStream::connect(&self.address).await?;
        self.ask(&mut proxy, host, port).await?;
        Ok(proxy)
    }

    async fn ask(
        &self,
        proxy: &mut (impl AsyncRead + AsyncWrite + Unpin),
        host: &str,
        port: u16,
    ) -> io::Result<()> {
        let login = self.login.as_ref().map_or_else(String::new, |login| {
            let login = base64::engine::general_purpose::STANDARD.encode(login);
            format!("Proxy-Authorization: Basic {login}\r\n")
        });
        let ask = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n{login}\r\n");
        proxy.write_all(ask.as_bytes()).await?;
        // A byte at a time: what follows the answer belongs to the tunnel.
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n\r\n") {
            if answer.len() > LONGEST_REQUEST {
                return Err(io::ErrorKind::InvalidData.into());
            }
            answer.push(proxy.read_u8().await?);
        }
        let answer = String::from_utf8_lossy(&answer);
        let status = answer.split(' ').nth(1).unwrap_or_default();
        if !status.starts_with('2') {
            return Err(io::Error::other(format!(
                "this home's proxy answered {status}"
            )));
        }
        Ok(())
    }
}

/// `%40` is `@`, in the name and password of an address.
fn unescape(text: &str) -> String {
    let mut out = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((byte, after)) = rest.split_first() {
        let code = (*byte == b'%')
            .then(|| after.get(..2))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        out.push(code.unwrap_or(*byte));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str) -> NetworkHost {
        NetworkHost::try_from(name).expect("a host")
    }

    #[test]
    fn only_a_declared_host_is_allowed() {
        let one = host("api.example.com");
        assert!(allows(&one, "api.example.com"));
        assert!(!allows(&one, "example.com"));
        assert!(!allows(&one, "x.api.example.com"));
        let every = host("*.example.com");
        assert!(allows(&every, "api.example.com"));
        assert!(allows(&every, "a.b.example.com"));
        assert!(!allows(&every, "example.com"));
        assert!(!allows(&every, "badexample.com"));
        assert!(!allows(&every, ".example.com"));
    }

    #[test]
    fn a_request_names_a_host_and_a_port() {
        let read = |line: &str| target(&format!("{line}\r\nHost: other.example\r\n\r\n"));
        assert_eq!(
            read("CONNECT API.Example.com.:443 HTTP/1.1"),
            Ok(("api.example.com".to_owned(), 443))
        );
        assert_eq!(
            read("GET http://example.com/ HTTP/1.1").map_err(|no| no.0),
            Err("405 Method Not Allowed")
        );
        assert!(read("CONNECT example.com HTTP/1.1").is_err());
        assert!(read("CONNECT example.com:99999 HTTP/1.1").is_err());
        assert!(read("").is_err());
    }

    #[test]
    fn addresses_of_a_home_are_not_the_internet() {
        for ip in [
            "10.0.0.1",
            "172.16.3.4",
            "192.168.1.10",
            "127.0.0.1",
            "169.254.1.1",
            "0.0.0.0",
            "100.64.0.1",
            "100.127.255.255",
            "192.0.0.8",
            "198.18.0.1",
            "224.0.0.251",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "ff02::fb",
            "2001:db8::1",
            "64:ff9b::c0a8:10a",
            "2002:c0a8:10a::1",
            "2001:0:1::1",
        ] {
            let ip: IpAddr = ip.parse().expect("an address");
            assert!(!is_on_the_internet(ip), "{ip}");
        }
        for ip in [
            "1.1.1.1",
            "100.63.0.1",
            "172.32.0.1",
            "198.20.0.1",
            "2606:4700::1111",
            "64:ff9b::101:101",
        ] {
            let ip: IpAddr = ip.parse().expect("an address");
            assert!(is_on_the_internet(ip), "{ip}");
        }
    }

    #[test]
    fn a_network_without_a_router_is_the_home() {
        let v6 = "\
20010000000000010000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001 eth0
2a000000000000000000000000000000 20 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000100 00000001 00000000 00000003 eth0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000100 00000001 00000000 00000003 eth0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000001 00000000 00200200 lo
";
        let networks = networks_v6(v6);
        assert_eq!(networks.len(), 1);
        assert!(networks[0].contains("2001:0:0:1::5".parse().expect("an address")));
        assert!(!networks[0].contains("2001:0:0:2::5".parse().expect("an address")));
        assert!(!networks[0].contains("1.1.1.1".parse().expect("an address")));

        let written = |ip: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(ip));
        let line = |to: [u8; 4], by: [u8; 4], mask: [u8; 4]| {
            let (to, by, mask) = (written(to), written(by), written(mask));
            format!("eth0\t{to}\t{by}\t0001\t0\t0\t0\t{mask}\t0\t0\t0\n")
        };
        let v4 = format!(
            "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\n{}{}",
            line([0; 4], [203, 0, 114, 1], [0; 4]),
            line([203, 0, 114, 0], [0; 4], [255, 255, 255, 0]),
        );
        let networks = networks_v4(&v4);
        assert_eq!(networks.len(), 1);
        assert!(networks[0].contains("203.0.114.9".parse().expect("an address")));
        assert!(!networks[0].contains("203.0.115.9".parse().expect("an address")));
    }

    #[tokio::test]
    async fn this_machine_is_recognized() {
        assert!(is_this_machine(Ipv4Addr::LOCALHOST.into()).await);
        assert!(!is_this_machine("1.1.1.1".parse().expect("an address")).await);
    }

    #[test]
    fn the_homes_proxy_is_read() {
        let read = HomeProxy::read(
            "http://me:p%40ss@proxy.example:3128/",
            "localhost,.corp.example",
        )
        .expect("a proxy");
        assert_eq!(read.address, "proxy.example:3128");
        assert_eq!(read.login.as_deref(), Some("me:p@ss"));
        assert!(read.is_for("example.com"));
        assert!(!read.is_for("a.corp.example"));
        assert!(!read.is_for("corp.example"));
        assert!(read.is_for("notcorp.example"));
        assert!(
            !HomeProxy::read("proxy", "*")
                .expect("a proxy")
                .is_for("a.b")
        );
        assert_eq!(
            HomeProxy::read("proxy", "").expect("a proxy").address,
            "proxy:80"
        );
        assert_eq!(HomeProxy::read("socks5://proxy:1080", ""), None);
    }

    #[tokio::test]
    async fn the_homes_proxy_is_asked_for_a_tunnel() {
        let home = HomeProxy::read("http://me:secret@proxy:3128", "").expect("a proxy");
        let (mut here, mut there) = tokio::io::duplex(1024);
        let asked = tokio::spawn(async move {
            let (head, _) = read_head(&mut there).await.expect("a request");
            let answer = b"HTTP/1.1 200 OK\r\nVia: x\r\n\r\nhello";
            there.write_all(answer).await.expect("written");
            head
        });
        home.ask(&mut here, "api.example.com", 443)
            .await
            .expect("a tunnel");
        let mut first = [0; 5];
        here.read_exact(&mut first).await.expect("the tunnel's own");
        assert_eq!(&first, b"hello");
        let head = asked.await.expect("asked");
        assert!(
            head.starts_with("CONNECT api.example.com:443 HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(
            head.contains("Proxy-Authorization: Basic bWU6c2VjcmV0\r\n"),
            "{head}"
        );
    }

    /// Asks a running proxy for `authority`, and answers with the status line.
    async fn ask(socket: &Path, authority: &str) -> String {
        let mut to = UnixStream::connect(socket).await.expect("a proxy");
        let ask = format!("CONNECT {authority} HTTP/1.1\r\n\r\n");
        to.write_all(ask.as_bytes()).await.expect("written");
        let mut answer = String::new();
        to.read_to_string(&mut answer).await.expect("an answer");
        answer.lines().next().unwrap_or_default().to_owned()
    }

    #[tokio::test]
    async fn a_host_that_is_not_declared_is_refused_and_named() {
        let dir = tempfile::tempdir().expect("a folder");
        let socket = dir.path().join("p.sock");
        let refused = Refused::default();
        let allowed = vec![host("api.example.com")];
        let proxy =
            Proxy::listen(&socket, "x".to_owned(), allowed, refused.clone()).expect("a proxy");
        assert_eq!(
            ask(&socket, "other.example.com:443").await,
            "HTTP/1.1 403 Forbidden"
        );
        assert_eq!(
            ask(&socket, "127.0.0.1:8480").await,
            "HTTP/1.1 403 Forbidden"
        );
        assert_eq!(refused.hosts(), ["127.0.0.1", "other.example.com"]);
        drop(proxy);
        assert!(!socket.exists());
    }

    #[tokio::test]
    async fn a_name_that_leads_into_the_home_is_refused() {
        let at = |ip: &str| vec![SocketAddr::new(ip.parse().expect("an address"), 443)];
        for ip in ["192.168.1.10", "::ffff:192.168.1.10", "fd00::1"] {
            let refused = allowed_addresses("api.example.com", at(ip)).await;
            assert_eq!(refused.map_err(|no| no.0), Err("403 Forbidden"), "{ip}");
        }
        assert_eq!(
            allowed_addresses("a.example.com", at("1.1.1.1")).await,
            Ok(at("1.1.1.1"))
        );
    }
}
