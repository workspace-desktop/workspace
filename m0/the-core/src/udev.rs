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
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            compositor::{DrmCompositor, FrameFlags},
            exporter::gbm::GbmFramebufferExporter,
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, NodeType,
        },
        egl::{EGLContext, EGLDisplay},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            element::surface::WaylandSurfaceRenderElement,
            gles::GlesRenderer,
            ImportAll, ImportDma, ImportMem,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{self, UdevBackend, UdevEvent},
    },
    desktop::{space::SpaceRenderElements, layer_map_for_output},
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

render_elements! {
    /// Everything the udev path draws into one frame: the software cursor (front-most,
    /// so [`DrmCompositor`] can also try the hardware cursor plane on it) over the
    /// space's windows + layer surfaces.
    UdevOutputElements<R, E> where R: ImportAll + ImportMem;
    Space=SpaceRenderElements<R, E>,
    Cursor=crate::cursor::CursorElements<R>,
}

/// The concrete [`DrmCompositor`] we use: GBM allocator + framebuffer exporter on the
/// device fd, no per-frame user data.
type GbmDrmCompositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

/// TTY-backend state: the libseat session + one [`DeviceBackend`] per opened DRM GPU.
/// Stored in [`TheCore::udev`] so the udev/DRM event callbacks can reach it.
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
}

/// Per-GPU render stack: the DRM device, its GBM allocator device, a GLES renderer on
/// its EGL display, and one [`SurfaceData`] per connected output (CRTC).
pub struct DeviceBackend {
    pub drm: DrmDevice,
    pub gbm: GbmDevice<DrmDeviceFd>,
    pub renderer: GlesRenderer,
    pub render_node: DrmNode,
    pub drm_token: RegistrationToken,
    pub surfaces: HashMap<crtc::Handle, SurfaceData>,
}

/// One scanout output: its DRM compositor, the smithay [`Output`] (mapped into the
/// `Space`), and whether a page-flip is currently in flight.
pub struct SurfaceData {
    pub compositor: GbmDrmCompositor,
    pub output: Output,
    pub pending: bool,
    global: GlobalId,
}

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
    });
    for (device_id, path) in initial {
        device_added(&mut data.state, device_id, path, &primary_gpu_path);
    }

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
                device_added(&mut data.state, device_id, path, &hotplug_primary)
            }
            UdevEvent::Changed { device_id } => {
                tracing::info!(device_id, "udev: device changed")
            }
            UdevEvent::Removed { device_id } => device_removed(&mut data.state, device_id),
        })
        .map_err(|e| format!("udev: failed to insert the udev source: {e}"))?;

    // Route input into the compositor. `process_input_event` is generic over the backend,
    // so libinput's `InputEvent<LibinputInputBackend>` plugs straight in — including the
    // relative `PointerMotion` branch (input.rs) that libinput mice use.
    handle
        .insert_source(libinput_backend, |event, _, data| {
            data.state.process_input_event(event);
        })
        .map_err(|e| format!("udev: failed to insert the libinput source: {e}"))?;

    tracing::info!("udev: backend up. RUST_LOG=the_core=debug shows key/pointer traffic.");
    Ok(())
}

/// Open one GPU, build its render stack, and create a scanout surface per connected
/// output. Any failure logs and returns — a bad GPU/output must not kill the session.
fn device_added(state: &mut TheCore, device_id: u64, path: PathBuf, primary_gpu: &Option<PathBuf>) {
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
    let egl_context = match EGLContext::new(&egl_display) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: EGLContext::new failed");
            return;
        }
    };
    // SAFETY: `GlesRenderer::new` requires the `EGLContext` to be owned by, and only ever
    // made current on, the calling thread. the-core is single-threaded (one calloop
    // thread); the context is created and used only here.
    let mut renderer = match unsafe { GlesRenderer::new(egl_context) } {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: GlesRenderer::new failed");
            return;
        }
    };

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
    let surfaces = build_surfaces(state, &mut drm, &gbm, &mut renderer, render_node, &path);

    // Insert the vblank source (drives the per-surface render loop).
    let vblank_node = node;
    let loop_handle = state.loop_handle.clone();
    let drm_token = match loop_handle.insert_source(drm_notifier, move |event, _, data| match event
    {
        DrmEvent::VBlank(crtc) => on_vblank(&mut data.state, vblank_node, crtc),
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
            drm,
            gbm,
            renderer,
            render_node,
            drm_token,
            surfaces,
        },
    );
    tracing::info!(path = %path.display(), outputs = count, "udev: GPU opened + scanout ready");

    // Kick the first frame on each new surface so the vblank loop starts turning.
    render(state);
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
) -> HashMap<crtc::Handle, SurfaceData> {
    let mut surfaces = HashMap::new();
    let existing: Vec<(i32, i32)> = state
        .space
        .outputs()
        .filter_map(|output| state.space.output_geometry(output))
        .map(|geometry| (geometry.loc.x, geometry.size.w))
        .collect();
    let mut next_x = rightmost_output_edge(&existing);
    let res = match drm.resource_handles() {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: resource_handles failed");
            return surfaces;
        }
    };

    let mut used_crtcs: HashSet<crtc::Handle> = HashSet::new();
    let connectors: Vec<connector::Handle> = res.connectors().to_vec();
    for conn_handle in connectors {
        let info = match drm.get_connector(conn_handle, false) {
            Ok(i) => i,
            Err(_) => continue,
        };
        if info.state() != connector::State::Connected {
            continue;
        }
        let Some(mode) = info
            .modes()
            .iter()
            .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
            .or_else(|| info.modes().first())
            .copied()
        else {
            tracing::warn!(connector = ?info.interface(), "udev: connected output has no modes");
            continue;
        };

        // Pick a free CRTC reachable from one of the connector's encoders.
        let mut chosen = None;
        'find: for enc_handle in info.encoders() {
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
            continue;
        };

        let drm_surface = match drm.create_surface(crtc, mode, &[conn_handle]) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "udev: create_surface failed");
                continue;
            }
        };

        // A smithay Output describing this monitor. Outputs use a deterministic horizontal
        // layout until a configurable monitor-layout policy lands.
        let (w, h) = mode.size();
        // Real physical size (mm) from the connector's EDID when present, so DPI-aware
        // clients compute density correctly instead of dividing by 0×0. (Output SCALE
        // stays 1: the render path is pinned to scale 1.0, and advertising a scale the
        // renderer doesn't honor would make HiDPI worse, not better — that's separate
        // work.)
        let phys = info.size().map(|(mw, mh)| (mw as i32, mh as i32)).unwrap_or((0, 0));
        let output = Output::new(
            format!("{:?}", info.interface()),
            PhysicalProperties {
                size: phys.into(),
                subpixel: Subpixel::Unknown,
                make: "the-shell".into(),
                model: "the-core (drm)".into(),
            },
        );
        // From<DrmMode> derives the refresh precisely from clock/htotal/vtotal (handles
        // interlace / 59.94-style rates), more accurate than vrefresh()*1000.
        let output_mode = OutputMode::from(mode);
        let global = output.create_global::<TheCore>(&state.display_handle);
        let output_location = (next_x, 0);
        output.change_current_state(Some(output_mode), None, None, Some(output_location.into()));
        output.set_preferred(output_mode);
        state.space.map_output(&output, output_location);

        let allocator = GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(render_node));
        let compositor = match GbmDrmCompositor::new(
            &output,
            drm_surface,
            None,
            allocator,
            exporter,
            [Fourcc::Argb8888, Fourcc::Xrgb8888],
            renderer.dmabuf_formats(),
            drm.cursor_size(),
            Some(gbm.clone()),
        ) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "udev: DrmCompositor::new failed");
                state.space.unmap_output(&output);
                state.display_handle.remove_global::<TheCore>(global);
                continue;
            }
        };

        used_crtcs.insert(crtc);
        tracing::info!(connector = ?info.interface(), width = w, height = h, "udev: scanout output up");
        surfaces.insert(
            crtc,
            SurfaceData {
                compositor,
                output,
                pending: false,
                global,
            },
        );
        next_x = next_x.saturating_add(w as i32);
    }
    surfaces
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

    let Some(udev) = state.udev.as_ref() else {
        return;
    };
    let targets: Vec<(DrmNode, crtc::Handle)> = udev
        .backends
        .iter()
        .flat_map(|(node, b)| b.surfaces.keys().map(move |crtc| (*node, *crtc)))
        .collect();
    for (node, crtc) in targets {
        render_surface(state, node, crtc);
    }
}

/// Render a single surface: gather the output's elements, draw a frame, and (if anything
/// changed) queue the page-flip + send frame callbacks so clients keep animating.
fn render_surface(state: &mut TheCore, node: DrmNode, crtc: crtc::Handle) {
    let now = state.start_time.elapsed();
    let space = &state.space;
    let Some(udev) = state.udev.as_mut() else {
        return;
    };
    let Some(backend) = udev.backends.get_mut(&node) else {
        return;
    };
    let Some(surface) = backend.surfaces.get_mut(&crtc) else {
        return;
    };
    if surface.pending {
        return; // a flip is in flight; the vblank will re-render
    }
    let renderer = &mut backend.renderer;
    let output = &surface.output;

    // The cursor is front-most: client surface when one is set, the embedded arrow for
    // named cursors, nothing when hidden — and only on the output the pointer is on.
    let pointer_location = state
        .seat
        .get_pointer()
        .map(|p| p.current_location())
        .unwrap_or_default();
    // A client-owned cursor surface animates via wl_surface.frame callbacks — it needs
    // `done` events like any other surface, or an animated cursor freezes on frame 1.
    let cursor_surface = match &state.cursor_status {
        smithay::input::pointer::CursorImageStatus::Surface(s) => Some(s.clone()),
        _ => None,
    };
    let output_geo = state.space.output_geometry(output).unwrap_or_default();
    let mut elements: Vec<UdevOutputElements<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>> =
        crate::cursor::cursor_elements(
            renderer,
            &state.cursor_status,
            &mut state.cursor_fallback,
            pointer_location,
            output_geo,
        )
        .into_iter()
        .map(Into::into)
        .collect();
    match space.render_elements_for_output(renderer, output, 1.0) {
        Ok(e) => elements.extend(e.into_iter().map(Into::into)),
        Err(e) => {
            tracing::warn!(error = %e, "udev: gathering render elements failed");
            return;
        }
    };
    let frame = match surface.compositor.render_frame::<GlesRenderer, _>(
        renderer,
        &elements,
        [0.1, 0.1, 0.1, 1.0],
        FrameFlags::DEFAULT,
    ) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = %e, "udev: render_frame failed");
            return;
        }
    };
    // `throttle` is inert here (the scanout closure always matches) — just future-proofing; the
    // real anti-spin is the vblank-gated queue_frame loop below.
    let throttle = Some(Duration::from_millis(16));

    if frame.is_empty {
        // Damage-less commit: no flip to queue, but STILL answer committed clients — else a
        // live bar anchor edit (an anchor change that doesn't repaint) never re-commits and
        // GTK4's frame clock stays frozen until an input event. A `wl_surface.frame` callback
        // means "now is a good time to draw", NOT "your pixels changed". This is the new fix.
        for window in space.elements() {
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
        return; // settled client → no flip → idle (no spin)
    }
    if let Err(e) = surface.compositor.queue_frame(()) {
        tracing::warn!(error = %e, "udev: queue_frame failed");
        return;
    }
    surface.pending = true;
    // Damaged frame: answer clients after the flip is queued — unchanged from before, so a
    // damaged frame sends exactly one callback (no double-send); only the damage-less branch
    // above is new.
    for window in space.elements() {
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

/// A page-flip completed: account for it, clear the in-flight flag, and re-render the
/// surface to pick up any damage that arrived while the flip was outstanding.
fn on_vblank(state: &mut TheCore, node: DrmNode, crtc: crtc::Handle) {
    {
        let Some(udev) = state.udev.as_mut() else {
            return;
        };
        let Some(backend) = udev.backends.get_mut(&node) else {
            return;
        };
        let Some(surface) = backend.surfaces.get_mut(&crtc) else {
            return;
        };
        if let Err(e) = surface.compositor.frame_submitted() {
            tracing::warn!(error = %e, "udev: frame_submitted failed");
        }
        surface.pending = false;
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
                }
            }
        }
        SessionEvent::ActivateSession => {
            tracing::info!("udev: session activated (VT switched back)");
            {
                let Some(udev) = state.udev.as_mut() else {
                    return;
                };
                if udev.libinput.resume().is_err() {
                    tracing::warn!("udev: libinput resume failed");
                }
                for backend in udev.backends.values_mut() {
                    if let Err(e) = backend.drm.activate(false) {
                        tracing::warn!(error = %e, "udev: DRM activate failed");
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
                    }
                }
            }
            // Borrow released — repaint (a full modeset, since reset_state set reset_pending).
            render(state);
        }
    }
}

/// Drop the render backend for a removed GPU and unregister its vblank source. Its
/// outputs are unmapped from the Space as the `SurfaceData`s drop.
fn device_removed(state: &mut TheCore, device_id: u64) {
    let node = match DrmNode::from_dev_id(device_id) {
        Ok(n) => n,
        Err(_) => return,
    };
    let loop_handle = state.loop_handle.clone();
    let Some(udev) = state.udev.as_mut() else {
        return;
    };
    if let Some(backend) = udev.backends.remove(&node) {
        loop_handle.remove(backend.drm_token);
        for (_, surface) in backend.surfaces {
            state_unmap(&mut state.space, &surface.output);
            state.display_handle.remove_global::<TheCore>(surface.global);
        }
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
        let successor = state.udev.as_mut().and_then(|udev| {
            udev
                .backends
                .iter_mut()
                .next()
                .map(|(n, b)| (*n, b.renderer.dmabuf_formats(), b.render_node))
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
}

/// Helper to unmap an output (kept separate so `device_removed`'s borrows stay simple).
fn state_unmap(space: &mut smithay::desktop::Space<smithay::desktop::Window>, output: &Output) {
    space.unmap_output(output);
}

#[cfg(test)]
mod tests {
    use super::rightmost_output_edge;

    #[test]
    fn output_layout_starts_after_the_rightmost_edge() {
        assert_eq!(rightmost_output_edge(&[]), 0);
        assert_eq!(rightmost_output_edge(&[(0, 1920), (1920, 2560)]), 4480);
        assert_eq!(rightmost_output_edge(&[(-1280, 1280), (0, 1920)]), 1920);
        assert_eq!(rightmost_output_edge(&[(-1920, 1280)]), 0);
    }
}
