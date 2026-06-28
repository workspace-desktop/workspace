//! TTY/DRM (udev) backend — run the-core as a real login session on a bare VT,
//! instead of nested in a host compositor (the [`winit`](crate::winit) backend).
//!
//! Built incrementally. THIS STAGE (stage 2) opens each GPU and builds its render
//! stack, but still does not present pixels:
//!   - acquire the seat + session via **libseat** (needs a logind/seatd session),
//!   - enumerate DRM devices (+ hotplug) via **udev**, open input via **libinput**,
//!   - for each GPU: open the DRM node through the session, create the `DrmDevice`,
//!     a GBM allocator device, and a `GlesRenderer` on its EGL display, then log the
//!     connected outputs and their preferred modes.
//!
//! Lighting up the monitor (per-CRTC `DrmCompositor` + the vblank render loop) and
//! routing input into the compositor land in later stages. This stage does NOT
//! modeset, so it does not take over the display — running `--tty` from a VT prints
//! the device/output enumeration, then keeps running (the prompt won't return; Ctrl+C
//! to quit). The text console stays visible; it is NOT blanked.
//!
//! See `m0/RUNNING-AS-A-SESSION.md` §3 for the full backend plan.

use std::collections::HashMap;
use std::path::PathBuf;

use smithay::{
    backend::{
        allocator::gbm::GbmDevice,
        drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, NodeType},
        egl::{EGLContext, EGLDisplay},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::gles::GlesRenderer,
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{self, UdevBackend, UdevEvent},
    },
    reexports::{
        calloop::{EventLoop, RegistrationToken},
        drm::control::{connector, Device as _, ModeTypeFlags},
        input::Libinput,
        rustix::fs::OFlags,
    },
    utils::DeviceFd,
};

use crate::state::TheCore;
use crate::CalloopData;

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
}

/// Per-GPU render stack: the DRM device, its GBM allocator device, a GLES renderer on
/// its EGL display, the render node, and the calloop token for its vblank source.
pub struct DeviceBackend {
    pub drm: DrmDevice,
    pub gbm: GbmDevice<DrmDeviceFd>,
    pub renderer: GlesRenderer,
    pub render_node: DrmNode,
    pub drm_token: RegistrationToken,
}

/// Bring up the TTY backend and insert its event sources into the shared event loop.
/// Returns once registered; [`crate::run`] drives the loop. Errors that mean the
/// backend genuinely can't run (no seat, can't watch udev) propagate; a single bad GPU
/// is logged and skipped, never fatal.
pub fn init_udev(
    event_loop: &mut EventLoop<'static, CalloopData>,
    data: &mut CalloopData,
) -> Result<(), Box<dyn std::error::Error>> {
    // 1. Acquire the seat + session (needs a logind/seatd session: a real TTY login or
    //    a display-manager-spawned session) for DRM master + input access without root.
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

    // 2. Open input devices for this seat via libinput. `session.clone()` is a cheap
    //    `Weak` handle; the session stays alive because `session_notifier` (the strong
    //    `Rc`) is inserted into the loop below.
    let mut libinput_context =
        Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput_context
        .udev_assign_seat(&seat_name)
        .map_err(|()| format!("udev: failed to assign libinput seat '{seat_name}'"))?;
    let libinput_backend = LibinputInputBackend::new(libinput_context);

    // 3. Watch DRM devices (snapshot now + hotplug later). Snapshot before moving the
    //    backend into the event source.
    let udev_backend = UdevBackend::new(&seat_name)?;
    let initial: Vec<(u64, PathBuf)> = udev_backend
        .device_list()
        .map(|(id, path)| (id, path.to_path_buf()))
        .collect();

    // Stash the backend state, then open each GPU present now.
    data.state.udev = Some(UdevData {
        session,
        primary_gpu: None,
        backends: HashMap::new(),
    });
    for (device_id, path) in initial {
        device_added(&mut data.state, device_id, path, &primary_gpu_path);
    }

    let handle = event_loop.handle();

    // Session pause/resume (VT switch away/back). Later stages pause/activate the DRM
    // devices + suspend/resume libinput here; for now just log.
    handle
        .insert_source(session_notifier, |event, _, _data| match event {
            SessionEvent::PauseSession => {
                tracing::info!("udev: session paused (VT switched away)")
            }
            SessionEvent::ActivateSession => {
                tracing::info!("udev: session activated (VT switched back)")
            }
        })
        .map_err(|e| format!("udev: failed to insert the session source: {e}"))?;

    // DRM device hotplug. Open added GPUs, drop removed ones.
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

    // Input events. Later stages route these into `TheCore::process_input_event` (and
    // must add the relative-PointerMotion branch libinput mice use); for now log device
    // add/remove (INFO) + traffic (debug).
    handle
        .insert_source(libinput_backend, |event, _, _data| match event {
            InputEvent::DeviceAdded { .. } => tracing::info!("udev: input device added"),
            InputEvent::DeviceRemoved { .. } => tracing::info!("udev: input device removed"),
            InputEvent::Keyboard { .. } => tracing::debug!("udev: key event"),
            InputEvent::PointerMotion { .. }
            | InputEvent::PointerMotionAbsolute { .. }
            | InputEvent::PointerButton { .. } => tracing::debug!("udev: pointer event"),
            _ => {}
        })
        .map_err(|e| format!("udev: failed to insert the libinput source: {e}"))?;

    tracing::info!(
        "udev: GPUs opened + GLES renderers ready. No modeset yet, so the text console \
         stays visible and the-core keeps running (Ctrl+C to quit). RUST_LOG=the_core=debug \
         shows key/pointer traffic."
    );
    Ok(())
}

/// Open one GPU and build its render stack (DRM device + GBM + GLES renderer), log its
/// connected outputs, and store it in [`UdevData::backends`]. Any failure logs and
/// returns — a bad GPU must not kill the session.
fn device_added(state: &mut TheCore, device_id: u64, path: PathBuf, primary_gpu: &Option<PathBuf>) {
    let node = match DrmNode::from_dev_id(device_id) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!(device_id, error = %e, "udev: not a DRM node; skipping");
            return;
        }
    };
    // Clone the loop handle before borrowing `udev` (disjoint fields, but this keeps the
    // borrow checker happy and reads clearly).
    let loop_handle = state.loop_handle.clone();
    let Some(udev) = state.udev.as_mut() else {
        return;
    };
    if udev.backends.contains_key(&node) {
        return; // already opened (guards the initial-snapshot / udev `Added` overlap)
    }

    // Open the DRM node through libseat (no root). RDWR for modeset/scanout; NONBLOCK so
    // vblank reads don't stall; CLOEXEC so children don't inherit the master fd.
    //
    // KNOWN LEAK (fixed with the hotplug/VT stage): on the failure paths below and in
    // `device_removed` we drop the fd but never call `session.close()`, so libseat keeps
    // bookkeeping (and pause/resume) for an abandoned device. The fd is buried in a shared
    // `Arc` here, so closing it via libseat needs the device-lifecycle restructure that
    // stage 4 (hotplug + VT-resume) brings. One-shot, cleaned at session teardown.
    let fd = match udev
        .session
        .open(&path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NONBLOCK)
    {
        Ok(fd) => fd,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: failed to open DRM node");
            return;
        }
    };
    let device_fd = DrmDeviceFd::new(DeviceFd::from(fd));

    let (drm, drm_notifier) = match DrmDevice::new(device_fd.clone(), false) {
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
    // the GBM device by value, so the display owns and outlives its native device (the
    // separate `gbm` in `DeviceBackend` is an independent clone for buffer allocation).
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
    // SAFETY: `GlesRenderer::new` requires the `EGLContext` to be owned by, and only
    // ever made current on, the calling thread. the-core is single-threaded (one calloop
    // thread); the context is created and used only here.
    let renderer = match unsafe { GlesRenderer::new(egl_context) } {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: GlesRenderer::new failed");
            return;
        }
    };

    // Prefer a dedicated render node (used for buffer allocation on split-render GPUs);
    // fall back to the primary node when there is none (the usual case in a VM).
    let render_node = node
        .node_with_type(NodeType::Render)
        .and_then(|r| r.ok())
        .unwrap_or(node);

    log_connectors(&drm, &path);

    // Insert the vblank source. Later stages drive the per-CRTC render loop from here;
    // for now log so we can confirm flips would fire.
    let drm_token = match loop_handle.insert_source(
        drm_notifier,
        move |event, _, _data| match event {
            DrmEvent::VBlank(crtc) => tracing::trace!(?crtc, "udev: vblank"),
            DrmEvent::Error(e) => tracing::warn!(error = %e, "udev: DRM error event"),
        },
    ) {
        Ok(token) => token,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: failed to insert DRM source");
            return;
        }
    };

    if primary_gpu.as_deref() == Some(path.as_path()) {
        udev.primary_gpu = Some(node);
    }
    udev.backends.insert(
        node,
        DeviceBackend {
            drm,
            gbm,
            renderer,
            render_node,
            drm_token,
        },
    );
    tracing::info!(
        path = %path.display(),
        ?render_node,
        "udev: GPU opened (DRM + GBM + GLES renderer ready)"
    );
}

/// Drop the render backend for a removed GPU and unregister its vblank source.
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
        if udev.primary_gpu == Some(node) {
            udev.primary_gpu = None;
        }
        tracing::info!(?node, "udev: GPU removed");
    }
}

/// Log each connected output on a device and its preferred (or first) mode.
fn log_connectors(drm: &DrmDevice, path: &std::path::Path) {
    let res = match drm.resource_handles() {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "udev: resource_handles failed");
            return;
        }
    };
    for &handle in res.connectors() {
        let info = match drm.get_connector(handle, false) {
            Ok(i) => i,
            Err(_) => continue,
        };
        if info.state() != connector::State::Connected {
            continue;
        }
        let mode = info
            .modes()
            .iter()
            .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
            .or_else(|| info.modes().first());
        match mode {
            Some(m) => {
                let (w, h) = m.size();
                tracing::info!(
                    connector = ?info.interface(),
                    width = w,
                    height = h,
                    refresh = m.vrefresh(),
                    "udev: connected output"
                );
            }
            None => tracing::info!(
                connector = ?info.interface(),
                "udev: connected output (no modes reported)"
            ),
        }
    }
}
