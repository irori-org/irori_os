//! One device's task: keep its connection open, pass on what it reports, and carry out
//! commands over the same connection. A dropped connection is opened again, waiting longer each
//! time it fails.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::Duration;

use irori_protocol::{IncomingCall, ServiceError};
use irori_types::{ContextId, UniqueId};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::session::{Dps, EXCHANGE, Incoming, Session, SessionError};
use crate::settings::{DeviceId, LocalKey};
use crate::wire::{Version, cmd};

/// How often a heartbeat goes out. A device drops a connection it hasn't heard from in about
/// 30 seconds.
pub const HEARTBEAT: Duration = Duration::from_secs(10);
/// A connection that has heard nothing for this long is dead, even if it hasn't closed.
const SILENCE: Duration = Duration::from_secs(35);
/// The wait before the first attempt after a failure: short, as devices drop connections now
/// and then, but never zero, so a device that closes every connection isn't hammered.
const RETRY_SOON: Duration = scaled(1000);
/// Waits between later attempts to connect, doubling up to the last.
const RETRY_FIRST: Duration = scaled(2000);
const RETRY_LAST: Duration = scaled(60_000);

/// Retry waits, a tenth as long in tests.
const fn scaled(millis: u64) -> Duration {
    if cfg!(test) {
        Duration::from_millis(millis / 10)
    } else {
        Duration::from_millis(millis)
    }
}
/// How long before trying again a device that refused its key: the key may have been fixed.
const REFUSED_RETRY: Duration = Duration::from_secs(60);
/// A connection must stay up this long before its device counts as working again. One that
/// is closed sooner (another client holds the device's single connection) is a failure.
const STABLE: Duration = SILENCE;
/// Failures in a row after which a version that wasn't configured is given up for all three:
/// the firmware may have been updated.
const WIDEN_AFTER: u32 = 3;

pub struct Reader {
    pub id: DeviceId,
    pub key: LocalKey,
    /// IPv4 addresses or local names, looked up on each attempt and tried in order.
    pub hosts: Vec<String>,
    pub port: u16,
    /// The versions to try, in order: the one it said or was set to, or all three.
    pub versions: Vec<Version>,
    /// Whether to try every version after [`WIDEN_AFTER`] failures: when the version came from
    /// memory or a broadcast, not the settings.
    pub widen: bool,
    pub poll: Duration,
    pub generation: u64,
}

/// A switch command for the plug's relay.
pub struct Command {
    pub call: IncomingCall,
    pub on: bool,
    /// When the call must have been sent to the device, or answered that it couldn't be.
    pub deadline: Instant,
}

#[derive(Debug)]
pub enum Event {
    Connected {
        generation: u64,
        id: DeviceId,
        /// The address that answered.
        host: String,
        version: Version,
    },
    Read {
        generation: u64,
        id: DeviceId,
        /// The data points this report carried: all of them, or only what changed.
        dps: Dps,
        /// The switch commands this report answers.
        answers: Vec<(UniqueId, ContextId)>,
    },
    /// Couldn't be reached twice running.
    Offline { generation: u64, id: DeviceId },
    /// It answered and doesn't accept the local key.
    Refused { generation: u64, id: DeviceId },
}

pub fn spawn(
    reader: Reader,
    events: mpsc::Sender<Event>,
    commands: mpsc::Receiver<Command>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(reader, events, commands))
}

async fn run(
    mut reader: Reader,
    events: mpsc::Sender<Event>,
    mut commands: mpsc::Receiver<Command>,
) {
    let generation = reader.generation;
    let mut failures = 0u32;
    let mut wait = RETRY_FIRST;
    // Whether an `Offline` is owed for the next run of failures: at start-up, so a device that
    // never connects is counted as unreachable, and again after each time it has worked.
    let mut shown = true;
    loop {
        if reader.widen && failures >= WIDEN_AFTER && reader.versions.len() < Version::ALL.len() {
            tracing::info!("a Tuya device keeps failing in one protocol version; trying all");
            reader.versions = Version::ALL.to_vec();
        }
        let outcome = match connect(&reader).await {
            Ok((session, first, host)) => {
                let version = session.version();
                if events
                    .send(Event::Connected {
                        generation,
                        id: reader.id.clone(),
                        host: host.clone(),
                        version,
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                let read = Event::Read {
                    generation,
                    id: reader.id.clone(),
                    dps: first,
                    answers: Vec::new(),
                };
                if events.send(read).await.is_err() {
                    return;
                }
                shown = true;
                reader.versions = vec![version];
                // The address that answered is tried first from now on.
                reader.hosts.retain(|other| *other != host);
                reader.hosts.insert(0, host);
                let since = Instant::now();
                let Some(ended) = connected(session, &reader, &events, &mut commands).await else {
                    return;
                };
                tracing::debug!("a Tuya device's connection ended: {ended}");
                // Only a connection that stayed up resets the count: a device that closes every
                // connection soon after it opens is failing, however often it answers once.
                if since.elapsed() >= STABLE {
                    failures = 0;
                    wait = RETRY_FIRST;
                }
                match ended {
                    // The key worked for the first reading, so a later frame that fails its
                    // check is a bad frame, not a wrong key or version: an ordinary failure,
                    // counted and backed off like any other.
                    SessionError::Key => {
                        SessionError::Protocol("a frame failed its integrity check".into())
                    }
                    other => other,
                }
            }
            Err(error) => error,
        };
        let pause = match outcome {
            // A key error in one version that wasn't configured may be another version's frame
            // failing its check: every version is tried before the key is called wrong.
            SessionError::Key if reader.widen && reader.versions.len() < Version::ALL.len() => {
                tracing::info!("a Tuya device refused one protocol version; trying all");
                reader.versions = Version::ALL.to_vec();
                RETRY_SOON
            }
            SessionError::Key => {
                let refused = Event::Refused {
                    generation,
                    id: reader.id.clone(),
                };
                if events.send(refused).await.is_err() {
                    return;
                }
                shown = false;
                REFUSED_RETRY
            }
            error => {
                failures += 1;
                if failures >= 2 && shown {
                    tracing::info!("a Tuya {} device {error}", versions_label(&reader.versions));
                    let offline = Event::Offline {
                        generation,
                        id: reader.id.clone(),
                    };
                    if events.send(offline).await.is_err() {
                        return;
                    }
                    shown = false;
                }
                if failures == 1 {
                    RETRY_SOON
                } else {
                    let pause = wait;
                    wait = (wait * 2).min(RETRY_LAST);
                    pause
                }
            }
        };
        // Commands that come while there's no connection are answered, not kept.
        let until = Instant::now() + pause;
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(until) => break,
                command = commands.recv() => match command {
                    Some(command) => command.call.reply(Err(ServiceError::unavailable(
                        "The Tuya device is not connected. The command was not sent.",
                    ))),
                    None => return,
                },
            }
        }
    }
}

fn versions_label(versions: &[Version]) -> String {
    match versions {
        [one] => one.to_string(),
        _ => "(version unknown)".to_owned(),
    }
}

/// Opens a connection at the first address and version that work, and gives back its first
/// reading. A key error doesn't end the tries: a device of another version can fail a frame's
/// check the same way. It is reported only if nothing else works.
async fn connect(reader: &Reader) -> Result<(Session, Dps, String), SessionError> {
    let mut last = SessionError::Unreachable("no version to try".into());
    let mut refused = false;
    for host in &reader.hosts {
        for &version in &reader.versions {
            match first_reading(reader, host, version).await {
                Ok((session, dps)) => return Ok((session, dps, host.clone())),
                Err(SessionError::Key) => refused = true,
                Err(error) => last = error,
            }
        }
    }
    Err(if refused { SessionError::Key } else { last })
}

async fn resolve(host: &str, port: u16) -> Result<SocketAddr, SessionError> {
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        return Ok(SocketAddr::from((ip, port)));
    }
    let found = tokio::time::timeout(EXCHANGE, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| SessionError::Unreachable("its name didn't resolve in time".into()))?
        .map_err(|_| SessionError::Unreachable("its name doesn't resolve".into()))?;
    let mut found = found.filter(SocketAddr::is_ipv4);
    found
        .next()
        .ok_or_else(|| SessionError::Unreachable("its name has no IPv4 address".into()))
}

async fn first_reading(
    reader: &Reader,
    host: &str,
    version: Version,
) -> Result<(Session, Dps), SessionError> {
    let address = resolve(host, reader.port).await?;
    let mut session =
        Session::open(address, reader.id.as_str(), reader.key.expose(), version).await?;
    session.query().await?;
    let deadline = Instant::now() + EXCHANGE;
    loop {
        let incoming = tokio::time::timeout_at(deadline, session.receive())
            .await
            .map_err(|_| SessionError::Unreachable(format!("no answer in protocol {version}")))??;
        if let Some(dps) = incoming.dps {
            return Ok((session, dps));
        }
        if let Some(text) = incoming.text {
            // "data format error", "json obj data unvalid": it took the frame and not the
            // request, which is what a device of another layout says.
            return Err(SessionError::Protocol(text.chars().take(80).collect()));
        }
    }
}

/// Runs an open connection until it ends: `None` when the extension is stopping.
async fn connected(
    mut session: Session,
    reader: &Reader,
    events: &mpsc::Sender<Event>,
    commands: &mut mpsc::Receiver<Command>,
) -> Option<SessionError> {
    let generation = reader.generation;
    let mut heartbeat = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    let mut poll = tokio::time::interval_at(Instant::now() + reader.poll, reader.poll);
    let mut heard = Instant::now();
    let mut pending = Pending::default();
    let far = Duration::from_secs(3600);

    let ended = loop {
        let ack_by = pending
            .sent
            .front()
            .map_or(Instant::now() + far, |(_, by)| *by);
        tokio::select! {
            incoming = session.receive() => {
                let incoming = match incoming {
                    Ok(incoming) => incoming,
                    Err(error) => break error,
                };
                heard = Instant::now();
                if let Err(error) = answer(&mut session, incoming, &mut pending, generation, &reader.id, events).await {
                    break error;
                }
                if events.is_closed() {
                    return None;
                }
            }
            command = commands.recv() => {
                let command = command?;
                if Instant::now() > command.deadline {
                    command.call.reply(Err(ServiceError::unavailable(
                        "The Tuya device did not accept the command in time. The command was not sent.",
                    )));
                    continue;
                }
                let mut dps = Dps::new();
                dps.insert("1".into(), Value::Bool(command.on));
                if let Err(error) = session.set(&dps).await {
                    command.call.reply(Err(ServiceError::unavailable(
                        "The connection to the Tuya device was lost. The command may not have been delivered.",
                    )));
                    break error;
                }
                pending.sent.push_back((command.call, Instant::now() + EXCHANGE));
            }
            () = tokio::time::sleep_until(ack_by) => {
                if let Some((call, _)) = pending.sent.pop_front() {
                    call.reply(Err(ServiceError::unavailable(
                        "The Tuya device did not acknowledge the command in time.",
                    )));
                }
            }
            _ = heartbeat.tick() => {
                if heard.elapsed() > SILENCE {
                    break SessionError::Unreachable("it stopped answering".into());
                }
                if let Err(error) = session.heartbeat().await {
                    break error;
                }
            }
            _ = poll.tick() => {
                if let Err(error) = session.query().await {
                    break error;
                }
            }
        }
    };
    for (call, _) in pending.sent {
        call.reply(Err(ServiceError::unavailable(
            "The connection to the Tuya device was lost before the command was acknowledged.",
        )));
    }
    Some(ended)
}

/// The switch commands on one connection.
#[derive(Default)]
struct Pending {
    /// Sent, waiting for the device to take them.
    sent: VecDeque<(IncomingCall, Instant)>,
    /// Taken, waiting for the reading that shows them.
    taken: Vec<(UniqueId, ContextId)>,
    /// Whether this device acknowledges commands. One that does also pushes the relay after, and
    /// that push mustn't be taken as the next command's acknowledgement.
    acknowledging: bool,
}

/// Handles one thing the device sent.
async fn answer(
    session: &mut Session,
    incoming: Incoming,
    pending: &mut Pending,
    generation: u64,
    id: &DeviceId,
    events: &mpsc::Sender<Event>,
) -> Result<(), SessionError> {
    let acknowledges = matches!(incoming.command, cmd::CONTROL | cmd::CONTROL_NEW);
    pending.acknowledging |= acknowledges;
    let reports_relay = incoming
        .dps
        .as_ref()
        .is_some_and(|dps| dps.contains_key("1"));
    // Some devices skip the acknowledgement and push the relay straight away. Only a push counts
    // as taking the command: a full reading asked for earlier may predate it. On a device that
    // acknowledges, a push is never taken as one.
    let pushed_relay = incoming.command == cmd::STATUS && reports_relay && !pending.acknowledging;
    if (acknowledges || pushed_relay)
        && let Some((call, _)) = pending.sent.pop_front()
    {
        match incoming.retcode {
            Some(code) if code != 0 && acknowledges => {
                call.reply(Err(ServiceError::failed(format!(
                    "The Tuya device rejected the command (code {code})."
                ))));
            }
            _ => {
                pending
                    .taken
                    .push((call.call.unique_id.clone(), call.call.context.id.clone()));
                call.reply(Ok(()));
                if !pushed_relay {
                    // Ask, rather than wait for a push that not every device sends.
                    session.query().await?;
                }
            }
        }
    }
    if let Some(dps) = incoming.dps {
        // The first report of the relay after the device took the command: answers on one
        // connection come in the order they were asked for.
        let answers = if reports_relay {
            std::mem::take(&mut pending.taken)
        } else {
            Vec::new()
        };
        let read = Event::Read {
            generation,
            id: id.clone(),
            dps,
            answers,
        };
        let _ = events.send(read).await;
    }
    Ok(())
}
