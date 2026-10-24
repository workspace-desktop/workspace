//! TTY/DRM (udev) backend — run the-core as a real login session on a bare VT,
//! instead of nested in a host compositor (the [`winit`](crate::winit) backend).
//!
//! Built incrementally. THIS STAGE (stage 3) lights up the monitor: it builds a
//! [`DrmCompositor`] per connected CRTC, maps a smithay [`Output`] into the `Space`, and
//! drives a damage-aware vblank render loop, so the desktop (windows + the bar layer
//! surface) actually appears on screen.
//!
//! Deferred to stage 4 (tracked):
//!   - hotplug robustness incl. connector change events + per-output layout,
//!   - a lost-vblank watchdog so a missed page-flip can't freeze a surface,
//!   - the mouse-tiling OVERLAYS (tab strips, drag previews, constraint tints): this
//!     stage renders only the `Space` (windows + layer surfaces), not the
//!     [`crate::overlay`] chrome the winit path draws on top.
//!
//! Render scheduling (not a busy-loop, not a stall): a frame is drawn when there's
//! damage ([`TheCore::queue_redraw`] schedules [`render`] on the next tick) and re-drawn
//! on each vblank if more damage arrived. A per-surface `pending` flag suppresses drawing
//! while a page-flip is in flight; the flip completion ([`DrmEvent::VBlank`]) clears it
//! and re-renders. When a frame is empty (nothing changed) the loop goes idle until the
//! next `queue_redraw`. The software cursor (see [`crate::cursor`]) is damage too:
//! pointer motion queues a redraw, and the cursor element sits front-most in the frame.
//!
//! See `m0/RUNNING-AS-A-SESSION.md` §3 for the full backend plan.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use smithay::{
    backend::{
        input::InputEvent,
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            format::FormatSet,
            Fourcc, Modifier as DrmModifier,
        },
        drm::{
            compositor::{DrmCompositor, FrameFlags},
            exporter::gbm::GbmFramebufferExporter,
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, NodeType,
        },
        egl::EGLDisplay,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            gles::GlesRenderer, ImportDma,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{self, UdevBackend, UdevEvent},
    },
    desktop::layer_map_for_output,
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{EventLoop, RegistrationToken},
        drm::control::{connector, crtc, Device as _, ModeTypeFlags},
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::backend::GlobalId,
    },
    render_elements,
    utils::DeviceFd,
};

use crate::state::TheCore;
use crate::CalloopData;

/// How long a retiring `wl_output` global stays bindable-but-disabled before its
/// registry slot is freed (see [`retire_output_global`]). Long enough to cover a
/// client's in-flight registry bind, short enough that a monitor unplugged and
/// replugged repeatedly can't pile globals up.
const GLOBAL_RETIRE_GRACE: Duration = Duration::from_secs(5);

/// How long to keep re-trying scanout for a monitor that is plugged in and enabled but
/// did not come up. The display manager's greeter keeps DRM master for a while after it
/// hands the session over — measured at ~10s with GDM, which waits for a session
/// registration that Workspace never sends — and until it lets go every atomic modeset
/// is rejected. The ladder deliberately outlasts that window; the total is ~15.75s.
const SCANOUT_RETRY_BACKOFF: [Duration; 7] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(3),
    Duration::from_secs(4),
    Duration::from_secs(5),
];

render_elements! {
    /// Everything the udev path draws into one frame: the software cursor (front-most,
    /// so [`DrmCompositor`] can also try the hardware cursor plane on it), then either
    /// the overview's recomposed scene OR the shell chrome over the 1:1 space
    /// composition. The chrome is built in GLOBAL space coordinates (shared with the
    /// single-output winit path) and relocated into each output's local frame.
    UdevOutputElements<=GlesRenderer>;
    Scene=crate::scene::SceneElement,
    Cursor=crate::cursor::CursorElements<GlesRenderer>,
    Chrome=smithay::backend::renderer::element::utils::RelocateRenderElement<crate::overlay::OverlayElement<GlesRenderer>>,
    Overview=crate::overview::OverviewElement,
}

render_elements! {
    /// The frame actually handed to the [`DrmCompositor`]: the normal per-output scene
    /// (`Direct`), or — when this output MIRRORS another — the SOURCE output's scene
    /// scaled to fit and centered (letterboxed) on this CRTC (`Scaled`). A separate
    /// wrapper union because the scaled arm nests the base union and a type can't
    /// contain itself.
    MirrorFrameElements<=GlesRenderer>;
    Direct=UdevOutputElements,
    Scaled=smithay::backend::renderer::element::utils::RelocateRenderElement<
        smithay::backend::renderer::element::utils::RescaleRenderElement<UdevOutputElements>,
    >,
}

/// The concrete [`DrmCompositor`] we use: GBM allocator + framebuffer exporter on the
/// device fd, no per-frame user data.
type GbmDrmCompositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

/// TTY-backend state: the libseat session + one [`DeviceBackend`] per opened DRM GPU.
/// Stored in [`TheCore::udev`] so the udev/DRM event callbacks can reach it.
/// A device-open retry waiting for the seat: the devices udev listed, the primary GPU
/// if one was chosen, and how many attempts the chain had already made.
type DeferredDeviceOpen = (Vec<(u64, PathBuf)>, Option<PathBuf>, usize);

pub struct UdevData {
    /// libseat handle used to open/close DRM device fds without root. (The session is
    /// kept ALIVE by the inserted `LibSeatSessionNotifier`, not by this handle.)
    pub session: LibSeatSession,
    /// The GPU smithay deems primary, once it's been opened, if any.
    pub primary_gpu: Option<DrmNode>,
    /// One render backend per opened GPU, keyed by its DRM node.
    pub backends: HashMap<DrmNode, DeviceBackend>,
    /// A handle to the libinput context (the backend owns another clone), kept so input
    /// can be suspended/resumed across VT switches.
    pub libinput: Libinput,
    /// A udev `Changed` arrived while the session was PAUSED (another VT holds
    /// the seat — e.g. a GDM greeter modesetting over us). Reconciling then
    /// reads connector state WITHOUT DRM master and can tear down perfectly
    /// good outputs (observed live: greeter takeover → "no output" session).
    /// Deferred and replayed on `ActivateSession`.
    pub pending_device_changed: Vec<u64>,
    /// A device-open retry that could not run because the session was inactive, kept so
    /// [`SessionEvent::ActivateSession`] can start it again.
    ///
    /// `arm_scanout_retry` only covers GPUs that already have a `DeviceBackend`, so a
    /// GPU that failed BEFORE its backend existed — at the libseat open, the DrmDevice,
    /// GBM, EGL or the renderer — had nothing to re-arm it. Bailing out of the retry
    /// while VT-switched away therefore dropped the chain for good, and the compositor
    /// could come back from the switch with no output at all and nothing left trying.
    pub deferred_device_open: Option<DeferredDeviceOpen>,
}

/// Per-GPU render stack: the DRM device, its GBM allocator device, a GLES renderer on
/// its EGL display, and one [`SurfaceData`] per connected output (CRTC).
pub struct DeviceBackend {
    /// This card's driver is a virtual one (see `state::is_virtual_driver`):
    /// its outputs may never deliver flip events, which then says nothing
    /// about the blur's cost.
    pub virtual_gpu: bool,
    pub drm: DrmDevice,
    pub gbm: GbmDevice<DrmDeviceFd>,
    /// `Option` so the render loop / capture hooks can TAKE the renderer out while
    /// compositing: building a frame needs `&mut TheCore` (space, overview, overlay
    /// caches), which is impossible while the renderer is borrowed through
    /// `state.udev`. Always restored before the caller returns — a `None` left behind
    /// means a re-entrant render was attempted (logged).
    pub renderer: Option<GlesRenderer>,
    /// The renderer's robust EGL context and display (see `crate::gpureset`).
    /// Declared after `renderer`, so the renderer drops first.
    pub gpu: crate::gpureset::GpuContext,
    /// Set while this GPU's context is lost and the display is paused.
    pub loss: Option<GpuLoss>,
    /// Rebuilds of this GPU that the `THESHELL_FAKE_GPU_RESET` test hook still
    /// makes fail, to exercise the backoff.
    pub fake_failing_rebuilds: u32,
    pub render_node: DrmNode,
    pub drm_token: RegistrationToken,
    /// The pending scanout retry for this GPU, if one is armed (see
    /// [`arm_scanout_retry`]). Held so arming is idempotent — exactly one chain per
    /// GPU, however many times a reconcile asks for one — and so the timer is
    /// dropped with the device rather than firing against a GPU that is gone.
    pub scanout_retry: Option<RegistrationToken>,
    pub surfaces: HashMap<crtc::Handle, SurfaceData>,
    /// Connector names last seen CONNECTED on this GPU (including disabled
    /// ones, which have no surface) — the per-GPU slice of
    /// `displays.connected`, so hotplug/removal can retire exactly its own
    /// entries from the global identity map.
    pub known_connectors: HashSet<String>,
    /// Connector names on this GPU judged to be empty ports, with the reason
    /// (see `phantom_reason`). This is the TRUTH for "already judged empty";
    /// `DisplayState::phantom` is the union over every GPU, rebuilt by
    /// [`refresh_phantom_map`] whenever a backend's set changes. Connector
    /// names are per GPU — two cards can both have a DP-1 — so a name-keyed
    /// global map can neither be cleared nor consulted per port (Greptile).
    pub phantom_connectors: std::collections::HashMap<String, String>,
}

/// A lost GPU context, from detection until a frame reaches the screen again.
pub struct GpuLoss {
    pub cause: crate::gpureset::LossCause,
    pub since: std::time::Instant,
    /// Rebuilds tried so far, for the backoff.
    pub attempts: u32,
    /// When the last rebuild succeeded. Recovery ends once every screen of
    /// the GPU shows a frame queued after it (`SurfaceData::shown_since`).
    pub rebuilt_at: Option<std::time::Instant>,
    /// Client dmabuf imports waiting for a renderer to test them against.
    pub held_imports: Vec<(smithay::backend::allocator::dmabuf::Dmabuf, smithay::wayland::dmabuf::ImportNotifier)>,
    /// The GPU drove screens at some point during the loss, so the loss froze
    /// input and its end must record the thaw.
    pub froze: bool,
    /// The lost context was robust, so its rebuilds must be too. Only the
    /// `THESHELL_FAKE_GPU_RESET` hook can mark a non-robust context lost.
    pub robust: bool,
    /// A rebuild is scheduled and no new renderer has come up yet. While this
    /// is set, nothing renders on this GPU, so the screen keeps the last good
    /// frame. Only a successful rebuild clears it.
    pub rebuild_due: bool,
    /// A hotplug skipped this GPU while it was waiting for a rebuild. The
    /// rebuild replays it once the new renderer is up.
    pub hotplug_due: bool,
    /// The same for an output config apply.
    pub config_due: bool,
    /// A redraw is armed after a rebuilt context failed to draw a frame.
    pub redraw_due: bool,
    /// Gets the pause length once the display is back (see
    /// `crate::gpureset::spawn_notice`).
    pub notice: Option<std::sync::mpsc::Sender<Duration>>,
}

/// `DisplayState::phantom` = the union of every backend's verdicts. The
/// informational map is derived, never edited in place, so one GPU's port
/// returning or one GPU going away cannot touch another GPU's verdict.
fn refresh_phantom_map(udev: Option<&UdevData>, displays: &mut crate::displays::DisplayState) {
    displays.phantom.clear();
    let Some(udev) = udev else {
        return;
    };
    for backend in udev.backends.values() {
        for (name, reason) in &backend.phantom_connectors {
            displays.phantom.insert(name.clone(), reason.clone());
        }
    }
}

/// One scanout output: its DRM compositor, the smithay [`Output`] (mapped into the
/// `Space`), the connector driving it (so a disconnect can be reconciled), and whether
/// a page-flip is currently in flight.
pub struct SurfaceData {
    pub compositor: GbmDrmCompositor,
    pub output: Output,
    pub connector: connector::Handle,
    pub pending: bool,
    /// When the flip in flight, or the last one, was queued.
    pub flip_queued_at: Option<std::time::Instant>,
    /// The same moment on CLOCK_MONOTONIC in µs, taken just before the
    /// queue, to compare with the kernel's flip event timestamps.
    pub flip_queued_usec: u64,
    /// The same moment on the wall clock, for drivers that stamp flips with it.
    pub flip_queued_wall: Option<std::time::SystemTime>,
    /// When the frame now on screen was queued, or when a frame found nothing
    /// newer to draw. A GPU recovering from a loss is back once every screen
    /// shows something from after its rebuild.
    pub shown_since: Option<std::time::Instant>,
    /// Monotonic count of queued flips, captured by the lost-vblank watchdog so it only
    /// resets the flip that ARMED it — without it, a watchdog for flip N could fire
    /// during healthy flip N+1 (continuous damage) and reset a fine compositor.
    pub frame_gen: u64,
    /// The armed lost-vblank watchdog's calloop registration. At most one is
    /// outstanding per surface: re-arming cancels the previous timer, and a completed
    /// flip cancels it outright — otherwise continuous rendering would pile up one
    /// live timer source per queued frame.
    pub watchdog: Option<RegistrationToken>,
    /// Consecutive watchdog recoveries with no real flip event in between. At
    /// [`VBLANKLESS_AFTER`] the surface flips to vblank-less pacing.
    pub watchdog_streak: u32,
    /// How many of the flips in the current watchdog streak carried blur work.
    /// A real GPU whose flips stop arriving while it draws blur is overloaded:
    /// see `crate::blur::lost_flips_mean_slow_blur`.
    pub blur_lost_flips: u32,
    /// Consecutive REAL vblank events while in vblank-less mode — the exit
    /// threshold mirrors the entry one, so intermittent event delivery can't
    /// flap the surface between pacing modes every frame.
    pub vblank_streak: u32,
    /// True on hardware whose flip events never arrive (VirtualBox/vmwgfx):
    /// instead of waiting out the 170 ms watchdog per frame (~6 fps), the
    /// surface self-paces — a ~16 ms timer synthesizes the flip completion.
    /// The first REAL vblank flips the surface straight back to event pacing.
    pub vblankless: bool,
    /// Flips whose completion the vblank-less watchdog SYNTHESIZED and whose
    /// real event hasn't been seen. A late real vblank for such a flip must be
    /// consumed (one per synthetic completion), not treated as completing the
    /// NEWER flip already in flight — that would `frame_submitted()` a frame
    /// early for the wrong generation.
    pub synthetic_flips: u32,
    /// What the planes other than the cursor showed at the last non-empty frame,
    /// see [`PlaneCommits`].
    pub last_planes: Option<PlaneCommits>,
    /// For the queued flip, when its frame started and how long composing took,
    /// if that frame did blur work. Its flip completion tells the blur's
    /// frame-time guard whether the GPU kept up (see `crate::blur::flip_cost`).
    pub blur_flip: Option<(std::time::Instant, Duration, crate::blur::Work)>,
    global: GlobalId,
}

/// Consecutive lost-vblank recoveries before a surface stops waiting for flip
/// events and self-paces (see `SurfaceData::vblankless`).
const VBLANKLESS_AFTER: u32 = 3;

/// Place newly discovered outputs immediately to the right of all existing outputs.
fn rightmost_output_edge(outputs: &[(i32, i32)]) -> i32 {
    outputs
        .iter()
        .map(|(x, width)| x.saturating_add(*width))
        .max()
        .unwrap_or(0)
        .max(0)
}

/// Bring up the TTY backend and insert its event sources into the shared event loop.
/// Returns once registered; [`crate::run`] drives the loop. Errors that mean the backend
/// genuinely can't run (no seat, can't watch udev) propagate; a single bad GPU/output is
/// logged and skipped, never fatal.
pub fn init_udev(
    event_loop: &mut EventLoop<'static, CalloopData>,
    data: &mut CalloopData,
) -> Result<(), Box<dyn std::error::Error>> {
    data.state.perf.backend = "drm";
    data.state.shared.set_stats_json(data.state.perf.stats_json());
    data.state.arm_hud_timer();
    data.state.arm_layout_config_watch();
    // Virtual-GPU policy is decided in TheCore::new (before the bus name is
    // acquired — clients read ReducedAnimations exactly once at startup, so
    // it must be correct before they can exist). Nothing to do here.
    let (session, session_notifier) = LibSeatSession::new()?;
    let seat_name = session.seat();
    tracing::info!(seat = %seat_name, "udev: acquired libseat session");

    let primary_gpu_path = match udev::primary_gpu(&seat_name) {
        Ok(path) => path,
        Err(e) => {
            tracing::warn!(error = %e, "udev: primary_gpu probe failed");
            None
        }
    };
    if let Some(p) = &primary_gpu_path {
        tracing::info!(path = %p.display(), "udev: primary GPU");
    }

    // Input devices for this seat via libinput. `session.clone()` is a cheap `Weak`; the
    // session stays alive via `session_notifier` (the strong `Rc`) inserted below.
    let mut libinput_context =
        Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput_context
        .udev_assign_seat(&seat_name)
        .map_err(|()| format!("udev: failed to assign libinput seat '{seat_name}'"))?;
    // Keep a clone (shares the underlying context) to suspend/resume across VT switches;
    // the backend takes the original.
    let libinput_handle = libinput_context.clone();
    let libinput_backend = LibinputInputBackend::new(libinput_context);

    let udev_backend = UdevBackend::new(&seat_name)?;
    let mut initial: Vec<(u64, PathBuf)> = udev_backend
        .device_list()
        .map(|(id, path)| (id, path.to_path_buf()))
        .collect();
    // Open the PRIMARY GPU first: its renderer creates the dmabuf global + feedback,
    // and udev's enumeration order is unspecified — without this, an offload GPU could
    // win and clients would allocate against the wrong device.
    if let Some(primary) = &primary_gpu_path {
        initial.sort_by_key(|(_, path)| path != primary);
    }

    data.state.udev = Some(UdevData {
        session,
        primary_gpu: None,
        backends: HashMap::new(),
        libinput: libinput_handle,
        pending_device_changed: Vec::new(),
        deferred_device_open: None,
    });
    arm_fake_gpu_reset(&mut data.state);
    for (device_id, path) in initial.clone() {
        device_added(&mut data.state, device_id, path, &primary_gpu_path, false);
    }
    // `device_added` bails out early on every step that can fail before a surface
    // exists — opening the node through libseat, DrmDevice, GBM, EGL, the renderer —
    // and each of those returns BEFORE the per-GPU retry is armed. Losing the device
    // open to the same handover race that loses the modeset would therefore still
    // strand the user in a session that can never draw. Arm the ladder from out here
    // too, where it does not depend on any of that having worked.
    arm_device_open_retry(&mut data.state, initial, primary_gpu_path.clone(), 0);

    let handle = event_loop.handle();

    // Session pause/resume = VT switched away/back: release/re-acquire the DRM master +
    // suspend/resume input, and repaint on return.
    handle
        .insert_source(session_notifier, |event, _, data| {
            on_session_event(&mut data.state, event)
        })
        .map_err(|e| format!("udev: failed to insert the session source: {e}"))?;

    let hotplug_primary = primary_gpu_path.clone();
    handle
        .insert_source(udev_backend, move |event, _, data| match event {
            UdevEvent::Added { device_id, path } => {
                device_added(&mut data.state, device_id, path, &hotplug_primary, true)
            }
            UdevEvent::Changed { device_id } => device_changed(&mut data.state, device_id),
            UdevEvent::Removed { device_id } => device_removed(&mut data.state, device_id),
        })
        .map_err(|e| format!("udev: failed to insert the udev source: {e}"))?;

    // Route input into the compositor. `process_input_event` is generic over the backend,
    // so libinput's `InputEvent<LibinputInputBackend>` plugs straight in — including the
    // relative `PointerMotion` branch (input.rs) that libinput mice use.
    handle
        .insert_source(libinput_backend, |event, _, data| {
            // Device lifecycle first: a new device gets the user's `input`
            // settings (config.json) applied BEFORE anything routes through it,
            // so a replugged mouse never spends a frame at libinput's defaults.
            match &event {
                InputEvent::DeviceAdded { device } => {
                    data.state.input_device_added(device.clone())
                }
                InputEvent::DeviceRemoved { device } => {
                    data.state.input_device_removed(device)
                }
                _ => {}
            }
            data.state.process_input_event(event);
        })
        .map_err(|e| format!("udev: failed to insert the libinput source: {e}"))?;

    // Screenshot (Core1.Screenshot) + raw capture (zwlr_screencopy) hooks: the same
    // renderer-generic offscreen path the winit backend uses, borrowing whichever GPU
    // drives the space's first output. Installed here (not in device_added) so they
    // keep working across GPU hotplug — each call re-resolves the backend.
    data.state.capture_hook = Some(std::rc::Rc::new(
        |state: &mut TheCore,
         region,
         cursor,
         target: &mut Option<crate::screenshot::CaptureTarget>,
         sink: &mut dyn crate::screenshot::CaptureSink| {
            capture_with(state, region, None, |state, renderer, output, local| {
                crate::screenshot::capture_offscreen(
                    state,
                    renderer,
                    output,
                    local,
                    crate::screenshot::CaptureScene { cursor, upright: false },
                    Some(target),
                    sink,
                )
            })
            .unwrap_or(false)
        },
    ));
    data.state.screenshot_hook = Some(std::rc::Rc::new(
        |state: &mut TheCore, region, path: &std::path::Path, want: Option<&str>| {
            capture_with(state, region, want, |state, renderer, output, local| {
                crate::screenshot::capture_to_png(state, renderer, output, local, path);
            });
        },
    ));

    tracing::info!("udev: backend up. RUST_LOG=the_core=debug shows key/pointer traffic.");
    Ok(())
}

/// Open one GPU, build its render stack, and create a scanout surface per connected
/// output. Any failure logs and returns — a bad GPU/output must not kill the session.
/// `hotplug`: true when udev reported the device while the session was already
/// running (an eGPU, a USB dock); false for the boot enumeration and its deferred
/// retries, which must not pulse however many GPUs they bring up (review).
fn device_added(
    state: &mut TheCore,
    device_id: u64,
    path: PathBuf,
    primary_gpu: &Option<PathBuf>,
    hotplug: bool,
) {
    let node = match DrmNode::from_dev_id(device_id) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!(device_id, error = %e, "udev: not a DRM node; skipping");
            return;
        }
    };

    // Open the DRM node through libseat in a tight scope so the `udev` borrow ends before
    // we touch other `state` fields (the Space, the display handle) below.
    //
    // KNOWN LEAK (fixed with the hotplug/VT stage): on the failure paths below and in
    // `device_removed` we drop the fd but never call `session.close()`, so libseat keeps
    // bookkeeping for an abandoned device. The fd is buried in a shared `Arc`, so closing
    // it via libseat needs the device-lifecycle restructure stage 4 brings. One-shot,
    // cleaned at session teardown.
    let fd = {
        let Some(udev) = state.udev.as_mut() else {
            return;
        };
        if udev.backends.contains_key(&node) {
            return; // already opened (guards the initial-snapshot / udev `Added` overlap)
        }
        // RDWR for modeset/scanout; NONBLOCK so vblank reads don't stall; CLOEXEC so
        // children don't inherit the master fd.
        match udev
            .session
            .open(&path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NONBLOCK)
        {
            Ok(fd) => fd,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "udev: failed to open DRM node");
                return;
            }
        }
    };
    let device_fd = DrmDeviceFd::new(DeviceFd::from(fd));

    let (mut drm, drm_notifier) = match DrmDevice::new(device_fd.clone(), false) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: DrmDevice::new failed");
            return;
        }
    };
    let gbm = match GbmDevice::new(device_fd) {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: GbmDevice::new failed");
            return;
        }
    };

    // SAFETY: `EGLDisplay::new`'s obligation is that no OTHER code in this process drives
    // the same underlying EGL display behind smithay's back (a foreign `eglTerminate`, or
    // a second `eglGetPlatformDisplay` outside smithay's dedup). the-core is the sole EGL
    // user — only this backend ever creates an EGL display — so that holds. It also takes
    // the GBM device by value, so the display owns and outlives its native device.
    let egl_display = match unsafe { EGLDisplay::new(gbm.clone()) } {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: EGLDisplay::new failed");
            return;
        }
    };
    // A context that survives a GPU reset or full VRAM, where the driver allows it.
    let (mut renderer, gpu) = match crate::gpureset::create_renderer(&egl_display, false) {
        Ok(pair) => pair,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: renderer creation failed");
            return;
        }
    };
    tracing::info!(
        path = %path.display(),
        robust = gpu.robust(),
        // Without fencing, a robust context costs a glFinish per texture upload.
        fencing = renderer.capabilities().contains(&smithay::backend::renderer::gles::Capability::Fencing),
        "udev: renderer ready"
    );

    let render_node = node
        .node_with_type(NodeType::Render)
        .and_then(|r| r.ok())
        .unwrap_or(node);

    // Advertise zwp_linux_dmabuf_v1: the first GPU to come up publishes its import
    // formats + default feedback keyed to its render node, so clients allocate buffers
    // we can actually texture from (and the DrmCompositor can try to scan out). A
    // second GPU's init call no-ops once the global exists. Record WHICH backend
    // created it so import validation tests the advertised renderer, not an arbitrary
    // one (init_udev opens the primary GPU first, so the winner is deterministic).
    {
        use smithay::backend::renderer::ImportDma;
        if state.init_dmabuf_global(Some(render_node.dev_id()), renderer.dmabuf_formats()) {
            state.dmabuf_main_node = Some(node);
        }
    }

    // Build a scanout surface per connected output.
    let (surfaces, known_connectors, phantom_connectors) =
        build_surfaces(state, &mut drm, &gbm, &mut renderer, render_node, &path);

    // Insert the vblank source (drives the per-surface render loop).
    let vblank_node = node;
    let loop_handle = state.loop_handle.clone();
    let drm_token = match loop_handle.insert_source(drm_notifier, move |event, meta, data| match event
    {
        DrmEvent::VBlank(crtc) => on_vblank(&mut data.state, vblank_node, crtc, meta.map(|m| m.time)),
        DrmEvent::Error(e) => tracing::warn!(error = %e, "udev: DRM error event"),
    }) {
        Ok(token) => token,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: failed to insert DRM source");
            return;
        }
    };

    let Some(udev) = state.udev.as_mut() else {
        return;
    };
    if primary_gpu.as_deref() == Some(path.as_path()) {
        udev.primary_gpu = Some(node);
    }
    let count = surfaces.len();
    udev.backends.insert(
        node,
        DeviceBackend {
            virtual_gpu: card_is_virtual(&path),
            drm,
            gbm,
            renderer: Some(renderer),
            gpu,
            loss: None,
            fake_failing_rebuilds: 0,
            render_node,
            drm_token,
            scanout_retry: None,
            surfaces,
            known_connectors,
            phantom_connectors,
        },
    );
    refresh_phantom_map(state.udev.as_ref(), &mut state.displays);
    if hotplug && count > 0 {
        state.start_hotplug_pulse();
    }
    tracing::info!(path = %path.display(), outputs = count, "udev: GPU opened + scanout ready");

    // A restored profile may reposition outputs that were built before this GPU
    // came up (multi-GPU), and mirrors need pinning onto their sources.
    sync_surfaces_to_desired(state);
    sync_mirror_positions(state);
    state.refresh_outputs_snapshot();

    // Kick the first frame on each new surface so the vblank loop starts turning.
    render(state);

    // Startup is the one moment we race the outgoing compositor for the device, so a
    // monitor that is plugged in and enabled but dark here is usually just early.
    arm_scanout_retry(state, device_id, node, 0);
}

/// Create a [`SurfaceData`] for every connected connector on `drm`, mapping each output
/// into the `Space`. Returns the per-CRTC map (empty if nothing is connected).
fn build_surfaces(
    state: &mut TheCore,
    drm: &mut DrmDevice,
    gbm: &GbmDevice<DrmDeviceFd>,
    renderer: &mut GlesRenderer,
    render_node: DrmNode,
    path: &std::path::Path,
) -> (
    HashMap<crtc::Handle, SurfaceData>,
    HashSet<String>,
    std::collections::HashMap<String, String>,
) {
    let mut surfaces = HashMap::new();
    let mut known: HashSet<String> = HashSet::new();
    let mut phantoms: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let res = match drm.resource_handles() {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: resource_handles failed");
            return (surfaces, known, phantoms);
        }
    };

    // Enumerate connected connectors WITH their monitor identities first: the
    // set of identities is the profile-match key, and a matched profile decides
    // each output's mode/position/orientation/enabled before anything is built.
    let mut conns: Vec<(
        connector::Handle,
        String,
        crate::edid::MonitorIdentity,
        Vec<crate::displays::ModeSnapshot>,
    )> = Vec::new();
    // Ports judged empty, kept aside until it is known they are not the only ones.
    let mut held_back: Vec<(
        connector::Handle,
        String,
        crate::edid::MonitorIdentity,
        Vec<crate::displays::ModeSnapshot>,
        &'static str,
    )> = Vec::new();
    for conn_handle in res.connectors().to_vec() {
        let info = match drm.get_connector(conn_handle, false) {
            Ok(i) => i,
            Err(_) => continue,
        };
        let name = connector_name(&info);
        if info.state() != connector::State::Connected {
            continue;
        }
        let (identity, read) = read_identity(drm, conn_handle, &name);
        // Same verdict as the hotplug reconcile: a DisplayPort link with nothing
        // behind it is an empty port at boot too (the dock was already there).
        let mm = info.size().unwrap_or((0, 0));
        let evidence = edid_evidence(read, false);
        let verdict = phantom_reason(evidence, false, false, info.interface(), mm);
        let modes = info
            .modes()
            .iter()
            .map(|m| {
                let om = OutputMode::from(*m);
                crate::displays::ModeSnapshot {
                    width: om.size.w,
                    height: om.size.h,
                    refresh_mhz: om.refresh,
                    preferred: m.mode_type().contains(ModeTypeFlags::PREFERRED),
                }
            })
            .collect();
        match verdict {
            Some(reason) => held_back.push((conn_handle, name, identity, modes, reason)),
            None => conns.push((conn_handle, name, identity, modes)),
        }
    }
    // Decided ONCE, before any held-back port is promoted (promoting the first
    // made `conns` non-empty and left the rest dark), and for the whole session:
    // a GPU with no accepted port is not a blind session when another GPU is
    // already driving screens (review).
    let light_all = conns.is_empty() && state.space.outputs().next().is_none();
    for (conn_handle, name, identity, modes, reason) in held_back {
        if light_all {
            // Every connected port looks empty. The verdict is a heuristic and a
            // blind session is the one outcome it must never produce: light them
            // all, and say so.
            tracing::warn!(
                connector = %name,
                reason,
                "udev: port looks empty, but it is all there is; using it anyway"
            );
            conns.push((conn_handle, name, identity, modes));
        } else {
            tracing::info!(
                connector = %name,
                reason,
                "udev: port reports connected but no monitor; leaving it dark"
            );
            phantoms.insert(name, reason.to_string());
        }
    }

    for (_, name, identity, _) in &conns {
        state
            .displays
            .connected
            .insert(name.clone(), identity.clone());
        known.insert(name.clone());
    }
    if state.displays.resolve_from_profiles() {
        tracing::info!("displays: restoring the saved arrangement for this monitor set");
    }

    let existing: Vec<(i32, i32)> = state
        .space
        .outputs()
        .filter_map(|output| state.space.output_geometry(output))
        .map(|geometry| (geometry.loc.x, geometry.size.w))
        .collect();
    let mut next_x = rightmost_output_edge(&existing);
    let mut used_crtcs: HashSet<crtc::Handle> = HashSet::new();
    for (conn_handle, name, identity, modes) in conns {
        // `DisplayState::rederive` guarantees this never covers every connected
        // monitor, so honouring it here cannot black the session out.
        if state.displays.disabled.contains(&name) {
            tracing::info!(connector = %name, "udev: output disabled by saved configuration");
            state.displays.offline.insert(name, modes);
            continue;
        }
        state.displays.offline.remove(&name);
        let desired = state.displays.desired.get(&name).cloned();
        // A saved position pins the output there; mirrors are re-pinned onto
        // their source by sync_mirror_positions afterwards.
        let at = desired.as_ref().map(|d| d.position);
        if let Some((crtc, surface)) = create_connector_surface(
            &mut state.space,
            &state.display_handle,
            drm,
            gbm,
            renderer,
            render_node,
            &res,
            conn_handle,
            &mut used_crtcs,
            &mut next_x,
            at,
            identity,
            desired.as_ref(),
        ) {
            surfaces.insert(crtc, surface);
        }
    }
    (surfaces, known, phantoms)
}

/// The mode to drive a connector at: PREFERRED when the EDID offers one, else the
/// first advertised. Shared by surface creation and hotplug mode-change detection.
fn pick_mode(
    info: &smithay::reexports::drm::control::connector::Info,
) -> Option<smithay::reexports::drm::control::Mode> {
    info.modes()
        .iter()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
        .or_else(|| info.modes().first())
        .copied()
}

/// [`pick_mode`], preferring a DESIRED mode (from a saved profile or an
/// `Outputs1.Apply`): exact pixel size with the nearest refresh. A desired mode
/// the connector no longer offers (projector swapped for another model on the
/// same identity? EDID lies?) falls back to the preferred mode rather than
/// failing the output.
fn pick_mode_with(
    info: &smithay::reexports::drm::control::connector::Info,
    desired: Option<crate::displays::SavedMode>,
) -> Option<smithay::reexports::drm::control::Mode> {
    if let Some(want) = desired {
        let best = info
            .modes()
            .iter()
            .filter(|m| {
                let (w, h) = m.size();
                i32::from(w) == want.width && i32::from(h) == want.height
            })
            .min_by_key(|m| (OutputMode::from(**m).refresh - want.refresh_mhz).abs())
            .copied();
        if best.is_some() {
            return best;
        }
        tracing::warn!(
            connector = ?info.interface(),
            want_w = want.width,
            want_h = want.height,
            "udev: saved mode no longer offered; using the preferred mode"
        );
    }
    pick_mode(info)
}

/// Whether an output's CURRENT mode satisfies a desired one. Refresh compares
/// with the same ±500 mHz tolerance Apply validation uses, so a hand-written
/// `60000` matches the EDID's `59940` instead of oscillating rebuilds.
fn mode_satisfies(current: Option<OutputMode>, want: crate::displays::SavedMode) -> bool {
    current.is_some_and(|m| {
        m.size.w == want.width
            && m.size.h == want.height
            && (m.refresh - want.refresh_mhz).abs() <= 500
    })
}

/// The kernel-style connector name (`HDMI-A-1`, `DP-2`): `as_str()` gives the
/// standard prefix; the `Debug` derive would give `HDMIA`/`DisplayPort`, which
/// matches neither other compositors nor this shell's own docs
/// (`wallpaper.outputs."DP-1"` in CONFIG.md).
///
/// KNOWN LIMITATION (multi-GPU): connector ids are per-card, so two GPUs can
/// each expose an `HDMI-A-1` and the names collide (in `displays.connected`,
/// mirror lookups, and the wallpaper's config keys alike — the whole shell
/// keys outputs this way, matching wlroots compositors). Deduplicating means
/// changing the output-naming convention shell-wide; tracked for the
/// multi-GPU stage.
fn connector_name(info: &smithay::reexports::drm::control::connector::Info) -> String {
    format!("{}-{}", info.interface().as_str(), info.interface_id())
}

/// What asking the kernel for a connector's EDID came back with. The
/// distinction matters for the empty-port verdict: a blob id of 0 is the
/// kernel SAYING there is no EDID, while a failed property or blob read says
/// nothing about the monitor at all — an i2c hiccup on a working panel must
/// not be mistaken for an unplug (review).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EdidRead {
    /// A blob was read and parsed.
    Present,
    /// The kernel reports no EDID for this connector (blob id 0, or no EDID
    /// property at all), or the blob is not an EDID.
    Absent,
    /// The properties or the blob could not be read; the monitor may well be there.
    Unreadable,
}

/// Read and parse the connector's EDID blob for a stable monitor identity,
/// and say how the read went. Anything but a parsed blob falls back to a
/// connector-name identity — settings then persist per-port for that
/// monitor instead of per-panel, which is the best that can be done.
fn read_identity(
    drm: &DrmDevice,
    conn_handle: connector::Handle,
    name: &str,
) -> (crate::edid::MonitorIdentity, EdidRead) {
    let (edid, read) = (|| {
        let Ok(props) = drm.get_properties(conn_handle) else {
            return (None, EdidRead::Unreadable);
        };
        // A property whose metadata cannot be read might have been the EDID; only
        // a scan that saw every property's name can say the EDID is absent (review).
        let mut metadata_failed = false;
        for (prop, value) in props.iter() {
            let Ok(info) = drm.get_property(*prop) else {
                metadata_failed = true;
                continue;
            };
            if info.name().to_bytes() != b"EDID" {
                continue;
            }
            // The raw value of a blob property is the blob id; 0 = no EDID.
            if *value == 0 {
                return (None, EdidRead::Absent);
            }
            return match drm.get_property_blob(*value) {
                Ok(blob) => (Some(blob), EdidRead::Present),
                Err(_) => (None, EdidRead::Unreadable),
            };
        }
        if metadata_failed {
            (None, EdidRead::Unreadable)
        } else {
            (None, EdidRead::Absent)
        }
    })();
    match edid.as_deref().and_then(crate::edid::parse) {
        Some(identity) => (identity, EdidRead::Present),
        None => {
            tracing::debug!(
                connector = name,
                ?read,
                "udev: no usable EDID; using connector identity"
            );
            let read = if read == EdidRead::Present {
                EdidRead::Absent // a blob that is not an EDID is no EDID
            } else {
                read
            };
            (crate::edid::MonitorIdentity::from_connector(name), read)
        }
    }
}

/// Build the scanout stack for ONE connected connector: pick a mode + free CRTC, map a
/// smithay [`Output`] into the space at `*next_x` (advancing it), and create the
/// [`DrmCompositor`]. Shared by [`build_surfaces`] (initial open) and
/// [`reconcile_connectors`] (hotplug). Takes the space + display handle directly
/// (rather than `&mut TheCore`) so the hotplug path can call it while holding the
/// per-GPU backend borrowed out of `state.udev`. `None` on any failure — one bad
/// output must not take the others down.
#[allow(clippy::too_many_arguments)]
/// Retire an output's `wl_output` global WITHOUT racing clients into a protocol
/// error: disable it now (clients get `global_remove` and stop advertising it),
/// then free the registry slot a few seconds later. Freeing it immediately makes
/// any bind already in flight fail with "Invalid binding of wl_output ... for
/// global N", which disconnects that client — the failure mode that killed every
/// app in the session when a display change was applied. Upstream
/// `wayland_server::DisplayHandle::remove_global` documents exactly this
/// two-step.
/// Takes the two handles by reference (not `&mut TheCore`) so callers can invoke
/// it while another field of the state — e.g. `state.udev` — is mutably borrowed.
fn retire_output_global(
    display_handle: &smithay::reexports::wayland_server::DisplayHandle,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, CalloopData>,
    global: GlobalId,
) {
    display_handle.disable_global::<TheCore>(global.clone());
    let timer = smithay::reexports::calloop::timer::Timer::from_duration(GLOBAL_RETIRE_GRACE);
    if loop_handle
        .insert_source(timer, move |_, _, data| {
            data.state
                .display_handle
                .remove_global::<TheCore>(global.clone());
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        })
        .is_err()
    {
        tracing::warn!("udev: could not schedule the global retire; leaving it disabled");
    }
}

/// How many connectors on `node` SHOULD be lit but are not: connected, not switched off
/// by the saved profile, yet with no scanout surface. Zero for a genuinely headless
/// machine and for a profile that deliberately disables a monitor — neither is a fault.
fn dark_connector_count(state: &TheCore, node: DrmNode) -> usize {
    let Some(udev) = state.udev.as_ref() else {
        return 0;
    };
    let Some(backend) = udev.backends.get(&node) else {
        return 0;
    };
    let want = backend
        .known_connectors
        .iter()
        .filter(|name| !state.displays.disabled.contains(*name))
        .count();
    want.saturating_sub(backend.surfaces.len())
}

/// True when NOTHING is scanning out on ANY GPU. This is the unusable case — no
/// `wl_output`, no frame callbacks, nothing painted anywhere. A session with one live
/// monitor and one dark one is DEGRADED, not dead, and must never be killed for it.
fn no_output_anywhere(state: &TheCore) -> bool {
    match state.udev.as_ref() {
        Some(udev) => udev.backends.values().all(|b| b.surfaces.is_empty()),
        None => false,
    }
}

/// No GPU opened at all. This is the coarser sibling of [`arm_scanout_retry`]: that one
/// needs a `DeviceBackend` to exist before it can notice anything, so it cannot cover a
/// `device_added` that failed at the libseat open, DrmDevice, GBM, EGL or renderer step.
/// Re-runs the whole enumeration on the same ladder, then gives up the same way.
///
/// Only armed while some listed DRM device is still UNOPENED. A GPU that opened cleanly
/// and reports no connected connector is a headless box, not a blind one, and there is
/// nothing here to wait for.
fn arm_device_open_retry(
    state: &mut TheCore,
    devices: Vec<(u64, PathBuf)>,
    primary_gpu: Option<PathBuf>,
    attempt: usize,
) {
    // "udev listed nothing" was the old proxy for "headless", and it is the wrong test:
    // smithay's `all_gpus` lists every card node on the seat whether or not a monitor is
    // plugged into it. So a machine with a GPU and no display had a non-empty list, this
    // ladder armed, burned all seven rungs doing nothing (the timer below only retries
    // devices NOT already open), and then killed the session. Five relaunches later the
    // user was back at the greeter, roughly eighty seconds after trying to log in.
    //
    // Test what this ladder can actually repair instead: a device that never made it
    // into `backends`. That keeps the case it was written for (a `device_added` that
    // failed at libseat, DrmDevice, GBM, EGL or the renderer) failing loudly, while a
    // headless box simply idles and waits for a hotplug.
    //
    // The other blind case, a connector that IS connected but produces no scanout,
    // belongs to `arm_scanout_retry` and is untouched: it keys off `known_connectors`,
    // which is populated before surface creation, so it still fails fatally.
    let unopened = devices.iter().any(|(device_id, _)| {
        state
            .udev
            .as_ref()
            .and_then(|udev| {
                DrmNode::from_dev_id(*device_id)
                    .ok()
                    .map(|node| !udev.backends.contains_key(&node))
            })
            .unwrap_or(true)
    });
    if !unopened || !no_output_anywhere(state) {
        return;
    }
    // Someone else holds the seat; nothing can be opened for scanout until we are back.
    if state
        .udev
        .as_ref()
        .is_some_and(|udev| !udev.session.is_active())
    {
        // Park it rather than drop it. Nothing can be opened for scanout until the seat
        // comes back, and there is no other path that would re-arm this particular
        // chain (see `deferred_device_open`).
        if let Some(udev) = state.udev.as_mut() {
            udev.deferred_device_open = Some((devices, primary_gpu, attempt));
        }
        return;
    }
    let Some(delay) = SCANOUT_RETRY_BACKOFF.get(attempt).copied() else {
        tracing::error!(
            devices = devices.len(),
            "udev: no GPU produced an output after every retry; ending this compositor \
             so the session supervisor can start a fresh one"
        );
        state.fail_fatally("no usable output: no GPU produced a scanout surface");
        return;
    };
    tracing::warn!(
        attempt,
        devices = devices.len(),
        delay_ms = delay.as_millis() as u64,
        "udev: no GPU is scanning out; retrying the device open"
    );
    let timer = smithay::reexports::calloop::timer::Timer::from_duration(delay);
    if state
        .loop_handle
        .insert_source(timer, move |_, _, data| {
            for (device_id, path) in devices.clone() {
                // Already-open devices are skipped inside device_added; this only
                // re-attempts the ones that never made it into `backends`.
                if data
                    .state
                    .udev
                    .as_ref()
                    .and_then(|u| DrmNode::from_dev_id(device_id).ok().map(|n| u.backends.contains_key(&n)))
                    != Some(true)
                {
                    device_added(&mut data.state, device_id, path, &primary_gpu, false);
                }
            }
            arm_device_open_retry(
                &mut data.state,
                devices.clone(),
                primary_gpu.clone(),
                attempt + 1,
            );
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        })
        .is_err()
    {
        tracing::error!("udev: could not schedule the device-open retry");
        state.fail_fatally("no usable output and the device-open retry could not be scheduled");
    }
}

/// A connected, enabled monitor is dark. Retry the scanout build on
/// [`SCANOUT_RETRY_BACKOFF`]; what happens when the ladder runs out depends on whether
/// ANY monitor is live.
///
/// A compositor with zero outputs is not "up": it advertises no `wl_output`, so every
/// layer surface (both bars and the wallpaper) is dropped on arrival, no client is ever
/// sent a frame callback, and nothing is painted on any screen — while input keeps
/// working, so the session looks hung when it is really just blind. There is no way for
/// the user to get out of that from inside, so we fail and hand control back to the
/// session supervisor, which relaunches us (and, if that keeps failing, drops the user
/// at the greeter). Both beat an event loop that can never draw.
///
/// One live monitor and one dark one is a different story: the session is DEGRADED, not
/// dead, and killing it would be worse than the black screen. There we stop retrying and
/// carry on with the outputs that came up.
fn arm_scanout_retry(state: &mut TheCore, device_id: u64, node: DrmNode, attempt: usize) {
    // Whatever we decide below, any chain already pending for this GPU is superseded.
    // Dropping it here is what makes arming idempotent: reconciles, hotplugs and the
    // ActivateSession re-arm can all ask for a retry without stacking timers.
    if let Some(token) = state
        .udev
        .as_mut()
        .and_then(|udev| udev.backends.get_mut(&node))
        .and_then(|backend| backend.scanout_retry.take())
    {
        state.loop_handle.remove(token);
    }
    if dark_connector_count(state, node) == 0 {
        return;
    }
    // VT switched away: the seat belongs to someone else and modesetting is *expected*
    // to fail, so this is not evidence of a broken GPU — and retrying is pointless,
    // since `device_changed` only defers while paused. `ActivateSession` re-arms us.
    if state
        .udev
        .as_ref()
        .is_some_and(|udev| !udev.session.is_active())
    {
        return;
    }
    let (delay, next) = {
        match SCANOUT_RETRY_BACKOFF.get(attempt) {
            Some(d) => (*d, attempt + 1),
            None if no_output_anywhere(state) => {
                tracing::error!(
                    ?node,
                    attempts = SCANOUT_RETRY_BACKOFF.len(),
                    "udev: no monitor came up after every scanout retry; ending this \
                     compositor so the session supervisor can start a fresh one"
                );
                state.fail_fatally(
                    "no usable output: every connected monitor failed to start scanning out",
                );
                return;
            }
            // Some monitor IS live, so the session is usable. Stop retrying the ones that
            // are not and leave them dark — degrade, never die.
            None => {
                tracing::warn!(
                    ?node,
                    dark = dark_connector_count(state, node),
                    attempts = SCANOUT_RETRY_BACKOFF.len(),
                    "udev: a connected monitor never started scanning out; continuing on \
                     the outputs that did"
                );
                return;
            }
        }
    };
    tracing::warn!(
        ?node,
        attempt,
        delay_ms = delay.as_millis() as u64,
        dark = dark_connector_count(state, node),
        "udev: a connected monitor has no scanout; retrying"
    );
    let timer = smithay::reexports::calloop::timer::Timer::from_duration(delay);
    match state.loop_handle.insert_source(timer, move |_, _, data| {
        // The token is spent the moment we fire, so clear it before the callback can
        // arm a fresh one — otherwise the re-arm would remove a token calloop has
        // already retired with this one-shot source.
        if let Some(backend) = data
            .state
            .udev
            .as_mut()
            .and_then(|udev| udev.backends.get_mut(&node))
        {
            backend.scanout_retry = None;
        }
        // Re-reads the connectors and builds a surface for any that lacks one.
        device_changed(&mut data.state, device_id);
        arm_scanout_retry(&mut data.state, device_id, node, next);
        smithay::reexports::calloop::timer::TimeoutAction::Drop
    }) {
        Ok(token) => {
            if let Some(backend) = state
                .udev
                .as_mut()
                .and_then(|udev| udev.backends.get_mut(&node))
            {
                backend.scanout_retry = Some(token);
            }
        }
        Err(_) => {
            tracing::error!("udev: could not schedule the scanout retry");
            if no_output_anywhere(state) {
                state
                    .fail_fatally("no usable output and the scanout retry could not be scheduled");
            }
        }
    }
}

// Thirteen arguments, all of them distinct pieces of DRM device state that this
// function needs and that no caller holds together in one place. A parameter struct
// here would be assembled at the single call site and immediately destructured.
#[allow(clippy::too_many_arguments)]
fn create_connector_surface(
    space: &mut smithay::desktop::Space<smithay::desktop::Window>,
    display_handle: &smithay::reexports::wayland_server::DisplayHandle,
    drm: &mut DrmDevice,
    gbm: &GbmDevice<DrmDeviceFd>,
    renderer: &mut GlesRenderer,
    render_node: DrmNode,
    res: &smithay::reexports::drm::control::ResourceHandles,
    conn_handle: connector::Handle,
    used_crtcs: &mut HashSet<crtc::Handle>,
    next_x: &mut i32,
    at: Option<(i32, i32)>,
    identity: crate::edid::MonitorIdentity,
    desired: Option<&crate::displays::MonitorConfig>,
) -> Option<(crtc::Handle, SurfaceData)> {
    let info = drm.get_connector(conn_handle, false).ok()?;
    let Some(mode) = pick_mode_with(&info, desired.and_then(|d| d.mode)) else {
        tracing::warn!(connector = ?info.interface(), "udev: connected output has no modes");
        return None;
    };

    // Prefer the CRTC this connector is ALREADY driving. We take over a device the
    // display manager's greeter just had lit, and its routing survives until someone
    // reprograms it. Picking a different free CRTC asks the kernel for a second pipe
    // feeding the same connector, and the atomic test rejects the whole commit with
    // EINVAL — for every format, linear included, which reads exactly like a format
    // problem and is not one. Re-using the connector's own CRTC makes our modeset
    // REPLACE that pipe instead of racing it.
    let mut chosen = info
        .current_encoder()
        .and_then(|enc| drm.get_encoder(enc).ok())
        .and_then(|enc| enc.crtc())
        .filter(|crtc| !used_crtcs.contains(crtc));

    // Otherwise the first free CRTC reachable from one of the connector's encoders.
    'find: for enc_handle in info.encoders() {
        if chosen.is_some() {
            break;
        }
        let Ok(enc) = drm.get_encoder(*enc_handle) else {
            continue;
        };
        for crtc in res.filter_crtcs(enc.possible_crtcs()) {
            if !used_crtcs.contains(&crtc) {
                chosen = Some(crtc);
                break 'find;
            }
        }
    }
    let Some(crtc) = chosen else {
        tracing::warn!(connector = ?info.interface(), "udev: no free CRTC for output");
        return None;
    };

    let mut drm_surface = match drm.create_surface(crtc, mode, &[conn_handle]) {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::warn!(error = %e, "udev: create_surface failed");
            return None;
        }
    };

    // A smithay Output describing this monitor. Outputs use a deterministic horizontal
    // layout until a configurable monitor-layout policy lands.
    let (w, h) = mode.size();
    // Real physical size (mm) from the connector's EDID when present, so DPI-aware
    // clients compute density correctly instead of dividing by 0×0. The output
    // scale comes from the persisted profile (validated on Apply; CLAMPED here
    // too — a hand-edited displays.json must not inject a degenerate scale).
    let phys = info
        .size()
        .map(|(mw, mh)| (mw as i32, mh as i32))
        .unwrap_or((0, 0));
    // interface() alone is just the connector TYPE — two HDMI monitors would collide.
    // wl_output names must be unique per global (and the hotplug reconcile compares
    // them), so include the connector id: "HDMI-A-1" style, matching other compositors.
    let name = connector_name(&info);
    // Advertise the REAL monitor (EDID make/model) so clients and the settings UI
    // show "LG Electronics 27GL850" instead of a placeholder.
    let output = Output::new(
        name,
        PhysicalProperties {
            size: phys.into(),
            subpixel: Subpixel::Unknown,
            make: identity.make.clone(),
            model: identity.model.clone(),
        },
    );
    // Stash the identity + full mode list for the Outputs1 snapshot and Apply
    // validation (smithay's Output doesn't retain the preferred flag per mode).
    output
        .user_data()
        .insert_if_missing(|| crate::displays::OutputMeta {
            identity,
            modes: info
                .modes()
                .iter()
                .map(|m| {
                    let om = OutputMode::from(*m);
                    crate::displays::ModeSnapshot {
                        width: om.size.w,
                        height: om.size.h,
                        refresh_mhz: om.refresh,
                        preferred: m.mode_type().contains(ModeTypeFlags::PREFERRED),
                    }
                })
                .collect(),
        });
    // From<DrmMode> derives the refresh precisely from clock/htotal/vtotal (handles
    // interlace / 59.94-style rates), more accurate than vrefresh()*1000.
    let output_mode = OutputMode::from(mode);
    // NOTE: the wl_output global is created AFTER the DrmCompositor below, never
    // here. Announcing it first and withdrawing it on failure kills every client
    // that had a bind in flight ("Invalid binding of wl_output version 4 for
    // global N" — wayland-backend frees the registry slot immediately, so the
    // late bind finds nothing and the client is disconnected by protocol error).
    // Enabling a monitor whose mode-set then failed took down the whole session
    // that way (user report: every app closed when applying a display change).
    // `at` pins the position (a mode-change rebuild returns the output to its old
    // spot, a saved profile restores its arrangement); otherwise append right of
    // everything and advance the running edge.
    let output_location = at.unwrap_or((*next_x, 0));
    let transform = desired
        .map(|d| d.orientation.to_transform())
        .unwrap_or(smithay::utils::Transform::Normal);
    let scale = desired.map(|d| d.scale).unwrap_or(1.0).clamp(0.5, 3.0);
    output.change_current_state(
        Some(output_mode),
        Some(transform),
        Some(smithay::output::Scale::Fractional(scale)),
        Some(output_location.into()),
    );
    output.set_preferred(output_mode);

    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(render_node));
    let render_formats = renderer.dmabuf_formats();
    // Bringing a SECOND monitor up used to fail here on every buffer format,
    // including Linear, so the connector kept the mode set by create_surface
    // (backlight on) but nothing ever rendered to it — three black screens and a
    // pointer that could not leave the primary (user report). Two independent
    // causes, so the retries are a ladder, each attempt on a FRESH DrmSurface
    // (DrmCompositor consumes it and it is not Clone):
    //
    //   1. shared OVERLAY planes. On this AMD GPU two overlay planes carry
    //      possible_crtcs = 0xff, so they appear in EVERY crtc's plane set. The
    //      atomic test smithay builds includes them, and a test that also does a
    //      modeset while another crtc holds those planes is rejected with EINVAL.
    //      Dropping the overlays costs direct-scanout candidates, nothing else.
    //   2. a driver-specific modifier the renderer offers but this connector's
    //      plane cannot scan out — retried with the linear/implicit subset.
    let linear_only: FormatSet = render_formats
        .iter()
        .filter(|f| f.modifier == DrmModifier::Linear || f.modifier == DrmModifier::Invalid)
        .copied()
        .collect();
    // (primary + cursor, no overlays) — built per attempt from the live surface.
    let no_overlays = |surface: &smithay::backend::drm::DrmSurface| {
        let p = surface.planes();
        smithay::backend::drm::Planes {
            primary: p.primary.clone(),
            cursor: p.cursor.clone(),
            overlay: Vec::new(),
        }
    };

    let mut attempt = 0usize;
    let compositor = loop {
        // Attempt 0: everything. 1: no overlays. 2: no overlays + linear only.
        let (label, planes_arg, formats) = match attempt {
            0 => ("all planes, all formats", None, render_formats.clone()),
            1 => ("no overlay planes", Some(()), render_formats.clone()),
            _ => ("no overlay planes + linear/implicit", Some(()), linear_only.clone()),
        };
        if attempt == 2 && linear_only.iter().next().is_none() {
            tracing::warn!("udev: no linear/implicit scanout format; output stays down");
            return None;
        }
        // Attempt 0 reuses the surface we already made; later attempts need a new
        // one because the failed DrmCompositor consumed it.
        let surface = if attempt == 0 {
            drm_surface.take()?
        } else {
            match drm.create_surface(crtc, mode, &[conn_handle]) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(error = %e, "udev: create_surface failed on retry");
                    return None;
                }
            }
        };
        let planes = planes_arg.map(|()| no_overlays(&surface));
        match GbmDrmCompositor::new(
            &output,
            surface,
            planes,
            allocator.clone(),
            exporter.clone(),
            [Fourcc::Argb8888, Fourcc::Xrgb8888],
            formats,
            drm.cursor_size(),
            Some(gbm.clone()),
        ) {
            Ok(c) => {
                if attempt > 0 {
                    tracing::info!(fallback = label, "udev: scanout came up on a fallback");
                }
                break c;
            }
            Err(e) => {
                if attempt >= 2 {
                    tracing::warn!(error = %e, "udev: every scanout fallback failed; output stays down");
                    return None;
                }
                tracing::warn!(error = %e, tried = label, "udev: DrmCompositor::new failed; trying the next fallback");
                attempt += 1;
            }
        }
    };

    // Proven: NOW announce the output and map it. Nothing below this line may
    // fail in a way that withdraws the global (see the note above).
    let global = output.create_global::<TheCore>(display_handle);
    space.map_output(&output, output_location);

    used_crtcs.insert(crtc);
    tracing::info!(connector = ?info.interface(), width = w, height = h, "udev: scanout output up");
    // Advance the running edge past WHATEVER we just placed — a pinned mode-rebuild at
    // its old spot must not be overlapped by a brand-new connector in the same event.
    // A portrait transform swaps the logical footprint's dimensions.
    let logical_w = {
        let px = if transform == smithay::utils::Transform::_90
            || transform == smithay::utils::Transform::_270
            || transform == smithay::utils::Transform::Flipped90
            || transform == smithay::utils::Transform::Flipped270
        {
            h as i32
        } else {
            w as i32
        };
        // The running edge is LOGICAL: a 4K panel at 200% occupies 1920.
        (px as f64 / scale).round() as i32
    };
    *next_x = (*next_x).max(output_location.0.saturating_add(logical_w));
    Some((
        crtc,
        SurfaceData {
            compositor,
            output,
            connector: conn_handle,
            pending: false,
            flip_queued_at: None,
            flip_queued_usec: 0,
            flip_queued_wall: None,
            shown_since: None,
            frame_gen: 0,
            watchdog: None,
            watchdog_streak: 0,
            blur_lost_flips: 0,
            vblank_streak: 0,
            vblankless: false,
            synthetic_flips: 0,
            last_planes: None,
            blur_flip: None,
            global,
        },
    ))
}

/// Run `f` with the renderer + [`Output`] of the GPU driving the output the capture
/// targets (the screenshot/screencopy hooks). Checks the renderer out like
/// [`render_surface`] and always puts it back. `None` when no GPU/output is up yet.
///
/// `region` arrives in GLOBAL space coordinates (what the bus/screencopy callers
/// pass); the capture renderers expect output-LOCAL coordinates, so this resolves the
/// containing output (falling back to the first) and translates the region across.
pub(crate) fn capture_with<T>(
    state: &mut TheCore,
    region: Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>>,
    want: Option<&str>,
    f: impl FnOnce(
        &mut TheCore,
        &mut GlesRenderer,
        &Output,
        Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>>,
    ) -> T,
) -> Option<T> {
    let (output, local_region) = {
        let outputs: Vec<(
            Output,
            smithay::utils::Rectangle<i32, smithay::utils::Logical>,
        )> = state
            .space
            .outputs()
            .filter_map(|o| state.space.output_geometry(o).map(|g| (o.clone(), g)))
            .collect();
        let pick = |region: smithay::utils::Rectangle<i32, smithay::utils::Logical>| {
            let center = region.loc
                + smithay::utils::Point::<i32, smithay::utils::Logical>::from((
                    region.size.w / 2,
                    region.size.h / 2,
                ));
            outputs
                .iter()
                .find(|(_, geo)| geo.contains(center))
                .or_else(|| outputs.first())
        };
        // A full-screen shot with no region used to take `outputs.first()`, which is
        // whichever output happens to be first in the space — on a multi-head desk
        // that is nearly never the screen the user is looking at (triple-head report:
        // a full-screen capture returned the left portrait monitor). Prefer the output
        // under the POINTER, then the configured primary, then first.
        let pointer_output = state
            .seat
            .get_pointer()
            .map(|p| p.current_location())
            .and_then(|loc| {
                let p = smithay::utils::Point::<i32, smithay::utils::Logical>::from((
                    loc.x as i32,
                    loc.y as i32,
                ));
                outputs.iter().find(|(_, geo)| geo.contains(p))
            });
        let primary = state
            .primary_output()
            .and_then(|po| outputs.iter().find(|(o, _)| o == &po));
        // An explicitly NAMED screen wins over every heuristic. A caller that says
        // DP-2 means DP-2, even when the pointer is elsewhere — which it always is,
        // because the screenshot tool holds the pointer while you use it.
        let named = want.and_then(|w| outputs.iter().find(|(o, _)| o.name() == w));
        if want.is_some() && named.is_none() {
            tracing::warn!(output = ?want, "capture: no such output; nothing captured");
            return None;
        }
        let (output, geo) = match (named, &region) {
            (Some(hit), _) => hit,
            (None, Some(r)) => pick(*r)?,
            (None, None) => pointer_output.or(primary).or_else(|| outputs.first())?,
        };
        let local = region.map(|mut r| {
            r.loc -= geo.loc;
            r
        });
        (output.clone(), local)
    };
    let node = {
        let udev = state.udev.as_ref()?;
        udev.backends.iter().find_map(|(node, backend)| {
            backend
                .surfaces
                .values()
                .any(|surface| surface.output == output)
                .then_some(*node)
        })?
    };
    let backend = state.udev.as_mut()?.backends.get_mut(&node)?;
    if backend.loss.as_ref().is_some_and(|loss| loss.rebuild_due) {
        tracing::warn!("capture: the GPU context is lost; nothing captured");
        return None;
    }
    let probe = backend.gpu.probe();
    let mut renderer = backend.renderer.take()?;
    let out = f(state, &mut renderer, &output, local_region);
    // The capture may be the first GPU work since the loss, on an idle screen.
    let lost = probe.lost(&mut renderer);
    if let Some(backend) = state
        .udev
        .as_mut()
        .and_then(|udev| udev.backends.get_mut(&node))
    {
        backend.renderer = Some(renderer);
    }
    if let Some(cause) = lost {
        tracing::warn!("capture: the GPU context was lost during the capture; nothing captured");
        gpu_lost(state, node, cause);
        return None;
    }
    Some(out)
}

/// The content of each non-cursor plane in one DRM frame: the primary plane's
/// damage commit when it was rendered into (no element id, no geometry), else the
/// scanned-out element's id, commit and place, then each overlay plane's element.
/// Commits only move forward, so two frames with equal lists and the same output
/// transform show the same content outside the cursor plane. The transform is there
/// for a scanned-out element: a 180° turn changes neither its commit nor its place.
#[derive(Debug, PartialEq)]
pub struct PlaneCommits {
    transform: smithay::utils::Transform,
    planes: Vec<(
        Option<smithay::backend::renderer::element::Id>,
        smithay::backend::renderer::utils::CommitCounter,
        smithay::utils::Rectangle<i32, smithay::utils::Physical>,
    )>,
}

fn plane_commits<B, F, E>(
    frame: &smithay::backend::drm::compositor::RenderFrameResult<'_, B, F, E>,
    transform: smithay::utils::Transform,
) -> PlaneCommits
where
    B: smithay::backend::allocator::Buffer,
    F: smithay::backend::drm::Framebuffer,
    E: smithay::backend::renderer::element::Element,
{
    use smithay::backend::drm::compositor::PrimaryPlaneElement;
    // A moved element keeps its commit; its geometry tells the frames apart. Scale 1
    // is enough for that, the planes hold physical positions already.
    let one = smithay::utils::Scale::from(1.0);
    let element = |e: &E| (Some(e.id().clone()), e.current_commit(), e.geometry(one));
    let primary = match &frame.primary_element {
        PrimaryPlaneElement::Swapchain(e) => (None, e.damage.current_commit(), Default::default()),
        PrimaryPlaneElement::Element(e) => element(e),
    };
    let planes = std::iter::once(primary)
        .chain(frame.overlay_elements.iter().map(|e| element(e)))
        .collect();
    PlaneCommits { transform, planes }
}

/// Did a non-empty DRM frame change what an offscreen capture without the cursor
/// shows? Not if no plane but the cursor plane changed since the last one.
fn frame_changes_content(now: &PlaneCommits, last: Option<&PlaneCommits>) -> bool {
    last != Some(now)
}

/// Render every surface that has pending damage and isn't mid-flip. Scheduled by
/// [`TheCore::queue_redraw`] on the next tick (so it never runs synchronously inside a
/// client commit).
pub(crate) fn render(state: &mut TheCore) {
    // Per-frame Space housekeeping (matches the winit path): send wl_output.enter/leave
    // by overlap, drop dead elements, and reap dismissed popups. Without this, clients
    // never learn which output they're on (default to scale 1) and closed windows linger.
    state.space.refresh();
    state.popups.cleanup();
    // A recovering GPU whose waiting screens were unplugged has nothing left
    // to present: end its loss before anything reads it.
    if let Some(udev) = state.udev.as_mut() {
        for backend in udev.backends.values_mut() {
            settle_loss(backend, &state.loop_handle);
        }
    }

    let targets: Vec<(DrmNode, crtc::Handle)> = {
        let Some(udev) = state.udev.as_ref() else {
            return;
        };
        // VT switched away (session paused): every submit is rejected with "Device
        // is currently paused" — don't spam a failed render per redraw request for
        // as long as the greeter/other-VT holds the seat (observed: hours of 2 Hz
        // warn lines). ActivateSession repaints when the VT comes back.
        if !udev.session.is_active() {
            return;
        }
        udev.backends
            .iter()
            .flat_map(|(node, b)| b.surfaces.keys().map(move |crtc| (*node, *crtc)))
            .collect()
    };
    // A layout glide (Smeary) moves windows each frame: arrange once, before any
    // screen is painted, so every CRTC draws the same positions and the work is not
    // repeated per screen.
    if state.layout_anim_active() {
        state.arrange_all();
    }
    for (node, crtc) in targets {
        render_surface(state, node, crtc);
    }
}

/// Render a single surface: check out the renderer (so the rest of `state` stays
/// reachable while compositing), gather the output's elements, draw a frame, and (if
/// anything changed) queue the page-flip + send frame callbacks so clients keep
/// animating. The renderer is ALWAYS put back before returning.
fn render_surface(state: &mut TheCore, node: DrmNode, crtc: crtc::Handle) {
    let (mut renderer, output) = {
        let Some(udev) = state.udev.as_mut() else {
            return;
        };
        let Some(backend) = udev.backends.get_mut(&node) else {
            return;
        };
        if backend.loss.as_ref().is_some_and(|loss| loss.rebuild_due) {
            return; // context lost: the screen keeps its last frame until the rebuild
        }
        let Some(surface) = backend.surfaces.get_mut(&crtc) else {
            return;
        };
        if surface.pending {
            return; // a flip is in flight; the vblank will re-render
        }
        let Some(renderer) = backend.renderer.take() else {
            tracing::warn!("udev: renderer checked out (re-entrant render?); skipping frame");
            return;
        };
        (renderer, surface.output.clone())
    };
    paint_surface(state, &mut renderer, node, crtc, &output);
    // Restore unconditionally — even if the GPU was hot-removed mid-frame (then the
    // renderer dies with its backend, which is the correct lifecycle anyway).
    if let Some(backend) = state
        .udev
        .as_mut()
        .and_then(|udev| udev.backends.get_mut(&node))
    {
        backend.renderer = Some(renderer);
    }
}

/// The actual frame work for [`render_surface`], free to early-return: the caller
/// restores the checked-out renderer no matter how we leave.
fn paint_surface(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    node: DrmNode,
    crtc: crtc::Handle,
    output: &Output,
) {
    let now = state.start_time.elapsed();
    let frame_started = std::time::Instant::now();

    // Mirroring: when this output is configured as a mirror, compose the SOURCE
    // output's scene instead of our own slice of the space (then scale it to fit
    // this CRTC below). A vanished source (unplugged mid-frame) degrades to the
    // normal extend path.
    let mirror_src: Option<Output> = state
        .displays
        .mirror_source(&output.name())
        .and_then(|src| state.space.outputs().find(|o| &o.name() == src).cloned());
    let view_output = mirror_src.as_ref().unwrap_or(output);

    // The cursor is front-most: client surface when one is set, the embedded arrow for
    // named cursors, nothing when hidden — and only on the output the pointer is on
    // (for a mirror: the output the SOURCE scene is on, so the cursor mirrors too).
    let pointer_location = state
        .seat
        .get_pointer()
        .map(|p| p.current_location())
        .unwrap_or_default();
    let output_geo = state.space.output_geometry(view_output).unwrap_or_default();
    // A client-owned cursor surface animates via wl_surface.frame callbacks — it needs
    // `done` events like any other surface, or an animated cursor freezes on frame 1.
    // Only from the output the pointer is actually ON (mirroring cursor_elements):
    // callbacks from the other output would pace the client at the wrong vblank and
    // accumulate phantom damage.
    let cursor_surface = match &state.cursor_status {
        smithay::input::pointer::CursorImageStatus::Surface(s)
            if output_geo.to_f64().contains(pointer_location) =>
        {
            Some(s.clone())
        }
        _ => None,
    };
    // All elements are composed in the VIEW output's coordinate space (for a
    // mirror: the source's), at ITS scale; the mirror wrapper below rescales
    // the finished scene into this CRTC's physical frame.
    let view_scale = view_output.current_scale().fractional_scale();
    let mut elements: Vec<UdevOutputElements> = crate::cursor::cursor_elements(
        renderer,
        &state.cursor_status,
        &mut state.cursor_fallback,
        &mut state.cursor_shapes,
        pointer_location,
        output_geo,
        view_scale,
    )
    .into_iter()
    .map(Into::into)
    .collect();
    // The system modal sits directly under the cursor, above everything else.
    elements.extend(
        crate::overview::modal_elements(state, renderer, view_output)
            .into_iter()
            .map(|e| UdevOutputElements::Scene(crate::scene::SceneElement::Surface(e))),
    );

    state.ws_slide_tick();
    crate::barhide::track_pointer(state);
    crate::backdrop::snapshot_tick(state, renderer, view_output);
    if state.overview_render_active() || state.ws_slide_active_for(view_output) {
        // Overview mode: the scene is recomposed (backdrop, the shrunken rounded tile,
        // the workspace strip, the bar on top) — same builder as the winit path. The
        // 1:1 overlays (drop pill, tab chrome) belong to the normal scene and are
        // skipped with it.
        let view_output = mirror_src.as_ref().unwrap_or(output);
        // Exit fade over the overview (chrome_elements — which carries it on the
        // normal path — is skipped in this branch).
        if let Some(alpha) = state.shutdown_fade_alpha() {
            let geo = state.space.output_geometry(view_output).unwrap_or_default();
            // Alpha in the buffer color: full damage per fade frame (see
            // overlay.rs for the dirty-rect story).
            state
                .shutdown_fade_buffer
                .update(geo.size, [0.0, 0.0, 0.0, alpha]);
            elements.push(
                crate::overview::OverviewElement::Chrome(
                    smithay::backend::renderer::element::solid::SolidColorRenderElement::from_buffer(
                        &state.shutdown_fade_buffer,
                        (0, 0),
                        view_scale,
                        1.0,
                        smithay::backend::renderer::element::Kind::Unspecified,
                    ),
                )
                .into(),
            );
        }
        if state.overview_render_active() {
            elements.extend(
                crate::overview::overview_elements(state, renderer, view_output, false)
                    .into_iter()
                    .map(Into::into),
            );
        } else {
            // Workspace-switch slide: the workspaces on screen glide over a
            // static wallpaper.
            elements.extend(
                crate::overview::slide_elements(state, renderer, view_output)
                    .into_iter()
                    .map(Into::into),
            );
        }
    } else {
        // The 1:1 scene + the shell chrome on top (drop pill, tab strips + labels,
        // constraint tints) — the shared builder from the winit path. Chrome comes in
        // GLOBAL space coordinates; relocate it into this output's local frame (the
        // DrmCompositor culls what lands outside, so multi-monitor each CRTC shows
        // only its own slice).
        // Relocate offsets are PHYSICAL: scale the logical output origin.
        let shift = (
            (-output_geo.loc.x as f64 * view_scale).round() as i32,
            (-output_geo.loc.y as f64 * view_scale).round() as i32,
        );
        elements.extend(
            crate::overlay::chrome_elements(state, renderer, view_scale)
                .into_iter()
                .map(|e| {
                    smithay::backend::renderer::element::utils::RelocateRenderElement::from_element(
                        e,
                        shift,
                        smithay::backend::renderer::element::utils::Relocate::Relative,
                    )
                })
                .map(Into::into),
        );
        // The 1:1 scene: layers and windows as space_render_elements ordered them,
        // with rounded corners and the window animations (crate::scene).
        elements.extend(
            crate::scene::scene_elements(state, renderer, mirror_src.as_ref().unwrap_or(output), mirror_src.is_none())
                .into_iter()
                .map(Into::into),
        );
    }

    // Blur behind the shell's surfaces, before anything that is not part of the
    // picture (the vmwgfx damage filler below) joins the list.
    let blur_work = crate::blur::apply(
        state,
        renderer,
        output,
        mirror_src.as_ref().unwrap_or(output),
        &mut elements,
        crate::blur::Pass::Live,
        |b| UdevOutputElements::Scene(crate::scene::SceneElement::Blur(b)),
    );

    // vmwgfx ONLY: force FULL-FRAME damage. VirtualBox's emulated VMSVGA
    // wedges the whole display engine on partial-damage uploads (kernel spams
    // `vmwgfx ... Failed to open channel`, the screen dies with black squares
    // around the cursor first) — so a transparent full-screen solid rides at
    // the BOTTOM of every frame, its buffer updated per frame so its damage
    // commit bumps and the tracker reports the whole output dirty. Scoped to
    // vmwgfx, NOT all virtual GPUs: vboxvideo/virtio handle partial updates
    // fine, and full-frame flooding them makes the host-side upload fall
    // visibly behind (fps counter high, screen updating in chunks).
    if state.vmwgfx {
        state
            .damage_all_buffer
            .update(output_geo.size, [0.0, 0.0, 0.0, 0.0]);
        elements.push(
            crate::overview::OverviewElement::Chrome(
                smithay::backend::renderer::element::solid::SolidColorRenderElement::from_buffer(
                    &state.damage_all_buffer,
                    (0, 0),
                    view_scale,
                    1.0,
                    smithay::backend::renderer::element::Kind::Unspecified,
                ),
            )
            .into(),
        );
    }

    // Mirror presentation: the composed source scene is in SOURCE-local
    // coordinates; scale it uniformly to fit this CRTC and center it
    // (letterboxing the rest — the clear color shows through). An exact-fit
    // mirror (same resolution) skips the wrapper entirely.
    // The hotplug pulse rides the same wrapper: the whole composed frame, scaled
    // around its centre, the clear colour showing around it. Combined with the
    // mirror fit when this CRTC mirrors another.
    let pulse = state.hotplug_pulse_scale();
    let frame_elements: Vec<
        MirrorFrameElements,
    > = if mirror_src.is_some() || pulse.is_some() {
        // PHYSICAL sizes on both sides: the composed source scene is in
        // source-physical pixels (logical × source scale) and this CRTC's frame
        // is dest-physical (logical × dest scale) — comparing logical sizes
        // would mis-fit as soon as either side has a non-1 scale.
        let dst_scale = output.current_scale().fractional_scale();
        let src_size = output_geo.size;
        let dst_size = state
            .space
            .output_geometry(output)
            .map(|g| g.size)
            .unwrap_or(src_size);
        let (sw, sh) = (
            (src_size.w.max(1) as f64) * view_scale,
            (src_size.h.max(1) as f64) * view_scale,
        );
        let (tw, th) = (
            (dst_size.w.max(1) as f64) * dst_scale,
            (dst_size.h.max(1) as f64) * dst_scale,
        );
        let scale = (tw / sw).min(th / sh) * pulse.unwrap_or(1.0);
        let off_x = ((tw - sw * scale) / 2.0).round() as i32;
        let off_y = ((th - sh * scale) / 2.0).round() as i32;
        if (scale - 1.0).abs() < f64::EPSILON && off_x == 0 && off_y == 0 {
            elements
                .into_iter()
                .map(MirrorFrameElements::Direct)
                .collect()
        } else {
            // The cursor scales WITH the scene, pulse and mirror alike. Hit testing
            // stays in unscaled logical space, so what is under the physical pointer
            // is the same surface the drawn cursor sits on when both are scaled
            // together; an unscaled cursor would drift off it for the length of the
            // pulse and a click would land beside what it showed (review). The cost
            // is cosmetic: the cursor image shifts toward the centre by up to 14% of
            // the screen for 1.2 s, and comes back.
            elements
                .into_iter()
                .map(|e| {
                    let scaled =
                        smithay::backend::renderer::element::utils::RescaleRenderElement::from_element(
                            e,
                            (0, 0).into(),
                            scale,
                        );
                    MirrorFrameElements::Scaled(
                        smithay::backend::renderer::element::utils::RelocateRenderElement::from_element(
                            scaled,
                            (off_x, off_y),
                            smithay::backend::renderer::element::utils::Relocate::Relative,
                        ),
                    )
                })
                .collect()
        }
    } else {
        elements
            .into_iter()
            .map(MirrorFrameElements::Direct)
            .collect()
    };

    let state_virtual_gpu = state.virtual_gpu;
    let probe;
    let frame = {
        let Some(udev) = state.udev.as_mut() else {
            return;
        };
        let Some(backend) = udev.backends.get_mut(&node) else {
            return;
        };
        probe = backend.gpu.probe();
        let Some(surface) = backend.surfaces.get_mut(&crtc) else {
            return;
        };
        surface.compositor.render_frame::<GlesRenderer, _>(
            renderer,
            &frame_elements,
            [0.1, 0.1, 0.1, 1.0],
            // Virtual GPUs: no plane offloads — vmwgfx's cursor/overlay planes
            // are unreliable (black-square cursor artifacts); GL-compose
            // everything into the primary framebuffer instead.
            // ...and during the hotplug pulse: a scaled cursor element would ask
            // the hardware cursor plane to scale, which many drivers refuse, and
            // the fallback to GL every frame jitters (review). Compose it all.
            if state_virtual_gpu || pulse.is_some() {
                FrameFlags::empty()
            } else {
                FrameFlags::DEFAULT
            },
        )
    };
    // A rejected submission marks a robust context lost instead of aborting.
    // Check before the flip: a frame drawn on a lost context is garbage, and the
    // screen should keep showing the last good one.
    if let Some(cause) = probe.lost(renderer) {
        drop(frame);
        gpu_lost(state, node, cause);
        return;
    }
    let frame = match frame {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = %e, "udev: render_frame failed");
            retry_recovery(state, node);
            return;
        }
    };
    // Fence-less drivers (vmwgfx, vboxvideo — our VM targets) can't attach a
    // GPU fence to the flip, so we MUST block until the GL render finishes
    // before queueing the page flip; otherwise the scanout races a
    // half-composited buffer (the chunked/black-square artifacts). Smithay's
    // own DRM output path does exactly this wait.
    if frame.needs_sync() {
        if let smithay::backend::drm::compositor::PrimaryPlaneElement::Swapchain(e) =
            &frame.primary_element
        {
            let waited = e.sync.wait();
            // The reset can land while the GPU finishes this frame: check
            // again, and never flip a frame whose wait failed.
            if let Some(cause) = probe.lost(renderer) {
                drop(frame);
                gpu_lost(state, node, cause);
                return;
            }
            if let Err(e) = waited {
                tracing::warn!(error = ?e, "udev: waiting for the frame failed; not flipping it");
                drop(frame);
                retry_recovery(state, node);
                return;
            }
        }
    }
    let frame_is_empty = frame.is_empty;
    let planes = (!frame_is_empty).then(|| plane_commits(&frame, output.current_transform()));
    drop(frame); // release the &compositor borrow before re-borrowing state.udev below
    if let Some(planes) = planes {
        let changed = match state
            .udev
            .as_mut()
            .and_then(|u| u.backends.get_mut(&node))
            .and_then(|b| b.surfaces.get_mut(&crtc))
        {
            Some(s) => {
                let changed = frame_changes_content(&planes, s.last_planes.as_ref());
                s.last_planes = Some(planes);
                changed
            }
            None => true,
        };
        // Wakes copy_with_damage requests held for this output (a timer serves
        // them; the renderer is checked out right now). A frame that only moved the
        // hardware cursor wakes nothing here: captures without the cursor would
        // rebuild the scene to find no damage, and `screencopy_cursor_moved` already
        // wakes the ones that draw it.
        if changed {
            state.screencopy_output_damaged(output);
        }
    }
    // `throttle` is inert here (the scanout closure always matches) — just future-proofing; the
    // real anti-spin is the vblank-gated queue_frame loop below.
    let throttle = Some(Duration::from_millis(16));
    let space = &state.space;

    let mut guard_stepped = false;
    let mut skipped_blur = false;
    if frame_is_empty {
        // Nothing changed since the frame on screen, which a direct-scanout
        // client buffer may show, so this screen is not stale.
        if let Some(backend) = state.udev.as_mut().and_then(|u| u.backends.get_mut(&node)) {
            mark_presented(backend, crtc, Some(std::time::Instant::now()), &state.loop_handle);
        }
        state.perf.record_skip();
        // Nothing to flip, but blur work may still have run: it counts, by its
        // sync point when the chain ran, else by its compose time (below,
        // once the frame callbacks are out).
        skipped_blur = blur_work.is_some();
        // A skip changes the published stats too (winit publishes after either
        // outcome); a screen that stays damage-free would otherwise never report its skips.
        if let Some(json) = state.perf.stats_json_if_stale() {
            state.shared.set_stats_json(json);
        }
        // Damage-less commit: no flip to queue, but STILL answer committed clients — else a
        // live bar anchor edit (an anchor change that doesn't repaint) never re-commits and
        // GTK4's frame clock stays frozen until an input event. A `wl_surface.frame` callback
        // means "now is a good time to draw", NOT "your pixels changed".
        for window in space.elements() {
            if crate::layout::is_covered(window) {
                continue; // under a stack's active tab: nothing to draw for
            }
            window.send_frame(output, now, throttle, |_, _| Some(output.clone()));
        }
        for layer in layer_map_for_output(output).layers() {
            layer.send_frame(output, now, throttle, |_, _| Some(output.clone()));
        }
        if let Some(cursor) = &cursor_surface {
            smithay::desktop::utils::send_frames_surface_tree(
                cursor,
                output,
                now,
                throttle,
                |_, _| Some(output.clone()),
            );
        }
    } else {
        // Some(self-paced) once the flip is queued.
        let queued = {
            let Some(udev) = state.udev.as_mut() else {
                return;
            };
            let Some(backend) = udev.backends.get_mut(&node) else {
                return;
            };
            let Some(surface) = backend.surfaces.get_mut(&crtc) else {
                return;
            };
            let queue_usec = monotonic_usec();
            let queue_wall = std::time::SystemTime::now();
            match surface.compositor.queue_frame(()) {
                Ok(()) => {
                    surface.pending = true;
                    surface.flip_queued_at = Some(std::time::Instant::now());
                    surface.flip_queued_usec = queue_usec;
                    surface.flip_queued_wall = Some(queue_wall);
                    surface.frame_gen += 1;
                    surface.blur_flip = blur_work
                        .filter(|_| !surface.vblankless)
                        .map(|work| (frame_started, frame_started.elapsed(), work));
                    let vblankless = surface.vblankless;
                    Some(vblankless)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "udev: queue_frame failed");
                    None
                }
            }
        };
        let Some(self_paced) = queued else {
            retry_recovery(state, node);
            return;
        };
        state.perf.record_frame(frame_started.elapsed());
        // A self-paced surface gets no real flip events to time; its compose time
        // is all the blur's frame-time guard can go by. The others are timed at
        // their flip (see `on_vblank`).
        if self_paced {
            guard_stepped = state.blur.note_frame(&crate::blur::output_key(output), frame_started.elapsed(), blur_work);
        }
        if let Some(json) = state.perf.stats_json_if_stale() {
            state.shared.set_stats_json(json);
        }
        // Lost-vblank watchdog: if the flip-complete event never arrives (driver bug,
        // wedged CRTC — seen on VirtualBox), `pending` would stay set and freeze this
        // surface forever. Re-arm per queued flip (frame_gen): the timer only acts if
        // THAT flip is still the one outstanding ~10 frames later.
        let (gen, prev_watchdog, vblankless) = {
            let Some(udev) = state.udev.as_mut() else {
                return;
            };
            let Some(backend) = udev.backends.get_mut(&node) else {
                return;
            };
            let Some(surface) = backend.surfaces.get_mut(&crtc) else {
                return;
            };
            (
                surface.frame_gen,
                surface.watchdog.take(),
                surface.vblankless,
            )
        };
        // Re-arming: the previous flip's timer is stale now — cancel it so continuous
        // rendering keeps exactly one watchdog source alive per surface.
        if let Some(token) = prev_watchdog {
            state.loop_handle.remove(token);
        }
        {
            // Vblank-less surfaces self-pace at ~60 fps: the timer IS the frame
            // clock, not a last-resort recovery.
            let timer = smithay::reexports::calloop::timer::Timer::from_duration(
                Duration::from_millis(if vblankless { 16 } else { 170 }),
            );
            let registered = state.loop_handle.insert_source(timer, move |_, _, data| {
                // A blur frame whose flip the watchdog gives up on still counts
                // for the blur's frame-time guard, with the time so far.
                let mut blur_sample: Option<(String, Duration, crate::blur::Work)> = None;
                let mut blur_overloaded: Option<String> = None;
                let force = {
                    let Some(udev) = data.state.udev.as_mut() else {
                        return smithay::reexports::calloop::timer::TimeoutAction::Drop;
                    };
                    let Some(backend) = udev.backends.get_mut(&node) else {
                        return smithay::reexports::calloop::timer::TimeoutAction::Drop;
                    };
                    // Per card: a virtual one next to a real GPU loses its
                    // flips by design, and that says nothing about blur.
                    let virtual_gpu = backend.virtual_gpu;
                    let Some(surface) = backend.surfaces.get_mut(&crtc) else {
                        return smithay::reexports::calloop::timer::TimeoutAction::Drop;
                    };
                    if surface.frame_gen == gen {
                        // A gen match means this firing timer IS the stored watchdog
                        // (a newer flip would have cancelled it when re-arming). Its
                        // token is spent once we return Drop — forget it so a later
                        // re-arm doesn't remove() a dead token.
                        surface.watchdog = None;
                    }
                    if surface.pending && surface.frame_gen == gen {
                        if surface.vblankless {
                            // Synthetic flip completion: the flip itself succeeds
                            // on this hardware, only its event never arrives. No
                            // reset_state (the CRTC isn't wedged) and no warn spam
                            // — this fires once per frame by design.
                            match surface.compositor.frame_submitted() {
                                Ok(_) => {
                                    surface.synthetic_flips =
                                        surface.synthetic_flips.saturating_add(1);
                                }
                                Err(e) => {
                                    // The submit bookkeeping failed — recover like a
                                    // lost vblank (reset + drain) instead of rendering
                                    // into a compositor that will refuse queue_frame.
                                    tracing::warn!(error = %e, "udev: synthetic frame_submitted failed — resetting flip state");
                                    if let Err(e) = surface.compositor.reset_state() {
                                        tracing::warn!(error = %e, "udev: reset_state failed");
                                    }
                                    let _ = surface.compositor.frame_submitted();
                                    surface.synthetic_flips = 0;
                                }
                            }
                            surface.pending = false;
                            surface.blur_flip = None; // Not a real flip: nothing for the blur guard to time.
                            surface.vblank_streak = 0; // the real event didn't come
                            let shown = surface.flip_queued_at;
                            mark_presented(backend, crtc, shown, &data.state.loop_handle);
                        } else {
                            surface.watchdog_streak += 1;
                            if surface.blur_flip.is_some() {
                                surface.blur_lost_flips += 1;
                            }
                            if surface.watchdog_streak >= VBLANKLESS_AFTER {
                                surface.vblankless = true;
                                // Self-paced frames time only the CPU from here
                                // on; flips lost while drawing blur on a real GPU,
                                // any of them, are the last sign of an overloaded one.
                                if crate::blur::lost_flips_mean_slow_blur(surface.blur_lost_flips, VBLANKLESS_AFTER, virtual_gpu) {
                                    blur_overloaded = Some(crate::blur::output_key(&surface.output));
                                }
                                tracing::info!(
                                    ?node, ?crtc,
                                    "udev: flip events never arrive (VM?) — switching to vblank-less pacing (~60 fps timer)"
                                );
                            }
                            tracing::warn!(?node, ?crtc, gen, "udev: vblank watchdog fired — resetting flip state");
                            if let Err(e) = surface.compositor.reset_state() {
                                tracing::warn!(error = %e, "udev: watchdog reset_state failed");
                            }
                            // Drain smithay's internal pending_frame: the lost vblank
                            // means frame_submitted() never ran for it, and queue_frame
                            // refuses to submit while one is set — without the drain
                            // every retry just re-queues forever (same pattern as the
                            // VT-resume path).
                            let _ = surface.compositor.frame_submitted();
                            surface.pending = false;
                            let refresh = surface.output.current_mode().map_or(60_000, |m| m.refresh);
                            blur_sample =
                                crate::blur::flip_sample(surface.blur_flip.take(), std::time::Instant::now(), refresh)
                                    .map(|(cost, work)| (crate::blur::output_key(&surface.output), cost, work));
                            surface.synthetic_flips = 0; // reset flips never get real events
                        }
                        true
                    } else {
                        false
                    }
                };
                let mut stepped = false;
                if let Some((name, cost, work)) = blur_sample {
                    stepped = data.state.blur.note_frame(&name, cost, Some(work));
                }
                if let Some(name) = blur_overloaded {
                    // The same lost flip already stepped the guard down: hold it
                    // there, without a second step.
                    data.state.blur.flips_lost(&name, !stepped);
                }
                if force {
                    crate::udev::render(&mut data.state);
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            });
            match registered {
                Ok(token) => {
                    if let Some(surface) = state
                        .udev
                        .as_mut()
                        .and_then(|udev| udev.backends.get_mut(&node))
                        .and_then(|backend| backend.surfaces.get_mut(&crtc))
                    {
                        surface.watchdog = Some(token);
                    }
                }
                // The watchdog is the only automatic recovery from a lost flip; if it
                // can't be armed, a wedged CRTC will freeze this surface until the next
                // damage — say so instead of failing silently.
                Err(e) => {
                    tracing::warn!(error = %e, ?node, ?crtc, "udev: failed to arm vblank watchdog — a lost flip won't auto-recover");
                }
            }
        }
        // Damaged frame: answer clients after the flip is queued, so a damaged frame
        // sends exactly one callback (no double-send).
        for window in space.elements() {
            if crate::layout::is_covered(window) {
                continue; // under a stack's active tab: nothing to draw for
            }
            window.send_frame(output, now, throttle, |_, _| Some(output.clone()));
        }
        for layer in layer_map_for_output(output).layers() {
            layer.send_frame(output, now, throttle, |_, _| Some(output.clone()));
        }
        if let Some(cursor) = &cursor_surface {
            smithay::desktop::utils::send_frames_surface_tree(
                cursor,
                output,
                now,
                throttle,
                |_, _| Some(output.clone()),
            );
        }
    }
    if skipped_blur {
        guard_stepped |= crate::blur::skipped_frame(state, output, frame_started, blur_work);
    }
    if guard_stepped {
        state.queue_redraw();
    }

    // Animations keep painting until they settle (bounded bursts, not a busy loop):
    // the overview's entry/exit zoom and the drop pill's 120ms appear. Mirrors the
    // winit path's continuation.
    let overlay_anim_active = state.drag_preview_since.is_some_and(|since| {
        state.start_time.elapsed().saturating_sub(since) < Duration::from_millis(120)
    });
    if (overlay_anim_active && state.drag_preview.is_some())
        || state.overview_anim_active()
        || state.ws_slide_anim_active()
        || state.session_anim_active()
        || state.hotplug_pulse_active()
        || state.polish.anim_active(std::time::Instant::now())
        || state.layout_anim_active()
    {
        // The glide's per-frame arrange happens once in `render`, before the
        // screens are painted; here only the next frame is requested.
        state.queue_redraw();
    }
}

/// This GPU's context was found lost: stop drawing on it, so the screen keeps the
/// last good frame, and schedule a rebuild. Also reached when a rebuilt context
/// is lost again because VRAM is still full.
fn gpu_lost(state: &mut TheCore, node: DrmNode, cause: crate::gpureset::LossCause) {
    let Some(backend) = state.udev.as_mut().and_then(|u| u.backends.get_mut(&node)) else {
        return;
    };
    match &backend.loss {
        Some(loss) if loss.rebuild_due => return,
        Some(loss) => {
            if loss.attempts < 5 || loss.attempts % 30 == 0 {
                tracing::warn!(?node, ?cause, attempts = loss.attempts, "gpu: the rebuilt context was lost too");
            }
        }
        None => {
            tracing::error!(
                ?node,
                ?cause,
                "gpu: GL context lost (full VRAM or a GPU reset); holding the last frame and rebuilding"
            );
            // A key held now keeps repeating in its client, which repeats on
            // its own, while rebuilds block this thread and its release waits.
            // start_input_freeze releases held repeating keys now.
            let froze = !backend.surfaces.is_empty();
            if froze {
                state.loop_handle.insert_idle(|data| data.state.start_input_freeze());
            }
            let Some(backend) = state.udev.as_mut().and_then(|u| u.backends.get_mut(&node)) else {
                return;
            };
            backend.loss = Some(GpuLoss {
                cause,
                since: std::time::Instant::now(),
                attempts: 0,
                rebuilt_at: None,
                held_imports: Vec::new(),
                froze,
                robust: backend.gpu.robust(),
                rebuild_due: false,
                hotplug_due: false,
                config_due: false,
                redraw_due: false,
                // The notice says the display froze, so a loss on a GPU
                // without screens neither shows one nor takes the slot from
                // a loss that does.
                notice: (froze && crate::gpureset::notice_allowed(std::time::Instant::now()))
                    .then(|| crate::gpureset::spawn_notice(cause))
                    .flatten(),
            });
        }
    }
    arm_gpu_rebuild(state, node);
}

/// Arm the next rebuild for a lost GPU after the backoff delay.
fn arm_gpu_rebuild(state: &mut TheCore, node: DrmNode) {
    let Some(loss) = state
        .udev
        .as_mut()
        .and_then(|u| u.backends.get_mut(&node))
        .and_then(|b| b.loss.as_mut())
    else {
        return;
    };
    loss.rebuild_due = true;
    let delay = crate::gpureset::backoff(loss.attempts);
    let timer = smithay::reexports::calloop::timer::Timer::from_duration(delay);
    let registered = state.loop_handle.insert_source(timer, move |_, _, data| {
        rebuild_gpu(&mut data.state, node);
        smithay::reexports::calloop::timer::TimeoutAction::Drop
    });
    if let Err(e) = registered {
        // Rebuild on the next idle pass instead. Rendering stays paused until a
        // rebuild succeeds, so a missing timer must not leave it paused for good.
        tracing::warn!(error = %e, ?node, "gpu: could not arm the rebuild timer; rebuilding now");
        state.loop_handle.insert_idle(move |data| rebuild_gpu(&mut data.state, node));
    }
}

/// Replace a lost GPU's renderer with one on a fresh context. The DRM device,
/// outputs and client surfaces stay; only GL state is rebuilt. Every GPU cache
/// in the-core is keyed by the renderer's context id, so they refill on use.
fn rebuild_gpu(state: &mut TheCore, node: DrmNode) {
    let Some(backend) = state.udev.as_mut().and_then(|u| u.backends.get_mut(&node)) else {
        return;
    };
    let Some(loss) = backend.loss.as_mut() else {
        return;
    };
    if !loss.rebuild_due {
        return; // a rebuild already succeeded
    }
    loss.attempts = loss.attempts.saturating_add(1);
    let attempt = loss.attempts;
    let was_robust = loss.robust;
    // A client that exited no longer needs an answer, and its buffers must
    // not stay allocated while the rebuild waits for memory.
    let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut loss.held_imports)
        .into_iter()
        .partition(|(_, notifier)| notifier.client().is_none());
    loss.held_imports = kept;
    for (_, notifier) in gone {
        notifier.failed();
    }
    // Old renderer first, then its context and display, so the-core's own VRAM
    // and the client buffers it imported are free before the new context asks
    // for any. Each fence blur still holds keeps the old display alive too.
    state.blur.drop_gpu_fences();
    let Some(backend) = state.udev.as_mut().and_then(|u| u.backends.get_mut(&node)) else {
        return;
    };
    backend.renderer = None;
    backend.gpu.release();
    let mut replay = (false, false);
    let lost_again;
    let built = crate::gpureset::new_display(backend.drm.device_fd().clone())
        .or_else(|e| {
            tracing::warn!(?node, error = %e, "gpu: no second GBM device on this card; reusing the first");
            crate::gpureset::display_on(backend.gbm.clone())
        })
        .and_then(|display| crate::gpureset::create_renderer(&display, was_robust));
    match built {
        Ok((renderer, mut gpu)) => {
            if backend.fake_failing_rebuilds > 0 {
                gpu.fake_loss();
                backend.fake_failing_rebuilds -= 1;
            }
            backend.gpu = gpu;
            backend.renderer = Some(renderer);
            for surface in backend.surfaces.values_mut() {
                // Buffer age 0: the next frame repaints everything.
                surface.compositor.reset_buffers();
                surface.last_planes = None;
            }
            if let Some(loss) = backend.loss.as_mut() {
                loss.rebuilt_at = Some(std::time::Instant::now());
                loss.rebuild_due = false;
                replay = (std::mem::take(&mut loss.hotplug_due), std::mem::take(&mut loss.config_due));
            }
            tracing::info!(?node, attempt, "gpu: renderer rebuilt; drawing again");
            lost_again = answer_held_imports(backend);
            // No screen to wait for: recovered now.
            if lost_again.is_none() && backend.surfaces.is_empty() {
                if let Some(loss) = backend.loss.take() {
                    gpu_recovered(loss, &state.loop_handle);
                }
            }
        }
        Err(e) => {
            if attempt < 5 || attempt % 30 == 0 {
                tracing::warn!(?node, attempt, error = %e, "gpu: renderer rebuild failed; retrying");
            }
            arm_gpu_rebuild(state, node);
            return;
        }
    }
    // A held import lost the new context: rebuild again, and keep what this
    // rebuild would have replayed for the next one.
    if let Some(cause) = lost_again {
        if let Some(loss) = state.udev.as_mut().and_then(|u| u.backends.get_mut(&node)).and_then(|b| b.loss.as_mut()) {
            loss.hotplug_due |= replay.0;
            loss.config_due |= replay.1;
        }
        gpu_lost(state, node, cause);
        return;
    }
    // A GPU removed while this one was rebuilding found no renderer to hand
    // the dmabuf global to, so new clients would have none. Publish it here.
    if state.dmabuf_global.is_none() {
        use smithay::backend::renderer::ImportDma;
        let found = state.udev.as_mut().and_then(|u| u.backends.get_mut(&node)).and_then(|b| {
            let render_node = b.render_node;
            b.renderer.as_mut().map(|r| (r.dmabuf_formats(), render_node))
        });
        if let Some((formats, render_node)) = found {
            if state.init_dmabuf_global(Some(render_node.dev_id()), formats) {
                state.dmabuf_main_node = Some(node);
                tracing::info!(?node, "gpu: dmabuf global published on the rebuilt GPU");
            }
        }
    }
    // Both repaint.
    if replay.0 {
        device_changed(state, node.dev_id());
    }
    if replay.1 {
        realize_output_config(state);
    }
    render(state);
}

/// Whether every GPU that shows `surface` can draw it. A window drawn before
/// a loss can fail to import into the rebuilt renderer, and Smithay then
/// draws nothing for it, so the thaw checks the surface that is to get
/// keyboard focus (`TheCore::end_input_freeze`). Only GPUs with one of the
/// surface's screens count: on a desktop with several, a buffer only
/// another GPU reads says nothing. A surface on no known screen passes.
pub(crate) fn surface_drawable(
    state: &mut TheCore,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> bool {
    let screens = surface_screens(state, surface);
    let Some(udev) = state.udev.as_mut() else {
        return true;
    };
    let mut lost = None;
    let mut drawable = true;
    for (node, backend) in udev.backends.iter_mut() {
        if !backend.surfaces.values().any(|s| screens.contains(&s.output)) {
            continue;
        }
        let probe = backend.gpu.probe();
        let Some(renderer) = backend.renderer.as_mut() else {
            continue;
        };
        if smithay::backend::renderer::utils::import_surface_tree(renderer, surface).is_ok() {
            continue;
        }
        // The import itself can lose the new context, say with VRAM still
        // full. No frame may follow to notice, so start the next rebuild
        // now. That freezes input again, which the caller checks.
        if let Some(cause) = probe.lost(renderer) {
            lost = Some((*node, cause));
            break;
        }
        tracing::warn!(?node, "gpu: the focused window does not import into the rebuilt renderer; dropping keyboard focus");
        drawable = false;
        break;
    }
    if let Some((node, cause)) = lost {
        gpu_lost(state, node, cause);
    }
    drawable
}

/// The screens a toplevel or layer surface shows on, as of the last space
/// refresh. Empty for any other surface.
fn surface_screens(
    state: &TheCore,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Vec<Output> {
    if let Some(window) = state
        .space
        .elements()
        .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
    {
        return state.space.outputs_for_element(window);
    }
    state
        .space
        .outputs()
        .filter(|o| {
            smithay::desktop::layer_map_for_output(o)
                .layer_for_surface(surface, smithay::desktop::WindowSurfaceType::TOPLEVEL)
                .is_some()
        })
        .cloned()
        .collect()
}

/// Client dmabuf imports held while their GPU rebuilds, per GPU at most, by
/// count and by approximate size. A held import keeps its memory allocated,
/// and that memory may be what the rebuild is waiting for.
const MAX_HELD_IMPORTS: usize = 64;
const MAX_HELD_IMPORT_BYTES: u64 = 128 << 20;

/// What holding a dmabuf keeps allocated. The image can be a small view
/// into a much larger allocation, so this is the size of each distinct
/// buffer behind the planes, which the kernel reports through
/// lseek(SEEK_END) as Mesa reads it, and at least 4 bytes a pixel. A plane
/// whose size the kernel does not report counts as too big to hold.
fn dmabuf_bytes(dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf) -> u64 {
    use smithay::backend::allocator::Buffer;
    use std::os::fd::AsRawFd;
    let size = dmabuf.size();
    let view = (size.w.max(0) as u64) * (size.h.max(0) as u64) * 4;
    let mut seen = Vec::new();
    let mut backing = 0u64;
    for fd in dmabuf.handles() {
        let raw = fd.as_raw_fd();
        // SAFETY: `raw` is a live fd borrowed from the dmabuf, and fstat only
        // writes into `st`.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(raw, &mut st) } != 0 {
            return u64::MAX;
        }
        // Planes often share one buffer through separate fds.
        if seen.contains(&(st.st_dev, st.st_ino)) {
            continue;
        }
        seen.push((st.st_dev, st.st_ino));
        // SAFETY: as above. A dmabuf's file offset is not used for anything
        // else, and it goes back to 0 afterwards.
        let end = unsafe { libc::lseek(raw, 0, libc::SEEK_END) };
        unsafe { libc::lseek(raw, 0, libc::SEEK_SET) };
        if end < 0 {
            return u64::MAX;
        }
        backing = backing.saturating_add(end as u64);
    }
    view.max(backing)
}

/// Test-import a client dmabuf into the GPU that created the dmabuf global
/// (the primary, or any live one after a hot-remove), and answer the client.
/// A failed import means the client falls back, and for `create_immed` the
/// client is killed. While that GPU's context is lost there is nothing to
/// test against, and accepting untested would let a bad buffer map as an
/// invisible window, so the answer waits for the rebuild (`answer_held_imports`).
pub(crate) fn import_dmabuf(
    state: &mut TheCore,
    dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
    notifier: smithay::wayland::dmabuf::ImportNotifier,
) {
    use smithay::backend::renderer::ImportDma;
    let main = state.dmabuf_main_node;
    let Some(udev) = state.udev.as_mut() else {
        notifier.failed();
        return;
    };
    let Some(node) = main
        .filter(|node| udev.backends.contains_key(node))
        .or_else(|| udev.backends.keys().next().copied())
    else {
        notifier.failed();
        return;
    };
    let Some(backend) = udev.backends.get_mut(&node) else {
        notifier.failed();
        return;
    };
    if backend.loss.as_ref().is_some_and(|loss| loss.rebuild_due) {
        hold_import(backend, dmabuf, notifier);
        return;
    }
    let probe = backend.gpu.probe();
    // Unreachable in practice: imports are dispatched on the same single thread
    // that checks the renderer out, never nested. Fail closed anyway, since a
    // blind accept strands the buffer.
    let Some(renderer) = backend.renderer.as_mut() else {
        notifier.failed();
        return;
    };
    if renderer.import_dmabuf(&dmabuf, None).is_ok() {
        let _ = notifier.successful::<TheCore>();
        return;
    }
    // The import may be the first GPU work since a reset on an idle screen.
    let Some(cause) = probe.lost(renderer) else {
        notifier.failed();
        return;
    };
    gpu_lost(state, node, cause);
    match state.udev.as_mut().and_then(|u| u.backends.get_mut(&node)) {
        Some(backend) => hold_import(backend, dmabuf, notifier),
        None => notifier.failed(),
    }
}

fn hold_import(
    backend: &mut DeviceBackend,
    dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
    notifier: smithay::wayland::dmabuf::ImportNotifier,
) {
    let Some(loss) = backend.loss.as_mut() else {
        notifier.failed();
        return;
    };
    let held: u64 = loss.held_imports.iter().map(|(d, _)| dmabuf_bytes(d)).sum();
    if loss.held_imports.len() < MAX_HELD_IMPORTS && held.saturating_add(dmabuf_bytes(&dmabuf)) <= MAX_HELD_IMPORT_BYTES {
        loss.held_imports.push((dmabuf, notifier));
    } else {
        notifier.failed();
    }
}

/// Answer the imports held during a loss, now that `backend` has a renderer
/// to test them against. A failure that turns out to be the new context
/// lost again answers nobody: that import and the rest stay held, and the
/// cause comes back for the caller to start another rebuild.
fn answer_held_imports(backend: &mut DeviceBackend) -> Option<crate::gpureset::LossCause> {
    use smithay::backend::renderer::ImportDma;
    let mut held = std::mem::take(&mut backend.loss.as_mut()?.held_imports).into_iter();
    let probe = backend.gpu.probe();
    while let Some((dmabuf, notifier)) = held.next() {
        let Some(renderer) = backend.renderer.as_mut() else {
            notifier.failed();
            continue;
        };
        if renderer.import_dmabuf(&dmabuf, None).is_ok() {
            let _ = notifier.successful::<TheCore>();
            continue;
        }
        if let Some(cause) = probe.lost(renderer) {
            if let Some(loss) = backend.loss.as_mut() {
                loss.held_imports.push((dmabuf, notifier));
                loss.held_imports.extend(held);
            }
            return Some(cause);
        }
        notifier.failed();
    }
    None
}

/// A rebuilt GPU's frame failed while its context is still fine, for example
/// because VRAM is still too full to draw. Nothing else would try again on an
/// idle screen, so draw again after the backoff, and the freeze holds until a
/// frame shows. A lost context goes through `gpu_lost` instead, and a GPU not
/// recovering from a loss is left alone.
fn retry_recovery(state: &mut TheCore, node: DrmNode) {
    use smithay::backend::session::Session;
    // A paused session (VT switched away) rejects every frame, and that says
    // nothing about the GPU. ActivateSession repaints when the VT returns.
    if state.udev.as_ref().is_some_and(|u| !u.session.is_active()) {
        return;
    }
    let Some(loss) = state
        .udev
        .as_mut()
        .and_then(|u| u.backends.get_mut(&node))
        .and_then(|b| b.loss.as_mut())
    else {
        return;
    };
    // The probe found the context alive, so a rebuild would only throw away
    // a working one. Draw again after the backoff instead: VRAM that is
    // still short may have freed up by then.
    if loss.rebuild_due || loss.redraw_due {
        return;
    }
    loss.redraw_due = true;
    loss.attempts = loss.attempts.saturating_add(1);
    if loss.attempts < 5 || loss.attempts % 30 == 0 {
        tracing::warn!(?node, attempts = loss.attempts, "gpu: the rebuilt context failed to draw; trying again");
    }
    let delay = crate::gpureset::backoff(loss.attempts);
    let redraw = move |data: &mut CalloopData| {
        if let Some(loss) = data
            .state
            .udev
            .as_mut()
            .and_then(|u| u.backends.get_mut(&node))
            .and_then(|b| b.loss.as_mut())
        {
            loss.redraw_due = false;
        }
        render(&mut data.state);
    };
    let timer = smithay::reexports::calloop::timer::Timer::from_duration(delay);
    let armed = state.loop_handle.insert_source(timer, move |_, _, data| {
        redraw(data);
        smithay::reexports::calloop::timer::TimeoutAction::Drop
    });
    if armed.is_err() {
        state.loop_handle.insert_idle(redraw);
    }
}

/// When the last frozen screen showed new pixels again, in CLOCK_MONOTONIC
/// microseconds: the clock libinput stamps its events with.
static UNFROZEN_AT_USEC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn monotonic_usec() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: plain clock read into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64).saturating_mul(1_000_000) + ts.tv_nsec as u64 / 1000
}

/// Whether an input event stamped `event_usec` happened while some screen
/// still showed a frame from before a GPU loss, so what the user saw did not
/// match where the input would go. Such input reaches no client. The stamp
/// matters, not the time of handling: rebuilds block the event loop, so
/// input typed during the loss is often handled only after recovery.
pub(crate) fn display_frozen(state: &TheCore, event_usec: u64) -> bool {
    if state.udev.is_none() {
        return false;
    }
    event_usec < UNFROZEN_AT_USEC.load(std::sync::atomic::Ordering::Relaxed) || frozen_now(state)
}

/// Some screen still shows a frame from before a GPU loss. Ends once every
/// screen of the GPU has shown a new one.
pub(crate) fn frozen_now(state: &TheCore) -> bool {
    state
        .udev
        .as_ref()
        .is_some_and(|udev| {
            // A loss stays recorded until `gpu_recovered`, which also notes
            // when input became safe again (see `settle_loss`). A GPU without
            // screens shows nothing stale, so its loss freezes nothing.
            udev.backends.values().any(|backend| backend.loss.is_some() && !backend.surfaces.is_empty())
        })
}

/// Some GPU lost its context and has no new renderer yet. Output changes that
/// need a reconcile can't be checked until it has one.
pub(crate) fn gpu_recovering(state: &TheCore) -> bool {
    state.udev.as_ref().is_some_and(|udev| {
        udev.backends
            .values()
            .any(|backend| backend.loss.as_ref().is_some_and(|loss| loss.rebuild_due))
    })
}

/// `crtc`'s screen now shows a frame queued at `shown` (a flip completed),
/// or nothing newer was there to draw (`shown` is now). Ends a recovery once
/// every screen of the GPU shows something from after the rebuild.
fn mark_presented(
    backend: &mut DeviceBackend,
    crtc: crtc::Handle,
    shown: Option<std::time::Instant>,
    handle: &smithay::reexports::calloop::LoopHandle<'static, CalloopData>,
) {
    if let Some(surface) = backend.surfaces.get_mut(&crtc) {
        if shown.is_some() {
            surface.shown_since = shown;
        }
    }
    settle_loss(backend, handle);
}

/// End a recovering GPU's loss once every screen it still drives shows a
/// frame from after the rebuild. Screens unplugged meanwhile no longer
/// count, and new or recreated ones must show one too.
fn settle_loss(backend: &mut DeviceBackend, handle: &smithay::reexports::calloop::LoopHandle<'static, CalloopData>) {
    let Some(loss) = backend.loss.as_mut() else {
        return;
    };
    // A GPU that gained a screen during recovery, say from a replayed
    // hotplug, froze input from then on. It gets what a loss that froze a
    // screen from the start gets: the input freeze, the thaw at its end,
    // and the notice.
    if !loss.froze && !backend.surfaces.is_empty() {
        loss.froze = true;
        handle.insert_idle(|data| data.state.start_input_freeze());
        if crate::gpureset::notice_allowed(std::time::Instant::now()) {
            loss.notice = crate::gpureset::spawn_notice(loss.cause);
        }
    }
    if loss.rebuild_due {
        return;
    }
    let Some(rebuilt_at) = loss.rebuilt_at else {
        return;
    };
    if backend.surfaces.values().all(|s| s.shown_since.is_some_and(|t| t >= rebuilt_at)) {
        if let Some(loss) = backend.loss.take() {
            gpu_recovered(loss, handle);
        }
    }
}

/// Input from before now may have been aimed at a frozen picture.
fn thaw(handle: &smithay::reexports::calloop::LoopHandle<'static, CalloopData>) {
    UNFROZEN_AT_USEC.store(monotonic_usec(), std::sync::atomic::Ordering::Relaxed);
    // Pointer focus updates held back while frozen run now, from the event
    // loop rather than from the flip or render code that got here.
    handle.insert_idle(|data| {
        data.state.end_input_freeze();
        data.state.resume_pointer_after_freeze();
    });
}

/// A frame reached the screen after a loss: report how long the display was
/// paused.
fn gpu_recovered(loss: GpuLoss, handle: &smithay::reexports::calloop::LoopHandle<'static, CalloopData>) {
    if loss.froze {
        thaw(handle);
    }
    let paused = loss.since.elapsed();
    tracing::warn!(
        cause = ?loss.cause,
        attempts = loss.attempts,
        paused_ms = paused.as_millis() as u64,
        "gpu: display recovered from a lost GL context"
    );
    // The loss took the notice slot when it started the thread.
    if let Some(notice) = loss.notice {
        let _ = notice.send(paused);
    }
}

/// `THESHELL_FAKE_GPU_RESET=<seconds>[:<failing rebuilds>]`: after that many
/// seconds, report every GPU context as lost, and make that many rebuilds fail.
/// A test hook for VMs, whose drivers can't be made to reset on demand. Only
/// whoever starts the compositor can set it.
fn arm_fake_gpu_reset(state: &mut TheCore) {
    let Ok(value) = std::env::var("THESHELL_FAKE_GPU_RESET") else {
        return;
    };
    let Some((after, fails)) = crate::gpureset::parse_fake(&value) else {
        tracing::warn!(value, "gpu: ignoring malformed THESHELL_FAKE_GPU_RESET");
        return;
    };
    tracing::warn!(after_s = after.as_secs(), fails, "gpu: THESHELL_FAKE_GPU_RESET armed");
    let timer = smithay::reexports::calloop::timer::Timer::from_duration(after);
    let registered = state.loop_handle.insert_source(timer, move |_, _, data| {
        let Some(udev) = data.state.udev.as_mut().filter(|udev| !udev.backends.is_empty()) else {
            // No GPU is open yet. Wait for one, or the test exercises nothing.
            return smithay::reexports::calloop::timer::TimeoutAction::ToDuration(Duration::from_secs(1));
        };
        for backend in udev.backends.values_mut() {
            backend.fake_failing_rebuilds = fails;
            backend.gpu.fake_loss();
        }
        data.state.queue_redraw();
        smithay::reexports::calloop::timer::TimeoutAction::Drop
    });
    if let Err(e) = registered {
        tracing::warn!(error = %e, "gpu: could not arm THESHELL_FAKE_GPU_RESET");
    }
}

/// A page-flip completed: account for it, clear the in-flight flag, and re-render the
/// surface to pick up any damage that arrived while the flip was outstanding.
fn on_vblank(
    state: &mut TheCore,
    node: DrmNode,
    crtc: crtc::Handle,
    flip_time: Option<smithay::backend::drm::DrmEventTime>,
) {
    let mut blur_sample: Option<(String, Duration, crate::blur::Work)> = None;
    // A screen whose flip events came back, for the blur guard.
    let mut flips_back: Option<String> = None;
    {
        let Some(udev) = state.udev.as_mut() else {
            return;
        };
        let Some(backend) = udev.backends.get_mut(&node) else {
            return;
        };
        let recovering = backend.loss.is_some();
        let Some(surface) = backend.surfaces.get_mut(&crtc) else {
            return;
        };
        // The kernel only took the pending flip once the one before it was
        // done, so an event stamped before the pending flip was queued is
        // that older flip's, arriving late after the watchdog gave up on it.
        // Counting it would end a GPU recovery before the rebuilt frame is
        // on screen. Only during recovery: some virtual GPUs stamp flips
        // oddly, and outside it pacing never relied on this.
        let before_queue = match flip_time {
            Some(smithay::backend::drm::DrmEventTime::Monotonic(t)) => {
                let t = t.as_micros() as u64;
                t > 0 && t < surface.flip_queued_usec
            }
            Some(smithay::backend::drm::DrmEventTime::Realtime(t)) => {
                t > std::time::UNIX_EPOCH && surface.flip_queued_wall.is_some_and(|queued| t < queued)
            }
            None => false,
        };
        if recovering && surface.pending && surface.synthetic_flips == 0 && before_queue {
            tracing::debug!(?node, ?crtc, "udev: ignoring a late flip event from before the pending flip");
            return;
        }
        // Only submit if this flip wasn't already completed — in vblank-less
        // mode the watchdog synthesizes the completion, and a LATE real vblank
        // must not double-submit (DrmCompositor expects exactly one
        // frame_submitted per queued frame). Each synthetic completion consumes
        // exactly one later real event: while any are outstanding, this event
        // belongs to an already-synthesized flip, NOT the newer one in flight —
        // submitting here would complete that flip a frame early.
        let mut presented = None;
        if surface.synthetic_flips > 0 {
            surface.synthetic_flips -= 1;
        } else if surface.pending {
            if let Err(e) = surface.compositor.frame_submitted() {
                tracing::warn!(error = %e, "udev: frame_submitted failed");
            }
            surface.pending = false;
            presented = Some(surface.flip_queued_at);
            let refresh = surface.output.current_mode().map_or(60_000, |m| m.refresh);
            blur_sample = crate::blur::flip_sample(surface.blur_flip.take(), std::time::Instant::now(), refresh)
                .map(|(cost, work)| (crate::blur::output_key(&surface.output), cost, work));
            // A real flip on a screen that is not self-paced (one rebuilt in
            // place starts that way) means its flip events work again.
            if !surface.vblankless {
                flips_back = Some(crate::blur::output_key(&surface.output));
            }
        }
        surface.watchdog_streak = 0;
        surface.blur_lost_flips = 0;
        // Leaving vblank-less pacing mirrors the ENTRY threshold: several
        // consecutive real events, not one — intermittent delivery must not
        // flap the surface between pacing modes every frame.
        if surface.vblankless {
            surface.vblank_streak += 1;
            if surface.vblank_streak >= VBLANKLESS_AFTER {
                surface.vblankless = false;
                surface.vblank_streak = 0;
                tracing::info!("udev: flip events resumed — leaving vblank-less pacing");
                flips_back = Some(crate::blur::output_key(&surface.output));
            }
        } else {
            surface.vblank_streak = 0;
        }
        // The flip completed: the armed watchdog is moot — cancel it rather than let a
        // stale timer fire (and be slab-checked) once per healthy frame.
        if let Some(token) = surface.watchdog.take() {
            state.loop_handle.remove(token);
        }
        if let Some(shown) = presented {
            mark_presented(backend, crtc, shown, &state.loop_handle);
        }
    }
    if let Some(name) = flips_back {
        state.blur.flips_resumed(&name);
    }
    if let Some((name, cost, work)) = blur_sample {
        if state.blur.note_frame(&name, cost, Some(work)) {
            state.queue_redraw();
        }
    }
    // Per-frame Space housekeeping before the continuation render (see `render`).
    state.space.refresh();
    state.popups.cleanup();
    render_surface(state, node, crtc);
}

/// VT switched away (`PauseSession`) or back (`ActivateSession`): release / re-acquire the
/// DRM master and suspend / resume libinput, repainting on return. Per smithay's docs, on
/// re-activation each compositor is `reset_state()`d so the next frame is a full modeset.
fn on_session_event(state: &mut TheCore, event: SessionEvent) {
    match event {
        SessionEvent::PauseSession => {
            tracing::info!("udev: session paused (VT switched away)");
            let Some(udev) = state.udev.as_mut() else {
                return;
            };
            udev.libinput.suspend();
            for backend in udev.backends.values_mut() {
                backend.drm.pause();
                // An in-flight flip won't complete while paused; clear so resume renders.
                for surface in backend.surfaces.values_mut() {
                    surface.pending = false;
                    surface.blur_flip = None; // Not a real flip: nothing for the blur guard to time.
                    surface.synthetic_flips = 0; // cancelled flips get no real events
                    forget_lost_flips(&mut surface.watchdog_streak, &mut surface.blur_lost_flips, &mut surface.vblank_streak);
                }
            }
        }
        SessionEvent::ActivateSession => {
            tracing::info!("udev: session activated (VT switched back)");
            let mut activate_failed: std::collections::HashSet<u64> =
                std::collections::HashSet::new();
            {
                let Some(udev) = state.udev.as_mut() else {
                    return;
                };
                if udev.libinput.resume().is_err() {
                    tracing::warn!("udev: libinput resume failed");
                }
                for (node, backend) in udev.backends.iter_mut() {
                    if let Err(e) = backend.drm.activate(false) {
                        tracing::warn!(error = %e, "udev: DRM activate failed");
                        // This device has no DRM master — replaying its deferred
                        // device-changed now would read garbage connector state
                        // (bot review). Record it so its changes stay deferred.
                        activate_failed.insert(node.dev_id());
                    }
                    for surface in backend.surfaces.values_mut() {
                        if let Err(e) = surface.compositor.reset_state() {
                            tracing::warn!(error = %e, "udev: compositor reset_state failed");
                        }
                        // Drain a flip that was in flight at the switch instant: dropping
                        // the master cancelled its page-flip, so its vblank never arrives
                        // and the compositor's internal `pending_frame` stays set. Without
                        // this, `queue_frame` (which only submits when `pending_frame` is
                        // None) silently refuses to submit and the surface stays BLACK on
                        // return. `frame_submitted()` clears it (and is a no-op when none).
                        // (A lost-vblank watchdog — tracked for later — would also recover
                        // this, but the drain is needed regardless.)
                        let _ = surface.compositor.frame_submitted();
                        surface.pending = false;
                        surface.blur_flip = None; // Not a real flip: nothing for the blur guard to time.
                        surface.synthetic_flips = 0; // cancelled flips get no real events
                        forget_lost_flips(&mut surface.watchdog_streak, &mut surface.blur_lost_flips, &mut surface.vblank_streak);
                    }
                }
            }
            // Replay connector changes that arrived while paused (deferred above:
            // reconciling without DRM master reads garbage). Devices that failed
            // to re-activate keep their changes DEFERRED for the next activation
            // (bot review). Borrow scoped first.
            let deferred: Vec<u64> = state
                .udev
                .as_mut()
                .map(|u| {
                    let (replay, keep): (Vec<u64>, Vec<u64>) = std::mem::take(
                        &mut u.pending_device_changed,
                    )
                    .into_iter()
                    .partition(|id| !activate_failed.contains(id));
                    u.pending_device_changed = keep;
                    replay
                })
                .unwrap_or_default();
            for device_id in deferred {
                device_changed(state, device_id);
            }
            // We do not retry scanout while paused (modesetting is someone else's right
            // then), so coming back is where a monitor that never lit gets its chance.
            // Re-arm from the top: the reason it failed — another compositor holding the
            // device — is exactly what switching back resolves. Nodes that failed to
            // re-activate are skipped; their turn comes on the next activation.
            let nodes: Vec<DrmNode> = state
                .udev
                .as_ref()
                .map(|u| u.backends.keys().copied().collect())
                .unwrap_or_default();
            for node in nodes {
                if !activate_failed.contains(&node.dev_id()) {
                    arm_scanout_retry(state, node.dev_id(), node, 0);
                }
            }
            // A GPU that never got as far as a DeviceBackend is not in `nodes`, so the
            // loop above cannot reach it. Restart the chain that parked itself when the
            // session went away, from the attempt it had reached — not from zero, or a
            // GPU that is genuinely broken would retry forever across VT switches.
            if let Some((devices, primary_gpu, attempt)) =
                state.udev.as_mut().and_then(|u| u.deferred_device_open.take())
            {
                arm_device_open_retry(state, devices, primary_gpu, attempt);
            }
            // Borrow released — repaint (a full modeset, since reset_state set reset_pending).
            render(state);
        }
    }
}

/// A connector was plugged/unplugged (or a mode changed) on an already-open GPU:
/// drop surfaces whose connector went away, create surfaces for newly connected
/// connectors, then repaint. The renderer is checked out for the creation calls and
/// always restored (see [`render_surface`]).
fn device_changed(state: &mut TheCore, device_id: u64) {
    // PAUSED session (VT switched away): whoever holds the seat is modesetting;
    // connector reads without DRM master are unreliable and a reconcile can
    // tear down healthy outputs. Defer and replay on ActivateSession.
    if let Some(udev) = state.udev.as_mut() {
        if !udev.session.is_active() {
            if !udev.pending_device_changed.contains(&device_id) {
                udev.pending_device_changed.push(device_id);
            }
            tracing::info!(device_id, "udev: deferring device-changed while the session is paused");
            return;
        }
    }
    let node = match DrmNode::from_dev_id(device_id) {
        Ok(n) => n,
        Err(_) => return,
    };
    let mut renderer = {
        let Some(udev) = state.udev.as_mut() else {
            return;
        };
        let Some(backend) = udev.backends.get_mut(&node) else {
            return;
        };
        if let Some(loss) = backend.loss.as_mut().filter(|loss| loss.rebuild_due) {
            loss.hotplug_due = true;
            tracing::info!(?node, "udev: GPU context lost; replaying the hotplug after the rebuild");
            return;
        }
        let Some(renderer) = backend.renderer.take() else {
            tracing::warn!("udev: renderer checked out during hotplug; skipping reconcile");
            return;
        };
        renderer
    };
    let topology_changed = reconcile_connectors(state, &mut renderer, node);
    if let Some(backend) = state
        .udev
        .as_mut()
        .and_then(|udev| udev.backends.get_mut(&node))
    {
        backend.renderer = Some(renderer);
    }
    if topology_changed {
        state.start_hotplug_pulse();
    }
    // A re-matched profile may reposition/re-mode SURVIVING outputs too (the
    // second monitor of a saved pair coming back), and mirrors re-pin onto
    // their sources.
    sync_surfaces_to_desired(state);
    sync_mirror_positions(state);
    // The output set changed: reflow the active layout over the new work area
    // (rehomed floating windows keep their shifted positions; tiled windows re-tile).
    state.arrange_all();
    state.refresh_outputs_snapshot();
    state.queue_redraw();
}

/// What a read result says to the empty-port verdict. Only the kernel's own
/// "there is no EDID" is evidence of an empty port. A failed read says nothing,
/// so the port keeps whatever standing it had: a monitor this session already
/// identified is still a monitor (tearing down a working panel over an i2c
/// error is the worse mistake), and a port that never showed one is still an
/// unknown — an empty port has no i2c device to fail at, so treating its failed
/// read as a monitor would light the phantom back up (review).
fn edid_evidence(read: EdidRead, had_edid: bool) -> bool {
    match read {
        EdidRead::Present => true,
        EdidRead::Absent => false,
        EdidRead::Unreadable => had_edid,
    }
}

/// Why a connector the kernel reports as connected should be treated as an EMPTY
/// port, or `None` when a monitor is really there.
///
/// - An EDID settles it: a monitor answered.
/// - A port that HAD an EDID and lost it while staying "connected" is a dock,
///   hub or KVM keeping the link up after the monitor left. Any connector type.
/// - A port already judged empty stays empty until an EDID shows up, so the
///   verdict cannot flip between two hotplug events that see the same nothing.
/// - A DisplayPort link with no EDID and no physical size, seen for the first
///   time, is the same dock at boot. Only DisplayPort: virtual machines present
///   EDID-less `Virtual-N` outputs that are entirely real, and an ancient VGA
///   monitor with no EDID is at least the size it reports. eDP is a laptop
///   panel, which is never an empty port.
fn phantom_reason(
    has_edid: bool,
    had_edid: bool,
    already_phantom: bool,
    interface: connector::Interface,
    mm: (u32, u32),
) -> Option<&'static str> {
    if has_edid {
        return None;
    }
    if had_edid {
        return Some("the EDID went away while the link stayed connected");
    }
    if already_phantom {
        return Some("still no EDID");
    }
    if interface == connector::Interface::DisplayPort && mm == (0, 0) {
        return Some("DisplayPort link with no EDID and no physical size");
    }
    None
}

/// The biggest of `geos` by area — where windows from an unplugged screen go.
/// "Next biggest" is what a person expects when a monitor disappears: the
/// console that filled a vertical screen fits best where there is the most room,
/// not on whichever output the space happens to list first.
fn largest_output_geometry(
    geos: impl Iterator<Item = smithay::utils::Rectangle<i32, smithay::utils::Logical>>,
) -> Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>> {
    geos.max_by_key(|g| i64::from(g.size.w) * i64::from(g.size.h))
}

/// Move every window whose bbox center sits inside `dead_geo` to the same relative
/// spot within `target_geo` — the disconnect/failed-rebuild path, where those windows
/// would otherwise sit outside every remaining output, inaccessible.
fn rehome_stranded(
    space: &mut smithay::desktop::Space<smithay::desktop::Window>,
    dead_geo: smithay::utils::Rectangle<i32, smithay::utils::Logical>,
    target_geo: smithay::utils::Rectangle<i32, smithay::utils::Logical>,
) {
    // `Space::element_bbox`, not `Window::bbox`: the window's own bbox is in ITS
    // coordinates (a bounding box "over this window and its children"), so testing
    // it against output geometry only ever matched on a screen at the origin. For a
    // main monitor at (1080, 1080) that meant nothing was ever stranded, and nothing
    // was ever moved — the report this fixes (found by review).
    let stranded: Vec<smithay::desktop::Window> = space
        .elements()
        .filter(|w| {
            space
                .element_bbox(w)
                .is_some_and(|b| dead_geo.contains(rect_center(b)))
        })
        .cloned()
        .collect();
    for window in stranded {
        let loc = space.element_location(&window).unwrap_or_default();
        let size = window.bbox().size;
        let new_loc = shifted_into(loc, size, dead_geo, target_geo);
        space.map_element(window, new_loc, false);
    }
}

fn rect_center(
    r: smithay::utils::Rectangle<i32, smithay::utils::Logical>,
) -> smithay::utils::Point<i32, smithay::utils::Logical> {
    r.loc
        + smithay::utils::Point::<i32, smithay::utils::Logical>::from((r.size.w / 2, r.size.h / 2))
}

/// Where a window at `loc` (of `size`) on `dead` goes on `target`: the same offset
/// from the top-left corner, then pulled back so its top-left stays on the target
/// screen. A window that sat in the far corner of a big monitor would otherwise
/// land past the edge of a smaller one, off every screen again (review).
fn shifted_into(
    loc: smithay::utils::Point<i32, smithay::utils::Logical>,
    size: smithay::utils::Size<i32, smithay::utils::Logical>,
    dead: smithay::utils::Rectangle<i32, smithay::utils::Logical>,
    target: smithay::utils::Rectangle<i32, smithay::utils::Logical>,
) -> smithay::utils::Point<i32, smithay::utils::Logical> {
    let shifted = loc - dead.loc + target.loc;
    let max_x = target.loc.x + (target.size.w - size.w).max(0);
    let max_y = target.loc.y + (target.size.h - size.h).max(0);
    (
        shifted.x.clamp(target.loc.x, max_x.max(target.loc.x)),
        shifted.y.clamp(target.loc.y, max_y.max(target.loc.y)),
    )
        .into()
}

/// The screen that takes over for a dying one: the biggest output that is not
/// itself going away and is not a mirror (a mirror draws its source's picture at
/// its source's position; handing it windows would double them up on the source).
fn rehome_target(
    space: &smithay::desktop::Space<smithay::desktop::Window>,
    mirrors: &std::collections::HashMap<String, String>,
    dying: &HashSet<String>,
) -> Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>> {
    largest_output_geometry(
        space
            .outputs()
            .filter(|o| !dying.contains(&o.name()))
            .filter(|o| !mirrors.contains_key(&o.name()))
            .filter_map(|o| space.output_geometry(o)),
    )
}

/// The same shift for windows that are NOT mapped right now: every inactive
/// workspace keeps its windows in `stashed` with the position they will be put
/// back at. Left alone, those positions still pointed into the dead screen, and
/// switching to such a workspace after an unplug brought its windows back where
/// nothing is displayed.
fn rehome_stashed(
    workspaces: &mut [crate::layout::Workspace],
    dead_geo: smithay::utils::Rectangle<i32, smithay::utils::Logical>,
    target_geo: smithay::utils::Rectangle<i32, smithay::utils::Logical>,
) {
    for ws in workspaces {
        for (window, loc) in &mut ws.stashed {
            // Same rule as the mapped windows: the stashed point is where the
            // element goes back, the window's own bbox is relative to it.
            let b = window.bbox();
            let global = smithay::utils::Rectangle::new(*loc + b.loc, b.size);
            if dead_geo.contains(rect_center(global)) {
                *loc = shifted_into(*loc, b.size, dead_geo, target_geo);
            }
        }
    }
}

/// Bring every SURVIVING surface in line with the desired display config IN
/// PLACE: mode via [`DrmCompositor::use_mode`] (no output teardown — clients
/// keep their wl_output, no flicker of remap), orientation, and position.
/// Enable/disable transitions are NOT handled here; [`reconcile_connectors`]
/// tears down / creates surfaces for those. A failed in-place mode change is
/// logged and left for reconcile's desired-aware stale check to rebuild.
pub(crate) fn sync_surfaces_to_desired(state: &mut TheCore) {
    let targets: Vec<(DrmNode, crtc::Handle)> = state
        .udev
        .as_ref()
        .map(|udev| {
            udev.backends
                .iter()
                .flat_map(|(node, b)| b.surfaces.keys().map(move |crtc| (*node, *crtc)))
                .collect()
        })
        .unwrap_or_default();
    for (node, crtc) in targets {
        let Some((output, conn)) = state
            .udev
            .as_ref()
            .and_then(|u| u.backends.get(&node))
            .and_then(|b| b.surfaces.get(&crtc))
            .map(|s| (s.output.clone(), s.connector))
        else {
            continue;
        };
        let name = output.name();
        let Some(desired) = state.displays.desired.get(&name).cloned() else {
            continue;
        };
        if !desired.enabled {
            continue; // reconcile tears it down
        }
        if let Some(want) = desired.mode {
            if !mode_satisfies(output.current_mode(), want) {
                let picked = state
                    .udev
                    .as_mut()
                    .and_then(|u| u.backends.get_mut(&node))
                    .and_then(|b| b.drm.get_connector(conn, false).ok())
                    .and_then(|info| pick_mode_with(&info, Some(want)));
                let applied = picked.and_then(|m| {
                    state
                        .udev
                        .as_mut()
                        .and_then(|u| u.backends.get_mut(&node))
                        .and_then(|b| b.surfaces.get_mut(&crtc))
                        .map(|s| (m, s.compositor.use_mode(m)))
                });
                match applied {
                    Some((m, Ok(()))) => {
                        output.change_current_state(Some(OutputMode::from(m)), None, None, None);
                        tracing::info!(output = %name, mode = ?m.size(), "udev: mode changed in place");
                    }
                    Some((_, Err(e))) => {
                        tracing::warn!(error = %e, output = %name,
                            "udev: in-place mode change failed; the output will be rebuilt");
                    }
                    None => {}
                }
            }
        }
        let want_transform = desired.orientation.to_transform();
        if output.current_transform() != want_transform {
            output.change_current_state(None, Some(want_transform), None, None);
            tracing::info!(output = %name, transform = ?want_transform, "udev: orientation changed");
        }
        let want_scale = desired.scale;
        if (output.current_scale().fractional_scale() - want_scale).abs() > 0.001 {
            output.change_current_state(
                None,
                None,
                Some(smithay::output::Scale::Fractional(want_scale)),
                None,
            );
            // Logical geometry changed: surfaces re-enter with the new scale
            // and clients (integer or fractional) re-render accordingly.
            tracing::info!(output = %name, scale = want_scale, "udev: scale changed");
        }
        // Mirrors are positioned onto their source by sync_mirror_positions.
        if !state.displays.mirrors.contains_key(&name) {
            let want_loc: smithay::utils::Point<i32, smithay::utils::Logical> =
                desired.position.into();
            if state.space.output_geometry(&output).map(|g| g.loc) != Some(want_loc) {
                output.change_current_state(None, None, None, Some(want_loc));
                state.space.map_output(&output, want_loc);
            }
        }
    }
    // An in-place mode/orientation change moves the output's usable area out
    // from under its layer surfaces (bars anchored to edges that just moved).
    // Re-arrange every layer map HERE so all call sites get it — the Apply
    // path did this in realize_output_config, but the hotplug paths
    // (device_added / device_changed / device_removed) rematch profiles for
    // SURVIVING outputs too and previously left their chrome mispositioned
    // until the next layer commit.
    for output in state.space.outputs().cloned().collect::<Vec<_>>() {
        smithay::desktop::layer_map_for_output(&output).arrange();
    }
}

/// Pin every mirror output's position onto its source, so the mirror shows the
/// source's slice of the space (wl_output.enter, pointer clamping, and window
/// placement all agree that the mirror occupies the SAME region — it
/// contributes no desktop area of its own).
pub(crate) fn sync_mirror_positions(state: &mut TheCore) {
    let pairs: Vec<(String, String)> = state
        .displays
        .mirrors
        .iter()
        .map(|(m, s)| (m.clone(), s.clone()))
        .collect();
    for (mirror, source) in pairs {
        let Some(src_geo) = state
            .space
            .outputs()
            .find(|o| o.name() == source)
            .cloned()
            .and_then(|o| state.space.output_geometry(&o))
        else {
            continue; // source gone: the render path already degrades to extend
        };
        let Some(mirror_out) = state.space.outputs().find(|o| o.name() == mirror).cloned() else {
            continue;
        };
        if state.space.output_geometry(&mirror_out).map(|g| g.loc) != Some(src_geo.loc) {
            mirror_out.change_current_state(None, None, None, Some(src_geo.loc));
            state.space.map_output(&mirror_out, src_geo.loc);
        }
    }
}

/// Make the hardware match `state.displays.desired` after an `Outputs1.Apply`:
/// in-place changes first (mode/orientation/position — no teardown), then a
/// reconcile pass per GPU for enable/disable transitions (and any mode change
/// that could only be satisfied by a rebuild), then mirror pinning and the
/// usual post-layout housekeeping.
pub(crate) fn realize_output_config(state: &mut TheCore) {
    sync_surfaces_to_desired(state);
    let nodes: Vec<DrmNode> = state
        .udev
        .as_ref()
        .map(|u| u.backends.keys().copied().collect())
        .unwrap_or_default();
    for node in nodes {
        let Some(backend) = state.udev.as_mut().and_then(|u| u.backends.get_mut(&node)) else {
            continue;
        };
        if let Some(loss) = backend.loss.as_mut().filter(|loss| loss.rebuild_due) {
            loss.config_due = true;
            tracing::info!(?node, "udev: GPU context lost; applying the config after the rebuild");
            continue;
        }
        let Some(mut renderer) = backend.renderer.take() else {
            tracing::warn!("udev: renderer checked out during config apply; skipping GPU");
            continue;
        };
        reconcile_connectors(state, &mut renderer, node);
        if let Some(b) = state.udev.as_mut().and_then(|u| u.backends.get_mut(&node)) {
            b.renderer = Some(renderer);
        }
    }
    sync_mirror_positions(state);
    let outputs: Vec<Output> = state.space.outputs().cloned().collect();
    for output in outputs {
        layer_map_for_output(&output).arrange();
    }
    state.arrange_all();
    state.queue_redraw();
    // New scales must reach fractional-scale clients without a remap.
    state.update_preferred_scales();
    // A shrunken logical desktop (scale up = smaller logical bounds) can
    // strand the pointer outside every output until the next motion event —
    // reclamp it now and re-resolve what's under it. Not while a screen is
    // frozen after a GPU loss: that waits for new pixels (see
    // `resume_pointer_after_freeze`).
    if frozen_now(state) {
        state.pointer_refresh_due = true;
    } else if let Some(pointer) = state.seat.get_pointer() {
        let pos = pointer.current_location();
        let clamped = state.clamp_to_outputs(pos);
        if clamped != pos {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            let under = state.pointer_surface_under(clamped);
            pointer.motion(
                state,
                under,
                &smithay::input::pointer::MotionEvent {
                    location: clamped,
                    serial,
                    time: state.start_time.elapsed().as_millis() as u32,
                },
            );
            pointer.frame(state);
            state.screencopy_cursor_moved(pos, pointer.current_location());
        }
    }
}

/// Post-realize verification: did the hardware actually accept the desired
/// config? `None` = all good; `Some(problems)` = the apply must be rolled back
/// and NOT persisted (a driver-refused mode or a failed surface rebuild would
/// otherwise be saved as a "working" profile and restored forever).
pub(crate) fn verify_realized(state: &TheCore) -> Option<String> {
    let udev = state.udev.as_ref()?;
    let live: HashSet<String> = udev
        .backends
        .values()
        .flat_map(|b| b.surfaces.values().map(|s| s.output.name()))
        .collect();
    let mut problems: Vec<String> = Vec::new();
    for name in state.displays.connected.keys() {
        if state.displays.disabled.contains(name) {
            continue;
        }
        if !live.contains(name) {
            problems.push(format!("output '{name}' failed to come up"));
            continue;
        }
        if let Some(want) = state.displays.desired.get(name).and_then(|d| d.mode) {
            let satisfied = state
                .space
                .outputs()
                .find(|o| &o.name() == name)
                .is_some_and(|o| mode_satisfies(o.current_mode(), want));
            if !satisfied {
                problems.push(format!(
                    "output '{name}' refused mode {}x{}@{}mHz",
                    want.width, want.height, want.refresh_mhz
                ));
            }
        }
    }
    // Someone must still host the desktop.
    if !live.iter().any(|n| !state.displays.mirrors.contains_key(n)) {
        problems.push("no usable (non-mirror) output would remain".into());
    }
    if problems.is_empty() {
        None
    } else {
        Some(problems.join("; "))
    }
}

/// Returns true when the SET of screens changed (a monitor came or went) — the
/// caller starts the hotplug pulse once its borrows are released.
fn reconcile_connectors(state: &mut TheCore, renderer: &mut GlesRenderer, node: DrmNode) -> bool {
    let mut lost_output = false;
    let topology_changed = reconcile_connectors_inner(state, renderer, node, &mut lost_output);
    // A pointer grab in flight (a gutter drag, a window move or resize) must not
    // outlive the screen it started on: its next motion would resolve against
    // whatever screen is left and move or resize something there. Cancelled HERE,
    // once the inner pass has let go of the backend borrow it holds throughout.
    if lost_output {
        state.cancel_pointer_grab();
    }
    topology_changed
}

fn reconcile_connectors_inner(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    node: DrmNode,
    lost_output: &mut bool,
) -> bool {
    let Some(udev) = state.udev.as_mut() else {
        return false;
    };
    let outputs_elsewhere: usize = udev
        .backends
        .iter()
        .filter(|(n, _)| **n != node)
        .map(|(_, b)| b.surfaces.len())
        .sum();
    let Some(backend) = udev.backends.get_mut(&node) else {
        return false;
    };
    let res = match backend.drm.resource_handles() {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "udev: resource_handles failed during hotplug");
            return false;
        }
    };

    // Enumerate connected connectors WITH identities — the same profile-match
    // inputs as build_surfaces, so a hotplug that recreates a known monitor set
    // restores its saved arrangement.
    let mut current: Vec<(
        connector::Handle,
        String,
        crate::edid::MonitorIdentity,
        Vec<crate::displays::ModeSnapshot>,
    )> = Vec::new();
    let mut held_back: Vec<(
        connector::Handle,
        String,
        crate::edid::MonitorIdentity,
        Vec<crate::displays::ModeSnapshot>,
        &'static str,
    )> = Vec::new();
    // Connectors this pass actually READ. A port whose `get_connector` failed is
    // not in here, and keeps whatever verdict it had: a transient read failure on
    // an empty KVM port must not forget that it is empty (Greptile).
    let mut read_this_pass: HashSet<String> = HashSet::new();
    for h in res.connectors() {
        let Ok(info) = backend.drm.get_connector(*h, false) else {
            continue;
        };
        let name = connector_name(&info);
        read_this_pass.insert(name.clone());
        if info.state() != connector::State::Connected {
            continue;
        }
        let (mut identity, read) = read_identity(&backend.drm, *h, &name);
        let known = state.displays.connected.get(&name);
        let had_edid = known.is_some_and(|known| !known.is_fallback_for(&name));
        // A read that FAILED on a monitor this session already identified is a
        // hiccup, not a change: keep the identity it had, so the surface is neither
        // torn down as a phantom nor rebuilt as stale under a new name (review).
        if read == EdidRead::Unreadable && had_edid {
            tracing::debug!(connector = %name, "udev: EDID unreadable; keeping the known identity");
            identity = known.cloned().unwrap_or(identity);
        }
        // "Connected" is the kernel's word for the link, not for a monitor. A dock,
        // hub or KVM keeps the DisplayPort link up with nothing behind it: the
        // connector stays connected, the EDID goes away, the physical size reads
        // 0x0. Before this check that rebuilt the port as a screen nobody could
        // see, and the windows on it stayed there (user report: "windows get
        // stuck on a screen that doesn't exist"). Treat it as unplugged.
        let mm = info.size().unwrap_or((0, 0));
        let verdict = phantom_reason(
            edid_evidence(read, had_edid),
            had_edid,
            backend.phantom_connectors.contains_key(&name),
            info.interface(),
            mm,
        );
        let modes = info
            .modes()
            .iter()
            .map(|m| {
                let om = OutputMode::from(*m);
                crate::displays::ModeSnapshot {
                    width: om.size.w,
                    height: om.size.h,
                    refresh_mhz: om.refresh,
                    preferred: m.mode_type().contains(ModeTypeFlags::PREFERRED),
                }
            })
            .collect();
        match verdict {
            Some(reason) => held_back.push((*h, name, identity, modes, reason)),
            None => {
                if backend.phantom_connectors.contains_key(&name) {
                    tracing::info!(connector = %name, "udev: monitor is back behind the port");
                }
                current.push((*h, name, identity, modes));
            }
        }
    }
    // See `build_surfaces`: decided once, and never a blind session. The outputs
    // of OTHER GPUs count; this GPU's own are the ones being reconsidered.
    let light_all = current.is_empty() && outputs_elsewhere == 0;
    let mut phantoms: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for (h, name, identity, modes, reason) in held_back {
        if light_all {
            // See `build_surfaces`: never let the heuristic black out the session.
            tracing::warn!(
                connector = %name,
                reason,
                "udev: port looks empty, but it is all there is; using it anyway"
            );
            current.push((h, name, identity, modes));
        } else {
            if !backend.phantom_connectors.contains_key(&name) {
                tracing::info!(
                    connector = %name,
                    reason,
                    "udev: port reports connected but no monitor; treating it as unplugged"
                );
            }
            phantoms.insert(name, reason.to_string());
        }
    }
    for (name, reason) in &backend.phantom_connectors {
        if !read_this_pass.contains(name) {
            phantoms.insert(name.clone(), reason.clone());
        }
    }
    backend.phantom_connectors = phantoms;
    let connected: HashSet<connector::Handle> = current.iter().map(|c| c.0).collect();
    let current_names: HashSet<String> = current.iter().map(|c| c.1.clone()).collect();

    // Retire departed connectors from the global identity map, register new
    // arrivals, and re-resolve the saved profiles when the SET changed (an
    // unchanged set — e.g. a pure mode-change event — must not clobber a
    // freshly bus-applied configuration).
    let mut set_changed = false;
    for gone in backend.known_connectors.difference(&current_names) {
        state.displays.connected.remove(gone);
        state.displays.offline.remove(gone);
        set_changed = true;
    }
    for (_, name, identity, _) in &current {
        if state.displays.connected.get(name) != Some(identity) {
            set_changed = true;
        }
        state
            .displays
            .connected
            .insert(name.clone(), identity.clone());
    }
    backend.known_connectors = current_names;
    if set_changed && state.displays.resolve_from_profiles() {
        tracing::info!("displays: restoring the saved arrangement for this monitor set");
    }

    // Drop surfaces whose connector disconnected — or which the user DISABLED:
    // unmap the output (its windows flow back onto the remaining outputs) and
    // drop the wl_output global. Also drop a surface whose connector's MODE (or
    // monitor identity — a swap on the same port) changed under it: it keeps
    // stale dimensions otherwise — the create pass below rebuilds it fresh
    // AT THE SAME POSITION (so a mode change never reshuffles the desktop).
    let mut dead: Vec<crtc::Handle> = backend
        .surfaces
        .iter()
        .filter(|(_, surface)| {
            !connected.contains(&surface.connector)
                || state.displays.disabled.contains(&surface.output.name())
        })
        .map(|(crtc, _)| *crtc)
        .collect();
    // A different monitor answering on a port it had before: rebuilt in place
    // below, but for the person at the desk a monitor DID come and go (review).
    let mut identity_swapped = false;
    let stale: Vec<crtc::Handle> = backend
        .surfaces
        .iter()
        .filter(|(_, surface)| {
            let name = surface.output.name();
            if !connected.contains(&surface.connector) || state.displays.disabled.contains(&name) {
                return false; // already in `dead`
            }
            // A different monitor now answers on this connector: rebuild so the
            // advertised identity/mode list match the new panel.
            let live_identity = state.displays.connected.get(&name);
            let meta_identity = surface
                .output
                .user_data()
                .get::<crate::displays::OutputMeta>()
                .map(|m| &m.identity);
            if let (Some(live), Some(meta)) = (live_identity, meta_identity) {
                if live != meta {
                    identity_swapped = true;
                    return true;
                }
            }
            let Ok(info) = backend.drm.get_connector(surface.connector, false) else {
                return false;
            };
            match state.displays.desired.get(&name).and_then(|d| d.mode) {
                // A desired mode is judged with tolerance — an in-place
                // use_mode applied it already; don't rebuild-loop over mHz.
                Some(want) => !mode_satisfies(surface.output.current_mode(), want),
                None => match pick_mode(&info) {
                    Some(mode) => surface.output.current_mode() != Some(OutputMode::from(mode)),
                    None => false,
                },
            }
        })
        .map(|(crtc, _)| *crtc)
        .collect();
    // Positions of mode-stale outputs, to rebuild them where they were. Keyed by
    // connector so the create pass can find them after the surface is gone. The full
    // geometry is kept so a FAILED rebuild can still rehome the windows it skipped.
    let mut stale_locations: std::collections::HashMap<
        connector::Handle,
        smithay::utils::Rectangle<i32, smithay::utils::Logical>,
    > = std::collections::HashMap::new();
    let mut stale_names: std::collections::HashMap<connector::Handle, String> =
        std::collections::HashMap::new();
    for crtc in &stale {
        if let Some(surface) = backend.surfaces.get(crtc) {
            if let Some(geo) = state.space.output_geometry(&surface.output) {
                stale_locations.insert(surface.connector, geo);
                stale_names.insert(surface.connector, surface.output.name());
            }
        }
    }
    dead.extend(stale.iter().copied());
    // Names of every output GOING AWAY FOR GOOD — collected up front so the rehome
    // target below never picks one (two connectors dying in the same event would
    // otherwise pass a window from one dead output to the next). Mode-stale outputs
    // are NOT in this set: they come right back at the same coordinates, so they're
    // valid rehome targets — excluding them could leave NO target on a two-output
    // disconnect+mode-change event.
    // Did the SET of screens change (a monitor came or went), as opposed to one
    // being rebuilt in place? Only a real change earns the pulse.
    let mut topology_changed = identity_swapped;
    let dead_names: HashSet<String> = dead
        .iter()
        .filter(|crtc| !stale.contains(crtc))
        .filter_map(|crtc| backend.surfaces.get(crtc))
        .map(|surface| surface.output.name())
        .collect();
    for crtc in dead {
        if let Some(surface) = backend.surfaces.remove(&crtc) {
            // The dropped surface's armed watchdog goes with it: the callback captures
            // (node, crtc, gen), and a REBUILT surface on the same CRTC restarts
            // frame_gen — a stale timer hitting the same early generation (both at 1
            // on the initial mode rebuild) would reset a healthy in-flight flip.
            if let Some(token) = surface.watchdog {
                state.loop_handle.remove(token);
            }
            let is_mode_rebuild = stale_locations.contains_key(&surface.connector);
            // A mirror shows its source's picture at its source's position: its
            // windows ARE the source's, and they are not going anywhere (review).
            let is_mirror = state.displays.mirrors.contains_key(&surface.output.name());
            // Rehome windows stranded on a DISCONNECTED output BEFORE unmapping:
            // unmap_output doesn't relocate elements, so a window wholly on the dead
            // monitor would sit outside every remaining output, inaccessible. (A
            // mode-rebuild output comes right back at the same spot — its windows
            // stay put.)
            if !is_mode_rebuild {
                topology_changed = true;
                *lost_output = true; // the grab cancel happens after the borrow ends
            }
            if !is_mode_rebuild && !is_mirror {
                let dead_geo = state.space.output_geometry(&surface.output);
                let target_geo = rehome_target(&state.space, &state.displays.mirrors, &dead_names);
                if let (Some(dead_geo), Some(target_geo)) = (dead_geo, target_geo) {
                    rehome_stranded(&mut state.space, dead_geo, target_geo);
                    rehome_stashed(&mut state.workspaces, dead_geo, target_geo);
                }
            }
            state.space.unmap_output(&surface.output);
            // A hidden overview dash stashed for this output would otherwise be
            // revived onto a dead Output on the next overview open (invisible,
            // and it leaks the Output) — drop it with the output (resilience F3).
            state
                .hidden_dashes
                .retain(|(o, _)| o != &surface.output);
            retire_output_global(&state.display_handle, &state.loop_handle, surface.global);
            tracing::info!(connector = ?surface.connector, "udev: output gone; surface dropped");
        }
    }

    // Create surfaces for newly connected connectors (CRTCs in use by surviving
    // surfaces stay reserved). Disabled connectors get no surface — only an
    // offline record so the settings UI can still list and re-enable them.
    let mut used_crtcs: HashSet<crtc::Handle> = backend.surfaces.keys().copied().collect();
    let existing: Vec<(i32, i32)> = state
        .space
        .outputs()
        .filter_map(|output| state.space.output_geometry(output))
        .map(|geometry| (geometry.loc.x, geometry.size.w))
        .collect();
    let mut next_x = rightmost_output_edge(&existing);
    for (conn_handle, name, identity, modes) in current {
        if backend
            .surfaces
            .values()
            .any(|surface| surface.connector == conn_handle)
        {
            continue; // already has a surface
        }
        if state.displays.disabled.contains(&name) {
            state.displays.offline.insert(name, modes);
            continue;
        }
        state.displays.offline.remove(&name);
        let desired = state.displays.desired.get(&name).cloned();
        // A mode-rebuild returns to its previous spot; otherwise a saved
        // position pins the output there; otherwise append to the right.
        let at = stale_locations
            .get(&conn_handle)
            .map(|g| (g.loc.x, g.loc.y))
            .or_else(|| desired.as_ref().map(|d| d.position));
        if let Some((crtc, surface)) = create_connector_surface(
            &mut state.space,
            &state.display_handle,
            &mut backend.drm,
            &backend.gbm,
            renderer,
            backend.render_node,
            &res,
            conn_handle,
            &mut used_crtcs,
            &mut next_x,
            at,
            identity,
            desired.as_ref(),
        ) {
            if !stale_locations.contains_key(&conn_handle) {
                topology_changed = true; // a monitor arrived, not a rebuild
            }
            backend.surfaces.insert(crtc, surface);
        }
    }

    // A stale rebuild that FAILED (driver error, no free CRTC, allocator) leaves its
    // skipped windows on a now-outputless rectangle — rehome them like a disconnect.
    let failed: Vec<smithay::utils::Rectangle<i32, smithay::utils::Logical>> = stale_locations
        .iter()
        .filter(|(conn, _)| !backend.surfaces.values().any(|s| &s.connector == *conn))
        // A failed MIRROR rebuild leaves its source drawing the same windows; see
        // `is_mirror` above.
        .filter(|(conn, _)| {
            !stale_names
                .get(*conn)
                .is_some_and(|name| state.displays.mirrors.contains_key(name))
        })
        .map(|(_, geo)| *geo)
        .collect();
    if !failed.is_empty() {
        let target_geo = rehome_target(&state.space, &state.displays.mirrors, &HashSet::new());
        if let Some(target_geo) = target_geo {
            for dead_geo in failed {
                tracing::warn!(
                    ?dead_geo,
                    "udev: mode rebuild failed; rehoming stranded windows"
                );
                rehome_stranded(&mut state.space, dead_geo, target_geo);
            }
        }
    }
    refresh_phantom_map(state.udev.as_ref(), &mut state.displays);
    topology_changed
}

/// Drop the render backend for a removed GPU and unregister its vblank source. Its
/// outputs are unmapped from the Space as the `SurfaceData`s drop.
fn device_removed(state: &mut TheCore, device_id: u64) {
    let mut lost_screens = false;
    let node = match DrmNode::from_dev_id(device_id) {
        Ok(n) => n,
        Err(_) => return,
    };
    // Same as the connector-disconnect path: no pointer grab outlives its screen.
    // Decided before the `udev` borrow below, which the grab cancel would conflict with.
    let had_outputs = state
        .udev
        .as_ref()
        .and_then(|u| u.backends.get(&node))
        .is_some_and(|b| !b.surfaces.is_empty());
    if had_outputs {
        state.cancel_pointer_grab();
    }
    let loop_handle = state.loop_handle.clone();
    let Some(udev) = state.udev.as_mut() else {
        return;
    };
    // A parked device-open retry must not outlive the device it was waiting for: the
    // GPU is gone, so retrying its open on the next VT switch would only fail again,
    // and its entry would keep a path alive that no longer names anything.
    if let Some((devices, _, _)) = udev.deferred_device_open.as_mut() {
        devices.retain(|(id, _)| *id != device_id);
        if devices.is_empty() {
            udev.deferred_device_open = None;
        }
    }
    if let Some(backend) = udev.backends.remove(&node) {
        loop_handle.remove(backend.drm_token);
        // Its screens are gone, frozen or not: input from now on aims at
        // what the other screens show.
        if let Some(loss) = backend.loss {
            for (_, notifier) in loss.held_imports {
                notifier.failed();
            }
            if loss.froze || !backend.surfaces.is_empty() {
                thaw(&loop_handle);
            }
        }
        // Don't leave a retry armed against a GPU that is gone.
        if let Some(token) = backend.scanout_retry {
            loop_handle.remove(token);
        }
        // Names of every output going away with this GPU, so the window-rehome
        // target below is never one of them.
        let dying: HashSet<String> = backend.surfaces.values().map(|s| s.output.name()).collect();
        lost_screens = !dying.is_empty();
        for (_, surface) in backend.surfaces {
            // Same as the hotplug path: don't leak the armed watchdog timer.
            if let Some(token) = surface.watchdog {
                loop_handle.remove(token);
            }
            // Rehome stranded windows BEFORE unmapping (mirrors the connector
            // disconnect path): a window wholly on this GPU's output would
            // otherwise sit outside every remaining output, inaccessible.
            let dead_geo = state.space.output_geometry(&surface.output);
            let target_geo = rehome_target(&state.space, &state.displays.mirrors, &dying);
            let is_mirror = state.displays.mirrors.contains_key(&surface.output.name());
            if let (Some(dead_geo), Some(target_geo), false) = (dead_geo, target_geo, is_mirror) {
                rehome_stranded(&mut state.space, dead_geo, target_geo);
                rehome_stashed(&mut state.workspaces, dead_geo, target_geo);
            }
            state_unmap(&mut state.space, &surface.output);
            state
                .hidden_dashes
                .retain(|(o, _)| o != &surface.output);
            retire_output_global(&state.display_handle, &state.loop_handle, surface.global);
        }
        // Retire this GPU's connectors from the display-identity map (its
        // monitors are gone with it) and re-resolve for whatever remains.
        for name in &backend.known_connectors {
            state.displays.connected.remove(name);
            state.displays.offline.remove(name);
        }
        refresh_phantom_map(Some(&*udev), &mut state.displays);
        state.displays.resolve_from_profiles();
        if udev.primary_gpu == Some(node) {
            udev.primary_gpu = None;
        }
        tracing::info!(?node, "udev: GPU removed");
    }
    // The GPU that created the dmabuf global went away: re-home the global to a
    // surviving GPU so new clients don't allocate against a render node that no
    // longer exists (import validation already falls back to any live backend via
    // dmabuf_main_node). No survivor → tear the global down; device_added re-creates
    // it if a GPU returns.
    if state.dmabuf_main_node == Some(node) {
        state.dmabuf_main_node = None;
        // A survivor still rebuilding after a GPU loss has no renderer, so
        // look past it. If none has one, rebuild_gpu publishes the global.
        let successor = state.udev.as_mut().and_then(|udev| {
            udev.backends.iter_mut().find_map(|(n, b)| {
                b.renderer
                    .as_mut()
                    .map(|r| (*n, r.dmabuf_formats(), b.render_node))
            })
        });
        if let Some(old) = state.dmabuf_global.take() {
            state
                .dmabuf_state
                .destroy_global::<TheCore>(&state.display_handle, old);
        }
        if let Some((n, formats, render_node)) = successor {
            if state.init_dmabuf_global(Some(render_node.dev_id()), formats) {
                state.dmabuf_main_node = Some(n);
                tracing::info!(?n, "udev: dmabuf global re-homed to surviving GPU");
            }
        }
    }
    // Surviving outputs may need repositioning (a re-matched profile for the
    // smaller set) and the desktop reflows over the reduced work area.
    sync_surfaces_to_desired(state);
    sync_mirror_positions(state);
    state.arrange_all();
    state.refresh_outputs_snapshot();
    state.queue_redraw();
    if lost_screens {
        state.start_hotplug_pulse();
    }
}

/// A VT switch (away or back) cancels the flips in flight: lost or real
/// flips from before it say nothing about the ones after, for switching to or
/// from self-paced frames or for the blur guard. All three streaks start over.
fn forget_lost_flips(watchdog_streak: &mut u32, blur_lost_flips: &mut u32, vblank_streak: &mut u32) {
    *watchdog_streak = 0;
    *blur_lost_flips = 0;
    *vblank_streak = 0;
}

/// Whether the DRM card at `path` (`/dev/dri/cardN`) runs a virtual driver,
/// read from sysfs. Unknown counts as a real GPU.
fn card_is_virtual(path: &std::path::Path) -> bool {
    let Some(card) = path.file_name() else { return false };
    let link = std::path::Path::new("/sys/class/drm").join(card).join("device/driver");
    std::fs::read_link(link)
        .ok()
        .and_then(|l| l.file_name().map(|d| crate::state::is_virtual_driver(&d.to_string_lossy())))
        .unwrap_or(false)
}

/// Helper to unmap an output (kept separate so `device_removed`'s borrows stay simple).
fn state_unmap(space: &mut smithay::desktop::Space<smithay::desktop::Window>, output: &Output) {
    space.unmap_output(output);
}

#[cfg(test)]
mod tests {
    use super::rightmost_output_edge;

    #[test]
    fn a_vt_switch_forgets_lost_flips() {
        // Two lost flips with blur before a VT switch, then one after: the
        // switch starts the streak over, so it is a streak of one.
        let (mut streak, mut blur, mut real) = (2, 2, 2);
        super::forget_lost_flips(&mut streak, &mut blur, &mut real);
        streak += 1;
        blur += 1;
        assert_eq!((streak, blur, real), (1, 1, 0), "real flips before the switch count for nothing either");
        assert!(streak < super::VBLANKLESS_AFTER, "not enough for self-paced frames");
    }
    #[test]
    fn a_held_dmabuf_counts_the_allocation_behind_it() {
        use smithay::backend::allocator::dmabuf::{Dmabuf, DmabufFlags};
        use smithay::backend::allocator::{Fourcc, Modifier};
        use std::os::fd::{FromRawFd, OwnedFd};
        let memfd = |len: i64| {
            // SAFETY: memfd_create returns a new fd we own, and ftruncate only
            // sizes it.
            let fd = unsafe { libc::memfd_create(c"dmabuf-test".as_ptr(), 0) };
            assert!(fd >= 0);
            assert_eq!(unsafe { libc::ftruncate(fd, len) }, 0);
            unsafe { OwnedFd::from_raw_fd(fd) }
        };
        // A 16x16 view into 4 MiB, with both planes on one buffer through
        // two fds: 4 MiB, counted once.
        let big = memfd(4 << 20);
        let mut builder = Dmabuf::builder((16, 16), Fourcc::Nv12, Modifier::Linear, DmabufFlags::empty());
        builder.add_plane(big.try_clone().unwrap(), 0, 0, 16);
        builder.add_plane(big, 1, 256, 16);
        assert_eq!(super::dmabuf_bytes(&builder.build().unwrap()), 4 << 20);
        // An allocation smaller than the image still counts 4 bytes a pixel.
        let mut builder = Dmabuf::builder((16, 16), Fourcc::Argb8888, Modifier::Linear, DmabufFlags::empty());
        builder.add_plane(memfd(0), 0, 0, 64);
        assert_eq!(super::dmabuf_bytes(&builder.build().unwrap()), 16 * 16 * 4);
    }
    use super::SCANOUT_RETRY_BACKOFF;
    use super::{largest_output_geometry, phantom_reason};
    use smithay::reexports::drm::control::connector::Interface;
    use smithay::utils::Rectangle;
    use std::time::Duration;

    const DP: Interface = Interface::DisplayPort;
    const HDMI: Interface = Interface::HDMIA;
    const NONE: (u32, u32) = (0, 0);
    const LG: (u32, u32) = (600, 340);

    #[test]
    fn a_cursor_only_frame_changes_no_capture_content() {
        use super::{frame_changes_content, PlaneCommits};
        use smithay::backend::renderer::{element::Id, utils::CommitCounter};
        use smithay::utils::{Physical, Rectangle, Transform};
        let sig = |planes| PlaneCommits { transform: Transform::Normal, planes };
        let a = CommitCounter::default();
        let mut b = a;
        b.increment();
        let (window, bar) = (Id::new(), Id::new());
        let at = |x: i32| Rectangle::<i32, Physical>::new((x, 0).into(), (10, 10).into());
        let whole = Rectangle::default();
        // The primary plane skipped its render: only the cursor plane moved.
        let rendered = sig(vec![(None, a, whole)]);
        assert!(!frame_changes_content(&rendered, Some(&rendered)));
        // The primary plane rendered damage, or this is the first frame.
        assert!(frame_changes_content(&sig(vec![(None, b, whole)]), Some(&rendered)));
        assert!(frame_changes_content(&rendered, None));
        // Direct scan-out and an overlay plane, both unchanged, then a new buffer,
        // then the same buffer moved.
        let scanout = sig(vec![(Some(window.clone()), a, at(0)), (Some(bar.clone()), a, at(0))]);
        assert!(!frame_changes_content(&scanout, Some(&scanout)));
        let new_bar = sig(vec![(Some(window.clone()), a, at(0)), (Some(bar.clone()), b, at(0))]);
        assert!(frame_changes_content(&new_bar, Some(&scanout)));
        let moved_bar = sig(vec![(Some(window.clone()), a, at(0)), (Some(bar), a, at(5))]);
        assert!(frame_changes_content(&moved_bar, Some(&scanout)));
        // The window left direct scan-out: the primary plane is rendered again.
        let left = sig(vec![(Some(window.clone()), a, at(0))]);
        assert!(frame_changes_content(&sig(vec![(None, a, whole)]), Some(&left)));
        // A scanned-out element on an output turned by 180°: same commit, same place.
        let turned = PlaneCommits {
            transform: Transform::_180,
            planes: vec![(Some(window), a, at(0))],
        };
        assert!(frame_changes_content(&turned, Some(&left)));
    }

    #[test]
    fn only_the_kernels_own_no_edid_counts_as_evidence() {
        use super::{edid_evidence, EdidRead};
        assert!(edid_evidence(EdidRead::Present, false));
        assert!(!edid_evidence(EdidRead::Absent, true));
        // An i2c hiccup on a working panel: benefit of the doubt, still a monitor.
        assert!(edid_evidence(EdidRead::Unreadable, true));
        let dp = Interface::DisplayPort;
        let doubt = edid_evidence(EdidRead::Unreadable, true);
        assert_eq!(phantom_reason(doubt, true, false, dp, NONE), None);
        // The same failed read on a port already judged empty is not a monitor
        // appearing: the phantom stays dark.
        let none = edid_evidence(EdidRead::Unreadable, false);
        assert!(phantom_reason(none, false, true, dp, NONE).is_some());
    }

    #[test]
    fn a_monitor_with_an_edid_is_never_a_phantom() {
        for iface in [DP, HDMI, Interface::Virtual] {
            assert_eq!(phantom_reason(true, true, true, iface, NONE), None);
            assert_eq!(phantom_reason(true, false, false, iface, LG), None);
        }
    }

    /// The user's dock: DP-3 carried an LG with an EDID, then the same connector
    /// came back "connected" with no EDID and 0x0 mm ninety milliseconds later.
    #[test]
    fn losing_the_edid_on_a_connected_link_is_an_unplug() {
        assert!(phantom_reason(false, true, false, DP, NONE).is_some());
        // Any connector type: an HDMI KVM does the same thing.
        assert!(phantom_reason(false, true, false, HDMI, NONE).is_some());
    }

    #[test]
    fn a_phantom_stays_a_phantom_until_an_edid_appears() {
        // Second hotplug event, port still empty: `connected` no longer knows the
        // old identity, so only the remembered verdict keeps the port dark.
        assert!(phantom_reason(false, false, true, HDMI, NONE).is_some());
        assert_eq!(phantom_reason(true, false, true, HDMI, NONE), None);
    }

    #[test]
    fn an_edidless_displayport_link_of_no_size_is_empty_at_boot_too() {
        assert!(phantom_reason(false, false, false, DP, NONE).is_some());
        // A size means something answered; a laptop panel is never an empty port;
        // and a VM's virtual output has no EDID by design.
        assert_eq!(phantom_reason(false, false, false, DP, LG), None);
        let edp = Interface::EmbeddedDisplayPort;
        assert_eq!(phantom_reason(false, false, false, edp, NONE), None);
        let vm = Interface::Virtual;
        assert_eq!(phantom_reason(false, false, false, vm, NONE), None);
        assert_eq!(phantom_reason(false, false, false, HDMI, NONE), None);
    }

    #[test]
    fn a_rehomed_window_keeps_its_offset_but_stays_on_the_new_screen() {
        use super::shifted_into;
        let dead = Rectangle::new((1080, 1080).into(), (2560, 1440).into());
        let target = Rectangle::new((0, 800).into(), (1080, 1920).into());
        // Near the top-left: same offset on the new screen.
        let p = shifted_into((1180, 1180).into(), (400, 300).into(), dead, target);
        assert_eq!(p, (100, 900).into());
        // Far corner of the big screen: pulled back so it is still on the small one.
        let p = shifted_into((3400, 2300).into(), (400, 300).into(), dead, target);
        assert_eq!(p, (680, 2020).into());
        // Bigger than the target: pinned to its corner rather than pushed off it.
        let p = shifted_into((1180, 1180).into(), (2000, 3000).into(), dead, target);
        assert_eq!(p, (0, 800).into());
    }

    #[test]
    fn stranded_windows_go_to_the_biggest_remaining_screen() {
        let small = Rectangle::new((0, 800).into(), (1080, 1920).into());
        let big = Rectangle::new((1080, 1080).into(), (2560, 1440).into());
        let mid = Rectangle::new((1380, 0).into(), (1920, 1080).into());
        let all = [small, big, mid].into_iter();
        assert_eq!(largest_output_geometry(all), Some(big));
        assert_eq!(largest_output_geometry(std::iter::empty()), None);
    }

    #[test]
    fn output_layout_starts_after_the_rightmost_edge() {
        assert_eq!(rightmost_output_edge(&[]), 0);
        assert_eq!(rightmost_output_edge(&[(0, 1920), (1920, 2560)]), 4480);
        assert_eq!(rightmost_output_edge(&[(-1280, 1280), (0, 1920)]), 1920);
        assert_eq!(rightmost_output_edge(&[(-1920, 1280)]), 0);
    }

    /// The ladder exists to outlast a display manager that still holds the device.
    /// GDM was measured at ~10s (it waits for a session registration Workspace never
    /// sends). Giving up inside that window is what left a user staring at a blind
    /// session, so a shorter ladder is a regression even though nothing crashes.
    #[test]
    fn scanout_retry_outlasts_a_greeter_holding_the_device() {
        let total: Duration = SCANOUT_RETRY_BACKOFF.iter().sum();
        assert!(
            total >= Duration::from_secs(12),
            "scanout retry ladder is {total:?}; it must outlast a ~10s greeter handover"
        );
        // Start fast so the common case (device free already) recovers imperceptibly.
        assert!(SCANOUT_RETRY_BACKOFF[0] <= Duration::from_millis(500));
    }
}
