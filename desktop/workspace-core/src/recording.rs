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
//! - A timer on the compositor thread, at the screen's refresh rate and at most 60
//!   per second, renders the recorded area into a kept offscreen target through the
//!   same capture path screencopy uses. The damage tracker reports what changed:
//!   when nothing did, there is no read-back and no frame, so a still screen costs
//!   one damage check per tick. A changed frame is read back and copied once, into
//!   a buffer from a pool of three, flipped to top-down rows on the way.
//! - A writer thread sends each frame down the pipe in GStreamer's data protocol
//!   (GDP), which carries a timestamp per frame. So the video plays back at the
//!   speed it was recorded even though frames come only when something changed.
//!   On a still screen it repeats the last one every [`STILL`], because the muxer
//!   takes no sound while it waits for a picture.
//! - The compositor never waits for the encoder: when the pool is empty (the encoder
//!   is behind), the frame is dropped and counted.
//! - With the recorder, the Core starts the stop control (`workspace-shot/run-indicator.sh`,
//!   [`WorkspaceCore::spawn_rec_indicator`]) and hands it the recording, so workspace-shot can
//!   exit while it runs. The recording ends when its owner's control connection
//!   does, and the screenshot key stops it ([`WorkspaceCore::spawn_shot_ui`]).
//! - Stopping sends the last frame again with the stop time, so a still screen at
//!   the end is not cut off, and closes the pipe. The recorder sees end of stream,
//!   finishes the file and says where it is.
//!
//! The recorded area is fixed at the start: a screen, a region, or the rectangle a
//! window had when the recording started. Its size never changes, which the encoder
//! needs; a mode change on that screen ends the recording.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use calloop::RegistrationToken;
use smithay::output::Output;
use smithay::utils::{Buffer as BufferCoord, Logical, Rectangle, Size};

use crate::screenshot::{CaptureScene, CaptureSink, CaptureTarget};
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

/// Frame buffers a recording may hold at once: one being filled, one queued for
/// the writer, one the writer keeps as the last frame (repeated at the stop).
const POOL: usize = 3;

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
/// refresh, in millihertz): the screen's own rate, at most [`MAX_FPS`].
pub fn frame_interval(refresh_mhz: i32) -> Duration {
    let hz = if refresh_mhz > 0 {
        ((refresh_mhz as u32 + 500) / 1000).clamp(1, MAX_FPS)
    } else {
        MAX_FPS
    };
    Duration::from_nanos(1_000_000_000 / hz as u64)
}

/// The frame size the encoder gets: H.264 with 4:2:0 chroma needs even sides, so an
/// odd one loses its last row or column.
pub fn even_size(w: i32, h: i32) -> (usize, usize) {
    ((w.max(0) & !1) as usize, (h.max(0) & !1) as usize)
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

/// The start of a stream of `w` x `h` RGBA frames.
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
            "video/x-raw, format=(string)RGBA, width=(int){w}, height=(int){h}, \
             framerate=(fraction){fps}/1, pixel-aspect-ratio=(fraction)1/1, \
             interlace-mode=(string)progressive"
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
    /// A frame, `w * h * 4` bytes of top-down RGBA, at `pts` nanoseconds.
    Frame { pts: u64, data: Vec<u8> },
}

/// How long the video goes without a frame while nothing changes on the screen.
const STILL: Duration = Duration::from_secs(5);

/// The times the writer thread needs.
struct Pace {
    started: Instant,
    frame_ns: u64,
    /// [`STILL`], shorter in tests.
    still: Duration,
}

/// Write `msgs` to `out` until the channel closes or a write fails (the recorder
/// went away), then the last frame again at `stop`, the stop time, unless that is 0.
/// While no frame comes, the last one goes out again every `pace.still`.
/// Frame buffers go back to `free` once written. Sets `failed` on a write error.
fn write_stream(
    mut out: impl Write,
    msgs: Receiver<Msg>,
    free: SyncSender<Vec<u8>>,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicU64>,
    pace: Pace,
) {
    let mut last: Option<Vec<u8>> = None;
    let mut newest: Option<u64> = None;
    let mut frame = |out: &mut dyn Write, pts: u64, data: &[u8]| {
        // A frame may have been taken just before the last one was repeated. Time
        // never goes back in the video.
        let pts = newest.map_or(pts, |n| pts.max(n + 1_000_000));
        newest = Some(pts);
        out.write_all(&gdp_header(
            GDP_BUFFER,
            data.len() as u32,
            pts,
            pace.frame_ns,
        ))
        .and_then(|()| out.write_all(data))
    };
    let fail = |e: std::io::Error| {
        tracing::warn!(error = %e, "recording: the recorder stopped reading");
        failed.store(true, Ordering::SeqCst);
    };
    loop {
        let result = match msgs.recv_timeout(pace.still) {
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => match &last {
                Some(data) => frame(&mut out, pace.started.elapsed().as_nanos() as u64, data),
                None => continue,
            },
            Ok(Msg::Start { w, h, fps }) => out.write_all(&gdp_preamble(w, h, fps)),
            Ok(Msg::Frame { pts, data }) => {
                let r = frame(&mut out, pts, &data);
                // Keep this one for the stop; the one before goes back to the pool.
                if let Some(old) = last.replace(data) {
                    let _ = free.try_send(old);
                }
                r
            }
        };
        if let Err(e) = result.and_then(|()| out.flush()) {
            fail(e);
            return;
        }
    }
    if let (Some(data), pts @ 1..) = (last, stop.load(Ordering::SeqCst)) {
        if let Err(e) = frame(&mut out, pts, &data).and_then(|()| out.flush()) {
            fail(e);
        }
    }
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
    interval: Duration,
    fps: u32,
    /// The frame size, from the first capture. Every later frame must match.
    size: Option<(usize, usize)>,
    tx: Option<SyncSender<Msg>>,
    free: Receiver<Vec<u8>>,
    allocated: usize,
    /// The buffer for the next frame.
    spare: Option<Vec<u8>>,
    /// The encoder was behind, so the newest picture is not in the video yet.
    owed: bool,
    failed: Arc<AtomicBool>,
    /// The time of the last frame, set once at the stop (write_stream).
    stop: Arc<AtomicU64>,
    timer: Option<RegistrationToken>,
    recorder: Option<std::process::Child>,
    frames: u64,
    dropped: u64,
    ticks: u64,
    /// Time the ticks took on the compositor thread, for the log at the stop.
    busy: Duration,
    busiest: Duration,
}

impl Recording {
    /// Milliseconds since the start.
    pub fn elapsed_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
    }
}

/// The sink of one recording tick: decides from the damage whether to read back,
/// and copies the read-back into a pool buffer, top-down and cropped to even sides.
struct FrameSink<'a> {
    rec: &'a mut Recording,
    /// Set when the frame differs in size from the stream's.
    resized: bool,
    /// The frame read back, with its (even) width and height.
    frame: Option<(Vec<u8>, (usize, usize))>,
}

impl CaptureSink for FrameSink<'_> {
    fn damage(
        &mut self,
        damage: &[Rectangle<i32, BufferCoord>],
        frame: Size<i32, BufferCoord>,
    ) -> bool {
        let size = even_size(frame.w, frame.h);
        match self.rec.size {
            Some(s) if s != size => {
                self.resized = true;
                return false;
            }
            Some(_) if damage.is_empty() && !self.rec.owed => return false, // nothing changed
            _ => {}
        }
        if size.0 == 0 || size.1 == 0 {
            return false;
        }
        self.rec.take_buffer()
    }

    fn pixels(&mut self, pixels: &[u8], size: Size<i32, BufferCoord>) {
        let (w, h) = even_size(size.w, size.h);
        let src_stride = size.w.max(0) as usize * 4;
        let row = w * 4;
        if pixels.len() < src_stride * size.h.max(0) as usize || w == 0 || h == 0 {
            return;
        }
        let Some(mut buf) = self.rec.spare.take() else {
            return;
        };
        buf.clear();
        buf.reserve_exact(row * h);
        // GL rows come bottom-up (screenshot::capture_offscreen): the last `h` rows
        // of the read-back, in reverse, make the top-down frame. With an odd height
        // the dropped row is the bottom one.
        let total = size.h as usize;
        for y in 0..h {
            let src = (total - 1 - y) * src_stride;
            buf.extend_from_slice(&pixels[src..src + row]);
        }
        self.frame = Some((buf, (w, h)));
    }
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
        let fps = (1_000_000_000 / interval.as_nanos().max(1)) as u32;

        // The recorder, with the read end of the pipe as its stdin. Frame times count
        // from `started`; the recorder gets that moment on the monotonic clock to line
        // the sound up with them.
        let script =
            crate::state::component_script("WORKSPACE_RECORDER", "workspace-shot/run-recorder.sh");
        let (reader, writer) = std::io::pipe().map_err(|e| format!("no pipe: {e}"))?;
        let started = Instant::now();
        let start_ns = monotonic_ns();
        let mut command = std::process::Command::new(&script);
        command
            .arg("--audio")
            .arg(audio.arg())
            .arg("--start-ns")
            .arg(start_ns.to_string());
        if let Some(enc) = encoder {
            command.arg("--encoder").arg(enc.arg());
        }
        command
            .stdin(std::process::Stdio::from(reader))
            .stdout(std::process::Stdio::null());
        let recorder = command
            .spawn()
            .map_err(|e| format!("could not start the recorder: {e}"))?;

        let (tx, rx) = std::sync::mpsc::sync_channel::<Msg>(2);
        let (free_tx, free_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(POOL);
        let failed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicU64::new(0));
        let pace = Pace {
            started,
            frame_ns: interval.as_nanos() as u64,
            still: STILL,
        };
        let spawned = {
            let (failed, stop) = (failed.clone(), stop.clone());
            std::thread::Builder::new()
                .name("workspace-core-recording".into())
                .spawn(move || write_stream(writer, rx, free_tx, failed, stop, pace))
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
            interval,
            fps,
            size: None,
            tx: Some(tx),
            free: free_rx,
            allocated: 0,
            spare: None,
            owed: false,
            failed,
            stop,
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
        if rec.failed.load(Ordering::SeqCst) {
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
            if let Some(hook) = self.capture_hook.clone() {
                let mut target = rec.target.take();
                let scene = CaptureScene {
                    cursor: rec.pointer,
                    upright: true,
                    marks: true,
                };
                let region = Some(rec.region);
                let pts = rec.started.elapsed().as_nanos() as u64;
                let mut sink = FrameSink {
                    rec: &mut rec,
                    resized: false,
                    frame: None,
                };
                // workspace-shot's own surfaces (the stop button) stay out of the video,
                // as they stay out of its screenshots.
                self.capture_hides_shot = true;
                let ok = hook(self, region, scene, &mut target, &mut sink);
                self.capture_hides_shot = false;
                let (resized, frame) = (sink.resized, sink.frame.take());
                rec.target = target;
                if resized {
                    end = Some("its screen changed size");
                } else if !ok && rec.size.is_none() {
                    end = Some("the first frame could not be captured");
                } else if let Some((data, size)) = frame {
                    end = rec.send_frame(pts, data, size);
                }
            }
        }
        // What the tick cost the compositor thread: logged at the stop.
        let took = tick_started.elapsed();
        rec.busy += took;
        rec.busiest = rec.busiest.max(took);
        if let Some(why) = end {
            tracing::warn!(why, "recording ended");
            self.recording = Some(rec);
            self.finish_recording();
            return TimeoutAction::Drop;
        }
        let next = rec.interval;
        self.recording = Some(rec);
        TimeoutAction::ToDuration(next)
    }

    /// Stop the recording, if one runs: the video ends now. True if one ran.
    pub fn stop_recording(&mut self) -> bool {
        let Some(rec) = self.recording.as_mut() else {
            return false;
        };
        if let Some(token) = rec.timer.take() {
            self.loop_handle.remove(token);
        }
        self.finish_recording();
        true
    }

    /// End the stream and let the recorder finish the file. The recorder is not
    /// killed: it needs the end of the stream to write a playable file.
    fn finish_recording(&mut self) {
        let Some(mut rec) = self.recording.take() else {
            return;
        };
        if let Some(tx) = rec.tx.take() {
            if rec.size.is_some() {
                // The writer repeats the last frame at this time once it has written
                // what is queued. Nothing here waits for a slow encoder.
                let pts = rec.started.elapsed().as_nanos() as u64;
                rec.stop.store(pts, Ordering::SeqCst);
            }
            drop(tx); // the writer finishes and closes the pipe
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
    /// Have a buffer for the next frame: a free one, or a new one while the pool is
    /// not full. False while the encoder is behind. The picture of that moment is
    /// then owed and read again later, also when nothing changes on the screen.
    fn take_buffer(&mut self) -> bool {
        if self.spare.is_none() {
            self.spare = self.free.try_recv().ok();
        }
        if self.spare.is_none() && self.allocated < POOL {
            self.allocated += 1;
            self.spare = Some(Vec::new());
        }
        if self.spare.is_none() {
            self.dropped += u64::from(!self.owed);
            self.owed = true;
        }
        self.spare.is_some()
    }

    /// Hand a frame to the writer. Returns why the recording must end, if it must.
    fn send_frame(
        &mut self,
        pts: u64,
        data: Vec<u8>,
        size: (usize, usize),
    ) -> Option<&'static str> {
        let Some(tx) = self.tx.as_ref() else {
            return Some("the writer is gone");
        };
        if self.size.is_none() {
            // The first frame decides the stream's size. The channel is empty
            // before it, so this does not block.
            if tx
                .send(Msg::Start {
                    w: size.0,
                    h: size.1,
                    fps: self.fps,
                })
                .is_err()
            {
                return Some("the writer is gone");
            }
            self.size = Some(size);
        }
        match tx.try_send(Msg::Frame { pts, data }) {
            Ok(()) => {
                self.frames += 1;
                self.owed = false;
                None
            }
            Err(TrySendError::Full(Msg::Frame { data, .. })) => {
                // The writer is busy with the frame before: drop this one, keep
                // the buffer.
                self.dropped += u64::from(!self.owed);
                self.owed = true;
                self.spare = Some(data);
                None
            }
            Err(_) => Some("the writer is gone"),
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
        // 59.94 Hz rounds to 60.
        assert_eq!(frame_interval(59_940), Duration::from_nanos(16_666_666));
        // No mode: the maximum.
        assert_eq!(frame_interval(0), Duration::from_nanos(16_666_666));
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
        let (free_tx, _free) = std::sync::mpsc::sync_channel(POOL);
        let (tap, written) = std::sync::mpsc::channel();
        let pace = Pace {
            still: Duration::from_millis(20),
            ..pace(0)
        };
        let writer = std::thread::spawn(move || {
            write_stream(Tap(tap), rx, free_tx, Arc::default(), Arc::default(), pace);
        });
        let frame = |pts, n: u8| {
            let data = vec![n; 16];
            tx.send(Msg::Frame { pts, data }).unwrap();
        };
        frame(1, 1);
        // The picture and two repeats.
        let next = || {
            written
                .recv_timeout(Duration::from_secs(30))
                .expect("no repeat")
        };
        let mut out: Vec<u8> = (0..6).flat_map(|_| next()).collect();
        frame(2, 2); // taken before the last repeat, and late
        drop(tx);
        writer.join().unwrap();
        out.extend(written.iter().flatten());
        let p = packets(&out);
        assert!(p.len() >= 4, "{} pictures", p.len());
        assert!(p.windows(2).all(|w| w[0].1 < w[1].1), "time goes back");
        // The second picture may have been repeated too.
        let first = p.iter().position(|f| f.2 != vec![1; 16]);
        let (old, new) = p.split_at(first.expect("no second picture"));
        assert!(old.len() >= 3);
        assert!(new.iter().all(|f| f.2 == vec![2; 16]));
    }

    #[test]
    fn the_stream_starts_like_gdppay_and_repeats_the_last_frame_at_the_stop() {
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let (free_tx, free_rx) = std::sync::mpsc::sync_channel(POOL);
        let failed = Arc::new(AtomicBool::new(false));
        tx.send(Msg::Start {
            w: 2,
            h: 2,
            fps: 60,
        })
        .unwrap();
        tx.send(Msg::Frame {
            pts: 0,
            data: vec![1; 16],
        })
        .unwrap();
        tx.send(Msg::Frame {
            pts: 50_000_000,
            data: vec![2; 16],
        })
        .unwrap();
        drop(tx);
        let mut out = Vec::new();
        let stop = Arc::new(AtomicU64::new(STOP));
        write_stream(&mut out, rx, free_tx, failed.clone(), stop, pace(60));
        assert!(!failed.load(Ordering::SeqCst));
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
            caps.starts_with("video/x-raw, format=(string)RGBA, width=(int)2, height=(int)2,"),
            "{caps}"
        );
        assert!(caps.ends_with('\0'), "payloads are C strings");
        assert_eq!(p[3].1, 0);
        assert_eq!(p[4].1, 50_000_000);
        // The stop repeats the last frame at the stop time.
        assert_eq!((p[5].1, p[5].2.clone()), (STOP, vec![2; 16]));
        // The first frame went back to the pool once the second replaced it.
        assert_eq!(free_rx.try_recv().unwrap(), vec![1; 16]);
    }

    #[test]
    fn a_picture_the_encoder_had_no_room_for_is_read_again() {
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        let (free_tx, free) = std::sync::mpsc::sync_channel(POOL);
        let mut rec = Recording {
            owner: 1,
            output: "DP-1".into(),
            screen: Rectangle::new((0, 0).into(), (2, 2).into()),
            region: Rectangle::new((0, 0).into(), (2, 2).into()),
            pointer: false,
            target: None,
            started: Instant::now(),
            interval: Duration::ZERO,
            fps: 60,
            size: None,
            tx: Some(tx),
            free,
            allocated: 0,
            spare: None,
            owed: false,
            failed: Arc::default(),
            stop: Arc::default(),
            timer: None,
            recorder: None,
            frames: 0,
            dropped: 0,
            ticks: 0,
            busy: Duration::ZERO,
            busiest: Duration::ZERO,
        };
        let changed = [Rectangle::new((0, 0).into(), (2, 2).into())];
        // One tick: the picture `n`, with or without a change on the screen.
        let tick = |rec: &mut Recording, damage: &[_], n: u8| {
            let mut sink = FrameSink {
                rec,
                resized: false,
                frame: None,
            };
            if sink.damage(damage, (2, 2).into()) {
                sink.pixels(&[n; 16], (2, 2).into());
            }
            let Some((data, size)) = sink.frame.take() else {
                return false;
            };
            assert_eq!(rec.send_frame(n.into(), data, size), None);
            !rec.owed
        };
        assert!(tick(&mut rec, &changed, 1));
        assert!(!tick(&mut rec, &[], 1), "nothing changed, nothing is sent");
        // The stream's start and frame 1 wait for the encoder. 2 finds no room.
        assert!(!tick(&mut rec, &changed, 2));
        assert!(!tick(&mut rec, &[], 2), "still no room");
        assert!(matches!(rx.recv(), Ok(Msg::Start { .. })));
        assert!(
            tick(&mut rec, &[], 2),
            "now it is sent, without a new change"
        );
        assert!(!tick(&mut rec, &[], 2), "and only once");
        assert!(matches!(rx.recv(), Ok(Msg::Frame { pts: 1, .. })));
        assert!(matches!(rx.recv(), Ok(Msg::Frame { pts: 2, .. })));
        assert_eq!((rec.frames, rec.dropped), (2, 1));
        drop(free_tx);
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
        let (free_tx, _free_rx) = std::sync::mpsc::sync_channel(POOL);
        let failed = Arc::new(AtomicBool::new(false));
        tx.send(Msg::Start {
            w: 2,
            h: 2,
            fps: 60,
        })
        .unwrap();
        drop(tx);
        write_stream(
            Closed,
            rx,
            free_tx,
            failed.clone(),
            Arc::default(),
            pace(60),
        );
        assert!(failed.load(Ordering::SeqCst));
    }
}
