//! workspace-core: the Wayland compositor (Smithay 0.7.0) plus its D-Bus "Shell Bus".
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

pub mod accent;
pub mod agent;
mod agent_desk;
mod agent_row;
mod agent_watch;
mod appmatch;
mod appsearch;
mod assistant;
mod authz;
mod backdrop;
mod barhide;
mod blur;
pub mod bus;
mod cfgwatch;
mod compositor_fullscreen;
mod constraints;
mod control;
mod cursor;
mod dialogs;
mod displays;
mod easing;
mod edid;
#[cfg(test)]
mod flash_tests;
mod forceclose;
mod gamepad;
mod gamma;
mod gesture;
mod gesture_bind;
mod gesture_input;
mod gpureset;
mod grabs;
mod handlers;
mod home_move;
pub mod iconhelper;
mod iconload;
pub mod icons;
mod idle;
mod imagecopy;
mod memory;
mod reveal;
mod search;
mod search_panel;
mod session_lock;
pub use session_lock::lock_recovery;
mod input;
mod inputcfg;
mod inputserial;
mod intro;
mod launchfail;
mod launchscreen;
mod layout;
mod live;
mod login;
pub mod logline;
mod magic;
mod nightlight;
mod nv12;
mod overlay;
mod overview;
mod panels;
mod perf;
mod pictures;
mod popupfocus;
mod popuporder;
mod power_action;
mod readback;
mod recording;
mod rio;
pub mod runfile;
mod scene;
mod screencopy;
mod screenfit;
mod screenreturn;
mod screenshot;
mod searchfield;
pub mod shellcfg;
mod shmguard;
mod shortcuts;
mod snap;
mod sounds;
mod spread_motion;
mod state;
mod stylefade;
mod switcher;
mod switcher3d;
pub mod text;
mod udev;
mod usage;
mod voice;
mod windows;
mod winit;
mod workspace;
mod ws_slide;

/// Held by tests that measure this process's RSS and by tests that grow it on
/// another thread (the app index build), so cargo's parallel tests don't make
/// one fail the other's memory limit.
#[cfg(test)]
pub(crate) static RSS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

use smithay::reexports::{
    calloop::EventLoop,
    wayland_server::{Display, DisplayHandle},
};

pub(crate) use state::{ClientState, WorkspaceCore};

/// Data threaded through the calloop event loop. The compositor state and the
/// `DisplayHandle` are kept side-by-side (as in smallvil) because the winit and
/// socket event sources need the handle alongside `&mut state`.
pub(crate) struct CalloopData {
    pub state: WorkspaceCore,
    pub display_handle: DisplayHandle,
}

/// Which backend the compositor drives the display + input through.
#[derive(Clone, Copy)]
enum Backend {
    /// Nested winit window inside an existing host compositor (development).
    Winit,
    /// DRM/KMS on a bare TTY under libseat — a real login session (in progress).
    Tty,
}

/// Parse the backend argument (anvil convention: first positional arg; no env
/// auto-detect).
fn select_backend() -> Result<Backend, Box<dyn std::error::Error>> {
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
    session_lock::check_locker();
    live::controls::bus::recover();
    // WorkspaceCore::new consumes the systemd socket activation environment.
    let start_locked = matches!(backend, Backend::Tty) && crate::login::start_locked();

    // Explicit `'static` so `WorkspaceCore::loop_handle: LoopHandle<'static, _>` (used to
    // arm the redraw Timer from commit()) type-checks. This is already the default
    // EventLoop lifetime; making it explicit is just clarity.
    let mut event_loop: EventLoop<'static, CalloopData> = EventLoop::try_new()?;

    let display: Display<WorkspaceCore> = Display::new()?;
    let display_handle = display.handle();
    let state = WorkspaceCore::new(&mut event_loop, display);
    // Seed Workspaces1.Layouts BEFORE clients connect: without this the
    // property reads "[]" until the first mode/count mutation, so Quick
    // Settings shows tiling off on a mixed workspace.
    state.publish_layouts();
    state.schedule_magic_cleanup();

    let mut data = CalloopData {
        state,
        display_handle,
    };

    if matches!(backend, Backend::Tty) {
        if start_locked {
            data.state.request_lock();
        }
        crate::login::start(&data.state.loop_handle);
    }
    match backend {
        Backend::Winit => crate::winit::init_winit(&mut event_loop, &mut data)?,
        Backend::Tty => crate::udev::init_udev(&mut event_loop, &mut data)?,
    }

    tracing::info!(
        socket = ?data.state.socket_name,
        "workspace-core is up — point clients at this WAYLAND_DISPLAY"
    );

    // Bring up the consent portal / polkit-agent host (workspace-portal), resident for the whole
    // session so it can own its D-Bus names. Headless (captures via the private control fd,
    // no Wayland surface), so it runs on either backend.
    data.state.spawn_portal();

    // workspace-launcher and workspace-grid start on demand on Super+Space, double-Super,
    // or Overview1 stage 2, so boot memory stays free of hidden GJS and GTK
    // processes. The grid exits after idle; the launcher only does in low
    // memory mode (workspace-theme/idle-exit.js).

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
        let dispatched = event_loop.dispatch(None, &mut data);
        data.state.check_inhibitors();
        data.state.update_lock();
        data.state.check_gamepads();
        // Windows mapped in one dispatch share one placement budget.
        crate::layout::chill::burst_end();
        // A Chill group whose recentre waited for a grab or a spent burst
        // closes its gap now, once, and a window a grab kept from its place
        // gets it. Not while the session is ending, and not while any pointer
        // grab is alive: a popup grab carries no GrabHold.
        if !data.state.shutdown_requested
            && data.state.fatal.is_none()
            && !data
                .state
                .seat
                .get_pointer()
                .is_some_and(|p| p.is_grabbed())
            && crate::layout::chill::take_waiting_recentre()
        {
            data.state.arrange_all();
            data.state.queue_redraw();
            // Windows moved under a pointer that did not, and without commits
            // of their own: hit-test again and publish where they are.
            data.state.refresh_pointer_focus();
            data.state.refresh_windows_snapshot();
            // This arrange's search work is not the next dispatch's.
            crate::layout::chill::burst_end();
        }
        // Room a resize asked for while another window was being dragged.
        if !data.state.shutdown_requested
            && data.state.fatal.is_none()
            && data.state.make_room_parked
            && !crate::grabs::interactive_grab_held()
        {
            data.state.make_room_parked = false;
            data.state.drain_make_room();
            crate::layout::chill::burst_end();
        }
        data.state.update_bars();
        match dispatched {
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
        data.state.check_voice();
        data.state.check_live();
        // Flush queued protocol events (layer-surface / xdg configures) to
        // clients after every dispatch cycle. Under on-demand redraw a frame may
        // not render for a while (or ever, if the nested window is occluded), so
        // the per-frame flush can't bootstrap clients — a freshly mapped surface
        // would block on its first configure and never commit. Mirrors smallvil.
        let _ = data.display_handle.flush_clients();
    }

    // A fatal state (see `WorkspaceCore::fail_fatally`) must leave NON-ZERO: the session
    // script reads a zero exit as "the user asked to log out" and ends the session,
    // where what we want is for it to relaunch us. A requested shutdown still wins —
    // the user asking to log out is never a crash.
    data.state.flush_usage(false);
    if data.state.shutdown_requested {
        return Ok(true);
    }
    if let Some(reason) = data.state.fatal.take() {
        return Err(reason.into());
    }
    Ok(false)
}
