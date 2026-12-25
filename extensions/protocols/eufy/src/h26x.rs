//! H.264 and H.265 as a Eufy camera sends them (Annex B: units split by start codes), turned into
//! what MP4 holds: units with their length in front, and a sample entry that describes the codec.
//!
//! ISO/IEC 14496-15 is the reference for the sample entries, H.264 §7.3 and H.265 §7.3 for the
//! parameter sets.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

/// What a decoder needs before the first frame. Two frames with equal parameters belong to the
/// same configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parameters {
    codec: Codec,
    /// H.265 only.
    vps: Vec<u8>,
    sps: Vec<u8>,
    pps: Vec<Vec<u8>>,
}

/// Splits an access unit at its start codes. The units come without them.
pub fn units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= data.len() {
        if data[at..at + 3] == [0, 0, 1] {
            starts.push(at);
            at += 3;
        } else {
            at += 1;
        }
    }
    let mut out = Vec::new();
    for (index, start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(data.len());
        let mut unit = &data[start + 3..end];
        // Zeros at the end are the next start code's fourth byte, or padding: a unit always ends
        // in a byte that isn't zero.
        while let [rest @ .., 0] = unit {
            unit = rest;
        }
        if !unit.is_empty() {
            out.push(unit);
        }
    }
    out
}

impl Codec {
    fn kind(self, unit: &[u8]) -> u8 {
        match self {
            Codec::H264 => unit[0] & 0x1f,
            Codec::H265 => (unit[0] >> 1) & 0x3f,
        }
    }

    /// The codec family as MP4 names it.
    pub fn family(self) -> &'static str {
        match self {
            Codec::H264 => "avc1",
            Codec::H265 => "hvc1",
        }
    }

    /// Whether a unit goes in the sample. Parameter sets are in the sample entry, and unit
    /// delimiters say nothing in MP4.
    fn in_sample(self, unit: &[u8]) -> bool {
        match self {
            Codec::H264 => !matches!(self.kind(unit), 7..=9),
            Codec::H265 => !matches!(self.kind(unit), 32..=35),
        }
    }
}

/// Whether a decoder can start at an access unit. Read from the units themselves: over some
/// connections the library passes on what a packet's header claims, and a browser refuses an
/// ordinary frame that is called a keyframe.
pub fn is_keyframe(codec: Codec, data: &[u8]) -> bool {
    units(data).into_iter().any(|unit| match codec {
        Codec::H264 => codec.kind(unit) == 5,
        // IDR, clean random access and broken link pictures.
        Codec::H265 => (16..=21).contains(&codec.kind(unit)),
    })
}

/// An access unit as MP4 holds it: each unit after its length.
pub fn sample(codec: Codec, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    for unit in units(data) {
        if codec.in_sample(unit) {
            out.extend_from_slice(&(unit.len() as u32).to_be_bytes());
            out.extend_from_slice(unit);
        }
    }
    out
}

impl Parameters {
    /// The parameter sets in an access unit, when it has all it needs.
    pub fn find(codec: Codec, data: &[u8]) -> Option<Self> {
        let mut found = Self {
            codec,
            vps: Vec::new(),
            sps: Vec::new(),
            pps: Vec::new(),
        };
        let (vps, sps, pps) = match codec {
            Codec::H264 => (None, 7, 8),
            Codec::H265 => (Some(32), 33, 34),
        };
        for unit in units(data) {
            let kind = codec.kind(unit);
            if Some(kind) == vps {
                found.vps = unit.to_vec();
            } else if kind == sps {
                found.sps = unit.to_vec();
            } else if kind == pps && !found.pps.iter().any(|known| known == unit) {
                found.pps.push(unit.to_vec());
            }
        }
        let whole = found.sps.len() >= 4
            && !found.pps.is_empty()
            && (codec == Codec::H264 || !found.vps.is_empty())
            // Lengths are 16 bits in the sample entry, and the count of H.264's is 8.
            && found.pps.len() <= 16
            && found.pps.iter().chain([&found.sps, &found.vps]).all(|set| set.len() < 4096);
        whole.then_some(found)
    }

    /// The codec as RFC 6381 names it (`avc1.4d401f`), and its MP4 sample entry. `None` when the
    /// parameter sets can't be read.
    pub fn describe(&self, width: u16, height: u16) -> Option<(String, Vec<u8>)> {
        let (name, kind, record) = match self.codec {
            Codec::H264 => {
                let [_, profile, constraints, level, ..] = self.sps[..] else {
                    return None;
                };
                (
                    format!("avc1.{profile:02x}{constraints:02x}{level:02x}"),
                    (b"avc1", b"avcC"),
                    self.avc_record(profile, constraints, level),
                )
            }
            Codec::H265 => {
                let sps = Hevc::read(&self.sps)?;
                (sps.name(), (b"hvc1", b"hvcC"), self.hevc_record(&sps))
            }
        };
        let mut body = Vec::new();
        body.extend_from_slice(&[0; 6]);
        body.extend_from_slice(&1u16.to_be_bytes()); // data reference index
        body.extend_from_slice(&[0; 16]);
        body.extend_from_slice(&width.to_be_bytes());
        body.extend_from_slice(&height.to_be_bytes());
        body.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // 72 dpi
        body.extend_from_slice(&0x0048_0000u32.to_be_bytes());
        body.extend_from_slice(&[0; 4]);
        body.extend_from_slice(&1u16.to_be_bytes()); // one frame a sample
        body.extend_from_slice(&[0; 32]); // compressor name
        body.extend_from_slice(&0x0018u16.to_be_bytes()); // depth
        body.extend_from_slice(&0xffffu16.to_be_bytes());
        put_box(&mut body, kind.1, &record);
        let mut entry = Vec::new();
        put_box(&mut entry, kind.0, &body);
        Some((name, entry))
    }

    /// `AVCDecoderConfigurationRecord`, ISO/IEC 14496-15 §5.3.3.
    fn avc_record(&self, profile: u8, constraints: u8, level: u8) -> Vec<u8> {
        let mut out = vec![1, profile, constraints, level, 0xff, 0xe1];
        put_set(&mut out, &self.sps);
        out.push(self.pps.len() as u8);
        for pps in &self.pps {
            put_set(&mut out, pps);
        }
        // The High profiles add their chroma format and depth. Cameras send 4:2:0 in 8 bits.
        if matches!(profile, 100 | 110 | 122 | 144) {
            out.extend_from_slice(&[0xfd, 0xf8, 0xf8, 0]);
        }
        out
    }

    /// `HEVCDecoderConfigurationRecord`, ISO/IEC 14496-15 §8.3.3.
    fn hevc_record(&self, sps: &Hevc) -> Vec<u8> {
        let mut out = vec![1];
        out.extend_from_slice(&sps.profile);
        out.extend_from_slice(&0xf000u16.to_be_bytes()); // spatial segmentation: not said
        out.push(0xfc); // parallelism: not said
        out.push(0xfc | sps.chroma);
        out.push(0xf8 | sps.luma_depth);
        out.push(0xf8 | sps.chroma_depth);
        out.extend_from_slice(&[0, 0]); // frame rate: not said
        // Temporal layers, whether they nest, and 4-byte lengths.
        out.push(((sps.sub_layers + 1) << 3) | (u8::from(sps.nested) << 2) | 3);
        out.push(3);
        for (kind, sets) in [
            (32u8, std::slice::from_ref(&self.vps)),
            (33, std::slice::from_ref(&self.sps)),
            (34, &self.pps),
        ] {
            out.push(0x80 | kind); // all of them are here
            out.extend_from_slice(&(sets.len() as u16).to_be_bytes());
            for set in sets {
                put_set(&mut out, set);
            }
        }
        out
    }
}

fn put_set(out: &mut Vec<u8>, set: &[u8]) {
    out.extend_from_slice(&(set.len() as u16).to_be_bytes());
    out.extend_from_slice(set);
}

fn put_box(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
}

/// What the sample entry needs of an H.265 sequence parameter set.
#[derive(Debug, PartialEq, Eq)]
struct Hevc {
    /// Profile space, tier and profile (1 byte), compatibility (4), constraints (6), level (1).
    profile: [u8; 12],
    sub_layers: u8,
    nested: bool,
    chroma: u8,
    luma_depth: u8,
    chroma_depth: u8,
}

impl Hevc {
    fn read(sps: &[u8]) -> Option<Self> {
        let plain = unescape(sps.get(2..)?);
        let mut bits = Bits {
            data: &plain,
            at: 0,
        };
        bits.take(4)?;
        let sub_layers = bits.take(3)? as u8;
        let nested = bits.take(1)? == 1;
        let mut profile = [0u8; 12];
        for byte in &mut profile {
            *byte = bits.take(8)? as u8;
        }
        let present: Vec<(u32, u32)> = (0..sub_layers)
            .map(|_| Some((bits.take(1)?, bits.take(1)?)))
            .collect::<Option<_>>()?;
        if sub_layers > 0 {
            bits.skip(2 * (8 - usize::from(sub_layers)));
        }
        for (profile, level) in present {
            bits.skip(88 * profile as usize + 8 * level as usize);
        }
        bits.golomb()?; // its id
        let chroma = bits.golomb()?;
        if chroma == 3 {
            bits.take(1)?;
        }
        bits.golomb()?; // width
        bits.golomb()?; // height
        if bits.take(1)? == 1 {
            for _ in 0..4 {
                bits.golomb()?; // cropping
            }
        }
        let small = |value: u32, most: u32| (value <= most).then_some(value as u8);
        Some(Self {
            profile,
            sub_layers,
            nested,
            chroma: small(chroma, 3)?,
            luma_depth: small(bits.golomb()?, 7)?,
            chroma_depth: small(bits.golomb()?, 7)?,
        })
    }

    /// ISO/IEC 14496-15 annex E: `hvc1.1.6.L120.90`.
    fn name(&self) -> String {
        let space = ["", "A", "B", "C"][usize::from(self.profile[0] >> 6)];
        let tier = if self.profile[0] & 0x20 == 0 {
            'L'
        } else {
            'H'
        };
        let compatibility = u32::from_be_bytes([
            self.profile[1],
            self.profile[2],
            self.profile[3],
            self.profile[4],
        ])
        .reverse_bits();
        let mut name = format!(
            "hvc1.{space}{}.{compatibility:x}.{tier}{}",
            self.profile[0] & 0x1f,
            self.profile[11]
        );
        let constraints = &self.profile[5..11];
        let used = constraints.iter().rposition(|byte| *byte != 0);
        for byte in &constraints[..used.map_or(0, |last| last + 1)] {
            name.push_str(&format!(".{byte:x}"));
        }
        name
    }
}

/// Removes the bytes that keep a start code from appearing inside a unit (`00 00 03`).
fn unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for byte in data {
        if zeros >= 2 && *byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if *byte == 0 { zeros + 1 } else { 0 };
        out.push(*byte);
    }
    out
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, count: usize) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            let byte = self.data.get(self.at / 8)?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(value)
    }

    fn skip(&mut self, count: usize) {
        self.at += count;
    }

    /// An unsigned Exp-Golomb number.
    fn golomb(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.take(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.take(zeros)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H264: &[u8] = include_bytes!("../bridge/fake-sdk/small.h264");
    const H265: &[u8] = include_bytes!("../bridge/fake-sdk/small.h265");

    #[test]
    fn units_are_split_at_three_and_four_byte_start_codes() {
        let data = [
            0, 0, 0, 1, 9, 16, 0, 0, 1, 0x65, 1, 0, 2, 0, 0, 0, 1, 0x41, 7,
        ];
        assert_eq!(units(&data), [&[9u8, 16][..], &[0x65, 1, 0, 2], &[0x41, 7]]);
        assert!(units(&[1, 2, 3]).is_empty());
        assert!(units(&[]).is_empty());
    }

    #[test]
    fn a_keyframe_is_known_by_its_units() {
        for (codec, clip, delimiter) in [(Codec::H264, H264, 9), (Codec::H265, H265, 35)] {
            let mut starts: Vec<usize> = (0..clip.len() - 3)
                .filter(|at| {
                    clip[*at..at + 3] == [0, 0, 1] && codec.kind(&clip[at + 3..]) == delimiter
                })
                .collect();
            starts.push(clip.len());
            let keys: Vec<usize> = starts
                .windows(2)
                .enumerate()
                .filter(|(_, unit)| is_keyframe(codec, &clip[unit[0]..unit[1]]))
                .map(|(index, _)| index)
                .collect();
            assert_eq!(keys, [0, 15, 30]);
        }
    }

    #[test]
    fn a_sample_has_lengths_and_no_parameter_sets() {
        let data = [
            0, 0, 1, 9, 16, 0, 0, 1, 0x67, 1, 2, 3, 0, 0, 1, 0x68, 4, 0, 0, 1, 0x65, 5, 6,
        ];
        assert_eq!(sample(Codec::H264, &data), [0, 0, 0, 3, 0x65, 5, 6]);
    }

    #[test]
    fn h264_is_described_from_its_parameter_sets() {
        let parameters = Parameters::find(Codec::H264, H264).expect("in the first unit");
        let (name, entry) = parameters.describe(320, 180).expect("readable");
        assert_eq!(name, "avc1.64000c");
        assert_eq!(&entry[4..8], b"avc1");
        assert_eq!(
            entry.len() as u32,
            u32::from_be_bytes(entry[..4].try_into().expect("4"))
        );
        assert_eq!(&entry[32..36], &[1, 64, 0, 180], "320 by 180");
        let record = entry.windows(4).position(|w| w == b"avcC").expect("avcC") + 4;
        assert_eq!(&entry[record..record + 6], &[1, 0x64, 0, 0x0c, 0xff, 0xe1]);
        assert_eq!(
            &entry[entry.len() - 4..],
            &[0xfd, 0xf8, 0xf8, 0],
            "High adds its format"
        );
    }

    #[test]
    fn h265_is_described_from_its_parameter_sets() {
        let parameters = Parameters::find(Codec::H265, H265).expect("in the first unit");
        let (name, entry) = parameters.describe(320, 180).expect("readable");
        assert_eq!(name, "hvc1.1.6.L60.90");
        let record = entry.windows(4).position(|w| w == b"hvcC").expect("hvcC") + 4;
        assert_eq!(entry[record], 1);
        // 4:2:0, 8 bits and 8 bits.
        assert_eq!(&entry[record + 16..record + 19], &[0xfd, 0xf8, 0xf8]);
        assert_eq!(entry[record + 21] & 3, 3, "4-byte lengths");
        assert_eq!(entry[record + 22], 3, "three kinds of set");
    }

    #[test]
    fn broken_parameter_sets_are_refused_not_a_crash() {
        assert_eq!(Parameters::find(Codec::H264, &H264[..12]), None);
        for length in 0..60 {
            assert!(length >= 13 || Hevc::read(&[0x42; 60][..length]).is_none());
        }
        assert_eq!(unescape(&[0, 0, 3, 0, 0, 3, 3, 1]), [0, 0, 0, 0, 3, 1]);
    }
}
