//! The minimal "Shell Bus" — the `zbus` <-> `calloop` bridge.
//!
//! This is the riskiest seam in M0 (`m0-plan.md` §10.1), so it is written to be
//! used **in isolation** (see `src/bin/bus-probe.rs`) before being wired into the
//! compositor.
//!
//! ## Threading model (the niri pattern; brief §3.3)
//! - The compositor runs single-threaded on `calloop`; its `LoopHandle` is **not
//!   `Send`**, so no compositor state crosses threads.
//! - `zbus` runs its own executor on a **background thread** (it builds a
//!   [`zbus::blocking::Connection`] there).
//! - **Bus -> compositor** (method calls like `Activate`): the D-Bus method
//!   handler only sends a [`DbusCmd`] down a [`calloop::channel`]; the compositor
//!   applies it on its own thread.
//! - **Compositor -> bus** (signals like `ActiveChanged`): the compositor holds a
//!   clone of the (cheap, `Arc`-backed) [`Connection`] and calls
//!   [`emit_active_changed`], which reaches the object server and fires the signal.
//! - Read paths (`GetSnapshot`, the `ActiveWorkspace` property) are served on the
//!   bus thread from a lock-free [`SharedState`] snapshot the compositor keeps
//!   up to date. The compositor stays the single source of truth.
//!
//! All zbus specifics (the `#[zbus::interface]` macro, `a{sv}` =
//! `HashMap<String, OwnedValue>`, `SignalEmitter`, the
//! `object_server().interface::<_, I>(path)?` emit path) were verified against
//! zbus 5.16.0.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::Arc;

use smithay::reexports::calloop::channel::Sender;
use zbus::blocking::Connection;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};

/// The well-known bus name the Core owns (placeholder namespace per the brief).
pub const BUS_NAME: &str = "org.theshell.Core";
pub const CORE_PATH: &str = "/org/theshell/Core";
pub const WORKSPACES_PATH: &str = "/org/theshell/Workspaces";
pub const OVERVIEW_PATH: &str = "/org/theshell/Overview";

/// Commands the bus thread marshals to the compositor thread.
#[derive(Debug, Clone)]
pub enum DbusCmd {
    /// A client asked to activate workspace `id` (`Workspaces1.Activate`).
    Activate(u32),
    /// A client asked to switch workspace `workspace`'s layout mode
    /// (`Workspaces1.SetLayout`). `kind` is the parsed mode.
    SetLayout {
        workspace: u32,
        kind: crate::layout::LayoutKind,
    },
    /// `Overview1.Toggle` — flip HIDDEN <-> WINDOW_PICKER.
    OverviewToggle,
    /// `Overview1.SetState(state, animate)` — `state` pre-validated to 0|1 on the bus
    /// thread (APP_GRID = 2 is spec-reserved and rejected until the app grid lands).
    OverviewSet { state: u32, animate: bool },
    /// The desktop color-scheme read on the bus thread (portal Settings): `true` =
    /// prefer-dark. Seeds the overview backdrop theme.
    ThemeDetected(bool),
    /// A client asked the shell to exit (`Core1.Quit`). Stops the event loop; the process
    /// then exits with the shutdown code so the supervisor ends the session.
    Quit,
}

/// Signal emissions the compositor queues for the dedicated bus-emit thread (the
/// blocking zbus emit must never run on the calloop thread).
#[derive(Debug, Clone, Copy)]
pub enum BusSignal {
    /// `Workspaces1.ActiveChanged(id)`.
    ActiveChanged(u32),
    /// `Overview1.StateChanged(state, progress)`.
    OverviewChanged { state: u32, progress: f64 },
}

/// Lock-free snapshot the compositor keeps current so the bus thread can serve
/// reads (`GetSnapshot`, `ActiveWorkspace`) without touching compositor state.
pub struct SharedState {
    active: AtomicU32,
    /// Overview stage (0 HIDDEN / 1 WINDOW_PICKER / 2 APP_GRID-reserved), for the
    /// `Overview1.State` property read path.
    overview: AtomicU32,
    /// Fixed set of workspace ids for M0 (no dynamic-workspace policy yet).
    pub workspaces: Vec<u32>,
}

impl SharedState {
    pub fn new(active: u32, workspaces: Vec<u32>) -> Arc<Self> {
        Arc::new(Self {
            active: AtomicU32::new(active),
            overview: AtomicU32::new(0),
            workspaces,
        })
    }

    pub fn active(&self) -> u32 {
        self.active.load(Ordering::SeqCst)
    }

    /// Called by the compositor (single writer) after it applies a switch.
    pub fn set_active(&self, id: u32) {
        self.active.store(id, Ordering::SeqCst);
    }

    pub fn overview(&self) -> u32 {
        self.overview.load(Ordering::SeqCst)
    }

    /// Called by the compositor (single writer) when the overview stage changes.
    pub fn set_overview(&self, state: u32) {
        self.overview.store(state, Ordering::SeqCst);
    }
}

fn to_fdo<E: std::fmt::Display>(e: E) -> zbus::fdo::Error {
    zbus::fdo::Error::Failed(e.to_string())
}

//
// org.theshell.Core1 @ /org/theshell/Core
//

struct Core1 {
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
}

#[zbus::interface(name = "org.theshell.Core1")]
impl Core1 {
    /// Returns `a{sv}` with at least `{ active_workspace: u, workspaces: au }`.
    async fn get_snapshot(&self) -> zbus::fdo::Result<HashMap<String, OwnedValue>> {
        let mut map: HashMap<String, OwnedValue> = HashMap::new();
        map.insert(
            "active_workspace".to_string(),
            OwnedValue::try_from(Value::from(self.shared.active())).map_err(to_fdo)?,
        );
        map.insert(
            "workspaces".to_string(),
            OwnedValue::try_from(Value::from(self.shared.workspaces.clone())).map_err(to_fdo)?,
        );
        Ok(map)
    }

    /// Ask the shell to exit cleanly (M0: quits the compositor, which ends the session;
    /// real power management is later). Marshals to the compositor thread and returns —
    /// never stops the loop from the zbus thread.
    async fn quit(&self) -> zbus::fdo::Result<()> {
        self.cmd_tx.send(DbusCmd::Quit).map_err(to_fdo)?;
        Ok(())
    }

    /// Emitted once the Core's bus is up and serving.
    #[zbus(signal)]
    async fn ready(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

//
// org.theshell.Workspaces1 @ /org/theshell/Workspaces
//

struct Workspaces1 {
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
}

#[zbus::interface(name = "org.theshell.Workspaces1")]
impl Workspaces1 {
    /// Read-only property `ActiveWorkspace: u`.
    ///
    /// The value is derived from compositor state, not an internal field, so it
    /// is declared `EmitsChangedSignal=false`: clients must re-fetch rather than
    /// cache (live updates come via the `ActiveChanged` signal). Without this,
    /// zbus's default property caching would hand clients a stale value, since we
    /// never emit `PropertiesChanged` for it.
    #[zbus(property(emits_changed_signal = "false"))]
    fn active_workspace(&self) -> u32 {
        self.shared.active()
    }

    /// `Activate(u id)` — marshal to the compositor; it decides the real new
    /// active workspace and emits `ActiveChanged`.
    async fn activate(&self, id: u32) -> zbus::fdo::Result<()> {
        self.cmd_tx.send(DbusCmd::Activate(id)).map_err(to_fdo)?;
        Ok(())
    }

    /// `SetLayout(u workspace, s mode)` — switch a workspace's layout mode.
    /// `mode` is one of `"floating"`, `"tiled"` (later: `"mixed"`, `"rows"`); an
    /// unknown mode is rejected with `InvalidArgs`. Like `Activate`, the call only
    /// marshals a [`DbusCmd`] to the compositor thread, which applies it.
    async fn set_layout(&self, workspace: u32, mode: &str) -> zbus::fdo::Result<()> {
        let kind = crate::layout::LayoutKind::from_mode(mode).ok_or_else(|| {
            zbus::fdo::Error::InvalidArgs(format!(
                "unknown layout mode '{mode}' (expected floating|tiled)"
            ))
        })?;
        self.cmd_tx
            .send(DbusCmd::SetLayout { workspace, kind })
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `ActiveChanged(u id)` — fired by the compositor via [`emit_active_changed`].
    #[zbus(signal)]
    async fn active_changed(emitter: &SignalEmitter<'_>, id: u32) -> zbus::Result<()>;
}

//
// org.theshell.Overview1 @ /org/theshell/Overview  (shell-bus-api.md §Overview1)
//

struct Overview1 {
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
}

#[zbus::interface(name = "org.theshell.Overview1")]
impl Overview1 {
    /// Current stage: `0 HIDDEN`, `1 WINDOW_PICKER` (`2 APP_GRID` reserved). Derived
    /// from compositor state, so `EmitsChangedSignal=false` — live updates come via
    /// `StateChanged`, same contract as `Workspaces1.ActiveWorkspace`.
    #[zbus(property(emits_changed_signal = "false"))]
    fn state(&self) -> u32 {
        self.shared.overview()
    }

    /// `Toggle()` — HIDDEN <-> WINDOW_PICKER, animated.
    async fn toggle(&self) -> zbus::fdo::Result<()> {
        self.cmd_tx.send(DbusCmd::OverviewToggle).map_err(to_fdo)?;
        Ok(())
    }

    /// `SetState(u state, b animate)` — jump to a stage. `2` (APP_GRID) is reserved
    /// by the spec but not built yet; rejected rather than silently mis-mapped.
    async fn set_state(&self, state: u32, animate: bool) -> zbus::fdo::Result<()> {
        if state > 1 {
            return Err(zbus::fdo::Error::NotSupported(
                "APP_GRID (2) lands with the app-grid milestone; states today: 0 HIDDEN, 1 WINDOW_PICKER".into(),
            ));
        }
        self.cmd_tx
            .send(DbusCmd::OverviewSet { state, animate })
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `ShowAppGrid()` — spec-reserved; explicit NotSupported until the app grid exists.
    async fn show_app_grid(&self) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::NotSupported(
            "the app grid lands with the app-grid milestone".into(),
        ))
    }

    /// `StateChanged(u state, d progress)` — fired by the compositor on stage changes
    /// via [`emit_overview_changed`]. `progress` is 1.0 today (end-state emission);
    /// streaming animation progress for bar reveal easing is a follow-up.
    #[zbus(signal)]
    async fn state_changed(
        emitter: &SignalEmitter<'_>,
        state: u32,
        progress: f64,
    ) -> zbus::Result<()>;
}

/// Build and serve the bus on a dedicated background thread under the well-known
/// name [`BUS_NAME`]. See [`spawn_named`].
pub fn spawn(
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
) -> mpsc::Receiver<zbus::Result<Connection>> {
    spawn_named(BUS_NAME.to_string(), shared, cmd_tx)
}

/// Build and serve the bus on a dedicated background thread under `name`.
///
/// Returns a receiver that yields exactly one startup outcome: `Ok(Connection)`
/// once the bus is up (so the compositor can emit signals), or `Err` carrying the
/// actual zbus error (no session bus, name already owned, export failure, ...) —
/// so callers report the real reason instead of guessing "no session bus". On
/// success the thread parks to keep the connection — and thus the service —
/// alive; dropping the connection tears the service down.
///
/// `name` is parameterised (and owned) so integration tests can use a private,
/// per-run well-known name and not collide with a real Core on the session bus.
pub fn spawn_named(
    name: String,
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
) -> mpsc::Receiver<zbus::Result<Connection>> {
    let (conn_tx, conn_rx) = mpsc::channel();

    std::thread::Builder::new()
        .name("the-core-shellbus".into())
        .spawn(move || match build(name.clone(), shared, cmd_tx.clone()) {
            Ok(conn) => {
                // Hand a clone to the compositor for signal emission, then keep
                // the original alive forever.
                if conn_tx.send(Ok(conn.clone())).is_err() {
                    tracing::warn!("shell bus: nobody is listening for the connection");
                }
                if let Err(e) = emit_ready(&conn) {
                    tracing::warn!(error = %e, "shell bus: failed to emit Ready");
                }
                // One blocking portal round-trip for the desktop color-scheme (the
                // overview backdrop theme) — HERE on the bus thread, never calloop.
                // No portal / no preference → the compositor keeps its dark default.
                if let Some(dark) = detect_dark_theme(&conn) {
                    let _ = cmd_tx.send(DbusCmd::ThemeDetected(dark));
                }
                tracing::info!(%name, "shell bus: serving");
                // Park in a loop: thread::park() may wake spuriously, and we must
                // keep `conn` alive for the life of the process (dropping it tears
                // the service down).
                loop {
                    std::thread::park();
                }
            }
            Err(e) => {
                tracing::error!(%name, error = %e, "shell bus: failed to start");
                let _ = conn_tx.send(Err(e));
            }
        })
        .expect("failed to spawn the shell-bus thread");

    conn_rx
}

fn build(
    name: String,
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
) -> zbus::Result<Connection> {
    zbus::blocking::connection::Builder::session()?
        .name(name)?
        .serve_at(
            CORE_PATH,
            Core1 {
                shared: shared.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        )?
        .serve_at(
            WORKSPACES_PATH,
            Workspaces1 {
                shared: shared.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        )?
        .serve_at(OVERVIEW_PATH, Overview1 { shared, cmd_tx })?
        .build()
}

/// Read the desktop color-scheme via the settings portal (works on the session bus the
/// Core already holds; the read is one round-trip). `Some(true)` = prefer-dark,
/// `Some(false)` = prefer-light, `None` = no portal / no preference — caller keeps its
/// default. Runs on the BUS thread (blocking call), never the compositor.
pub fn detect_dark_theme(conn: &Connection) -> Option<bool> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "Read",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .ok()?;
    // `Read` returns `v`; the appearance value nests as variant(variant(u32)).
    let body = reply.body();
    let value: zbus::zvariant::Value = body.deserialize().ok()?;
    fn unwrap_u32(v: &zbus::zvariant::Value) -> Option<u32> {
        match v {
            zbus::zvariant::Value::U32(n) => Some(*n),
            zbus::zvariant::Value::Value(inner) => unwrap_u32(inner),
            _ => None,
        }
    }
    match unwrap_u32(&value) {
        Some(1) => Some(true),  // prefer dark
        Some(2) => Some(false), // prefer light
        _ => None,              // 0 = no preference (or unexpected shape)
    }
}

/// Emit `org.theshell.Core1.Ready` from outside a handler.
pub fn emit_ready(conn: &Connection) -> zbus::Result<()> {
    let object_server = conn.object_server();
    let iface = object_server.interface::<_, Core1>(CORE_PATH)?;
    zbus::block_on(Core1::ready(iface.signal_emitter()))
}

/// Emit `org.theshell.Workspaces1.ActiveChanged(id)` from outside a handler.
///
/// `zbus::block_on` blocks the calling thread until the send completes, so this is
/// driven from the dedicated `the-core-bus-emit` thread (see
/// [`TheCore::init_shell_bus`](crate::state)), NEVER the compositor thread — a wedged
/// bus must not stall the calloop loop.
pub fn emit_active_changed(conn: &Connection, id: u32) -> zbus::Result<()> {
    let object_server = conn.object_server();
    let iface = object_server.interface::<_, Workspaces1>(WORKSPACES_PATH)?;
    zbus::block_on(Workspaces1::active_changed(iface.signal_emitter(), id))
}

/// Emit `org.theshell.Overview1.StateChanged(state, progress)` from outside a handler.
/// Same threading contract as [`emit_active_changed`]: only the bus-emit thread.
pub fn emit_overview_changed(conn: &Connection, state: u32, progress: f64) -> zbus::Result<()> {
    let object_server = conn.object_server();
    let iface = object_server.interface::<_, Overview1>(OVERVIEW_PATH)?;
    zbus::block_on(Overview1::state_changed(
        iface.signal_emitter(),
        state,
        progress,
    ))
}
