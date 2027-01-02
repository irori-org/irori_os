//! Serving over https, and both https and http on one port (`docs/specs/config.md` §3.5).
//!
//! A home that asks who is there sends a password and then a cookie with every request. On
//! plain http anything on the same network can read both. Over https they travel encrypted.
//!
//! Irori answers both on the same port, told apart by the first byte a client sends. Browsers go
//! on using the address they know, without a warning about a certificate. The Android app uses
//! https, and knows the certificate by its fingerprint. With `--tls` only https is answered.
//!
//! The certificate is `tls/cert.pem` and `tls/key.pem` in the data directory. If they aren't
//! there, Irori makes its own the first time and keeps it. A certificate a home makes for
//! itself is one no browser has heard of, so the browser warns once and asks to be told it's
//! fine; what travels is encrypted all the same. A certificate from somewhere a browser does
//! trust (a private CA, a DNS-validated one) is put in the same two files and used as it is.
//!
//! The handshake is done off the accept loop, each connection in its own task with a time
//! limit, so one client that opens a connection and says nothing can't hold up the rest.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::server::TlsStream;
use tokio_util::either::Either;

/// How long a client has to finish saying hello.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// How many finished handshakes may wait for the server to take them.
const WAITING: usize = 64;

/// Where the certificate and its key are kept.
pub fn files(data: &Path) -> (PathBuf, PathBuf) {
    let dir = data.join("tls");
    (dir.join("cert.pem"), dir.join("key.pem"))
}

/// The names a certificate Irori makes for itself is good for: this machine by the names and
/// addresses it is usually reached by.
fn names(bind: SocketAddr) -> Vec<String> {
    let mut names = vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ];
    if !bind.ip().is_unspecified() && !bind.ip().is_loopback() {
        names.push(bind.ip().to_string());
    }
    names.extend(host_names(sysinfo::System::host_name().as_deref()));
    names.dedup();
    names
}

/// The machine's own name as a certificate can carry it: bare, and as mDNS announces it.
/// Nothing, for a name a certificate can't hold. A certificate's names are plain ASCII letters,
/// digits and hyphens, and a machine called "Büro" or "Nico's Mac" isn't one; leaving the name
/// out still makes a certificate that is good for `localhost` and the machine's address, where
/// keeping it would make none at all.
fn host_names(host: Option<&str>) -> Vec<String> {
    let Some(host) = host.map(str::trim).filter(|host| !host.is_empty()) else {
        return Vec::new();
    };
    let label = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if host.len() > 253 || !host.split('.').all(label) {
        return Vec::new();
    }
    let mut names = Vec::new();
    if !host.contains('.') {
        names.push(format!("{host}.local"));
    }
    names.push(host.to_owned());
    names
}

/// Makes a certificate and its key, and writes both. The key is readable by Irori's own user
/// and nobody else, set before a byte of it is written.
fn make(cert_path: &Path, key_path: &Path, bind: SocketAddr) -> anyhow::Result<()> {
    let made = rcgen::generate_simple_self_signed(names(bind))
        .context("could not create a certificate for this machine")?;
    if let Some(dir) = cert_path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("could not make {}", dir.display()))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    {
        use std::io::Write as _;
        let mut key = options
            .open(key_path)
            .with_context(|| format!("could not write {}", key_path.display()))?;
        key.write_all(made.key_pair.serialize_pem().as_bytes())?;
    }
    std::fs::write(cert_path, made.cert.pem())
        .with_context(|| format!("could not write {}", cert_path.display()))?;
    Ok(())
}

/// Reads the certificate and key, making them first if there are none.
pub fn config(data: &Path, bind: SocketAddr) -> anyhow::Result<Arc<ServerConfig>> {
    let (cert_path, key_path) = files(data);
    if !cert_path.exists() && !key_path.exists() {
        make(&cert_path, &key_path, bind)?;
        tracing::info!(
            cert = %cert_path.display(),
            "made a certificate for this machine; a browser that opens the https address will \
             ask about it once, because nobody but this home has vouched for it"
        );
    }
    let read = |path: &Path| {
        std::fs::read(path).with_context(|| format!("could not read {}", path.display()))
    };
    let certs: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut read(&cert_path)?.as_slice())
            .collect::<Result<_, _>>()
            .with_context(|| format!("{} is not a PEM certificate", cert_path.display()))?;
    anyhow::ensure!(
        !certs.is_empty(),
        "{} holds no certificate",
        cert_path.display()
    );
    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut read(&key_path)?.as_slice())
        .with_context(|| format!("{} is not a PEM key", key_path.display()))?
        .with_context(|| format!("{} holds no key", key_path.display()))?;
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("this build's TLS has no protocol versions to offer")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("the certificate and the key do not match")?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// The SHA-256 fingerprint of the certificate in the data directory, written as
/// `openssl x509 -fingerprint -sha256` writes it. The Android app knows the home by it.
pub fn fingerprint(data: &Path) -> anyhow::Result<String> {
    use sha2::Digest as _;
    let (path, _) = files(data);
    let pem = std::fs::read(&path).with_context(|| format!("could not read {}", path.display()))?;
    let cert = rustls_pemfile::certs(&mut pem.as_slice())
        .next()
        .with_context(|| format!("{} holds no certificate", path.display()))??;
    let bytes: Vec<String> = sha2::Sha256::digest(&cert)
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    Ok(bytes.join(":"))
}

/// What answers on the port.
#[derive(Clone)]
pub enum Speaks {
    /// Plain http only: there is no certificate to use.
    Http,
    /// Https only (`--tls`).
    Https(Arc<ServerConfig>),
    /// Whichever the client starts with.
    Both(Arc<ServerConfig>),
}

/// A connection ready for requests: a plain one, or one whose handshake is done.
type Ready = Either<TcpStream, TlsStream<TcpStream>>;

/// The first byte of a TLS handshake. No http request starts with it.
const TLS_HELLO: u8 = 0x16;

/// Irori's listener, whose connections arrive ready for requests.
#[derive(Debug)]
pub struct Listener {
    ready: mpsc::Receiver<(Ready, SocketAddr)>,
    local: SocketAddr,
}

impl Listener {
    pub fn new(listener: TcpListener, speaks: Speaks) -> std::io::Result<Self> {
        let local = listener.local_addr()?;
        let (tx, ready) = mpsc::channel(WAITING);
        tokio::spawn(async move {
            loop {
                let (stream, from) = match listener.accept().await {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        // Out of file descriptors, most likely: wait rather than spin.
                        tracing::warn!(%error, "could not accept a connection");
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        continue;
                    }
                };
                if tx.is_closed() {
                    return;
                }
                let (speaks, done) = (speaks.clone(), tx.clone());
                tokio::spawn(async move {
                    if let Some(stream) = greet(stream, speaks).await {
                        let _ = done.send((stream, from)).await;
                    }
                });
            }
        });
        Ok(Self { ready, local })
    }
}

/// Finds out what the client speaks, and does the handshake if that is TLS.
async fn greet(stream: TcpStream, speaks: Speaks) -> Option<Ready> {
    let config = match speaks {
        Speaks::Http => return Some(Either::Left(stream)),
        Speaks::Https(config) => config,
        Speaks::Both(config) => {
            let mut first = [0u8; 1];
            match tokio::time::timeout(HANDSHAKE, stream.peek(&mut first)).await {
                Ok(Ok(1)) if first[0] == TLS_HELLO => config,
                // Closed before it said anything.
                Ok(Ok(0) | Err(_)) => return None,
                // Plain http, or a browser that opened a connection to have one ready.
                Ok(Ok(_)) | Err(_) => return Some(Either::Left(stream)),
            }
        }
    };
    // A handshake that fails is somebody speaking plain http to an https port, or a browser
    // turning the certificate down: not worth a log line each.
    match tokio::time::timeout(HANDSHAKE, TlsAcceptor::from(config).accept(stream)).await {
        Ok(Ok(stream)) => Some(Either::Right(stream)),
        _ => None,
    }
}

impl axum::serve::Listener for Listener {
    type Io = Ready;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(accepted) => accepted,
            // The accept loop only ends with the process.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.local)
    }
}

/// Where a request came from, whichever way it was served.
#[derive(Debug, Clone, Copy)]
pub struct ClientAddr(pub SocketAddr);

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, Listener>>
    for ClientAddr
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, Listener>) -> Self {
        Self(*stream.remote_addr())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind() -> SocketAddr {
        SocketAddr::from(([0, 0, 0, 0], 8480))
    }

    #[test]
    fn a_certificate_is_made_once_and_kept() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        config(dir.path(), bind())?;
        let (cert, key) = files(dir.path());
        let first = std::fs::read(&cert)?;
        assert!(String::from_utf8_lossy(&first).contains("BEGIN CERTIFICATE"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // Not checked as root, which reads everything whatever the mode says.
            let mode = std::fs::metadata(&key)?.permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
        // The second start uses the one that's there.
        config(dir.path(), bind())?;
        assert_eq!(std::fs::read(&cert)?, first);
        Ok(())
    }

    #[test]
    fn a_fingerprint_is_the_certificates_and_stays() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        assert!(fingerprint(dir.path()).is_err());
        config(dir.path(), bind())?;
        let first = fingerprint(dir.path())?;
        assert_eq!(first.len(), 32 * 3 - 1, "{first}");
        config(dir.path(), bind())?;
        assert_eq!(fingerprint(dir.path())?, first);
        Ok(())
    }

    #[test]
    fn a_certificate_without_its_key_is_refused_and_says_which_file() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        config(dir.path(), bind())?;
        let (_, key) = files(dir.path());
        std::fs::write(&key, "not a key")?;
        let why = config(dir.path(), bind()).expect_err("no key");
        assert!(format!("{why:#}").contains("key.pem"), "{why:#}");
        Ok(())
    }

    #[test]
    fn a_machine_name_a_certificate_cant_hold_is_left_out() {
        assert_eq!(host_names(Some("hearth")), ["hearth.local", "hearth"]);
        assert_eq!(host_names(Some("hearth.lan")), ["hearth.lan"]);
        for unfit in ["Büro", "Nico's Mac", "-edge", "a..b", ""] {
            assert!(host_names(Some(unfit)).is_empty(), "{unfit}");
        }
        assert!(host_names(None).is_empty());
    }

    #[test]
    fn its_own_certificate_names_this_machine() {
        let names = names(SocketAddr::from(([192, 168, 1, 20], 8480)));
        assert!(names.contains(&"localhost".to_owned()));
        assert!(names.contains(&"192.168.1.20".to_owned()));
    }

    /// Serves one page on loopback, and answers where.
    async fn serve(dir: &Path, speaks: fn(Arc<ServerConfig>) -> Speaks) -> anyhow::Result<u16> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let speaks = speaks(config(dir, listener.local_addr()?)?);
        let who = |axum::extract::ConnectInfo(ClientAddr(from)): axum::extract::ConnectInfo<
            ClientAddr,
        >| async move { from.ip().to_string() };
        let app = axum::Router::new()
            .route("/", axum::routing::get(who))
            .into_make_service_with_connect_info::<ClientAddr>();
        let listener = Listener::new(listener, speaks)?;
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(port)
    }

    /// Asks as the app does: it trusts this home's certificate and no other.
    async fn ask(dir: &Path, url: String) -> anyhow::Result<String> {
        let cert = reqwest::Certificate::from_pem(&std::fs::read(files(dir).0)?)?;
        let client = reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            .add_root_certificate(cert)
            .build()?;
        Ok(client.get(url).send().await?.text().await?)
    }

    #[tokio::test]
    async fn one_port_answers_http_and_https() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let port = serve(dir.path(), Speaks::Both).await?;
        // One that says nothing holds nobody up.
        let _silent = TcpStream::connect(("127.0.0.1", port)).await?;
        for scheme in ["http", "https", "http"] {
            let said = ask(dir.path(), format!("{scheme}://127.0.0.1:{port}/")).await?;
            assert_eq!(said, "127.0.0.1", "{scheme}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn with_tls_asked_for_plain_http_is_not_answered() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let port = serve(dir.path(), Speaks::Https).await?;
        assert!(
            ask(dir.path(), format!("https://127.0.0.1:{port}/"))
                .await
                .is_ok()
        );
        assert!(
            ask(dir.path(), format!("http://127.0.0.1:{port}/"))
                .await
                .is_err()
        );
        Ok(())
    }
}
