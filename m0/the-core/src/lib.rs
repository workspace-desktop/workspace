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
//! - [`layout`]   — per-workspace window-placement policy over the `Space`.
//! - [`winit`]    — the nested winit backend and render loop.
//! - [`bus`]      — the `zbus` <-> `calloop` Shell Bus bridge.

pub mod bus;
pub mod grabs;
pub mod handlers;
pub mod input;
pub mod layout;
pub mod state;
pub mod winit;
pub mod workspace;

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

/// Parse the backend argument (anvil convention: first positional arg; no env
/// auto-detect — see `m0-build-brief.md` pitfall #6). M0 supports only `--winit`.
pub fn select_backend() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::args().nth(1).as_deref() {
        None | Some("--winit") => Ok(()),
        Some(other) => Err(format!(
            "unknown backend '{other}'. Only '--winit' is supported in M0 \
             (TTY/DRM backend is a later milestone)."
        )
        .into()),
    }
}

/// Boot the compositor on the winit backend and run until the window is closed.
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    select_backend()?;

    let mut event_loop: EventLoop<CalloopData> = EventLoop::try_new()?;

    let display: Display<TheCore> = Display::new()?;
    let display_handle = display.handle();
    let state = TheCore::new(&mut event_loop, display);

    let mut data = CalloopData {
        state,
        display_handle,
    };

    crate::winit::init_winit(&mut event_loop, &mut data)?;

    tracing::info!(
        socket = ?data.state.socket_name,
        "the-core is up — point clients at this WAYLAND_DISPLAY"
    );

    event_loop.run(None, &mut data, move |_| {
        // the-core is running
    })?;

    Ok(())
}
