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
pub const WINDOWS_PATH: &str = "/org/theshell/Windows";
pub const OUTPUTS_PATH: &str = "/org/theshell/Outputs";
pub const DIAGNOSTICS_PATH: &str = "/org/theshell/Diagnostics";

/// Which trusted system-modal UI the Core should spawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptMode {
    Confirm,
    Info,
    Secret,
    VisibleInput,
}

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
    /// `Windows1.ReplaceWhenMapped`: window `placeholder` stands in for an app
    /// launched with xdg-activation `token` (fallback: desktop/app id `app_id`).
    ReplaceWhenMapped {
        placeholder: u32,
        token: String,
        app_id: String,
        /// The process the placeholder launched (0: unknown), for the app id fallback.
        launched_pid: u32,
        /// The caller's pid: the placeholder window must be the caller's own.
        caller_pid: u32,
    },
    /// `Overview1.Toggle` — flip HIDDEN <-> WINDOW_PICKER.
    OverviewToggle,
    /// `Core1.OpenScreenshotUI` — spawn the-shot (or activate the resident instance).
    /// The Core must be the one to spawn it, so the-shot inherits the private control fd
    /// (captures live only there). The caller gets no capability — only a UI appears.
    OpenScreenshotUI,
    /// Bless (`grant: true`) or clear (`grant: false`) the system modal by its secret,
    /// per-spawn layer-surface namespace `ns` (S2). Reachable ONLY over the private control
    /// channel (from a Core-spawned the-prompt). Clearing also requires the matching token,
    /// so no other channel holder can drop an unrelated prompt's input isolation.
    SetModal { ns: String, grant: bool },
    /// `Core1.Confirm(title, body)` — spawn the-prompt to show a system-modal confirm.
    /// The Core must spawn it so it inherits the control fd (and can claim the modal
    /// role). The caller gets no capability; only a UI appears. `reply` carries the user's
    /// decision (`confirm`/`cancel`/`timeout`) back to the awaiting caller — the Core sends
    /// exactly one value (even on a failed spawn, so the caller never hangs).
    /// Input modes reply with `SECRET:<base64>` (never plaintext in the Core) or `cancel`;
    /// confirm mode replies `confirm`/`cancel`/`timeout`.
    Confirm {
        title: String,
        body: String,
        reply: async_channel::Sender<String>,
        mode: PromptMode,
    },
    /// Cancel the trusted prompt that answers the request holding this reply channel.
    /// Reachable only from the portal's inherited capability channel, used for polkit's
    /// `CancelAuthentication` contract. A weak handle, so it never keeps the request's
    /// channel open; once the request was answered (refused because another prompt is
    /// up, say) it no longer upgrades and the cancel does nothing.
    CancelPrompt(async_channel::WeakSender<String>),
    /// The-prompt reported the user's decision over its control channel
    /// (`RESULT <choice> <namespace>`). Routed to the pending [`Confirm`](Self::Confirm)
    /// reply only if `ns` matches the currently-granted modal (so a superseded prompt's
    /// stale decision can't resolve a different prompt's request).
    ModalResult { choice: String, ns: String },
    /// The-prompt submitted a masked secret (`SECRET <base64> <namespace>`, password mode).
    /// `secret_b64` stays base64 — the Core RELAYS it to the pending confirm reply as
    /// `SECRET:<base64>` and never decodes, logs, or persists the plaintext. Token-matched
    /// like [`ModalResult`](Self::ModalResult).
    ModalSecret { secret_b64: String, ns: String },
    /// A prompt's control channel closed (its process exited). Sent by the serve thread on
    /// EOF, AFTER any `RESULT` it read (same thread → in-order), carrying the prompt's token.
    /// The Core resolves the still-pending confirm to `cancel` only if the token still
    /// matches — so a decision that was already delivered isn't overwritten, and a crash with
    /// no decision can't hang the caller. Ordering the fallback here (not on process-reap)
    /// stops the reap from racing ahead of a queued `RESULT`.
    PromptGone(String),
    /// `Overview1.SetState(state, animate)` — `state` pre-validated to 0..=2 on the
    /// bus thread (2 = APP_GRID, drawn by the grid client over the Core's backdrop).
    OverviewSet { state: u32, animate: bool },
    /// `Overview1.GridLayout`: where the app grid client's parts go on its
    /// screen. `reply` gets the map once, from the compositor thread.
    GridLayout {
        reply: async_channel::Sender<HashMap<String, i32>>,
    },
    /// The desktop color-scheme read on the bus thread (portal Settings): `true` =
    /// prefer-dark. Seeds the overview backdrop theme.
    ThemeDetected(bool),
    /// `Core1.Screenshot(name)` — capture the scene into the shell's private
    /// screenshot directory (see src/screenshot.rs; the name is a sanitized basename).
    /// A whole screen. `output` names the connector to capture (DP-1, HDMI-A-1);
    /// `None` keeps the old behaviour of choosing for the caller.
    Screenshot {
        name: String,
        output: Option<String>,
    },
    /// `Core1.ScreenshotArea(x, y, w, h, name)` — the same capture cropped to a
    /// LOGICAL region (the-shot's drag-rectangle).
    ScreenshotArea {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        name: String,
    },
    /// `Core1.ScreenshotWindow(id, name)` — cropped to a window's current geometry.
    ScreenshotWindow { id: u32, name: String },
    /// `Windows1.Activate(id, _timestamp)` — focus a window, switching to its
    /// workspace first if needed. (The timestamp is accepted per the spec but unused
    /// until focus-stealing prevention exists.)
    FocusWindow(u32),
    /// `Windows1.Close(id)` — ask the window to close (xdg close request).
    CloseWindow(u32),
    /// `Windows1.MoveToWorkspace(id, ws)` — relocate a window (`ws` pre-validated).
    MoveWindow { id: u32, ws: u32 },
    /// `Windows1.SetState(id, state, value)` — `minimized` / `maximized` /
    /// `fullscreen` on or off, as if the window had asked for it itself.
    SetWindowState { id: u32, state: String, value: bool },
    /// `Outputs1.Apply(config_json)` — reconfigure the outputs (mode / position /
    /// orientation / enabled / mirror / primary). The compositor validates and applies
    /// on its thread; `reply` carries `"ok"` or `"error: <reason>"` back to the
    /// awaiting caller (bounded(1), sent exactly once).
    ApplyOutputs {
        config_json: String,
        reply: async_channel::Sender<String>,
    },
    /// `Outputs1.Confirm` — keep (and persist) a confirm-gated apply.
    ConfirmOutputs {
        reply: async_channel::Sender<String>,
    },
    /// `Workspaces1.SetPolicy` — switch the workspace counting policy.
    SetWorkspacePolicy(crate::workspace::WorkspacePolicy),
    /// `Diagnostics1.SetHud` — toggle the on-screen perf HUD.
    SetPerfHud(bool),
    /// `Outputs1.Revert` — restore the last confirmed config now, instead of
    /// waiting out the compositor's watchdog.
    RevertOutputs {
        reply: async_channel::Sender<String>,
    },
    /// `Core1.ReloadInput` — re-read config.json's `input` section and push it
    /// at every libinput device plus the seat keyboard's repeat info. Sent by
    /// the settings app right after it writes the file.
    ReloadInput,
    /// A client asked the shell to exit (`Core1.Quit`). Stops the event loop; the process
    /// then exits with the shutdown code so the supervisor ends the session.
    Quit,
}

/// Signal emissions the compositor queues for the dedicated bus-emit thread (the
/// blocking zbus emit must never run on the calloop thread).
#[derive(Debug, Clone)]
pub enum BusSignal {
    /// `Workspaces1.ActiveChanged(id)`.
    ActiveChanged(u32),
    /// `Workspaces1.WorkspacesChanged(count)` — the workspace COUNT changed
    /// (dynamic growth/collapse, policy change); re-render pills/pagers.
    WorkspacesChanged(u32),
    /// `Overview1.StateChanged(state, progress)`.
    OverviewChanged { state: u32, progress: f64 },
    /// `Windows1.Changed` — the window list (or any window's metadata) changed.
    WindowsChanged,
    /// `Windows1.FocusChanged(id)` — keyboard focus moved to window `id` (0 = none).
    FocusChanged(u32),
    /// `Outputs1.Changed` — hotplug, mode, layout, or mirror change; re-fetch GetState.
    OutputsChanged,
    /// `Workspaces1.LayoutsChanged(json)` — per-workspace mode list changed.
    LayoutsChanged(String),
    /// `PropertiesChanged` for `Core1.BlurActive`.
    BlurActiveChanged,
    /// `PropertiesChanged` for `Core1.ScreencastActive`.
    ScreencastActiveChanged,
}

/// The compositor's end of the queue to the bus-emit thread.
///
/// Every [`BusSignal`] describes current state, and a newer signal of the same kind
/// replaces an older one that is still waiting: a client re-reads the property on
/// `Windows1.Changed`, and a second queued `Changed` behind the first tells it
/// nothing new. So the queue holds at most one signal per kind, and a wedged bus
/// cannot grow the compositor's memory however fast windows change. The replaced
/// signal's slot is dropped and the newcomer goes to the back, so the kinds still
/// reach the bus in the order of their latest change.
pub struct SignalSender(Arc<SignalQueue>);

/// The bus-emit thread's end of the queue; see [`SignalSender`].
pub struct SignalReceiver(Arc<SignalQueue>);

struct SignalQueue {
    state: std::sync::Mutex<SignalQueueState>,
    ready: std::sync::Condvar,
}

#[derive(Default)]
struct SignalQueueState {
    pending: std::collections::VecDeque<BusSignal>,
    sender_gone: bool,
    receiver_gone: bool,
}

/// The emit thread is gone, so the signal went nowhere.
#[derive(Debug)]
pub struct SignalQueueClosed;

impl std::fmt::Display for SignalQueueClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the bus-emit thread has exited")
    }
}

impl std::error::Error for SignalQueueClosed {}

/// A connected sender/receiver pair.
pub fn signal_queue() -> (SignalSender, SignalReceiver) {
    let q = Arc::new(SignalQueue {
        state: std::sync::Mutex::new(SignalQueueState::default()),
        ready: std::sync::Condvar::new(),
    });
    (SignalSender(q.clone()), SignalReceiver(q))
}

impl SignalQueue {
    /// The state, even if a panicking holder poisoned the lock: the queue holds
    /// plain data, and a lost signal is better than a second panic.
    fn lock(&self) -> std::sync::MutexGuard<'_, SignalQueueState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SignalSender {
    /// Queue `sig`, replacing a waiting signal of the same kind. Never blocks on
    /// the bus: the lock is only ever held for a queue edit.
    pub fn send(&self, sig: BusSignal) -> Result<(), SignalQueueClosed> {
        let mut st = self.0.lock();
        if st.receiver_gone {
            return Err(SignalQueueClosed);
        }
        let kind = std::mem::discriminant(&sig);
        st.pending.retain(|p| std::mem::discriminant(p) != kind);
        st.pending.push_back(sig);
        drop(st);
        self.0.ready.notify_one();
        Ok(())
    }
}

impl Drop for SignalSender {
    fn drop(&mut self) {
        self.0.lock().sender_gone = true;
        self.0.ready.notify_all();
    }
}

impl SignalReceiver {
    /// The next signal, waiting for one if the queue is empty. `None` once the
    /// sender is gone and everything it queued has been taken.
    pub fn recv(&self) -> Option<BusSignal> {
        let mut st = self.0.lock();
        loop {
            if let Some(sig) = st.pending.pop_front() {
                return Some(sig);
            }
            if st.sender_gone {
                return None;
            }
            st = self.0.ready.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for SignalReceiver {
    fn drop(&mut self) {
        self.0.lock().receiver_gone = true;
    }
}

/// One toplevel's Windows1 record (spec §7.6). `output`/`states` are additive fields
/// the snapshot doesn't carry yet (single output; no maximize/minimize tracking) —
/// the property serializer emits them with today's constants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinRecord {
    pub id: u32,
    pub title: String,
    pub app_id: String,
    pub workspace: u32,
    pub focused: bool,
    /// Workspace-local logical rect (x, y, w, h) — best-effort, refreshed on the
    /// same coarse lifecycle events as the rest of the snapshot. Consumers draw
    /// rudimentary window minis from it (the app grid's workspace strip).
    pub geometry: (i32, i32, i32, i32),
    /// The client process's pid (0 = unknown). Lets the shell resolve a launch
    /// command for an app that has no `.desktop` entry.
    pub pid: u32,
    /// The connector the window is on ("DP-1"). Empty for a window on an inactive
    /// workspace, which is not on any screen to be on.
    pub output: String,
    /// "maximized" / "fullscreen" / "floating" / "tiled", as they apply.
    pub states: Vec<String>,
}

/// Lock-free snapshot the compositor keeps current so the bus thread can serve
/// reads (`GetSnapshot`, `ActiveWorkspace`) without touching compositor state.
pub struct SharedState {
    active: AtomicU32,
    /// Overview stage (0 HIDDEN / 1 WINDOW_PICKER / 2 APP_GRID-reserved), for the
    /// `Overview1.State` property read path.
    overview: AtomicU32,
    /// Focused window's bus id (0 = none), for the `Windows1.Focused` property.
    focused_window: AtomicU32,
    /// The Windows1 snapshot (all workspaces). A Mutex, not an atomic — but both
    /// sides only ever take it for a clone/compare-and-store, never across blocking
    /// work, so contention is bounded to microseconds.
    windows: std::sync::Mutex<Vec<WinRecord>>,
    /// The Outputs1 snapshot, pre-serialized JSON (see [`crate::displays::StateSnapshot`]).
    /// Same clone-out contract as `windows`.
    outputs_json: std::sync::Mutex<String>,
    /// GNOME-style reduced-animations policy (virtual/software GPU) — clients
    /// (the bar's slide-in, the wallpaper's zoom-settle) read it via the
    /// `Core1.ReducedAnimations` property and skip their entry animations.
    reduced_animations: std::sync::atomic::AtomicBool,
    /// Whether the compositor blurs behind shell surfaces right now, for the
    /// `Core1.BlurActive` property (see [`crate::blur`]).
    blur_active: std::sync::atomic::AtomicBool,
    /// Whether a screencast reads the screen right now, for the
    /// `Core1.ScreencastActive` property (see [`crate::screencopy::CastActivity`]).
    screencast_active: std::sync::atomic::AtomicBool,
    /// Number of workspaces (ids are positional: 0..count). Dynamic policy
    /// grows/shrinks it; the single writer is the compositor thread.
    workspace_count: AtomicU32,
    /// The current counting policy as JSON (`{"policy":"dynamic"}` /
    /// `{"policy":"fixed","count":n}`) — the settings page initializes its
    /// controls from this instead of guessing.
    workspace_policy_json: std::sync::Mutex<String>,
    /// Per-workspace layout modes ("floating"/"mixed"/...), for `Workspaces1.Layouts`.
    layouts: std::sync::Mutex<Vec<String>>,
    /// The effective pointer/keyboard settings read back off the hardware, as
    /// JSON (see [`crate::inputcfg::InputState`]) — what `Core1.GetInputState`
    /// serves. Same clone-out contract as `windows`.
    input_state_json: std::sync::Mutex<String>,
    /// The `Diagnostics1.GetStats` payload, published by the render paths at
    /// most four times a second. Served from here so that an UNPRIVILEGED
    /// caller — GetStats is deliberately open — can poll it without sending a
    /// command to the compositor thread; the command channel is unbounded and
    /// every other ungated read is answered the same way.
    stats_json: std::sync::Mutex<String>,
}

impl SharedState {
    pub fn new(active: u32, workspace_count: u32) -> Arc<Self> {
        Arc::new(Self {
            active: AtomicU32::new(active),
            input_state_json: std::sync::Mutex::new("{}".to_string()),
            stats_json: std::sync::Mutex::new(crate::perf::PerfStats::new().stats_json()),
            overview: AtomicU32::new(0),
            focused_window: AtomicU32::new(0),
            windows: std::sync::Mutex::new(Vec::new()),
            outputs_json: std::sync::Mutex::new(r#"{"backend":"none","outputs":[]}"#.to_string()),
            reduced_animations: std::sync::atomic::AtomicBool::new(false),
            blur_active: std::sync::atomic::AtomicBool::new(false),
            screencast_active: std::sync::atomic::AtomicBool::new(false),
            workspace_count: AtomicU32::new(workspace_count),
            workspace_policy_json: std::sync::Mutex::new(r#"{"policy":"dynamic"}"#.into()),
            layouts: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// Replace the published input-state JSON (compositor thread only).
    pub fn set_input_state_json(&self, json: String) {
        if let Ok(mut guard) = self.input_state_json.lock() {
            *guard = json;
        }
    }

    /// The published input state, or `{}` before the first device is seen.
    pub fn input_state_json(&self) -> String {
        self.input_state_json
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "{}".to_string())
    }

    /// Replace the published frame-timing stats (compositor thread only).
    pub fn set_stats_json(&self, json: String) {
        if let Ok(mut guard) = self.stats_json.lock() {
            *guard = json;
        }
    }

    /// The published frame-timing stats, as of the last painted frame.
    pub fn stats_json(&self) -> String {
        self.stats_json
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "{}".to_string())
    }

    pub fn set_layouts(&self, modes: Vec<String>) {
        if let Ok(mut guard) = self.layouts.lock() {
            *guard = modes;
        }
    }

    pub fn layouts_json(&self) -> String {
        self.layouts
            .lock()
            .map(|g| serde_json::to_string(&*g).unwrap_or_else(|_| "[]".into()))
            .unwrap_or_else(|_| "[]".into())
    }

    pub fn set_workspace_policy_json(&self, json: String) {
        if let Ok(mut guard) = self.workspace_policy_json.lock() {
            *guard = json;
        }
    }

    pub fn workspace_policy_json(&self) -> String {
        self.workspace_policy_json
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| r#"{"policy":"dynamic"}"#.into())
    }

    pub fn workspace_count(&self) -> u32 {
        self.workspace_count.load(Ordering::SeqCst)
    }

    pub fn set_workspace_count(&self, count: u32) {
        self.workspace_count.store(count, Ordering::SeqCst);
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

    /// The Windows1 snapshot for the property read path (clone-out, no state held).
    pub fn windows_snapshot(&self) -> Vec<WinRecord> {
        self.windows.lock().map(|w| w.clone()).unwrap_or_default()
    }

    pub fn focused_window(&self) -> u32 {
        self.focused_window.load(Ordering::SeqCst)
    }

    /// The Outputs1 snapshot for the read path (clone-out, no state held).
    pub fn outputs_snapshot(&self) -> String {
        self.outputs_json
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| r#"{"backend":"none","outputs":[]}"#.to_string())
    }

    /// Compositor (single writer): store the fresh outputs snapshot; returns
    /// whether it actually changed (so the caller only queues a signal for
    /// real changes). A poisoned lock degrades to "changed".
    pub fn set_reduced_animations(&self, on: bool) {
        self.reduced_animations
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn reduced_animations(&self) -> bool {
        self.reduced_animations
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Compositor (single writer): store whether blur is on.
    pub fn set_blur_active(&self, on: bool) {
        self.blur_active.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn blur_active(&self) -> bool {
        self.blur_active.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Compositor (single writer): store whether a screencast runs.
    pub fn set_screencast_active(&self, on: bool) {
        self.screencast_active.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn screencast_active(&self) -> bool {
        self.screencast_active.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn update_outputs(&self, next: String) -> bool {
        match self.outputs_json.lock() {
            Ok(mut cur) => {
                if *cur == next {
                    false
                } else {
                    *cur = next;
                    true
                }
            }
            Err(_) => true,
        }
    }

    /// Compositor (single writer): store the fresh snapshot + focused id, returning
    /// `(list_changed, focus_changed)` so the caller only queues signals for real
    /// changes. A poisoned lock (a panicking bus read can't happen — reads don't
    /// panic — but belt-and-suspenders) degrades to "changed".
    pub fn update_windows(&self, next: Vec<WinRecord>, focused: u32) -> (bool, bool) {
        let focus_changed = self.focused_window.swap(focused, Ordering::SeqCst) != focused;
        let changed = match self.windows.lock() {
            Ok(mut cur) => {
                if *cur == next {
                    false
                } else {
                    *cur = next;
                    true
                }
            }
            Err(_) => true,
        };
        (changed, focus_changed)
    }
}

fn to_fdo<E: std::fmt::Display>(e: E) -> zbus::fdo::Error {
    zbus::fdo::Error::Failed(e.to_string())
}

/// Authorize a PRIVILEGED (mutating) call: the sender must be a known shell
/// component (see [`crate::authz`]). Fails CLOSED — a vanished sender, a failed
/// pid lookup, or an unrecognized process all deny the call. Read-only members
/// (properties, `GetSnapshot`, signals) are NOT gated; the mutating verbs are.
///
/// This is the M0 stand-in for the Registry1 capability handshake
/// (shell-bus-api.md §5): instead of recorded per-component grants, the caller
/// is verified by process identity on every call.
async fn authorize_component(
    header: &zbus::message::Header<'_>,
    conn: &zbus::Connection,
) -> zbus::fdo::Result<u32> {
    let sender = header
        .sender()
        .ok_or_else(|| zbus::fdo::Error::AccessDenied("privileged call: missing sender".into()))?;
    let proxy = zbus::fdo::DBusProxy::new(conn).await.map_err(to_fdo)?;
    // dbus-broker and newer dbus-daemon pin the caller with a pidfd (`ProcessFD`), so
    // the /proc reads can be proven to be about the caller and not a process that
    // reused its pid. Older buses only give the bare pid, checked as before.
    if let Ok(creds) = proxy
        .get_connection_credentials(sender.to_owned().into())
        .await
    {
        if let Some(pidfd) = creds.process_fd() {
            use std::os::fd::AsFd;
            return match crate::authz::pidfd_allowed(pidfd.as_fd(), creds.process_id()) {
                Some(pid) => Ok(pid),
                None => {
                    tracing::warn!(%sender, pid = ?creds.process_id(), "shell bus: privileged call refused, not a shell component");
                    Err(zbus::fdo::Error::AccessDenied(
                        "privileged method: shell components only".into(),
                    ))
                }
            };
        }
    }
    let pid = proxy
        .get_connection_unix_process_id(sender.to_owned().into())
        .await
        .map_err(to_fdo)?;
    if crate::authz::pid_allowed(pid) {
        Ok(pid)
    } else {
        tracing::warn!(%sender, pid, "shell bus: privileged call refused — not a shell component");
        Err(zbus::fdo::Error::AccessDenied(
            "privileged method: shell components only".into(),
        ))
    }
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
    /// `ReducedAnimations` — true on virtual/software GPUs: shell components
    /// should skip entry animations (the compositor already jumps its own).
    #[zbus(property(emits_changed_signal = "false"))]
    fn reduced_animations(&self) -> bool {
        self.shared.reduced_animations()
    }

    /// `BlurActive` is true while the compositor blurs behind shell surfaces.
    /// That takes `shell.blur` on, a frame-time guard that has not turned blur
    /// off, a screen that drew a blurred backdrop, and no screen that cannot
    /// (see `crate::blur`). Shell surfaces keep their
    /// backgrounds close to opaque while it is false, so text stays readable
    /// over windows.
    #[zbus(property)]
    fn blur_active(&self) -> bool {
        self.shared.blur_active()
    }

    /// `ScreencastActive` is true while the screencast portal reads the screen
    /// through wlr-screencopy, and for about two seconds after it stops. The bar
    /// shows a recording indicator while it is true.
    #[zbus(property)]
    fn screencast_active(&self) -> bool {
        self.shared.screencast_active()
    }

    async fn get_snapshot(&self) -> zbus::fdo::Result<HashMap<String, OwnedValue>> {
        let mut map: HashMap<String, OwnedValue> = HashMap::new();
        map.insert(
            "active_workspace".to_string(),
            OwnedValue::try_from(Value::from(self.shared.active())).map_err(to_fdo)?,
        );
        map.insert(
            "workspaces".to_string(),
            OwnedValue::try_from(Value::from(
                (0..self.shared.workspace_count()).collect::<Vec<u32>>(),
            ))
            .map_err(to_fdo)?,
        );
        Ok(map)
    }

    /// `GetInputState() -> s` — the pointer and keyboard settings the hardware
    /// is ACTUALLY using right now, as JSON, read back off libinput rather than
    /// echoed from the config file. The settings app renders Mouse & Touchpad
    /// from this so its switches show the real per-device defaults instead of
    /// guessing at a universal one that doesn't exist.
    ///
    /// Unprivileged: it reveals only the user's own pointer preferences, which
    /// any peer that can read `~/.config` already has.
    #[zbus(name = "GetInputState")]
    async fn get_input_state(&self) -> String {
        self.shared.input_state_json()
    }

    /// `ReloadInput()` — re-read the `input` section of config.json and apply it
    /// to the pointing devices and the keyboard's repeat info. The settings app
    /// calls this after every write so a slider drag is felt immediately; the
    /// Core re-reads the file itself rather than trusting a payload, so the file
    /// on disk stays the single source of truth.
    ///
    /// PRIVILEGED: shell components only. An arbitrary bus peer must not be able
    /// to make the compositor do file I/O in a loop, and — since the settings it
    /// re-reads include pointer acceleration — must not be able to reset the
    /// user's input mid-gesture.
    async fn reload_input(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx.send(DbusCmd::ReloadInput).map_err(to_fdo)?;
        Ok(())
    }

    /// Ask the shell to exit cleanly (M0: quits the compositor, which ends the session;
    /// real power management is later). Marshals to the compositor thread and returns —
    /// never stops the loop from the zbus thread. PRIVILEGED: shell components only
    /// (an arbitrary bus peer must not end the session).
    async fn quit(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx.send(DbusCmd::Quit).map_err(to_fdo)?;
        Ok(())
    }

    /// `OpenScreenshotUI()` — ask the Core to open the screenshot UI (the-shot). The
    /// Core must spawn it so it inherits the private control fd; a bar button (or the
    /// PrintScreen key) triggers this. The caller receives no capture capability — only
    /// the UI appears, and the user chooses whether to capture. PRIVILEGED: shell
    /// components only (an unprivileged peer could fork-bomb the-shot on the
    /// compositor thread by looping this).
    #[zbus(name = "OpenScreenshotUI")] // zbus would otherwise emit "OpenScreenshotUi"
    async fn open_screenshot_ui(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx
            .send(DbusCmd::OpenScreenshotUI)
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `Confirm(s title, s body)` — pop a system-modal confirm dialog (the-prompt). The
    /// Core spawns the-prompt so it can claim the un-spoofable modal role (S2).
    ///
    /// Authorized shell components (the strict gjs+script check, same as the other
    /// mutators) may raise it — e.g. the bar's power menu confirming logout/reboot.
    /// Arbitrary same-user apps stay locked out (an open Confirm would otherwise be a
    /// phishing surface: authentic-looking modal, attacker-chosen text, input grab);
    /// `THESHELL_DEV_BUS_CONFIRM=1` remains as the dev/verification hatch.
    ///
    /// Returns the user's decision: `confirm`, `cancel`, or `timeout`. The call blocks
    /// until the modal is dismissed (S3 consumers — polkit auth, portal consent — need the
    /// answer, not fire-and-forget). A failed spawn resolves to `cancel` so the caller
    /// never hangs.
    async fn confirm(
        &self,
        title: &str,
        body: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        if std::env::var_os("THESHELL_DEV_BUS_CONFIRM").is_none() {
            authorize_component(&header, conn).await?;
        }
        // Bounded(1): the Core sends exactly one decision. Awaiting recv() parks this bus
        // task (not the compositor thread) until the modal resolves.
        let (reply, rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::Confirm {
                title: title.to_string(),
                body: body.to_string(),
                reply,
                mode: PromptMode::Confirm,
            })
            .map_err(to_fdo)?;
        // Sender dropped without a value (Core torn down) → treat as cancel.
        Ok(rx.recv().await.unwrap_or_else(|_| "cancel".to_string()))
    }

    /// `Screenshot(s name) → s path` — render the current scene offscreen and write
    /// `$XDG_RUNTIME_DIR/theshell/screenshots/<name>.png`; returns the full path. The
    /// name must be a bare filename (no '/', no '..') — the target directory is FIXED
    /// and user-private, so a bus peer (e.g. a sandboxed app with session-bus access)
    /// can never point the compositor at an arbitrary file to overwrite. A dev/agent
    /// tool (the host compositor can't capture the nested session for us).
    ///
    /// FIRE-AND-FORGET: the reply is the path the file WILL land at, sent before the
    /// render happens (the compositor thread must never block a bus reply). On a
    /// failed render/encode/write the file simply never appears and the reason is in
    /// the Core's log — poll for the file with a timeout.
    async fn screenshot(&self, name: &str) -> zbus::fdo::Result<String> {
        // The session-bus screenshot methods are a DEV/verification escape hatch,
        // OFF by default: in production captures go through the private control channel
        // (fd-gated, see src/control.rs), so no session-bus peer can capture window
        // pixels. THESHELL_DEV_BUS_SCREENSHOT=1 re-enables them for smoke tests.
        if std::env::var_os("THESHELL_DEV_BUS_SCREENSHOT").is_none() {
            return Err(zbus::fdo::Error::Failed(
                "session-bus screenshots are disabled; use the private control channel".into(),
            ));
        }
        if name.is_empty() || name.contains('/') || name.contains("..") {
            return Err(zbus::fdo::Error::InvalidArgs(
                "name must be a bare filename (no '/', no '..')".into(),
            ));
        }
        let Some(path) = crate::screenshot::path_for(name) else {
            return Err(zbus::fdo::Error::Failed(
                "XDG_RUNTIME_DIR is unset; screenshots are unavailable".into(),
            ));
        };
        self.cmd_tx
            .send(DbusCmd::Screenshot {
                name: name.to_string(),
                output: None,
            })
            .map_err(to_fdo)?;
        Ok(path.display().to_string())
    }

    /// `ScreenshotArea(i x, i y, i w, i h, s name) → s path` — the Screenshot
    /// contract, cropped to a logical region (same private directory, same
    /// FIRE-AND-FORGET semantics: the reply is where the file WILL land; a region
    /// partially outside the output is clamped, one fully outside produces no file
    /// at all — poll with a timeout, reason in the Core's log).
    async fn screenshot_area(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        name: &str,
    ) -> zbus::fdo::Result<String> {
        // The session-bus screenshot methods are a DEV/verification escape hatch,
        // OFF by default: in production captures go through the private control channel
        // (fd-gated, see src/control.rs), so no session-bus peer can capture window
        // pixels. THESHELL_DEV_BUS_SCREENSHOT=1 re-enables them for smoke tests.
        if std::env::var_os("THESHELL_DEV_BUS_SCREENSHOT").is_none() {
            return Err(zbus::fdo::Error::Failed(
                "session-bus screenshots are disabled; use the private control channel".into(),
            ));
        }
        if name.is_empty() || name.contains('/') || name.contains("..") {
            return Err(zbus::fdo::Error::InvalidArgs(
                "name must be a bare filename (no '/', no '..')".into(),
            ));
        }
        if w <= 0 || h <= 0 {
            return Err(zbus::fdo::Error::InvalidArgs(
                "region must have positive size".into(),
            ));
        }
        let Some(path) = crate::screenshot::path_for(name) else {
            return Err(zbus::fdo::Error::Failed(
                "XDG_RUNTIME_DIR is unset; screenshots are unavailable".into(),
            ));
        };
        self.cmd_tx
            .send(DbusCmd::ScreenshotArea {
                x,
                y,
                w,
                h,
                name: name.to_string(),
            })
            .map_err(to_fdo)?;
        Ok(path.display().to_string())
    }

    /// `ScreenshotWindow(u id, s name) → s path` — cropped to the window's current
    /// geometry (Windows1 ids). Same contract as Screenshot otherwise.
    async fn screenshot_window(&self, id: u32, name: &str) -> zbus::fdo::Result<String> {
        // The session-bus screenshot methods are a DEV/verification escape hatch,
        // OFF by default: in production captures go through the private control channel
        // (fd-gated, see src/control.rs), so no session-bus peer can capture window
        // pixels. THESHELL_DEV_BUS_SCREENSHOT=1 re-enables them for smoke tests.
        if std::env::var_os("THESHELL_DEV_BUS_SCREENSHOT").is_none() {
            return Err(zbus::fdo::Error::Failed(
                "session-bus screenshots are disabled; use the private control channel".into(),
            ));
        }
        if name.is_empty() || name.contains('/') || name.contains("..") {
            return Err(zbus::fdo::Error::InvalidArgs(
                "name must be a bare filename (no '/', no '..')".into(),
            ));
        }
        let Some(path) = crate::screenshot::path_for(name) else {
            return Err(zbus::fdo::Error::Failed(
                "XDG_RUNTIME_DIR is unset; screenshots are unavailable".into(),
            ));
        };
        self.cmd_tx
            .send(DbusCmd::ScreenshotWindow {
                id,
                name: name.to_string(),
            })
            .map_err(to_fdo)?;
        Ok(path.display().to_string())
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
    /// active workspace and emits `ActiveChanged`. PRIVILEGED: shell components only.
    async fn activate(
        &self,
        id: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx.send(DbusCmd::Activate(id)).map_err(to_fdo)?;
        Ok(())
    }

    /// `SetLayout(u workspace, s mode)` — switch a workspace's layout mode.
    /// `mode` is one of `"floating"`, `"tiled"` (later: `"mixed"`, `"rows"`); an
    /// unknown mode is rejected with `InvalidArgs`. Like `Activate`, the call only
    /// marshals a [`DbusCmd`] to the compositor thread, which applies it.
    /// PRIVILEGED: shell components only.
    async fn set_layout(
        &self,
        workspace: u32,
        mode: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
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

    /// Read-only `WorkspaceCount: u` — live count under the current policy.
    /// Derived (`EmitsChangedSignal=false`); updates come via `WorkspacesChanged`.
    #[zbus(property(emits_changed_signal = "false"))]
    fn workspace_count(&self) -> u32 {
        self.shared.workspace_count()
    }

    /// Read-only `Policy: s` — the counting policy as JSON
    /// (`{"policy":"dynamic"}` / `{"policy":"fixed","count":n}`). Derived;
    /// re-read after `WorkspacesChanged`.
    #[zbus(property(emits_changed_signal = "false"))]
    fn policy(&self) -> String {
        self.shared.workspace_policy_json()
    }

    /// `SetPolicy(s mode, u count)` — `mode` ∈ `dynamic|fixed`; `count` is the
    /// fixed size (ignored for dynamic; clamped 1..=16). Persisted. PRIVILEGED.
    async fn set_policy(
        &self,
        mode: &str,
        count: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        let policy = match mode {
            "dynamic" => crate::workspace::WorkspacePolicy::Dynamic,
            "fixed" => crate::workspace::WorkspacePolicy::Fixed {
                count: count.clamp(1, 16) as usize,
            },
            _ => {
                return Err(zbus::fdo::Error::InvalidArgs(
                    "mode must be 'dynamic' or 'fixed'".into(),
                ))
            }
        };
        self.cmd_tx
            .send(DbusCmd::SetWorkspacePolicy(policy))
            .map_err(to_fdo)?;
        Ok(())
    }

    /// Read-only `Layouts: s` — per-workspace layout modes as a JSON array
    /// (`["mixed","floating",...]`, index = workspace). Derived
    /// (`EmitsChangedSignal=false`); re-read after `LayoutsChanged`.
    #[zbus(property(emits_changed_signal = "false"))]
    fn layouts(&self) -> String {
        self.shared.layouts_json()
    }

    /// `ActiveChanged(u id)` — fired by the compositor via [`emit_active_changed`].
    #[zbus(signal)]
    async fn active_changed(emitter: &SignalEmitter<'_>, id: u32) -> zbus::Result<()>;

    /// `WorkspacesChanged(u count)` — the workspace count changed.
    #[zbus(signal)]
    async fn workspaces_changed(emitter: &SignalEmitter<'_>, count: u32) -> zbus::Result<()>;

    /// `LayoutsChanged(s json)` — a workspace's layout mode (or the set) changed.
    #[zbus(signal)]
    async fn layouts_changed(emitter: &SignalEmitter<'_>, layouts: &str) -> zbus::Result<()>;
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

    /// `Toggle()` — HIDDEN <-> WINDOW_PICKER, animated. PRIVILEGED: shell
    /// components only.
    async fn toggle(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx.send(DbusCmd::OverviewToggle).map_err(to_fdo)?;
        Ok(())
    }

    /// `SetState(u state, b animate)` — jump to a stage (0 HIDDEN / 1 WINDOW_PICKER /
    /// 2 APP_GRID; the grid client coordinates through this + StateChanged).
    /// PRIVILEGED: shell components only.
    async fn set_state(
        &self,
        state: u32,
        animate: bool,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        if state > 2 {
            return Err(zbus::fdo::Error::InvalidArgs(
                "states: 0 HIDDEN, 1 WINDOW_PICKER, 2 APP_GRID".into(),
            ));
        }
        self.cmd_tx
            .send(DbusCmd::OverviewSet { state, animate })
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `ShowAppGrid()` — jump straight to the APP_GRID stage. PRIVILEGED: shell
    /// components only.
    async fn show_app_grid(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx
            .send(DbusCmd::OverviewSet {
                state: 2,
                animate: true,
            })
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `GridLayout() → a{si}`: where the app grid client lays out its parts, in
    /// its own surface coordinates (it covers its whole screen): `searchX`,
    /// `searchY`, `searchW`, `searchH` (the search field, where the window picker
    /// draws its own), `rowY`, `rowH` (the band the compositor draws the
    /// workspace row in; the client keeps it see-through), `bodyY` (where the
    /// icons start), `left`, `right`, `bottom` (bars to keep clear of), `width`,
    /// `height`, `cards` (how many workspace cards the row has) with `cardX<i>`,
    /// `cardY<i>`, `cardW<i>`, `cardH<i>` for each (what a click or a dropped app
    /// lands on), and `animMs` (how long a stage change takes, so the client
    /// stays mapped through its fade-out). PRIVILEGED: shell components only.
    async fn grid_layout(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<HashMap<String, i32>> {
        authorize_component(&header, conn).await?;
        let (reply, rx) = async_channel::bounded(1);
        self.cmd_tx.send(DbusCmd::GridLayout { reply }).map_err(to_fdo)?;
        rx.recv()
            .await
            .map_err(|_| zbus::fdo::Error::Failed("compositor unavailable".into()))
    }

    /// `StateChanged(u state, d progress)` — fired by the compositor on stage changes
    /// via [`emit_overview_changed`]. `progress` is always 1.0 (one emission per
    /// change): the compositor draws the app grid client's fade and slide itself.
    #[zbus(signal)]
    async fn state_changed(
        emitter: &SignalEmitter<'_>,
        state: u32,
        progress: f64,
    ) -> zbus::Result<()>;
}

//
// org.theshell.Windows1 @ /org/theshell/Windows  (shell-bus-api.md §7.6)
//

struct Windows1 {
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
}

#[zbus::interface(name = "org.theshell.Windows1")]
impl Windows1 {
    /// `Windows: aa{sv}` — every toplevel across every workspace. Metadata only
    /// (thumbnails are a Wayland-plane concern, per the spec).
    /// Derived state: `EmitsChangedSignal=false`, live updates via `Changed`.
    #[zbus(property(emits_changed_signal = "false"))]
    fn windows(&self) -> Vec<HashMap<String, OwnedValue>> {
        self.shared
            .windows_snapshot()
            .into_iter()
            .filter_map(|w| {
                let mut m: HashMap<String, OwnedValue> = HashMap::new();
                m.insert("id".into(), OwnedValue::try_from(Value::from(w.id)).ok()?);
                m.insert(
                    "title".into(),
                    OwnedValue::try_from(Value::from(w.title)).ok()?,
                );
                m.insert(
                    "app_id".into(),
                    OwnedValue::try_from(Value::from(w.app_id)).ok()?,
                );
                m.insert(
                    "workspace".into(),
                    OwnedValue::try_from(Value::from(w.workspace)).ok()?,
                );
                m.insert(
                    "output".into(),
                    OwnedValue::try_from(Value::from(w.output)).ok()?,
                );
                m.insert(
                    "focused".into(),
                    OwnedValue::try_from(Value::from(w.focused)).ok()?,
                );
                m.insert(
                    "states".into(),
                    OwnedValue::try_from(Value::from(w.states)).ok()?,
                );
                m.insert(
                    "geometry".into(),
                    OwnedValue::try_from(Value::from(w.geometry)).ok()?,
                );
                // The client's pid (0 = unknown): the dock resolves a relaunch
                // command from it for apps with no .desktop entry.
                m.insert(
                    "pid".into(),
                    OwnedValue::try_from(Value::from(w.pid)).ok()?,
                );
                Some(m)
            })
            .collect()
    }

    /// `Focused: u` — the focused window's id (0 = none). Same non-caching contract.
    #[zbus(property(emits_changed_signal = "false"))]
    fn focused(&self) -> u32 {
        self.shared.focused_window()
    }

    /// `Activate(u id, u timestamp)` — focus the window, switching workspaces if
    /// needed. The timestamp is spec-reserved for focus-stealing prevention.
    /// PRIVILEGED: shell components only (an arbitrary peer must not steal focus —
    /// see the modal isolation guarantee in src/state.rs).
    async fn activate(
        &self,
        id: u32,
        _timestamp: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx.send(DbusCmd::FocusWindow(id)).map_err(to_fdo)?;
        Ok(())
    }

    /// `ReplaceWhenMapped(u placeholder, s token, s app_id, u pid)`: the caller's window
    /// `placeholder` stands in for an app it just launched with xdg-activation
    /// `token` (and, failing that, the desktop or app id `app_id`). When that app's
    /// first toplevel maps it takes the placeholder's place in the layout and the
    /// placeholder is asked to close. Either string may be empty; both are capped.
    /// PRIVILEGED: shell components only.
    async fn replace_when_mapped(
        &self,
        placeholder: u32,
        token: &str,
        app_id: &str,
        launched_pid: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        let caller_pid = authorize_component(&header, conn).await?;
        if token.len() > 256 || app_id.len() > 256 {
            return Err(zbus::fdo::Error::InvalidArgs("token or app id too long".into()));
        }
        self.cmd_tx
            .send(DbusCmd::ReplaceWhenMapped {
                placeholder,
                token: token.to_string(),
                app_id: app_id.to_string(),
                launched_pid,
                caller_pid,
            })
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `Close(u id)` — ask the window to close (a request, not a kill).
    /// PRIVILEGED: shell components only (cross-app integrity).
    async fn close(
        &self,
        id: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx.send(DbusCmd::CloseWindow(id)).map_err(to_fdo)?;
        Ok(())
    }

    /// `MoveToWorkspace(u id, u ws)` — relocate a window to another workspace (the
    /// same operation as dropping its miniature on a workspace in the overview).
    /// PRIVILEGED: shell components only.
    async fn move_to_workspace(
        &self,
        id: u32,
        ws: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        // No range check here: the count changes on the compositor thread and
        // signals are async — a caller acting on a fresh WorkspacesChanged
        // could still be rejected against a stale snapshot. The compositor
        // validates authoritatively (and logs) anyway.
        self.cmd_tx
            .send(DbusCmd::MoveWindow { id, ws })
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `SetState(u id, s state, b value)` — `minimized`, `maximized` or
    /// `fullscreen`, on or off, applied as if the window had asked for it itself
    /// (so the same layout rules apply). Any other state name is refused.
    /// PRIVILEGED: shell components only.
    async fn set_state(
        &self,
        id: u32,
        state: &str,
        value: bool,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        // The state names are public; checking them first costs an unauthorised
        // caller nothing and lets the contract test cover both answers.
        if !matches!(state, "minimized" | "maximized" | "fullscreen") {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "unknown window state {state:?}; one of minimized|maximized|fullscreen"
            )));
        }
        authorize_component(&header, conn).await?;
        self.cmd_tx
            .send(DbusCmd::SetWindowState {
                id,
                state: state.to_string(),
                value,
            })
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `Changed()` — the window list (or any window's metadata) changed; re-read
    /// the `Windows` property.
    #[zbus(signal)]
    async fn changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// `FocusChanged(u id)` — keyboard focus moved (0 = none).
    #[zbus(signal)]
    async fn focus_changed(emitter: &SignalEmitter<'_>, id: u32) -> zbus::Result<()>;
}

//
// org.theshell.Outputs1 @ /org/theshell/Outputs  (shell-bus-api.md §7.4)
//

struct Outputs1 {
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
}

#[zbus::interface(name = "org.theshell.Outputs1")]
impl Outputs1 {
    /// `GetState() → s` — the full display state as JSON (see
    /// `crate::displays::StateSnapshot`): per output the connector name, the
    /// monitor's EDID identity (make/model/serial), geometry, the current mode,
    /// EVERY available mode, orientation, enabled, mirror target, and primary.
    /// JSON (not `aa{sv}`) deliberately: the payload nests (mode lists), every
    /// consumer in this shell speaks JSON, and the schema can grow without
    /// re-marshalling. Read path: served from the compositor-maintained
    /// snapshot, not gated.
    async fn get_state(&self) -> String {
        self.shared.outputs_snapshot()
    }

    /// `Apply(s config_json) → s` — reconfigure outputs. The payload is
    /// `{"outputs":[{name, mode?{width,height,refresh_mhz}, position?[x,y],
    /// orientation?, enabled?, mirror_of?, primary?}]}`; outputs omitted from
    /// the request keep their current configuration. Returns `"ok"` or
    /// `"error: <reason>"` (validation happens on the compositor thread against
    /// live state). A successful apply persists the arrangement for THIS set of
    /// monitors (EDID-keyed), so it is restored whenever the same monitors are
    /// seen again — whatever ports they're on. PRIVILEGED: shell components
    /// only (an arbitrary peer must not black out or rearrange the desktop).
    async fn apply(
        &self,
        config_json: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        authorize_component(&header, conn).await?;
        // Size cap: this string is parsed on the compositor thread.
        if config_json.len() > 64 * 1024 {
            return Err(zbus::fdo::Error::InvalidArgs("config too large".into()));
        }
        let (reply, rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::ApplyOutputs {
                config_json: config_json.to_string(),
                reply,
            })
            .map_err(to_fdo)?;
        // Sender dropped without a value (Core torn down) → report failure.
        Ok(rx
            .recv()
            .await
            .unwrap_or_else(|_| "error: compositor unavailable".to_string()))
    }

    /// `Confirm() → s` — keep a confirm-gated `Apply` (`{"confirm":true}`):
    /// cancels the compositor's revert watchdog and persists the arrangement.
    /// `"ok"` or `"error: nothing to confirm"`. PRIVILEGED.
    async fn confirm(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        authorize_component(&header, conn).await?;
        let (reply, rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::ConfirmOutputs { reply })
            .map_err(to_fdo)?;
        Ok(rx
            .recv()
            .await
            .unwrap_or_else(|_| "error: compositor unavailable".to_string()))
    }

    /// `Revert() → s` — restore the last confirmed configuration immediately
    /// (the watchdog would do the same at its timeout). PRIVILEGED.
    async fn revert(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        authorize_component(&header, conn).await?;
        let (reply, rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::RevertOutputs { reply })
            .map_err(to_fdo)?;
        Ok(rx
            .recv()
            .await
            .unwrap_or_else(|_| "error: compositor unavailable".to_string()))
    }

    /// `Changed()` — hotplug / mode / layout / mirror change; re-fetch GetState.
    #[zbus(signal)]
    async fn changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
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
        .serve_at(
            OVERVIEW_PATH,
            Overview1 {
                shared: shared.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        )?
        .serve_at(
            WINDOWS_PATH,
            Windows1 {
                shared: shared.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        )?
        .serve_at(
            OUTPUTS_PATH,
            Outputs1 {
                shared: shared.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        )?
        .serve_at(DIAGNOSTICS_PATH, Diagnostics1 { cmd_tx, shared })?
        .build()
}

/// `org.theshell.Diagnostics1` — frame-timing diagnostics. Read-only stats are
/// unprivileged (nothing sensitive: fps + render durations) and, BECAUSE they
/// are unprivileged, served from a snapshot: a method any session-bus peer may
/// call must not be able to queue work on the compositor thread. The HUD toggle
/// is privileged like every other stage-changing call.
struct Diagnostics1 {
    cmd_tx: Sender<DbusCmd>,
    shared: Arc<SharedState>,
}

#[zbus::interface(name = "org.theshell.Diagnostics1")]
impl Diagnostics1 {
    /// `GetStats() → s` — `{"backend","fps","frame_ms_avg","frame_ms_max",
    /// "frames_total","damage_skips","window_frames"}`, as published by the
    /// render path after the last painted frame (refreshed at most every
    /// 250 ms while frames are painted; unchanged while the screen is idle).
    async fn get_stats(&self) -> zbus::fdo::Result<String> {
        Ok(self.shared.stats_json())
    }

    /// `SetHud(b enabled)` — draw (or drop) the on-screen fps/frame-time line.
    /// PRIVILEGED: shell components only.
    async fn set_hud(
        &self,
        enabled: bool,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx
            .send(DbusCmd::SetPerfHud(enabled))
            .map_err(to_fdo)?;
        Ok(())
    }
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

/// Emit `PropertiesChanged` for `org.theshell.Core1.BlurActive` (bus-emit thread only).
pub fn emit_blur_active_changed(conn: &Connection) -> zbus::Result<()> {
    let object_server = conn.object_server();
    let iface = object_server.interface::<_, Core1>(CORE_PATH)?;
    zbus::block_on(async {
        let core = iface.get();
        core.blur_active_changed(iface.signal_emitter()).await
    })
}

/// Emit `PropertiesChanged` for `org.theshell.Core1.ScreencastActive` (bus-emit thread only).
pub fn emit_screencast_active_changed(conn: &Connection) -> zbus::Result<()> {
    let object_server = conn.object_server();
    let iface = object_server.interface::<_, Core1>(CORE_PATH)?;
    zbus::block_on(async {
        let core = iface.get();
        core.screencast_active_changed(iface.signal_emitter()).await
    })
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

/// Emit `org.theshell.Workspaces1.WorkspacesChanged(count)` — bus-emit thread only.
pub fn emit_workspaces_changed(conn: &Connection, count: u32) -> zbus::Result<()> {
    let object_server = conn.object_server();
    let iface = object_server.interface::<_, Workspaces1>(WORKSPACES_PATH)?;
    zbus::block_on(Workspaces1::workspaces_changed(
        iface.signal_emitter(),
        count,
    ))
}

/// Emit `org.theshell.Workspaces1.LayoutsChanged(json)` — bus-emit thread only.
pub fn emit_layouts_changed(conn: &Connection, layouts: &str) -> zbus::Result<()> {
    let object_server = conn.object_server();
    let iface = object_server.interface::<_, Workspaces1>(WORKSPACES_PATH)?;
    zbus::block_on(Workspaces1::layouts_changed(iface.signal_emitter(), layouts))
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

/// Emit `org.theshell.Windows1.Changed` from outside a handler (bus-emit thread only).
pub fn emit_windows_changed(conn: &Connection) -> zbus::Result<()> {
    let object_server = conn.object_server();
    let iface = object_server.interface::<_, Windows1>(WINDOWS_PATH)?;
    zbus::block_on(Windows1::changed(iface.signal_emitter()))
}

/// Emit `org.theshell.Windows1.FocusChanged(id)` (bus-emit thread only).
pub fn emit_focus_changed(conn: &Connection, id: u32) -> zbus::Result<()> {
    let object_server = conn.object_server();
    let iface = object_server.interface::<_, Windows1>(WINDOWS_PATH)?;
    zbus::block_on(Windows1::focus_changed(iface.signal_emitter(), id))
}

/// Emit `org.theshell.Outputs1.Changed` (bus-emit thread only).
pub fn emit_outputs_changed(conn: &Connection) -> zbus::Result<()> {
    let object_server = conn.object_server();
    let iface = object_server.interface::<_, Outputs1>(OUTPUTS_PATH)?;
    zbus::block_on(Outputs1::changed(iface.signal_emitter()))
}

#[cfg(test)]
mod signal_queue_tests {
    use super::{signal_queue, BusSignal};

    fn drain(rx: &super::SignalReceiver, n: usize) -> Vec<String> {
        (0..n).map(|_| format!("{:?}", rx.recv().unwrap())).collect()
    }

    #[test]
    fn a_newer_signal_replaces_a_waiting_one_of_the_same_kind() {
        let (tx, rx) = signal_queue();
        for _ in 0..1000 {
            tx.send(BusSignal::WindowsChanged).unwrap();
        }
        tx.send(BusSignal::FocusChanged(1)).unwrap();
        tx.send(BusSignal::FocusChanged(7)).unwrap();
        drop(tx);
        // A thousand Changed while the bus was busy are one Changed, and only the
        // latest focus is worth sending.
        assert_eq!(drain(&rx, 2), ["WindowsChanged", "FocusChanged(7)"]);
        assert!(rx.recv().is_none());
    }

    #[test]
    fn the_queue_holds_one_signal_per_kind_in_latest_change_order() {
        let (tx, rx) = signal_queue();
        tx.send(BusSignal::ActiveChanged(1)).unwrap();
        tx.send(BusSignal::WindowsChanged).unwrap();
        tx.send(BusSignal::ActiveChanged(2)).unwrap();
        tx.send(BusSignal::OutputsChanged).unwrap();
        drop(tx);
        assert_eq!(
            drain(&rx, 3),
            ["WindowsChanged", "ActiveChanged(2)", "OutputsChanged"]
        );
        assert!(rx.recv().is_none());
    }

    #[test]
    fn send_fails_once_the_emit_thread_is_gone() {
        let (tx, rx) = signal_queue();
        drop(rx);
        assert!(tx.send(BusSignal::WindowsChanged).is_err());
    }

    #[test]
    fn recv_wakes_for_a_signal_from_another_thread() {
        let (tx, rx) = signal_queue();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            tx.send(BusSignal::WorkspacesChanged(3)).unwrap();
        });
        assert_eq!(format!("{:?}", rx.recv().unwrap()), "WorkspacesChanged(3)");
        t.join().unwrap();
        assert!(rx.recv().is_none());
    }
}
