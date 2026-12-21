//! ECHONET Lite frames, format 1: what travels over UDP 3610.
//!
//! A frame is a header (`10 81`), a transaction id, the sending and receiving objects, a service
//! (`ESV`: get, set, the answers to them, notifications) and properties, each an `EPC` code with
//! its data (`EDT`). Written from the ECHONET Lite specification, part II, chapter 3.

use std::collections::BTreeSet;
use std::fmt;
use std::net::Ipv4Addr;

/// The port every ECHONET Lite node listens on and answers to.
pub const PORT: u16 = 3610;
/// The group searches and announcements go to.
pub const MULTICAST: Ipv4Addr = Ipv4Addr::new(224, 0, 23, 0);

const EHD1: u8 = 0x10;
/// Format 1: properties listed one by one. Format 2 (anything else) isn't read.
const EHD2: u8 = 0x81;

/// The largest frame read or sent. A device's answer fits a UDP datagram on the local network;
/// anything longer isn't an answer.
pub const MAX_FRAME: usize = 1500;

/// An ECHONET object: a class (a group and a class code) and an instance of it on its node.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Eoj {
    pub class: u16,
    pub instance: u8,
}

impl Eoj {
    pub const fn new(class: u16, instance: u8) -> Self {
        Self { class, instance }
    }

    fn from_bytes(bytes: [u8; 3]) -> Self {
        Self {
            class: u16::from_be_bytes([bytes[0], bytes[1]]),
            instance: bytes[2],
        }
    }

    fn bytes(self) -> [u8; 3] {
        let [group, class] = self.class.to_be_bytes();
        [group, class, self.instance]
    }
}

impl fmt::Debug for Eoj {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04X}{:02X}", self.class, self.instance)
    }
}

impl fmt::Display for Eoj {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04x}{:02x}", self.class, self.instance)
    }
}

/// Every node has one: what it is, and which objects it holds.
pub const NODE_PROFILE: Eoj = Eoj::new(0x0EF0, 0x01);
/// What this extension is to the devices: a controller.
pub const CONTROLLER: Eoj = Eoj::new(0x05FF, 0x01);

/// Services (`ESV`). Requests are `0x6_`, answers `0x7_`, refusals `0x5_`.
pub mod esv {
    pub const SETC_SNA: u8 = 0x51;
    pub const GET_SNA: u8 = 0x52;
    pub const SETC: u8 = 0x61;
    pub const GET: u8 = 0x62;
    pub const SET_RES: u8 = 0x71;
    pub const GET_RES: u8 = 0x72;
    pub const INF: u8 = 0x73;
    pub const INFC: u8 = 0x74;
}

/// Property codes every object or the node profile has.
pub mod epc {
    pub const OPERATION_STATUS: u8 = 0x80;
    pub const IDENTIFICATION: u8 = 0x83;
    pub const POWER: u8 = 0x84;
    pub const ENERGY: u8 = 0x85;
    pub const MANUFACTURER: u8 = 0x8A;
    pub const PRODUCT_CODE: u8 = 0x8C;
    pub const INF_MAP: u8 = 0x9D;
    pub const SET_MAP: u8 = 0x9E;
    pub const GET_MAP: u8 = 0x9F;
    /// The node profile's list of its objects, asked for.
    pub const SELF_NODE_INSTANCES: u8 = 0xD6;
}

#[derive(Clone, PartialEq, Eq)]
pub struct Property {
    pub epc: u8,
    pub edt: Vec<u8>,
}

impl Property {
    pub fn ask(epc: u8) -> Self {
        Self {
            epc,
            edt: Vec::new(),
        }
    }
}

impl fmt::Debug for Property {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02X}=", self.epc)?;
        for byte in &self.edt {
            write!(f, "{byte:02X}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub tid: u16,
    pub seoj: Eoj,
    pub deoj: Eoj,
    pub esv: u8,
    pub properties: Vec<Property>,
}

impl Frame {
    pub fn decode(data: &[u8]) -> Result<Self, &'static str> {
        if data.len() > MAX_FRAME {
            return Err("longer than a frame");
        }
        if data.len() < 12 {
            return Err("shorter than a frame's header");
        }
        if data[0] != EHD1 || data[1] != EHD2 {
            return Err("not an ECHONET Lite format 1 frame");
        }
        let tid = u16::from_be_bytes([data[2], data[3]]);
        let seoj = Eoj::from_bytes([data[4], data[5], data[6]]);
        let deoj = Eoj::from_bytes([data[7], data[8], data[9]]);
        let esv = data[10];
        let count = data[11];
        let mut properties = Vec::with_capacity(usize::from(count));
        let mut at = 12;
        for _ in 0..count {
            let (&epc, &pdc) = data
                .get(at)
                .zip(data.get(at + 1))
                .ok_or("a property is cut short")?;
            let start = at + 2;
            let end = start + usize::from(pdc);
            let edt = data
                .get(start..end)
                .ok_or("a property's data is cut short")?;
            properties.push(Property {
                epc,
                edt: edt.to_vec(),
            });
            at = end;
        }
        Ok(Self {
            tid,
            seoj,
            deoj,
            esv,
            properties,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + self.properties.len() * 4);
        out.extend_from_slice(&[EHD1, EHD2]);
        out.extend_from_slice(&self.tid.to_be_bytes());
        out.extend_from_slice(&self.seoj.bytes());
        out.extend_from_slice(&self.deoj.bytes());
        out.push(self.esv);
        // Never more than 255 properties or 255 bytes of one: what we send is a short list.
        out.push(u8::try_from(self.properties.len()).unwrap_or(u8::MAX));
        for property in self.properties.iter().take(255) {
            out.push(property.epc);
            out.push(u8::try_from(property.edt.len()).unwrap_or(u8::MAX));
            out.extend(property.edt.iter().take(255));
        }
        out
    }

    pub fn get(tid: u16, deoj: Eoj, epcs: &[u8]) -> Self {
        Self {
            tid,
            seoj: CONTROLLER,
            deoj,
            esv: esv::GET,
            properties: epcs.iter().copied().map(Property::ask).collect(),
        }
    }

    pub fn set(tid: u16, deoj: Eoj, properties: Vec<Property>) -> Self {
        Self {
            tid,
            seoj: CONTROLLER,
            deoj,
            esv: esv::SETC,
            properties,
        }
    }
}

/// A property map (`0x9D`, `0x9E`, `0x9F`): which codes an object announces, takes, or answers.
///
/// Up to 15 codes are listed one by one after their count; from 16 on, the count is followed by
/// 16 bytes in which bit `b` of byte `n` stands for code `0x80 + 0x10·b + n`.
pub fn property_map(edt: &[u8]) -> Option<BTreeSet<u8>> {
    let (&count, rest) = edt.split_first()?;
    if count < 16 {
        if rest.len() != usize::from(count) || rest.iter().any(|&epc| epc < 0x80) {
            return None;
        }
        return Some(rest.iter().copied().collect());
    }
    if rest.len() != 16 {
        return None;
    }
    let mut out = BTreeSet::new();
    for (n, byte) in (0u8..).zip(rest) {
        for bit in 0..8u8 {
            if byte & (1 << bit) != 0 {
                out.insert(0x80 + 0x10 * bit + n);
            }
        }
    }
    Some(out)
}

/// The objects a node profile lists (`0xD5` or `0xD6`): a count, then three bytes each.
pub fn instance_list(edt: &[u8]) -> Option<Vec<Eoj>> {
    let (&count, rest) = edt.split_first()?;
    let listed = rest.as_chunks::<3>().0.iter().take(usize::from(count));
    if listed.len() != usize::from(count) {
        return None;
    }
    let mut out: Vec<Eoj> = Vec::new();
    for bytes in listed {
        let eoj = Eoj::from_bytes(*bytes);
        if !out.contains(&eoj) {
            out.push(eoj);
        }
    }
    Some(out)
}

#[cfg(test)]
pub(crate) fn encode_property_map(epcs: &BTreeSet<u8>) -> Vec<u8> {
    let count = u8::try_from(epcs.len()).unwrap_or(u8::MAX);
    if epcs.len() < 16 {
        let mut out = vec![count];
        out.extend(epcs.iter().copied());
        return out;
    }
    let mut bits = [0u8; 16];
    for &epc in epcs {
        let offset = epc - 0x80;
        bits[usize::from(offset & 0x0F)] |= 1 << (offset >> 4);
    }
    let mut out = vec![count];
    out.extend_from_slice(&bits);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(frame: &Frame, epc: u8) -> Option<&[u8]> {
        frame
            .properties
            .iter()
            .find(|property| property.epc == epc && !property.edt.is_empty())
            .map(|property| property.edt.as_slice())
    }

    #[test]
    fn a_get_is_written_as_the_specification_shows() {
        // Part II, 3.2: a controller asking a node profile for its objects.
        let frame = Frame::get(0x0001, NODE_PROFILE, &[epc::SELF_NODE_INSTANCES]);
        assert_eq!(
            frame.encode(),
            [
                0x10, 0x81, 0x00, 0x01, 0x05, 0xFF, 0x01, 0x0E, 0xF0, 0x01, 0x62, 0x01, 0xD6, 0x00
            ]
        );
        assert_eq!(Frame::decode(&frame.encode()), Ok(frame));
    }

    #[test]
    fn an_answer_is_read_with_its_values() {
        let data = [
            0x10, 0x81, 0x12, 0x34, 0x02, 0x79, 0x01, 0x05, 0xFF, 0x01, 0x72, 0x02, 0xE0, 0x02,
            0x01, 0xF4, 0x88, 0x00,
        ];
        let frame = Frame::decode(&data).expect("valid");
        assert_eq!(frame.tid, 0x1234);
        assert_eq!(frame.seoj, Eoj::new(0x0279, 1));
        assert_eq!(frame.esv, esv::GET_RES);
        assert_eq!(value(&frame, 0xE0), Some(&[0x01, 0xF4][..]));
        // An empty value is "no answer", not a value.
        assert_eq!(value(&frame, 0x88), None);
    }

    #[test]
    fn a_broken_frame_is_refused() {
        assert!(Frame::decode(&[0x10, 0x81, 0, 1]).is_err());
        // Format 2 isn't read.
        assert!(Frame::decode(&[0x10, 0x82, 0, 1, 5, 0xFF, 1, 0xE, 0xF0, 1, 0x62, 0]).is_err());
        // Says two properties and carries one.
        let short = [
            0x10, 0x81, 0, 1, 0x02, 0x79, 0x01, 0x05, 0xFF, 0x01, 0x72, 0x02, 0xE0, 0x01, 0x05,
        ];
        assert!(Frame::decode(&short).is_err());
        // A property longer than the frame.
        let long = [
            0x10, 0x81, 0, 1, 0x02, 0x79, 0x01, 0x05, 0xFF, 0x01, 0x72, 0x01, 0xE0, 0x04, 0x05,
        ];
        assert!(Frame::decode(&long).is_err());
        assert!(Frame::decode(&vec![0u8; MAX_FRAME + 1]).is_err());
    }

    #[test]
    fn a_short_property_map_is_a_list() {
        let map = property_map(&[3, 0x80, 0x9F, 0xE0]).expect("valid");
        assert_eq!(map.into_iter().collect::<Vec<_>>(), [0x80, 0x9F, 0xE0]);
        assert_eq!(property_map(&[3, 0x80, 0x9F]), None, "one missing");
        assert_eq!(property_map(&[1, 0x20]), None, "not a property code");
        assert_eq!(
            property_map(&[0]).map(|map| map.len()),
            Some(0),
            "an empty map is a map"
        );
        assert_eq!(property_map(&[]), None, "no data isn't");
    }

    #[test]
    fn a_long_property_map_is_a_bitmap() {
        // 0x80 is bit 0 of byte 0; 0x9F bit 1 of byte 15; 0xF0 bit 7 of byte 0.
        let mut edt = vec![17u8];
        let mut bits = [0u8; 16];
        let codes: Vec<u8> = (0x80..=0x8F).chain([0x9F]).collect();
        for code in &codes {
            let offset = code - 0x80;
            bits[usize::from(offset & 0x0F)] |= 1 << (offset >> 4);
        }
        edt.extend_from_slice(&bits);
        assert_eq!(edt[1], 0b0000_0001);
        assert_eq!(edt[16], 0b0000_0011, "0x8F and 0x9F");
        let map = property_map(&edt).expect("valid");
        assert_eq!(map.into_iter().collect::<Vec<_>>(), codes);
        let every: BTreeSet<u8> = (0x80..=0xFF).collect();
        assert_eq!(
            property_map(&encode_property_map(&every)),
            Some(every.clone())
        );
        assert_eq!(property_map(&edt[..10]), None, "a bitmap is 16 bytes");
    }

    #[test]
    fn an_instance_list_names_each_object_once() {
        let list = instance_list(&[3, 0x02, 0x87, 0x01, 0x05, 0xFF, 0x01, 0x02, 0x87, 0x01])
            .expect("valid");
        assert_eq!(list, [Eoj::new(0x0287, 1), Eoj::new(0x05FF, 1)]);
        assert_eq!(instance_list(&[2, 0x02, 0x87, 0x01]), None);
    }
}
