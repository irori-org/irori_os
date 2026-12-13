//! One ECHONET Lite node: the device at one address, with the objects it holds.
//!
//! A node's task does everything that talks to it, one request at a time: many devices handle
//! a single request at once, and drop or garble a second. It first asks what the node is and
//! which objects it holds, then each object for its property maps, then reads what is described
//! every poll. Notifications the node sends by itself are read as they come; a command waits for
//! the request in flight and goes before the next reading.
//!
//! Learned from the devices Home Assistant's ECHONET Lite integration (pyhems) met:
//! - Some devices answer a request for too many properties by leaving every value empty, or not
//!   at all. While setting an object up, an unanswered or all-empty request for several
//!   properties is split in half and asked again, and the size that worked is kept.
//! - Reading the fault status (`0x88`) makes some devices very slow, so it is never asked.
//!
//! **Nothing here sends a Set on its own.** The only Set is a person's or an automation's
//! command, as it arrives.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use irori_protocol::{IncomingCall, ServiceError};
use irori_types::{ContextId, UniqueId};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::classes::{self, Context};
use crate::frame::{self, CONTROLLER, Eoj, Frame, NODE_PROFILE, Property, epc, esv};

/// How long each kind of request waits for its answer.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Setting a node up: devices have been seen taking 15 seconds over one property.
    pub setup: Duration,
    /// A reading. A missed one is asked again at the next poll.
    pub poll: Duration,
    /// A command, inside the time the core waits for its answer.
    pub set: Duration,
    /// Between requests to a node that is not responding.
    pub retry: Duration,
}

impl Timing {
    pub const REAL: Self = Self {
        setup: Duration::from_secs(20),
        poll: Duration::from_secs(10),
        set: Duration::from_secs(8),
        retry: Duration::from_secs(300),
    };
}

/// The most objects one node is read for.
const MAX_OBJECTS: usize = 16;
/// The most properties asked in one request before a node has shown how many it takes.
const FIRST_BATCH: usize = 12;
/// Missed readings in a row before a node is marked unavailable.
/// Notifications kept while a request waits for its answer: the inbox's size.
const HELD: usize = 32;
const MISSES: u32 = 2;
/// Never asked: reading it makes some devices answer very slowly.
const FAULT_STATUS: u8 = 0x88;

/// What one object of a node is.
#[derive(Debug, Clone, PartialEq)]
pub struct Object {
    pub eoj: Eoj,
    pub manufacturer: Option<u32>,
    pub product: Option<String>,
    pub get_map: BTreeSet<u8>,
    pub set_map: BTreeSet<u8>,
    pub inf_map: BTreeSet<u8>,
    pub context: Context,
}

/// A node, once it has said what it is.
/// Why an object's setup failed: it is left out, or the whole node is set up again later.
#[derive(Debug)]
enum ObjectError {
    Skip(String),
    Retry(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Setup {
    /// Its identification number (`0x83`) in hex: what its devices are known by, whatever its
    /// address.
    pub id: String,
    pub manufacturer: Option<u32>,
    pub objects: Vec<Object>,
}

/// What a node's task tells the protocol.
#[derive(Debug)]
pub enum Event {
    Ready {
        addr: SocketAddr,
        setup: Setup,
    },
    /// Values of one object: a reading, a notification, or what a command set.
    Read {
        addr: SocketAddr,
        eoj: Eoj,
        values: BTreeMap<u8, Vec<u8>>,
        caused_by: Option<ContextId>,
        /// The entity a command was for: reported even when its state didn't change, since the
        /// core waits on it.
        commanded: Option<UniqueId>,
    },
    Offline {
        addr: SocketAddr,
    },
    /// Its setup failed: its slot is freed, and its next answer to a search starts it again.
    Gone {
        addr: SocketAddr,
    },
}

/// A Set a person or an automation asked for.
#[derive(Debug)]
pub struct Command {
    pub eoj: Eoj,
    pub properties: Vec<Property>,
    pub call: IncomingCall,
    pub deadline: Instant,
}

/// How to reach the node: the shared socket, and the frames that came from its address.
pub struct Link {
    pub socket: Arc<UdpSocket>,
    pub addr: SocketAddr,
    pub inbox: mpsc::Receiver<Frame>,
}

pub struct Node {
    link: Link,
    timing: Timing,
    tid: u16,
    /// How many properties each object has answered at once.
    limits: BTreeMap<Eoj, usize>,
    /// Notifications that arrived while waiting for an answer.
    held: VecDeque<Frame>,
    events: mpsc::Sender<Event>,
}

/// What a request for properties came back with.
#[derive(Debug, Default)]
struct Answer {
    values: BTreeMap<u8, Vec<u8>>,
    /// Properties some answer left out or left empty.
    missing: BTreeSet<u8>,
    /// No request was answered at all.
    silent: bool,
}

impl Node {
    pub fn spawn(
        link: Link,
        timing: Timing,
        poll: Duration,
        wanted: fn(&Object) -> Vec<u8>,
        events: mpsc::Sender<Event>,
        commands: mpsc::Receiver<Command>,
    ) -> tokio::task::JoinHandle<()> {
        let node = Self {
            link,
            timing,
            tid: crate::random_tid() & 0x7FFF,
            limits: BTreeMap::new(),
            held: VecDeque::new(),
            events,
        };
        tokio::spawn(node.run(poll, wanted, commands))
    }

    async fn run(
        mut self,
        poll: Duration,
        wanted: fn(&Object) -> Vec<u8>,
        mut commands: mpsc::Receiver<Command>,
    ) {
        let addr = self.link.addr;
        let setup = match self.setup().await {
            Ok(setup) => setup,
            Err(why) => {
                // Not retried here: the slot is freed, and the next search (every five minutes)
                // starts the node again if it still answers.
                tracing::info!(
                    "ECHONET Lite node at {} not set up ({why}); retrying at the next search",
                    addr.ip()
                );
                let _ = self.events.send(Event::Gone { addr }).await;
                return;
            }
        };
        let read: Vec<(Eoj, Vec<u8>)> = setup
            .objects
            .iter()
            .map(|object| (object.eoj, wanted(object)))
            .filter(|(_, epcs)| !epcs.is_empty())
            .collect();
        if self
            .events
            .send(Event::Ready { addr, setup })
            .await
            .is_err()
        {
            return;
        }

        let mut ticks = tokio::time::interval(poll);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut misses = 0;
        // While it doesn't answer, it is asked only every `retry`, not at every poll.
        let mut quiet_until: Option<Instant> = None;
        loop {
            if let Some(frame) = self.held.pop_front() {
                if !self.notified(frame).await {
                    return;
                }
                continue;
            }
            tokio::select! {
                biased;
                command = commands.recv() => {
                    let Some(command) = command else { return };
                    if !self.set(command).await {
                        return;
                    }
                }
                frame = self.link.inbox.recv() => {
                    let Some(frame) = frame else { return };
                    // It is talking again: polled at the usual interval.
                    if is_notification(frame.esv) {
                        quiet_until = None;
                    }
                    if !self.notified(frame).await {
                        return;
                    }
                }
                _ = ticks.tick() => {
                    if quiet_until.is_some_and(|until| Instant::now() < until) {
                        continue;
                    }
                    let mut answered = false;
                    for (eoj, epcs) in &read {
                        let answer = self.get(*eoj, epcs, self.timing.poll, false).await;
                        answered |= !answer.silent;
                        if answer.values.is_empty() {
                            continue;
                        }
                        let event = Event::Read {
                            addr,
                            eoj: *eoj,
                            values: answer.values,
                            caused_by: None,
                            commanded: None,
                        };
                        if self.events.send(event).await.is_err() {
                            return;
                        }
                    }
                    if answered || read.is_empty() {
                        misses = 0;
                        quiet_until = None;
                    } else {
                        misses += 1;
                        if misses >= MISSES {
                            quiet_until = Some(Instant::now() + self.timing.retry);
                        }
                        if misses == MISSES && self.events.send(Event::Offline { addr }).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Asks what the node is and what each of its objects can do.
    async fn setup(&mut self) -> Result<Setup, String> {
        let profile = self
            .get(
                NODE_PROFILE,
                &[
                    epc::IDENTIFICATION,
                    epc::SELF_NODE_INSTANCES,
                    epc::MANUFACTURER,
                ],
                self.timing.setup,
                true,
            )
            .await;
        if profile.silent {
            return Err("no response".into());
        }
        let listed = profile
            .values
            .get(&epc::SELF_NODE_INSTANCES)
            .and_then(|edt| frame::instance_list(edt))
            .ok_or("no object list (0xD6)")?;
        let node_manufacturer = profile
            .values
            .get(&epc::MANUFACTURER)
            .and_then(|edt| manufacturer(edt));
        let mut id = profile
            .values
            .get(&epc::IDENTIFICATION)
            .and_then(|edt| identification(edt));

        let mut objects = Vec::new();
        for eoj in listed
            .into_iter()
            .filter(|eoj| !classes::is_skipped(eoj.class))
            .take(MAX_OBJECTS)
        {
            match self.object(eoj).await {
                Ok((object, object_id)) => {
                    id = id.or(object_id);
                    objects.push(object);
                }
                Err(ObjectError::Skip(why)) => tracing::info!(
                    "ECHONET Lite object {eoj:?} at {} skipped: {why}",
                    self.link.addr.ip()
                ),
                Err(ObjectError::Retry(why)) => return Err(format!("object {eoj:?}: {why}")),
            }
        }
        let id = id.ok_or("no identification number (0x83)")?;
        Ok(Setup {
            id,
            manufacturer: node_manufacturer,
            objects,
        })
    }

    async fn object(&mut self, eoj: Eoj) -> Result<(Object, Option<String>), ObjectError> {
        let asked = [
            epc::GET_MAP,
            epc::SET_MAP,
            epc::INF_MAP,
            epc::MANUFACTURER,
            epc::PRODUCT_CODE,
            epc::IDENTIFICATION,
        ];
        let answer = self.get(eoj, &asked, self.timing.setup, true).await;
        if answer.silent {
            return Err(ObjectError::Skip("no response".into()));
        }
        let map = |code: u8| {
            answer
                .values
                .get(&code)
                .and_then(|edt| frame::property_map(edt))
        };
        let get_map = map(epc::GET_MAP)
            .ok_or_else(|| ObjectError::Skip("no Get property map (0x9F)".into()))?;
        let mut object = Object {
            eoj,
            manufacturer: answer
                .values
                .get(&epc::MANUFACTURER)
                .and_then(|edt| manufacturer(edt)),
            product: answer
                .values
                .get(&epc::PRODUCT_CODE)
                .and_then(|edt| product(edt)),
            set_map: map(epc::SET_MAP).unwrap_or_default(),
            inf_map: map(epc::INF_MAP).unwrap_or_default(),
            get_map,
            context: Context::default(),
        };
        let id = answer
            .values
            .get(&epc::IDENTIFICATION)
            .and_then(|edt| identification(edt));
        let setup: Vec<u8> = classes::class(eoj.class)
            .map(|class| class.setup)
            .unwrap_or_default()
            .iter()
            .copied()
            .filter(|code| object.get_map.contains(code))
            .collect();
        if !setup.is_empty() {
            let answer = self.get(eoj, &setup, self.timing.setup, true).await;
            if setup.contains(&classes::BOARD_ENERGY_UNIT) {
                // Listed but not read: without it every energy total would be off by a power of
                // ten, so the node's setup fails and is tried again rather than guessing.
                let exponent = answer
                    .values
                    .get(&classes::BOARD_ENERGY_UNIT)
                    .and_then(|edt| classes::energy_exponent(edt))
                    .ok_or(ObjectError::Retry(
                        "energy unit (0xC2) listed but not read".into(),
                    ))?;
                object.context.energy_exponent = Some(exponent);
            }
        }
        Ok((object, id))
    }

    fn next_tid(&mut self) -> u16 {
        // Below 0x8000, which is the search's.
        self.tid = self.tid.wrapping_add(1) & 0x7FFF;
        self.tid
    }

    /// Sends `frame` and waits for the answer to it. Notifications that arrive meanwhile are
    /// held for after.
    async fn request(&mut self, frame: Frame, wait: Duration) -> Option<Frame> {
        let deadline = Instant::now() + wait;
        if let Err(error) = self
            .link
            .socket
            .send_to(&frame.encode(), self.link.addr)
            .await
        {
            tracing::debug!("a request to an ECHONET Lite node couldn't be sent: {error}");
            return None;
        }
        loop {
            let received = tokio::time::timeout_at(deadline, self.link.inbox.recv()).await;
            let answer = match received {
                Ok(Some(answer)) => answer,
                Ok(None) | Err(_) => return None,
            };
            if answer.tid == frame.tid && answer.seoj == frame.deoj && is_answer(answer.esv) {
                return Some(answer);
            }
            if is_notification(answer.esv) {
                // Bounded like the inbox: a sender that floods notifications during a request
                // loses its oldest ones, never memory.
                if self.held.len() >= HELD {
                    self.held.pop_front();
                }
                self.held.push_back(answer);
            }
        }
    }

    /// Asks `eoj` for `epcs`, as many at once as it has shown it takes. While `learning` (setting
    /// up), a request that goes unanswered or comes back all empty is split and asked again.
    async fn get(&mut self, eoj: Eoj, epcs: &[u8], wait: Duration, learning: bool) -> Answer {
        let mut answer = Answer {
            silent: true,
            ..Answer::default()
        };
        // Each batch, and whether it came from halving a bigger one the node didn't take.
        let mut queue: VecDeque<(Vec<u8>, bool)> = VecDeque::new();
        let wanted: Vec<u8> = epcs
            .iter()
            .copied()
            .filter(|code| *code != FAULT_STATUS)
            .collect();
        let limit = self.limits.get(&eoj).copied().unwrap_or(FIRST_BATCH);
        queue.extend(
            wanted
                .chunks(limit.max(1))
                .map(|batch| (batch.to_vec(), false)),
        );
        while let Some((batch, halved)) = queue.pop_front() {
            // A limit learned meanwhile applies to what is still waiting.
            if let Some(&limit) = self.limits.get(&eoj)
                && batch.len() > limit.max(1)
            {
                for chunk in batch.chunks(limit.max(1)).rev() {
                    queue.push_front((chunk.to_vec(), false));
                }
                continue;
            }
            let tid = self.next_tid();
            let Some(reply) = self.request(Frame::get(tid, eoj, &batch), wait).await else {
                // Not even one property answered, and nothing heard yet: it isn't there, and
                // halving further would only wait longer.
                if answer.silent && batch.len() == 1 {
                    answer.missing.extend(batch);
                    answer
                        .missing
                        .extend(queue.drain(..).flat_map(|(batch, _)| batch));
                    break;
                }
                if learning && batch.len() > 1 {
                    let (first, second) = batch.split_at(batch.len().div_ceil(2));
                    queue.push_front((second.to_vec(), true));
                    queue.push_front((first.to_vec(), true));
                } else {
                    answer.missing.extend(batch);
                }
                continue;
            };
            let known = self.limits.contains_key(&eoj);
            let answered: Vec<&Property> = reply
                .properties
                .iter()
                .filter(|property| batch.contains(&property.epc))
                .collect();
            let all_empty = answered.iter().all(|property| property.edt.is_empty());
            if learning && !known && batch.len() > 1 && all_empty {
                let (first, second) = batch.split_at(batch.len().div_ceil(2));
                queue.push_front((second.to_vec(), true));
                queue.push_front((first.to_vec(), true));
                continue;
            }
            answer.silent = false;
            // A device that took fewer than asked answers the first few, whether it marks the
            // answer complete (`Get_Res`) or not (`Get_SNA`, as the Mitsubishi SK376U does past
            // ten): the rest go again.
            let taken = reply.properties.len().min(batch.len());
            let cut_short = taken > 0 && taken < batch.len();
            if cut_short {
                queue.push_front((batch[taken..].to_vec(), false));
            }
            // The limit is learned only where the node showed it: an answer cut short is at most
            // what it takes, and a halved batch it answered after refusing the bigger one is at
            // least what it takes (the odd half may be smaller). A short request answered in full
            // says nothing.
            // A cut-short answer teaches the limit at any time, not only while setting up: it can
            // only lower it, and a poll asks more than setup ever did.
            if cut_short {
                let limit = self.limits.entry(eoj).or_insert(taken);
                *limit = (*limit).min(taken);
            } else if learning && halved && taken == batch.len() {
                let limit = self.limits.entry(eoj).or_insert(taken);
                *limit = (*limit).max(taken);
            }
            for property in answered {
                if property.edt.is_empty() {
                    answer.missing.insert(property.epc);
                } else {
                    answer.values.insert(property.epc, property.edt.clone());
                }
            }
        }
        answer
    }

    /// Sends a person's command and answers it with what the node said.
    async fn set(&mut self, command: Command) -> bool {
        let left = command.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            command.call.reply(Err(ServiceError::unavailable(
                "The ECHONET Lite device was busy. The command was not sent.",
            )));
            return true;
        }
        let tid = self.next_tid();
        let frame = Frame::set(tid, command.eoj, command.properties.clone());
        let wait = left.min(self.timing.set);
        let Some(reply) = self.request(frame, wait).await else {
            command.call.reply(Err(ServiceError::unavailable(
                "The ECHONET Lite device did not respond.",
            )));
            return true;
        };
        // Set_Res carries each property back empty when it was taken; SetC_SNA carries the ones
        // it refused with their value.
        let refused = reply.esv != esv::SET_RES
            || reply
                .properties
                .iter()
                .any(|property| !property.edt.is_empty());
        if refused {
            command.call.reply(Err(ServiceError::failed(
                "The ECHONET Lite device refused the setting.",
            )));
            return true;
        }
        let caused_by = Some(command.call.call.context.id.clone());
        let commanded = Some(command.call.call.unique_id.clone());
        let values = command
            .properties
            .into_iter()
            .map(|property| (property.epc, property.edt))
            .collect();
        command.call.reply(Ok(()));
        // What the device took. Its next notification or reading says what it then did.
        let event = Event::Read {
            addr: self.link.addr,
            eoj: command.eoj,
            values,
            caused_by,
            commanded,
        };
        self.events.send(event).await.is_ok()
    }

    /// A notification the node sent by itself: its values are a reading. One that asks for an
    /// acknowledgement (`INFC`) gets it.
    async fn notified(&mut self, frame: Frame) -> bool {
        if !is_notification(frame.esv) || frame.seoj == NODE_PROFILE {
            return true;
        }
        if frame.esv == esv::INFC {
            let ack = Frame {
                tid: frame.tid,
                seoj: CONTROLLER,
                deoj: frame.seoj,
                esv: 0x7A,
                properties: frame
                    .properties
                    .iter()
                    .map(|property| Property::ask(property.epc))
                    .collect(),
            };
            let _ = self
                .link
                .socket
                .send_to(&ack.encode(), self.link.addr)
                .await;
        }
        let values: BTreeMap<u8, Vec<u8>> = frame
            .properties
            .into_iter()
            .filter(|property| !property.edt.is_empty())
            .map(|property| (property.epc, property.edt))
            .collect();
        if values.is_empty() {
            return true;
        }
        let event = Event::Read {
            addr: self.link.addr,
            eoj: frame.seoj,
            values,
            caused_by: None,
            commanded: None,
        };
        self.events.send(event).await.is_ok()
    }
}

fn is_answer(esv: u8) -> bool {
    matches!(
        esv,
        esv::GET_RES | esv::GET_SNA | esv::SET_RES | esv::SETC_SNA
    )
}

pub fn is_notification(esv: u8) -> bool {
    matches!(esv, esv::INF | esv::INFC)
}

fn identification(edt: &[u8]) -> Option<String> {
    // A protocol byte and 16 that make it unique; all zeros is "not set".
    if edt.len() != 17 || edt[1..].iter().all(|byte| *byte == 0) {
        return None;
    }
    Some(edt.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn manufacturer(edt: &[u8]) -> Option<u32> {
    let [a, b, c]: [u8; 3] = edt.try_into().ok()?;
    Some(u32::from_be_bytes([0, a, b, c]))
}

/// A product code: up to 12 ASCII characters, padded with spaces or zeros.
fn product(edt: &[u8]) -> Option<String> {
    let text: String = edt
        .iter()
        .take(12)
        .take_while(|byte| **byte != 0)
        .filter(|byte| byte.is_ascii_graphic() || **byte == b' ')
        .map(|byte| char::from(*byte))
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_identification_number_is_its_17_bytes() {
        let mut edt = vec![0xFE, 0x00, 0x00, 0x0B];
        edt.extend([0x12; 13]);
        assert_eq!(identification(&edt).map(|id| id.len()), Some(34));
        assert_eq!(identification(&[0xFE; 16]), None);
        assert_eq!(
            identification(&[0xFE].into_iter().chain([0; 16]).collect::<Vec<u8>>()),
            None
        );
    }

    #[test]
    fn a_product_code_is_trimmed_text() {
        assert_eq!(product(b"HQJP-RA44-5\0").as_deref(), Some("HQJP-RA44-5"));
        assert_eq!(product(b"SK376U      ").as_deref(), Some("SK376U"));
        assert_eq!(product(&[0; 12]), None);
    }

    #[test]
    fn a_manufacturer_code_is_three_bytes() {
        assert_eq!(manufacturer(&[0x00, 0x00, 0x0B]), Some(0x0B));
        assert_eq!(manufacturer(&[0x0B]), None);
    }
}
