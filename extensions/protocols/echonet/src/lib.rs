//! ECHONET Lite home energy equipment on the local network.
//!
//! ECHONET Lite is how Japanese homes' energy equipment talks: water heaters, distribution
//! boards, solar power units, batteries. Devices are found with the protocol's multicast search
//! on UDP 3610, with no account, then each is asked what it holds and read every poll.
//!
//! What is shown: an electric water heater (its heating mode, tank temperature, hot water left
//! and energy), a distribution board's meter (energy from and to the grid, grid power, current
//! and voltage), a solar power unit (power and energy generated and sold), and the power and
//! energy any other object meters itself.
//!
//! **Only a command sends a Set.** Nothing is written to a device on its own: no clock, no
//! channel ranges, no settings. A water heater's heating mode, and its target and switch where
//! it takes them, are set when a person or an automation asks.

mod classes;
mod frame;
mod map;
mod network;
mod node;
pub mod settings;

#[cfg(test)]
mod demo;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use irori_protocol::{
    AvailabilityTarget, Health, Incoming, IncomingCall, Protocol, ProtocolContext, ProtocolError,
    ServiceError,
};
use irori_types::{Availability, State, StateReport, UniqueId};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::frame::{Eoj, Frame, NODE_PROFILE, esv};
use crate::map::Described;
use crate::node::{Command, Event, Link, Node, Setup, Timing};
use crate::settings::Settings;

/// The ECHONET Lite protocol.
#[derive(Debug)]
pub struct Echonet;

impl Protocol for Echonet {
    type Config = Settings;
    const MANIFEST: &'static str = include_str!("../irori-extension.toml");
    const ICON: Option<&'static str> = Some(include_str!("../icon.svg"));

    async fn run(settings: Settings, ctx: ProtocolContext) -> Result<(), ProtocolError> {
        let socket = bind(settings.interface, settings.search).map_err(|error| {
            ProtocolError::new(format!(
                "Cannot open UDP port {} ({error}). Another ECHONET Lite controller may be running on this host.",
                frame::PORT
            ))
        })?;
        let mut search = Vec::new();
        if settings.search {
            search.push(SocketAddr::from((frame::MULTICAST, frame::PORT)));
        }
        let known: Vec<SocketAddr> = settings
            .known_hosts
            .iter()
            .map(|ip| SocketAddr::from((*ip, frame::PORT)))
            .collect();
        search.extend(&known);
        let options = Options {
            poll: settings.poll(),
            timing: Timing::REAL,
            search_every: SEARCH,
            search,
            known,
            anyone: settings.search,
            exact_ports: false,
        };
        drive(options, ctx, Arc::new(socket)).await
    }
}

/// How often the network is searched again for devices that weren't there before.
const SEARCH: Duration = Duration::from_secs(300);
/// The manifest's action that searches now; also run when its Add device page opens.
const SEARCH_ACTION: &str = "search";
/// The waits after the first searches, before `SEARCH` takes over: a gateway can ignore the search
/// for some minutes after Irori restarts, and a multicast datagram is easily lost on Wi-Fi.
const EARLY_SEARCHES: [Duration; 7] = [
    Duration::from_secs(3),
    Duration::from_secs(7),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
];
/// The most nodes read in one run.
const MAX_NODES: usize = 64;
/// Frames waiting for a node's task. More, and it isn't keeping up: the rest are dropped.
const INBOX: usize = 32;
/// Commands one node can have waiting.
const COMMANDS: usize = 8;
/// How long a command has, from its arrival, to be sent and answered. The core stops waiting at
/// ten seconds.
const COMMAND: Duration = Duration::from_secs(9);

const NO_SUCH_ENTITY: &str = "No ECHONET Lite device has this entity.";
const BUSY: &str =
    "The ECHONET Lite device has too many pending commands. The command was not sent.";
const NOT_READY: &str = "The ECHONET Lite device is not responding.";

/// Port 3610 on every interface, in the multicast group, searching from `interface`.
/// The ECHONET Lite port. With `search` off it never joins the multicast group, so only known
/// hosts are heard from.
fn bind(interface: Option<Ipv4Addr>, search: bool) -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol as Ip, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Ip::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, frame::PORT)).into())?;
    let on = interface.unwrap_or(Ipv4Addr::UNSPECIFIED);
    if !search {
        return UdpSocket::from_std(socket.into());
    }
    if let Err(error) = socket.join_multicast_v4(&frame::MULTICAST, &on) {
        tracing::warn!(
            "Cannot join the ECHONET Lite multicast group ({error}). Device announcements will not be received; search and polling continue."
        );
    }
    if let Some(interface) = interface {
        socket.set_multicast_if_v4(&interface)?;
    }
    // Our own search isn't an answer; one hop, the local network only.
    socket.set_multicast_loop_v4(false)?;
    socket.set_multicast_ttl_v4(1)?;
    UdpSocket::from_std(socket.into())
}

/// What a run is given: the real network's, or a test's fake nodes on loopback.
#[derive(Debug, Clone)]
pub(crate) struct Options {
    pub poll: Duration,
    pub timing: Timing,
    pub search_every: Duration,
    /// Where each search goes: the multicast group, and known hosts.
    pub search: Vec<SocketAddr>,
    /// The known hosts among them, which are said when they don't answer.
    pub known: Vec<SocketAddr>,
    /// Whether any node on the local network that makes itself known is read, or only known
    /// hosts: off when the search is.
    pub anyone: bool,
    /// Whether a node is its source address and port (tests: fakes share 127.0.0.1), or its
    /// address alone, asked on port 3610 whatever port it answers from.
    pub exact_ports: bool,
}

impl Options {
    /// The node a frame from `from` belongs to, and where its requests go.
    fn node(&self, from: SocketAddr) -> SocketAddr {
        if self.exact_ports {
            from
        } else {
            SocketAddr::from((from.ip(), frame::PORT))
        }
    }
}

struct Entry {
    handle: tokio::task::JoinHandle<()>,
    inbox: mpsc::Sender<Frame>,
    commands: mpsc::Sender<Command>,
    setup: Option<Setup>,
    described: Option<Described>,
    /// The latest value of every property read, by object.
    values: BTreeMap<Eoj, BTreeMap<u8, Vec<u8>>>,
    states: BTreeMap<UniqueId, Option<State>>,
    /// Missed its readings and hasn't answered since.
    offline: bool,
    /// How many of its objects were found but haven't answered.
    waiting: usize,
}

#[derive(Default)]
struct Nodes {
    by_addr: BTreeMap<SocketAddr, Entry>,
    /// Which node and object each entity that takes commands is, and for a setting its
    /// property (`None`: the water heater itself).
    controls: BTreeMap<UniqueId, (SocketAddr, Eoj, Option<u8>)>,
    /// Addresses anything has been heard from.
    heard: BTreeSet<IpAddr>,
    searches: u32,
    /// Said once: a node was passed over because there are already `MAX_NODES`.
    full: bool,
    /// Nodes found by the search, kept across restarts (`FOUND`) and asked directly.
    remembered: Vec<SocketAddr>,
    /// An address was dropped from `remembered` and isn't kept yet.
    forgot: bool,
}

impl Nodes {
    fn health(&self, known: &[SocketAddr]) -> Health {
        let mut problems = Vec::new();
        let offline = self.by_addr.values().filter(|entry| entry.offline).count();
        match offline {
            0 => {}
            1 => problems.push("1 ECHONET Lite device is not responding".to_owned()),
            n => problems.push(format!("{n} ECHONET Lite devices are not responding")),
        }
        match self.by_addr.values().map(|entry| entry.waiting).sum() {
            0 => {}
            1 => problems.push(
                "1 ECHONET Lite device was found but has not responded yet; Irori asks it again"
                    .to_owned(),
            ),
            n => problems.push(format!(
                "{n} ECHONET Lite devices were found but have not responded yet; Irori asks them again"
            )),
        }
        // Said once the search has gone out six times (over a minute), so a slow first answer
        // isn't reported as a problem.
        if self.searches >= 6 {
            let silent = known
                .iter()
                .filter(|addr| !self.heard.contains(&addr.ip()))
                .count();
            match silent {
                0 => {}
                1 => problems.push("1 known host has not responded".to_owned()),
                n => problems.push(format!("{n} known hosts have not responded")),
            }
        }
        if problems.is_empty() {
            Health::Running
        } else {
            Health::Degraded(problems.join("; "))
        }
    }
}

/// Runs the protocol on `socket`. Tests pass a loopback socket and fake nodes' addresses as the
/// search, so nothing reaches the real network.
pub(crate) async fn drive(
    options: Options,
    mut ctx: ProtocolContext,
    socket: Arc<UdpSocket>,
) -> Result<(), ProtocolError> {
    let (frames_tx, mut frames) = mpsc::channel::<(SocketAddr, Frame)>(256);
    let receiver = tokio::spawn(receive(Arc::clone(&socket), frames_tx));
    let (events_tx, mut events) = mpsc::channel::<Event>(64);
    let mut nodes = Nodes::default();
    // Nodes found before are asked directly as well as by the search: a gateway can ignore the
    // multicast search for minutes after Irori restarts, and a device on Wi-Fi may never hear it.
    if options.anyone {
        nodes.remembered = remembered(&ctx).await;
        nodes
            .remembered
            .retain(|addr| !options.search.contains(addr));
    }
    let mut health = nodes.health(&options.known);
    ctx.set_health(health.clone()).await;
    // The first searches come quickly (now, and seven more in about four minutes), so a lost answer or a
    // device still starting doesn't mean a five-minute wait; then every `search_every`.
    let mut next_search = tokio::time::Instant::now();
    // A gateway ignores a search whose transaction ID it saw recently, and a restart counting
    // from the same number again would repeat the last run's: each run starts somewhere new.
    let mut tid: u16 = random_tid() | 0x8000;
    // When a search was asked for, the scheduled one it went ahead of.
    let mut resume: Option<tokio::time::Instant> = None;
    ctx.set_available_actions(vec![SEARCH_ACTION.to_owned()])
        .await;

    let outcome = loop {
        tokio::select! {
            incoming = ctx.next() => match incoming {
                None => break Ok(()),
                Some(Incoming::Call(call)) => command(call, &nodes),
                Some(Incoming::Action(action)) if action.action_id == SEARCH_ACTION => {
                    // A search now, then back to the schedule it interrupted.
                    resume.get_or_insert(next_search);
                    next_search = tokio::time::Instant::now();
                    action.reply(Ok(()));
                }
                Some(other) => refuse(other),
            },
            () = tokio::time::sleep_until(next_search) => {
                tid = tid.wrapping_add(1) | 0x8000;
                let ask = Frame::get(tid, NODE_PROFILE, &[frame::epc::SELF_NODE_INSTANCES]).encode();
                for target in options.search.iter().chain(&nodes.remembered) {
                    if let Err(error) = socket.send_to(&ask, target).await {
                        tracing::warn!("ECHONET Lite search to {target} not sent: {error}");
                    }
                }
                if let Some(scheduled) = resume.take() {
                    next_search = scheduled;
                    continue;
                }
                nodes.searches = nodes.searches.saturating_add(1);
                let wait = EARLY_SEARCHES
                    .get(usize::try_from(nodes.searches - 1).unwrap_or(usize::MAX))
                    .copied()
                    .unwrap_or(options.search_every);
                next_search = tokio::time::Instant::now() + wait.min(options.search_every);
            }
            received = frames.recv() => {
                let Some((from, frame)) = received else {
                    break Err(ProtocolError::new("stopped listening on the ECHONET Lite port"));
                };
                heard(from, frame, &mut nodes, &options, &socket, &events_tx);
            }
            event = events.recv() => match event {
                Some(event) => apply(&ctx, &mut nodes, event).await,
                None => break Err(ProtocolError::new("stopped reading ECHONET Lite devices")),
            },
        }
        if !frames.is_empty() || !events.is_empty() {
            continue;
        }
        let now = nodes.health(&options.known);
        if now != health {
            ctx.set_health(now.clone()).await;
            health = now;
        }
    };

    receiver.abort();
    for entry in nodes.by_addr.into_values() {
        entry.handle.abort();
    }
    outcome
}

/// Where the nodes found by the search are kept: a list of `ip:port`.
const FOUND: &str = "found";

/// The nodes found before, from the store: only local addresses, at most `MAX_NODES`.
async fn remembered(ctx: &ProtocolContext) -> Vec<SocketAddr> {
    let Ok(Some(serde_json::Value::Array(found))) = ctx.load(FOUND).await else {
        return Vec::new();
    };
    found
        .iter()
        .filter_map(serde_json::Value::as_str)
        .filter_map(|addr| addr.parse::<SocketAddr>().ok())
        .filter(|addr| settings::is_lan_ip(addr.ip()))
        .take(MAX_NODES)
        .collect()
}

/// Keeps a node that was set up, so it is asked directly after a restart.
async fn remember(ctx: &ProtocolContext, nodes: &mut Nodes, addr: SocketAddr) {
    let set_up = nodes
        .by_addr
        .get(&addr)
        .is_some_and(|entry| entry.setup.is_some());
    let add = set_up && !nodes.remembered.contains(&addr) && nodes.remembered.len() < MAX_NODES;
    if !add && !nodes.forgot {
        return;
    }
    if add {
        nodes.remembered.push(addr);
    }
    nodes.forgot = false;
    let found: Vec<serde_json::Value> = nodes
        .remembered
        .iter()
        .map(|addr| serde_json::Value::String(addr.to_string()))
        .collect();
    if let Err(error) = ctx.store(FOUND, serde_json::Value::Array(found)).await {
        tracing::debug!("the ECHONET Lite nodes found couldn't be kept: {}", error.0);
    }
}

/// A transaction ID to count from, different each run.
pub(crate) fn random_tid() -> u16 {
    use std::hash::{BuildHasher, Hasher};
    // `RandomState` is seeded randomly for each process: enough for this, with no new crate.
    let hash = std::hash::RandomState::new().build_hasher().finish();
    (hash & 0xFFFF) as u16
}

/// Anything but a service call or the search action: this protocol has none of them.
fn refuse(incoming: Incoming) {
    match incoming {
        Incoming::Call(_) => {}
        Incoming::Action(action) => {
            let why = format!("unknown action {}", action.action_id);
            action.reply(Err(why));
        }
        Incoming::Unpair(unpair) => unpair.reply(Err("ECHONET Lite devices aren't paired".into())),
        Incoming::Picture(asked) => asked.reply(Err("ECHONET Lite devices have no cameras".into())),
        Incoming::Live(live) => live
            .feed
            .end(Some("ECHONET Lite devices have no cameras".into())),
        Incoming::Talk(talk) => talk
            .line
            .end(Some("ECHONET Lite devices have no cameras".into())),
        Incoming::Ask(ask) => ask.reply(Err("ECHONET Lite answers no questions".into())),
        Incoming::History(history) => {
            history.reply(Err("ECHONET Lite keeps no history".into()));
        }
        // Never sent: its manifest doesn't say `tidies_up`.
        Incoming::Removing(removing) => removing.reply(Ok(())),
        // Never sent: its manifest doesn't say `webhook`.
        Incoming::Webhook(hook) => hook.reply(Err("ECHONET Lite takes no webhooks".into())),
    }
}

/// Reads every datagram on the port; only a frame from the local network goes on.
async fn receive(socket: Arc<UdpSocket>, frames: mpsc::Sender<(SocketAddr, Frame)>) {
    let mut buffer = vec![0u8; frame::MAX_FRAME + 1];
    loop {
        let (length, from) = match socket.recv_from(&mut buffer).await {
            Ok(received) => received,
            Err(error) => {
                tracing::debug!("an ECHONET Lite datagram couldn't be read: {error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if !settings::is_lan_ip(from.ip()) {
            continue;
        }
        let Ok(frame) = Frame::decode(&buffer[..length]) else {
            continue;
        };
        // Answers and notifications; another controller's requests aren't for us.
        if frame.esv & 0xF0 == 0x60 {
            continue;
        }
        if frames.try_send((from, frame)).is_err() && frames.is_closed() {
            return;
        }
    }
}

/// A frame from `from`: to its node's task, or the first word of a node not met yet.
fn heard(
    from: SocketAddr,
    frame: Frame,
    nodes: &mut Nodes,
    options: &Options,
    socket: &Arc<UdpSocket>,
    events: &mpsc::Sender<Event>,
) {
    // Only known hosts are said when silent, so only they are remembered.
    if options.known.iter().any(|known| known.ip() == from.ip()) {
        nodes.heard.insert(from.ip());
    }
    let from = options.node(from);
    if let Some(entry) = nodes.by_addr.get(&from) {
        // A node that is behind loses a frame, never the loop.
        let _ = entry.inbox.try_send(frame);
        return;
    }
    // A node makes itself known by answering the search, or by any announcement: of its
    // objects, or of a value changing on one of them. A device the search doesn't reach (one
    // on Wi-Fi that a mesh router doesn't pass multicast to, say) is found that way too.
    let introduces = matches!(frame.esv, esv::INF | esv::INFC)
        || (frame.seoj == NODE_PROFILE && matches!(frame.esv, esv::GET_RES | esv::GET_SNA));
    if !introduces {
        return;
    }
    if !options.anyone && !options.known.iter().any(|known| known.ip() == from.ip()) {
        return;
    }
    if nodes.by_addr.len() >= MAX_NODES {
        if !nodes.full {
            nodes.full = true;
            tracing::warn!(
                "more than {MAX_NODES} ECHONET Lite nodes answered; any further one is passed over until the extension restarts"
            );
        }
        return;
    }
    let (inbox, inbox_rx) = mpsc::channel(INBOX);
    let (commands, commands_rx) = mpsc::channel(COMMANDS);
    let link = Link {
        socket: Arc::clone(socket),
        addr: from,
        inbox: inbox_rx,
    };
    let handle = Node::spawn(
        link,
        options.timing,
        options.poll,
        map::wanted,
        events.clone(),
        commands_rx,
    );
    nodes.by_addr.insert(
        from,
        Entry {
            handle,
            inbox,
            commands,
            setup: None,
            described: None,
            values: BTreeMap::new(),
            states: BTreeMap::new(),
            offline: false,
            waiting: 0,
        },
    );
}

/// Hands a command to the task of the node it's for. Nothing here waits on a device.
fn command(call: IncomingCall, nodes: &Nodes) {
    let Some((addr, eoj, setting)) = nodes.controls.get(&call.call.unique_id).copied() else {
        call.reply(Err(ServiceError::failed(NO_SUCH_ENTITY)));
        return;
    };
    let Some(entry) = nodes.by_addr.get(&addr) else {
        call.reply(Err(ServiceError::unavailable(NOT_READY)));
        return;
    };
    let Some(object) = entry
        .setup
        .as_ref()
        .and_then(|setup| setup.objects.iter().find(|object| object.eoj == eoj))
    else {
        call.reply(Err(ServiceError::unavailable(NOT_READY)));
        return;
    };
    let properties = match map::command(object, setting, &call.call.service) {
        Ok(properties) => properties,
        Err(why) => {
            call.reply(Err(ServiceError::failed(why)));
            return;
        }
    };
    let command = Command {
        eoj,
        properties,
        call,
        deadline: tokio::time::Instant::now() + COMMAND,
    };
    if let Err(error) = entry.commands.try_send(command) {
        let command = match error {
            mpsc::error::TrySendError::Full(command)
            | mpsc::error::TrySendError::Closed(command) => command,
        };
        command.call.reply(Err(ServiceError::unavailable(BUSY)));
    }
}

async fn apply(ctx: &ProtocolContext, nodes: &mut Nodes, event: Event) {
    match event {
        Event::Ready { addr, setup } => {
            ready(ctx, nodes, addr, setup).await;
            let devices = nodes
                .by_addr
                .values()
                .filter_map(|entry| entry.described.as_ref())
                .flat_map(|described| &described.devices);
            ctx.set_network(network::draw(devices)).await;
            remember(ctx, nodes, addr).await;
        }
        Event::Read {
            addr,
            eoj,
            values,
            caused_by,
            commanded,
        } => {
            let Some(entry) = nodes.by_addr.get_mut(&addr) else {
                return;
            };
            let (Some(setup), Some(described)) = (&entry.setup, &entry.described) else {
                return;
            };
            if entry.offline {
                entry.offline = false;
                for device in &described.devices {
                    let target = AvailabilityTarget::Device(device.unique_id.clone());
                    let _ = ctx.set_availability(target, Availability::Available).await;
                }
            }
            let Some(object) = setup.objects.iter().find(|object| object.eoj == eoj) else {
                return;
            };
            let known = entry.values.entry(eoj).or_default();
            known.extend(values);
            let states = match map::states(&setup.id, object, known) {
                Ok(states) => states,
                Err(error) => {
                    tracing::warn!("an ECHONET Lite reading couldn't be used: {error}");
                    return;
                }
            };
            for (unique_id, state) in states {
                // A state that changed is reported. So is the commanded entity even when its
                // state is the same: the core is waiting for the device's answer to the call.
                // Unchanged readings are not, so a command isn't credited with them.
                let unchanged = entry.states.get(&unique_id) == Some(&state);
                if unchanged && commanded.as_ref() != Some(&unique_id) {
                    continue;
                }
                ctx.report_state(
                    StateReport::new(unique_id.clone(), state.clone())
                        .with_caused_by(caused_by.clone()),
                );
                entry.states.insert(unique_id, state);
            }
        }
        Event::Waiting { addr, objects } => {
            if let Some(entry) = nodes.by_addr.get_mut(&addr) {
                entry.waiting = objects;
            }
        }
        Event::Gone { addr } => {
            nodes.by_addr.remove(&addr);
            nodes.controls.retain(|_, (at, _, _)| *at != addr);
            nodes.full = false;
        }
        Event::Offline { addr } => {
            let Some(entry) = nodes.by_addr.get_mut(&addr) else {
                return;
            };
            entry.offline = true;
            // The next reading reports every value again, so nothing stale is kept back.
            entry.values.clear();
            entry.states.clear();
            if let Some(described) = &entry.described {
                for device in &described.devices {
                    let target = AvailabilityTarget::Device(device.unique_id.clone());
                    let _ = ctx
                        .set_availability(target, Availability::Unavailable)
                        .await;
                }
            }
        }
    }
}

/// A node that has said what it is. One that was known at another address has moved: the old
/// address's task stops, and its devices are the same ones.
async fn ready(ctx: &ProtocolContext, nodes: &mut Nodes, addr: SocketAddr, setup: Setup) {
    let same: Vec<(SocketAddr, bool)> = nodes
        .by_addr
        .iter()
        .filter(|(other, entry)| {
            **other != addr
                && entry
                    .setup
                    .as_ref()
                    .is_some_and(|known| known.id == setup.id)
        })
        .map(|(other, entry)| (*other, entry.offline))
        .collect();
    // ECHONET Lite has no authentication, so a second address claiming a node's
    // identification number is not taken as a move while the first still answers: otherwise any
    // host could take over a device's entities and its commands.
    if let Some((other, _)) = same.iter().find(|(_, offline)| !offline) {
        tracing::warn!(
            "ECHONET Lite node at {} reports the identification number of the node at {}, which is still responding; ignored",
            addr.ip(),
            other.ip()
        );
        if let Some(entry) = nodes.by_addr.remove(&addr) {
            entry.handle.abort();
        }
        return;
    }
    let moved: Vec<SocketAddr> = same.into_iter().map(|(other, _)| other).collect();
    for other in moved {
        if let Some(entry) = nodes.by_addr.remove(&other) {
            entry.handle.abort();
        }
        nodes.controls.retain(|_, (at, _, _)| *at != other);
        // Its old address is forgotten, so a device that moved isn't asked there forever.
        let before = nodes.remembered.len();
        nodes.remembered.retain(|kept| *kept != other);
        nodes.forgot |= nodes.remembered.len() != before;
    }
    let described = match map::describe(&setup) {
        Ok(described) => described,
        Err(error) => {
            tracing::warn!("an ECHONET Lite node couldn't be described: {error}");
            return;
        }
    };
    // A node says what it is again each time another of its objects answers: only what is new or
    // different is described.
    let before = nodes
        .by_addr
        .get(&addr)
        .and_then(|entry| entry.described.clone());
    let (devices, entities) = before.map_or_else(Default::default, |d| (d.devices, d.entities));
    for device in described.devices.iter().filter(|d| !devices.contains(d)) {
        if let Err(error) = ctx.describe_device(device.clone()).await {
            tracing::warn!("an ECHONET Lite device couldn't be added: {}", error.0);
            return;
        }
    }
    for entity in described.entities.iter().filter(|e| !entities.contains(e)) {
        if let Err(error) = ctx.describe_entity(entity.clone()).await {
            tracing::warn!("an ECHONET Lite entity couldn't be added: {}", error.0);
            return;
        }
    }
    for object in &setup.objects {
        if let Ok(heater) = map::heater_id(&setup.id, object)
            && described
                .entities
                .iter()
                .any(|entity| entity.unique_id == heater)
        {
            nodes.controls.insert(heater, (addr, object.eoj, None));
        }
        match map::controls(&setup.id, object) {
            Ok(controls) => {
                for (entity, code) in controls {
                    nodes
                        .controls
                        .insert(entity, (addr, object.eoj, Some(code)));
                }
            }
            Err(error) => tracing::warn!("an ECHONET Lite setting couldn't be used: {error}"),
        }
    }
    if let Some(entry) = nodes.by_addr.get_mut(&addr) {
        entry.setup = Some(setup);
        entry.described = Some(described);
    }
}
