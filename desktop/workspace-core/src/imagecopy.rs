//! `ext-image-copy-capture-v1`, with output sources from `ext-image-capture-source-v1`.
//!
//! xdg-desktop-portal-wlr 0.8.4 drives its PipeWire stream itself, and only asks for
//! the next frame on its own with this protocol. Over wlr-screencopy every share
//! froze after the first frame. So the portal needs these globals. Like
//! wlr-screencopy, only the screencast portal can see them
//! ([`crate::screencopy::screencast_visible`]).
//!
//! A client makes a source for a `wl_output`, then a session for the source. The
//! session advertises its buffer constraints: two shm formats (`Abgr8888`, the format
//! of the read-back, and `Xbgr8888`, see [`SHM_FORMATS`]), the output's mode size,
//! then `done`. A session has one frame at
//! a time. A frame's `capture` joins the screencopy queue ([`crate::screencopy`]):
//! the first frame of a session is served at the next drain tick, and every later one
//! waits until the screen changed, so a static screen costs no read-backs. A served
//! frame gets its transform, damage, presentation time and `ready`.
//!
//! A session holds one frame at a time, but the slot frees as soon as the frame is
//! answered (`ready` or `failed`), as in wlroots: the client may make the next frame
//! before it has read the answer and destroyed the old one. xdg-desktop-portal-wlr
//! 0.8.4 also makes a new frame while its last one still waits for damage (on a
//! still screen, whenever its PipeWire stream starts streaming again): the waiting
//! frame then counts as abandoned and is dropped without an event, see
//! [`MAX_ABANDONED_FRAMES`]. Only a frame made while the last one was never captured,
//! or past that limit, is the protocol's `duplicate_frame` error.
//!
//! When the output goes away the session gets `stopped`. A mode or transform change
//! sends new constraints. A cursor session gets a capture session that is stopped from
//! the start: the Core draws the cursor into the frame when asked (`paint_cursors`),
//! and has no separate cursor capture.
//!
//! Smithay 0.7 has no handler for these protocols, so the dispatch is here. It is
//! generic over [`ImageCopyHandler`], which lets the tests run it against a real
//! client without the compositor.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::{Buffer as _, Fourcc, Modifier};
use smithay::output::{Output, WeakOutput};
use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::{
    ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
    ext_output_image_capture_source_manager_v1::{self, ExtOutputImageCaptureSourceManagerV1},
};
use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
};
use smithay::utils::{Buffer as BufferCoord, Clock, Monotonic, Rectangle, Size, Transform};

use crate::screencopy::{Failure, FrameState, Reply};
use crate::state::WorkspaceCore;

/// Sessions that may run at once, across all clients. A session past this is
/// stopped at once. Each one is small, but every output change walks them all.
const MAX_SESSIONS: usize = 16;

/// Abandoned frames a session may have alive at once. A frame is abandoned when the
/// client makes a new frame while a captured one still waits; it counts until the
/// client destroys it. xdg-desktop-portal-wlr 0.8.4 abandons one each time its
/// PipeWire stream starts streaming again while a frame waits, which on a still
/// screen happens at the start of a share and on each renegotiation, and it never
/// destroys them before the share ends. Reaching the limit is the protocol error,
/// which disconnects the portal and ends every share it runs, so the limit sits far
/// above what a share does: 256 restarts would be one every minute for over four
/// hours. It still bounds what a misbehaving client can pile up. An abandoned frame
/// holds no buffer, queue slot or render target, only its protocol object and a
/// few dozen bytes of state, so 256 per session across [`MAX_SESSIONS`] sessions is
/// at most 4096 small objects, well under a megabyte, all freed when the client
/// disconnects.
const MAX_ABANDONED_FRAMES: u16 = 256;

/// The shm formats a session offers. The read-back produces `Abgr8888`, and
/// `Xbgr8888` has the same bytes with the fourth one unused, so both take the same
/// copy. Both must be listed: xdg-desktop-portal-wlr 0.8 offers PipeWire each shm
/// format and its variant without alpha (RGBA and RGBx), then looks for the one the
/// consumer picked among these, and crashed when a browser picked RGBx while only
/// `Abgr8888` was listed ("xdpw: unable to find format").
pub const SHM_FORMATS: [wl_shm::Format; 2] = [wl_shm::Format::Abgr8888, wl_shm::Format::Xbgr8888];

/// DRM formats offered for zero-copy GPU capture, opaque first.
const DMABUF_FOURCCS: [Fourcc; 4] = [
    Fourcc::Xrgb8888,
    Fourcc::Xbgr8888,
    Fourcc::Argb8888,
    Fourcc::Abgr8888,
];

/// DMABUF constraints a session advertises alongside `SHM_FORMATS` when the
/// output's renderer can blit directly into client-allocated GPU buffers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmabufConstraints {
    /// Native `dev_t` bytes of the DRM render node driving this output.
    pub device: Vec<u8>,
    /// `(drm_fourcc, sorted unique drm modifiers)` supported for GPU blits.
    pub formats: Vec<(u32, Vec<u64>)>,
}

/// Build DMABUF capture constraints from a render node `dev_id` and the
/// renderer's renderable (`external_only == 0`) format set. Returns `None` if
/// none of the supported 32-bit capture formats are renderable.
pub fn dmabuf_constraints_from(
    dev_id: libc::dev_t,
    formats: &FormatSet,
) -> Option<DmabufConstraints> {
    let mut out = Vec::new();
    for code in DMABUF_FOURCCS {
        let mut mods: Vec<u64> = formats
            .iter()
            .filter(|f| f.code == code)
            .map(|f| u64::from(f.modifier))
            .collect();
        mods.sort_unstable();
        mods.dedup();
        if !mods.is_empty() {
            out.push((code as u32, mods));
        }
    }
    if out.is_empty() {
        return None;
    }
    Some(DmabufConstraints {
        device: dev_id.to_ne_bytes().to_vec(),
        formats: out,
    })
}

/// What a session advertises for its output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Constraints {
    /// The buffer size: the output's mode, in panel orientation like wlr-screencopy.
    pub size: Size<i32, BufferCoord>,
    /// The transform each frame reports: the rotation the user sees. A client turns
    /// the panel-shaped buffer upright with it.
    pub transform: Transform,
    /// Optional GPU DMABUF target constraints; SHM formats are always advertised
    /// too as a fallback for CPU consumers.
    pub dmabuf: Option<DmabufConstraints>,
}

/// A frame that asked for its pixels (see [`ImageCopyHandler::image_copy_capture`]).
pub struct Capture {
    pub frame: ExtImageCopyCaptureFrameV1,
    pub buffer: WlBuffer,
    /// The frame's session, which keys its damage history.
    pub session: ObjectId,
    pub output: WeakOutput,
    pub paint_cursors: bool,
}

/// A session that ran and has now stopped or gone away.
pub struct EndedSession {
    pub session: ObjectId,
    pub output: Option<WeakOutput>,
    pub paint_cursors: bool,
    /// Another running session captures the same output with the same cursor
    /// setting, so the render target they share is still needed.
    pub shared: bool,
}

/// What the compositor does for these protocols.
pub trait ImageCopyHandler {
    fn image_copy_state(&mut self) -> &mut ImageCopyState;
    /// What a session of `output` advertises. `None` when the output is not mapped.
    fn image_copy_constraints(&self, output: &Output) -> Option<Constraints>;
    /// A frame passed its checks and wants its pixels. Answer it later with
    /// [`frame_ready`] or [`frame_failed`].
    fn image_copy_capture(&mut self, capture: Capture);
    /// Forget whatever is queued for `frame`, without sending anything. The frame
    /// went away, or it was answered here.
    fn image_copy_frame_dropped(&mut self, frame: &ExtImageCopyCaptureFrameV1);
    /// Forget the session's damage history: the client's next frame goes into a
    /// buffer that may not hold the last one (it was abandoned, rejected, or made
    /// for new constraints), so that frame is served in full right away instead of
    /// waiting for the screen to change.
    fn image_copy_session_reset(&mut self, session: &ObjectId);
    /// A session started.
    fn image_copy_session_started(&mut self);
    /// A session that started has stopped or gone away.
    fn image_copy_session_ended(&mut self, ended: EndedSession);
}

/// The running sessions, which output changes stop or send new constraints to.
#[derive(Default)]
pub struct ImageCopyState {
    sessions: Vec<ExtImageCopyCaptureSessionV1>,
}

impl ImageCopyState {
    /// Create both globals. Only the screencast portal can see them.
    pub fn new<D>(dh: &DisplayHandle) -> Self
    where
        D: GlobalDispatch<ExtImageCopyCaptureManagerV1, ()>
            + GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()>
            + 'static,
    {
        dh.create_global::<D, ExtImageCopyCaptureManagerV1, _>(1, ());
        dh.create_global::<D, ExtOutputImageCaptureSourceManagerV1, _>(1, ());
        Self::default()
    }

    /// Sessions that run right now.
    #[cfg(test)]
    pub fn running(&self) -> usize {
        self.sessions.len()
    }

    /// Does a running session other than `except` capture `output` with this cursor
    /// setting?
    fn shares_shape(
        &self,
        except: &ObjectId,
        output: Option<&WeakOutput>,
        paint_cursors: bool,
    ) -> bool {
        self.sessions.iter().any(|s| {
            &s.id() != except
                && s.data::<SessionData>().is_some_and(|d| {
                    d.paint_cursors == paint_cursors
                        && d.output.as_ref() == output
                        && output.is_some()
                })
        })
    }
}

/// The output an `ext_image_capture_source_v1` stands for. `None` when the
/// `wl_output` no longer belonged to an output at creation: sessions on it stop.
pub struct SourceData {
    output: Option<WeakOutput>,
}

/// Per-session state.
pub struct SessionData {
    output: Option<WeakOutput>,
    paint_cursors: bool,
    inner: Mutex<SessionInner>,
}

#[derive(Default)]
struct SessionInner {
    /// The session's frame, until it is answered or destroyed.
    frame: Option<Weak<ExtImageCopyCaptureFrameV1>>,
    /// Abandoned frames of this session that the client has not destroyed yet (see
    /// [`MAX_ABANDONED_FRAMES`]). A destroyed one gives its place back.
    abandoned: u16,
    /// The constraints sent last.
    sent: Option<Constraints>,
    /// The session is not running: it was stopped, went away, or never started.
    /// Only a running session is in [`ImageCopyState`] and counts as a screencast.
    stopped: bool,
}

impl SessionData {
    /// A session that never runs. Its frames fail with `stopped`.
    fn stopped() -> Self {
        SessionData {
            output: None,
            paint_cursors: false,
            inner: Mutex::new(SessionInner {
                stopped: true,
                ..Default::default()
            }),
        }
    }
}

/// Per-frame state.
pub struct FrameData {
    /// `None` for a frame made on a session that already had one (a protocol error).
    session: Option<Weak<ExtImageCopyCaptureSessionV1>>,
    inner: Mutex<FrameInner>,
}

#[derive(Default)]
struct FrameInner {
    buffer: Option<WlBuffer>,
    captured: bool,
    /// `ready` or `failed` was sent. A frame gets one of them, once.
    answered: bool,
    /// A newer frame took over while this one waited. It counts in its session's
    /// `abandoned` until the client destroys it.
    abandoned: bool,
}

/// `get_capture_session` was called already.
#[derive(Default)]
pub struct CursorSessionData {
    has_session: Mutex<bool>,
}

/// Lock state that a panic elsewhere may have poisoned. Its data is still sound:
/// every critical section here only sets fields.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Claim `frame`'s one `ready` or `failed`. False when it was sent already, or the
/// frame is gone. An answered frame no longer holds its session's slot, as in
/// wlroots: the client may make the next frame before it reads this answer.
fn claim_answer(frame: &ExtImageCopyCaptureFrameV1) -> bool {
    if !frame.is_alive() {
        return false;
    }
    let Some(data) = frame.data::<FrameData>() else {
        return false;
    };
    if std::mem::replace(&mut lock(&data.inner).answered, true) {
        return false;
    }
    let session = data.session.as_ref().and_then(|s| s.upgrade().ok());
    if let Some(sdata) = session.as_ref().and_then(|s| s.data::<SessionData>()) {
        let mut inner = lock(&sdata.inner);
        if inner.frame.as_ref().is_some_and(|f| f.id() == frame.id()) {
            inner.frame = None;
        }
    }
    true
}

/// Send a captured frame's metadata and `ready`: the buffer holds the frame now.
/// `damage` is in buffer coordinates, top-left origin.
pub fn frame_ready(
    frame: &ExtImageCopyCaptureFrameV1,
    transform: Transform,
    damage: &[Rectangle<i32, BufferCoord>],
) {
    if !claim_answer(frame) {
        return;
    }
    frame.transform(transform.into());
    for r in damage {
        frame.damage(r.loc.x, r.loc.y, r.size.w, r.size.h);
    }
    // The protocol asks for CLOCK_MONOTONIC. The frame was rendered just now.
    let now = Duration::from(Clock::<Monotonic>::new().now());
    let secs = now.as_secs();
    frame.presentation_time((secs >> 32) as u32, secs as u32, now.subsec_nanos());
    frame.ready();
}

/// Send `failed`. `Capture` lets the client try again, `Buffer` asks it to
/// reallocate, and `Stopped` ends its session.
pub fn frame_failed(frame: &ExtImageCopyCaptureFrameV1, why: Failure) {
    if !claim_answer(frame) {
        return;
    }
    frame.failed(match why {
        Failure::Capture => FailureReason::Unknown,
        Failure::Buffer => FailureReason::BufferConstraints,
        Failure::Stopped => FailureReason::Stopped,
    });
}

fn send_constraints(session: &ExtImageCopyCaptureSessionV1, c: &Constraints) {
    session.buffer_size(c.size.w.max(1) as u32, c.size.h.max(1) as u32);
    for format in SHM_FORMATS {
        session.shm_format(format);
    }
    if let Some(dma) = &c.dmabuf {
        session.dmabuf_device(dma.device.clone());
        for (fourcc, mods) in &dma.formats {
            let mut bytes = Vec::with_capacity(mods.len() * 8);
            for m in mods {
                bytes.extend_from_slice(&m.to_ne_bytes());
            }
            session.dmabuf_format(*fourcc, bytes);
        }
    }
    session.done();
}

/// Is `buffer` an shm or dmabuf buffer the frame can be copied into? The blit
/// checks size and liveness again; checking here fails a wrong buffer at once
/// instead of after a wait.
fn buffer_fits(buffer: &WlBuffer, c: &Constraints) -> bool {
    if smithay::wayland::shm::with_buffer_contents(buffer, |_, _, d| {
        SHM_FORMATS.contains(&d.format)
            && d.width == c.size.w
            && d.height == c.size.h
            && d.offset >= 0
            && d.stride >= d.width.saturating_mul(4)
    })
    .unwrap_or(false)
    {
        return true;
    }
    let Some(dma) = c.dmabuf.as_ref() else {
        return false;
    };
    let invalid = u64::from(Modifier::Invalid);
    smithay::wayland::dmabuf::get_dmabuf(buffer)
        .ok()
        .is_some_and(|buf| {
            let code = buf.format().code as u32;
            let modifier = u64::from(buf.format().modifier);
            buf.size() == c.size
                && dma.formats.iter().any(|(f, mods)| {
                    *f == code && (mods.contains(&modifier) || mods.contains(&invalid))
                })
        })
}

/// Re-check every running session after an output change. A session whose output
/// is gone gets `stopped`, and its frame in flight fails. One whose mode or
/// transform changed gets the new constraints.
pub fn outputs_changed<D: ImageCopyHandler>(state: &mut D) {
    let sessions = state.image_copy_state().sessions.clone();
    for session in sessions {
        let Some(data) = session.data::<SessionData>() else {
            continue;
        };
        let now = data
            .output
            .as_ref()
            .and_then(WeakOutput::upgrade)
            .and_then(|o| state.image_copy_constraints(&o));
        match now {
            None => stop_session(state, &session, data),
            Some(c) => {
                let changed = lock(&data.inner).sent.as_ref() != Some(&c);
                if changed {
                    send_constraints(&session, &c);
                    lock(&data.inner).sent = Some(c);
                    // The client reallocates for these; its first frame in the new
                    // buffers must not wait for damage.
                    state.image_copy_session_reset(&session.id());
                }
            }
        }
    }
}

/// Send `stopped`, fail the frame in flight, and end the session.
fn stop_session<D: ImageCopyHandler>(
    state: &mut D,
    session: &ExtImageCopyCaptureSessionV1,
    data: &SessionData,
) {
    if lock(&data.inner).stopped {
        return;
    }
    tracing::info!("image copy: capture session stopped, its output is gone");
    session.stopped();
    fail_in_flight(state, data);
    end_session(state, session, data);
}

/// Fail the session's frame if it waits for its pixels. A frame not captured yet
/// fails when it is: the session no longer runs by then.
fn fail_in_flight<D: ImageCopyHandler>(state: &mut D, data: &SessionData) {
    let frame = lock(&data.inner)
        .frame
        .as_ref()
        .and_then(|f| f.upgrade().ok());
    let Some(frame) = frame else {
        return;
    };
    let captured = frame
        .data::<FrameData>()
        .is_some_and(|d| lock(&d.inner).captured);
    if captured {
        state.image_copy_frame_dropped(&frame);
        frame_failed(&frame, Failure::Stopped);
    }
}

/// The client made a new frame while `frame` still waited for its pixels. It never
/// gets an answer: xdg-desktop-portal-wlr has already forgotten it and would take any
/// event on it for its new frame. Its queued copy goes, and so does its buffer, so
/// nothing is ever written into memory the client handed back to PipeWire.
fn abandon_frame<D: ImageCopyHandler>(
    state: &mut D,
    frame: &ExtImageCopyCaptureFrameV1,
    session: &ObjectId,
) {
    if let Some(d) = frame.data::<FrameData>() {
        let mut f = lock(&d.inner);
        f.answered = true;
        f.abandoned = true;
        f.buffer = None;
    }
    tracing::debug!("image copy: a new frame took over from one that still waited");
    state.image_copy_frame_dropped(frame);
    state.image_copy_session_reset(session);
}

/// The session no longer runs: take it off the list and tell the handler, once.
fn end_session<D: ImageCopyHandler>(
    state: &mut D,
    session: &ExtImageCopyCaptureSessionV1,
    data: &SessionData,
) {
    if std::mem::replace(&mut lock(&data.inner).stopped, true) {
        return;
    }
    let id = session.id();
    let list = state.image_copy_state();
    list.sessions.retain(|s| s.id() != id);
    let shared = list.shares_shape(&id, data.output.as_ref(), data.paint_cursors);
    state.image_copy_session_ended(EndedSession {
        session: id,
        output: data.output.clone(),
        paint_cursors: data.paint_cursors,
        shared,
    });
}

/// Make a session for `output` and send its constraints, or stop it at once when
/// the output is gone or too many sessions run.
fn start_session<D>(
    state: &mut D,
    data_init: &mut DataInit<'_, D>,
    new: New<ExtImageCopyCaptureSessionV1>,
    output: Option<WeakOutput>,
    paint_cursors: bool,
) where
    D: ImageCopyHandler + Dispatch<ExtImageCopyCaptureSessionV1, SessionData> + 'static,
{
    let room = state.image_copy_state().sessions.len() < MAX_SESSIONS;
    let constraints = output
        .as_ref()
        .and_then(WeakOutput::upgrade)
        .and_then(|o| state.image_copy_constraints(&o))
        .filter(|_| room);
    let session = data_init.init(
        new,
        SessionData {
            output,
            paint_cursors,
            inner: Mutex::new(SessionInner {
                sent: constraints.clone(),
                stopped: constraints.is_none(),
                ..Default::default()
            }),
        },
    );
    let Some(c) = constraints else {
        if room {
            tracing::info!("image copy: capture session for an output that is gone");
        } else {
            tracing::warn!(max = MAX_SESSIONS, "image copy: too many capture sessions");
        }
        session.stopped();
        return;
    };
    tracing::info!(
        paint_cursors,
        dmabuf = c.dmabuf.is_some(),
        "image copy: capture session started"
    );
    send_constraints(&session, &c);
    state.image_copy_state().sessions.push(session);
    state.image_copy_session_started();
}

/// The frame's `capture`: queue it with the handler, or fail it now.
fn capture<D: ImageCopyHandler>(
    state: &mut D,
    frame: &ExtImageCopyCaptureFrameV1,
    data: &FrameData,
    buffer: WlBuffer,
) {
    let Some(session) = data.session.as_ref().and_then(|s| s.upgrade().ok()) else {
        frame_failed(frame, Failure::Stopped);
        return;
    };
    let Some(sdata) = session.data::<SessionData>() else {
        frame_failed(frame, Failure::Stopped);
        return;
    };
    let sent = {
        let inner = lock(&sdata.inner);
        if inner.stopped {
            None
        } else {
            inner.sent.clone()
        }
    };
    let (Some(constraints), Some(output)) = (sent, sdata.output.clone()) else {
        frame_failed(frame, Failure::Stopped);
        return;
    };
    if !buffer_fits(&buffer, &constraints) {
        // The client gets a new buffer for its next frame, which must not wait.
        state.image_copy_session_reset(&session.id());
        frame_failed(frame, Failure::Buffer);
        return;
    }
    state.image_copy_capture(Capture {
        frame: frame.clone(),
        buffer,
        session: session.id(),
        output,
        paint_cursors: sdata.paint_cursors,
    });
}

impl<D> GlobalDispatch<ExtImageCopyCaptureManagerV1, (), D> for ImageCopyState
where
    D: GlobalDispatch<ExtImageCopyCaptureManagerV1, ()>
        + Dispatch<ExtImageCopyCaptureManagerV1, ()>
        + 'static,
{
    fn bind(
        _state: &mut D,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, D>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::screencopy::screencast_visible(&client)
    }
}

impl<D> GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, (), D> for ImageCopyState
where
    D: GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()>
        + Dispatch<ExtOutputImageCaptureSourceManagerV1, ()>
        + 'static,
{
    fn bind(
        _state: &mut D,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, D>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::screencopy::screencast_visible(&client)
    }
}

impl<D> Dispatch<ExtOutputImageCaptureSourceManagerV1, (), D> for ImageCopyState
where
    D: Dispatch<ExtOutputImageCaptureSourceManagerV1, ()>
        + Dispatch<ExtImageCaptureSourceV1, SourceData>
        + 'static,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        _manager: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        use ext_output_image_capture_source_manager_v1::Request;
        match request {
            Request::CreateSource { source, output } => {
                let output = Output::from_resource(&output).map(|o| o.downgrade());
                data_init.init(source, SourceData { output });
            }
            Request::Destroy => {}
            _ => {}
        }
    }
}

impl<D> Dispatch<ExtImageCaptureSourceV1, SourceData, D> for ImageCopyState
where
    D: Dispatch<ExtImageCaptureSourceV1, SourceData> + 'static,
{
    /// The only request is `destroy`, which leaves the source's sessions running.
    fn request(
        _state: &mut D,
        _client: &Client,
        _source: &ExtImageCaptureSourceV1,
        _request: ext_image_capture_source_v1::Request,
        _data: &SourceData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
    }
}

impl<D> Dispatch<ExtImageCopyCaptureManagerV1, (), D> for ImageCopyState
where
    D: ImageCopyHandler
        + Dispatch<ExtImageCopyCaptureManagerV1, ()>
        + Dispatch<ExtImageCopyCaptureSessionV1, SessionData>
        + Dispatch<ExtImageCopyCaptureCursorSessionV1, CursorSessionData>
        + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        manager: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        use ext_image_copy_capture_manager_v1::{Error, Options, Request};
        match request {
            Request::CreateSession {
                session,
                source,
                options,
            } => {
                let paint_cursors = match options {
                    WEnum::Value(o) => o.contains(Options::PaintCursors),
                    WEnum::Unknown(bits) => {
                        data_init.init(session, SessionData::stopped());
                        manager
                            .post_error(Error::InvalidOption, format!("unknown options {bits:#x}"));
                        return;
                    }
                };
                let output = source.data::<SourceData>().and_then(|d| d.output.clone());
                start_session(state, data_init, session, output, paint_cursors);
            }
            Request::CreatePointerCursorSession { session, .. } => {
                data_init.init(session, CursorSessionData::default());
            }
            Request::Destroy => {}
            _ => {}
        }
    }
}

impl<D> Dispatch<ExtImageCopyCaptureCursorSessionV1, CursorSessionData, D> for ImageCopyState
where
    D: Dispatch<ExtImageCopyCaptureCursorSessionV1, CursorSessionData>
        + Dispatch<ExtImageCopyCaptureSessionV1, SessionData>
        + 'static,
{
    fn request(
        _state: &mut D,
        _client: &Client,
        cursor: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        data: &CursorSessionData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        use ext_image_copy_capture_cursor_session_v1::{Error, Request};
        match request {
            Request::GetCaptureSession { session } => {
                let again = std::mem::replace(&mut *lock(&data.has_session), true);
                let session = data_init.init(session, SessionData::stopped());
                if again {
                    cursor.post_error(Error::DuplicateSession, "get_capture_session sent twice");
                    return;
                }
                // No cursor capture here. A session stopped from the start is how the
                // protocol says a source cannot be captured.
                session.stopped();
            }
            Request::Destroy => {}
            _ => {}
        }
    }
}

impl<D> Dispatch<ExtImageCopyCaptureSessionV1, SessionData, D> for ImageCopyState
where
    D: ImageCopyHandler
        + Dispatch<ExtImageCopyCaptureSessionV1, SessionData>
        + Dispatch<ExtImageCopyCaptureFrameV1, FrameData>
        + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        session: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        data: &SessionData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        use ext_image_copy_capture_session_v1::{Error, Request};
        match request {
            Request::CreateFrame { frame } => {
                let mut inner = lock(&data.inner);
                // The frame that holds the slot, if any. An answered or destroyed one
                // has already left it.
                let previous = inner.frame.as_ref().and_then(|f| f.upgrade().ok());
                let (duplicate, abandon) = match &previous {
                    None => (false, None),
                    Some(old) => {
                        let (captured, answered) = old
                            .data::<FrameData>()
                            .map(|d| {
                                let f = lock(&d.inner);
                                (f.captured, f.answered)
                            })
                            .unwrap_or((false, true));
                        if answered {
                            (false, None)
                        } else if captured && inner.abandoned < MAX_ABANDONED_FRAMES {
                            (false, Some(old.clone()))
                        } else {
                            (true, None)
                        }
                    }
                };
                let frame = data_init.init(
                    frame,
                    FrameData {
                        session: (!duplicate).then(|| session.downgrade()),
                        inner: Mutex::new(FrameInner::default()),
                    },
                );
                if duplicate {
                    drop(inner);
                    session.post_error(Error::DuplicateFrame, "create_frame while a frame exists");
                    return;
                }
                inner.frame = Some(frame.downgrade());
                if let Some(old) = abandon {
                    inner.abandoned = inner.abandoned.saturating_add(1);
                    drop(inner);
                    abandon_frame(state, &old, &session.id());
                }
            }
            Request::Destroy => {}
            _ => {}
        }
    }

    /// Its frame stays, but nothing answers it now: a frame in flight fails.
    fn destroyed(
        state: &mut D,
        _client: ClientId,
        session: &ExtImageCopyCaptureSessionV1,
        data: &SessionData,
    ) {
        fail_in_flight(state, data);
        end_session(state, session, data);
    }
}

impl<D> Dispatch<ExtImageCopyCaptureFrameV1, FrameData, D> for ImageCopyState
where
    D: ImageCopyHandler + Dispatch<ExtImageCopyCaptureFrameV1, FrameData> + 'static,
{
    fn request(
        state: &mut D,
        _client: &Client,
        frame: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        data: &FrameData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        use ext_image_copy_capture_frame_v1::{Error, Request};
        match request {
            Request::AttachBuffer { buffer } => {
                let mut inner = lock(&data.inner);
                if inner.captured {
                    drop(inner);
                    frame.post_error(Error::AlreadyCaptured, "attach_buffer after capture");
                    return;
                }
                inner.buffer = Some(buffer);
            }
            Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if lock(&data.inner).captured {
                    frame.post_error(Error::AlreadyCaptured, "damage_buffer after capture");
                    return;
                }
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    frame.post_error(
                        Error::InvalidBufferDamage,
                        "negative or empty buffer damage",
                    );
                }
                // Every capture writes the whole buffer, so the client's damage
                // changes nothing.
            }
            Request::Capture => {
                let buffer = {
                    let mut inner = lock(&data.inner);
                    if inner.captured {
                        drop(inner);
                        frame.post_error(Error::AlreadyCaptured, "capture sent twice");
                        return;
                    }
                    let Some(buffer) = inner.buffer.clone() else {
                        drop(inner);
                        frame.post_error(Error::NoBuffer, "capture without attach_buffer");
                        return;
                    };
                    inner.captured = true;
                    buffer
                };
                capture(state, frame, data, buffer);
            }
            Request::Destroy => {}
            _ => {}
        }
    }

    /// An abandoned frame gives its place in the session's budget back.
    fn destroyed(
        state: &mut D,
        _client: ClientId,
        frame: &ExtImageCopyCaptureFrameV1,
        data: &FrameData,
    ) {
        state.image_copy_frame_dropped(frame);
        if !lock(&data.inner).abandoned {
            return;
        }
        let session = data.session.as_ref().and_then(|s| s.upgrade().ok());
        if let Some(sdata) = session.as_ref().and_then(|s| s.data::<SessionData>()) {
            let mut inner = lock(&sdata.inner);
            inner.abandoned = inner.abandoned.saturating_sub(1);
        }
    }
}

/// Route the ext capture protocols of `$ty` to [`ImageCopyState`].
macro_rules! delegate_image_copy {
    ($ty:ty) => {
        smithay::reexports::wayland_server::delegate_global_dispatch!($ty: [
            smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1: ()
        ] => $crate::imagecopy::ImageCopyState);
        smithay::reexports::wayland_server::delegate_global_dispatch!($ty: [
            smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1: ()
        ] => $crate::imagecopy::ImageCopyState);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [
            smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1: ()
        ] => $crate::imagecopy::ImageCopyState);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [
            smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1: ()
        ] => $crate::imagecopy::ImageCopyState);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [
            smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::ext_image_capture_source_v1::ExtImageCaptureSourceV1: $crate::imagecopy::SourceData
        ] => $crate::imagecopy::ImageCopyState);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [
            smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1: $crate::imagecopy::SessionData
        ] => $crate::imagecopy::ImageCopyState);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [
            smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1: $crate::imagecopy::CursorSessionData
        ] => $crate::imagecopy::ImageCopyState);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [
            smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1: $crate::imagecopy::FrameData
        ] => $crate::imagecopy::ImageCopyState);
    };
}
pub(crate) use delegate_image_copy;

impl ImageCopyHandler for WorkspaceCore {
    fn image_copy_state(&mut self) -> &mut ImageCopyState {
        &mut self.image_copy
    }

    fn image_copy_constraints(&self, output: &Output) -> Option<Constraints> {
        self.space.output_geometry(output)?;
        let mode = output.current_mode()?;
        let dmabuf = crate::udev::output_capture_dmabuf(self, output)
            .or_else(|| self.winit_capture_dmabuf.clone());
        Some(Constraints {
            size: (mode.size.w, mode.size.h).into(),
            transform: self.visible_transform(output),
            dmabuf,
        })
    }

    fn image_copy_capture(&mut self, capture: Capture) {
        let output_geo = capture
            .output
            .upgrade()
            .and_then(|o| self.space.output_geometry(&o));
        if output_geo.is_none() {
            // The output went away and no output change has run yet: stop its
            // sessions now, which also fails this frame, so the client hears
            // `stopped` instead of waiting for the next output change.
            outputs_changed(self);
            frame_failed(&capture.frame, Failure::Stopped);
            return;
        }
        let data = FrameState {
            region: None,
            output_geo,
            overlay_cursor: capture.paint_cursors,
            output: Some(capture.output),
        };
        let reply = Reply::Ext {
            frame: capture.frame,
            session: capture.session,
        };
        self.screencopy_enqueue(reply, capture.buffer, data);
    }

    fn image_copy_frame_dropped(&mut self, frame: &ExtImageCopyCaptureFrameV1) {
        self.screencopy_drop_ext(frame);
    }

    fn image_copy_session_reset(&mut self, session: &ObjectId) {
        crate::screencopy::forget_in_shapes(&mut self.screencopy_shapes, session);
    }

    fn image_copy_session_started(&mut self) {
        if self.screencopy_cast.session_started() {
            self.screencast_publish(true);
        }
    }

    fn image_copy_session_ended(&mut self, ended: EndedSession) {
        self.screencopy_release_session(
            &ended.session,
            ended.output.as_ref(),
            ended.paint_cursors,
            ended.shared,
        );
        if self.screencopy_cast.session_ended() {
            self.screencast_publish(false);
        }
    }
}

/// Protocol tests: an in-process server runs this module's dispatch, and a real
/// `wayland-client` talks to it over a socket pair. The capture itself is faked
/// (no GPU here), but frames go through the same shape, ledger and blit code as
/// the compositor's drain.
#[cfg(test)]
mod tests {
    use std::os::fd::{AsFd, FromRawFd};
    use std::os::unix::fs::FileExt;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
    use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::client::{
        ext_image_capture_source_v1::ExtImageCaptureSourceV1 as CSource,
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1 as CSourceManager,
    };
    use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::client::{
        ext_image_copy_capture_frame_v1::{self as cframe, ExtImageCopyCaptureFrameV1 as CFrame},
        ext_image_copy_capture_manager_v1::{
            ExtImageCopyCaptureManagerV1 as CManager, Options as COptions,
        },
        ext_image_copy_capture_session_v1::{
            self as csession, ExtImageCopyCaptureSessionV1 as CSession,
        },
    };
    use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer as SBuffer;
    use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
    use smithay::reexports::wayland_server::Client;
    use smithay::reexports::wayland_server::Display;
    use smithay::utils::{Buffer as BufferCoord, Rectangle, Size, Transform};
    use smithay::wayland::buffer::BufferHandler;
    use smithay::wayland::compositor::{CompositorClientState, CompositorHandler, CompositorState};
    use smithay::wayland::output::OutputHandler;
    use smithay::wayland::shm::{ShmHandler, ShmState};
    use wayland_client::protocol::{
        wl_buffer::WlBuffer, wl_output::WlOutput, wl_registry, wl_shm, wl_shm::WlShm,
        wl_shm_pool::WlShmPool,
    };
    use wayland_client::{Connection, EventQueue, Proxy, QueueHandle, WEnum};

    use super::{
        outputs_changed, Capture, Constraints, DmabufConstraints, EndedSession, ImageCopyHandler,
        ImageCopyState, MAX_ABANDONED_FRAMES, MAX_SESSIONS,
    };
    use crate::screencopy::{
        buffer_gone, forget_in_shapes, serve_shape, take_shape, CastActivity, FrameState,
        PendingCopy, Reply, Shape,
    };
    use crate::state::ClientState;
    use smithay::reexports::wayland_server::backend::ObjectId;

    const W: i32 = 64;
    const H: i32 = 32;

    /// The compositor side: what [`WorkspaceCore`](crate::state::WorkspaceCore) keeps, cut down.
    struct Server {
        image_copy: ImageCopyState,
        compositor: CompositorState,
        shm: ShmState,
        /// Outputs that are mapped. Removing one is how a test unplugs it.
        mapped: Vec<Output>,
        /// Queued captures, as the Core's pending list holds them.
        queued: Vec<PendingCopy>,
        shapes: Vec<Shape>,
        cast: CastActivity,
        /// What `Core1.ScreencastActive` would have published, in order.
        published: Vec<bool>,
        ended: usize,
        dmabuf: Option<DmabufConstraints>,
    }

    impl ImageCopyHandler for Server {
        fn image_copy_state(&mut self) -> &mut ImageCopyState {
            &mut self.image_copy
        }

        fn image_copy_constraints(&self, output: &Output) -> Option<Constraints> {
            if !self.mapped.iter().any(|o| o == output) {
                return None;
            }
            let mode = output.current_mode()?;
            Some(Constraints {
                size: (mode.size.w, mode.size.h).into(),
                transform: output.current_transform(),
                dmabuf: self.dmabuf.clone(),
            })
        }

        fn image_copy_capture(&mut self, capture: Capture) {
            let data = FrameState {
                region: None,
                output_geo: Some(Rectangle::from_size((W, H).into())),
                overlay_cursor: capture.paint_cursors,
                output: Some(capture.output),
            };
            let reply = Reply::Ext {
                frame: capture.frame,
                session: capture.session,
            };
            self.queued
                .push(PendingCopy::new(reply, capture.buffer, data));
        }

        fn image_copy_frame_dropped(&mut self, frame: &super::ExtImageCopyCaptureFrameV1) {
            self.queued.retain(|p| !p.answers_ext(frame));
        }

        fn image_copy_session_reset(&mut self, session: &ObjectId) {
            forget_in_shapes(&mut self.shapes, session);
        }

        fn image_copy_session_started(&mut self) {
            if self.cast.session_started() {
                self.published.push(true);
            }
        }

        fn image_copy_session_ended(&mut self, _ended: EndedSession) {
            self.ended += 1;
            if self.cast.session_ended() {
                self.published.push(false);
            }
        }
    }

    /// The Core's own handling: a destroyed buffer fails the copies into it.
    impl BufferHandler for Server {
        fn buffer_destroyed(&mut self, buffer: &SBuffer) {
            buffer_gone(&mut self.queued, &mut Vec::new(), &mut self.shapes, buffer);
        }
    }

    impl ShmHandler for Server {
        fn shm_state(&self) -> &ShmState {
            &self.shm
        }
    }

    impl OutputHandler for Server {}

    /// `wl_output` wants a compositor; nothing here makes surfaces.
    impl CompositorHandler for Server {
        fn compositor_state(&mut self) -> &mut CompositorState {
            &mut self.compositor
        }

        fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
            &client
                .get_data::<ClientState>()
                .expect("test clients carry ClientState")
                .compositor_state
        }

        fn commit(&mut self, _surface: &WlSurface) {}
    }

    smithay::delegate_compositor!(Server);
    smithay::delegate_shm!(Server);
    smithay::delegate_output!(Server);
    super::delegate_image_copy!(Server);

    /// What a client saw.
    #[derive(Debug, Clone, PartialEq)]
    enum Seen {
        BufferSize(u32, u32),
        ShmFormat(u32),
        DmabufDevice(Vec<u8>),
        DmabufFormat(u32, Vec<u8>),
        Done,
        Stopped,
        Transform(u32),
        Damage(i32, i32, i32, i32),
        Time,
        Ready,
        Failed(u32),
    }

    #[derive(Default)]
    struct App {
        seen: Vec<Seen>,
        globals: Vec<(u32, String)>,
    }

    impl App {
        fn take(&mut self) -> Vec<Seen> {
            std::mem::take(&mut self.seen)
        }
    }

    impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for App {
        fn event(
            app: &mut Self,
            _: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name, interface, ..
            } = event
            {
                app.globals.push((name, interface));
            }
        }
    }

    impl wayland_client::Dispatch<CSession, ()> for App {
        fn event(
            app: &mut Self,
            _: &CSession,
            event: csession::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            app.seen.push(match event {
                csession::Event::BufferSize { width, height } => Seen::BufferSize(width, height),
                csession::Event::ShmFormat { format } => Seen::ShmFormat(match format {
                    WEnum::Value(f) => f as u32,
                    WEnum::Unknown(f) => f,
                }),
                csession::Event::DmabufDevice { device } => Seen::DmabufDevice(device),
                csession::Event::DmabufFormat { format, modifiers } => {
                    Seen::DmabufFormat(format, modifiers)
                }
                csession::Event::Done => Seen::Done,
                csession::Event::Stopped => Seen::Stopped,
                other => panic!("unexpected session event {other:?}"),
            });
        }
    }

    impl wayland_client::Dispatch<CFrame, ()> for App {
        fn event(
            app: &mut Self,
            _: &CFrame,
            event: cframe::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            app.seen.push(match event {
                cframe::Event::Transform { transform } => Seen::Transform(match transform {
                    WEnum::Value(t) => t as u32,
                    WEnum::Unknown(t) => t,
                }),
                cframe::Event::Damage {
                    x,
                    y,
                    width,
                    height,
                } => Seen::Damage(x, y, width, height),
                cframe::Event::PresentationTime { .. } => Seen::Time,
                cframe::Event::Ready => Seen::Ready,
                cframe::Event::Failed { reason } => Seen::Failed(match reason {
                    WEnum::Value(r) => r as u32,
                    WEnum::Unknown(r) => r,
                }),
                other => panic!("unexpected frame event {other:?}"),
            });
        }
    }

    wayland_client::delegate_noop!(App: ignore WlOutput);
    wayland_client::delegate_noop!(App: ignore WlShm);
    wayland_client::delegate_noop!(App: WlShmPool);
    wayland_client::delegate_noop!(App: ignore WlBuffer);
    wayland_client::delegate_noop!(App: CManager);
    wayland_client::delegate_noop!(App: CSourceManager);
    wayland_client::delegate_noop!(App: CSource);

    /// One server with one output, and the clients connected to it.
    struct World {
        display: Display<Server>,
        server: Server,
        output: Output,
    }

    struct Peer {
        conn: Connection,
        queue: EventQueue<App>,
        registry: wl_registry::WlRegistry,
        app: App,
    }

    impl Peer {
        fn qh(&self) -> QueueHandle<App> {
            self.queue.handle()
        }

        fn bind<I: Proxy + 'static>(&self, version: u32) -> I
        where
            App: wayland_client::Dispatch<I, ()>,
        {
            let name = self
                .app
                .globals
                .iter()
                .find(|(_, i)| i == I::interface().name)
                .map(|(n, _)| *n)
                .unwrap_or_else(|| panic!("no {} global", I::interface().name));
            self.registry.bind::<I, _, _>(name, version, &self.qh(), ())
        }
    }

    impl World {
        fn new() -> Self {
            let display = Display::<Server>::new().expect("display");
            let dh = display.handle();
            let output = Output::new(
                "TEST-1".into(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "test".into(),
                    model: "test".into(),
                },
            );
            let mode = Mode {
                size: (W, H).into(),
                refresh: 60_000,
            };
            output.change_current_state(Some(mode), Some(Transform::_90), None, None);
            output.set_preferred(mode);
            let _global = output.create_global::<Server>(&dh);
            let server = Server {
                image_copy: ImageCopyState::new::<Server>(&dh),
                compositor: CompositorState::new::<Server>(&dh),
                // The formats state.rs adds to wl_shm.
                shm: ShmState::new::<Server>(
                    &dh,
                    vec![
                        wl_shm::Format::Abgr8888.into_server(),
                        wl_shm::Format::Xbgr8888.into_server(),
                    ],
                ),
                mapped: vec![output.clone()],
                queued: Vec::new(),
                shapes: Vec::new(),
                cast: CastActivity::default(),
                published: Vec::new(),
                ended: 0,
                dmabuf: None,
            };
            World {
                display,
                server,
                output,
            }
        }

        /// Connect a client. `portal` is what the accept-time check found.
        fn connect(&mut self, portal: bool) -> Peer {
            let (ours, theirs) = UnixStream::pair().expect("socket pair");
            let state = ClientState {
                screencast_allowed: portal,
                ..Default::default()
            };
            self.display
                .handle()
                .insert_client(ours, Arc::new(state))
                .expect("insert client");
            let conn = Connection::from_socket(theirs).expect("client connection");
            let queue = conn.new_event_queue();
            let registry = conn.display().get_registry(&queue.handle(), ());
            let mut peer = Peer {
                conn,
                queue,
                registry,
                app: App::default(),
            };
            self.pump(&mut peer);
            peer
        }

        /// Pass messages both ways until both sides are idle.
        fn pump(&mut self, peer: &mut Peer) {
            for _ in 0..4 {
                let _ = peer.conn.flush();
                self.display
                    .dispatch_clients(&mut self.server)
                    .expect("server dispatch");
                self.display.flush_clients().expect("server flush");
                if let Some(guard) = peer.conn.prepare_read() {
                    let _ = guard.read();
                }
                peer.queue
                    .dispatch_pending(&mut peer.app)
                    .expect("client dispatch");
            }
        }

        /// Serve the queued captures the way the Core's drain does, with `damage`
        /// as what the fake render reports.
        fn drain(&mut self, damage: &[Rectangle<i32, BufferCoord>]) {
            self.drain_sized(damage, W, H);
        }

        /// [`World::drain`] for a frame of `w` by `h`, after a mode change.
        fn drain_sized(&mut self, damage: &[Rectangle<i32, BufferCoord>], w: i32, h: i32) {
            let waiters = std::mem::take(&mut self.server.queued);
            let Some(first) = waiters.first() else {
                return;
            };
            let key = first.key();
            let mut shape = take_shape(&mut self.server.shapes, key, Some(self.output.downgrade()));
            let pixels = rows(w as usize, h as usize);
            let (hold, retry) = serve_shape(&mut shape, waiters, Transform::_90, |_, sink| {
                let size: Size<i32, BufferCoord> = (w, h).into();
                if sink.damage(damage, size) {
                    sink.pixels(&pixels, size);
                }
                true
            });
            assert!(!retry);
            self.server.shapes.push(shape);
            self.server.queued.extend(hold);
        }
    }

    /// A bottom-up read-back with each row's index in its first byte.
    fn rows(w: usize, h: usize) -> Vec<u8> {
        (0..h)
            .flat_map(|row| std::iter::repeat_n([row as u8, 1, 2, 0], w).flatten())
            .collect()
    }

    trait IntoServer {
        fn into_server(self) -> smithay::reexports::wayland_server::protocol::wl_shm::Format;
    }

    impl IntoServer for wl_shm::Format {
        fn into_server(self) -> smithay::reexports::wayland_server::protocol::wl_shm::Format {
            smithay::reexports::wayland_server::protocol::wl_shm::Format::try_from(self as u32)
                .expect("same format on both sides")
        }
    }

    /// An shm buffer the client owns, and the memory behind it.
    struct ClientBuffer {
        buffer: WlBuffer,
        file: std::fs::File,
    }

    fn shm_buffer(peer: &mut Peer, w: i32, h: i32, format: wl_shm::Format) -> ClientBuffer {
        let len = (w * h * 4) as usize;
        // SAFETY: memfd_create reads a NUL-terminated name and returns a new fd or -1.
        let fd = unsafe { libc::memfd_create(c"ws-imagecopy-test".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0, "memfd_create");
        // SAFETY: `fd` is a fresh descriptor that nothing else owns.
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        file.set_len(len as u64).expect("size the memfd");
        let shm: WlShm = peer.bind(1);
        let pool = shm.create_pool(file.as_fd(), len as i32, &peer.qh(), ());
        let buffer = pool.create_buffer(0, w, h, w * 4, format, &peer.qh(), ());
        pool.destroy();
        ClientBuffer { buffer, file }
    }

    /// A session for the world's output, as xdg-desktop-portal-wlr makes one.
    fn open_session(world: &mut World, peer: &mut Peer, options: COptions) -> CSession {
        let output: WlOutput = peer.bind(4);
        let sources: CSourceManager = peer.bind(1);
        let manager: CManager = peer.bind(1);
        world.pump(peer);
        let source = sources.create_source(&output, &peer.qh(), ());
        let session = manager.create_session(&source, options, &peer.qh(), ());
        world.pump(peer);
        session
    }

    fn capture(
        world: &mut World,
        peer: &mut Peer,
        session: &CSession,
        buffer: &WlBuffer,
    ) -> CFrame {
        let frame = session.create_frame(&peer.qh(), ());
        frame.attach_buffer(buffer);
        frame.damage_buffer(0, 0, W, H);
        frame.capture();
        world.pump(peer);
        frame
    }

    /// Both shm formats, then `done`: xdg-desktop-portal-wlr 0.8 may allocate either.
    fn constraints(w: u32, h: u32) -> Vec<Seen> {
        vec![
            Seen::BufferSize(w, h),
            Seen::ShmFormat(wl_shm::Format::Abgr8888 as u32),
            Seen::ShmFormat(wl_shm::Format::Xbgr8888 as u32),
            Seen::Done,
        ]
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, BufferCoord> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    const TRANSFORM_90: u32 = 1;
    const REASON_BUFFER: u32 = 1;
    const REASON_STOPPED: u32 = 2;

    #[test]
    fn only_the_portal_sees_the_capture_globals() {
        let mut world = World::new();
        let portal = world.connect(true);
        let other = world.connect(false);
        let names = |p: &Peer| {
            p.app
                .globals
                .iter()
                .map(|(_, i)| i.clone())
                .collect::<Vec<_>>()
        };
        for global in [
            "ext_image_copy_capture_manager_v1",
            "ext_output_image_capture_source_manager_v1",
        ] {
            assert!(
                names(&portal).iter().any(|n| n == global),
                "portal misses {global}"
            );
            assert!(
                !names(&other).iter().any(|n| n == global),
                "another client sees {global}"
            );
        }
        // The other globals are there for both: the filter is per global.
        assert!(names(&other).iter().any(|n| n == "wl_output"));
        // Toplevel sources are not offered at all.
        assert!(!names(&portal).iter().any(|n| n.contains("toplevel")));

        // A client that guesses the global's name cannot bind it either.
        let mut other = other;
        let name = portal
            .app
            .globals
            .iter()
            .find(|(_, i)| i == "ext_image_copy_capture_manager_v1")
            .map(|(n, _)| *n)
            .expect("the portal saw the manager");
        let _manager: CManager = other.registry.bind(name, 1, &other.qh(), ());
        world.pump(&mut other);
        // The server kills the client for it (`wl_display.invalid_object`).
        assert!(
            other.conn.flush().is_err(),
            "binding a hidden global must end the connection"
        );
    }

    #[test]
    fn a_session_advertises_shm_constraints_and_resends_them_on_change() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        peer.app.take();
        let _session = open_session(&mut world, &mut peer, COptions::empty());
        // Panel orientation: the 90° transform does not swap the size.
        assert_eq!(peer.app.take(), constraints(W as u32, H as u32));

        // Nothing changed: nothing is sent.
        outputs_changed(&mut world.server);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), vec![]);

        // A new mode sends new constraints.
        let mode = Mode {
            size: (80, 40).into(),
            refresh: 60_000,
        };
        world
            .output
            .change_current_state(Some(mode), None, None, None);
        outputs_changed(&mut world.server);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), constraints(80, 40));

        // So does a new transform, though the buffer keeps its size.
        world
            .output
            .change_current_state(None, Some(Transform::Normal), None, None);
        outputs_changed(&mut world.server);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), constraints(80, 40));
    }

    #[test]
    fn the_first_frame_is_served_and_later_ones_wait_for_damage() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let buf = shm_buffer(&mut peer, W, H, wl_shm::Format::Abgr8888);
        peer.app.take();

        // The first frame of a session never waits, even on a still screen, and
        // carries full damage.
        let frame = capture(&mut world, &mut peer, &session, &buf.buffer);
        assert_eq!(world.server.queued.len(), 1);
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(
            peer.app.take(),
            vec![
                Seen::Transform(TRANSFORM_90),
                Seen::Damage(0, 0, W, H),
                Seen::Time,
                Seen::Ready
            ]
        );
        // The read-back is bottom-up; the client's buffer is top-down.
        let mut top = [0u8; 4];
        buf.file.read_at(&mut top, 0).expect("read the buffer");
        assert_eq!(top, [(H - 1) as u8, 1, 2, 255]);
        frame.destroy();

        // Nothing changed: the next frame is held, and the client hears nothing.
        let frame = capture(&mut world, &mut peer, &session, &buf.buffer);
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), vec![]);
        assert_eq!(world.server.queued.len(), 1, "the frame waits");

        // The screen changed: the frame is served with just that damage.
        world.drain(&[rect(2, 3, 4, 5)]);
        world.pump(&mut peer);
        assert_eq!(
            peer.app.take(),
            vec![
                Seen::Transform(TRANSFORM_90),
                Seen::Damage(2, 3, 4, 5),
                Seen::Time,
                Seen::Ready
            ]
        );
        assert!(world.server.queued.is_empty());
        frame.destroy();
        world.pump(&mut peer);
    }

    #[test]
    fn a_frame_destroyed_while_waiting_leaves_the_queue() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let buf = shm_buffer(&mut peer, W, H, wl_shm::Format::Abgr8888);
        let frame = capture(&mut world, &mut peer, &session, &buf.buffer);
        assert_eq!(world.server.queued.len(), 1);
        frame.destroy();
        world.pump(&mut peer);
        assert!(world.server.queued.is_empty());
        // A new frame is allowed now.
        let _frame = capture(&mut world, &mut peer, &session, &buf.buffer);
        assert_eq!(world.server.queued.len(), 1);
        assert!(peer.conn.protocol_error().is_none());
    }

    /// A session whose first frame was served, so the next one waits for damage.
    fn session_past_its_first_frame(
        world: &mut World,
        peer: &mut Peer,
    ) -> (CSession, ClientBuffer) {
        let session = open_session(world, peer, COptions::empty());
        let buf = shm_buffer(peer, W, H, wl_shm::Format::Abgr8888);
        let first = capture(world, peer, &session, &buf.buffer);
        world.drain(&[]);
        world.pump(peer);
        first.destroy();
        world.pump(peer);
        peer.app.take();
        (session, buf)
    }

    fn served(damage: (i32, i32, i32, i32)) -> Vec<Seen> {
        let (x, y, w, h) = damage;
        vec![
            Seen::Transform(TRANSFORM_90),
            Seen::Damage(x, y, w, h),
            Seen::Time,
            Seen::Ready,
        ]
    }

    #[test]
    fn a_waiting_frame_destroyed_frees_its_slot_on_a_still_screen() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let (session, buf) = session_past_its_first_frame(&mut world, &mut peer);
        let waiting = capture(&mut world, &mut peer, &session, &buf.buffer);
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), vec![], "a still screen: the frame waits");
        assert_eq!(world.server.queued.len(), 1);

        waiting.destroy();
        world.pump(&mut peer);
        assert!(world.server.queued.is_empty(), "its copy left the queue");
        let next = capture(&mut world, &mut peer, &session, &buf.buffer);
        assert!(peer.conn.protocol_error().is_none(), "the slot was free");
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(
            peer.app.take(),
            vec![],
            "the new frame waits for damage too"
        );
        world.drain(&[rect(1, 2, 3, 4)]);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), served((1, 2, 3, 4)));
        next.destroy();
        world.pump(&mut peer);
        assert!(peer.conn.protocol_error().is_none());
    }

    #[test]
    fn the_next_frame_may_come_before_the_answered_one_is_destroyed() {
        // As in wlroots, an answered frame leaves the slot at once: the client may
        // make its next frame before it has read the answer.
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let buf = shm_buffer(&mut peer, W, H, wl_shm::Format::Abgr8888);
        peer.app.take();
        let answered = capture(&mut world, &mut peer, &session, &buf.buffer);
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), served((0, 0, W, H)));
        let next = capture(&mut world, &mut peer, &session, &buf.buffer);
        assert!(
            peer.conn.protocol_error().is_none(),
            "the answered frame no longer holds the slot"
        );
        assert_eq!(world.server.queued.len(), 1);
        world.drain(&[rect(5, 6, 7, 8)]);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), served((5, 6, 7, 8)));
        answered.destroy();
        next.destroy();
        world.pump(&mut peer);
        assert!(peer.conn.protocol_error().is_none());
    }

    #[test]
    fn a_frame_made_while_the_last_one_waits_takes_over() {
        // What xdg-desktop-portal-wlr 0.8.4 does on a still screen when its stream
        // starts streaming again: a new frame without destroying the waiting one.
        let mut world = World::new();
        let mut peer = world.connect(true);
        let (session, old_buf) = session_past_its_first_frame(&mut world, &mut peer);
        let _waiting = capture(&mut world, &mut peer, &session, &old_buf.buffer);
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(world.server.queued.len(), 1, "the frame waits for damage");
        // Mark the waiting frame's buffer: nothing may write into it from now on.
        old_buf
            .file
            .write_at(&[0x55; 4], 0)
            .expect("mark the old buffer");

        let new_buf = shm_buffer(&mut peer, W, H, wl_shm::Format::Abgr8888);
        let taker = capture(&mut world, &mut peer, &session, &new_buf.buffer);
        assert!(
            peer.conn.protocol_error().is_none(),
            "no duplicate_frame for the abandoned frame"
        );
        assert_eq!(world.server.queued.len(), 1, "only the new frame is queued");
        // The client's buffers may not hold the last frame, so the new one is
        // served at once, in full, though the screen is still. The abandoned frame
        // gets nothing: the client would take any event on it for its new frame.
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), served((0, 0, W, H)));
        let mut mark = [0u8; 4];
        old_buf
            .file
            .read_at(&mut mark, 0)
            .expect("read the old buffer");
        assert_eq!(
            mark, [0x55; 4],
            "the abandoned frame's buffer was not written"
        );

        // A stop later fails only the live frame.
        taker.destroy();
        let _last = capture(&mut world, &mut peer, &session, &new_buf.buffer);
        world.drain(&[]);
        world.server.mapped.clear();
        outputs_changed(&mut world.server);
        world.pump(&mut peer);
        assert_eq!(
            peer.app.take(),
            vec![Seen::Stopped, Seen::Failed(REASON_STOPPED)]
        );
        assert!(peer.conn.protocol_error().is_none());
    }

    #[test]
    fn a_frame_whose_buffer_was_replaced_is_served_at_once_on_a_still_screen() {
        // PipeWire takes the portal's buffers back on a format change while a frame
        // waits: the frame fails, and the first frame in a new buffer must come at
        // once, not when the screen next changes.
        let mut world = World::new();
        let mut peer = world.connect(true);
        let (session, buf) = session_past_its_first_frame(&mut world, &mut peer);
        let waiting = capture(&mut world, &mut peer, &session, &buf.buffer);
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), vec![], "a still screen: the frame waits");

        buf.buffer.destroy();
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), vec![Seen::Failed(REASON_BUFFER)]);
        assert!(world.server.queued.is_empty());
        waiting.destroy();
        // The new format's buffer.
        let new_buf = shm_buffer(&mut peer, W, H, wl_shm::Format::Xbgr8888);
        let _next = capture(&mut world, &mut peer, &session, &new_buf.buffer);
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(
            peer.app.take(),
            served((0, 0, W, H)),
            "served at once, in full"
        );
        assert!(peer.conn.protocol_error().is_none());
    }

    #[test]
    fn the_first_frame_for_new_constraints_is_served_at_once() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let (session, _old) = session_past_its_first_frame(&mut world, &mut peer);
        let mode = Mode {
            size: (80, 40).into(),
            refresh: 60_000,
        };
        world
            .output
            .change_current_state(Some(mode), None, None, None);
        outputs_changed(&mut world.server);
        world.pump(&mut peer);
        assert_eq!(peer.app.take(), constraints(80, 40));

        let buf = shm_buffer(&mut peer, 80, 40, wl_shm::Format::Abgr8888);
        let _frame = capture(&mut world, &mut peer, &session, &buf.buffer);
        world.drain_sized(&[], 80, 40);
        world.pump(&mut peer);
        assert_eq!(
            peer.app.take(),
            served((0, 0, 80, 40)),
            "served at once, in full"
        );
    }

    #[test]
    fn a_rejected_buffer_makes_the_next_frame_full() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let (session, _good) = session_past_its_first_frame(&mut world, &mut peer);
        let small = shm_buffer(&mut peer, W / 2, H, wl_shm::Format::Abgr8888);
        let rejected = capture(&mut world, &mut peer, &session, &small.buffer);
        assert_eq!(peer.app.take(), vec![Seen::Failed(REASON_BUFFER)]);
        rejected.destroy();
        let buf = shm_buffer(&mut peer, W, H, wl_shm::Format::Abgr8888);
        let _frame = capture(&mut world, &mut peer, &session, &buf.buffer);
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(
            peer.app.take(),
            served((0, 0, W, H)),
            "served at once, in full"
        );
    }

    #[test]
    fn a_second_frame_before_the_first_was_captured_is_a_duplicate() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let _a = session.create_frame(&peer.qh(), ());
        let _b = session.create_frame(&peer.qh(), ());
        world.pump(&mut peer);
        let err = peer.conn.protocol_error().expect("duplicate_frame");
        assert_eq!(err.code, csession::Error::DuplicateFrame as u32);
    }

    #[test]
    fn destroying_an_abandoned_frame_gives_its_budget_back() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let buf = shm_buffer(&mut peer, W, H, wl_shm::Format::Abgr8888);
        // The first frame, then one abandoning the last per place in the budget.
        let mut frames = Vec::new();
        for _ in 0..=MAX_ABANDONED_FRAMES {
            frames.push(capture(&mut world, &mut peer, &session, &buf.buffer));
        }
        assert!(
            peer.conn.protocol_error().is_none(),
            "the budget is full, not exceeded"
        );
        // A client that destroys an abandoned frame gets its place back.
        frames.remove(0).destroy();
        world.pump(&mut peer);
        frames.push(capture(&mut world, &mut peer, &session, &buf.buffer));
        assert!(
            peer.conn.protocol_error().is_none(),
            "the destroyed frame no longer counts"
        );
        // The budget is full again: one more is the error.
        frames.push(capture(&mut world, &mut peer, &session, &buf.buffer));
        let err = peer
            .conn
            .protocol_error()
            .expect("duplicate_frame past the limit");
        assert_eq!(err.code, csession::Error::DuplicateFrame as u32);
    }

    #[test]
    fn abandoning_frames_without_end_is_a_duplicate() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let buf = shm_buffer(&mut peer, W, H, wl_shm::Format::Abgr8888);
        let mut frames = Vec::new();
        // The first frame, then MAX_ABANDONED_FRAMES takeovers, as xdg-desktop-portal-wlr
        // 0.8.4 makes them: it never destroys the frames it abandons.
        for _ in 0..=MAX_ABANDONED_FRAMES {
            frames.push(capture(&mut world, &mut peer, &session, &buf.buffer));
            assert!(peer.conn.protocol_error().is_none());
        }
        // One more is past the limit.
        frames.push(capture(&mut world, &mut peer, &session, &buf.buffer));
        let err = peer
            .conn
            .protocol_error()
            .expect("duplicate_frame past the limit");
        assert_eq!(err.code, csession::Error::DuplicateFrame as u32);
    }

    #[test]
    fn a_wrong_buffer_fails_with_buffer_constraints() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let small = shm_buffer(&mut peer, W / 2, H, wl_shm::Format::Abgr8888);
        peer.app.take();
        let _frame = capture(&mut world, &mut peer, &session, &small.buffer);
        assert_eq!(peer.app.take(), vec![Seen::Failed(REASON_BUFFER)]);
        assert!(world.server.queued.is_empty());
    }

    #[test]
    fn a_frame_into_an_xbgr_buffer_gets_the_same_pixels() {
        // What xdg-desktop-portal-wlr 0.8 allocates when the consumer picks RGBx.
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let buf = shm_buffer(&mut peer, W, H, wl_shm::Format::Xbgr8888);
        peer.app.take();
        let _frame = capture(&mut world, &mut peer, &session, &buf.buffer);
        assert_eq!(
            world.server.queued.len(),
            1,
            "an XBGR8888 buffer is accepted"
        );
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(
            peer.app.take(),
            vec![
                Seen::Transform(TRANSFORM_90),
                Seen::Damage(0, 0, W, H),
                Seen::Time,
                Seen::Ready
            ]
        );
        // The same bytes as for ABGR8888: top-down rows, the fourth byte set.
        let row = (W * 4) as u64;
        let (mut top, mut bottom, mut last) = ([0u8; 4], [0u8; 4], [0u8; 4]);
        buf.file.read_at(&mut top, 0).expect("read the first pixel");
        buf.file
            .read_at(&mut bottom, row * (H as u64 - 1))
            .expect("read the last row");
        buf.file
            .read_at(&mut last, row * H as u64 - 4)
            .expect("read the last pixel");
        assert_eq!(top, [(H - 1) as u8, 1, 2, 255]);
        assert_eq!(bottom, [0, 1, 2, 255]);
        assert_eq!(last, [0, 1, 2, 255]);
        assert!(peer.conn.protocol_error().is_none());
    }

    #[test]
    fn a_format_the_session_did_not_offer_fails_cleanly() {
        // ARGB8888 is a valid wl_shm format, but not one the session listed.
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let argb = shm_buffer(&mut peer, W, H, wl_shm::Format::Argb8888);
        peer.app.take();
        let frame = capture(&mut world, &mut peer, &session, &argb.buffer);
        assert_eq!(peer.app.take(), vec![Seen::Failed(REASON_BUFFER)]);
        assert!(
            world.server.queued.is_empty(),
            "nothing waits for the rejected buffer"
        );
        assert!(
            peer.conn.protocol_error().is_none(),
            "a failed frame, not a protocol error"
        );
        // The session goes on: the next frame, in a listed format, is served.
        frame.destroy();
        let good = shm_buffer(&mut peer, W, H, wl_shm::Format::Xbgr8888);
        let _frame = capture(&mut world, &mut peer, &session, &good.buffer);
        world.drain(&[]);
        world.pump(&mut peer);
        assert_eq!(peer.app.take().last(), Some(&Seen::Ready));
    }

    #[test]
    fn removing_the_output_stops_the_session_and_fails_its_frame() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let buf = shm_buffer(&mut peer, W, H, wl_shm::Format::Abgr8888);
        let first = capture(&mut world, &mut peer, &session, &buf.buffer);
        world.drain(&[]);
        first.destroy();
        let _waiting = capture(&mut world, &mut peer, &session, &buf.buffer);
        world.drain(&[]);
        world.pump(&mut peer);
        peer.app.take();
        assert_eq!(world.server.queued.len(), 1);

        world.server.mapped.clear();
        outputs_changed(&mut world.server);
        world.pump(&mut peer);
        assert_eq!(
            peer.app.take(),
            vec![Seen::Stopped, Seen::Failed(REASON_STOPPED)]
        );
        assert!(
            world.server.queued.is_empty(),
            "the stopped frame left the queue"
        );
        assert_eq!(world.server.image_copy.running(), 0);

        // A later frame on the stopped session fails at once.
        _waiting.destroy();
        let _late = capture(&mut world, &mut peer, &session, &buf.buffer);
        assert_eq!(peer.app.take(), vec![Seen::Failed(REASON_STOPPED)]);
        assert!(peer.conn.protocol_error().is_none());
    }

    #[test]
    fn a_session_for_a_gone_output_stops_at_once() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        world.server.mapped.clear();
        peer.app.take();
        let _session = open_session(&mut world, &mut peer, COptions::PaintCursors);
        assert_eq!(peer.app.take(), vec![Seen::Stopped]);
        assert_eq!(world.server.published, Vec::<bool>::new(), "never counted");
    }

    #[test]
    fn too_many_sessions_are_stopped() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let mut sessions = Vec::new();
        for _ in 0..MAX_SESSIONS {
            sessions.push(open_session(&mut world, &mut peer, COptions::empty()));
        }
        peer.app.take();
        sessions.push(open_session(&mut world, &mut peer, COptions::empty()));
        assert_eq!(peer.app.take(), vec![Seen::Stopped]);
        assert_eq!(world.server.image_copy.running(), MAX_SESSIONS);
    }

    #[test]
    fn the_indicator_follows_running_sessions() {
        let mut world = World::new();
        let mut peer = world.connect(true);
        let a = open_session(&mut world, &mut peer, COptions::empty());
        assert_eq!(world.server.published, vec![true]);
        let b = open_session(&mut world, &mut peer, COptions::PaintCursors);
        assert_eq!(
            world.server.published,
            vec![true],
            "a second session changes nothing"
        );
        a.destroy();
        world.pump(&mut peer);
        assert_eq!(world.server.published, vec![true]);
        b.destroy();
        world.pump(&mut peer);
        assert_eq!(
            world.server.published,
            vec![true, false],
            "the last session turns it off"
        );
        assert_eq!(world.server.ended, 2);

        // A session that is stopped counts as ended too, once.
        let c = open_session(&mut world, &mut peer, COptions::empty());
        world.server.mapped.clear();
        outputs_changed(&mut world.server);
        world.pump(&mut peer);
        c.destroy();
        world.pump(&mut peer);
        assert_eq!(world.server.published, vec![true, false, true, false]);
        assert_eq!(world.server.ended, 3);
    }

    #[test]
    fn protocol_misuse_is_a_protocol_error() {
        // Two frames at once.
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let _a = session.create_frame(&peer.qh(), ());
        let _b = session.create_frame(&peer.qh(), ());
        world.pump(&mut peer);
        let err = peer.conn.protocol_error().expect("duplicate_frame");
        assert_eq!(err.code, csession::Error::DuplicateFrame as u32);

        // Capture without a buffer.
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let frame = session.create_frame(&peer.qh(), ());
        frame.capture();
        world.pump(&mut peer);
        let err = peer.conn.protocol_error().expect("no_buffer");
        assert_eq!(err.code, cframe::Error::NoBuffer as u32);

        // Negative damage.
        let mut world = World::new();
        let mut peer = world.connect(true);
        let session = open_session(&mut world, &mut peer, COptions::empty());
        let frame = session.create_frame(&peer.qh(), ());
        frame.damage_buffer(-1, 0, 4, 4);
        world.pump(&mut peer);
        let err = peer.conn.protocol_error().expect("invalid_buffer_damage");
        assert_eq!(err.code, cframe::Error::InvalidBufferDamage as u32);
    }

    #[test]
    fn dmabuf_constraints_filters_formats_and_deduplicates_modifiers() {
        use super::dmabuf_constraints_from;
        use smithay::backend::allocator::format::FormatSet;
        use smithay::backend::allocator::{Format, Fourcc, Modifier};

        // Unsupported formats alone yield None.
        let only_yuv: FormatSet = [Format {
            code: Fourcc::Nv12,
            modifier: Modifier::Linear,
        }]
        .into_iter()
        .collect();
        assert!(dmabuf_constraints_from(42, &only_yuv).is_none());

        // Supported formats come out in opaque-first order with sorted unique modifiers.
        let set: FormatSet = [
            Format {
                code: Fourcc::Nv12,
                modifier: Modifier::Linear,
            },
            Format {
                code: Fourcc::Argb8888,
                modifier: Modifier::Invalid,
            },
            Format {
                code: Fourcc::Xrgb8888,
                modifier: Modifier::Invalid,
            },
            Format {
                code: Fourcc::Xrgb8888,
                modifier: Modifier::Linear,
            },
            Format {
                code: Fourcc::Xrgb8888,
                modifier: Modifier::Linear,
            },
        ]
        .into_iter()
        .collect();
        let dma = dmabuf_constraints_from(0x0001_0002, &set).expect("dmabuf constraints");
        assert_eq!(
            dma.device,
            (0x0001_0002 as libc::dev_t).to_ne_bytes().to_vec()
        );
        assert_eq!(
            dma.formats,
            vec![
                (
                    Fourcc::Xrgb8888 as u32,
                    vec![u64::from(Modifier::Linear), u64::from(Modifier::Invalid)]
                ),
                (Fourcc::Argb8888 as u32, vec![u64::from(Modifier::Invalid)]),
            ]
        );
    }

    #[test]
    fn a_session_advertises_dmabuf_constraints_when_available() {
        use smithay::backend::allocator::{Fourcc, Modifier};
        let mut world = World::new();
        let dev = (0xE280 as libc::dev_t).to_ne_bytes().to_vec();
        let lin = u64::from(Modifier::Linear);
        world.server.dmabuf = Some(DmabufConstraints {
            device: dev.clone(),
            formats: vec![(Fourcc::Xrgb8888 as u32, vec![lin])],
        });
        let mut peer = world.connect(true);
        peer.app.take();
        let _session = open_session(&mut world, &mut peer, COptions::empty());
        assert_eq!(
            peer.app.take(),
            vec![
                Seen::BufferSize(W as u32, H as u32),
                Seen::ShmFormat(wl_shm::Format::Abgr8888 as u32),
                Seen::ShmFormat(wl_shm::Format::Xbgr8888 as u32),
                Seen::DmabufDevice(dev),
                Seen::DmabufFormat(Fourcc::Xrgb8888 as u32, lin.to_ne_bytes().to_vec()),
                Seen::Done,
            ]
        );
    }
}
