//! `zwlr_screencopy_v1`. The global is advertised only to the screencast portal (see
//! `GlobalDispatch::can_view` below): the protocol has no consent step, and the portal
//! is what asks the user. Smithay 0.7 ships no handler, so the manager and dispatch
//! live here, built on the same offscreen render as the PNG screenshot
//! ([`crate::screenshot::capture_offscreen`]).
//!
//! Flow: a client binds the manager and calls `capture_output` (optionally a region); we
//! advertise one shm buffer (`Abgr8888`, matching the read-back) and `buffer_done`. The
//! client allocates a matching `wl_shm` buffer and asks for a copy:
//!
//! - `copy` is served at the next drain tick (about 7 ms later).
//! - `copy_with_damage` is served at the next drain tick only if the frame changed since
//!   its buffer was last filled from the same shape. Otherwise it waits until a render of
//!   its output has damage ([`TheCore::screencopy_output_damaged`]) and the drain checks
//!   again. Recording a static screen costs no read-backs.
//!
//! Each shape (output, region, cursor setting) keeps its offscreen texture and damage
//! tracker between captures ([`Shape`]), so a repeat capture allocates nothing and
//! redraws only what changed. A [`Ledger`] per shape holds the damage each client
//! buffer has not received yet. Served frames get the pixels blitted into the client's buffer
//! (honouring its stride) and `ready`. Any failure is a clean `failed`, never a panic.

use std::time::{Duration, Instant};

use smithay::output::{Output, WeakOutput};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::{Buffer as BufferCoord, Logical, Point, Rectangle, Size};
use smithay::wayland::shm::{self, BufferData};

use crate::screenshot::{CaptureSink, CaptureTarget};
use crate::state::TheCore;

/// Re-exported so `state.rs` can name the manager for `create_global`.
pub type ScreencopyManager = ZwlrScreencopyManagerV1;

/// Queued plus held copies, across all clients. A client spraying copies without
/// waiting gets failures, not memory.
const MAX_QUEUED: usize = 64;
/// Kept render targets. Each holds a texture the size of the output.
const MAX_SHAPES: usize = 8;
/// A shape nobody captured for this long is freed. A shape with a held copy only
/// loses its texture: a long recording of a static screen keeps no GPU memory.
const SHAPE_IDLE: Duration = Duration::from_secs(10);
/// Past this many rectangles, a client's owed damage collapses into their bounding box.
const MAX_OWED_RECTS: usize = 32;
/// Buffers tracked per shape: enough for several streams that each rotate a few
/// buffers. The least recently filled beyond this is forgotten, which only means its
/// next copy reports the whole frame as damaged.
const MAX_LEDGER_BUFFERS: usize = 32;
/// Failed captures a `copy_with_damage` waits out before it fails. Failing it at
/// once ends the client's stream (OBS, the portal) on a one-off GPU or output hiccup.
const MAX_CAPTURE_FAILURES: u8 = 3;
/// How long such a copy waits before the next try, unless damage wakes it sooner.
/// An idle screen sends no damage, and the copy may be owed some it never got.
const CAPTURE_RETRY: Duration = Duration::from_millis(50);
/// How long `Core1.ScreencastActive` stays true after the last screencopy frame
/// went away. xdg-desktop-portal-wlr destroys each frame once it is ready and makes
/// the next one when PipeWire wants another buffer, so a running screencast has
/// short moments with no frame at all. The hold covers those gaps, and the bar's
/// indicator goes off this long after the screencast stops.
const CAST_HOLD: Duration = Duration::from_secs(2);

/// Whether a screencast is running, for `Core1.ScreencastActive`. Only the
/// screencast portal can see the screencopy global (see `can_view`), so a live
/// screencopy frame means a screencast. A `copy_with_damage` waiting on a static
/// screen keeps its frame alive, so a recording of an idle screen counts too.
///
/// The bus hears about it twice per screencast, when it starts and when it stops.
/// The hold timer is armed only when the last frame goes away, so a running
/// screencast wakes the compositor for it about once per [`CAST_HOLD`].
#[derive(Debug, Default)]
pub struct CastActivity {
    /// Screencopy frame objects that exist right now, across all clients.
    live: usize,
    /// When `live` last dropped to zero, while the screencast still counts as on.
    idle_since: Option<Instant>,
    /// The value last published on the bus.
    active: bool,
    /// The hold timer is armed.
    timer_armed: bool,
}

/// What the hold timer found when it fired.
#[derive(Debug, PartialEq, Eq)]
enum HoldCheck {
    /// The hold ran out with no frame: the screencast stopped.
    Off,
    /// No frame, but the last one went away less than [`CAST_HOLD`] ago: wait
    /// this much longer.
    Wait(Duration),
    /// A frame is live again (or nothing was on): the timer has nothing to do.
    Done,
}

impl CastActivity {
    /// A frame was created. True when this turns the screencast on.
    fn frame_created(&mut self) -> bool {
        self.live = self.live.saturating_add(1);
        self.idle_since = None;
        !std::mem::replace(&mut self.active, true)
    }

    /// A frame went away. True when the hold timer has to be armed.
    fn frame_destroyed(&mut self, now: Instant) -> bool {
        self.live = self.live.saturating_sub(1);
        if self.live > 0 || !self.active {
            return false;
        }
        self.idle_since = Some(now);
        !std::mem::replace(&mut self.timer_armed, true)
    }

    /// The hold timer fired.
    fn hold_elapsed(&mut self, now: Instant) -> HoldCheck {
        match self.idle_since {
            Some(since) if self.live == 0 => {
                let due = since + CAST_HOLD;
                if now < due {
                    return HoldCheck::Wait(due - now);
                }
                self.timer_armed = false;
                self.idle_since = None;
                self.active = false;
                HoldCheck::Off
            }
            _ => {
                self.timer_armed = false;
                HoldCheck::Done
            }
        }
    }

    /// The hold timer could not be armed. The screencast stays on, which is the
    /// safe side for a privacy indicator, and the next frame that goes away tries
    /// again.
    fn timer_failed(&mut self) {
        self.timer_armed = false;
    }
}

/// Per-frame state: the requested region (`None` = whole output). A frame is single-use —
/// created, one `copy`, gone.
#[derive(Debug, Default, Clone)]
pub struct FrameState {
    pub region: Option<Rectangle<i32, Logical>>,
    /// The requested output's geometry in SPACE coordinates at capture time. Screencopy
    /// regions are OUTPUT-LOCAL, but the capture hook's contract is GLOBAL space
    /// coordinates (it resolves the containing output and translates back) — this is
    /// what lets a full-output capture land on the right monitor on multi-output.
    pub output_geo: Option<Rectangle<i32, Logical>>,
    /// The client asked for the cursor to be composited into the frame (OBS's
    /// "show mouse cursor"); the capture draws the software cursor when set.
    pub overlay_cursor: bool,
    /// The output the client named. Held `copy_with_damage` requests wake on its
    /// renders, and go away with it.
    pub output: Option<WeakOutput>,
}

/// What one capture renders. Copies with the same shape share one render.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeKey {
    region: Option<Rectangle<i32, Logical>>,
    output_geo: Option<Rectangle<i32, Logical>>,
    cursor: bool,
}

/// One `copy` or `copy_with_damage` waiting to be served.
pub struct PendingCopy {
    frame: ZwlrScreencopyFrameV1,
    buffer: WlBuffer,
    data: FrameState,
    /// `copy_with_damage`: wait for a change, and send damage events before `ready`.
    with_damage: bool,
    /// Failed captures since the last one that worked for this copy.
    failures: u8,
    /// When the retry timer of this copy's last failure lets it try again. Another
    /// copy's older timer leaves it alone.
    retry_at: Option<Instant>,
}

impl PendingCopy {
    fn key(&self) -> ShapeKey {
        ShapeKey {
            region: self.data.region,
            output_geo: self.data.output_geo,
            cursor: self.data.overlay_cursor,
        }
    }

    /// The ledger tracks damage per client BUFFER, not per client: the
    /// xdg-desktop-portal-wlr runs every screencast session over one Wayland
    /// connection, so per-client history let one stream's copy clear another's
    /// damage (review). A stream rotates several buffers, so per-buffer history can
    /// report more damage than the stream's last frame needs, never less.
    fn ledger_key(&self) -> ObjectId {
        self.buffer.id()
    }
}

/// The kept state of one capture shape: its render target and which client buffer
/// has not received which damage yet.
pub struct Shape {
    key: ShapeKey,
    output: Option<WeakOutput>,
    target: Option<CaptureTarget>,
    ledger: Ledger<ObjectId>,
    last_used: Instant,
}

/// Damage a buffer has not received yet, in frame coordinates.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Owed {
    /// The whole frame: the buffer was never filled from this shape, or its last
    /// copy failed.
    full: bool,
    rects: Vec<Rectangle<i32, BufferCoord>>,
}

impl Owed {
    fn whole() -> Self {
        Owed { full: true, rects: Vec::new() }
    }

    fn is_empty(&self) -> bool {
        !self.full && self.rects.is_empty()
    }

    fn add(&mut self, damage: &[Rectangle<i32, BufferCoord>]) {
        if self.full {
            return;
        }
        self.rects
            .extend(damage.iter().filter(|r| r.size.w > 0 && r.size.h > 0));
        if self.rects.len() > MAX_OWED_RECTS {
            let bbox = self.rects.iter().copied().reduce(Rectangle::merge);
            self.rects.clear();
            self.rects.extend(bbox);
        }
    }

    /// The `damage` events for a frame of `size`: never empty, because a
    /// `copy_with_damage` that reports no damage reads as "nothing changed" and
    /// freezes the consumer's stream (review).
    fn events(&self, size: Size<i32, BufferCoord>) -> Vec<Rectangle<i32, BufferCoord>> {
        let frame = Rectangle::from_size(size);
        if !self.full {
            let clipped: Vec<_> = self
                .rects
                .iter()
                .filter_map(|r| r.intersection(frame))
                .filter(|r| r.size.w > 0 && r.size.h > 0)
                .collect();
            if !clipped.is_empty() {
                return clipped;
            }
        }
        vec![frame]
    }
}

/// Per-buffer damage for one shape. Every capture's damage goes to every buffer,
/// and a copy takes that buffer's share. A buffer the ledger does not know is owed
/// the whole frame.
#[derive(Debug)]
pub struct Ledger<K> {
    entries: Vec<(K, Owed)>,
}

impl<K> Default for Ledger<K> {
    fn default() -> Self {
        Ledger { entries: Vec::new() }
    }
}

impl<K: PartialEq + Clone> Ledger<K> {
    /// A capture found `damage`: everyone is owed it.
    fn note(&mut self, damage: &[Rectangle<i32, BufferCoord>]) {
        if damage.is_empty() {
            return;
        }
        for (_, owed) in &mut self.entries {
            owed.add(damage);
        }
    }

    /// Does `key` have anything to receive?
    fn owes(&self, key: &K) -> bool {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .is_none_or(|(_, owed)| !owed.is_empty())
    }

    /// `key` got a frame: return what it was owed and start collecting anew.
    /// The entries stay in the order they were last served, oldest first.
    fn take(&mut self, key: &K) -> Owed {
        let owed = match self.entries.iter().position(|(k, _)| k == key) {
            Some(i) => self.entries.remove(i).1,
            None => {
                if self.entries.len() >= MAX_LEDGER_BUFFERS {
                    self.entries.remove(0);
                }
                Owed::whole()
            }
        };
        self.entries.push((key.clone(), Owed::default()));
        owed
    }

    /// `key`'s copy failed after its damage was decided: owe it everything.
    fn mark_full(&mut self, key: &K) {
        if let Some((_, owed)) = self.entries.iter_mut().find(|(k, _)| k == key) {
            *owed = Owed::whole();
        }
    }

    fn forget(&mut self, key: &K) {
        self.entries.retain(|(k, _)| k != key);
    }
}

/// Note a capture's damage, then split the waiters: plain copies and copies whose
/// buffer is owed something are served, the rest wait for the next change.
/// `info` gives a waiter's `(with_damage, ledger key)`.
fn split_ready<T, K: PartialEq + Clone>(
    ledger: &mut Ledger<K>,
    damage: &[Rectangle<i32, BufferCoord>],
    waiters: Vec<T>,
    info: impl Fn(&T) -> (bool, K),
) -> (Vec<T>, Vec<T>) {
    ledger.note(damage);
    waiters.into_iter().partition(|w| {
        let (with_damage, key) = info(w);
        !with_damage || ledger.owes(&key)
    })
}

/// Move the items matching `pred` out of `v`, keeping the order of both halves.
fn take_where<T>(v: &mut Vec<T>, pred: impl FnMut(&T) -> bool) -> Vec<T> {
    let (out, keep): (Vec<T>, Vec<T>) = std::mem::take(v).into_iter().partition(pred);
    *v = keep;
    out
}

/// Does a cursor move from `from` to `to` change what this frame shows? Only if it
/// draws the cursor and either end lies on its screen: the cursor is drawn only on
/// the screen that contains the pointer (`crate::cursor::cursor_elements`).
fn cursor_wakes(data: &FrameState, from: Point<f64, Logical>, to: Point<f64, Logical>) -> bool {
    data.overlay_cursor
        && data
            .output_geo
            .is_some_and(|g| g.to_f64().contains(from) || g.to_f64().contains(to))
}

/// Is the output a frame was made for still mapped where it was?
fn output_still_there(
    space: &smithay::desktop::Space<smithay::desktop::Window>,
    output: Option<&WeakOutput>,
    geo: Option<Rectangle<i32, Logical>>,
) -> bool {
    geo.is_some()
        && output
            .and_then(WeakOutput::upgrade)
            .is_some_and(|o| space.output_geometry(&o) == geo)
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for TheCore {
    /// Who may even SEE this global. `zwlr_screencopy_v1` has no consent step: a client
    /// that binds it reads the screen silently, indefinitely. So the global is hidden
    /// from every client except the screencast portal, which is the thing that asks the
    /// user. The decision was made from the connecting socket's peer credentials before
    /// the client sent a single request (see `ClientState::for_stream`), so nothing the
    /// client does can change it; a client with no state at all is denied.
    fn can_view(client: Client, _global_data: &()) -> bool {
        client
            .get_data::<crate::state::ClientState>()
            .is_some_and(|d| d.screencast_allowed)
    }

    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for TheCore {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_screencopy_manager_v1::Request;
        match request {
            Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => {
                state.init_screencopy_frame(frame, &output, None, overlay_cursor != 0, data_init);
            }
            Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                let region = Rectangle::new((x, y).into(), (width.max(0), height.max(0)).into());
                state.init_screencopy_frame(frame, &output, Some(region), overlay_cursor != 0, data_init);
            }
            Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, FrameState> for TheCore {
    fn request(
        state: &mut Self,
        _client: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &FrameState,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_screencopy_frame_v1::Request;
        match request {
            Request::Copy { buffer } => {
                state.screencopy_enqueue(frame.clone(), buffer, data.clone(), false);
            }
            // copy_with_damage waits for a change, and OWES a damage event right
            // before ready (the protocol is not optional about it). An empty damage
            // union reads as "nothing changed" and freezes the consumer's stream
            // (review), so a served one always reports at least one rectangle: what
            // changed since this buffer was last filled, or the whole frame when that is
            // unknown (see `Owed::events`).
            Request::CopyWithDamage { buffer } => {
                state.screencopy_enqueue(frame.clone(), buffer, data.clone(), true);
            }
            Request::Destroy => {}
            _ => {}
        }
    }

    /// The client destroyed the frame or disconnected: drop its queued or held copy,
    /// and with it our references to the frame and the client's buffer.
    fn destroyed(state: &mut Self, _client: ClientId, frame: &ZwlrScreencopyFrameV1, _data: &FrameState) {
        state.screencopy_pending.retain(|p| &p.frame != frame);
        state.screencopy_held.retain(|p| &p.frame != frame);
        if state.screencopy_cast.frame_destroyed(Instant::now()) {
            state.screencast_arm_hold(CAST_HOLD);
        }
    }
}

impl TheCore {
    /// Advertise the buffer this frame will fill (whole output or the clamped region).
    fn init_screencopy_frame(
        &mut self,
        frame: New<ZwlrScreencopyFrameV1>,
        output: &smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
        region: Option<Rectangle<i32, Logical>>,
        overlay_cursor: bool,
        data_init: &mut DataInit<'_, Self>,
    ) {
        // Resolve the output's space geometry up front, so the later copy can route
        // the capture to THIS output (not whatever the hook would default to).
        let resolved = Output::from_resource(output);
        let output_geo = resolved.as_ref().and_then(|out| self.space.output_geometry(out));
        let f = data_init.init(
            frame,
            FrameState {
                region,
                output_geo,
                overlay_cursor,
                output: resolved.map(|o| o.downgrade()),
            },
        );
        // Counted from the moment the frame exists: `destroyed` runs for every frame
        // made here, failed ones included.
        if self.screencopy_cast.frame_created() {
            self.screencast_publish(true);
        }
        let Some(size) = self.screencopy_frame_size(output, region) else {
            f.failed();
            return;
        };
        let (w, h) = (size.0.max(1), size.1.max(1));
        let stride = w * 4;
        f.buffer(wl_shm::Format::Abgr8888, w as u32, h as u32, stride as u32);
        if f.version() >= 3 {
            f.buffer_done();
        }
    }

    /// The BUFFER size this frame will fill: the output's panel size, or the region's
    /// footprint on the panel — the region arrives in output-local LOGICAL coordinates
    /// (the protocol's contract), so it is scaled, rotated and clamped by the same
    /// mapping the capture will crop with ([`crate::screenshot::region_to_buffer_rect`]).
    /// Clamping the logical region against the physical mode, as this used to, made
    /// every region capture fail at any scale but 1: the advertised size and the
    /// rendered size disagreed and the copy was refused. `None` if the output has no
    /// mode / the region misses it entirely.
    fn screencopy_frame_size(
        &self,
        output: &smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
        region: Option<Rectangle<i32, Logical>>,
    ) -> Option<(i32, i32)> {
        // Must be the output the client actually asked for — never silently substitute
        // another output's pixels if the resource no longer resolves.
        let out = Output::from_resource(output)?;
        let mode = out.current_mode()?;
        match region {
            None => Some((mode.size.w, mode.size.h)),
            Some(r) => {
                crate::screenshot::region_to_buffer_rect(&out, self.visible_transform(&out), r)
                    .map(|c| (c.size.w, c.size.h))
            }
        }
    }

    /// Queue a copy for the next drain tick. Serving copies the moment they arrived
    /// let a capturing client re-request as fast as frames could be produced — an
    /// uncapped full-scene render + read-back loop on the compositor thread (OBS
    /// held the compositor at ~43% CPU and froze it, cursor included, on connect).
    /// One drain per ~7 ms caps the rate just below the fastest panel here, and
    /// every waiter with the same request shape shares a single capture.
    pub(crate) fn screencopy_enqueue(
        &mut self,
        frame: ZwlrScreencopyFrameV1,
        buffer: WlBuffer,
        data: FrameState,
        with_damage: bool,
    ) {
        if self.screencopy_pending.len() + self.screencopy_held.len() >= MAX_QUEUED {
            // The queue is the flood surface the inline path did not have (review).
            frame.failed();
            return;
        }
        if !output_still_there(&self.space, data.output.as_ref(), data.output_geo) {
            // The screen went away or moved since the frame was made: its geometry
            // would now capture something else.
            frame.failed();
            return;
        }
        self.screencopy_pending.push(PendingCopy {
            frame,
            buffer,
            data,
            with_damage,
            failures: 0,
            retry_at: None,
        });
        self.screencopy_arm_drain(true);
    }

    /// A render of `output` had damage. Moves the `copy_with_damage` requests held
    /// for it back into the queue, where the next drain checks whether their shape
    /// changed. Costs one emptiness check while nobody is recording. Never captures
    /// inline: the callers hold the renderer.
    pub(crate) fn screencopy_output_damaged(&mut self, output: &Output) {
        self.screencopy_wake(|p| p.data.output.as_ref().is_some_and(|o| o == output));
    }

    /// The pointer moved from `from` to `to`. A capture with `overlay_cursor` draws
    /// the cursor itself, but the live render may show no damage for it: the nested
    /// backend leaves the cursor to the host, and the DRM backend may put it on a
    /// hardware plane. So held cursor captures of the screens at either end wake
    /// here. The capture's own damage tracker then reports the cursor's old and new
    /// rectangles, and a pointer on another screen finds no damage and holds again.
    pub(crate) fn screencopy_cursor_moved(
        &mut self,
        from: Point<f64, Logical>,
        to: Point<f64, Logical>,
    ) {
        // A pointer held against a screen edge keeps sending motion that clamps to
        // the same spot: nothing moved, so nothing to capture.
        if self.screencopy_held.is_empty() || from == to {
            return;
        }
        self.screencopy_wake(|p| cursor_wakes(&p.data, from, to));
    }

    /// The cursor image changed (a new shape, or a client cursor surface committed
    /// a new buffer). Wakes held cursor captures of the screen under the pointer.
    ///
    /// The wake runs from the idle list, not here: smithay calls
    /// `SeatHandler::cursor_image` from inside pointer motion with the pointer's
    /// mutex held, and reading the pointer location then would wait on that mutex
    /// forever and freeze the compositor.
    pub(crate) fn screencopy_cursor_image_changed(&mut self) {
        if self.screencopy_held.is_empty() || self.screencopy_cursor_wake_queued {
            return;
        }
        self.screencopy_cursor_wake_queued = true;
        self.loop_handle.insert_idle(|data| {
            let state = &mut data.state;
            state.screencopy_cursor_wake_queued = false;
            let Some(at) = state.seat.get_pointer().map(|p| p.current_location()) else {
                return;
            };
            state.screencopy_wake(|p| cursor_wakes(&p.data, at, at));
        });
    }

    /// Move the held copies matching `pred` back into the queue and arm the drain.
    fn screencopy_wake(&mut self, pred: impl Fn(&PendingCopy) -> bool) {
        // Checked first so a miss does not rebuild the list.
        if !self.screencopy_held.iter().any(&pred) {
            return;
        }
        let woken = take_where(&mut self.screencopy_held, pred);
        self.screencopy_pending.extend(woken);
        self.screencopy_arm_drain(false);
    }

    /// A client buffer is gone: copies into it fail now, and its damage history
    /// goes with it. A held copy would otherwise keep its queue slot and wait for
    /// damage that a static screen never sends. A later buffer with a reused
    /// protocol id has a new `ObjectId`, and starts owed the whole frame either way.
    pub(crate) fn screencopy_buffer_destroyed(&mut self, buffer: &WlBuffer) {
        let into_it = |p: &PendingCopy| &p.buffer == buffer;
        if self.screencopy_held.iter().chain(&self.screencopy_pending).any(into_it) {
            let mut dead = take_where(&mut self.screencopy_held, into_it);
            dead.extend(take_where(&mut self.screencopy_pending, into_it));
            for p in dead {
                p.frame.failed();
            }
        }
        if self.screencopy_shapes.is_empty() {
            return;
        }
        let id = buffer.id();
        for shape in &mut self.screencopy_shapes {
            shape.ledger.forget(&id);
        }
    }

    /// Fail the copies whose screen went away or moved, and free its targets. Runs
    /// on every output change (`refresh_outputs_snapshot`).
    pub(crate) fn screencopy_sweep_outputs(&mut self) {
        if self.screencopy_pending.is_empty()
            && self.screencopy_held.is_empty()
            && self.screencopy_shapes.is_empty()
        {
            return;
        }
        let space = &self.space;
        let gone = |p: &PendingCopy| !output_still_there(space, p.data.output.as_ref(), p.data.output_geo);
        let mut dead = take_where(&mut self.screencopy_held, gone);
        dead.extend(take_where(&mut self.screencopy_pending, gone));
        for p in dead {
            p.frame.failed();
        }
        self.screencopy_shapes
            .retain(|s| output_still_there(space, s.output.as_ref(), s.key.output_geo));
    }

    fn screencopy_arm_drain(&mut self, inline_fallback: bool) {
        if self.screencopy_drain_armed {
            return;
        }
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(
            std::time::Duration::from_millis(7),
        );
        match self.loop_handle.insert_source(timer, |_, _, d| {
            d.state.screencopy_drain_armed = false;
            d.state.screencopy_drain();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        }) {
            Ok(_) => self.screencopy_drain_armed = true,
            Err(e) if inline_fallback => {
                // No timer: serve inline rather than starve the client.
                tracing::warn!(error = %e, "screencopy: no drain timer; serving inline");
                self.screencopy_drain();
            }
            Err(e) => {
                // Called from a render, so no inline capture. Fail the queue rather
                // than leave it waiting for an event that may never come; clients
                // ask again.
                tracing::warn!(error = %e, "screencopy: no drain timer; failing queued copies");
                for p in std::mem::take(&mut self.screencopy_pending) {
                    p.frame.failed();
                }
            }
        }
    }

    pub(crate) fn screencopy_drain(&mut self) {
        let pending = std::mem::take(&mut self.screencopy_pending);
        // Group by request shape: one capture serves every waiter of that shape (an
        // OBS scene with several captures of one output costs one render, not N).
        let mut groups: Vec<(ShapeKey, Vec<PendingCopy>)> = Vec::new();
        for p in pending {
            if !p.frame.is_alive() {
                continue; // destroyed (or its client died) while queued
            }
            let key = p.key();
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => v.push(p),
                None => groups.push((key, vec![p])),
            }
        }
        for (key, waiters) in groups {
            self.screencopy_serve_group(key, waiters);
        }
        self.screencopy_arm_evict();
    }

    /// Render the shape once into its kept target, then blit the result into every
    /// waiter that is due (`ready`, or `failed` on any problem). Waiters whose buffer
    /// has seen everything go back to the held list. Forces opaque alpha
    /// (post-composite alpha is meaningless).
    fn screencopy_serve_group(&mut self, key: ShapeKey, waiters: Vec<PendingCopy>) {
        let Some(capture) = self.capture_hook.clone() else {
            tracing::warn!("screencopy: no capture backend (TTY backend?)");
            for p in waiters {
                p.frame.failed();
            }
            return;
        };
        let mut shape = match self.screencopy_shapes.iter().position(|s| s.key == key) {
            Some(i) => self.screencopy_shapes.swap_remove(i),
            None => {
                if self.screencopy_shapes.len() >= MAX_SHAPES {
                    // Free the least recently used target. Its clients only lose
                    // their damage history: their next copy reports the whole frame.
                    if let Some(i) = self
                        .screencopy_shapes
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, s)| s.last_used)
                        .map(|(i, _)| i)
                    {
                        self.screencopy_shapes.swap_remove(i);
                    }
                }
                Shape {
                    key,
                    output: waiters.first().and_then(|p| p.data.output.clone()),
                    target: None,
                    ledger: Ledger::default(),
                    last_used: Instant::now(),
                }
            }
        };
        // Output-local region → global space coordinates (the hook's contract). A
        // whole-output capture becomes the output's full geometry, so it routes to the
        // RIGHT monitor on multi-output instead of the space's first.
        let global_region = match (key.output_geo, key.region) {
            (Some(geo), Some(r)) => Some(Rectangle::new(geo.loc + r.loc, r.size)),
            (Some(geo), None) => Some(geo),
            (None, r) => r, // output already gone; the hook will fail the frame
        };
        // The render runs even when the damage misses a region's crop: the kept
        // texture has to match the tracker's state for the next age-1 render. It
        // redraws only the damage, and the sink skips the read-back.
        let mut sink = ServeSink {
            waiters,
            serve: Vec::new(),
            hold: Vec::new(),
            ledger: &mut shape.ledger,
        };
        if !capture(self, global_region, key.cursor, &mut shape.target, &mut sink) {
            tracing::debug!("screencopy: capture failed");
        }
        let (hold, retry) = sink.finish();
        shape.last_used = Instant::now();
        self.screencopy_shapes.push(shape);
        self.screencopy_held.extend(hold);
        if retry {
            self.screencopy_arm_retry();
        }
    }

    /// Wake the copies a failed capture put back on hold after [`CAPTURE_RETRY`].
    /// The timer wakes only copies whose `retry_at` has passed, so it never cuts
    /// short the wait of a copy that failed later. Without a timer they fail now
    /// rather than wait for damage that may not come.
    fn screencopy_arm_retry(&mut self) {
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(CAPTURE_RETRY);
        if let Err(e) = self.loop_handle.insert_source(timer, |_, _, d| {
            let now = Instant::now();
            d.state.screencopy_wake(|p| retry_due(p.retry_at, now));
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        }) {
            tracing::warn!(error = %e, "screencopy: no retry timer; failing the copies");
            for p in take_where(&mut self.screencopy_held, |p| p.retry_at.is_some()) {
                p.frame.failed();
            }
        }
    }

    /// Free shapes nobody captured for [`SHAPE_IDLE`]: each holds an output-sized
    /// texture. A shape with a queued or held copy keeps its ledger, since that is
    /// what the held copy waits on, but drops the texture; the next capture starts a
    /// new one and reports the whole frame.
    fn screencopy_arm_evict(&mut self) {
        if self.screencopy_evict_armed || self.screencopy_shapes.is_empty() {
            return;
        }
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(SHAPE_IDLE);
        match self.loop_handle.insert_source(timer, |_, _, d| {
            d.state.screencopy_evict_armed = false;
            d.state.screencopy_evict_idle();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        }) {
            Ok(_) => self.screencopy_evict_armed = true,
            Err(e) => tracing::warn!(error = %e, "screencopy: no eviction timer"),
        }
    }

    fn screencopy_evict_idle(&mut self) {
        let now = Instant::now();
        let (pending, held) = (&self.screencopy_pending, &self.screencopy_held);
        self.screencopy_shapes.retain_mut(|s| {
            if now.duration_since(s.last_used) < SHAPE_IDLE {
                return true;
            }
            s.target = None;
            pending.iter().chain(held).any(|p| p.key() == s.key)
        });
        self.screencopy_arm_evict();
    }

    /// Publish `Core1.ScreencastActive`. Called only when it changed.
    fn screencast_publish(&mut self, active: bool) {
        tracing::info!(active, "screencopy: ScreencastActive changed");
        self.shared.set_screencast_active(active);
        if let Some(tx) = self.bus_signal_tx.as_ref() {
            let _ = tx.send(crate::bus::BusSignal::ScreencastActiveChanged);
        }
    }

    /// Check again after `after` whether the screencast stopped (see [`CastActivity`]).
    fn screencast_arm_hold(&mut self, after: Duration) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        if let Err(e) = self.loop_handle.insert_source(Timer::from_duration(after), |_, _, d| {
            match d.state.screencopy_cast.hold_elapsed(Instant::now()) {
                HoldCheck::Wait(left) => TimeoutAction::ToDuration(left),
                HoldCheck::Off => {
                    d.state.screencast_publish(false);
                    TimeoutAction::Drop
                }
                HoldCheck::Done => TimeoutAction::Drop,
            }
        }) {
            tracing::warn!(error = %e, "screencopy: no screencast hold timer; it stays on");
            self.screencopy_cast.timer_failed();
        }
    }
}

/// Serves one shape's waiters from inside the capture: decides who is due once the
/// damage is known, and blits straight from the GPU mapping.
struct ServeSink<'a> {
    /// Not decided yet (the capture failed before its damage report).
    waiters: Vec<PendingCopy>,
    /// Due, waiting for the pixels.
    serve: Vec<PendingCopy>,
    /// Nothing new for them; they wait for the next damaged render.
    hold: Vec<PendingCopy>,
    ledger: &'a mut Ledger<ObjectId>,
}

impl CaptureSink for ServeSink<'_> {
    fn damage(
        &mut self,
        damage: &[Rectangle<i32, BufferCoord>],
        _frame: Size<i32, BufferCoord>,
    ) -> bool {
        let waiters = std::mem::take(&mut self.waiters);
        let (serve, mut hold) = split_ready(self.ledger, damage, waiters, |p| {
            (p.with_damage, p.ledger_key())
        });
        // The capture worked for the copies it holds: their retries start over, and
        // a stale retry timer leaves them alone.
        for p in &mut hold {
            p.failures = 0;
            p.retry_at = None;
        }
        self.serve = serve;
        self.hold = hold;
        !self.serve.is_empty()
    }

    fn pixels(&mut self, pixels: &[u8], size: Size<i32, BufferCoord>) {
        for p in std::mem::take(&mut self.serve) {
            serve_one(&p, self.ledger, pixels, size);
        }
    }
}

impl ServeSink<'_> {
    /// Answer what the failed capture left unanswered, if anything; hand back the
    /// copies to hold, and whether some of them wait for a retry. A
    /// `copy_with_damage` goes back on hold for a retry, a plain copy or one out of
    /// retries fails. The ledger needs no fix-up: a copy that never got its pixels
    /// never took what it was owed.
    fn finish(self) -> (Vec<PendingCopy>, bool) {
        let mut hold = self.hold;
        let mut retry = false;
        let retry_at = Instant::now() + CAPTURE_RETRY;
        for mut p in self.waiters.into_iter().chain(self.serve) {
            if retry_after_failure(p.with_damage, &mut p.failures) {
                p.retry_at = Some(retry_at);
                hold.push(p);
                retry = true;
            } else {
                p.frame.failed();
            }
        }
        (hold, retry)
    }
}

/// A capture failed with this copy waiting: may it wait for the next one? Counts
/// the failure.
fn retry_after_failure(with_damage: bool, failures: &mut u8) -> bool {
    *failures = failures.saturating_add(1);
    with_damage && *failures < MAX_CAPTURE_FAILURES
}

/// Has the wait after this copy's last failure ended?
fn retry_due(retry_at: Option<Instant>, now: Instant) -> bool {
    retry_at.is_some_and(|at| at <= now)
}

/// Blit one frame and answer it: flags, the owed damage (for `copy_with_damage`),
/// then `ready`. On failure the client is owed the whole frame next time, since it
/// never got this one.
fn serve_one(
    p: &PendingCopy,
    ledger: &mut Ledger<ObjectId>,
    pixels: &[u8],
    size: Size<i32, BufferCoord>,
) {
    let (sw, sh) = (size.w.max(0) as usize, size.h.max(0) as usize);
    if let Err(reason) = blit_into_shm(&p.buffer, pixels, sw, sh) {
        tracing::warn!(reason, "screencopy: blit rejected");
        ledger.mark_full(&p.ledger_key());
        p.frame.failed();
        return;
    }
    let owed = ledger.take(&p.ledger_key());
    // The blit un-flipped the read-back, so the buffer really is top-down now and
    // no y_invert is owed.
    p.frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
    if p.with_damage && p.frame.version() >= 2 {
        // Owed IMMEDIATELY before ready, after flags, which strict clients require
        // first (review).
        for r in owed.events(size) {
            p.frame.damage(
                r.loc.x.max(0) as u32,
                r.loc.y.max(0) as u32,
                r.size.w.max(0) as u32,
                r.size.h.max(0) as u32,
            );
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    p.frame.ready((secs >> 32) as u32, secs as u32, now.subsec_nanos());
}

/// Copy the bottom-up read-back into the client's shm buffer, after checking every
/// client-controlled field of it.
fn blit_into_shm(buffer: &WlBuffer, pixels: &[u8], sw: usize, sh: usize) -> Result<(), &'static str> {
    if !buffer.is_alive() {
        // The client destroyed the buffer while the frame was parked: the pool
        // mapping is pinned only by our clone, and a ready() would lie about a
        // frame nobody can see (review). The inline path could never hit this.
        return Err("buffer destroyed");
    }
    let blit = shm::with_buffer_contents_mut(buffer, |ptr, len, data: BufferData| {
        if data.format != wl_shm::Format::Abgr8888 {
            return Err("unexpected buffer format");
        }
        // `BufferData`'s fields are CLIENT-controlled i32s. Reject anything negative or
        // degenerate BEFORE casting to usize — a negative offset/stride/size would wrap
        // the bound check and let the unsafe copy write outside the mapping.
        if data.offset < 0
            || data.width <= 0
            || data.height <= 0
            || data.stride < data.width.saturating_mul(4)
        {
            return Err("invalid buffer geometry");
        }
        // The client must submit exactly the buffer we advertised (== the capture size),
        // or we'd report a successful `ready` for a partially-written frame.
        if data.width as i64 != sw as i64 || data.height as i64 != sh as i64 {
            return Err("buffer does not match the advertised frame size");
        }
        let (w, h) = (sw, sh);
        let dstride = data.stride as usize;
        let offset = data.offset as usize;
        let last_row_end = offset
            .checked_add(h.saturating_sub(1).saturating_mul(dstride))
            .and_then(|v| v.checked_add(w * 4));
        if pixels.len() < w * h * 4 || last_row_end.is_none_or(|end| end > len) {
            return Err("buffer too small");
        }
        // SAFETY: shm handed us `ptr`/`len` for a live, writable mapping of this
        // buffer, and it stays mapped for the duration of this closure. Taking the
        // slice ONCE here replaces per-pixel pointer arithmetic with bounds-checked
        // indexing in `blit_bottom_up`, which is also what makes it unit-testable.
        let dst = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
        if !blit_bottom_up(pixels, w, h, dst, offset, dstride) {
            return Err("buffer too small");
        }
        Ok(())
    });
    match blit {
        Ok(r) => r,
        Err(_) => Err("not an shm buffer"),
    }
}

/// Copy a BOTTOM-UP RGBA read-back into a TOP-DOWN client buffer, honouring the client's
/// `offset`/`stride` and forcing opaque alpha.
///
/// The orientation is the whole point. `screenshot::capture_offscreen` renders through a
/// `Transform::Flipped180` damage tracker and returns GL read-back order, i.e. row 0 is the
/// BOTTOM of the screen — which is why the PNG path (`screenshot::write_png`) walks its rows
/// in reverse. This path used to copy row-for-row while claiming the source was top-down;
/// both comments could not be right, and on real hardware the screencast came out upside
/// down while screenshots did not (user report: OBS on the DRM session).
///
/// Mirroring the source row here rather than sending `y_invert` is deliberate: the flag is a
/// hint clients honour inconsistently, and this copy already touches every row, so reversing
/// the index is free.
///
/// Returns false (rather than panicking or writing out of bounds) if either side is too
/// small — this runs on the compositor thread, where a panic is a dead session.
fn blit_bottom_up(
    pixels: &[u8],
    w: usize,
    h: usize,
    dst: &mut [u8],
    offset: usize,
    dstride: usize,
) -> bool {
    let row_bytes = match w.checked_mul(4) {
        Some(n) => n,
        None => return false,
    };
    for y in 0..h {
        // Row y of the OUTPUT is row (h-1-y) of the bottom-up SOURCE.
        let src = match (h - 1 - y).checked_mul(row_bytes) {
            Some(n) => n,
            None => return false,
        };
        let drow = match y.checked_mul(dstride).and_then(|n| n.checked_add(offset)) {
            Some(n) => n,
            None => return false,
        };
        let (Some(s), Some(d)) = (
            pixels.get(src..src.saturating_add(row_bytes)),
            dst.get_mut(drow..drow.saturating_add(row_bytes)),
        ) else {
            return false;
        };
        for (out, inp) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
            out[0] = inp[0];
            out[1] = inp[1];
            out[2] = inp[2];
            out[3] = 255; // post-composite alpha is meaningless; force opaque
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{
        blit_bottom_up, retry_after_failure, retry_due, split_ready, take_where, CastActivity,
        HoldCheck, Ledger, Owed, CAPTURE_RETRY, CAST_HOLD, MAX_CAPTURE_FAILURES,
        MAX_LEDGER_BUFFERS, MAX_OWED_RECTS,
    };
    use smithay::utils::{Buffer as BufferCoord, Rectangle, Size};

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, BufferCoord> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn frame() -> Size<i32, BufferCoord> {
        (100, 50).into()
    }

    #[test]
    fn a_screencast_turns_on_with_its_first_frame_and_off_after_the_hold() {
        let t0 = std::time::Instant::now();
        let mut cast = CastActivity::default();
        // Nothing to hold before anything started.
        assert!(!cast.frame_destroyed(t0));
        assert_eq!(cast.hold_elapsed(t0), HoldCheck::Done);

        assert!(cast.frame_created(), "the first frame turns it on");
        assert!(!cast.frame_created(), "a second frame announces nothing");
        assert!(!cast.frame_destroyed(t0), "one frame is still live");
        assert!(cast.frame_destroyed(t0), "the last frame arms the hold timer");
        assert!(cast.active);

        // Frames come and go while the timer runs: no second timer, no change.
        assert!(!cast.frame_created());
        let t1 = t0 + CAST_HOLD / 2;
        assert!(!cast.frame_destroyed(t1));
        // The timer fires a hold after the first gap; the last gap is younger.
        assert_eq!(cast.hold_elapsed(t0 + CAST_HOLD), HoldCheck::Wait(CAST_HOLD / 2));
        assert!(cast.active);
        assert_eq!(cast.hold_elapsed(t1 + CAST_HOLD), HoldCheck::Off);
        assert!(!cast.active);

        // A new screencast turns it on again and arms a new timer when it ends.
        assert!(cast.frame_created());
        assert!(cast.frame_destroyed(t1 + CAST_HOLD));
    }

    #[test]
    fn the_hold_timer_stops_while_a_frame_is_live_and_rearms_later() {
        let t0 = std::time::Instant::now();
        let mut cast = CastActivity::default();
        assert!(cast.frame_created());
        assert!(cast.frame_destroyed(t0));
        assert!(!cast.frame_created());
        // A frame is live when the timer fires: it stops, the screencast stays on.
        assert_eq!(cast.hold_elapsed(t0 + CAST_HOLD), HoldCheck::Done);
        assert!(cast.active);
        assert!(cast.frame_destroyed(t0 + CAST_HOLD), "the next gap arms a new timer");

        // A timer that could not be armed leaves it on and lets the next gap retry.
        cast.timer_failed();
        assert!(!cast.frame_created());
        assert!(cast.frame_destroyed(t0 + CAST_HOLD * 2));
        assert!(cast.active);
    }

    #[test]
    fn a_held_copy_survives_a_few_failed_captures_and_a_plain_copy_none() {
        let mut failures = 0;
        for _ in 1..MAX_CAPTURE_FAILURES {
            assert!(retry_after_failure(true, &mut failures));
        }
        // Out of retries: a permanent failure still fails the copy.
        assert!(!retry_after_failure(true, &mut failures));
        // A plain copy wants an answer now, not after the next change.
        assert!(!retry_after_failure(false, &mut 0));
    }

    #[test]
    fn a_retry_timer_skips_copies_that_failed_after_it_was_set() {
        let t0 = std::time::Instant::now();
        let first = Some(t0 + CAPTURE_RETRY);
        let later = Some(t0 + CAPTURE_RETRY + std::time::Duration::from_millis(40));
        // The first failure's timer fires: only its own copy is due.
        let fired = t0 + CAPTURE_RETRY;
        assert!(retry_due(first, fired));
        assert!(!retry_due(later, fired));
        // A copy that never failed is never woken by a retry timer.
        assert!(!retry_due(None, fired));
    }

    #[test]
    fn a_client_the_ledger_never_saw_is_owed_the_whole_frame() {
        let mut ledger: Ledger<u32> = Ledger::default();
        assert!(ledger.owes(&1));
        let owed = ledger.take(&1);
        assert_eq!(owed.events(frame()), vec![rect(0, 0, 100, 50)]);
        // Now it is tracked, and nothing changed since.
        assert!(!ledger.owes(&1));
    }

    #[test]
    fn damage_is_owed_to_every_client_until_each_takes_it() {
        let mut ledger: Ledger<u32> = Ledger::default();
        ledger.take(&1);
        ledger.take(&2);
        ledger.note(&[rect(10, 10, 5, 5)]);
        assert!(ledger.owes(&1) && ledger.owes(&2));
        assert_eq!(ledger.take(&1).events(frame()), vec![rect(10, 10, 5, 5)]);
        assert!(!ledger.owes(&1));
        // Client 2 has not copied yet: it collects the next damage on top.
        ledger.note(&[rect(0, 0, 1, 1)]);
        assert_eq!(
            ledger.take(&2).events(frame()),
            vec![rect(10, 10, 5, 5), rect(0, 0, 1, 1)]
        );
        assert_eq!(ledger.take(&1).events(frame()), vec![rect(0, 0, 1, 1)]);
    }

    #[test]
    fn an_empty_capture_owes_nothing_and_empty_rects_are_ignored() {
        let mut ledger: Ledger<u32> = Ledger::default();
        ledger.take(&1);
        ledger.note(&[]);
        ledger.note(&[rect(5, 5, 0, 10)]);
        assert!(!ledger.owes(&1));
    }

    #[test]
    fn many_rects_collapse_into_their_bounding_box() {
        let mut ledger: Ledger<u32> = Ledger::default();
        ledger.take(&1);
        for i in 0..=MAX_OWED_RECTS as i32 {
            ledger.note(&[rect(i, i, 1, 1)]);
        }
        let n = MAX_OWED_RECTS as i32 + 1;
        assert_eq!(ledger.take(&1).events(frame()), vec![rect(0, 0, n, n)]);
    }

    #[test]
    fn a_failed_copy_owes_the_whole_frame_again() {
        let mut ledger: Ledger<u32> = Ledger::default();
        ledger.take(&1);
        ledger.note(&[rect(1, 1, 1, 1)]);
        ledger.mark_full(&1);
        assert_eq!(ledger.take(&1).events(frame()), vec![rect(0, 0, 100, 50)]);
    }

    #[test]
    fn forgotten_and_evicted_clients_start_over_with_the_whole_frame() {
        let mut ledger: Ledger<u32> = Ledger::default();
        ledger.take(&1);
        ledger.forget(&1);
        assert_eq!(ledger.take(&1), Owed::whole());
        // Filling the ledger pushes the oldest client out.
        for c in 2..=MAX_LEDGER_BUFFERS as u32 {
            ledger.take(&c);
        }
        ledger.take(&100);
        assert!(ledger.owes(&1));
        assert!(!ledger.owes(&100));
    }

    #[test]
    fn the_least_recently_served_client_is_evicted_first() {
        let mut ledger: Ledger<u32> = Ledger::default();
        for c in 1..=MAX_LEDGER_BUFFERS as u32 {
            ledger.take(&c);
        }
        // Client 1 copies again, so client 2 is now the stalest.
        ledger.take(&1);
        ledger.take(&100);
        assert!(!ledger.owes(&1));
        assert!(ledger.owes(&2));
    }

    #[test]
    fn damage_events_are_clipped_to_the_frame_and_never_empty() {
        let owed = Owed { full: false, rects: vec![rect(90, 40, 20, 20)] };
        assert_eq!(owed.events(frame()), vec![rect(90, 40, 10, 10)]);
        // Entirely outside: report the whole frame rather than nothing.
        let outside = Owed { full: false, rects: vec![rect(200, 200, 5, 5)] };
        assert_eq!(outside.events(frame()), vec![rect(0, 0, 100, 50)]);
        assert_eq!(Owed::default().events(frame()), vec![rect(0, 0, 100, 50)]);
    }

    /// `(with_damage, client)` stands in for a pending copy.
    type Waiters = Vec<(bool, u32)>;

    fn split(ledger: &mut Ledger<u32>, damage: &[Rectangle<i32, BufferCoord>], waiters: Waiters) -> (Waiters, Waiters) {
        split_ready(ledger, damage, waiters, |w| *w)
    }

    #[test]
    fn copy_with_damage_is_held_while_nothing_changed() {
        let mut ledger: Ledger<u32> = Ledger::default();
        // First copy_with_damage: unknown client, served with full damage.
        let (serve, hold) = split(&mut ledger, &[rect(0, 0, 100, 50)], vec![(true, 1)]);
        assert_eq!((serve.len(), hold.len()), (1, 0));
        ledger.take(&1);
        // Static screen: the check render finds no damage, so the copy waits.
        let (serve, hold) = split(&mut ledger, &[], vec![(true, 1)]);
        assert_eq!((serve, hold), (vec![], vec![(true, 1)]));
        // A plain copy in the same group is still served at once.
        let (serve, hold) = split(&mut ledger, &[], vec![(false, 2), (true, 1)]);
        assert_eq!((serve, hold), (vec![(false, 2)], vec![(true, 1)]));
        // The output changed: the held copy is due, with only that damage.
        let (serve, hold) = split(&mut ledger, &[rect(3, 4, 5, 6)], vec![(true, 1)]);
        assert_eq!((serve, hold), (vec![(true, 1)], vec![]));
        assert_eq!(ledger.take(&1).events(frame()), vec![rect(3, 4, 5, 6)]);
    }

    #[test]
    fn damage_another_client_triggered_is_still_owed_to_a_held_one() {
        let mut ledger: Ledger<u32> = Ledger::default();
        ledger.take(&1);
        ledger.take(&2);
        // Client 2's plain copy renders and finds damage; client 1 is not waiting.
        let (serve, _) = split(&mut ledger, &[rect(1, 1, 2, 2)], vec![(false, 2)]);
        assert_eq!(serve.len(), 1);
        ledger.take(&2);
        // Client 1's later copy_with_damage finds no new damage in its own render,
        // but it never received the earlier change, so it is served.
        let (serve, hold) = split(&mut ledger, &[], vec![(true, 1)]);
        assert_eq!((serve.len(), hold.len()), (1, 0));
        assert_eq!(ledger.take(&1).events(frame()), vec![rect(1, 1, 2, 2)]);
    }

    #[test]
    fn a_cursor_move_is_owed_as_its_old_and_new_rectangles() {
        // A held cursor capture wakes on pointer motion; its render reports the
        // cursor's old and new spots, and that is exactly what the client gets.
        let mut ledger: Ledger<u32> = Ledger::default();
        ledger.take(&1);
        let (old, new) = (rect(10, 10, 24, 24), rect(40, 12, 24, 24));
        let (serve, hold) = split(&mut ledger, &[old, new], vec![(true, 1)]);
        assert_eq!((serve.len(), hold.len()), (1, 0));
        assert_eq!(ledger.take(&1).events(frame()), vec![old, new]);
        // The pointer moved on another screen: this render finds nothing, the copy
        // waits again.
        let (serve, hold) = split(&mut ledger, &[], vec![(true, 1)]);
        assert_eq!((serve.len(), hold.len()), (0, 1));
    }

    #[test]
    fn cursor_motion_wakes_only_cursor_captures_of_the_screens_it_touches() {
        use super::{cursor_wakes, FrameState};
        use smithay::utils::{Logical, Point};
        let left = Some(Rectangle::<i32, Logical>::new((0, 0).into(), (100, 100).into()));
        let cursor = FrameState { output_geo: left, overlay_cursor: true, ..Default::default() };
        let plain = FrameState { output_geo: left, overlay_cursor: false, ..Default::default() };
        let p = |x: f64, y: f64| Point::<f64, Logical>::from((x, y));
        assert!(cursor_wakes(&cursor, p(10.0, 10.0), p(20.0, 20.0)));
        // Leaving the screen and entering it both change it.
        assert!(cursor_wakes(&cursor, p(50.0, 50.0), p(150.0, 50.0)));
        assert!(cursor_wakes(&cursor, p(150.0, 50.0), p(50.0, 50.0)));
        // Motion entirely on another screen does not.
        assert!(!cursor_wakes(&cursor, p(150.0, 50.0), p(160.0, 50.0)));
        // A capture without the cursor never wakes on motion.
        assert!(!cursor_wakes(&plain, p(10.0, 10.0), p(20.0, 20.0)));
        // Nor one whose screen is unknown.
        let lost = FrameState { overlay_cursor: true, ..Default::default() };
        assert!(!cursor_wakes(&lost, p(10.0, 10.0), p(20.0, 20.0)));
    }

    #[test]
    fn two_streams_on_one_connection_keep_separate_damage() {
        // The portal runs every screencast over one connection; the ledger is keyed
        // by buffer, so stream A's copies (buffers 10, 11) never clear stream B's
        // (buffer 20).
        let mut ledger: Ledger<u32> = Ledger::default();
        let (serve, _) = split(&mut ledger, &[rect(0, 0, 100, 50)], vec![(true, 10)]);
        assert_eq!(serve.len(), 1);
        assert_eq!(ledger.take(&10), Owed::whole());
        // Static screen, B's first copy_with_damage: still served, in full.
        let (serve, hold) = split(&mut ledger, &[], vec![(true, 20)]);
        assert_eq!((serve, hold), (vec![(true, 20)], vec![]));
        assert_eq!(ledger.take(&20).events(frame()), vec![rect(0, 0, 100, 50)]);
        // Damage, then A fills buffer 10 again: B is still owed that damage.
        ledger.note(&[rect(5, 5, 5, 5)]);
        ledger.take(&10);
        assert!(ledger.owes(&20));
        assert_eq!(ledger.take(&20).events(frame()), vec![rect(5, 5, 5, 5)]);
        // A's second buffer was never filled: owed the whole frame. Per-buffer
        // history can over-report for a stream, never under-report.
        assert_eq!(ledger.take(&11), Owed::whole());
    }

    #[test]
    fn take_where_moves_only_the_matches_and_keeps_order() {
        let mut held = vec![1, 2, 3, 4, 5];
        let woken = take_where(&mut held, |n| n % 2 == 0);
        assert_eq!(woken, vec![2, 4]);
        assert_eq!(held, vec![1, 3, 5]);
    }

    #[test]
    fn held_copies_wake_only_for_their_own_output() {
        use smithay::output::{Output, PhysicalProperties, Subpixel};
        let make = |name: &str| {
            Output::new(
                name.into(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "test".into(),
                    model: "test".into(),
                },
            )
        };
        let (a, b) = (make("A"), make("B"));
        let mut held = vec![(1, Some(a.downgrade())), (2, Some(b.downgrade())), (3, None)];
        let woken = take_where(&mut held, |(_, o)| o.as_ref().is_some_and(|o| o == &b));
        assert_eq!(woken.iter().map(|(n, _)| *n).collect::<Vec<_>>(), vec![2]);
        assert_eq!(held.len(), 2);
        // A dropped output no longer matches anything.
        drop(a);
        assert!(held.iter().all(|(_, o)| o.as_ref().and_then(|o| o.upgrade()).is_none()));
    }

    /// One distinct byte per row, so a flip is unmistakable.
    fn src_rows(w: usize, h: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            for _ in 0..w {
                v.extend_from_slice(&[row as u8, 0, 0, 0]);
            }
        }
        v
    }

    #[test]
    fn bottom_up_source_lands_top_down() {
        let (w, h) = (3usize, 4usize);
        let pixels = src_rows(w, h); // source row 0 = BOTTOM of the screen
        let mut dst = vec![0u8; w * h * 4];
        assert!(blit_bottom_up(&pixels, w, h, &mut dst, 0, w * 4));
        // Output row 0 must be the screen's TOP, i.e. source row h-1.
        for y in 0..h {
            let got = dst[y * w * 4];
            assert_eq!(got, (h - 1 - y) as u8, "output row {y} came from the wrong source row");
        }
    }

    #[test]
    fn honours_stride_and_offset_and_forces_opaque() {
        let (w, h) = (2usize, 2usize);
        let pixels = src_rows(w, h);
        let (offset, dstride) = (5usize, w * 4 + 3); // deliberately padded + misaligned
        let mut dst = vec![7u8; offset + dstride * h + 8];
        assert!(blit_bottom_up(&pixels, w, h, &mut dst, offset, dstride));
        assert_eq!(dst[offset], (h - 1) as u8); // first output row = top of screen
        assert_eq!(dst[offset + dstride], 0); // second = bottom
        for y in 0..h {
            for x in 0..w {
                assert_eq!(dst[offset + y * dstride + x * 4 + 3], 255, "alpha not forced");
            }
        }
        // Bytes outside every written row are untouched.
        assert_eq!(dst[offset - 1], 7);
        assert_eq!(*dst.last().unwrap(), 7);
    }

    #[test]
    fn refuses_rather_than_panics_when_either_side_is_short() {
        let (w, h) = (4usize, 4usize);
        let pixels = src_rows(w, h);
        let mut small = vec![0u8; 8];
        assert!(!blit_bottom_up(&pixels, w, h, &mut small, 0, w * 4));
        let mut dst = vec![0u8; w * h * 4];
        assert!(!blit_bottom_up(&pixels[..16], w, h, &mut dst, 0, w * 4));
    }
}
