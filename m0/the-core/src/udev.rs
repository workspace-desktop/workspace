//! TTY/DRM (udev) backend — run the-core as a real login session on a bare VT,
//! instead of nested in a host compositor (the [`winit`](crate::winit) backend).
//!
//! Built incrementally. THIS STAGE (stage 1) establishes the foundation and only LOGS
//! what it finds — there is no DRM output or rendering yet:
//!   - acquire the seat + session via **libseat** (needs a logind/seatd session),
//!   - enumerate DRM devices now and watch for hotplug via **udev**,
//!   - open input devices for the seat via **libinput** and log events.
//!
//! Opening the GPU, lighting up the monitor, and routing input into the compositor
//! land in later stages. This stage does NOT modeset, so it does not take over the
//! display — running `--tty` from a VT prints the enumeration logs, then keeps running
//! (the prompt won't return; Ctrl+C to quit). The text console stays visible; it is NOT
//! blanked. VT-switching (Ctrl+Alt+F-keys) logs pause/activate. It proves the
//! seat/udev/libinput plumbing works on the target machine.
//!
//! See `m0/RUNNING-AS-A-SESSION.md` §3 for the full backend plan.

use smithay::{
    backend::{
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{self, UdevBackend, UdevEvent},
    },
    reexports::{calloop::EventLoop, input::Libinput},
};

use crate::CalloopData;

/// Bring up the TTY backend's device plumbing and insert its event sources into the
/// shared event loop. Returns once the sources are registered; [`crate::run`] drives
/// the loop. Errors propagate (a TTY backend that can't get a seat genuinely can't run).
pub fn init_udev(
    event_loop: &mut EventLoop<'static, CalloopData>,
    _data: &mut CalloopData,
) -> Result<(), Box<dyn std::error::Error>> {
    // 1. Acquire the seat + session. LibSeatSession needs to run inside a logind/seatd
    //    session (a real TTY login or a display-manager-spawned session) to get DRM
    //    master + input device access without root.
    let (session, session_notifier) = LibSeatSession::new()?;
    let seat_name = session.seat();
    tracing::info!(seat = %seat_name, "udev: acquired libseat session");

    // 2. Enumerate the DRM devices present now, and note the primary GPU. (Hotplug is
    //    handled by the UdevBackend event source below.)
    let udev_backend = UdevBackend::new(&seat_name)?;
    for (device_id, path) in udev_backend.device_list() {
        tracing::info!(device_id, path = %path.display(), "udev: DRM device present");
    }
    match udev::primary_gpu(&seat_name) {
        Ok(Some(path)) => tracing::info!(path = %path.display(), "udev: primary GPU"),
        Ok(None) => tracing::warn!("udev: no primary GPU found (no DRM device on this seat?)"),
        Err(e) => tracing::warn!(error = %e, "udev: primary_gpu probe failed"),
    }

    // 3. Open input devices for this seat via libinput. The session interface lets
    //    libinput open/close devices through libseat (no root). `session.clone()` is a
    //    cheap `Weak` handle — it does NOT keep the session alive; liveness comes from
    //    `session_notifier` (the strong `Rc`), which is inserted into the loop below.
    //    (Later stages keep a session handle in state to open DRM device fds.)
    let mut libinput_context =
        Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput_context
        .udev_assign_seat(&seat_name)
        .map_err(|()| format!("udev: failed to assign libinput seat '{seat_name}'"))?;
    let libinput_backend = LibinputInputBackend::new(libinput_context);

    let handle = event_loop.handle();

    // Session pause/resume = VT switched away/back. Later stages pause/activate the DRM
    // device + suspend/resume libinput here; for now just log it.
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

    // DRM device hotplug. Later stages add/remove a render backend per device; log only.
    handle
        .insert_source(udev_backend, |event, _, _data| match event {
            UdevEvent::Added { device_id, path } => {
                tracing::info!(device_id, path = %path.display(), "udev: device added")
            }
            UdevEvent::Changed { device_id } => {
                tracing::info!(device_id, "udev: device changed")
            }
            UdevEvent::Removed { device_id } => {
                tracing::info!(device_id, "udev: device removed")
            }
        })
        .map_err(|e| format!("udev: failed to insert the udev source: {e}"))?;

    // Input events. Later stages route these into `TheCore::process_input_event` (and
    // must add the relative-PointerMotion branch libinput mice use); for now just log
    // device add/remove (to confirm the keyboard/mouse are seen) and event traffic.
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
        "udev: foundation up (seat + DRM enumeration + input). No modeset yet, so the \
         text console stays visible and the-core just keeps running (Ctrl+C to quit). \
         Device add/remove logs at INFO; run with RUST_LOG=the_core=debug to see key/\
         pointer traffic."
    );
    Ok(())
}
