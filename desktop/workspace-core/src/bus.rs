//! The minimal "Shell Bus" — the `zbus` <-> `calloop` bridge.
//!
//! It can be used **in isolation**, without the compositor (see `src/bin/bus-probe.rs`).
//!
//! ## Threading model (the niri pattern)
//! - The compositor runs single-threaded on `calloop`; its `LoopHandle` is **not
//!   `Send`**, so no compositor state crosses threads.
//! - A **background thread** builds the [`zbus::Connection`] inside
//!   [`zbus::block_on`] and stays in there. That thread runs the connection: it
//!   reads the socket and answers the method calls.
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
//! `HashMap<String, OwnedVariant>`, `SignalEmitter`, the
//! `object_server().interface::<_, I>(path)` emit path) were verified against
//! zbus 6.9.0.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::Arc;

use futures_lite::StreamExt;
use smithay::reexports::calloop::channel::Sender;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, OwnedVariant, Variant};

/// The well-known bus name the Core owns.
pub const BUS_NAME: &str = "org.workspacedesktop.Core";
pub const CORE_PATH: &str = "/org/workspacedesktop/Core";
pub const WORKSPACES_PATH: &str = "/org/workspacedesktop/Workspaces";
pub const OVERVIEW_PATH: &str = "/org/workspacedesktop/Overview";
pub const WINDOWS_PATH: &str = "/org/workspacedesktop/Windows";
pub const OUTPUTS_PATH: &str = "/org/workspacedesktop/Outputs";
pub const DIAGNOSTICS_PATH: &str = "/org/workspacedesktop/Diagnostics";

/// Which trusted system-modal UI the Core should spawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptMode {
    Confirm,
    Info,
    Secret,
    VisibleInput,
}

/// A bar's screen (its connector) and its place on it, in logical pixels:
/// x, y, width and height.
pub type BarPlace = (String, i32, i32, i32, i32);

/// Commands the bus thread marshals to the compositor thread.
#[derive(Debug, Clone)]
pub enum DbusCmd {
    MemoryWarning(std::sync::Arc<crate::memory::Warning>, bool),
    MemoryClose(
        Arc<crate::memory::Warning>,
        Vec<(u32, Arc<std::os::fd::OwnedFd>)>,
        bool,
        std::sync::mpsc::Sender<bool>,
    ),
    MemoryNews(Arc<crate::memory::Warning>, crate::memory::News),
    MemoryReady,
    AgentsChanged,
    AgentFrame,
    AgentWatch(
        String,
        String,
        async_channel::Sender<Result<(), &'static str>>,
    ),
    Lock,
    IdleOwners(u64, crate::idle::PortalHolds),
    /// workspace-portal read the icon theme from GNOME's settings. `None`: no theme.
    IconTheme(Option<String>),
    /// A portal opens a window for a program.
    DialogCalled(crate::dialogs::Call),
    /// What the X11 windows of the program behind that call are called.
    DialogClasses(u64, std::collections::HashSet<String>),
    /// That call is over.
    DialogGone(u64),
    LockerGone(smithay::reexports::wayland_server::backend::ClientId),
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
    /// `Core1.RunFile(path, env)`: run the file at `path` as a program on the
    /// Core's display, through the exec step that never falls back to a shell
    /// (see `crate::runfile`). `env` holds only the activation token. `reply`
    /// gets the started process's pid, or 0 when nothing started.
    RunFile {
        path: std::path::PathBuf,
        env: Vec<(String, String)>,
        reply: async_channel::Sender<u32>,
    },
    /// `Core1.LaunchFailed(failure)`: an app the shell started ended before it
    /// showed a window (see [`crate::launchfail`]).
    LaunchFailed(Box<crate::launchfail::Failure>),
    /// `Core1.NoteLaunch(pid, output)`: the shell started process `pid` from
    /// screen `output` (empty: the screen under the pointer now).
    NoteLaunch {
        pid: u32,
        output: String,
    },
    /// `Core1.OpenScreenshotUI` — spawn workspace-shot (or activate the resident instance).
    /// The Core must be the one to spawn it, so workspace-shot inherits the private control fd
    /// (captures live only there). The caller gets no capability — only a UI appears.
    OpenScreenshotUI,
    /// Bless (`grant: true`) or clear (`grant: false`) the system modal by its secret,
    /// per-spawn layer-surface namespace `ns` (S2). Reachable ONLY over the private control
    /// channel (from a Core-spawned workspace-prompt). Clearing also requires the matching token,
    /// so no other channel holder can drop an unrelated prompt's input isolation.
    SetModal {
        ns: String,
        grant: bool,
    },
    /// `Core1.Confirm(title, body)` — spawn workspace-prompt to show a system-modal confirm.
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
        /// The process that polkit asks for a password for.
        asker: Option<u32>,
    },
    /// Cancel the trusted prompt that answers the request holding this reply channel.
    /// Reachable only from the portal's inherited capability channel, used for polkit's
    /// `CancelAuthentication` contract. A weak handle, so it never keeps the request's
    /// channel open; once the request was answered (refused because another prompt is
    /// up, say) it no longer upgrades and the cancel does nothing.
    CancelPrompt(async_channel::WeakSender<String>),
    /// workspace-prompt reported the user's decision over its control channel
    /// (`RESULT <choice> <namespace>`). Routed to the pending [`Confirm`](Self::Confirm)
    /// reply only if `ns` matches the currently-granted modal (so a superseded prompt's
    /// stale decision can't resolve a different prompt's request).
    ModalResult {
        choice: String,
        ns: String,
    },
    /// workspace-prompt submitted a masked secret (`SECRET <base64> <namespace>`, password mode).
    /// `secret_b64` stays base64 — the Core RELAYS it to the pending confirm reply as
    /// `SECRET:<base64>` and never decodes, logs, or persists the plaintext. Token-matched
    /// like [`ModalResult`](Self::ModalResult).
    ModalSecret {
        secret_b64: String,
        ns: String,
    },
    /// A prompt's control channel closed (its process exited). Sent by the serve thread on
    /// EOF, AFTER any `RESULT` it read (same thread → in-order), carrying the prompt's token.
    /// The Core resolves the still-pending confirm to `cancel` only if the token still
    /// matches — so a decision that was already delivered isn't overwritten, and a crash with
    /// no decision can't hang the caller. Ordering the fallback here (not on process-reap)
    /// stops the reap from racing ahead of a queued `RESULT`.
    PromptGone(String),
    /// `Overview1.SetState(state, animate)` — `state` pre-validated to 0..=2 on the
    /// bus thread (2 = APP_GRID, drawn by the grid client over the Core's backdrop).
    OverviewSet {
        state: u32,
        animate: bool,
    },
    /// `Overview1.GridLayout`: where the app grid client's parts go on its
    /// screen. `reply` gets the map once, from the compositor thread.
    GridLayout {
        reply: async_channel::Sender<HashMap<String, i32>>,
    },
    /// The desktop color-scheme, read on the bus thread (portal Settings) at the
    /// start and at every change: `true` = prefer-dark.
    ThemeDetected(bool),
    /// `Core1.SwitchStyle(dark)`: `reply` hears when the screens are ready for
    /// the new style (see [`crate::stylefade`]).
    SwitchStyle {
        dark: bool,
        reply: async_channel::Sender<()>,
    },
    /// `Core1.FadeWallpaper()`: the same for a wallpaper that comes late.
    FadeWallpaper {
        reply: async_channel::Sender<()>,
    },
    /// `Core1.FadeLook()`: the same for a new accent color.
    FadeLook {
        reply: async_channel::Sender<()>,
    },
    /// `Core1.ForceClose()`: let the user click the app to end. `reply` hears
    /// its name (see [`crate::forceclose`]).
    ForceClose {
        reply: async_channel::Sender<String>,
    },
    /// What a click on window `id` would do, looked up off the main thread.
    ForceCloseFound(u32, crate::forceclose::Found),
    /// These processes have been killed but have not ended. Drop their windows.
    ForceCloseDrop(Vec<(u32, Arc<std::os::fd::OwnedFd>)>),
    /// `Core1.Screenshot(name)` — capture the scene into the shell's private
    /// screenshot directory (see src/screenshot.rs; the name is a sanitized basename).
    /// A whole screen. `output` names the connector to capture (DP-1, HDMI-A-1);
    /// `None` keeps the old behaviour of choosing for the caller.
    ///
    /// `from_shot` (on all three captures) is set when the request came over
    /// workspace-shot's own control channel. The picture then leaves workspace-shot's overlay
    /// out ([`crate::state::WorkspaceCore::is_shot_surface`]). Every other caller gets the
    /// screen as it is, overlay and all.
    ///
    /// `pointer` (on all three) says whether the picture shows the mouse pointer
    /// (workspace-shot's "Show pointer"; see [`crate::screenshot::Pointer`]).
    Screenshot {
        name: String,
        output: Option<String>,
        from_shot: bool,
        pointer: crate::screenshot::Pointer,
    },
    /// `Core1.ScreenshotArea(x, y, w, h, name)` — the same capture cropped to a
    /// LOGICAL region (workspace-shot's drag-rectangle).
    ScreenshotArea {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        name: String,
        from_shot: bool,
        pointer: crate::screenshot::Pointer,
    },
    /// `Core1.ScreenshotWindow(id, name)` — cropped to a window's current geometry.
    ScreenshotWindow {
        id: u32,
        name: String,
        from_shot: bool,
        pointer: crate::screenshot::Pointer,
    },
    /// workspace-shot's `REC`: start a screen recording ([`crate::recording`]). `owner`
    /// names the control connection that asked. The reply is `OK recording` or
    /// `ERR <reason>`.
    RecordStart {
        req: crate::recording::RecordRequest,
        owner: u64,
        reply: async_channel::Sender<String>,
    },
    /// `Outputs1.BarPlaces`: where the bars named `id` are, one entry per screen.
    BarPlaces {
        id: String,
        reply: async_channel::Sender<Vec<BarPlace>>,
    },
    /// workspace-shot's `REC_STOP`: `OK stopped`, or `OK idle` when none ran.
    RecordStop {
        reply: async_channel::Sender<String>,
    },
    /// workspace-shot's `REC_STATE`: `OK recording <ms>` or `OK idle`.
    RecordState {
        reply: async_channel::Sender<String>,
    },
    /// workspace-shot's `WINDOWS`: `OK windows <id> ...`, the windows on screen, the
    /// topmost first.
    WindowStack {
        reply: async_channel::Sender<String>,
    },
    /// A control connection of workspace-shot closed: stop the recording it started.
    RecordOwnerGone(u64),
    /// `Windows1.Activate(id, _timestamp)` — focus a window, switching to its
    /// workspace first if needed. (The timestamp is accepted per the spec but unused
    /// until focus-stealing prevention exists.)
    FocusWindow(u32),
    /// `Windows1.Close(id)` — ask the window to close (xdg close request).
    CloseWindow(u32),
    /// `Windows1.MoveToWorkspace(id, ws)` — relocate a window (`ws` pre-validated).
    MoveWindow {
        id: u32,
        ws: u32,
    },
    /// `Windows1.SetState(id, state, value)` — `minimized` / `maximized` /
    /// `fullscreen` / `compositor-fullscreen` on or off, as if the window had asked
    /// for it itself (the last one: as if the user had pressed the shortcut).
    SetWindowState {
        id: u32,
        state: String,
        value: bool,
    },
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
    /// `Core1.AllowVoice`: the shipped entries that the owner took off the
    /// list of places Voice may not use.
    VoiceAllowed(Vec<String>),
    /// `Core1.PreviewNightLight(kelvin)`; 0 ends the preview.
    PreviewNightLight(u32),
    /// `Core1.ToggleVoice()`.
    ToggleVoice,
    /// `Core1.StopVoiceWork()`.
    StopVoiceWork,
    /// `Core1.RecordGesture(timeout_ms)`: answer `reply` with the next touchpad
    /// gesture's shape as JSON, or "" when cancelled or out of time.
    RecordGesture {
        reply: async_channel::Sender<String>,
        timeout: std::time::Duration,
    },
    /// `Core1.CancelGestureRecording`.
    CancelGestureRecording,
    /// `Core1.InjectGesture`, the dev hatch: a finished gesture of this shape,
    /// as if the touchpad had made it.
    InjectGesture(crate::gesture_bind::Shape),
    /// A client asked the shell to exit (`Core1.Quit`). Stops the event loop; the process
    /// then exits with the shutdown code so the supervisor ends the session.
    Quit,
}

/// Signal emissions the compositor queues for the dedicated bus-emit thread (the
/// blocking zbus emit must never run on the calloop thread).
#[derive(Debug, Clone)]
pub enum BusSignal {
    AgentsChanged,
    /// `Workspaces1.ActiveChanged(id)`.
    ActiveChanged(u32),
    /// `Workspaces1.WorkspacesChanged(count)` — the workspace COUNT changed
    /// (dynamic growth/collapse, policy change); re-render pills/pagers.
    WorkspacesChanged(u32),
    /// `Overview1.StateChanged(state, progress)`.
    OverviewChanged {
        state: u32,
        progress: f64,
    },
    /// `Windows1.Changed` — the window list (or any window's metadata) changed.
    WindowsChanged,
    /// `Windows1.FocusChanged(id)` — keyboard focus moved to window `id` (0 = none).
    FocusChanged(u32),
    /// `Outputs1.Changed` — hotplug, mode, layout, or mirror change; re-fetch GetState.
    OutputsChanged,
    /// `PropertiesChanged` for `Outputs1.FreeAreas`.
    FreeAreasChanged,
    /// `Workspaces1.LayoutsChanged(json)` — per-workspace mode list changed.
    LayoutsChanged(String),
    /// `PropertiesChanged` for `Core1.BlurActive`.
    BlurActiveChanged,
    /// `PropertiesChanged` for `Core1.IntroActive`.
    IntroActiveChanged,
    /// `PropertiesChanged` for `Core1.ScreencastActive`.
    ScreencastActiveChanged,
    /// `PropertiesChanged` for `Core1.VoiceLooking`.
    VoiceLookingChanged,
    /// `PropertiesChanged` for `Core1.Panels`.
    PanelsChanged,
    /// `PropertiesChanged` for `Core1.NightLight`.
    NightLightChanged,
    /// `PropertiesChanged` for `Core1.Gamepads`.
    GamepadsChanged,
    /// `Core1.InputDevicesChanged`: a mouse or touchpad came or went.
    InputDevicesChanged,
    /// `PropertiesChanged` for `Core1.Voice`.
    VoiceChanged,
    IdleStatusChanged,
    /// `Core1.DialogWaits`: the user clicked a window that waits for its dialog.
    DialogWaits,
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

#[cfg(test)]
impl SignalReceiver {
    /// What waits in the queue now.
    pub(crate) fn take(&self) -> Vec<BusSignal> {
        self.0.lock().pending.drain(..).collect()
    }
}

impl Drop for SignalReceiver {
    fn drop(&mut self) {
        self.0.lock().receiver_gone = true;
    }
}

/// One toplevel's Windows1 record.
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
    /// "maximized" / "fullscreen" / "compositor-fullscreen" / "floating" / "tiled" /
    /// "snapped" / "dialog", as they apply. A "dialog" belongs to a window of another
    /// program.
    pub states: Vec<String>,
}

/// What the bars leave free, by connector: x, y, width and height within the screen.
pub type FreeAreas = HashMap<String, (i32, i32, i32, i32)>;

/// Lock-free snapshot the compositor keeps current so the bus thread can serve
/// reads (`GetSnapshot`, `ActiveWorkspace`) without touching compositor state.
pub struct SharedState {
    pub(crate) idle_status: std::sync::Mutex<(String, bool, String, bool)>,
    /// Refuse captures before the control socket or the bus advertises a path.
    /// The compositor checks again when each request runs.
    pub(crate) session_locked: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) agents: Arc<crate::agent::Manager>,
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
    /// `Outputs1.FreeAreas`: x, y, width and height within each screen.
    free_areas: std::sync::Mutex<FreeAreas>,
    /// GNOME-style reduced-animations policy (virtual/software GPU). Clients
    /// such as the bar's slide-in read it via the `Core1.ReducedAnimations`
    /// property and skip their entry animations. The wallpaper's login fade is
    /// drawn by the compositor (`crate::scene`) and follows the same policy.
    reduced_animations: std::sync::atomic::AtomicBool,
    /// Whether the compositor blurs behind shell surfaces right now, for the
    /// `Core1.BlurActive` property (see [`crate::blur`]).
    blur_active: std::sync::atomic::AtomicBool,
    /// `Core1.IntroActive` property (see [`crate::intro`]).
    intro_active: std::sync::atomic::AtomicBool,
    /// Whether a screencast reads the screen right now, for the
    /// `Core1.ScreencastActive` property (see [`crate::screencopy::CastActivity`]).
    screencast_active: std::sync::atomic::AtomicBool,
    /// `Core1.VoiceLooking`.
    voice_looking: std::sync::atomic::AtomicBool,
    /// `Core1.Panels` (see [`crate::panels`]).
    panels: std::sync::Mutex<Vec<String>>,
    /// The `Core1.NightLight` state as JSON (see `crate::nightlight`).
    night_light_json: std::sync::Mutex<String>,
    /// The `Core1.Gamepads` state as JSON (see `crate::gamepad`).
    gamepads_json: std::sync::Mutex<String>,
    /// The `Core1.Voice` state (see `crate::voice`).
    voice: std::sync::Mutex<&'static str>,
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
            session_locked: Arc::default(),
            idle_status: Default::default(),
            active: AtomicU32::new(active),
            agents: crate::agent::Manager::new(),
            input_state_json: std::sync::Mutex::new("{}".to_string()),
            stats_json: std::sync::Mutex::new(crate::perf::PerfStats::new().stats_json()),
            overview: AtomicU32::new(0),
            focused_window: AtomicU32::new(0),
            windows: std::sync::Mutex::new(Vec::new()),
            outputs_json: std::sync::Mutex::new(r#"{"backend":"none","outputs":[]}"#.to_string()),
            reduced_animations: std::sync::atomic::AtomicBool::new(false),
            blur_active: std::sync::atomic::AtomicBool::new(false),
            intro_active: std::sync::atomic::AtomicBool::new(false),
            screencast_active: std::sync::atomic::AtomicBool::new(false),
            voice_looking: std::sync::atomic::AtomicBool::new(false),
            panels: std::sync::Mutex::new(Vec::new()),
            free_areas: std::sync::Mutex::default(),
            night_light_json: std::sync::Mutex::new("{}".to_string()),
            gamepads_json: std::sync::Mutex::new(r#"{"pads":[]}"#.to_string()),
            voice: std::sync::Mutex::new("unavailable"),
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
        self.blur_active
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn blur_active(&self) -> bool {
        self.blur_active.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Compositor (single writer): store whether the session intro covers the screens.
    pub fn set_intro_active(&self, on: bool) {
        self.intro_active
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn intro_active(&self) -> bool {
        self.intro_active.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Compositor (single writer): store whether a screencast runs.
    pub fn set_screencast_active(&self, on: bool) {
        self.screencast_active
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn screencast_active(&self) -> bool {
        self.screencast_active
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Compositor (single writer): store whether Voice looks at or uses a
    /// real screen. True if that changed it.
    pub fn set_voice_looking(&self, on: bool) -> bool {
        self.voice_looking
            .swap(on, std::sync::atomic::Ordering::Relaxed)
            != on
    }

    pub fn voice_looking(&self) -> bool {
        self.voice_looking
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Compositor (single writer): store the free areas. Returns whether they changed.
    pub fn set_free_areas(&self, next: FreeAreas) -> bool {
        let mut areas = self.free_areas.lock().unwrap_or_else(|e| e.into_inner());
        let changed = *areas != next;
        *areas = next;
        changed
    }

    /// Compositor (single writer): store the open panels. Returns whether they changed.
    pub fn set_panels(&self, open: Vec<String>) -> bool {
        let mut panels = self.panels.lock().unwrap_or_else(|e| e.into_inner());
        let changed = *panels != open;
        *panels = open;
        changed
    }

    pub fn panels(&self) -> Vec<String> {
        self.panels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_night_light_json(&self, json: String) {
        *self
            .night_light_json
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = json;
    }

    pub fn set_voice(&self, state: &'static str) {
        *self.voice.lock().unwrap_or_else(|e| e.into_inner()) = state;
    }

    pub fn voice(&self) -> &'static str {
        *self.voice.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn night_light_json(&self) -> String {
        self.night_light_json
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_gamepads_json(&self, json: String) {
        *self.gamepads_json.lock().unwrap_or_else(|e| e.into_inner()) = json;
    }

    pub fn gamepads_json(&self) -> String {
        self.gamepads_json
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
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

    /// Both lists are sorted by window id. A title or size change does not
    /// replace the app that a voice command would bring forward.
    pub(crate) fn same_window_ids(&self, next: &[WinRecord]) -> bool {
        self.windows.lock().is_ok_and(|cur| {
            cur.len() == next.len()
                && cur
                    .iter()
                    .zip(next)
                    .all(|(a, b)| a.id == b.id && a.app_id == b.app_id)
        })
    }

    /// Compositor (single writer): store the fresh snapshot + focused id, returning
    /// `(list_changed, focus_changed)` so the caller only queues signals for real
    /// changes. A poisoned lock (a panicking bus read can't happen — reads don't
    /// panic — but belt-and-suspenders) degrades to "changed".
    pub fn update_windows(&self, next: Vec<WinRecord>, focused: u32) -> (bool, bool) {
        let focus_changed = self.focused_window.swap(focused, Ordering::SeqCst) != focused;
        let mut opened = Vec::new();
        let changed = match self.windows.lock() {
            Ok(mut cur) => {
                if *cur == next {
                    false
                } else {
                    let new = |w: &&WinRecord| {
                        let same = |old: &WinRecord| old.id == w.id && old.app_id == w.app_id;
                        !cur.iter().any(same)
                    };
                    opened.extend(next.iter().filter(new).map(|w| w.app_id.clone()));
                    *cur = next;
                    true
                }
            }
            Err(_) => true,
        };
        // After the lock: this can start a thread, and while memory is full that can take a
        // while. The memory warning reads the windows for its buttons at that time.
        for app_id in &opened {
            crate::appsearch::window_opened(app_id);
        }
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
/// There are no recorded per-component grants: the caller is verified by process
/// identity on every call.
pub(crate) async fn authorize_component(
    header: &zbus::message::Header<'_>,
    conn: &zbus::Connection,
) -> zbus::fdo::Result<u32> {
    authorize_component_as(header, conn, None).await
}

/// [`authorize_component`] narrowed to one component: with `only` set (a script
/// path relative to the shell root, such as [`crate::authz::SETTINGS_SCRIPT`]),
/// the other shell components are refused too.
async fn authorize_component_as(
    header: &zbus::message::Header<'_>,
    conn: &zbus::Connection,
    only: Option<&str>,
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
            return match crate::authz::pidfd_allowed_as(pidfd.as_fd(), creds.process_id(), only) {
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
    if crate::authz::pid_allowed_as(pid, only) {
        Ok(pid)
    } else {
        tracing::warn!(%sender, pid, "shell bus: privileged call refused — not a shell component");
        Err(zbus::fdo::Error::AccessDenied(
            "privileged method: shell components only".into(),
        ))
    }
}

//
// org.workspacedesktop.Core1 @ /org/workspacedesktop/Core
//

struct Core1 {
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
}

#[zbus::interface(name = "org.workspacedesktop.Core1")]
impl Core1 {
    /// Visible app, automatic suspend support, blocker, lock or blank active.
    #[zbus(property)]
    fn idle_status(&self) -> (String, bool, String, bool) {
        self.shared
            .idle_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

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

    /// `IntroActive` is true while the session intro covers the screens. It
    /// turns false once, when the intro ends, and is false from the start when
    /// `shell.intro.timing` is "none" or animations are reduced. The bars wait
    /// for it before they slide in.
    #[zbus(property)]
    fn intro_active(&self) -> bool {
        self.shared.intro_active()
    }

    /// `ScreencastActive` is true while the screencast portal reads the screen:
    /// while an ext-image-copy-capture session runs, and while it uses
    /// wlr-screencopy plus about two seconds after that stops. The bar shows a
    /// recording indicator while it is true.
    #[zbus(property)]
    fn screencast_active(&self) -> bool {
        self.shared.screencast_active()
    }

    /// `VoiceLooking` is true while a Voice task looks at or uses a real
    /// screen. Every bar shows a recording sign then.
    #[zbus(property)]
    fn voice_looking(&self) -> bool {
        self.shared.voice_looking()
    }

    /// `Panels` names the desktop's own panels that are open: `launcher`, `magic`
    /// (Magic Cursor), `screenshot`, `edit-bars` and `bar-menu` (quick settings
    /// or any other menu of a bar).
    #[zbus(property)]
    fn panels(&self) -> Vec<String> {
        self.shared.panels()
    }

    /// `NightLight` is the night light state as JSON: the settings from
    /// `nightLight` in config.json (`enabled`, `temperature`, `schedule`,
    /// `from`, `to`), whether the screens are warm now (`warm`), the local
    /// time that changes next (`nextChange`), today's `sunrise` and `sunset`
    /// for the time zone (`polar` is "day" or "night" when the sun does not
    /// rise or set), the `zone`, whether it has coordinates (`located`),
    /// whether the sunset schedule used the manual times for lack of them
    /// (`usingManualTimes`), and whether any screen takes a gamma ramp
    /// (`supported`, null in a nested session or before a screen is up).
    #[zbus(property)]
    fn night_light(&self) -> String {
        self.shared.night_light_json()
    }

    /// `Gamepads` is the connected game controllers as JSON: `pads`, each with
    /// its `name`, its `kind` ("steam", "deck", "steam-2015", "xbox",
    /// "playstation", "nintendo" or "other"), its `status` ("off", "checking",
    /// "ready", "taken" or "failed"), the apps that have it open (`by`),
    /// whether it acts as a mouse by itself now (`mouseMode`), and the sysfs
    /// directory that may hold its battery (`hid`).
    #[zbus(property)]
    fn gamepads(&self) -> String {
        self.shared.gamepads_json()
    }

    /// `PreviewNightLight(u kelvin)`: show `kelvin` on every screen now, with
    /// no fade, for the warmth slider in Settings and quick settings. 0 ends
    /// the preview and goes back to what the schedule says. A preview ends by
    /// itself four seconds after its last call.
    ///
    /// PRIVILEGED: shell components only. Any other peer could tint the
    /// screen.
    async fn preview_night_light(
        &self,
        kelvin: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx
            .send(DbusCmd::PreviewNightLight(kelvin))
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `SwitchStyle(b dark)`: get ready for the dark or the light style. Returns
    /// when every screen holds a copy of what it shows, within a tenth of a
    /// second. Write `org.gnome.desktop.interface color-scheme` right after:
    /// everything repaints below the copies, and they fade out
    /// (`workspace-theme/style-switch.js` does both).
    ///
    /// PRIVILEGED: shell components only. Any other peer could keep an old
    /// picture over the screen.
    async fn switch_style(
        &self,
        dark: bool,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        let (reply, ready) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::SwitchStyle { dark, reply })
            .map_err(to_fdo)?;
        // A locked session drops the command, and with it the sender.
        let _ = ready.recv().await;
        Ok(())
    }

    /// `FadeLook()`: get ready for a new accent color. Returns as `SwitchStyle`
    /// does. Write `shell.accent` to config.json right after
    /// (`changeLook` in `workspace-theme/style-switch.js` does both).
    ///
    /// PRIVILEGED: shell components only, like `SwitchStyle`.
    async fn fade_look(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        let (reply, ready) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::FadeLook { reply })
            .map_err(to_fdo)?;
        // A locked session drops the command, and with it the sender.
        let _ = ready.recv().await;
        Ok(())
    }

    /// `FadeWallpaper()`: the wallpaper of the new style took longer than the fade.
    /// Returns as `SwitchStyle` does. Show it right after.
    ///
    /// PRIVILEGED: the wallpaper only.
    async fn fade_wallpaper(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component_as(&header, conn, Some(crate::authz::WALLPAPER_SCRIPT)).await?;
        let (reply, ready) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::FadeWallpaper { reply })
            .map_err(to_fdo)?;
        // A locked session drops the command, and with it the sender.
        let _ = ready.recv().await;
        Ok(())
    }

    /// `ForceClose() -> name`: the user clicks a window and its app ends at once.
    /// Returns the app's name, or nothing if the user cancelled or the app could
    /// not be closed. The caller never chooses the app.
    ///
    /// PRIVILEGED: shell components only. It takes the pointer.
    async fn force_close(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        authorize_component(&header, conn).await?;
        let (reply, name) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::ForceClose { reply })
            .map_err(to_fdo)?;
        // Cancelling drops the sender.
        Ok(name.recv().await.unwrap_or_default())
    }

    /// `Voice` says whether a conversation keeps the microphone on: "off",
    /// "on", "muted", or "unavailable" while Voice is turned off. It never
    /// says what was heard.
    #[zbus(property)]
    fn voice(&self) -> &str {
        self.shared.voice()
    }

    /// `ToggleVoice()`: start a conversation with Voice or end it, for the
    /// quick settings. The Core asks for consent itself, and the microphone
    /// opens only once its label is on every screen.
    ///
    /// PRIVILEGED: shell components only. Any other peer could turn the
    /// microphone on.
    /// `StopVoiceWork()`: end all of Voice's work on the screens, as Escape
    /// twice does. The bar's recording sign calls it.
    ///
    /// PRIVILEGED: shell components only.
    async fn stop_voice_work(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx.send(DbusCmd::StopVoiceWork).map_err(to_fdo)?;
        Ok(())
    }

    async fn toggle_voice(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx.send(DbusCmd::ToggleVoice).map_err(to_fdo)?;
        Ok(())
    }

    async fn get_snapshot(&self) -> zbus::fdo::Result<HashMap<String, OwnedVariant>> {
        let mut map: HashMap<String, OwnedVariant> = HashMap::new();
        map.insert(
            "active_workspace".to_string(),
            OwnedVariant::try_from(Variant::from(self.shared.active())).map_err(to_fdo)?,
        );
        map.insert(
            "workspaces".to_string(),
            OwnedVariant::try_from(Variant::from(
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
    /// Unprivileged: it reveals the user's own pointer preferences, which any
    /// peer that can read `~/.config` already has, and the names and numbers of
    /// the connected mice and touchpads, which `/sys/class/input` shows anyway.
    #[zbus(name = "GetInputState")]
    async fn get_input_state(&self) -> String {
        self.shared.input_state_json()
    }

    /// `ReloadInput()` — re-read the `input` and `inputDevices` sections of
    /// config.json and apply them to the pointing devices and the keyboard's
    /// repeat info. The settings app calls this after every write so a slider
    /// drag is felt immediately; the Core re-reads the file itself rather than
    /// trusting a payload, so the file on disk stays the single source of truth.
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

    /// `VoiceAllowed() -> as`: the shipped entries that the owner took off the
    /// list of places Voice may not use.
    async fn voice_allowed(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<Vec<String>> {
        authorize_component(&header, conn).await?;
        Ok(crate::live::sites::taken_off())
    }

    /// `AllowVoice(s entry, b allow) -> b`: take a shipped entry off the list
    /// of places Voice may not use, or put it back. Taking it off needs a yes
    /// to a question that Core writes itself, so neither Voice nor the caller
    /// can do it alone. False if the user said no.
    ///
    /// PRIVILEGED: shell components only.
    async fn allow_voice(
        &self,
        entry: &str,
        allow: bool,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<bool> {
        authorize_component(&header, conn).await?;
        let group = crate::live::sites::removable(entry)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("This entry stays on the list.".into()))?;
        if allow {
            let (reply, rx) = async_channel::bounded(1);
            let name = match entry.strip_prefix('*') {
                Some(end) => format!("names that end in \"{end}\""),
                None => format!("\"{entry}\""),
            };
            self.cmd_tx
                .send(DbusCmd::Confirm {
                    title: "Open this to Voice?".into(),
                    body: format!("This takes {name} off the list \"{group}\". Voice can then see it after it asks you once per login. If it may use your apps, it can also click and type there."),
                    reply,
                    mode: PromptMode::Confirm,
                    asker: None,
                })
                .map_err(to_fdo)?;
            if rx.recv().await.ok().as_deref() != Some("confirm") {
                return Ok(false);
            }
        }
        let list = crate::live::sites::take_off(entry, allow).map_err(to_fdo)?;
        self.cmd_tx
            .send(DbusCmd::VoiceAllowed(list))
            .map_err(to_fdo)?;
        Ok(true)
    }

    /// `RecordGesture(u timeout_ms) -> s`: wait for the next touchpad gesture
    /// and return its shape as JSON (`{"type":"pinch","fingers":5,
    /// "direction":"in"}`, no direction for a hold), or "" when the wait was
    /// cancelled, replaced by a newer call, or ran out of time. The timeout is
    /// capped at 30 s. While it waits, every gesture goes to the recording and
    /// none to apps, the shell or the custom bindings. A gesture too small to
    /// read (a swipe that barely moved, a tap) keeps it waiting.
    ///
    /// PRIVILEGED: the Settings app only. A caller learns nothing secret, but
    /// it could keep the user's gestures from working.
    async fn record_gesture(
        &self,
        timeout_ms: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<String> {
        authorize_component_as(&header, conn, Some(crate::authz::SETTINGS_SCRIPT)).await?;
        let timeout = std::time::Duration::from_millis(u64::from(timeout_ms.max(1)));
        let (reply, rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::RecordGesture { reply, timeout })
            .map_err(to_fdo)?;
        // The Core answers exactly once; a dropped sender means it went away.
        Ok(rx.recv().await.unwrap_or_default())
    }

    /// `CancelGestureRecording()`: end a `RecordGesture` wait, which returns "".
    /// PRIVILEGED: the Settings app only.
    async fn cancel_gesture_recording(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component_as(&header, conn, Some(crate::authz::SETTINGS_SCRIPT)).await?;
        self.cmd_tx
            .send(DbusCmd::CancelGestureRecording)
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `InjectGesture(s shape)`: act as if the touchpad had made a gesture of
    /// this shape (`{"type":"pinch","fingers":5,"direction":"in"}`): it answers
    /// a waiting `RecordGesture`, or runs the custom binding for it. A dev and
    /// test hatch for sessions without a touchpad (the nested one), OFF unless
    /// the Core runs with `WORKSPACE_DEV_GESTURES=1`; also privileged.
    async fn inject_gesture(
        &self,
        shape: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        if !dev_hatch("WORKSPACE_DEV_GESTURES") {
            return Err(zbus::fdo::Error::AccessDenied(
                "InjectGesture is a dev hatch; set WORKSPACE_DEV_GESTURES=1".into(),
            ));
        }
        authorize_component(&header, conn).await?;
        if shape.len() > 256 {
            return Err(zbus::fdo::Error::InvalidArgs(
                "InjectGesture takes a short JSON object".into(),
            ));
        }
        let value: serde_json::Value = serde_json::from_str(shape)
            .map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))?;
        let shape = crate::gesture_bind::parse_shape(&value)
            .map_err(|e| zbus::fdo::Error::InvalidArgs(e.into()))?;
        self.cmd_tx
            .send(DbusCmd::InjectGesture(shape))
            .map_err(to_fdo)?;
        Ok(())
    }

    async fn lock(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        self.cmd_tx.send(DbusCmd::Lock).map_err(to_fdo)
    }

    /// Ask the shell to exit cleanly (quits the compositor, which ends the session;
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

    /// `RunFile(s path, as env)`: run the file at `path` as a program, on the
    /// Core's display and into app.slice like the overview's launches. The dock
    /// and the launcher call this for a pinned program or an AppImage, because
    /// every way they could spawn it themselves (setsid, systemd-run, GLib) runs
    /// a file the kernel refuses with /bin/sh. The Core checks the file and runs
    /// it through execv (`crate::runfile`), off the compositor thread. `env`
    /// may carry `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID`; anything else
    /// in it is dropped. Returns the started process's pid once it is spawned,
    /// or 0 when the Core refused the file (it logs why and notifies the user).
    /// The placeholder window hands the pid to `ReplaceWhenMapped`.
    /// PRIVILEGED: shell components only, so an app can't use the shell to
    /// start programs outside its own sandbox.
    async fn run_file(
        &self,
        path: &str,
        env: Vec<String>,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<u32> {
        authorize_component(&header, conn).await?;
        if !path.starts_with('/') || path.len() > 4096 || path.contains('\0') {
            return Err(zbus::fdo::Error::InvalidArgs(
                "RunFile takes an absolute path".into(),
            ));
        }
        let env = crate::runfile::allowed_run_env(&env);
        let (reply, rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::RunFile {
                path: path.into(),
                env,
                reply,
            })
            .map_err(to_fdo)?;
        // The check and the spawn run on a launch thread, never on the
        // compositor's; a sender dropped without an answer means nothing ran.
        Ok(rx.recv().await.unwrap_or(0))
    }

    /// `LaunchFailed(s failure)`: an app the shell started failed within a minute.
    /// `failure` is JSON, the fields of [`crate::launchfail::Failure`]. The Core
    /// tells the user, unless the app had shown a window. PRIVILEGED: shell
    /// components only, because "Try again" runs the command in it.
    async fn launch_failed(
        &self,
        failure: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        let failure = (failure.len() <= 256 * 1024)
            .then(|| serde_json::from_str(failure).ok())
            .flatten()
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("not a failed launch".into()))?;
        self.cmd_tx
            .send(DbusCmd::LaunchFailed(Box::new(failure)))
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `NoteLaunch(u pid, s output)`: the shell started process `pid` from screen
    /// `output`, a connector name. For a few seconds that process's windows, and
    /// those of its descendants, open on that screen instead of the one under
    /// the pointer. The launcher and the app grid pass their own screen, so an
    /// app started by keyboard opens where it was typed. An empty or unknown
    /// `output` means the screen under the pointer when the call arrives: a bar
    /// or dock click. PRIVILEGED: shell components only, so an app cannot steer
    /// another process's windows.
    async fn note_launch(
        &self,
        pid: u32,
        output: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        authorize_component(&header, conn).await?;
        if pid == 0 || output.len() > 64 || output.chars().any(char::is_control) {
            return Err(zbus::fdo::Error::InvalidArgs(
                "NoteLaunch takes a pid and a connector name".into(),
            ));
        }
        self.cmd_tx
            .send(DbusCmd::NoteLaunch {
                pid,
                output: output.to_string(),
            })
            .map_err(to_fdo)?;
        Ok(())
    }

    /// `OpenScreenshotUI()` — ask the Core to open the screenshot UI (workspace-shot). The
    /// Core must spawn it so it inherits the private control fd; a bar button (or the
    /// PrintScreen key) triggers this. The caller receives no capture capability — only
    /// the UI appears, and the user chooses whether to capture. PRIVILEGED: shell
    /// components only (an unprivileged peer could fork-bomb workspace-shot on the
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

    /// `Confirm(s title, s body)` — pop a system-modal confirm dialog (workspace-prompt). The
    /// Core spawns workspace-prompt so it can claim the un-spoofable modal role (S2).
    ///
    /// Authorized shell components (the strict gjs+script check, same as the other
    /// mutators) may raise it — e.g. the bar's power menu confirming logout/reboot.
    /// Arbitrary same-user apps stay locked out (an open Confirm would otherwise be a
    /// phishing surface: authentic-looking modal, attacker-chosen text, input grab);
    /// `WORKSPACE_DEV_BUS_CONFIRM=1` remains as the dev/verification hatch.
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
        if !dev_hatch("WORKSPACE_DEV_BUS_CONFIRM") {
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
                asker: None,
            })
            .map_err(to_fdo)?;
        // Sender dropped without a value (Core torn down) → treat as cancel.
        Ok(rx.recv().await.unwrap_or_else(|_| "cancel".to_string()))
    }

    /// `Screenshot(s name) → s path` — render the current scene offscreen and write
    /// `$XDG_RUNTIME_DIR/workspace/screenshots/<name>.png`; returns the full path. The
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
        if self.shared.session_locked.load(Ordering::Acquire) {
            return Err(zbus::fdo::Error::AccessDenied(
                "The session is locked.".into(),
            ));
        }
        // The session-bus screenshot methods are a DEV/verification escape hatch,
        // OFF by default: in production captures go through the private control channel
        // (fd-gated, see src/control.rs), so no session-bus peer can capture window
        // pixels. WORKSPACE_DEV_BUS_SCREENSHOT=1 re-enables them for smoke tests.
        if !dev_hatch("WORKSPACE_DEV_BUS_SCREENSHOT") {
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
                from_shot: false,
                pointer: crate::screenshot::Pointer::Off,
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
        if self.shared.session_locked.load(Ordering::Acquire) {
            return Err(zbus::fdo::Error::AccessDenied(
                "The session is locked.".into(),
            ));
        }
        // The session-bus screenshot methods are a DEV/verification escape hatch,
        // OFF by default: in production captures go through the private control channel
        // (fd-gated, see src/control.rs), so no session-bus peer can capture window
        // pixels. WORKSPACE_DEV_BUS_SCREENSHOT=1 re-enables them for smoke tests.
        if !dev_hatch("WORKSPACE_DEV_BUS_SCREENSHOT") {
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
                from_shot: false,
                pointer: crate::screenshot::Pointer::Off,
            })
            .map_err(to_fdo)?;
        Ok(path.display().to_string())
    }

    /// `ScreenshotWindow(u id, s name) → s path` — cropped to the window's current
    /// geometry (Windows1 ids). Same contract as Screenshot otherwise.
    async fn screenshot_window(&self, id: u32, name: &str) -> zbus::fdo::Result<String> {
        if self.shared.session_locked.load(Ordering::Acquire) {
            return Err(zbus::fdo::Error::AccessDenied(
                "The session is locked.".into(),
            ));
        }
        // The session-bus screenshot methods are a DEV/verification escape hatch,
        // OFF by default: in production captures go through the private control channel
        // (fd-gated, see src/control.rs), so no session-bus peer can capture window
        // pixels. WORKSPACE_DEV_BUS_SCREENSHOT=1 re-enables them for smoke tests.
        if !dev_hatch("WORKSPACE_DEV_BUS_SCREENSHOT") {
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
                from_shot: false,
                pointer: crate::screenshot::Pointer::Off,
            })
            .map_err(to_fdo)?;
        Ok(path.display().to_string())
    }

    /// Emitted once the Core's bus is up and serving.
    #[zbus(signal)]
    async fn ready(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// A mouse or touchpad came or went. `GetInputState` has the new list.
    #[zbus(signal)]
    async fn input_devices_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// The user clicked a window that waits for its dialog, and the dialog is outlined.
    #[zbus(signal)]
    async fn dialog_waits(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

//
// org.workspacedesktop.Workspaces1 @ /org/workspacedesktop/Workspaces
//

struct Workspaces1 {
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
}

#[zbus::interface(name = "org.workspacedesktop.Workspaces1")]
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
// org.workspacedesktop.Overview1 @ /org/workspacedesktop/Overview
//

struct Overview1 {
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
}

#[zbus::interface(name = "org.workspacedesktop.Overview1")]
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
    /// lands on), `animMs` (how long a stage change takes, so the client
    /// stays mapped through its fade-out), and `dark` (1 when the overview is
    /// drawn dark, 0 when light, so the client's search field matches the
    /// picker's). PRIVILEGED: shell components only.
    async fn grid_layout(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<HashMap<String, i32>> {
        authorize_component(&header, conn).await?;
        let (reply, rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::GridLayout { reply })
            .map_err(to_fdo)?;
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
// org.workspacedesktop.Windows1 @ /org/workspacedesktop/Windows
//

struct Windows1 {
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
}

#[zbus::interface(name = "org.workspacedesktop.Windows1")]
impl Windows1 {
    /// `Windows: aa{sv}` — every toplevel across every workspace. Metadata only
    /// (thumbnails are a Wayland-plane concern, per the spec).
    /// Derived state: `EmitsChangedSignal=false`, live updates via `Changed`.
    #[zbus(property(emits_changed_signal = "false"))]
    fn windows(&self) -> Vec<HashMap<String, OwnedVariant>> {
        self.shared
            .windows_snapshot()
            .into_iter()
            .filter_map(|w| {
                let mut m: HashMap<String, OwnedVariant> = HashMap::new();
                m.insert(
                    "id".into(),
                    OwnedVariant::try_from(Variant::from(w.id)).ok()?,
                );
                m.insert(
                    "title".into(),
                    OwnedVariant::try_from(Variant::from(w.title)).ok()?,
                );
                m.insert(
                    "app_id".into(),
                    OwnedVariant::try_from(Variant::from(w.app_id)).ok()?,
                );
                m.insert(
                    "workspace".into(),
                    OwnedVariant::try_from(Variant::from(w.workspace)).ok()?,
                );
                m.insert(
                    "output".into(),
                    OwnedVariant::try_from(Variant::from(w.output)).ok()?,
                );
                m.insert(
                    "focused".into(),
                    OwnedVariant::try_from(Variant::from(w.focused)).ok()?,
                );
                m.insert(
                    "states".into(),
                    OwnedVariant::try_from(Variant::from(w.states)).ok()?,
                );
                m.insert(
                    "geometry".into(),
                    OwnedVariant::try_from(Variant::from(w.geometry)).ok()?,
                );
                // The client's pid (0 = unknown): the dock resolves a relaunch
                // command from it for apps with no .desktop entry.
                m.insert(
                    "pid".into(),
                    OwnedVariant::try_from(Variant::from(w.pid)).ok()?,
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
            return Err(zbus::fdo::Error::InvalidArgs(
                "token or app id too long".into(),
            ));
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
    /// (so the same layout rules apply). `compositor-fullscreen` is the
    /// compositor's own full screen (`crate::compositor_fullscreen`): the window
    /// fills its screen but the app is not told. `fullscreen` off ends either
    /// kind. `snapped-left` and `snapped-right` on snap the window to that half of
    /// its screen, as the snap shortcuts do; off does nothing. Any other state
    /// name is refused.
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
        if !matches!(
            state,
            "minimized"
                | "maximized"
                | "fullscreen"
                | "compositor-fullscreen"
                | "snapped-left"
                | "snapped-right"
        ) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "unknown window state {state:?}; one of minimized|maximized|fullscreen|compositor-fullscreen|snapped-left|snapped-right"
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
// org.workspacedesktop.Outputs1 @ /org/workspacedesktop/Outputs
//

struct Outputs1 {
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
}

#[zbus::interface(name = "org.workspacedesktop.Outputs1")]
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

    /// `FreeAreas`: what the bars leave free of each screen that is on, by
    /// connector. Changes announce themselves with `PropertiesChanged`. Not gated.
    #[zbus(property)]
    fn free_areas(&self) -> FreeAreas {
        self.shared
            .free_areas
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// `BarPlaces(s id) → a(siiii)`: the connector and the place on that screen
    /// of every bar with this id. The bar's edit mode needs it to fly a part
    /// from its tray to a gap, because Wayland tells a window nothing about its
    /// own position. Shell components only.
    async fn bar_places(
        &self,
        id: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> zbus::fdo::Result<Vec<BarPlace>> {
        authorize_component(&header, conn).await?;
        let (reply, rx) = async_channel::bounded(1);
        self.cmd_tx
            .send(DbusCmd::BarPlaces {
                id: id.to_string(),
                reply,
            })
            .map_err(to_fdo)?;
        rx.recv()
            .await
            .map_err(|_| zbus::fdo::Error::Failed("compositor unavailable".into()))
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
/// success the thread runs the connection, and thus the service, for the life of
/// the process.
///
/// `name` is parameterised (and owned) so integration tests can use a private,
/// per-run well-known name and not collide with a real Core on the session bus.
pub fn spawn_named(
    name: String,
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
) -> mpsc::Receiver<zbus::Result<Connection>> {
    let (conn_tx, conn_rx) = mpsc::channel();
    let _ = shared.agents.commands.set(cmd_tx.clone());
    // Only the owner of the Core bus name may retire previous runs.
    let agents = (name == BUS_NAME).then(|| shared.agents.clone());
    let (ready, agent_ready) = async_channel::bounded(1);

    std::thread::Builder::new()
        .name("workspace-core-shellbus".into())
        .spawn(move || {
            // Everything zbus does for a connection runs on the thread that is inside
            // this call. So it must never block, and it must never end.
            zbus::block_on(async move {
                let conn = match build(name.clone(), shared, cmd_tx.clone(), agent_ready).await {
                    Ok(conn) => conn,
                    Err(e) => {
                        tracing::error!(%name, error = %e, "shell bus: failed to start");
                        let _ = conn_tx.send(Err(e));
                        return;
                    }
                };
                // Hand a clone to the compositor for signal emission, then keep
                // the original alive forever.
                if conn_tx.send(Ok(conn.clone())).is_err() {
                    tracing::warn!("shell bus: nobody is listening for the connection");
                }
                if let Err(e) = emit_ready(&conn).await {
                    tracing::warn!(error = %e, "shell bus: failed to emit Ready");
                }
                if let Some(manager) = agents {
                    // Waits until the user turns agents on, so it needs its own thread.
                    let done = ready.clone();
                    let sweep = std::thread::Builder::new()
                        .name("agent-sweep".into())
                        .spawn(move || {
                            if manager.wait_for_enable() {
                                crate::agent::cleanup_leftovers(&manager);
                            }
                            done.close();
                        });
                    // `ready` stays open then, and no agent run starts.
                    if let Err(e) = sweep {
                        tracing::error!(error = %e, "shell bus: cannot look for old agent runs");
                    }
                }
                tracing::info!(%name, "shell bus: serving");
                // Listen first, so that no change falls between.
                let changes = style_changes(&conn).await.ok();
                follow_style(
                    changes,
                    || detect_dark_theme(&conn),
                    |dark| cmd_tx.send(DbusCmd::ThemeDetected(dark)).is_ok(),
                )
                .await;
                // `conn` and `ready` live until the process ends.
                std::future::pending::<()>().await
            })
        })
        .expect("failed to spawn the shell-bus thread");

    conn_rx
}

async fn build(
    name: String,
    shared: Arc<SharedState>,
    cmd_tx: Sender<DbusCmd>,
    agent_ready: async_channel::Receiver<()>,
) -> zbus::Result<Connection> {
    let mut builder = zbus::connection::Builder::session();
    if name == BUS_NAME {
        builder = builder.serve_at(
            crate::agent::PATH,
            crate::agent::Service(shared.agents.clone(), agent_ready),
        );
    }
    builder
        // zbus asks for names with AllowReplacement and ReplaceExisting unless told
        // otherwise. Any other process asking for the same name then took it over,
        // and the name was gone for good once that process exited: the bar, Settings
        // and the screenshot tool lost the compositor until the next login. A second
        // compositor on the same bus now fails to start its bus instead.
        .allow_name_replacements(false)
        .replace_existing_names(false)
        .name(name)
        .serve_at(
            CORE_PATH,
            Core1 {
                shared: shared.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        )
        .serve_at(
            WORKSPACES_PATH,
            Workspaces1 {
                shared: shared.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        )
        .serve_at(
            OVERVIEW_PATH,
            Overview1 {
                shared: shared.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        )
        .serve_at(
            WINDOWS_PATH,
            Windows1 {
                shared: shared.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        )
        .serve_at(
            OUTPUTS_PATH,
            Outputs1 {
                shared: shared.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        )
        .serve_at(DIAGNOSTICS_PATH, Diagnostics1 { cmd_tx, shared })
        .build()
        .await
}

/// `org.workspacedesktop.Diagnostics1` — frame-timing diagnostics. Read-only stats are
/// unprivileged (nothing sensitive: fps + render durations) and, BECAUSE they
/// are unprivileged, served from a snapshot: a method any session-bus peer may
/// call must not be able to queue work on the compositor thread. The HUD toggle
/// is privileged like every other stage-changing call.
struct Diagnostics1 {
    cmd_tx: Sender<DbusCmd>,
    shared: Arc<SharedState>,
}

#[zbus::interface(name = "org.workspacedesktop.Diagnostics1")]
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
/// `Some(false)` = light or no preference, which the rest of the shell shows as
/// light too, `None` = no portal. Runs on the bus thread.
pub async fn detect_dark_theme(conn: &zbus::Connection) -> Option<bool> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "Read",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .await
        .ok()?;
    // `Read` returns `v`; the appearance value nests as variant(variant(u32)).
    let body = reply.body();
    let value: Variant = body.deserialize().ok()?;
    style_number(&value)
}

/// The portal's number: 0 no preference, 1 dark, 2 light.
fn style_number(v: &Variant) -> Option<bool> {
    match v {
        Variant::U32(n) => Some(*n == 1),
        Variant::Variant(inner) => style_number(inner),
        _ => None,
    }
}

/// The portal's news about the appearance settings.
async fn style_changes(conn: &zbus::Connection) -> zbus::Result<zbus::MessageStream> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.portal.Desktop")
        .path("/org/freedesktop/portal/desktop")
        .interface("org.freedesktop.portal.Settings")
        .member("SettingChanged")
        .arg(0, "org.freedesktop.appearance")
        .arg(1, "color-scheme")
        .build()?;
    zbus::MessageStream::for_match_rule(rule, conn, std::num::NonZeroUsize::new(8)).await
}

/// Whether the Core was started with the development switch `name` set to 1.
pub(crate) fn dev_hatch(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

/// Ask for the style now and again after each change, and pass each answer to
/// `tell` until that returns false. Any program can send the change signal, so
/// only the portal's answer counts. The signals are taken off the queue while a
/// question is open: zbus stops reading the whole connection once a queue is
/// full, so a burst of them would keep the answer away, and every other reply.
async fn follow_style<S, F>(
    mut changes: Option<S>,
    mut ask: impl FnMut() -> F,
    tell: impl Fn(bool) -> bool,
) where
    S: futures_lite::Stream + Unpin,
    F: std::future::Future<Output = Option<bool>>,
{
    use std::task::Poll;
    loop {
        let mut again = false;
        let answer = {
            let mut question = std::pin::pin!(ask());
            std::future::poll_fn(|cx| {
                if let Poll::Ready(answer) = question.as_mut().poll(cx) {
                    return Poll::Ready(answer);
                }
                while let Some(stream) = changes.as_mut() {
                    match stream.poll_next(cx) {
                        Poll::Ready(Some(_)) => again = true,
                        Poll::Ready(None) => changes = None,
                        Poll::Pending => break,
                    }
                }
                Poll::Pending
            })
            .await
        };
        if answer.is_some_and(|dark| !tell(dark)) {
            return;
        }
        if again {
            continue;
        }
        let Some(stream) = changes.as_mut() else {
            return;
        };
        if stream.next().await.is_none() {
            return;
        }
    }
}

/// Emit `org.workspacedesktop.Core1.Ready` from outside a handler.
async fn emit_ready(conn: &Connection) -> zbus::Result<()> {
    let iface = conn
        .object_server()
        .interface::<_, Core1>(CORE_PATH)
        .await?;
    Core1::ready(iface.signal_emitter()).await
}

/// Emit `sig` on `conn`.
///
/// `zbus::block_on` blocks the calling thread until the send completes, so this is
/// called from the dedicated `workspace-core-bus-emit` thread (see
/// [`WorkspaceCore::init_shell_bus`](crate::state)), NEVER the compositor thread — a wedged
/// bus must not stall the calloop loop.
pub(crate) fn emit_signal(conn: &Connection, sig: &BusSignal) -> zbus::Result<()> {
    zbus::block_on(send_signal(conn, sig))
}

async fn send_signal(conn: &Connection, sig: &BusSignal) -> zbus::Result<()> {
    let server = conn.object_server();
    macro_rules! core_prop {
        ($method:ident) => {{
            let iface = server.interface::<_, Core1>(CORE_PATH).await?;
            let core = iface.get().await;
            core.$method(iface.signal_emitter()).await
        }};
    }
    match sig {
        BusSignal::ActiveChanged(id) => {
            let iface = server.interface::<_, Workspaces1>(WORKSPACES_PATH).await?;
            Workspaces1::active_changed(iface.signal_emitter(), *id).await
        }
        BusSignal::WorkspacesChanged(count) => {
            let iface = server.interface::<_, Workspaces1>(WORKSPACES_PATH).await?;
            Workspaces1::workspaces_changed(iface.signal_emitter(), *count).await
        }
        BusSignal::LayoutsChanged(layouts) => {
            let iface = server.interface::<_, Workspaces1>(WORKSPACES_PATH).await?;
            Workspaces1::layouts_changed(iface.signal_emitter(), layouts).await
        }
        BusSignal::OverviewChanged { state, progress } => {
            let iface = server.interface::<_, Overview1>(OVERVIEW_PATH).await?;
            Overview1::state_changed(iface.signal_emitter(), *state, *progress).await
        }
        BusSignal::WindowsChanged => {
            let iface = server.interface::<_, Windows1>(WINDOWS_PATH).await?;
            Windows1::changed(iface.signal_emitter()).await
        }
        BusSignal::FocusChanged(id) => {
            let iface = server.interface::<_, Windows1>(WINDOWS_PATH).await?;
            Windows1::focus_changed(iface.signal_emitter(), *id).await
        }
        BusSignal::AgentsChanged => {
            let iface = server
                .interface::<_, crate::agent::Service>(crate::agent::PATH)
                .await?;
            crate::agent::Service::changed(iface.signal_emitter()).await
        }
        BusSignal::InputDevicesChanged => {
            let iface = server.interface::<_, Core1>(CORE_PATH).await?;
            Core1::input_devices_changed(iface.signal_emitter()).await
        }
        BusSignal::DialogWaits => {
            let iface = server.interface::<_, Core1>(CORE_PATH).await?;
            Core1::dialog_waits(iface.signal_emitter()).await
        }
        BusSignal::OutputsChanged => {
            let iface = server.interface::<_, Outputs1>(OUTPUTS_PATH).await?;
            Outputs1::changed(iface.signal_emitter()).await
        }
        BusSignal::FreeAreasChanged => {
            let iface = server.interface::<_, Outputs1>(OUTPUTS_PATH).await?;
            let outputs = iface.get().await;
            outputs.free_areas_changed(iface.signal_emitter()).await
        }
        BusSignal::BlurActiveChanged => core_prop!(blur_active_changed),
        BusSignal::IntroActiveChanged => core_prop!(intro_active_changed),
        BusSignal::IdleStatusChanged => core_prop!(idle_status_changed),
        BusSignal::NightLightChanged => core_prop!(night_light_changed),
        BusSignal::GamepadsChanged => core_prop!(gamepads_changed),
        BusSignal::VoiceChanged => core_prop!(voice_changed),
        BusSignal::VoiceLookingChanged => core_prop!(voice_looking_changed),
        BusSignal::ScreencastActiveChanged => core_prop!(screencast_active_changed),
        BusSignal::PanelsChanged => core_prop!(panels_changed),
    }
}

/// Emit `PropertiesChanged` for `org.workspacedesktop.Core1.BlurActive`.
pub fn emit_blur_active_changed(conn: &Connection) -> zbus::Result<()> {
    emit_signal(conn, &BusSignal::BlurActiveChanged)
}

/// Emit `PropertiesChanged` for `org.workspacedesktop.Core1.ScreencastActive`.
pub fn emit_screencast_active_changed(conn: &Connection) -> zbus::Result<()> {
    emit_signal(conn, &BusSignal::ScreencastActiveChanged)
}

/// Emit `org.workspacedesktop.Workspaces1.ActiveChanged(id)` from outside a handler.
pub fn emit_active_changed(conn: &Connection, id: u32) -> zbus::Result<()> {
    emit_signal(conn, &BusSignal::ActiveChanged(id))
}

#[cfg(test)]
mod style_tests {
    use std::cell::{Cell, RefCell};
    use std::task::Poll;

    // zbus reads nothing more from the connection while a queue is full, so the
    // answer only comes once somebody takes the signals out.
    #[test]
    fn a_burst_of_signals_does_not_keep_the_answer_away() {
        let (tx, rx) = async_channel::bounded::<()>(8);
        for _ in 0..8 {
            tx.try_send(()).unwrap();
        }
        let asked = Cell::new(0);
        let told = RefCell::new(Vec::new());
        let queue = rx.clone();
        let ask = || {
            asked.set(asked.get() + 1);
            let (queue, n) = (queue.clone(), asked.get());
            std::future::poll_fn(move |cx| {
                if queue.is_empty() {
                    return Poll::Ready(Some(n == 2));
                }
                cx.waker().wake_by_ref();
                Poll::Pending
            })
        };
        let follow = super::follow_style(Some(Box::pin(rx)), ask, |dark| {
            told.borrow_mut().push(dark);
            // The second answer is about the burst. Nothing follows it.
            if told.borrow().len() == 2 {
                tx.close();
            }
            true
        });
        zbus::block_on(futures_lite::future::or(follow, async {
            async_io::Timer::after(std::time::Duration::from_secs(20)).await;
            panic!("the answer never came");
        }));
        assert_eq!(*told.borrow(), [false, true]);
    }
}

#[cfg(test)]
mod signal_queue_tests {
    use super::{signal_queue, BusSignal};

    fn drain(rx: &super::SignalReceiver, n: usize) -> Vec<String> {
        (0..n)
            .map(|_| format!("{:?}", rx.recv().unwrap()))
            .collect()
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
