//! Screen recording for workspace-shot (`REC` on its private control channel).
//!
//! No portal and no consent dialog: only workspace-shot, which holds the control fd the
//! Core handed it at spawn, can ask for a recording (see [`crate::control`]). No app
//! can reach this, and the frames never pass through the session bus or a socket
//! path another process could open.
//!
//! How it works:
//! - The Core spawns the recorder (`workspace-shot/run-recorder.sh`) with the read end of
//!   a pipe as its stdin. The recorder runs GStreamer (`fdsrc ! gdpdepay ! encoder
//!   ! mp4mux`) and writes `~/Videos/Screencasts/Screencast-<time>.mp4` itself.
//! - Sound is the recorder's job too. The Core only passes on what the user picked
//!   (`--audio`) and when the recording started on the monotonic clock
//!   (`--start-ns`), so the recorder can put the sound on the frames' time line.
//! - The Core also says how big the frames are (`--size`), so the recorder picks an
//!   encoder that takes them. A graphics card may refuse anything under 128 pixels.
//! - A timer on the compositor thread keeps the beat: the screen's refresh rate, at
//!   most 60 per second. The next beat counts from the last one and not from when its
//!   tick was done, and beats that are over are left out ([`newest_beat`]). Each tick
//!   draws the recorded area into a kept offscreen target through the same capture
//!   path screencopy uses. The damage tracker reports what changed: when nothing did,
//!   there is no read-back and no frame, so a still screen costs one damage check per
//!   tick.
//! - The compositor thread never waits for the graphics card. A tick asks it to copy
//!   the changed rectangle into a buffer ([`crate::readback`]), and a later tick
//!   passes the buffer on once the copy is done. A frame has the time of the beat it
//!   was drawn at. Only without OpenGL ES 3, or while the card refuses such copies, does
//!   the tick read the whole area itself.
//! - A writer thread has the one whole frame there is in memory. It converts each
//!   change into it, straight from the graphics card's buffer ([`crate::nv12`]), and
//!   sends the frame down the pipe in GStreamer's data protocol (GDP), which carries a
//!   timestamp per frame. So the video plays back at the speed it was recorded even
//!   though frames come only when something changed. On a still screen it repeats the
//!   last one every [`STILL`], because the muxer takes no sound while it waits for a
//!   picture.
//! - The compositor never waits for the encoder. While the recorder starts or falls
//!   behind, up to [`CUSHION`] of finished frames wait for it, and then the [`POOL`]
//!   buffers fill up. When all are in use the tick draws nothing and counts a dropped
//!   frame. The change is read as soon as a buffer is free, also when the screen is
//!   still by then.
//! - With the recorder, the Core starts the stop control (`workspace-shot/run-indicator.sh`,
//!   [`WorkspaceCore::spawn_rec_indicator`]) and hands it the recording, so workspace-shot can
//!   exit while it runs. The recording ends when its owner's control connection
//!   does, and the screenshot key stops it ([`WorkspaceCore::spawn_shot_ui`]).
//! - A change that gets lost leaves the frame wrong. The changes after it are left out
//!   until a whole picture has come, so the video shows an older picture and never a
//!   mix of two.
//! - Stopping, which locking the screen does too, first tells the recorder when the
//!   recording ended, over a pipe of its own (`WORKSPACE_STOP_FD`). Pictures may still wait
//!   for the encoder then, and until they are written the recorder would go on with the
//!   sound.
//! - Stopping passes on the reads still under way ([`WorkspaceCore::wound_down`]). Then
//!   the writer sends the last frame again with the stop time, so a still screen at
//!   the end is not cut off, and closes the pipe. The recorder sees end of stream,
//!   finishes the file and says where it is.
//!
//! The recorded area is fixed at the start: a screen, a region, or the rectangle a
//! window had when the recording started. Its size never changes, which the encoder
//! needs; a mode change on that screen ends the recording.

use std::io::Write;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use calloop::RegistrationToken;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{ContextId, Renderer};
use smithay::output::Output;
use smithay::utils::{Buffer as BufferCoord, Logical, Rectangle, Size, Transform};

use crate::nv12;
use crate::readback::{Pixels, Reader};
use crate::screenshot::{region_to_upright_rect, CaptureScene, CaptureSink, CaptureTarget};
use crate::state::WorkspaceCore;

/// What a recording records. Global layout coordinates for an area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordWhat {
    /// A whole screen, by connector name.
    Output(String),
    /// A region in global logical coordinates.
    Area(Rectangle<i32, Logical>),
    /// The rectangle a window has when the recording starts (Windows1 id).
    Window(u32),
}

/// Smallest side of a recorded area in pixels. Hardware H.264 encoders refuse tiny
/// frames, and a few pixels is never what the user meant.
pub const MIN_SIDE: i32 = 64;

/// Highest frame rate a recording asks for.
pub const MAX_FPS: u32 = 60;

/// Pictures that may be between the graphics card and the writer thread at once: one
/// the card copies, one the thread converts, and two for when the thread gets its turn
/// late. Each needs a buffer for the whole picture, made when it is first needed.
const POOL: usize = 4;

/// How much memory finished frames may take while they wait for the recorder: 0.4 s of
/// 1440p. The recorder needs 0.2 to 0.5 s to start, longest with sound, and a moment in
/// which other programs keep it from its work costs no pictures.
const CUSHION: usize = 128 * 1024 * 1024;

/// What the pipe to the recorder holds. With the usual 64 KB a picture of 1440p goes
/// through in 230 pieces, and each one has to wake both ends. The kernel lets every
/// program have 1 MB.
const PIPE: i32 = 1024 * 1024;

/// What a recording hears besides the picture. workspace-shot sends what the user picked
/// in its pill; nothing else can ask (the REC verbs exist only on its channel), so
/// the microphone is never on unless the user chose it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordAudio {
    /// Video only.
    #[default]
    None,
    /// What the default output plays.
    Desktop,
    /// What the default output plays and the default microphone, mixed into one track.
    DesktopMic,
}

impl RecordAudio {
    /// The recorder's `--audio` value (run-recorder.sh).
    pub fn arg(self) -> &'static str {
        match self {
            RecordAudio::None => "none",
            RecordAudio::Desktop => "desktop",
            RecordAudio::DesktopMic => "desktop+mic",
        }
    }
}

/// A video encoder already verified by workspace-shot (`run-recorder.sh --probe`).
/// Fixed allowlist matching `run-recorder.sh`, so no arbitrary argument reaches
/// the recorder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordEncoder {
    Vah264,
    X264,
    Openh264,
    Vp9,
    Vp8,
}

impl RecordEncoder {
    /// Parse the encoder name after `+encoder=` on the REC channel.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "vah264enc" => Some(Self::Vah264),
            "x264enc" => Some(Self::X264),
            "openh264enc" => Some(Self::Openh264),
            "vp9enc" => Some(Self::Vp9),
            "vp8enc" => Some(Self::Vp8),
            _ => None,
        }
    }

    /// The recorder's `--encoder` value (run-recorder.sh).
    pub fn arg(self) -> &'static str {
        match self {
            Self::Vah264 => "vah264enc",
            Self::X264 => "x264enc",
            Self::Openh264 => "openh264enc",
            Self::Vp9 => "vp9enc",
            Self::Vp8 => "vp8enc",
        }
    }
}

/// A parsed `REC` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordRequest {
    pub what: RecordWhat,
    pub pointer: bool,
    pub audio: RecordAudio,
    pub encoder: Option<RecordEncoder>,
}

/// Parse the arguments of a `REC` request: flags, then `FULL <output>`,
/// `AREA <x> <y> <w> <h>` or `WINDOW <id>`. The flags are `+pointer` (draw the
/// pointer), `+audio=desktop` or `+audio=desktop+mic`, and `+encoder=<name>`
/// (reuse a probed encoder), each at most once.
pub fn parse_request(args: &[&str]) -> Result<RecordRequest, String> {
    let mut pointer = false;
    let mut audio = None;
    let mut encoder = None;
    let mut rest = args;
    while let Some(flag) = rest.first().filter(|a| a.starts_with('+')) {
        match *flag {
            "+pointer" if !pointer => pointer = true,
            "+audio=desktop" if audio.is_none() => audio = Some(RecordAudio::Desktop),
            "+audio=desktop+mic" if audio.is_none() => audio = Some(RecordAudio::DesktopMic),
            _ if encoder.is_none() && flag.starts_with("+encoder=") => {
                let Some(enc) = RecordEncoder::parse(&flag["+encoder=".len()..]) else {
                    return Err(format!("unknown or repeated flag '{flag}'"));
                };
                encoder = Some(enc);
            }
            _ => return Err(format!("unknown or repeated flag '{flag}'")),
        }
        rest = &rest[1..];
    }
    let what = match rest {
        ["FULL", output] => {
            let ok = !output.is_empty()
                && output
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
            if !ok || output.contains("..") {
                return Err("FULL expects a bare connector name".into());
            }
            RecordWhat::Output((*output).to_string())
        }
        ["AREA", x, y, w, h] => {
            let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
                x.parse::<i32>(),
                y.parse::<i32>(),
                w.parse::<i32>(),
                h.parse::<i32>(),
            ) else {
                return Err("AREA expects four integers".into());
            };
            if w < MIN_SIDE || h < MIN_SIDE {
                return Err(format!(
                    "the area must be at least {MIN_SIDE} by {MIN_SIDE}"
                ));
            }
            RecordWhat::Area(Rectangle::new((x, y).into(), (w, h).into()))
        }
        ["WINDOW", id] => {
            let Ok(id) = id.parse::<u32>() else {
                return Err("WINDOW expects a window id".into());
            };
            RecordWhat::Window(id)
        }
        _ => return Err("expected FULL <output>, AREA <x> <y> <w> <h> or WINDOW <id>".into()),
    };
    Ok(RecordRequest {
        what,
        pointer,
        audio: audio.unwrap_or_default(),
        encoder,
    })
}

/// CLOCK_MONOTONIC in nanoseconds: the clock [`Instant`] reads on Linux and the one
/// GStreamer's system clock uses, so the recorder can put the sound on the same time
/// line as the frames (run-recorder.sh `--start-ns`).
fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes one timespec through a valid pointer.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return 0;
    }
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}

/// The frame interval for a screen refreshing at `refresh_mhz` (smithay's mode
/// refresh, in millihertz): the screen's own rate, at most [`MAX_FPS`]. A screen of
/// 59.95 Hz is recorded at 59.95. At a round 60 the recording and the screen would
/// drift apart, and movement would stumble whenever they pass each other.
pub fn frame_interval(refresh_mhz: i32) -> Duration {
    let max = u64::from(MAX_FPS) * 1000;
    let mhz = u64::try_from(refresh_mhz)
        .ok()
        .filter(|r| *r > 0)
        .map_or(max, |r| r.clamp(1000, max));
    Duration::from_nanos(1_000_000_000_000 / mhz)
}

/// The last beat that is not after `now`, counted from the one at `due`. Beats that a
/// long tick took are left out and never made up for.
fn newest_beat(due: Instant, interval: Duration, now: Instant) -> Instant {
    let late = now.saturating_duration_since(due).as_nanos() / interval.as_nanos().max(1);
    let beats = u32::try_from(late).unwrap_or(u32::MAX);
    due.checked_add(interval.saturating_mul(beats))
        .unwrap_or(now)
}

/// The frame size the encoder gets: H.264 with 4:2:0 chroma needs even sides, so an
/// odd one loses its last row or column.
pub fn even_size(w: i32, h: i32) -> (usize, usize) {
    ((w.max(0) & !1) as usize, (h.max(0) & !1) as usize)
}

/// The pixels of the frames that record `region` of the screen at `screen`, both in
/// global logical coordinates. The capture crops with the same mapping.
fn frame_size(
    output: &Output,
    visible: Transform,
    screen: Rectangle<i32, Logical>,
    region: Rectangle<i32, Logical>,
) -> Option<(usize, usize)> {
    let local = Rectangle::new(region.loc - screen.loc, region.size);
    let pixels = region_to_upright_rect(output, visible, local)?.size;
    Some(even_size(pixels.w, pixels.h))
}

// --- GStreamer data protocol (GDP) framing ---------------------------------------
//
// gdpdepay (gst-plugins-bad) reads a stream of packets, each a 62-byte header and a
// payload. Header fields are big-endian: version 1.0, flags (0: no CRCs), payload
// type, payload length, then for buffers the timestamp, duration, offset,
// offset_end, buffer flags and DTS. A stream starts with a stream-start event, the
// caps and a time segment, as gdppay writes them.

const GDP_HEADER: usize = 62;
const GDP_BUFFER: u16 = 1;
const GDP_CAPS: u16 = 2;
/// GST_DP_PAYLOAD_EVENT_NONE (64) plus GST_EVENT_STREAM_START.
const GDP_STREAM_START: u16 = 0x284e;
/// GST_DP_PAYLOAD_EVENT_NONE (64) plus GST_EVENT_SEGMENT.
const GDP_SEGMENT: u16 = 0x464e;
const CLOCK_NONE: u64 = u64::MAX;

/// The end of a stream without a single picture. No header has version 0, so the recorder
/// fails and says so. At a plain end it would call a file that nothing plays a video.
const NO_PICTURE: [u8; GDP_HEADER] = [0; GDP_HEADER];

/// One packet header.
pub fn gdp_header(ptype: u16, len: u32, pts: u64, duration: u64) -> [u8; GDP_HEADER] {
    let mut h = [0u8; GDP_HEADER];
    h[0] = 1; // major version
    h[1] = 0; // minor version
    h[2] = 0; // flags: no CRCs
    h[4..6].copy_from_slice(&ptype.to_be_bytes());
    h[6..10].copy_from_slice(&len.to_be_bytes());
    h[10..18].copy_from_slice(&pts.to_be_bytes());
    h[18..26].copy_from_slice(&duration.to_be_bytes());
    h[26..34].copy_from_slice(&CLOCK_NONE.to_be_bytes()); // offset
    h[34..42].copy_from_slice(&CLOCK_NONE.to_be_bytes()); // offset_end
                                                          // 42..44: buffer flags, none.
    h[44..52].copy_from_slice(&CLOCK_NONE.to_be_bytes()); // DTS
    h
}

/// The start of a stream of `w` x `h` frames, as [`nv12::Frame`] has them.
pub fn gdp_preamble(w: usize, h: usize, fps: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut packet = |ptype: u16, text: String| {
        let mut payload = text.into_bytes();
        payload.push(0); // the payload is a C string
        out.extend_from_slice(&gdp_header(ptype, payload.len() as u32, 0, 0));
        out.extend_from_slice(&payload);
    };
    packet(
        GDP_STREAM_START,
        "GstEventStreamStart, stream-id=(string)workspace-recording, \
         flags=(GstStreamFlags)GST_STREAM_FLAG_NONE, group-id=(uint)1;"
            .into(),
    );
    packet(
        GDP_CAPS,
        format!(
            "video/x-raw, format=(string)NV12, width=(int){w}, height=(int){h}, \
             framerate=(fraction){fps}/1, pixel-aspect-ratio=(fraction)1/1, \
             interlace-mode=(string)progressive, colorimetry=(string)bt709, \
             chroma-site=(string)mpeg2"
        ),
    );
    packet(
        GDP_SEGMENT,
        "GstEventSegment, segment=(GstSegment)\"segment, \
         flags=(GstSegmentFlags)GST_SEGMENT_FLAG_NONE, rate=(double)1, \
         applied-rate=(double)1, format=(GstFormat)time, base=(guint64)0, \
         offset=(guint64)0, start=(guint64)0, stop=(guint64)18446744073709551615, \
         time=(guint64)0, position=(guint64)0, duration=(guint64)18446744073709551615;\";"
            .into(),
    );
    out
}

// --- The writer thread --------------------------------------------------------------

enum Msg {
    /// The stream's size and rate: sent once, before the first frame.
    Start { w: usize, h: usize, fps: u32 },
    /// What changed in the picture by `pts` nanoseconds.
    Frame { pts: u64, change: Change },
}

/// The changed part of a picture.
struct Change {
    /// Where it goes in the frame, top-down. Comes from [`nv12::Frame::needs`].
    rect: Rectangle<i32, BufferCoord>,
    source: Source,
}

/// RGBA pixels in rows without gaps, the bottom row first, as GL has them.
enum Source {
    /// Still in the graphics card's buffer.
    Read(Pixels),
    /// Read into memory.
    Memory(Lent),
}

/// Memory that goes back over the channel when nobody needs it any more, also when its
/// picture was never used.
struct Lent(Vec<u8>, Sender<Vec<u8>>);

impl Drop for Lent {
    fn drop(&mut self) {
        let _ = self.1.send(std::mem::take(&mut self.0));
    }
}

impl Change {
    /// Put it into `frame`. False when the pixels are gone.
    fn apply(self, frame: &mut nv12::Frame) -> bool {
        match self.source {
            Source::Read(pixels) => pixels
                .read(|from| frame.put(from, self.rect))
                .unwrap_or(false),
            Source::Memory(from) => frame.put(&from.0, self.rect),
        }
    }
}

/// How often a recording that ended looks for its last pictures.
const WIND_DOWN: Duration = Duration::from_millis(4);

/// How often it then looks whether the writer is done with the graphics card's buffers.
const LET_GO: Duration = Duration::from_millis(100);

/// When the graphics card refuses to copy into a buffer, it is asked again after a second,
/// but only so many times. A card that never can would cost a slow frame each time.
const REFUSALS: u32 = 5;
const ASK_AGAIN: Duration = Duration::from_secs(1);

/// After this long without another refusal they no longer count. Reads work by then, or
/// the card would not have been asked for them.
const FORGET: Duration = Duration::from_secs(60);

/// How long the first picture may take. A recording without one ends, or it would run on
/// and record nothing.
const FIRST: Duration = Duration::from_secs(5);

/// How long the video goes without a frame while nothing changes on the screen.
const STILL: Duration = Duration::from_secs(5);

/// The times the writer thread needs.
struct Pace {
    started: Instant,
    frame_ns: u64,
    /// [`STILL`], shorter in tests.
    still: Duration,
}

/// What the writer thread tells the compositor thread.
#[derive(Default)]
struct Shared {
    /// The recorder stopped reading.
    failed: AtomicBool,
    /// A change never arrived, so the frame is wrong until all of it is read again.
    lost: AtomicBool,
    /// The time of the last frame, set once at the stop.
    stop: AtomicU64,
}

/// Write `msgs` to `out` until the channel closes or a write fails (the recorder
/// went away), then the last frame again at the stop time, unless that is 0.
/// While no frame comes, the last one goes out again every `pace.still`.
///
/// This thread has the only whole frame in memory. The changes are converted into it
/// here, so the compositor thread touches no pixels. After one that is lost, only a whole
/// picture makes it right again, and the changes before that are left out.
///
/// A second thread writes, so the graphics card's buffers are free again while the
/// recorder starts or is behind. The two share the frame. It is copied only when a change
/// comes while an older state of it still waits.
fn write_stream(mut out: impl Write + Send, msgs: Receiver<Msg>, shared: Arc<Shared>, pace: Pace) {
    let Ok(Msg::Start { w, h, fps }) = msgs.recv() else {
        let _ = out.write_all(&NO_PICTURE); // the recorder may be gone too
        return;
    };
    let mut picture = Arc::new(nv12::Frame::new(w, h));
    let entire = Rectangle::from_size((w as i32, h as i32).into());
    let room = (CUSHION / picture.bytes().len().max(1)).clamp(1, MAX_FPS as usize);
    let (queue, frames) = std::sync::mpsc::sync_channel::<(u64, Arc<nv12::Frame>)>(room);
    let fail = |e: std::io::Error| {
        tracing::warn!(error = %e, "recording: the recorder stopped reading");
        shared.failed.store(true, Ordering::SeqCst);
    };
    std::thread::scope(|threads| {
        let writer = std::thread::Builder::new()
            .name("workspace-core-recording-pipe".into())
            .spawn_scoped(threads, || {
                let start = gdp_preamble(w, h, fps);
                write_frames(out, &start, frames, pace.frame_ns).unwrap_or_else(fail);
            });
        if let Err(e) = writer {
            return fail(e);
        }
        let mut newest: Option<u64> = None;
        // False once the writer is gone.
        let mut send = |pts: u64, picture: &Arc<nv12::Frame>| {
            // A frame may have been taken just before the last one was repeated. Time
            // never goes back in the video.
            let pts = newest.map_or(pts, |n| pts.max(n + 1_000_000));
            newest = Some(pts);
            queue.send((pts, picture.clone())).is_ok()
        };
        let mut begun = false;
        // False while a change is missing in the picture.
        let mut right = false;
        loop {
            let going = match msgs.recv_timeout(pace.still) {
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    !begun || send(pace.started.elapsed().as_nanos() as u64, &picture)
                }
                Ok(Msg::Start { .. }) => true, // only the first message is one
                Ok(Msg::Frame { change, .. }) if !right && change.rect != entire => true,
                Ok(Msg::Frame { pts, change }) => {
                    right = change.apply(Arc::make_mut(&mut picture));
                    if right {
                        begun = true;
                        send(pts, &picture)
                    } else {
                        shared.lost.store(true, Ordering::SeqCst);
                        true
                    }
                }
            };
            if !going {
                return;
            }
        }
        let pts = shared.stop.load(Ordering::SeqCst);
        if begun && pts > 0 {
            send(pts, &picture);
        }
        // The writer ends when it has written the queue.
        drop(queue);
    });
    drop(picture);
    // glibc would keep the memory of the frames that waited, up to CUSHION, in the
    // compositor for good.
    // SAFETY: malloc_trim(0) is a thread-safe glibc hint that returns free heap pages.
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Write `start` and then every frame with its header, until there are no more.
fn write_frames(
    mut out: impl Write,
    start: &[u8],
    frames: Receiver<(u64, Arc<nv12::Frame>)>,
    frame_ns: u64,
) -> std::io::Result<()> {
    out.write_all(start)?;
    let mut none = true;
    for (pts, frame) in frames {
        none = false;
        let data = frame.bytes();
        out.write_all(&gdp_header(GDP_BUFFER, data.len() as u32, pts, frame_ns))?;
        out.write_all(data)?;
        out.flush()?;
    }
    if none {
        out.write_all(&NO_PICTURE)?;
    }
    Ok(())
}

// --- The recording ------------------------------------------------------------------

/// A recording under way. Lives in [`WorkspaceCore::recording`].
pub struct Recording {
    /// The control connection that started it ([`WorkspaceCore::recording_owner_gone`]).
    owner: u64,
    /// The screen being recorded, by connector (the nested backend has one, and
    /// names it too).
    output: String,
    /// Where that screen was at the start. `region` means another picture once it moves.
    screen: Rectangle<i32, Logical>,
    /// The recorded area in global logical coordinates.
    region: Rectangle<i32, Logical>,
    pointer: bool,
    /// The capture target kept between frames, so each frame redraws only what
    /// changed and an unchanged screen reads nothing back.
    target: Option<CaptureTarget>,
    started: Instant,
    /// When the current tick was due.
    due: Instant,
    interval: Duration,
    fps: u32,
    /// The frame size, from the first capture. Every later frame must match.
    size: Option<(usize, usize)>,
    tx: Option<SyncSender<Msg>>,
    /// The recorder reads from this when the recording ended, if it has sound.
    end: Option<std::io::PipeWriter>,
    /// What changed on the screen and is not on its way to the video yet.
    dirty: Option<Rectangle<i32, BufferCoord>>,
    /// The writer lacks something that changed. Until it gets a whole picture, no other
    /// change goes to it.
    stale: bool,
    /// The reads from the graphics card, from the first capture on.
    reader: Option<Reader<Read>>,
    /// The last time the card refused such a read. Without a `reader`, frames are read the
    /// slow way, straight into `memory`.
    refused: Option<Refused>,
    /// How many reads failed one after another.
    failed: u32,
    memory: Memory,
    shared: Arc<Shared>,
    timer: Option<RegistrationToken>,
    recorder: Option<std::process::Child>,
    frames: u64,
    dropped: u64,
    ticks: u64,
    /// Time the ticks took on the compositor thread, for the log at the stop.
    busy: Duration,
    busiest: Duration,
}

/// What a read from the graphics card is for.
#[derive(Clone, Copy)]
struct Read {
    pts: u64,
    rect: Rectangle<i32, BufferCoord>,
}

/// When and where the graphics card last refused to copy into a buffer.
struct Refused {
    context: ContextId<GlesTexture>,
    at: Instant,
    times: u32,
}

/// The buffers for frames read straight into memory, at most [`POOL`].
struct Memory {
    made: usize,
    spare: Vec<Vec<u8>>,
    back: Receiver<Vec<u8>>,
    done: Sender<Vec<u8>>,
}

impl Memory {
    fn new() -> Self {
        let (done, back) = std::sync::mpsc::channel();
        Self {
            made: 0,
            spare: Vec::new(),
            back,
            done,
        }
    }

    fn room(&mut self) -> bool {
        self.spare.extend(self.back.try_iter());
        !self.spare.is_empty() || self.made < POOL
    }

    fn take(&mut self) -> Option<Vec<u8>> {
        if !self.room() {
            return None;
        }
        self.spare.pop().or_else(|| {
            self.made += 1;
            Some(Vec::new())
        })
    }
}

impl Recording {
    /// Milliseconds since the start.
    pub fn elapsed_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
    }
}

/// The sink of one recording tick: decides from the damage whether to read back, and
/// lets the graphics card copy what changed into a buffer of its own.
struct FrameSink<'a> {
    rec: &'a mut Recording,
    pts: u64,
    /// Set when the frame differs in size from the stream's.
    resized: bool,
    /// Why the recording must end, if it must.
    end: Option<&'static str>,
}

impl CaptureSink for FrameSink<'_> {
    fn damage(
        &mut self,
        damage: &[Rectangle<i32, BufferCoord>],
        frame: Size<i32, BufferCoord>,
    ) -> bool {
        let size = even_size(frame.w, frame.h);
        if size.0 == 0 || size.1 == 0 {
            return false;
        }
        let all = Rectangle::from_size((size.0 as i32, size.1 as i32).into());
        match self.rec.size {
            Some(s) if s != size => {
                self.resized = true;
                return false;
            }
            Some(_) => {}
            None => {
                self.rec.size = Some(size);
                self.rec.start_over();
            }
        }
        self.rec.dirty = union(self.rec.dirty, damage, all);
        self.rec.dirty.is_some() && self.rec.room()
    }

    fn blit_gpu(
        &mut self,
        renderer: &mut GlesRenderer,
        texture: &GlesTexture,
        tex_size: Size<i32, BufferCoord>,
        crop: Rectangle<i32, BufferCoord>,
    ) -> bool {
        let rec = &mut *self.rec;
        // Another graphics card draws this screen now, or a new context does.
        if rec.reader.as_ref().is_some_and(|r| !r.fits(renderer)) {
            rec.reader = None;
            rec.start_over();
        }
        if rec.reader.is_none() && rec.may_ask(renderer) {
            let size = rec.size.map_or(0, |(w, h)| w * h * 4);
            match Reader::new(renderer, POOL, size) {
                Ok(reader) => rec.reader = Some(reader),
                Err(e) => rec.read_slowly(renderer, e),
            }
        }
        let needs = |dirty| nv12::Frame::needs(dirty, rec.size?.0, rec.size?.1);
        let rect = rec.dirty.and_then(needs);
        let (Some(reader), Some(rect)) = (rec.reader.as_mut(), rect) else {
            return true;
        };
        // GL counts rows from the bottom.
        let from = Rectangle::new(
            (
                crop.loc.x + rect.loc.x,
                tex_size.h - crop.loc.y - rect.loc.y - rect.size.h,
            )
                .into(),
            rect.size,
        );
        let read = Read {
            pts: self.pts,
            rect,
        };
        match reader.start(renderer, texture, from, read) {
            Ok(()) => {
                rec.dirty = None;
                false
            }
            Err(e) => {
                rec.read_slowly(renderer, e);
                true
            }
        }
    }

    fn pixels(&mut self, pixels: &[u8], size: Size<i32, BufferCoord>) {
        let rec = &mut *self.rec;
        let Some(Rectangle { size: even, .. }) = rec.whole() else {
            return;
        };
        let Some(mut data) = rec.memory.take() else {
            return;
        };
        // An odd height loses its last row, which comes first here, and an odd width
        // its last column.
        let stride = size.w.max(0) as usize * 4;
        let (row, skip) = (even.w as usize * 4, (size.h - even.h).max(0) as usize);
        data.clear();
        for line in pixels.chunks_exact(stride.max(1)).skip(skip) {
            data.extend_from_slice(&line[..row.min(line.len())]);
        }
        rec.dirty = None;
        let change = Change {
            rect: Rectangle::from_size(even),
            source: Source::Memory(Lent(data, rec.memory.done.clone())),
        };
        self.end = rec.send(self.pts, change);
    }
}

/// The smallest rectangle around `dirty` and `damage`, inside `all`.
fn union(
    dirty: Option<Rectangle<i32, BufferCoord>>,
    damage: &[Rectangle<i32, BufferCoord>],
    all: Rectangle<i32, BufferCoord>,
) -> Option<Rectangle<i32, BufferCoord>> {
    damage
        .iter()
        .filter_map(|r| r.intersection(all))
        .filter(|r| !r.is_empty())
        .chain(dirty)
        .reduce(Rectangle::merge)
}

impl WorkspaceCore {
    /// The screen that holds `what`, its place, and the area to record on it. Both in global
    /// coordinates.
    #[allow(clippy::type_complexity)]
    pub(crate) fn recorded_area(
        &self,
        what: &RecordWhat,
    ) -> Result<(Output, Rectangle<i32, Logical>, Rectangle<i32, Logical>), String> {
        let outputs: Vec<_> = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o).map(|g| (o.clone(), g)))
            .collect();
        let mut on = None;
        let region = match what {
            RecordWhat::Output(name) => outputs
                .iter()
                .find(|(o, _)| o.name() == *name)
                .map(|(_, g)| *g)
                .ok_or_else(|| format!("no screen named {name}"))?,
            RecordWhat::Area(r) => *r,
            RecordWhat::Window(id) => {
                let window = self
                    .space
                    .elements()
                    .find(|w| crate::layout::window_state(w).is_some_and(|s| s.id as u32 == *id))
                    .cloned()
                    .ok_or("that window is not on this workspace")?;
                let loc = self
                    .space
                    .element_location(&window)
                    .ok_or("that window has no place")?;
                // The middle of one in a strip can be over the next screen, which does not
                // show it.
                on = Some(self.output_name_for_window(&window));
                Rectangle::new(loc, window.geometry().size)
            }
        };
        let center =
            region.loc + smithay::utils::Point::from((region.size.w / 2, region.size.h / 2));
        let (output, geo) = outputs
            .iter()
            .find(|(o, g)| match &on {
                Some(name) => o.name() == *name,
                None => g.contains(center),
            })
            .cloned()
            .ok_or("the area is on no screen")?;
        // Clamped to that screen: the capture path crops to it anyway, and the
        // encoder must know the real size from the first frame.
        let region = region.intersection(geo).ok_or("the area is on no screen")?;
        Ok((output, geo, region))
    }

    /// Start a recording. `Ok(())` once the recorder runs and the first frame is
    /// on its way; `Err` says why not.
    pub fn start_recording(&mut self, req: RecordRequest, owner: u64) -> Result<(), String> {
        let RecordRequest {
            what,
            pointer,
            audio,
            encoder,
        } = req;
        if self.recording.is_some() {
            return Err("a recording is already running".into());
        }
        if self.locked() {
            return Err("The session is locked.".into());
        }
        if self.capture_hook.is_none() {
            return Err("this backend cannot capture".into());
        }
        let (output, geo, region) = self.recorded_area(&what)?;
        if region.size.w < MIN_SIDE || region.size.h < MIN_SIDE {
            return Err(format!(
                "the area must be at least {MIN_SIDE} by {MIN_SIDE}"
            ));
        }
        let refresh = output.current_mode().map(|m| m.refresh).unwrap_or(0);
        let interval = frame_interval(refresh);
        let fps = (1.0 / interval.as_secs_f64()).round() as u32;

        // The recorder, with the read end of the pipe as its stdin. Frame times count
        // from `started`; the recorder gets that moment on the monotonic clock to line
        // the sound up with them.
        let script =
            crate::state::component_script("WORKSPACE_RECORDER", "workspace-shot/run-recorder.sh");
        let (reader, writer) = std::io::pipe().map_err(|e| format!("no pipe: {e}"))?;
        // Without the bigger pipe the recording still works.
        // SAFETY: a plain fcntl on a descriptor this function owns.
        if unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETPIPE_SZ, PIPE) } < 0 {
            tracing::debug!("recording: the pipe stays small");
        }
        // A second pipe for the end of the sound: the first one is still full of pictures
        // then.
        let end = (audio != RecordAudio::None).then(std::io::pipe).transpose();
        let (ended, end) = end.map_err(|e| format!("no pipe: {e}"))?.unzip();
        let started = Instant::now();
        let start_ns = monotonic_ns();
        let mut command = std::process::Command::new(&script);
        crate::state::usual_memory_score(&mut command);
        if let Some(ended) = &ended {
            command.env("WORKSPACE_STOP_FD", "3");
            crate::state::inherit_control_fd(&mut command, ended.as_raw_fd());
        }
        command
            .arg("--audio")
            .arg(audio.arg())
            .arg("--start-ns")
            .arg(start_ns.to_string());
        if let Some(enc) = encoder {
            command.arg("--encoder").arg(enc.arg());
        }
        if let Some((w, h)) = frame_size(&output, self.visible_transform(&output), geo, region) {
            command.arg("--size").arg(format!("{w}x{h}"));
        }
        command
            .stdin(std::process::Stdio::from(reader))
            .stdout(std::process::Stdio::null());
        let recorder = command
            .spawn()
            .map_err(|e| format!("could not start the recorder: {e}"))?;
        drop(ended);

        // Room for all pictures that can be on their way, and the start.
        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(POOL + 1);
        let shared = Arc::new(Shared::default());
        let pace = Pace {
            started,
            frame_ns: interval.as_nanos() as u64,
            still: STILL,
        };
        let spawned = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("workspace-core-recording".into())
                .spawn(move || write_stream(writer, rx, shared, pace))
                .map_err(|e| format!("no writer thread: {e}"))
        };
        let timer = spawned.and_then(|_| {
            self.loop_handle
                .insert_source(Timer::immediate(), |_, _, data| data.state.recording_tick())
                .map_err(|e| format!("no timer: {e}"))
        });
        let timer = match timer {
            Ok(timer) => timer,
            Err(e) => {
                // The pipe's write end is gone with the thread or the channel, so the
                // recorder sees the end of its input and exits; reap it later.
                self.recorder_children.push(recorder);
                return Err(e);
            }
        };
        tracing::info!(output = %output.name(), ?region, fps, pointer, audio = audio.arg(), "recording started");
        self.recording = Some(Recording {
            owner,
            output: output.name(),
            screen: geo,
            region,
            pointer,
            target: None,
            started,
            due: started,
            interval,
            fps,
            size: None,
            tx: Some(tx),
            end,
            dirty: None,
            stale: true,
            reader: None,
            refused: None,
            failed: 0,
            memory: Memory::new(),
            shared,
            timer: Some(timer),
            recorder: Some(recorder),
            frames: 0,
            dropped: 0,
            ticks: 0,
            busy: Duration::ZERO,
            busiest: Duration::ZERO,
        });
        crate::usage::count("recording");
        Ok(())
    }

    /// One frame tick. Runs on the compositor thread between frames.
    fn recording_tick(&mut self) -> TimeoutAction {
        let Some(mut rec) = self.recording.take() else {
            return TimeoutAction::Drop;
        };
        let tick_started = Instant::now();
        rec.ticks += 1;
        // Why it ends on its own: the recorder went away (checked once a second,
        // and on every failed write), or its screen did.
        let mut end: Option<&str> = None;
        if rec.shared.failed.load(Ordering::SeqCst) {
            end = Some("the recorder stopped");
        } else if rec.ticks % u64::from(rec.fps.max(1)) == 0 {
            if let Some(child) = rec.recorder.as_mut() {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    end = Some("the recorder exited");
                }
            }
        }
        if end.is_none() {
            let screen = self.space.outputs().find(|o| o.name() == rec.output);
            match screen.and_then(|o| self.space.output_geometry(o)) {
                None => end = Some("its screen was disconnected"),
                Some(now) if now != rec.screen => end = Some("its screen moved or changed size"),
                Some(_) => {}
            }
        }
        if end.is_none() {
            end = self.hand_over(&mut rec);
        }
        let handed_over = tick_started.elapsed();
        if rec.shared.lost.swap(false, Ordering::SeqCst) {
            rec.start_over();
        }
        // This tick may have come late or taken long already.
        rec.due = newest_beat(rec.due, rec.interval, Instant::now());
        // While every buffer is on its way there is nothing to draw for. The next
        // capture still knows what changed since the last one.
        let room = rec.room();
        rec.dropped += u64::from(!room);
        if end.is_none() && room {
            if let Some(hook) = self.capture_hook.clone() {
                let mut target = rec.target.take();
                let scene = CaptureScene {
                    cursor: rec.pointer,
                    upright: true,
                    marks: true,
                };
                let region = Some(rec.region);
                // The beat and not this moment, so the pictures are evenly spaced.
                let pts = rec.due.saturating_duration_since(rec.started).as_nanos() as u64;
                let mut sink = FrameSink {
                    rec: &mut rec,
                    pts,
                    resized: false,
                    end: None,
                };
                // workspace-shot's own surfaces (the stop button) stay out of the video,
                // as they stay out of its screenshots.
                self.capture_hides_shot = true;
                let ok = hook(self, region, scene, &mut target, &mut sink);
                self.capture_hides_shot = false;
                end = sink.end;
                let resized = sink.resized;
                rec.target = target;
                if resized {
                    end = Some("its screen changed size");
                } else if !ok && rec.size.is_none() {
                    end = Some("the first frame could not be captured");
                }
            }
        }
        if end.is_none() && rec.frames == 0 && rec.started.elapsed() > FIRST {
            end = Some("no picture came from the graphics card");
        }
        // What the tick cost the compositor thread: logged at the stop.
        let took = tick_started.elapsed();
        rec.busy += took;
        rec.busiest = rec.busiest.max(took);
        if took > Duration::from_millis(4) {
            tracing::debug!(
                tick = rec.ticks,
                ?took,
                ?handed_over,
                "recording: a long tick"
            );
        }
        if let Some(why) = end {
            tracing::warn!(why, "recording ended");
            self.finish_recording(rec);
            return TimeoutAction::Drop;
        }
        rec.due = newest_beat(rec.due, rec.interval, Instant::now()) + rec.interval;
        let next = rec.due;
        self.recording = Some(rec);
        TimeoutAction::ToInstant(next)
    }

    /// Pass the pictures the graphics card is done with to the writer. Returns why the
    /// recording must end, if it must.
    fn hand_over(&mut self, rec: &mut Recording) -> Option<&'static str> {
        if !rec.reader.as_ref().is_some_and(Reader::reading) {
            return None;
        }
        let (mut end, mut found) = (None, false);
        self.each_renderer(|renderer| {
            if rec.reader.as_ref().is_some_and(|r| r.fits(renderer)) {
                found = true;
                end = rec.hand_over(renderer);
            }
        });
        if !found {
            // The pictures went with their context.
            rec.reader = None;
            rec.start_over();
        }
        end
    }

    /// Run `f` with every renderer that works, whatever screens there are.
    fn each_renderer(&mut self, mut f: impl FnMut(&mut GlesRenderer)) {
        if let Some(backend) = &self.winit_backend {
            if let Ok(mut backend) = backend.try_borrow_mut() {
                f(backend.renderer());
            }
        }
        for backend in self.udev.iter_mut().flat_map(|u| u.backends.values_mut()) {
            // After a reset the old renderer is there until the rebuild.
            let lost = backend.loss.as_ref().is_some_and(|loss| loss.rebuild_due);
            if let Some(renderer) = backend.renderer.as_mut().filter(|_| !lost) {
                f(renderer);
            }
        }
    }

    /// Stop the recording, if one runs: the video ends now. True if one ran.
    pub fn stop_recording(&mut self) -> bool {
        let Some(mut rec) = self.recording.take() else {
            return false;
        };
        if let Some(token) = rec.timer.take() {
            self.loop_handle.remove(token);
        }
        self.finish_recording(rec);
        true
    }

    /// End the stream and let the recorder finish the file. The recorder is not
    /// killed: it needs the end of the stream to write a playable file.
    fn finish_recording(&mut self, mut rec: Recording) {
        let pts = rec.started.elapsed().as_nanos() as u64;
        // First of all, because until the recorder knows, sound goes into the video.
        if let Some(mut end) = rec.end.take() {
            // In one piece, because the recorder reads once. The pipe is empty and has
            // room, so this never waits.
            if let Err(e) = end.write_all(format!("{pts}\n").as_bytes()) {
                tracing::debug!(error = %e, "recording: the recorder was gone before the stop");
            }
        }
        if rec.size.is_some() {
            // The writer repeats the last frame at this time once it has written
            // what is queued. Nothing here waits for a slow encoder.
            rec.shared.stop.store(pts, Ordering::SeqCst);
        }
        tracing::info!(
            frames = rec.frames,
            dropped = rec.dropped,
            secs = rec.started.elapsed().as_secs_f32(),
            tick_avg_ms = rec.busy.as_secs_f64() * 1000.0 / rec.ticks.max(1) as f64,
            tick_max_ms = rec.busiest.as_secs_f64() * 1000.0,
            "recording stopped"
        );
        if let Some(child) = rec.recorder.take() {
            self.recorder_children.push(child);
        }
        rec.target = None;
        // The last pictures can still be on the graphics card, and the writer looks at
        // its buffers until it has copied them.
        let ended = Instant::now();
        if self.wound_down(&mut rec, ended) {
            return;
        }
        let timer = Timer::from_duration(WIND_DOWN);
        let _ = self.loop_handle.insert_source(timer, move |_, _, data| {
            if data.state.wound_down(&mut rec, ended) {
                TimeoutAction::Drop
            } else {
                TimeoutAction::ToDuration(if rec.tx.is_some() { WIND_DOWN } else { LET_GO })
            }
        });
    }

    /// One look at a recording that `ended`: pass on what is still being read, then close
    /// the stream, then wait for the buffers. True when nothing is left to do.
    fn wound_down(&mut self, rec: &mut Recording, ended: Instant) -> bool {
        if rec.tx.is_some() {
            let gone = self.hand_over(rec).is_some() || ended.elapsed() > Duration::from_secs(1);
            if gone || !rec.reader.as_ref().is_some_and(Reader::reading) {
                rec.tx = None; // the writer finishes and closes the pipe
            }
        }
        let copied = (rec.reader.as_mut()).is_none_or(|reader| reader.idle() || reader.gone());
        let over = rec.tx.is_none() && (copied || ended.elapsed() > Duration::from_secs(30));
        if over {
            rec.reader = None;
            self.each_renderer(crate::readback::sweep);
        }
        over
    }

    /// A control connection of workspace-shot closed. If it started the recording, the
    /// recording stops: without workspace-shot nothing shows the stop button. Another
    /// connection closing (a second spawn of workspace-shot that only woke the first
    /// one) changes nothing.
    pub fn recording_owner_gone(&mut self, owner: u64) {
        if self.recording.as_ref().is_some_and(|r| r.owner == owner) {
            tracing::warn!("recording: its stop control went away; stopping");
            self.stop_recording();
        }
    }

    /// Make the control connection `owner` the running recording's owner: it ends
    /// when that connection does (the stop control's, see spawn_rec_indicator).
    pub fn hand_recording_to(&mut self, owner: u64) {
        if let Some(rec) = self.recording.as_mut() {
            rec.owner = owner;
        }
    }

    /// `Some(milliseconds)` while a recording runs.
    pub fn recording_elapsed_ms(&self) -> Option<u128> {
        self.recording.as_ref().map(Recording::elapsed_ms)
    }
}

impl Recording {
    /// The whole frame, once its size is known.
    fn whole(&self) -> Option<Rectangle<i32, BufferCoord>> {
        let (w, h) = self.size?;
        Some(Rectangle::from_size((w as i32, h as i32).into()))
    }

    /// The writer has not got everything: the next picture has to be a whole one.
    fn start_over(&mut self) {
        self.stale = true;
        self.dirty = self.whole();
    }

    /// Whether there is a buffer for the next picture. Without one the encoder is
    /// behind. What changed stays in `dirty` or in the capture target, and is read
    /// once there is room, also when nothing changes on the screen any more.
    fn room(&mut self) -> bool {
        match &mut self.reader {
            Some(reader) => reader.room(),
            None => self.memory.room(),
        }
    }

    /// Whether to ask the graphics card for buffers (again). An error may pass, and
    /// another context may do what this one refused.
    fn may_ask(&self, renderer: &GlesRenderer) -> bool {
        self.refused.as_ref().is_none_or(|r| {
            r.context != renderer.context_id()
                || (r.times < REFUSALS && r.at.elapsed() >= ASK_AGAIN)
        })
    }

    /// Read into memory from now on, which waits for the graphics card.
    fn read_slowly(&mut self, renderer: &mut GlesRenderer, why: String) {
        let context = renderer.context_id();
        let before = self.refused.take().filter(|r| r.context == context);
        let times = before.map_or(0, |r| r.times) + 1;
        tracing::warn!(why, times, "recording: pictures are read the slow way");
        let at = Instant::now();
        self.refused = Some(Refused { context, at, times });
        self.failed = 0;
        self.reader = None;
        crate::readback::sweep(renderer);
        self.start_over();
    }

    /// Send on what the graphics card has copied. Returns why the recording must end,
    /// if it must.
    fn hand_over(&mut self, renderer: &mut GlesRenderer) -> Option<&'static str> {
        loop {
            let reader = self.reader.as_mut()?;
            match reader.next(renderer)? {
                Ok((Read { pts, rect }, pixels)) => {
                    self.failed = 0;
                    self.refused.take_if(|r| r.at.elapsed() >= FORGET);
                    let source = Source::Read(pixels);
                    if let Some(why) = self.send(pts, Change { rect, source }) {
                        return Some(why);
                    }
                }
                Err(_) => {
                    self.failed += 1;
                    // One hiccup can take every read that is under way.
                    if self.failed as usize > POOL {
                        self.read_slowly(renderer, "reads are never finished".into());
                    } else {
                        self.start_over();
                    }
                }
            }
        }
    }

    /// Hand a change to the writer. Returns why the recording must end, if it must.
    fn send(&mut self, pts: u64, change: Change) -> Option<&'static str> {
        let whole = Some(change.rect) == self.whole();
        if self.stale && !whole {
            return None; // it belongs on a picture that the writer never got
        }
        let (Some(tx), Some((w, h))) = (self.tx.as_ref(), self.size) else {
            return Some("the writer is gone");
        };
        // The channel has room for every buffer there is and the start. It can only be
        // full right after a change between the fast and the slow way.
        if self.frames == 0 {
            let fps = self.fps;
            if tx.try_send(Msg::Start { w, h, fps }).is_err() {
                return Some("the writer is gone");
            }
        }
        match tx.try_send(Msg::Frame { pts, change }) {
            Ok(()) => {
                self.frames += 1;
                self.stale = false;
                None
            }
            Err(TrySendError::Full(_)) => {
                self.start_over();
                None
            }
            Err(TrySendError::Disconnected(_)) => Some("the writer is gone"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_parse() {
        let req = |what, pointer, audio, encoder| {
            Ok(RecordRequest {
                what,
                pointer,
                audio,
                encoder,
            })
        };
        assert_eq!(
            parse_request(&["FULL", "DP-1"]),
            req(
                RecordWhat::Output("DP-1".into()),
                false,
                RecordAudio::None,
                None
            )
        );
        assert_eq!(
            parse_request(&["+pointer", "AREA", "10", "-20", "640", "480"]),
            req(
                RecordWhat::Area(Rectangle::new((10, -20).into(), (640, 480).into())),
                true,
                RecordAudio::None,
                None
            )
        );
        assert_eq!(
            parse_request(&["WINDOW", "7"]),
            req(RecordWhat::Window(7), false, RecordAudio::None, None)
        );
        // Sound, pointer, and probed encoder, in any order.
        assert_eq!(
            parse_request(&["+audio=desktop", "FULL", "DP-1"]),
            req(
                RecordWhat::Output("DP-1".into()),
                false,
                RecordAudio::Desktop,
                None
            )
        );
        assert_eq!(
            parse_request(&["+audio=desktop+mic", "+pointer", "WINDOW", "7"]),
            req(RecordWhat::Window(7), true, RecordAudio::DesktopMic, None)
        );
        assert_eq!(
            parse_request(&[
                "+pointer",
                "+audio=desktop+mic",
                "+encoder=vah264enc",
                "WINDOW",
                "7"
            ]),
            req(
                RecordWhat::Window(7),
                true,
                RecordAudio::DesktopMic,
                Some(RecordEncoder::Vah264)
            )
        );
        assert_eq!(
            parse_request(&["+encoder=x264enc", "FULL", "DP-1"]),
            req(
                RecordWhat::Output("DP-1".into()),
                false,
                RecordAudio::None,
                Some(RecordEncoder::X264)
            )
        );
        // Too small, malformed, unknown or repeated flags and shapes are refused.
        assert!(parse_request(&["AREA", "0", "0", "63", "480"]).is_err());
        assert!(parse_request(&["AREA", "0", "0", "x", "480"]).is_err());
        assert!(parse_request(&["+cursor", "FULL", "DP-1"]).is_err());
        assert!(parse_request(&["+audio=mic", "FULL", "DP-1"]).is_err());
        assert!(parse_request(&["+audio=none", "FULL", "DP-1"]).is_err());
        assert!(parse_request(&["+encoder=bogus", "FULL", "DP-1"]).is_err());
        assert!(parse_request(&["+encoder=x264enc", "+encoder=vp9enc", "FULL", "DP-1"]).is_err());
        assert!(parse_request(&["+pointer", "+pointer", "FULL", "DP-1"]).is_err());
        assert!(parse_request(&["+audio=desktop", "+audio=desktop+mic", "FULL", "DP-1"]).is_err());
        assert!(parse_request(&["FULL", "DP-1", "+audio=desktop"]).is_err());
        assert!(parse_request(&["FULL", "../x"]).is_err());
        assert!(parse_request(&["FULL", "a/b"]).is_err());
        assert!(parse_request(&["FULL"]).is_err());
        assert!(parse_request(&["WINDOW", "-1"]).is_err());
        assert!(parse_request(&[]).is_err());
    }

    #[test]
    fn audio_args_match_the_recorder() {
        assert_eq!(RecordAudio::None.arg(), "none");
        assert_eq!(RecordAudio::Desktop.arg(), "desktop");
        assert_eq!(RecordAudio::DesktopMic.arg(), "desktop+mic");
        assert_eq!(RecordEncoder::Vah264.arg(), "vah264enc");
        assert_eq!(RecordEncoder::X264.arg(), "x264enc");
        assert_eq!(RecordEncoder::Openh264.arg(), "openh264enc");
        assert_eq!(RecordEncoder::Vp9.arg(), "vp9enc");
        assert_eq!(RecordEncoder::Vp8.arg(), "vp8enc");
        assert!(monotonic_ns() > 0);
    }

    #[test]
    fn frame_rate_follows_the_screen_up_to_60() {
        assert_eq!(frame_interval(60_000), Duration::from_nanos(16_666_666));
        assert_eq!(frame_interval(144_000), Duration::from_nanos(16_666_666));
        assert_eq!(frame_interval(30_000), Duration::from_nanos(33_333_333));
        // A screen just under 60 Hz keeps its own rate.
        assert_eq!(frame_interval(59_940), Duration::from_nanos(16_683_350));
        // No mode: the maximum.
        assert_eq!(frame_interval(0), Duration::from_nanos(16_666_666));
        assert_eq!(frame_interval(-1), Duration::from_nanos(16_666_666));
        assert_eq!(frame_interval(1), Duration::from_secs(1));
    }

    #[test]
    fn the_beat_stays_and_late_beats_are_left_out() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let newest = |due, now| newest_beat(start + ms(due), ms(10), start + ms(now)) - start;
        // However long a tick took, up to a whole beat.
        assert_eq!(newest(20, 20), ms(20));
        assert_eq!(newest(20, 29), ms(20));
        // Called early.
        assert_eq!(newest(20, 0), ms(20));
        // Late: the picture gets the beat it is taken at, never one that is over.
        assert_eq!(newest(20, 30), ms(30));
        assert_eq!(newest(20, 87), ms(80));
        // A computer that slept for a day.
        assert_eq!(newest(0, 86_400_004), ms(86_400_000));
    }

    #[test]
    fn changes_add_up_inside_the_frame() {
        let r = |x, y, w, h| Rectangle::new((x, y).into(), (w, h).into());
        let all = r(0, 0, 100, 50);
        assert_eq!(union(None, &[], all), None);
        assert_eq!(
            union(None, &[r(100, 0, 1, 50)], all),
            None,
            "the odd column"
        );
        assert_eq!(
            union(None, &[r(10, 10, 5, 5), r(90, 40, 20, 20)], all),
            Some(r(10, 10, 90, 40))
        );
        let dirty = Some(r(0, 0, 2, 2));
        assert_eq!(union(dirty, &[], all), dirty);
        assert_eq!(union(dirty, &[r(4, 4, 2, 2)], all), Some(r(0, 0, 6, 6)));
    }

    #[test]
    fn the_recorder_gets_the_size_of_the_frames() {
        use smithay::output::{Mode, PhysicalProperties, Subpixel};
        let screen = |scale| {
            let output = Output::new(
                "size".into(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: String::new(),
                    model: String::new(),
                },
            );
            let mode = Mode {
                size: (2560, 1440).into(),
                refresh: 60_000,
            };
            output.change_current_state(
                Some(mode),
                None,
                Some(smithay::output::Scale::Fractional(scale)),
                None,
            );
            output
        };
        // The second screen of a row, so the area is not at 0,0 of it.
        let geo = Rectangle::new((2560, 0).into(), (2560, 1440).into());
        let area = Rectangle::new((2600, 10).into(), (471, 86).into());
        assert_eq!(
            frame_size(&screen(1.0), Transform::Normal, geo, area),
            Some((470, 86))
        );
        // 471 x 86 points are 707 x 129 pixels at 150 %.
        assert_eq!(
            frame_size(&screen(1.5), Transform::Normal, geo, area),
            Some((706, 128))
        );
    }

    #[test]
    fn odd_sides_lose_a_pixel() {
        assert_eq!(even_size(1921, 1081), (1920, 1080));
        assert_eq!(even_size(1920, 1080), (1920, 1080));
        assert_eq!(even_size(-3, 1), (0, 0));
    }

    #[test]
    fn gdp_header_layout() {
        let h = gdp_header(GDP_BUFFER, 0x0102_0304, 0x1122_3344_5566_7788, 16_666_666);
        assert_eq!(&h[0..4], &[1, 0, 0, 0], "version 1.0, no CRC flags");
        assert_eq!(&h[4..6], &[0, 1]);
        assert_eq!(&h[6..10], &[1, 2, 3, 4]);
        assert_eq!(&h[10..18], &0x1122_3344_5566_7788u64.to_be_bytes());
        assert_eq!(&h[18..26], &16_666_666u64.to_be_bytes());
        assert_eq!(&h[26..42], &[0xff; 16], "no offsets");
        assert_eq!(&h[42..44], &[0, 0], "no buffer flags");
        assert_eq!(&h[44..52], &[0xff; 8], "no DTS");
        assert_eq!(&h[52..62], &[0; 10]);
    }

    /// Split a GDP stream into (type, payload) packets.
    fn packets(mut b: &[u8]) -> Vec<(u16, u64, Vec<u8>)> {
        let mut out = Vec::new();
        while !b.is_empty() {
            let t = u16::from_be_bytes([b[4], b[5]]);
            let n = u32::from_be_bytes([b[6], b[7], b[8], b[9]]) as usize;
            let pts = u64::from_be_bytes(b[10..18].try_into().unwrap());
            out.push((t, pts, b[GDP_HEADER..GDP_HEADER + n].to_vec()));
            b = &b[GDP_HEADER + n..];
        }
        out
    }

    /// A stop time later than the frames in a test.
    const STOP: u64 = 900_000_000;

    fn pace(still_secs: u64) -> Pace {
        Pace {
            started: Instant::now(),
            frame_ns: 16,
            still: Duration::from_secs(still_secs),
        }
    }

    const START: Msg = Msg::Start {
        w: 2,
        h: 2,
        fps: 60,
    };

    /// The frame for a picture of 2 by 2 pixels in the grey `n`.
    fn grey(n: u8) -> Vec<u8> {
        let mut frame = nv12::Frame::new(2, 2);
        assert!(frame.put(&[n; 16], Rectangle::from_size((2, 2).into())));
        frame.bytes().to_vec()
    }

    /// A whole new picture of 2 by 2 pixels.
    fn full(pts: u64, n: u8) -> Msg {
        let source = Source::Memory(Lent(vec![n; 16], std::sync::mpsc::channel().0));
        let rect = Rectangle::from_size((2, 2).into());
        let change = Change { rect, source };
        Msg::Frame { pts, change }
    }

    #[test]
    fn a_still_screen_repeats_its_picture_and_time_never_goes_back() {
        /// Hands on what is written, one message for each header and picture.
        struct Tap(std::sync::mpsc::Sender<Vec<u8>>);
        impl Write for Tap {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.send(bytes.to_vec()).unwrap();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let (tap, written) = std::sync::mpsc::channel();
        let pace = Pace {
            still: Duration::from_millis(20),
            ..pace(0)
        };
        let writer = std::thread::spawn(move || {
            write_stream(Tap(tap), rx, Arc::default(), pace);
        });
        tx.send(START).unwrap();
        tx.send(full(1, 100)).unwrap();
        // The start, the picture and two repeats.
        let next = || {
            written
                .recv_timeout(Duration::from_secs(30))
                .expect("no repeat")
        };
        let mut out: Vec<u8> = (0..7).flat_map(|_| next()).collect();
        tx.send(full(2, 200)).unwrap(); // taken before the last repeat, and late
        drop(tx);
        writer.join().unwrap();
        out.extend(written.iter().flatten());
        let p = packets(&out).split_off(3);
        assert!(p.len() >= 4, "{} pictures", p.len());
        assert!(p.windows(2).all(|w| w[0].1 < w[1].1), "time goes back");
        // The second picture may have been repeated too.
        let first = p.iter().position(|f| f.2 != grey(100));
        let (old, new) = p.split_at(first.expect("no second picture"));
        assert!(old.len() >= 3);
        assert!(new.iter().all(|f| f.2 == grey(200)));
    }

    #[test]
    fn the_stream_starts_like_gdppay_and_repeats_the_last_frame_at_the_stop() {
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let shared = Arc::new(Shared::default());
        tx.send(START).unwrap();
        tx.send(full(0, 100)).unwrap();
        let (back, returned) = std::sync::mpsc::channel();
        let change = Change {
            rect: Rectangle::from_size((2, 2).into()),
            source: Source::Memory(Lent(vec![200; 16], back)),
        };
        let pts = 50_000_000;
        tx.send(Msg::Frame { pts, change }).unwrap();
        drop(tx);
        let mut out = Vec::new();
        shared.stop.store(STOP, Ordering::SeqCst);
        write_stream(&mut out, rx, shared.clone(), pace(60));
        assert!(!shared.failed.load(Ordering::SeqCst));
        assert!(!shared.lost.load(Ordering::SeqCst));
        let p = packets(&out);
        let types: Vec<u16> = p.iter().map(|(t, ..)| *t).collect();
        assert_eq!(
            types,
            [
                GDP_STREAM_START,
                GDP_CAPS,
                GDP_SEGMENT,
                GDP_BUFFER,
                GDP_BUFFER,
                GDP_BUFFER
            ]
        );
        let caps = String::from_utf8(p[1].2.clone()).unwrap();
        assert!(
            caps.starts_with("video/x-raw, format=(string)NV12, width=(int)2, height=(int)2,"),
            "{caps}"
        );
        assert!(caps.ends_with('\0'), "payloads are C strings");
        assert_eq!((p[3].1, &p[3].2), (0, &grey(100)));
        assert_eq!((p[4].1, &p[4].2), (50_000_000, &grey(200)));
        // The stop repeats the last frame at the stop time.
        assert_eq!((p[5].1, &p[5].2), (STOP, &grey(200)));
        assert_eq!(
            returned.try_recv().unwrap(),
            [200; 16],
            "the buffer is back"
        );
    }

    #[test]
    fn frames_that_wait_for_the_recorder_keep_their_picture() {
        /// Takes nothing until it is told to.
        struct Late<'a>(Receiver<()>, &'a mut Vec<u8>);
        impl Write for Late<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                let _ = self.0.recv(); // the second time the sender is gone
                self.1.write(bytes)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let (open, gate) = std::sync::mpsc::channel();
        let (back, returned) = std::sync::mpsc::channel();
        tx.send(START).unwrap();
        for n in 1..=5 {
            let change = Change {
                rect: Rectangle::from_size((2, 2).into()),
                source: Source::Memory(Lent(vec![n * 40; 16], back.clone())),
            };
            let pts = u64::from(n) * 1_000_000;
            tx.send(Msg::Frame { pts, change }).unwrap();
        }
        drop(tx);
        let mut out = Vec::new();
        std::thread::scope(|threads| {
            let out = Late(gate, &mut out);
            threads.spawn(move || write_stream(out, rx, Arc::default(), pace(60)));
            for _ in 1..=5 {
                returned
                    .recv_timeout(Duration::from_secs(30))
                    .expect("a buffer waits for the recorder");
            }
            drop(open);
        });
        let frames = packets(&out).split_off(3);
        let pictures: Vec<_> = frames.into_iter().map(|f| f.2).collect();
        assert_eq!(pictures, [40, 80, 120, 160, 200].map(grey));
    }

    #[test]
    fn a_change_that_is_lost_asks_for_the_whole_picture() {
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let shared = Arc::new(Shared::default());
        shared.stop.store(STOP, Ordering::SeqCst);
        tx.send(START).unwrap();
        let change = Change {
            rect: Rectangle::from_size((2, 2).into()),
            source: Source::Memory(Lent(Vec::new(), std::sync::mpsc::channel().0)),
        };
        tx.send(Msg::Frame { pts: 0, change }).unwrap();
        drop(tx);
        let mut out = Vec::new();
        write_stream(&mut out, rx, shared.clone(), pace(60));
        assert!(shared.lost.load(Ordering::SeqCst));
        let out = out.strip_suffix(&NO_PICTURE).expect("the recorder is told");
        assert_eq!(packets(out).len(), 3, "no wrong picture goes out");

        // Stopped before the first picture was even drawn.
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        drop(tx);
        let mut out = Vec::new();
        write_stream(&mut out, rx, Arc::default(), pace(60));
        assert_eq!(out, NO_PICTURE);
    }

    #[test]
    fn nothing_is_painted_on_a_picture_that_lacks_a_change() {
        let change = |y, h, bytes: Vec<u8>| Change {
            rect: Rectangle::new((0, y).into(), (2, h).into()),
            source: Source::Memory(Lent(bytes, std::sync::mpsc::channel().0)),
        };
        let part = |n: u8| change(2, 2, vec![n; 16]);
        let whole = |n: u8| change(0, 4, vec![n; 32]);
        let lost = || change(0, 2, Vec::new());
        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        let shared = Arc::new(Shared::default());
        shared.stop.store(STOP, Ordering::SeqCst);
        let (w, h, fps) = (2, 4, 60);
        tx.send(Msg::Start { w, h, fps }).unwrap();
        let changes = [
            part(9), // the first picture has to be whole
            whole(1),
            part(2),
            lost(),
            part(3),
            whole(4),
            part(5),
        ];
        for (n, change) in changes.into_iter().enumerate() {
            let pts = n as u64 * 1_000_000;
            tx.send(Msg::Frame { pts, change }).unwrap();
        }
        drop(tx);
        let mut out = Vec::new();
        write_stream(&mut out, rx, shared.clone(), pace(60));
        assert!(shared.lost.load(Ordering::SeqCst));
        let mut frame = nv12::Frame::new(2, 4);
        let mut after = |changes: Vec<Change>| {
            assert!(changes.into_iter().all(|c| c.apply(&mut frame)));
            frame.bytes().to_vec()
        };
        let wanted = [
            (1, after(vec![whole(1)])),
            (2, after(vec![part(2)])),
            (5, after(vec![whole(4)])),
            (6, after(vec![part(5)])),
        ];
        let got = packets(&out).split_off(3);
        assert_eq!(got.len(), wanted.len() + 1, "and the last one at the stop");
        for ((_, pts, picture), (n, wanted)) in got.iter().zip(&wanted) {
            assert_eq!((*pts, picture), (n * 1_000_000, wanted));
        }
    }

    fn recording(tx: SyncSender<Msg>) -> Recording {
        let now = Instant::now();
        Recording {
            owner: 1,
            output: "DP-1".into(),
            screen: Rectangle::new((0, 0).into(), (2, 2).into()),
            region: Rectangle::new((0, 0).into(), (2, 2).into()),
            pointer: false,
            target: None,
            started: now,
            due: now,
            interval: Duration::ZERO,
            fps: 60,
            size: None,
            tx: Some(tx),
            end: None,
            dirty: None,
            stale: true,
            reader: None,
            refused: None,
            failed: 0,
            memory: Memory::new(),
            shared: Arc::default(),
            timer: None,
            recorder: None,
            frames: 0,
            dropped: 0,
            ticks: 0,
            busy: Duration::ZERO,
            busiest: Duration::ZERO,
        }
    }

    /// One capture of a screen of 3 by 3 pixels, read into memory.
    fn capture(rec: &mut Recording, damage: &[Rectangle<i32, BufferCoord>], n: u8) -> bool {
        let before = rec.frames;
        let mut sink = FrameSink {
            rec,
            pts: n.into(),
            resized: false,
            end: None,
        };
        if sink.damage(damage, (3, 3).into()) {
            // The bottom row and the right column are not in the video.
            let mut pixels = vec![199; 36];
            for row in [1, 2] {
                pixels[row * 12..row * 12 + 8].fill(n);
            }
            sink.pixels(&pixels, (3, 3).into());
        }
        assert!(sink.end.is_none() && !sink.resized);
        rec.frames > before
    }

    #[test]
    fn a_picture_the_encoder_had_no_room_for_is_read_again() {
        let (tx, rx) = std::sync::mpsc::sync_channel(POOL + 1);
        let mut rec = recording(tx);
        let changed = [Rectangle::new((0, 0).into(), (3, 3).into())];
        assert!(capture(&mut rec, &[], 1), "the first picture always goes");
        assert!(
            !capture(&mut rec, &[], 1),
            "nothing changed, nothing is sent"
        );
        let outside = [Rectangle::new((2, 0).into(), (1, 3).into())];
        assert!(
            !capture(&mut rec, &outside, 1),
            "nor for the left out column"
        );
        let pool = POOL as u8;
        for n in 2..=pool {
            assert!(capture(&mut rec, &changed, n));
        }
        // Every buffer waits for the encoder.
        assert!(!rec.room());
        assert!(!capture(&mut rec, &changed, pool + 1));
        assert!(!capture(&mut rec, &[], pool + 1), "still no room");
        assert!(matches!(rx.recv(), Ok(Msg::Start { w: 2, h: 2, .. })));
        let mut frame = nv12::Frame::new(2, 2);
        let mut next = |pts| match rx.recv().unwrap() {
            Msg::Frame { pts: at, change } => {
                assert_eq!(at, pts);
                assert!(change.apply(&mut frame));
                frame.bytes().to_vec()
            }
            Msg::Start { .. } => panic!("a second start"),
        };
        assert_eq!(next(1), grey(1));
        assert!(
            capture(&mut rec, &[], pool + 1),
            "now it is sent, without a new change"
        );
        assert!(!capture(&mut rec, &[], pool + 1), "and only once");
        for n in 2..=pool + 1 {
            assert_eq!(next(n.into()), grey(n));
        }
        assert_eq!(rec.frames, u64::from(pool) + 1);
    }

    #[test]
    fn after_a_lost_picture_only_a_whole_one_goes() {
        let (tx, rx) = std::sync::mpsc::sync_channel(3);
        let mut rec = recording(tx);
        rec.size = Some((2, 4));
        let send = |rec: &mut Recording, y, h| {
            let data = rec.memory.take().expect("a buffer that never came back");
            let change = Change {
                rect: Rectangle::new((0, y).into(), (2, h).into()),
                source: Source::Memory(Lent(data, rec.memory.done.clone())),
            };
            assert_eq!(rec.send(0, change), None);
            rec.frames
        };
        assert_eq!(send(&mut rec, 2, 2), 0, "the first picture has to be whole");
        assert_eq!(send(&mut rec, 0, 4), 1);
        assert_eq!(send(&mut rec, 2, 2), 2);
        // The channel is full. What belongs on the lost change stays out too.
        rec.dirty = None;
        assert_eq!(send(&mut rec, 2, 2), 2);
        assert_eq!(rec.dirty, rec.whole(), "all of it is read again");
        rx.try_iter().for_each(drop);
        for _ in 0..2 * POOL {
            assert_eq!(send(&mut rec, 2, 2), 2);
        }
        assert_eq!(send(&mut rec, 0, 4), 3);
        assert_eq!(send(&mut rec, 2, 2), 4);
        rx.try_iter().for_each(drop);
        rec.memory.room();
        assert_eq!(
            rec.memory.spare.len(),
            rec.memory.made,
            "all memory is back"
        );
    }

    #[test]
    fn the_card_is_asked_again_but_not_for_ever() {
        let Some(mut r) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        let mut rec = recording(std::sync::mpsc::sync_channel(1).0);
        rec.size = Some((2, 2));
        assert!(rec.may_ask(&r));
        for times in 1..=REFUSALS {
            rec.read_slowly(&mut r, "a test".into());
            assert!(rec.stale && rec.dirty == rec.whole());
            assert!(!rec.may_ask(&r), "not at once");
            let refused = rec.refused.as_mut().unwrap();
            assert_eq!(refused.times, times);
            refused.at -= ASK_AGAIN;
            assert_eq!(rec.may_ask(&r), times < REFUSALS);
        }
        let Some(other) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        assert!(rec.may_ask(&other), "another context may do it");
    }

    #[test]
    fn reads_that_always_fail_go_the_slow_way() {
        use smithay::backend::renderer::Offscreen;
        let Some(mut r) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        let size = Size::from((2, 2));
        let texture: GlesTexture = r
            .create_buffer(smithay::backend::allocator::Fourcc::Abgr8888, size)
            .unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(POOL + 1);
        let mut rec = recording(tx);
        // One read: true when the slow way has to do it.
        let mut read = |rec: &mut Recording, fails: bool| {
            rec.size = Some((2, 2));
            rec.dirty = rec.whole();
            let mut sink = FrameSink {
                rec,
                pts: 1,
                resized: false,
                end: None,
            };
            if sink.blit_gpu(&mut r, &texture, size, Rectangle::from_size(size)) {
                return true;
            }
            if fails {
                rec.reader.as_mut().unwrap().spoil();
            }
            while rec.reader.as_ref().is_some_and(Reader::reading) {
                assert_eq!(rec.hand_over(&mut r), None);
                std::thread::sleep(Duration::from_millis(1));
            }
            false
        };
        for _ in 0..POOL {
            assert!(!read(&mut rec, true));
            assert!(rec.reader.is_some() && rec.dirty == rec.whole());
        }
        // One that works in between, and it starts from the beginning.
        assert!(!read(&mut rec, false));
        assert_eq!((rec.frames, rec.failed), (1, 0));
        for _ in 0..=POOL {
            assert!(!read(&mut rec, true));
        }
        assert!(rec.reader.is_none() && rec.dirty == rec.whole());
        assert!(read(&mut rec, false), "it is not asked at once");

        // It is asked again, and later the refusal is forgotten.
        rec.refused.as_mut().unwrap().at -= ASK_AGAIN;
        assert!(!read(&mut rec, false));
        assert_eq!(rec.refused.as_ref().map(|r| r.times), Some(1));
        rec.refused.as_mut().unwrap().at -= FORGET;
        assert!(!read(&mut rec, false));
        assert!(rec.refused.is_none());
        assert_eq!(rec.frames, 3);
    }

    #[test]
    fn another_size_ends_the_recording() {
        let (tx, _rx) = std::sync::mpsc::sync_channel(POOL + 1);
        let mut rec = recording(tx);
        assert!(capture(&mut rec, &[], 1));
        let mut sink = FrameSink {
            rec: &mut rec,
            pts: 2,
            resized: false,
            end: None,
        };
        assert!(!sink.damage(&[], (4, 3).into()));
        assert!(sink.resized);
    }

    #[test]
    fn a_closed_pipe_marks_the_recording_failed() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        let shared = Arc::new(Shared::default());
        tx.send(START).unwrap();
        drop(tx);
        write_stream(Closed, rx, shared.clone(), pace(60));
        assert!(shared.failed.load(Ordering::SeqCst));
    }
}
