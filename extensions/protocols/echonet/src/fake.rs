//! A pretend ECHONET Lite node on a loopback port: a node profile and the objects a test gives
//! it, answering Get and SetC as the specification says a device does. Nothing here is a real
//! device, and the identification numbers, values and models are made up.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use tokio::net::UdpSocket;

use crate::frame::{self, Eoj, Frame, NODE_PROFILE, Property, epc, esv};

#[derive(Debug, Clone)]
pub struct Object {
    pub eoj: Eoj,
    pub values: BTreeMap<u8, Vec<u8>>,
    /// What it takes a Set for.
    pub settable: BTreeSet<u8>,
    /// What it says it announces.
    pub announced: BTreeSet<u8>,
}

impl Object {
    pub fn new(class: u16, values: &[(u8, &[u8])]) -> Self {
        Self {
            eoj: Eoj::new(class, 1),
            values: values
                .iter()
                .map(|(code, edt)| (*code, edt.to_vec()))
                .collect(),
            settable: BTreeSet::new(),
            announced: BTreeSet::new(),
        }
    }

    pub fn settable(mut self, codes: &[u8]) -> Self {
        self.settable.extend(codes);
        self
    }

    /// The Get map: every value it has, and the maps themselves.
    fn get_map(&self) -> BTreeSet<u8> {
        let mut map: BTreeSet<u8> = self.values.keys().copied().collect();
        map.extend([epc::GET_MAP, epc::SET_MAP, epc::INF_MAP]);
        map
    }

    fn get(&self, code: u8) -> Option<Vec<u8>> {
        match code {
            epc::GET_MAP => Some(frame::encode_property_map(&self.get_map())),
            epc::SET_MAP => Some(frame::encode_property_map(&self.settable)),
            epc::INF_MAP => Some(frame::encode_property_map(&self.announced)),
            _ => self.values.get(&code).cloned(),
        }
    }
}

#[derive(Debug, Default)]
pub struct State {
    pub objects: Vec<Object>,
    pub identification: Vec<u8>,
    /// Asks it ignores, as a device without power.
    pub silent: bool,
    /// Asked for more than this at once, it answers every value empty, as some devices do.
    pub most_at_once: Option<usize>,
    /// Asked for more than this at once, it answers only the first this many, marked as not all
    /// answered (`Get_SNA`), as the Mitsubishi SK376U does past ten.
    pub cuts_to: Option<usize>,
    /// Refuses every Set.
    pub refuse_sets: bool,
    /// A Get that asks for any of these goes unanswered, as a dropped datagram.
    pub unanswered: BTreeSet<u8>,
    /// Objects that don't answer, as an inverter asleep at night, while the node itself does.
    pub asleep: BTreeSet<Eoj>,
    /// How many of the next Gets are lost on the way.
    pub lose: usize,
    /// Every Get: the object and the codes asked.
    pub gets: Vec<(Eoj, Vec<u8>)>,
    /// Every Set: the object and what was set.
    pub sets: Vec<(Eoj, Vec<Property>)>,
    /// Who asked last: where its notifications go.
    pub controller: Option<SocketAddr>,
}

pub struct Fake {
    pub address: SocketAddr,
    pub state: Arc<Mutex<State>>,
    socket: Arc<UdpSocket>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// A made-up identification number: protocol byte `FE`, a maker, then `tag` repeated.
pub fn identification(maker: u8, tag: u8) -> Vec<u8> {
    let mut id = vec![0xFE, 0x00, 0x00, maker];
    id.extend([tag; 13]);
    id
}

pub fn id_hex(identification: &[u8]) -> String {
    identification
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub async fn start(identification: Vec<u8>, objects: Vec<Object>) -> Fake {
    let socket = Arc::new(
        UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("a loopback port"),
    );
    let address = socket.local_addr().expect("address");
    let state = Arc::new(Mutex::new(State {
        objects,
        identification,
        ..State::default()
    }));
    let handle = tokio::spawn(serve(Arc::clone(&socket), Arc::clone(&state)));
    Fake {
        address,
        state,
        socket,
        handle,
    }
}

impl Fake {
    pub fn set(&self, eoj: Eoj, code: u8, edt: &[u8]) {
        let mut state = self.state.lock().expect("state");
        if let Some(object) = state.objects.iter_mut().find(|object| object.eoj == eoj) {
            object.values.insert(code, edt.to_vec());
        }
    }

    pub fn silent(&self, silent: bool) {
        self.state.lock().expect("state").silent = silent;
    }

    pub fn sets(&self) -> Vec<(Eoj, Vec<Property>)> {
        self.state.lock().expect("state").sets.clone()
    }

    pub fn gets(&self) -> Vec<(Eoj, Vec<u8>)> {
        self.state.lock().expect("state").gets.clone()
    }

    /// Announces its objects (`INF` of the node profile's `0xD5`) to `to`, as a device does when
    /// it starts.
    pub async fn introduce(&self, to: SocketAddr) {
        let list = {
            let state = self.state.lock().expect("state");
            node_profile(&state)
                .get(epc::SELF_NODE_INSTANCES)
                .unwrap_or_default()
        };
        let frame = Frame {
            tid: 0,
            seoj: NODE_PROFILE,
            deoj: NODE_PROFILE,
            esv: esv::INF,
            properties: vec![Property {
                epc: 0xD5,
                edt: list,
            }],
        };
        let _ = self.socket.send_to(&frame.encode(), to).await;
    }

    /// Sends a notification (`INF`) of a value, as a device does when it changes.
    pub async fn announce(&self, eoj: Eoj, code: u8, edt: &[u8]) {
        let to = self.state.lock().expect("state").controller;
        let Some(to) = to else {
            self.set(eoj, code, edt);
            return;
        };
        self.announce_to(to, eoj, code, edt).await;
    }

    /// The same, to `to`, whether or not it has asked anything yet.
    pub async fn announce_to(&self, to: SocketAddr, eoj: Eoj, code: u8, edt: &[u8]) {
        self.set(eoj, code, edt);
        let frame = Frame {
            tid: 0,
            seoj: eoj,
            deoj: frame::CONTROLLER,
            esv: esv::INF,
            properties: vec![Property {
                epc: code,
                edt: edt.to_vec(),
            }],
        };
        let _ = self.socket.send_to(&frame.encode(), to).await;
    }
}

async fn serve(socket: Arc<UdpSocket>, state: Arc<Mutex<State>>) {
    let mut buffer = vec![0u8; 2048];
    loop {
        let Ok((length, from)) = socket.recv_from(&mut buffer).await else {
            return;
        };
        let Ok(request) = Frame::decode(&buffer[..length]) else {
            continue;
        };
        let reply = answer(&state, from, &request);
        if let Some(reply) = reply {
            let _ = socket.send_to(&reply.encode(), from).await;
        }
    }
}

fn answer(state: &Mutex<State>, from: SocketAddr, request: &Frame) -> Option<Frame> {
    let mut state = state.lock().expect("state");
    if state.silent {
        return None;
    }
    state.controller = Some(from);
    let profile = node_profile(&state);
    let object = if request.deoj == NODE_PROFILE {
        profile
    } else {
        state
            .objects
            .iter()
            .find(|object| object.eoj == request.deoj)?
            .clone()
    };
    let reply = |esv: u8, properties: Vec<Property>| Frame {
        tid: request.tid,
        seoj: request.deoj,
        deoj: request.seoj,
        esv,
        properties,
    };
    match request.esv {
        esv::GET => {
            let codes: Vec<u8> = request.properties.iter().map(|p| p.epc).collect();
            state.gets.push((request.deoj, codes.clone()));
            if state.lose > 0 {
                state.lose -= 1;
                return None;
            }
            if state.asleep.contains(&request.deoj) {
                return None;
            }
            if codes.iter().any(|code| state.unanswered.contains(code)) {
                return None;
            }
            let too_many = state.most_at_once.is_some_and(|most| codes.len() > most);
            let properties: Vec<Property> = codes
                .iter()
                .map(|code| Property {
                    epc: *code,
                    edt: if too_many {
                        Vec::new()
                    } else {
                        object.get(*code).unwrap_or_default()
                    },
                })
                .collect();
            let mut properties = properties;
            let cut = state.cuts_to.is_some_and(|most| properties.len() > most);
            if let Some(most) = state.cuts_to {
                properties.truncate(most);
            }
            let all = !cut && properties.iter().all(|property| !property.edt.is_empty());
            Some(reply(
                if all { esv::GET_RES } else { esv::GET_SNA },
                properties,
            ))
        }
        esv::SETC => {
            state.sets.push((request.deoj, request.properties.clone()));
            let refuse = state.refuse_sets;
            let taken = |property: &Property| !refuse && object.settable.contains(&property.epc);
            let all = request.properties.iter().all(taken);
            let properties = request
                .properties
                .iter()
                .map(|property| Property {
                    epc: property.epc,
                    // Taken ones come back empty; refused ones with their value.
                    edt: if taken(property) {
                        Vec::new()
                    } else {
                        property.edt.clone()
                    },
                })
                .collect();
            if all {
                let eoj = request.deoj;
                if let Some(object) = state.objects.iter_mut().find(|object| object.eoj == eoj) {
                    for property in &request.properties {
                        object.values.insert(property.epc, property.edt.clone());
                    }
                }
            }
            Some(reply(
                if all { esv::SET_RES } else { esv::SETC_SNA },
                properties,
            ))
        }
        _ => None,
    }
}

fn node_profile(state: &State) -> Object {
    let mut instances = vec![u8::try_from(state.objects.len()).unwrap_or(u8::MAX)];
    for object in &state.objects {
        let [group, class] = object.eoj.class.to_be_bytes();
        instances.extend([group, class, object.eoj.instance]);
    }
    let maker = state
        .identification
        .get(1..4)
        .unwrap_or(&[0, 0, 0])
        .to_vec();
    Object::new(
        NODE_PROFILE.class,
        &[
            (epc::IDENTIFICATION, &state.identification),
            (epc::SELF_NODE_INSTANCES, &instances),
            (epc::MANUFACTURER, &maker),
        ],
    )
}

/// The home Home Assistant reads today, with made-up identities: a Mitsubishi electric water
/// heater that takes only its heating mode, a Panasonic distribution board beside its
/// controller, and a Panasonic solar unit beside a generator meter.
pub mod home {
    use super::*;

    pub const HEATER: Eoj = Eoj::new(0x026B, 1);
    pub const BOARD: Eoj = Eoj::new(0x0287, 1);
    pub const SOLAR: Eoj = Eoj::new(0x0279, 1);

    pub fn heater() -> Vec<Object> {
        vec![
            Object::new(
                0x026B,
                &[
                    (0x80, &[0x30]),
                    (0x85, &2_645_088u32.to_be_bytes()),
                    (0x88, &[0x42]),
                    (0x8A, &[0x00, 0x00, 0x06]),
                    (0x8C, b"SK376U      "),
                    (0xB0, &[0x41]),
                    (0xB2, &[0x42]),
                    (0xB3, &[80]),
                    (0xC1, &[71]),
                    (0xC3, &[0x42]),
                    (0xD1, &[41]),
                    (0xE1, &290u16.to_be_bytes()),
                    (0xE2, &370u16.to_be_bytes()),
                ],
            )
            .settable(&[0xB0, 0xD1]),
        ]
    }

    pub fn board() -> Vec<Object> {
        vec![
            Object::new(
                0x0287,
                &[
                    (0x80, &[0x30]),
                    (0x8A, &[0x00, 0x00, 0x0B]),
                    (0x8C, b"HQJP-MUKA-4\0"),
                    (0xB1, &[8]),
                    (0xC0, &13_723_949u32.to_be_bytes()),
                    (0xC1, &5_074_830u32.to_be_bytes()),
                    (0xC2, &[0x03]),
                    (0xC6, &3995i32.to_be_bytes()),
                    (0xC7, &[0x00, 0xD2, 0x00, 0xBB]),
                    (0xC8, &[0x03, 0xED, 0x03, 0xFA]),
                ],
            )
            .settable(&[0xB2, 0xB6]),
            Object::new(0x05FF, &[(0x80, &[0x30]), (0x8A, &[0x00, 0x00, 0x0B])]),
        ]
    }

    pub fn solar() -> Vec<Object> {
        vec![
            Object::new(
                0x0279,
                &[
                    (0x80, &[0x30]),
                    (0x8A, &[0x00, 0x00, 0x0B]),
                    (0x8C, b"HQJP-RA44-5 "),
                    (0xE0, &1520u16.to_be_bytes()),
                    (0xE1, &5_298_548u32.to_be_bytes()),
                ],
            ),
            Object::new(
                0x028E,
                &[
                    (0x80, &[0x31]),
                    (0x8A, &[0x00, 0x00, 0x0B]),
                    (0xD0, &[0; 4]),
                ],
            ),
        ]
    }
}
