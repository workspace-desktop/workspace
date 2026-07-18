//! `bus-probe` — exercises the [`the_core::bus`] bridge **in isolation**, with no
//! compositor, no Wayland, no winit. It stands in for the compositor: it owns the
//! workspace state on a single calloop thread, applies `Activate` commands that
//! arrive from the bus thread, and emits `ActiveChanged` back.
//!
//! This is the M0.4 de-risking harness (brief §6 / plan §10.1): run it, then drive
//! it with `busctl` to confirm the whole Shell-Bus contract round-trips before it
//! is wired into the real compositor.
//!
//! ```text
//! # Mutating methods (Activate) are authorized against the caller's /proc
//! # identity (src/authz.rs); busctl is a dev caller, so opt it in FIRST —
//! # the probe reads the allowlist at startup:
//! THESHELL_BUS_AUTHZ_EXTRA="$(command -v busctl)" cargo run --bin bus-probe
//! # in another shell:
//! busctl --user introspect org.theshell.Core /org/theshell/Workspaces
//! busctl --user call org.theshell.Core /org/theshell/Workspaces \
//!        org.theshell.Workspaces1 Activate u 2
//! busctl --user get-property org.theshell.Core /org/theshell/Workspaces \
//!        org.theshell.Workspaces1 ActiveWorkspace
//! ```

use std::sync::Arc;

use smithay::reexports::calloop::{
    channel::{channel, Event},
    EventLoop,
};
use the_core::bus::{self, DbusCmd, SharedState};
use zbus::blocking::Connection;

/// The probe's "compositor": the single source of truth for the active workspace.
struct ProbeState {
    active: u32,
    count: u32,
    shared: Arc<SharedState>,
    conn: Connection,
}

impl ProbeState {
    /// Apply an `Activate` request: wrap into range, update the shared snapshot,
    /// and emit `ActiveChanged`. Mirrors what the real compositor will do.
    fn activate(&mut self, requested: u32) {
        let new = requested % self.count;
        self.active = new;
        self.shared.set_active(new);
        tracing::info!(requested, new, "probe: activate -> emitting ActiveChanged");
        if let Err(e) = bus::emit_active_changed(&self.conn, new) {
            tracing::error!(error = %e, "probe: failed to emit ActiveChanged");
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Ok(env_filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
        tracing_subscriber::fmt().with_env_filter(env_filter).init();
    } else {
        tracing_subscriber::fmt().init();
    }

    let workspaces = vec![0u32, 1, 2, 3];
    let count = workspaces.len() as u32;
    let shared = SharedState::new(0, workspaces);

    // Bus -> probe command channel (lives on this thread).
    let (cmd_tx, cmd_channel) = channel::<DbusCmd>();

    // Start the bus on its own thread; wait for the startup outcome.
    let conn = match bus::spawn(shared.clone(), cmd_tx).recv() {
        Ok(Ok(conn)) => conn,
        Ok(Err(e)) => return Err(format!("shell bus failed to start: {e}").into()),
        Err(_) => return Err("shell bus thread died before publishing a connection".into()),
    };
    tracing::info!("probe: bus is up; driving it from a calloop loop");

    let mut event_loop: EventLoop<ProbeState> = EventLoop::try_new()?;
    event_loop
        .handle()
        .insert_source(cmd_channel, |event, _, state: &mut ProbeState| {
            if let Event::Msg(DbusCmd::Activate(id)) = event {
                state.activate(id);
            }
        })
        .map_err(|e| format!("failed to insert command channel: {e}"))?;

    let mut state = ProbeState {
        active: 0,
        count,
        shared,
        conn,
    };

    event_loop.run(None, &mut state, |_| {})?;
    Ok(())
}
