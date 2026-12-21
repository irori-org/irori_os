//! A fake printer for the tests: an MQTT listener on loopback, over TLS, with a certificate of
//! its own. It takes one access code, records what it is asked, and sends what a test hands it.

use std::sync::{Arc, Mutex};

use bytes::BytesMut;
use rumqttc::mqttbytes::v4::{
    ConnAck, ConnectReturnCode, Packet, PingResp, Publish, SubAck, SubscribeReasonCode,
};
use rumqttc::mqttbytes::{Error, QoS};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::broadcast;

#[derive(Debug, Default)]
pub struct Seen {
    /// The access code of every sign-in, accepted or not.
    pub codes: Vec<String>,
    pub subscribed: Vec<String>,
    /// What was published to the printer: topic and payload.
    pub requests: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
enum Push {
    Report(Vec<u8>),
    HangUp,
}

/// Which X.509 version the fake's certificate is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// What rcgen makes, and what the public authorities issue.
    Three,
    /// What real printers show: no `[0] version` field.
    One,
}

#[derive(Debug)]
pub struct Fake {
    pub port: u16,
    /// Its certificate's SHA-256 fingerprint.
    pub fingerprint: String,
    pub seen: Arc<Mutex<Seen>>,
    push: broadcast::Sender<Push>,
    /// What new connections are answered with: swapped by [`Fake::new_certificate`].
    config: Arc<Mutex<Arc<rustls::ServerConfig>>>,
    serial: String,
    version: Version,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fake {
    pub async fn start(serial: &str, code: &str) -> Self {
        Self::start_with(serial, code, Version::Three).await
    }

    /// A fake whose certificate is of this X.509 version.
    pub async fn start_with(serial: &str, code: &str, version: Version) -> Self {
        let (config, fingerprint) = certified(serial, version);
        let config = Arc::new(Mutex::new(config));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (push, _) = broadcast::channel(16);
        let task = tokio::spawn({
            let (seen, push, current) = (Arc::clone(&seen), push.clone(), Arc::clone(&config));
            let (topic, code) = (format!("device/{serial}/report"), code.to_owned());
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let config = Arc::clone(&current.lock().expect("config"));
                    let acceptor = tokio_rustls::TlsAcceptor::from(config);
                    let (seen, push) = (Arc::clone(&seen), push.subscribe());
                    let (topic, code) = (topic.clone(), code.clone());
                    tokio::spawn(async move {
                        if let Ok(stream) = acceptor.accept(stream).await {
                            session(stream, &topic, &code, &seen, push).await;
                        }
                    });
                }
            }
        });
        Fake {
            port,
            fingerprint,
            seen,
            push,
            config,
            serial: serial.to_owned(),
            version,
            task,
        }
    }

    /// Answers every connection from now on with a new certificate of its own, as something
    /// else at the printer's address would, and returns its fingerprint. Connections already
    /// open keep theirs.
    pub fn new_certificate(&self) -> String {
        let (config, fingerprint) = certified(&self.serial, self.version);
        *self.config.lock().expect("config") = config;
        fingerprint
    }

    /// Sends a status report with these fields to whoever is connected.
    pub fn report(&self, print: serde_json::Value) {
        let mut print = print;
        print["command"] = "push_status".into();
        self.raw(
            serde_json::json!({ "print": print })
                .to_string()
                .into_bytes(),
        );
    }

    pub fn raw(&self, payload: Vec<u8>) {
        let _ = self.push.send(Push::Report(payload));
    }

    /// Drops every connection, as a printer switched off does.
    pub fn hang_up(&self) {
        let _ = self.push.send(Push::HangUp);
    }

    pub fn requests(&self) -> usize {
        self.seen.lock().expect("seen").requests.len()
    }
}

/// A new self-signed certificate for `serial`, ready to serve, and its fingerprint.
fn certified(serial: &str, version: Version) -> (Arc<rustls::ServerConfig>, String) {
    let made = rcgen::generate_simple_self_signed(vec![serial.to_owned()]).expect("a cert");
    let certificate = match version {
        Version::Three => made.cert.der().to_vec(),
        Version::One => version_one(made.cert.der()),
    };
    let fingerprint = crate::link::fingerprint(&certificate);
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(made.key_pair.serialize_der().into());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let signing = provider
        .key_provider
        .load_private_key(key)
        .expect("a usable key");
    // Not `with_single_cert`: it reads the certificate with webpki, which refuses version 1.
    let certified = rustls::sign::CertifiedKey::new(vec![certificate.into()], signing);
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the ring provider supports TLS")
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Always(Arc::new(certified))));
    (Arc::new(config), fingerprint)
}

/// Answers every handshake with the same certificate.
#[derive(Debug)]
struct Always(Arc<rustls::sign::CertifiedKey>);

impl rustls::server::ResolvesServerCert for Always {
    fn resolve(
        &self,
        _hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }
}

/// The same certificate without its `[0] version` field, which makes it version 1. Its own
/// signature no longer matches, which nothing here checks: only the key, and that the
/// handshake is signed with it.
fn version_one(der: &[u8]) -> Vec<u8> {
    let (outer, certificate) = split(der);
    assert_eq!(outer, 0x30);
    let (to_be_signed, rest) = certificate.split_at(element_len(certificate));
    let (inner, fields) = split(to_be_signed);
    assert_eq!(inner, 0x30);
    assert_eq!(fields[0], 0xa0, "rcgen writes the version");
    let fields = &fields[element_len(fields)..];
    let mut body = encode(0x30, fields);
    body.extend_from_slice(rest);
    encode(0x30, &body)
}

/// A DER element's tag and contents. The tests' own certificates only.
fn split(der: &[u8]) -> (u8, &[u8]) {
    let (head, length) = header(der);
    (der[0], &der[head..head + length])
}

/// The whole length of the first DER element in `der`.
fn element_len(der: &[u8]) -> usize {
    let (head, length) = header(der);
    head + length
}

fn header(der: &[u8]) -> (usize, usize) {
    match der[1] {
        short @ 0..0x80 => (2, usize::from(short)),
        long => {
            let count = usize::from(long & 0x7f);
            let length = der[2..2 + count]
                .iter()
                .fold(0, |length, byte| (length << 8) | usize::from(*byte));
            (2 + count, length)
        }
    }
}

fn encode(tag: u8, contents: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match contents.len() {
        short @ 0..0x80 => out.push(short as u8),
        long => {
            let bytes: Vec<u8> = long
                .to_be_bytes()
                .into_iter()
                .skip_while(|byte| *byte == 0)
                .collect();
            out.push(0x80 | bytes.len() as u8);
            out.extend(bytes);
        }
    }
    out.extend_from_slice(contents);
    out
}

async fn session(
    mut stream: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    topic: &str,
    code: &str,
    seen: &Mutex<Seen>,
    mut push: broadcast::Receiver<Push>,
) {
    let (mut read, mut out) = (BytesMut::new(), BytesMut::new());
    loop {
        loop {
            match Packet::read(&mut read, 1 << 20) {
                Ok(Packet::Connect(connect)) => {
                    let given = connect
                        .login
                        .map(|login| login.password)
                        .unwrap_or_default();
                    let accepted = given == code;
                    seen.lock().expect("seen").codes.push(given);
                    let answer = if accepted {
                        ConnectReturnCode::Success
                    } else {
                        ConnectReturnCode::BadUserNamePassword
                    };
                    ConnAck::new(answer, false)
                        .write(&mut out)
                        .expect("written");
                    if !accepted {
                        let _ = stream.write_all(&out).await;
                        let _ = stream.shutdown().await;
                        return;
                    }
                }
                Ok(Packet::Subscribe(subscribe)) => {
                    let mut seen = seen.lock().expect("seen");
                    seen.subscribed
                        .extend(subscribe.filters.into_iter().map(|f| f.path));
                    let granted = vec![SubscribeReasonCode::Success(QoS::AtMostOnce)];
                    SubAck::new(subscribe.pkid, granted)
                        .write(&mut out)
                        .expect("written");
                }
                Ok(Packet::Publish(publish)) => {
                    let payload = String::from_utf8_lossy(&publish.payload).into_owned();
                    seen.lock()
                        .expect("seen")
                        .requests
                        .push((publish.topic, payload));
                }
                Ok(Packet::PingReq) => {
                    PingResp.write(&mut out).expect("written");
                }
                Ok(_) => {}
                Err(Error::InsufficientBytes(_)) => break,
                Err(_) => return,
            }
        }
        if stream.write_all(&out).await.is_err() {
            return;
        }
        out.clear();
        tokio::select! {
            got = stream.read_buf(&mut read) => {
                if !matches!(got, Ok(n) if n > 0) {
                    return;
                }
            }
            pushed = push.recv() => match pushed {
                Ok(Push::Report(payload)) => {
                    Publish::new(topic, QoS::AtMostOnce, payload).write(&mut out).expect("written");
                }
                Ok(Push::HangUp) | Err(_) => return,
            },
        }
    }
}
