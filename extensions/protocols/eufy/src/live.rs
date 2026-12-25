//! Live video of one camera, for everybody who watches it (`docs/specs/protocols.md` §5.3).
//!
//! The camera sends one stream however many pages watch. Each page's codecs differ, so each
//! viewer has its own MP4. One fragment holds one frame: a page then shows a frame as soon as it
//! arrives.
//!
//! **These cameras run on a battery, so a stream always ends by itself.** The limit counts from
//! the moment the camera was asked, and it belongs to the camera: another page that starts to
//! watch does not extend it.

use std::time::Duration;

use irori_fmp4::{self as fmp4, Media, Sample, Track};
use irori_protocol::live::MAX_FRAGMENT;
use irori_protocol::{IncomingLive, LiveFeed};
use tokio::time::Instant;

use crate::h26x::{self, Parameters};
use crate::link::Video;

/// How long a sleeping camera has to send its first frame. Waking up and connecting takes ten
/// seconds and more.
pub const OPENING: Duration = Duration::from_secs(35);
/// The core stops waiting for a stream to start after 15 seconds. A feed that closes about then,
/// while the camera is still waking up, was not closed by a person: the stream goes on opening,
/// so the page's "Try again" finds it started.
const CORE_GAVE_UP: Duration = Duration::from_secs(14);
/// How long a running stream may go without a frame.
const SILENCE: Duration = Duration::from_secs(15);
/// Video timestamps count in these.
const TICKS_PER_MS: f64 = 90.0;
/// The longest one frame may last: a camera that pauses doesn't get one frame lasting minutes.
const LONGEST_FRAME: u64 = 5 * 90_000;
/// The first frame's length, before a second one says what a frame lasts: 15 frames a second.
const USUAL_FRAME: u64 = 6_000;

/// A camera that is being watched, or that is starting.
#[derive(Debug)]
pub struct Watch {
    /// The stream's id at the script.
    pub stream: u32,
    opened: Instant,
    limit: Duration,
    last_frame: Option<Instant>,
    viewers: Vec<Viewer>,
    /// Whether anybody has been sent video yet.
    served: bool,
}

impl Watch {
    pub fn new(stream: u32, limit: Duration, now: Instant) -> Self {
        Self {
            stream,
            opened: now,
            limit,
            last_frame: None,
            viewers: Vec::new(),
            served: false,
        }
    }

    pub fn join(&mut self, live: IncomingLive) {
        self.viewers.push(Viewer {
            accepts: live.accepts,
            feed: live.feed,
            muxer: None,
        });
    }

    pub fn frame(&mut self, video: &Video, now: Instant) {
        self.last_frame = Some(now);
        let viewers = std::mem::take(&mut self.viewers);
        self.viewers = viewers
            .into_iter()
            .filter_map(|viewer| viewer.frame(video))
            .collect();
        self.served |= self.viewers.iter().any(|viewer| viewer.muxer.is_some());
    }

    /// Ends it for everybody, with the reason.
    pub fn end(self, why: &str) {
        for viewer in self.viewers {
            viewer.feed.end(Some(why.to_owned()));
        }
    }

    /// Looks at the clock and at who still watches: whether the stream has to stop, and why.
    pub fn over(&mut self, now: Instant) -> Option<Over> {
        self.viewers.retain(|viewer| !viewer.feed.is_closed());
        let running = now.duration_since(self.opened);
        if running >= self.limit {
            return Some(Over::Because(limit_reached(self.limit)));
        }
        match self.last_frame {
            None if running >= OPENING => {
                return Some(Over::Because(
                    "The camera did not send video. It may be out of range of its network, or its \
                     battery may be empty"
                        .into(),
                ));
            }
            Some(at) if now.duration_since(at) >= SILENCE => {
                return Some(Over::Because("The camera stopped sending video".into()));
            }
            _ => {}
        }
        if !self.viewers.is_empty() {
            return None;
        }
        // Nobody watches. That is a reason to stop, unless the core stopped waiting before the
        // camera was awake.
        let trying_again = !self.served && (CORE_GAVE_UP..OPENING).contains(&running);
        (!trying_again).then_some(Over::Unwatched)
    }
}

/// Why a stream has to stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Over {
    /// Nobody watches any more.
    Unwatched,
    /// What to tell those who watch.
    Because(String),
}

fn limit_reached(limit: Duration) -> String {
    let minutes = limit.as_secs().div_ceil(60);
    format!(
        "Live video stopped after {minutes} minute{} to save the camera's battery. Open it again \
         to continue",
        if minutes == 1 { "" } else { "s" }
    )
}

#[derive(Debug)]
struct Viewer {
    accepts: Vec<String>,
    feed: LiveFeed,
    /// Set once the init segment is out, at the first keyframe.
    muxer: Option<Muxer>,
}

impl Viewer {
    /// Sends a frame. `None` when the viewer is gone, or was told why it can't go on.
    fn frame(mut self, video: &Video) -> Option<Self> {
        if self.muxer.is_none() {
            if !video.key {
                return (!self.feed.is_closed()).then_some(self);
            }
            match Muxer::start(video, &self.accepts, &mut self.feed) {
                Ok(muxer) => self.muxer = muxer,
                Err(why) => {
                    self.feed.end(Some(why));
                    return None;
                }
            }
        }
        let Some(muxer) = self.muxer.as_mut() else {
            // A keyframe without its parameter sets: the next one may have them.
            return Some(self);
        };
        match muxer.frame(video, &mut self.feed) {
            Ok(true) => Some(self),
            Ok(false) => None,
            Err(why) => {
                self.feed.end(Some(why));
                None
            }
        }
    }
}

/// Turns frames into fragments.
#[derive(Debug)]
struct Muxer {
    sequence: u32,
    first_ms: f64,
    /// Where the next frame starts, in ticks.
    next: u64,
    parameters: Parameters,
    size: (u16, u16),
    /// The init segment of the current configuration, once it isn't the first one any more. The
    /// feed takes one init segment, but these cameras change their resolution while they stream.
    /// So from the first change on, each keyframe's fragment starts with the init segment: a page
    /// appends both together, and a page that joins later gets the right one too.
    changed: Option<Vec<u8>>,
}

const NOT_READABLE: &str = "The camera's video could not be read";

fn describe(video: &Video, parameters: &Parameters) -> Result<(String, Vec<u8>), String> {
    let (codec, sample_entry) = parameters
        .describe(video.width, video.height)
        .ok_or(NOT_READABLE)?;
    let init = fmp4::init(&[Track {
        id: 1,
        timescale: 90_000,
        media: Media::Video {
            width: video.width,
            height: video.height,
        },
        sample_entry,
    }]);
    Ok((codec, init))
}

impl Muxer {
    /// Sends the init segment. `None` when the keyframe came without its parameter sets.
    fn start(
        video: &Video,
        accepts: &[String],
        feed: &mut LiveFeed,
    ) -> Result<Option<Self>, String> {
        let Some(codec) = video.codec else {
            return Err("The camera sends video in a format that Irori does not support".into());
        };
        if !accepts.iter().any(|accepted| accepted == codec.family()) {
            return Err(match codec {
                h26x::Codec::H264 => "This browser cannot play the camera's video (H.264)".into(),
                h26x::Codec::H265 => {
                    "This browser cannot play the camera's video (H.265). Try another browser, \
                     such as Safari"
                        .into()
                }
            });
        }
        let Some(parameters) = Parameters::find(codec, &video.data) else {
            return Ok(None);
        };
        let (name, init) = describe(video, &parameters)?;
        // A feed that takes nothing is closed; the next frame notices.
        let _ = feed.init(fmp4::mime(&[&name]), init);
        Ok(Some(Self {
            sequence: 1,
            first_ms: video.at_ms,
            next: 0,
            parameters,
            size: (video.width, video.height),
            changed: None,
        }))
    }

    /// Sends one frame. `Ok(false)` when nobody is at the other end.
    fn frame(&mut self, video: &Video, feed: &mut LiveFeed) -> Result<bool, String> {
        let Some(codec) = video.codec else {
            return Err(NOT_READABLE.into());
        };
        let mut data = Vec::new();
        if video.key {
            if let Some(parameters) = Parameters::find(codec, &video.data)
                && (parameters != self.parameters || (video.width, video.height) != self.size)
            {
                self.changed = Some(describe(video, &parameters)?.1);
                self.parameters = parameters;
                self.size = (video.width, video.height);
            }
            if let Some(init) = &self.changed {
                data.extend_from_slice(init);
            }
        }
        let sample = h26x::sample(codec, &video.data);
        if sample.is_empty() {
            return Ok(!feed.is_closed());
        }
        // A frame is sent before the next one says how long it lasted. So it starts where the
        // one before it ended, and lasts until where the clock says it should end: an error in
        // one frame's length is made up in the next.
        let arrived = ((video.at_ms - self.first_ms).max(0.0) * TICKS_PER_MS) as u64;
        let duration = (arrived + USUAL_FRAME)
            .saturating_sub(self.next)
            .clamp(1, LONGEST_FRAME);
        data.extend_from_slice(&fmp4::fragment(
            self.sequence,
            1,
            self.next,
            &[Sample {
                duration: duration as u32,
                key: video.key,
                data: sample,
            }],
        ));
        self.sequence = self.sequence.wrapping_add(1);
        self.next += duration;
        if data.len() > MAX_FRAGMENT {
            return Err("A video frame from the camera is too large for live video".into());
        }
        Ok(feed.fragment(video.key, data).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::h26x::Codec;
    use irori_protocol::LiveChunk;
    use irori_protocol::live::LIVE_QUEUE;
    use tokio::sync::mpsc::Receiver;

    const BIG: &[u8] = include_bytes!("../bridge/fake-sdk/big.h264");
    const SMALL: &[u8] = include_bytes!("../bridge/fake-sdk/small.h264");
    const LIMIT: Duration = Duration::from_secs(120);

    /// The first access unit of a clip: a keyframe with its parameter sets.
    fn keyframe(clip: &[u8], width: u16, height: u16, at_ms: f64) -> Video {
        let second = clip
            .windows(4)
            .skip(8)
            .position(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 9)
            .expect("a second one");
        Video {
            stream: 1,
            key: true,
            codec: Some(Codec::H264),
            width,
            height,
            at_ms,
            data: clip[..second + 8].to_vec(),
        }
    }

    fn delta(at_ms: f64) -> Video {
        Video {
            key: false,
            data: vec![0, 0, 1, 0x41, 1, 2],
            ..keyframe(BIG, 640, 360, at_ms)
        }
    }

    fn live(accepts: &[&str]) -> (IncomingLive, Receiver<LiveChunk>) {
        let (feed, chunks) = LiveFeed::channel(LIVE_QUEUE);
        let live = IncomingLive {
            unique_id: "T8134FAKE000000A1:camera".parse().expect("an id"),
            quality: irori_types::LiveQuality::High,
            accepts: accepts.iter().map(|codec| (*codec).to_owned()).collect(),
            feed,
        };
        (live, chunks)
    }

    fn holds(data: &[u8], kind: &[u8; 4]) -> bool {
        data.windows(4).any(|window| window == kind)
    }

    /// The decode time and the duration of a fragment's only sample.
    fn timing(data: &[u8]) -> (u64, u32) {
        let at = |kind: &[u8; 4]| data.windows(4).position(|w| w == kind).expect("a box") + 4;
        let (tfdt, trun) = (at(b"tfdt") + 4, at(b"trun") + 12);
        (
            u64::from_be_bytes(data[tfdt..tfdt + 8].try_into().expect("8")),
            u32::from_be_bytes(data[trun..trun + 4].try_into().expect("4")),
        )
    }

    #[test]
    fn a_viewer_gets_the_init_segment_and_a_fragment_for_each_frame() {
        let start = Instant::now();
        let mut watch = Watch::new(1, LIMIT, start);
        let (viewer, mut chunks) = live(&["avc1"]);
        watch.join(viewer);
        watch.frame(&delta(0.0), start);
        assert!(chunks.try_recv().is_err(), "nothing before a keyframe");
        for video in [
            keyframe(BIG, 640, 360, 1000.0),
            delta(1066.0),
            delta(1500.0),
            delta(1510.0),
        ] {
            watch.frame(&video, start);
        }
        let Ok(LiveChunk::Init { mime, data }) = chunks.try_recv() else {
            panic!("the init segment first");
        };
        assert!(mime.starts_with("video/mp4; codecs=\"avc1."), "{mime}");
        assert!(holds(&data, b"avcC"));
        let mut next = 0;
        let mut ends = Vec::new();
        for key in [true, false, false, false] {
            let Ok(LiveChunk::Fragment { key: is, data }) = chunks.try_recv() else {
                panic!("a fragment for each frame");
            };
            assert_eq!(is, key);
            assert!(!holds(&data, b"moov"));
            let (at, duration) = timing(&data);
            assert_eq!(at, next, "no gap between two frames");
            next = at + u64::from(duration);
            ends.push(next);
        }
        // Each ends one usual frame after it arrived, whatever the ones before it lasted.
        assert_eq!(
            ends,
            [6_000, 66 * 90 + 6_000, 500 * 90 + 6_000, 510 * 90 + 6_000]
        );
    }

    #[test]
    fn a_new_resolution_brings_its_init_segment_with_every_keyframe_from_then_on() {
        let start = Instant::now();
        let mut watch = Watch::new(1, LIMIT, start);
        let (viewer, mut chunks) = live(&["avc1"]);
        watch.join(viewer);
        for (clip, width, height) in [
            (BIG, 640, 360),
            (BIG, 640, 360),
            (SMALL, 320, 180),
            (SMALL, 320, 180),
            (BIG, 640, 360),
        ] {
            watch.frame(&keyframe(clip, width, height, 0.0), start);
        }
        chunks.try_recv().expect("the init segment");
        let with_init: Vec<bool> = std::iter::from_fn(|| match chunks.try_recv() {
            Ok(LiveChunk::Fragment { data, .. }) => Some(holds(&data, b"moov")),
            _ => None,
        })
        .collect();
        assert_eq!(with_init, [false, false, true, true, true]);
    }

    #[test]
    fn the_limit_belongs_to_the_camera_and_a_second_viewer_does_not_extend_it() {
        let start = Instant::now();
        let mut watch = Watch::new(1, LIMIT, start);
        let (first, _first) = live(&["avc1"]);
        watch.join(first);
        watch.frame(&keyframe(BIG, 640, 360, 0.0), start);
        let late = start + LIMIT - Duration::from_secs(1);
        let (second, _second) = live(&["avc1", "hvc1"]);
        watch.join(second);
        watch.frame(&keyframe(BIG, 640, 360, 0.0), late);
        assert_eq!(watch.over(late), None);
        let Some(Over::Because(why)) = watch.over(start + LIMIT) else {
            panic!("over");
        };
        assert!(
            why.starts_with("Live video stopped after 2 minutes"),
            "{why}"
        );
    }

    #[test]
    fn a_stream_nobody_watches_stops_at_once() {
        let start = Instant::now();
        // While it opens, and while it runs.
        for started in [false, true] {
            let mut watch = Watch::new(1, LIMIT, start);
            let (viewer, chunks) = live(&["avc1"]);
            watch.join(viewer);
            if started {
                watch.frame(&keyframe(BIG, 640, 360, 0.0), start);
            }
            assert_eq!(watch.over(start), None);
            drop(chunks);
            assert_eq!(
                watch.over(start + Duration::from_secs(3)),
                Some(Over::Unwatched)
            );
        }
    }

    #[test]
    fn a_camera_that_wakes_up_late_is_there_for_the_next_try_and_no_longer() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut watch = Watch::new(1, LIMIT, start);
        let (viewer, chunks) = live(&["avc1"]);
        watch.join(viewer);
        drop(chunks);
        assert_eq!(
            watch.over(after(15)),
            None,
            "the core gave up, not the person"
        );
        watch.frame(&keyframe(BIG, 640, 360, 0.0), after(18));
        assert_eq!(watch.over(after(20)), None);
        let (again, chunks) = live(&["avc1"]);
        watch.join(again);
        watch.frame(&keyframe(BIG, 640, 360, 0.0), after(21));
        assert_eq!(watch.over(after(22)), None);
        drop(chunks);
        assert_eq!(watch.over(after(23)), Some(Over::Unwatched));

        // Nobody tried again.
        let mut watch = Watch::new(1, LIMIT, start);
        watch.frame(&keyframe(BIG, 640, 360, 0.0), after(34));
        assert_eq!(watch.over(after(35)), Some(Over::Unwatched));
    }

    #[test]
    fn a_silent_camera_ends_with_a_reason() {
        let start = Instant::now();
        let mut watch = Watch::new(1, LIMIT, start);
        let (viewer, _chunks) = live(&["avc1"]);
        watch.join(viewer);
        assert!(matches!(
            watch.over(start + OPENING),
            Some(Over::Because(_))
        ));
        watch.frame(&keyframe(BIG, 640, 360, 0.0), start + OPENING);
        assert_eq!(watch.over(start + OPENING), None);
        assert!(matches!(
            watch.over(start + OPENING + SILENCE),
            Some(Over::Because(_))
        ));
    }

    #[test]
    fn a_page_that_cannot_play_the_video_is_told_and_others_go_on() {
        let start = Instant::now();
        let mut watch = Watch::new(1, LIMIT, start);
        let (cannot, mut told) = live(&["hvc1"]);
        let (can, mut chunks) = live(&["avc1"]);
        watch.join(cannot);
        watch.join(can);
        watch.frame(&keyframe(BIG, 640, 360, 0.0), start);
        let Ok(LiveChunk::End { error: Some(why) }) = told.try_recv() else {
            panic!("told");
        };
        assert!(why.contains("H.264"), "{why}");
        assert!(matches!(chunks.try_recv(), Ok(LiveChunk::Init { .. })));
        assert_eq!(watch.over(start), None);
    }
}
