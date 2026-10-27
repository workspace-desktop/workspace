//! the-core — M0 proof-of-concept Wayland compositor (Smithay 0.7.0) plus its
//! minimal D-Bus "Shell Bus".
//!
//! The crate is split into a library (this file + the modules) and a thin binary
//! (`main.rs`) so that the riskiest seam — the [`bus`] bridge — can be exercised
//! in isolation (`src/bin/bus-probe.rs`) and covered by integration tests
//! (`tests/`) without booting the whole compositor.
//!
//! Module map:
//! - [`state`]    — compositor state, Wayland socket/display sources, the seat.
//! - [`handlers`] — protocol handlers and `delegate_*!` wiring.
//! - [`input`]    — keyboard/pointer routing.
//! - [`inputcfg`] — pointer/keyboard tuning from config.json (`input` section).
//! - [`layout`]   — per-workspace window-placement policy over the `Space`.
//! - [`overview`] — the GNOME-style overview (shrunken scene + workspace strip).
//! - [`windows`] — the Windows1 toplevel snapshot + focus/close by id.
//! - [`winit`]    — the nested winit backend and render loop.
//! - [`bus`]      — the `zbus` <-> `calloop` Shell Bus bridge.

pub mod appsearch;
pub mod authz;
pub mod backdrop;
pub mod barhide;
pub mod blur;
pub mod bus;
pub mod cfgwatch;
pub mod control;
pub mod cursor;
pub mod displays;
pub mod edid;
pub mod gpureset;
pub mod grabs;
pub mod handlers;
pub mod iconload;
pub mod iconhelper;
pub mod icons;
pub mod input;
pub mod inputcfg;
pub mod inputserial;
pub mod layout;
pub mod overlay;
pub mod overview;
pub mod perf;
pub mod rio;
pub mod scene;
pub mod screencopy;
pub mod screenshot;
pub mod shellcfg;
pub mod state;
pub mod text;
pub mod udev;
pub mod windows;
pub mod winit;
pub mod workspace;
pub mod ws_slide;

use smithay::reexports::{
    calloop::EventLoop,
    wayland_server::{Display, DisplayHandle},
};

pub use state::{ClientState, TheCore};

/// Data threaded through the calloop event loop. The compositor state and the
/// `DisplayHandle` are kept side-by-side (as in smallvil) because the winit and
/// socket event sources need the handle alongside `&mut state`.
pub struct CalloopData {
    pub state: TheCore,
    pub display_handle: DisplayHandle,
}

/// Which backend the compositor drives the display + input through.
#[derive(Clone, Copy)]
pub enum Backend {
    /// Nested winit window inside an existing host compositor (development).
    Winit,
    /// DRM/KMS on a bare TTY under libseat — a real login session (in progress).
    Tty,
}

/// Parse the backend argument (anvil convention: first positional arg; no env
/// auto-detect — see `m0-build-brief.md` pitfall #6).
pub fn select_backend() -> Result<Backend, Box<dyn std::error::Error>> {
    match std::env::args().nth(1).as_deref() {
        None | Some("--winit") => Ok(Backend::Winit),
        Some("--tty") => Ok(Backend::Tty),
        Some(other) => Err(format!(
            "unknown backend '{other}'. Use --winit (nested, default) or --tty (DRM session)."
        )
        .into()),
    }
}

/// Process exit code for a clean, client-requested shutdown (`Core1.Quit`). The supervisor
/// reads this specific code as "end the session" instead of "restart the crashed compositor".
pub const SHUTDOWN_EXIT_CODE: i32 = 42;

/// Run the compositor. Returns `Ok(true)` if it exited because a client requested shutdown
/// (`Core1.Quit`), `Ok(false)` on a normal loop end.
pub fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let backend = select_backend()?;

    // Explicit `'static` so `TheCore::loop_handle: LoopHandle<'static, _>` (used to
    // arm the redraw Timer from commit()) type-checks. This is already the default
    // EventLoop lifetime; making it explicit is just clarity.
    let mut event_loop: EventLoop<'static, CalloopData> = EventLoop::try_new()?;

    let display: Display<TheCore> = Display::new()?;
    let display_handle = display.handle();
    let state = TheCore::new(&mut event_loop, display);
    // Seed Workspaces1.Layouts BEFORE clients connect: without this the
    // property reads "[]" until the first mode/count mutation, so Quick
    // Settings shows tiling off on a mixed workspace (Sol review).
    state.publish_layouts();

    let mut data = CalloopData {
        state,
        display_handle,
    };

    match backend {
        Backend::Winit => crate::winit::init_winit(&mut event_loop, &mut data)?,
        Backend::Tty => crate::udev::init_udev(&mut event_loop, &mut data)?,
    }

    tracing::info!(
        socket = ?data.state.socket_name,
        "the-core is up — point clients at this WAYLAND_DISPLAY"
    );

    // Bring up the consent portal / polkit-agent host (the-portal), resident for the whole
    // session so it can own its D-Bus names. Headless (captures via the private control fd,
    // no Wayland surface), so it runs on either backend.
    data.state.spawn_portal();

    // Pre-warm the app launcher AND the app grid (both hidden) so the first Super+Space
    // / double-Super open is instant — each just toggles its resident process rather
    // than cold-starting gjs+GTK (+ the grid's app discovery, ~1s). Layer-shell clients
    // composite via space.render_elements_for_output and the overview render path
    // exists on both backends, so this runs on TTY too.
    data.state.spawn_launcher(true);
    data.state.spawn_grid(true);

    // Manual dispatch loop instead of `event_loop.run()`: `run()` propagates any
    // event-SOURCE error (a transient libinput/udev/drm dispatch failure) out of
    // the loop and ends the whole session. Here a dispatch error is logged and
    // SURVIVED, with a consecutive-failure ceiling as the only hard exit — one
    // hiccup from a backend source must not kill a user's session (resilience
    // audit). Shutdown still flows through `loop_signal.stop()` (which wakes the
    // blocking dispatch) + the `shutdown_requested` flag.
    const MAX_CONSECUTIVE_ERRORS: u32 = 32;
    let mut consecutive_errors: u32 = 0;
    while !data.state.shutdown_requested && data.state.fatal.is_none() {
        match event_loop.dispatch(None, &mut data) {
            Ok(()) => consecutive_errors = 0,
            Err(e) => {
                consecutive_errors += 1;
                tracing::error!(
                    error = %e,
                    consecutive = consecutive_errors,
                    "event loop dispatch error (surviving)"
                );
                if consecutive_errors >= MAX_CONSECUTIVE_ERRORS {
                    tracing::error!("too many consecutive dispatch errors; ending session");
                    // Recorded as FATAL, not just broken out of. Falling through to the
                    // bottom of this function returns Ok(false), which the session
                    // contract reads as "the user logged out" — so a compositor that had
                    // stopped being able to dispatch at all would end the session quietly
                    // instead of being restarted, which is the one case where a restart
                    // is certainly the right answer.
                    data.state
                        .fail_fatally(format!("{consecutive_errors} consecutive dispatch errors"));
                    break;
                }
            }
        }
        // Flush queued protocol events (layer-surface / xdg configures) to
        // clients after every dispatch cycle. Under on-demand redraw a frame may
        // not render for a while (or ever, if the nested window is occluded), so
        // the per-frame flush can't bootstrap clients — a freshly mapped surface
        // would block on its first configure and never commit. Mirrors smallvil.
        let _ = data.display_handle.flush_clients();
    }

    // A fatal state (see `TheCore::fail_fatally`) must leave NON-ZERO: the session
    // script reads a zero exit as "the user asked to log out" and ends the session,
    // where what we want is for it to relaunch us. A requested shutdown still wins —
    // the user asking to log out is never a crash.
    if data.state.shutdown_requested {
        return Ok(true);
    }
    if let Some(reason) = data.state.fatal.take() {
        return Err(reason.into());
    }
    Ok(false)
}
