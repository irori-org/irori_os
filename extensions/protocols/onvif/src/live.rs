//! A camera's live video, from its RTSP stream to fragmented MP4 (`docs/specs/protocols.md`
//! §5.3).
//!
//! `retina` reads the stream over the RTSP connection itself (TCP, so nothing needs a UDP port
//! opened) and hands over whole frames. Each frame becomes one fragment, sent once the next
//! frame says how long it lasted. The first fragment is always a keyframe, which is where a
//! browser can start.
//!
//! The camera's login goes to RTSP's own Digest challenge, never into the address.

use std::net::IpAddr;
use std::time::Duration;

use futures_util::StreamExt as _;
use irori_fmp4::{self as fmp4, Media, Sample, Track};
use irori_protocol::live::MAX_FRAGMENT;
use irori_protocol::{IncomingLive, LiveFeed};
use retina::client::{Credentials, PlayOptions, Session, SessionOptions, SetupOptions};
use retina::codec::{CodecItem, FrameFormat, ParametersRef};

use crate::flac::{self, Law};
use crate::settings::Login;

/// How long the camera has to answer while the stream is being opened.
const OPENING: Duration = Duration::from_secs(10);
/// How long a running stream may go without a frame before it's taken to have stopped.
const SILENCE: Duration = Duration::from_secs(10);
/// A camera may send a damaged packet now and then (a Tapo C200 packs an unmarked slice in
/// one every few seconds): it's skipped, and the picture holds until the next keyframe. More
/// than this many in [`DAMAGE_WINDOW`] and the stream is taken to be broken.
const MOST_DAMAGE: usize = 5;
const DAMAGE_WINDOW: Duration = Duration::from_secs(30);
/// The longest one frame may last: a camera that pauses doesn't get one frame lasting minutes.
const LONGEST_FRAME_SECS: i64 = 5;
/// The tracks in the MP4.
const VIDEO_TRACK: u32 = 1;
const AUDIO_TRACK: u32 = 2;

/// How a stream ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// Nobody is watching any more.
    Stopped,
    /// The camera refused the login.
    Refused,
    /// Why it couldn't go on, for whoever was watching.
    Failed(String),
}

/// Streams one camera to `live` until nobody watches or it can't go on. `stream` is the RTSP
/// address the camera gave; it's sent to `ip` whatever host it names.
pub async fn run(stream: &str, ip: IpAddr, login: &Login, live: IncomingLive) -> Ended {
    let IncomingLive {
        accepts, mut feed, ..
    } = live;
    let started = std::time::Instant::now();
    let ended = stream_to(stream, ip, login, &accepts, &mut feed).await;
    // Why a stream ended, so a camera that keeps dropping can be told apart from one whose
    // viewers just left.
    if let Ended::Failed(why) = &ended {
        tracing::info!(
            %ip,
            after = format!("{:.0} s", started.elapsed().as_secs_f64()),
            "a camera's live video ended: {why}"
        );
    }
    match &ended {
        Ended::Failed(why) => feed.end(Some(why.clone())),
        Ended::Refused => feed.end(Some("the camera refused its login".into())),
        Ended::Stopped => feed.end(None),
    }
    ended
}

/// A frame waiting to learn how long it lasts.
struct Held {
    /// From the first keyframe, in the clock's ticks.
    at: i64,
    key: bool,
    data: Vec<u8>,
}

async fn stream_to(
    stream: &str,
    ip: IpAddr,
    login: &Login,
    accepts: &[String],
    feed: &mut LiveFeed,
) -> Ended {
    let mut url = match address(stream, ip) {
        Ok(url) => url,
        Err(why) => return Ended::Failed(why),
    };
    let options = SessionOptions::default()
        .creds(Some(Credentials {
            username: login.username.clone(),
            password: login.password.clone(),
        }))
        .user_agent("Irori".to_owned());
    // Never a login the camera would read as it is: the video library answers Basic too, so
    // every stream goes through the relay, which leaves Basic out of what the camera says.
    let camera = std::net::SocketAddr::new(ip, url.port().unwrap_or(554));
    let relay = match crate::relay::start(camera).await {
        Ok(relay) => relay,
        Err(why) => return Ended::Failed(why),
    };
    if url.set_ip_host(relay.here.ip()).is_err() || url.set_port(Some(relay.here.port())).is_err() {
        return Ended::Failed("the camera's video could not be relayed".into());
    }
    let opened = tokio::select! {
        () = feed.closed() => return Ended::Stopped,
        opened = tokio::time::timeout(OPENING, open(url, options, accepts)) => opened,
    };
    let (mut demuxed, streams) = match opened {
        Ok(Ok(opened)) => opened,
        Ok(Err(ended)) => return relay.why().map_or(ended, Ended::Failed),
        Err(_) => return Ended::Failed("the camera's video did not start in time".into()),
    };

    let mut muxer: Option<Muxer> = None;
    let mut damage = Damage::default();
    // After damage, frames that lean on what was lost are left out until a keyframe.
    let mut to_keyframe: Option<std::time::Instant> = None;
    loop {
        let next = tokio::select! {
            () = feed.closed() => return Ended::Stopped,
            next = tokio::time::timeout(SILENCE, demuxed.next()) => next,
        };
        let item = match next {
            Err(_) | Ok(None) => {
                let why = relay.why();
                return Ended::Failed(
                    why.unwrap_or_else(|| "the camera stopped sending video".into()),
                );
            }
            Ok(Some(Err(error))) => {
                if !damage.bearable(std::time::Instant::now()) {
                    tracing::info!(%ip, "a camera's stream failed: {error}");
                    let why = relay.why();
                    return Ended::Failed(
                        why.unwrap_or_else(|| "the camera's video stream broke off".into()),
                    );
                }
                tracing::debug!(%ip, "a damaged packet from a camera, skipped: {error}");
                to_keyframe.get_or_insert_with(std::time::Instant::now);
                continue;
            }
            Ok(Some(Ok(item))) => item,
        };
        let sent = match item {
            CodecItem::VideoFrame(frame) if frame.stream_id() == streams.video => {
                if let Some(since) = to_keyframe {
                    if !frame.is_random_access_point() {
                        continue;
                    }
                    to_keyframe = None;
                    tracing::debug!(%ip, held = ?since.elapsed(), "a camera's video went on at a keyframe");
                }
                let Some(muxer) = muxer.as_mut() else {
                    // Start at a keyframe, with the codecs as the camera describes them now.
                    if !frame.is_random_access_point() {
                        continue;
                    }
                    match Muxer::start(&demuxed, &streams, accepts, &frame, feed) {
                        Ok(started) => muxer = Some(started),
                        Err(ended) => return ended,
                    }
                    continue;
                };
                if frame.has_new_parameters() {
                    // Cameras (a Tapo every few seconds) resend their settings; only a change
                    // of codec or size means the init segment no longer describes the video,
                    // and a page has to start over.
                    let now = video_shape(&demuxed, streams.video);
                    if now.as_ref() != Some(&muxer.shape) {
                        tracing::info!(
                            "a camera's video changed from {:?} to {now:?}",
                            muxer.shape
                        );
                        return Ended::Failed(
                            "the camera changed its video settings; open it again".into(),
                        );
                    }
                }
                muxer.video(&frame, feed)
            }
            CodecItem::AudioFrame(frame)
                if streams.audio.as_ref().map(|audio| audio.index) == Some(frame.stream_id()) =>
            {
                match muxer.as_mut() {
                    Some(muxer) => muxer.audio(&frame, feed),
                    None => continue,
                }
            }
            _ => continue,
        };
        if let Err(ended) = sent {
            return ended;
        }
    }
}

/// When a camera's damaged packets came, to tell an odd one from a broken stream.
#[derive(Default)]
struct Damage(std::collections::VecDeque<std::time::Instant>);

impl Damage {
    /// Counts one more, and says whether the stream can go on.
    fn bearable(&mut self, now: std::time::Instant) -> bool {
        self.0
            .retain(|at| now.saturating_duration_since(*at) < DAMAGE_WINDOW);
        self.0.push_back(now);
        self.0.len() <= MOST_DAMAGE
    }
}

/// Which of the session's streams are being played.
struct Streams {
    video: usize,
    /// The sound, when the camera sends some the page can play.
    audio: Option<Audio>,
}

struct Audio {
    index: usize,
    sound: Sound,
}

/// How a camera's sound gets to the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sound {
    /// AAC, as it comes.
    Aac,
    /// G.711, decoded and written as FLAC.
    G711 { law: Law, rate: u32, channels: u8 },
}

/// Turns frames into fragments, once the init segment is out.
struct Muxer {
    sequence: u32,
    /// The video clock's reading at the first keyframe.
    video_zero: i64,
    video_clock: i64,
    held: Option<Held>,
    /// Where the latest video frame is, from the first keyframe.
    video_at: i64,
    audio: Option<AudioTrack>,
    /// The codec and size the init segment describes.
    shape: Shape,
}

/// A video stream's codec (RFC 6381) and size, in pixels.
type Shape = (String, (u32, u32));

fn video_shape(demuxed: &retina::client::Demuxed, index: usize) -> Option<Shape> {
    match demuxed.streams()[index].parameters() {
        Some(ParametersRef::Video(parameters)) => Some((
            parameters.rfc6381_codec().to_owned(),
            parameters.pixel_dimensions(),
        )),
        _ => None,
    }
}

struct AudioTrack {
    clock: i64,
    /// Set for G.711, which is turned into FLAC on the way.
    flac: Option<(Law, flac::Encoder)>,
    /// The audio clock's reading that lines up with the first keyframe; set by the first
    /// audio frame, from where the video is when it comes.
    zero: Option<i64>,
    /// Where the next frame starts, just after the last one ends.
    next: Option<u64>,
}

impl Muxer {
    /// Sends the init segment and holds the first keyframe.
    fn start(
        demuxed: &retina::client::Demuxed,
        streams: &Streams,
        accepts: &[String],
        frame: &retina::codec::VideoFrame,
        feed: &mut LiveFeed,
    ) -> Result<Self, Ended> {
        let Some(ParametersRef::Video(parameters)) = demuxed.streams()[streams.video].parameters()
        else {
            return Err(Ended::Failed(
                "the camera did not describe its video".into(),
            ));
        };
        let codec = parameters.rfc6381_codec().to_owned();
        let codec_name = codec.clone();
        let family = codec.get(..4).unwrap_or_default();
        if !accepts.iter().any(|accepted| accepted == family) {
            return Err(Ended::Failed(cant_play(family)));
        }
        let sample_entry = parameters
            .mp4_sample_entry()
            .build()
            .map_err(|_| Ended::Failed("the camera's video cannot be put in MP4".into()))?;
        let (width, height) = parameters.pixel_dimensions();
        let video_clock = i64::from(frame.timestamp().clock_rate().get());
        let mut tracks = vec![Track {
            id: VIDEO_TRACK,
            timescale: u32::try_from(video_clock).unwrap_or(90_000),
            media: Media::Video {
                width: u16::try_from(width).unwrap_or(u16::MAX),
                height: u16::try_from(height).unwrap_or(u16::MAX),
            },
            sample_entry,
        }];
        let mut codecs = vec![codec];
        let mut audio = None;
        match streams
            .audio
            .as_ref()
            .map(|audio| (audio.index, audio.sound))
        {
            Some((index, Sound::Aac)) => {
                if let Some(ParametersRef::Audio(parameters)) =
                    demuxed.streams()[index].parameters()
                    && let Some(codec) = parameters.rfc6381_codec()
                    && let Ok(sample_entry) = parameters.mp4_sample_entry().build()
                {
                    let clock = parameters.clock_rate();
                    tracks.push(Track {
                        id: AUDIO_TRACK,
                        timescale: clock,
                        media: Media::Audio,
                        sample_entry,
                    });
                    codecs.push(codec.to_owned());
                    audio = Some(AudioTrack {
                        clock: i64::from(clock),
                        flac: None,
                        zero: None,
                        next: None,
                    });
                }
            }
            Some((
                _,
                Sound::G711 {
                    law,
                    rate,
                    channels,
                },
            )) => {
                if let Some(encoder) = flac::Encoder::new(rate, channels) {
                    tracks.push(Track {
                        id: AUDIO_TRACK,
                        timescale: rate,
                        media: Media::Audio,
                        sample_entry: encoder.sample_entry(),
                    });
                    codecs.push("flac".to_owned());
                    audio = Some(AudioTrack {
                        clock: i64::from(rate),
                        flac: Some((law, encoder)),
                        zero: None,
                        next: None,
                    });
                }
            }
            None => {}
        }
        let codecs: Vec<&str> = codecs.iter().map(String::as_str).collect();
        if feed.init(fmp4::mime(&codecs), fmp4::init(&tracks)).is_err() {
            return Err(Ended::Stopped);
        }
        Ok(Self {
            sequence: 1,
            video_zero: frame.timestamp().timestamp(),
            video_clock,
            held: Some(Held {
                at: 0,
                key: true,
                data: frame.data().to_vec(),
            }),
            video_at: 0,
            audio,
            shape: (codec_name, (width, height)),
        })
    }

    /// Holds this frame, and sends the one before now that it's known how long it lasted.
    fn video(
        &mut self,
        frame: &retina::codec::VideoFrame,
        feed: &mut LiveFeed,
    ) -> Result<(), Ended> {
        let at = frame.timestamp().timestamp() - self.video_zero;
        self.video_at = at;
        let Some(previous) = self.held.replace(Held {
            at,
            key: frame.is_random_access_point(),
            data: frame.data().to_vec(),
        }) else {
            return Ok(());
        };
        let duration = (at - previous.at).clamp(1, LONGEST_FRAME_SECS * self.video_clock);
        let fragment = fmp4::fragment(
            self.next_sequence(),
            VIDEO_TRACK,
            u64::try_from(previous.at).unwrap_or(0),
            &[Sample {
                duration: u32::try_from(duration).unwrap_or(1),
                key: previous.key,
                data: previous.data,
            }],
        );
        if fragment.len() > MAX_FRAGMENT {
            return Err(Ended::Failed(
                "a frame from the camera is too large for live video; use the low-resolution \
                 stream"
                    .into(),
            ));
        }
        feed.fragment(previous.key, fragment)
            .map(|_| ())
            .map_err(|_| Ended::Stopped)
    }

    /// Sends an audio frame straight away: its length is in the frame.
    fn audio(
        &mut self,
        frame: &retina::codec::AudioFrame,
        feed: &mut LiveFeed,
    ) -> Result<(), Ended> {
        let video_clock = self.video_clock;
        let video_at = self.video_at;
        let Some(audio) = self.audio.as_mut() else {
            return Ok(());
        };
        let reading = frame.timestamp().timestamp();
        // Lined up with the video by when it arrives: close enough to watch, without waiting
        // for the camera's clock reports.
        let zero = *audio
            .zero
            .get_or_insert_with(|| reading - video_at * audio.clock / video_clock.max(1));
        let Ok(at) = u64::try_from(reading - zero) else {
            return Ok(());
        };
        let samples = match audio.flac.as_mut() {
            Some((law, encoder)) => {
                let decoded: Vec<i16> = frame.data().iter().map(|byte| law.decode(*byte)).collect();
                encoder
                    .frames(&decoded)
                    .into_iter()
                    .map(|(duration, data)| Sample {
                        duration,
                        key: true,
                        data,
                    })
                    .collect()
            }
            None => vec![Sample {
                duration: frame.frame_length().get(),
                key: true,
                data: frame.data().to_vec(),
            }],
        };
        if samples.is_empty() {
            return Ok(());
        }
        let at = follow(audio.next, at, audio.clock);
        let length: u64 = samples
            .iter()
            .map(|sample| u64::from(sample.duration))
            .sum();
        audio.next = Some(at + length);
        let fragment = fmp4::fragment(self.next_sequence(), AUDIO_TRACK, at, &samples);
        // Not a place to start watching from: that's a video keyframe.
        feed.fragment(false, fragment)
            .map(|_| ())
            .map_err(|_| Ended::Stopped)
    }

    fn next_sequence(&mut self) -> u32 {
        let sequence = self.sequence;
        self.sequence = self.sequence.wrapping_add(1);
        sequence
    }
}

/// Where an audio frame the camera says starts `at` goes: right after the last one (`next`),
/// unless the two are more than half a second apart.
///
/// A camera's sound timestamps wobble: a Reolink's are off by up to a tenth of a second either
/// way, frame to frame. Placed as stamped, the frames overlap or leave gaps, and a browser drops
/// sound at each overlap and goes quiet at each gap, so it sounds choppy. Laid end to end they
/// play smoothly; only a real jump, such as sound lost on the way, moves them back to the stamp.
fn follow(next: Option<u64>, at: u64, clock: i64) -> u64 {
    let slack = u64::try_from(clock / 2).unwrap_or(0);
    match next {
        Some(next) if at.abs_diff(next) <= slack => next,
        _ => at,
    }
}

/// Opens the stream and starts it playing: the frames, and which streams they come from.
async fn open(
    url: url::Url,
    options: SessionOptions,
    accepts: &[String],
) -> Result<(retina::client::Demuxed, Streams), Ended> {
    let mut session = Session::describe(url, options).await.map_err(failed)?;
    let Some(video) = session.streams().iter().position(|stream| {
        stream.media() == "video"
            && (stream.encoding_name().eq_ignore_ascii_case("h264")
                || stream.encoding_name().eq_ignore_ascii_case("h265"))
    }) else {
        return Err(Ended::Failed(
            "the camera's stream has no H.264 or H.265 video".into(),
        ));
    };
    let audio = pick_audio(session.streams(), accepts);
    let setup = || SetupOptions::default().frame_format(FrameFormat::MP4);
    session.setup(video, setup()).await.map_err(failed)?;
    let audio = match audio {
        // Sound is a bonus: a camera that won't send it still shows its video.
        Some(audio) => match session.setup(audio.index, setup()).await {
            Ok(()) => Some(audio),
            Err(error) if error.status_code() == Some(401) => return Err(Ended::Refused),
            Err(_) => None,
        },
        None => None,
    };
    let playing = session.play(PlayOptions::default()).await.map_err(failed)?;
    let demuxed = playing.demuxed().map_err(failed)?;
    Ok((demuxed, Streams { video, audio }))
}

/// The sound to play: AAC as it comes, or G.711 as FLAC, whichever the page can play.
fn pick_audio(streams: &[retina::client::Stream], accepts: &[String]) -> Option<Audio> {
    let accepted = |family: &str| accepts.iter().any(|accepted| accepted == family);
    streams.iter().enumerate().find_map(|(index, stream)| {
        if stream.media() != "audio" {
            return None;
        }
        let sound = sound_of(
            stream.encoding_name(),
            stream.clock_rate_hz(),
            stream.channels().map_or(1, std::num::NonZeroU16::get),
        )?;
        let playable = match sound {
            Sound::Aac => accepted("mp4a"),
            Sound::G711 { .. } => accepted("flac"),
        };
        playable.then_some(Audio { index, sound })
    })
}

/// What a stream's encoding name means here, if it's sound this can send.
fn sound_of(encoding: &str, rate: u32, channels: u16) -> Option<Sound> {
    let law = if encoding.eq_ignore_ascii_case("mpeg4-generic") {
        return Some(Sound::Aac);
    } else if encoding.eq_ignore_ascii_case("pcmu") {
        Law::Mu
    } else if encoding.eq_ignore_ascii_case("pcma") {
        Law::A
    } else {
        return None;
    };
    let channels = u8::try_from(channels)
        .ok()
        .filter(|count| (1..=8).contains(count))?;
    flac::Encoder::new(rate, channels)?;
    Some(Sound::G711 {
        law,
        rate,
        channels,
    })
}

fn failed(error: retina::Error) -> Ended {
    if error.status_code() == Some(401) {
        return Ended::Refused;
    }
    // The error can name the address; it goes to the log, and the page gets a plain reason.
    tracing::debug!("a camera's stream could not be opened: {error}");
    Ended::Failed("the camera's video could not be opened".into())
}

fn cant_play(family: &str) -> String {
    match family {
        "hvc1" | "hev1" => "this browser cannot play H.265, which this camera sends; switch the \
                            camera to H.264, or watch the smaller stream"
            .into(),
        _ => "this browser cannot play the camera's video".into(),
    }
}

/// The camera's RTSP address, sent to `ip` and with no login in it.
pub fn address(stream: &str, ip: IpAddr) -> Result<url::Url, String> {
    let mut url = url::Url::parse(stream.trim())
        .map_err(|_| "the camera gave a video address that cannot be read".to_owned())?;
    if !url.scheme().eq_ignore_ascii_case("rtsp") {
        return Err("the camera gave a video address that is not RTSP".into());
    }
    let host = match ip {
        IpAddr::V6(v6) => format!("[{v6}]"),
        v4 => v4.to_string(),
    };
    url.set_host(Some(&host))
        .map_err(|_| "the camera's video address cannot be used".to_owned())?;
    let _ = url.set_username("");
    let _ = url.set_password(None);
    Ok(url)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sound_frames_are_laid_end_to_end_unless_they_jump() {
        use super::follow;
        assert_eq!(
            follow(None, 500, 16_000),
            500,
            "the first goes where it is stamped"
        );
        assert_eq!(
            follow(Some(1024), 960, 16_000),
            1024,
            "stamped a little early"
        );
        assert_eq!(
            follow(Some(1024), 1924, 16_000),
            1024,
            "stamped a little late"
        );
        assert_eq!(
            follow(Some(1024), 1024 + 9_000, 16_000),
            1024 + 9_000,
            "more than half a second off: sound was lost, so back to the stamp"
        );
        assert_eq!(follow(Some(9_000), 100, 16_000), 100, "and the other way");
    }

    use super::*;

    #[test]
    fn sound_is_aac_as_it_comes_or_g711_as_flac() {
        assert_eq!(sound_of("MPEG4-GENERIC", 16_000, 1), Some(Sound::Aac));
        assert_eq!(
            sound_of("PCMU", 8_000, 1),
            Some(Sound::G711 {
                law: Law::Mu,
                rate: 8_000,
                channels: 1
            })
        );
        assert_eq!(
            sound_of("pcma", 8_000, 2),
            Some(Sound::G711 {
                law: Law::A,
                rate: 8_000,
                channels: 2
            })
        );
        assert_eq!(sound_of("G726-32", 8_000, 1), None);
        assert_eq!(sound_of("PCMU", 8_000, 9), None);
    }

    #[test]
    fn an_odd_damaged_packet_is_borne_but_a_run_of_them_ends_the_stream() {
        let start = std::time::Instant::now();
        let mut damage = Damage::default();
        // One every 8 s, the way a C200 does it, goes on forever.
        for n in 0..20 {
            assert!(damage.bearable(start + Duration::from_secs(8 * n)));
        }
        // A burst is a broken stream.
        let mut damage = Damage::default();
        let bursts: Vec<bool> = (0..=MOST_DAMAGE as u64)
            .map(|n| damage.bearable(start + Duration::from_secs(n)))
            .collect();
        assert_eq!(bursts.iter().filter(|ok| **ok).count(), MOST_DAMAGE);
        assert!(!bursts[MOST_DAMAGE]);
    }

    #[test]
    fn the_video_address_goes_to_the_camera_with_no_login_in_it() {
        let ip: IpAddr = "192.168.68.64".parse().expect("ip");
        let url = address("rtsp://admin:secret@10.9.9.9:554/stream1?x=1", ip).expect("an address");
        assert_eq!(url.as_str(), "rtsp://192.168.68.64:554/stream1?x=1");
        let url = address("rtsp://192.168.68.63/h264Preview_01_sub", ip).expect("an address");
        assert_eq!(url.as_str(), "rtsp://192.168.68.64/h264Preview_01_sub");
        assert!(address("http://cam/stream", ip).is_err());
        assert!(address("not an address", ip).is_err());
    }
}
