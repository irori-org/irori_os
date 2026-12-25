//! A made-up River 3 near one of the lab's Bluetooth proxies: the station's side of the login,
//! readings that move, and settings that take what they're told. It works out keys with a made-up
//! key table (`--key-table <file>` writes it), so no real station or key is involved.
//!
//! The codec is the EcoFlow extension's own source, so this shows that the processes work
//! together, not that the codec is right.

// Each side uses its half of the codec.
#[allow(dead_code)]
#[path = "../../../../extensions/protocols/ecoflow/src/curve.rs"]
mod curve;
#[allow(dead_code)]
#[path = "../../../../extensions/protocols/ecoflow/src/wire.rs"]
mod wire;

use esphome_client::types::{
    BluetoothDeviceConnectionResponse, BluetoothDeviceRequestType, BluetoothGattCharacteristic,
    BluetoothGattDescriptor, BluetoothGattGetServicesDoneResponse,
    BluetoothGattGetServicesResponse, BluetoothGattNotifyDataResponse, BluetoothGattNotifyResponse,
    BluetoothGattService, BluetoothGattWriteResponse, BluetoothLeRawAdvertisement, EspHomeMessage,
};
use md5::{Digest as _, Md5};

use wire::{APP, APP_SETTINGS, Cipher, Frame, FrameKind, Frames, MAIN, Packet, RADIO, whole};

pub const SERIAL: &str = "R651TEST00000001";
pub const USER: &str = "1234567890";
const ADDRESS: u64 = 0x02EF_0000_0001;
const WRITE: u32 = 10;
const NOTIFY: u32 = 20;
const CCCD: u32 = 21;

/// The made-up key table, as the extension's own tests make it.
pub fn key_table() -> Vec<u8> {
    (0..65_280_usize)
        .map(|at| (at * 7 + (at >> 8) * 13 + 5) as u8)
        .collect()
}

#[derive(Default)]
pub struct River {
    connected: bool,
    frames: Frames,
    shared: Option<([u8; 20], [u8; 16])>,
    cipher: Option<Cipher>,
    logged_in: bool,
    /// Readings sent so far, which move the input power.
    sent: u16,
}

fn float(field: u32, value: f32) -> Vec<u8> {
    let mut out = whole(field, 0);
    out.pop();
    out[0] |= 5;
    out.extend(value.to_le_bytes());
    out
}

impl River {
    /// Its advert, while nobody is connected to it.
    pub fn advert(&self) -> Option<BluetoothLeRawAdvertisement> {
        let mut data = vec![0x02, 0x01, 0x06, 26, 0xFF, 0xB5, 0xB5, 0x13];
        data.extend(SERIAL.as_bytes());
        data.extend([0x80, 0, 0, 0, 0, 0x38]);
        (!self.connected).then_some(BluetoothLeRawAdvertisement {
            address: ADDRESS,
            rssi: -57,
            address_type: 0,
            data,
        })
    }

    /// What it sends on its own every two seconds.
    pub fn tick(&mut self) -> Vec<EspHomeMessage> {
        if !self.logged_in {
            return Vec::new();
        }
        self.sent = self.sent.wrapping_add(1);
        let watts = 120.0 + f32::from(self.sent % 10);
        self.report([float(3, watts), float(54, watts)].concat())
    }

    /// What the proxy answers to a message about it; `None` for any other message.
    pub fn answer(&mut self, message: &EspHomeMessage) -> Option<Vec<EspHomeMessage>> {
        let address = ADDRESS;
        Some(match message {
            EspHomeMessage::BluetoothDeviceRequest(request) if request.address == ADDRESS => {
                let connected =
                    request.request_type != i32::from(BluetoothDeviceRequestType::Disconnect);
                println!(
                    "River 3: {}",
                    if connected {
                        "connected"
                    } else {
                        "disconnected"
                    }
                );
                *self = River {
                    connected,
                    ..River::default()
                };
                vec![
                    BluetoothDeviceConnectionResponse {
                        address,
                        connected,
                        mtu: 247,
                        error: 0,
                    }
                    .into(),
                ]
            }
            EspHomeMessage::BluetoothGattGetServicesRequest(_) => vec![
                BluetoothGattGetServicesResponse {
                    address,
                    services: vec![BluetoothGattService {
                        characteristics: vec![
                            BluetoothGattCharacteristic {
                                short_uuid: 2,
                                handle: WRITE,
                                properties: 0x08,
                                ..Default::default()
                            },
                            BluetoothGattCharacteristic {
                                short_uuid: 3,
                                handle: NOTIFY,
                                properties: 0x10,
                                descriptors: vec![BluetoothGattDescriptor {
                                    short_uuid: 0x2902,
                                    handle: CCCD,
                                    ..Default::default()
                                }],
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    }],
                }
                .into(),
                BluetoothGattGetServicesDoneResponse { address }.into(),
            ],
            EspHomeMessage::BluetoothGattNotifyRequest(request) => vec![
                BluetoothGattNotifyResponse {
                    address,
                    handle: request.handle,
                }
                .into(),
            ],
            EspHomeMessage::BluetoothGattWriteDescriptorRequest(request) => {
                vec![written(request.handle)]
            }
            EspHomeMessage::BluetoothGattWriteRequest(request) => {
                let mut out = vec![written(request.handle)];
                for frame in self.frames.push(&request.data) {
                    out.extend(match frame.kind {
                        FrameKind::Login => self.exchange(&frame.payload),
                        FrameKind::Packet => self.packet(&frame.payload),
                    });
                }
                out
            }
            _ => return None,
        })
    }

    fn exchange(&mut self, step: &[u8]) -> Vec<EspHomeMessage> {
        if step.first() == Some(&1) {
            let pair = curve::Pair::new([0x42; 20]).expect("a pair");
            let Some(shared) = step
                .get(2..)
                .and_then(|key| key.first_chunk())
                .and_then(|key| pair.shared(key))
            else {
                return Vec::new();
            };
            self.shared = Some((shared, Md5::digest(shared).into()));
            let mut answer = vec![1, 0, 0];
            answer.extend(pair.public);
            return pieces(&Frame::encode(FrameKind::Login, &answer));
        }
        let Some((shared, iv)) = self.shared else {
            return Vec::new();
        };
        let mut plain = vec![0x37; 16];
        plain.extend([0x21, 0x05]);
        let mut answer = vec![2];
        let first = *shared.first_chunk().expect("long enough");
        answer.extend(Cipher::new(first, iv).encrypt(&plain));
        let at = 0x21 * 0x10 + 4 * 0x100;
        let mut key = key_table()[at..at + 16].to_vec();
        key.extend(&plain[..16]);
        self.cipher = Some(Cipher::new(Md5::digest(key).into(), iv));
        pieces(&Frame::encode(FrameKind::Login, &answer))
    }

    fn packet(&mut self, sealed: &[u8]) -> Vec<EspHomeMessage> {
        let packet = self
            .cipher
            .as_ref()
            .and_then(|cipher| Packet::decode(&cipher.decrypt(sealed)));
        let Some(packet) = packet else {
            println!("River 3: a packet it can't read");
            return Vec::new();
        };
        if packet.to == RADIO && packet.set == 0x35 {
            let mut code = 0;
            if packet.id == 0x86 {
                let digest = Md5::digest(format!("{USER}{SERIAL}"));
                let proof: String = digest.iter().map(|b| format!("{b:02X}")).collect();
                code = if packet.payload == proof.as_bytes() {
                    0
                } else {
                    6
                };
                self.logged_in = code == 0;
                println!("River 3: login answered with {code}");
            }
            let answer = Packet::new(RADIO, APP, 0x35, packet.id, vec![code]);
            let mut out = self.seal(&answer.plain());
            if self.logged_in {
                out.extend(self.seal(&Packet::new(RADIO, APP, 0x01, 0x52, Vec::new()).plain()));
                let everything = [
                    float(3, 120.0),
                    float(4, 45.0),
                    float(54, 120.0),
                    float(262, 73.0),
                    float(361, 0.0),
                    float(368, -45.0),
                    whole(202, 1),
                    whole(209, 100),
                    whole(270, 90),
                    whole(271, 10),
                    whole(367, 2),
                    whole(458, 305),
                ];
                out.extend(self.report(everything.concat()));
            }
            return out;
        }
        if self.logged_in && packet.is(APP_SETTINGS, 0xFE, 0x11) {
            let fields = wire::fields(&packet.payload);
            println!("River 3: told to set {fields:?}");
            let mut now = Vec::new();
            for (field, value) in fields {
                let wire::Value::Whole(value) = value else {
                    continue;
                };
                let value = u32::try_from(value).unwrap_or(0);
                now.extend(match field {
                    33 => whole(270, value),
                    34 => whole(271, value),
                    54 => whole(209, value),
                    76 => whole(367, value * 2),
                    _ => continue,
                });
            }
            return self.report(now);
        }
        Vec::new()
    }

    fn report(&self, message: Vec<u8>) -> Vec<EspHomeMessage> {
        self.seal(&Packet::new(MAIN, APP_SETTINGS, 0xFE, 0x15, message).protobuf())
    }

    fn seal(&self, packet: &[u8]) -> Vec<EspHomeMessage> {
        self.cipher.as_ref().map_or_else(Vec::new, |cipher| {
            pieces(&Frame::encode(FrameKind::Packet, &cipher.encrypt(packet)))
        })
    }
}

fn written(handle: u32) -> EspHomeMessage {
    BluetoothGattWriteResponse {
        address: ADDRESS,
        handle,
    }
    .into()
}

/// Notifications, cut small as Bluetooth does.
fn pieces(frame: &[u8]) -> Vec<EspHomeMessage> {
    frame
        .chunks(20)
        .map(|piece| {
            BluetoothGattNotifyDataResponse {
                address: ADDRESS,
                handle: NOTIFY,
                data: piece.to_vec(),
            }
            .into()
        })
        .collect()
}
