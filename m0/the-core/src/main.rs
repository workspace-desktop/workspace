//! the-core — M0 proof-of-concept Wayland compositor (Smithay 0.7.0).
//!
//! Built up from Smithay's `smallvil` example (compositor + shm + xdg-shell +
//! seat + winit backend). Later sub-milestones add `wlr-layer-shell` (lifted from
//! `anvil`), minimal in-memory workspace state, and a small D-Bus "Shell Bus"
//! exposed via a `zbus` <-> `calloop` bridge.
//!
//! Backend selection follows the anvil convention: the first positional CLI arg
//! picks the backend. For M0 only the nested `--winit` backend exists (and is the
//! default when no arg is given); the TTY/DRM backend is a later milestone
//! (`m0-plan.md` §5).
//!
//! Run nested inside an existing Wayland/X11 session:
//! ```text
//! cargo run -- --winit
//! ```

mod handlers;
mod input;
mod state;
mod winit;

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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Ok(env_filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
        tracing_subscriber::fmt().with_env_filter(env_filter).init();
    } else {
        tracing_subscriber::fmt().init();
    }

    // Backend selection by first positional arg (anvil convention; no env
    // auto-detect — see m0-build-brief.md pitfall #6).
    match std::env::args().nth(1).as_deref() {
        None | Some("--winit") => {}
        Some(other) => {
            eprintln!(
                "the-core: unknown backend '{other}'. Only '--winit' is supported in M0 \
                 (TTY/DRM backend is a later milestone)."
            );
            std::process::exit(2);
        }
    }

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
