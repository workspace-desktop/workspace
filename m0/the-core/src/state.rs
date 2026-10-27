//! Compositor state and Wayland listener wiring.
//!
//! This is the smallvil `Smallvil` state, renamed and trimmed for M0. It owns the
//! Smithay protocol-state objects, the desktop [`Space`] (where windows live), the
//! seat, and the listening Wayland socket.

use std::{ffi::OsString, rc::Rc, sync::Arc, time::Duration};

use crate::bus::{self, BusSignal, DbusCmd, SharedState};
use crate::layout::{DropZone, Layout, LayoutArea, WinId, WinIdAllocator, Workspace};
use crate::CalloopData;
use smithay::{
    backend::renderer::element::solid::SolidColorBuffer,
    backend::renderer::gles::GlesRenderer,
    backend::renderer::utils::with_renderer_surface_state,
    desktop::{
        layer_map_for_output, LayerSurface as WlrDesktopLayerSurface, PopupManager, Space, Window,
        WindowSurfaceType,
    },
    input::{Seat, SeatState},
    output::Output,
    reexports::{
        calloop::{
            channel::{channel, Event},
            generic::Generic,
            timer::{TimeoutAction, Timer},
            EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction,
        },
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle,
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::{
            wlr_layer::{Layer as WlrLayer, WlrLayerShellState},
            xdg::XdgShellState,
        },
        shm::ShmState,
        socket::ListeningSocketSource,
    },
};

/// A GNOME-dash layer surface (a `reveal:overview` bar) — the-bar tags these so the Core
/// can gate their visibility on the overview. Everything else keeps `theshell-bar:*`.
pub fn is_dash_namespace(ns: &str) -> bool {
    ns.starts_with("theshell-dash:")
}

/// The whole compositor state, owned on the single calloop thread.
pub struct TheCore {
    pub start_time: std::time::Instant,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,

    /// Desktop helper for the **active** workspace: its windows (and the output)
    /// are mapped onto this plane. Inactive workspaces' windows live in their
    /// [`Workspace::stashed`](crate::layout::Workspace::stashed).
    pub space: Space<Window>,
    pub loop_signal: LoopSignal,

    /// Set true when a client asks the shell to exit (`org.theshell.Core1.Quit`), then the
    /// event loop is stopped. `run()` surfaces this so the process exits with a distinct code
    /// the supervisor reads as "end the session" rather than "restart the compositor".
    pub shutdown_requested: bool,

    /// Set when the compositor has hit a state it cannot serve the user from — today
    /// only "every connected monitor failed to light up". `run()` turns this into an
    /// `Err`, so the process exits non-zero and the session supervisor RESTARTS the
    /// compositor, instead of the exit-42 path that would end the session. Distinct
    /// from [`Self::shutdown_requested`] for exactly that reason.
    pub fatal: Option<String>,

    /// True once damage exists and a frame is owed; cleared at the top of the
    /// [`WinitEvent::Redraw`](crate::winit) handler. When false the winit backend
    /// idles (no busy-loop redraw). See [`Self::queue_redraw`].
    pub redraw_queued: bool,
    /// Set when a grab teardown changed which surface is under the cursor but
    /// couldn't refresh pointer focus itself (doing so inside the grab callback
    /// re-enters the PointerHandle). The input handler refreshes after the current
    /// pointer dispatch returns. See [[smithay-pointer-grab-reentrancy]].
    pub needs_pointer_refresh: bool,
    /// Latest client-requested cursor image (`wl_pointer.set_cursor` / cursor-shape).
    /// Only the udev backend draws it — nested, the host compositor owns the pointer.
    pub cursor_status: smithay::input::pointer::CursorImageStatus,
    /// Lazily built embedded fallback-arrow buffer for named cursors on the udev path
    /// (cached so the texture uploads once, not per frame). See [`crate::cursor`].
    pub cursor_fallback: Option<smithay::backend::renderer::element::memory::MemoryRenderBuffer>,
    /// Procedurally drawn resize cursors, built on first use (see [`crate::cursor`]).
    /// At most four entries, so a linear scan beats hashing.
    pub cursor_shapes: Vec<(
        smithay::input::pointer::CursorIcon,
        smithay::backend::renderer::element::memory::MemoryRenderBuffer,
    )>,
    /// The resize shape the COMPOSITOR is currently showing, or None when the cursor
    /// is whatever the client (or the default) set. Tracked so a hint is only cleared
    /// by whoever put it there.
    pub resize_hint: Option<smithay::input::pointer::CursorIcon>,
    /// `zwp_linux_dmabuf_v1`: delegate state + the global (created by whichever backend
    /// initializes first, advertising its renderer's formats). Without the global,
    /// GPU-buffer clients (browsers, GTK4-GL, mpv, games) fall back to wl_shm.
    pub dmabuf_state: smithay::wayland::dmabuf::DmabufState,
    pub dmabuf_global: Option<smithay::wayland::dmabuf::DmabufGlobal>,
    /// The udev GPU whose renderer created the dmabuf global (the primary GPU — its
    /// formats/feedback are what clients allocate against), so import validation tests
    /// against THAT renderer, not an arbitrary backend.
    pub dmabuf_main_node: Option<smithay::backend::drm::DrmNode>,
    /// The nested backend handle, kept so the dmabuf import path can validate buffers
    /// against the winit renderer (it lives behind Rc<RefCell> for the render loop).
    pub winit_backend: Option<
        std::rc::Rc<
            std::cell::RefCell<smithay::backend::winit::WinitGraphicsBackend<GlesRenderer>>,
        >,
    >,
    /// Live drag-to-tile preview: the drop zone + the rect to highlight, set by
    /// [`DragTileGrab`](crate::grabs::DragTileGrab) on each motion and cleared on
    /// release. Rendered as a translucent pill over the scene.
    pub drag_preview: Option<(DropZone, Rectangle<i32, Logical>)>,
    /// `start_time`-relative instant the current preview ZONE appeared, for the
    /// pill's fade/scale-in animation. Reset when the drop zone changes.
    pub drag_preview_since: Option<std::time::Duration>,
    /// Persistent solid-color buffer backing the drop pill — reused across frames so
    /// its render-element id is stable for damage tracking.
    pub drop_pill: SolidColorBuffer,
    /// Per-window persistent solid buffers for stack tab segments, so each tab's
    /// render element keeps a stable id across frames (damage tracking).
    pub tab_buffers: std::collections::HashMap<WinId, SolidColorBuffer>,
    /// Per-window persistent solid buffers for the size-constraint indicator tint.
    pub constraint_buffers: std::collections::HashMap<WinId, SolidColorBuffer>,
    /// Font system + glyph cache for rendering shell chrome text (stack tab labels).
    pub text_renderer: crate::text::TextRenderer,
    /// Cached stack-tab chrome (title labels, the "×" glyph, the icon request rate
    /// limit), rebuilt only when the underlying title/width changes. The tab icons
    /// themselves live in `icons`. See [`crate::overlay`].
    pub tab_chrome: crate::overlay::TabChromeCache,
    /// App icon rasters for the overview's results and the stack tabs, keyed by
    /// (name, size, scale, fallback) and bounded. Misses are rasterised by
    /// `icon_worker`, never in a paint pass (`crate::iconload`).
    pub icons: crate::iconload::IconCache,
    pub icon_worker: crate::iconload::IconWorker,
    /// True while an icon-request retry Timer is in flight (see
    /// [`crate::overlay::chrome_elements`]): the udev path calls the chrome builder once
    /// per CRTC, and without the guard a throttled icon would arm one timer per monitor.
    pub icon_retry_armed: bool,
    /// True between intercepting a `Super+T` press and its matching `t` release, so
    /// the release is swallowed too even if the user lets go of Super first (the
    /// client must not see an unmatched key-up). See [`crate::input`].
    pub pending_super_t_release: bool,
    /// Same swallow-the-release dance for `Super+Space` (summon the app launcher).
    pub pending_super_space_release: bool,
    /// Same swallow-the-release dance for `Super+F` (toggle the focused window float).
    pub pending_super_f_release: bool,
    /// Swallow the Delete release of the Ctrl+Alt+Super+Delete logout chord, so
    /// the key-up can't reach a client mid-shutdown.
    pub pending_logout_release: bool,
    /// Same, for `Super+M` (set Mixed) and `Super+G` (set Floating) — the mode-set keys.
    pub pending_super_m_release: bool,
    pub pending_super_g_release: bool,
    /// `app_id`s the user pinned to ALWAYS float (per-app permanent float, toggled with
    /// Super+Shift+F). Windows of these apps get `WindowState.force_float` set, so the
    /// Mixed layout floats them. Global across workspaces.
    pub always_float_apps: std::collections::HashSet<String>,
    /// True after a left-press was consumed as a tab / detach-button click, so the
    /// matching left-release is swallowed too (the client must not see a bare mouse-up
    /// with no preceding mouse-down). See [`crate::input`].
    pub pending_tab_release: bool,
    /// The overview state machine (M3 stage 1) + its persistent render chrome.
    pub overview: crate::overview::OverviewMode,
    /// Type-erased "render the scene offscreen and save a PNG" hook, installed by the
    /// active backend (winit or udev; `None` in tests — `Core1.Screenshot` then logs
    /// and no-ops). Deliberately NOT frame-coupled: the winit window only gets host
    /// frames while visible, and a udev CRTC may be mid-flip. See [`crate::screenshot`].
    #[allow(clippy::type_complexity)]
    pub screenshot_hook: Option<
        Rc<dyn Fn(&mut TheCore, Option<Rectangle<i32, Logical>>, &std::path::Path, Option<&str>)>,
    >,
    /// The raw-pixel capture for `zwlr_screencopy` (see [`crate::screencopy`]): renders the
    /// scene into the given reusable target and hands the damage and the `Abgr8888`
    /// read-back to the sink (see [`crate::screenshot::capture_offscreen`]). False on
    /// failure. Same backend-renderer bridge as [`screenshot_hook`]; `None` until a
    /// backend installs it. The region is in GLOBAL space coordinates (multi-output
    /// backends resolve + translate it; single-output global == local).
    #[allow(clippy::type_complexity)]
    pub capture_hook: Option<
        Rc<
            dyn Fn(
                &mut TheCore,
                Option<Rectangle<i32, Logical>>,
                bool, // overlay the cursor (screencopy's `overlay_cursor`)
                &mut Option<crate::screenshot::CaptureTarget>,
                &mut dyn crate::screenshot::CaptureSink,
            ) -> bool,
        >,
    >,
    /// Armed on a bare Super press; any other key (or a pointer button) turns the tap
    /// into a chord and disarms it. A Super release while armed toggles the overview.
    pub pending_super_overview: bool,
    /// `start_time`-relative instant of the last completed bare-Super tap: a second
    /// tap within the double-tap window upgrades WINDOW_PICKER to APP_GRID (GNOME's
    /// double-Super; works on a real TTY session — nested hosts usually eat Super).
    pub last_super_tap: Option<std::time::Duration>,
    /// Swallow-the-release flag for the Esc that closed the overview.
    pub pending_esc_release: bool,
    /// Swallow-the-release flag for the PrintScreen that opened the screenshot UI.
    pub pending_print_release: bool,
    /// `start_time`-relative instant of the last accepted screenshot. Each capture
    /// renders the scene offscreen + blocks on glReadPixels on THIS (compositor)
    /// thread; any session-bus peer can enqueue captures unboundedly, so we rate-limit
    /// to keep a flood from starving input/frames. Dropped captures degrade cleanly:
    /// the-shot already polls for the file with a timeout.
    pub last_screenshot: Option<std::time::Duration>,
    /// Button codes whose PRESS the overview consumed (thumb/tile/backdrop click):
    /// exactly those releases are swallowed — even if that click closed the overview —
    /// while releases of buttons whose press was forwarded (the bar, or pressed before
    /// the overview opened) always reach the client, or its implicit grab wedges.
    pub pending_overview_releases: std::collections::HashSet<u32>,
    /// Handles to launcher processes we spawned, kept only so finished ones can be
    /// reaped (`try_wait`) at the next spawn — bounding zombies without blocking.
    /// See [`Self::spawn_launcher`].
    pub launcher_children: Vec<std::process::Child>,
    /// Same reap-only tracking for the screenshot UI — SEPARATE from the launcher's
    /// vec, which toggle_launcher treats as "the running launcher" (SIGUSR1 target);
    /// mixing them in would make Super+Space signal the wrong process.
    pub shot_children: Vec<std::process::Child>,
    /// The pre-warmed app grid (the-grid), spawned hidden at startup so the first open
    /// is instant (no cold gjs + app-discovery on the click path). It's a unique
    /// GApplication — the dock button's spawn just activates this resident instance.
    /// Reap-only tracking, like the launcher. See [`Self::spawn_grid`].
    pub grid_children: Vec<std::process::Child>,
    /// GNOME-dash layer surfaces (`reveal:overview` bars, namespace `theshell-dash:*`)
    /// that we've UNMAPPED from their output's LayerMap because the overview is closed.
    /// The client keeps them mapped its side; we stash them here so they can be re-mapped
    /// (shown) the moment the overview opens. See [`Self::reconcile_dash_layers`].
    pub hidden_dashes: Vec<(Output, WlrDesktopLayerSurface)>,
    /// Frame-timing diagnostics (Diagnostics1 + the perf HUD).
    pub perf: crate::perf::PerfStats,
    /// GNOME-style reduced animations: set on virtual/software GPUs (vmwgfx,
    /// virtio, …) where every animation frame is a full software composite
    /// that starves input. Stage changes jump, fades run very short. Override
    /// with THESHELL_REDUCED_ANIMATIONS=1/0.
    pub reduced_animations: bool,
    /// Rounded corners and the open, close and move animations (see `scene`).
    pub polish: crate::scene::Polish,
    /// Blur behind shell surfaces (see `blur`).
    pub blur: crate::blur::BlurState,
    /// The overview's blurred wallpaper per output (see `crate::backdrop`).
    pub backdrop: crate::backdrop::BackdropState,
    /// True when the primary GPU is a virtual one (vmwgfx & friends). Beyond
    /// reduced animations, this disables DRM plane offloads: virtual cursor/
    /// overlay planes are notoriously broken (the classic "black squares
    /// around the cursor" on vmwgfx) — compose everything on the primary.
    pub virtual_gpu: bool,
    /// True when a vmwgfx device is present — scopes the FULL-FRAME damage
    /// workaround (see `damage_all_buffer`) to the one driver that needs it.
    /// Other virtual drivers (vboxvideo, virtio) handle partial updates fine,
    /// and full-frame flooding THEM makes the host-side upload fall visibly
    /// behind (high fps counter, chunked screen updates).
    pub vmwgfx: bool,
    /// Hot-corner hysteresis: true while the pointer sits in the top-left
    /// trigger zone, so one shove toggles the overview exactly once and the
    /// pointer must leave the (larger) re-arm zone before it can fire again.
    pub hot_corner_inside: bool,
    /// Accumulated wheel travel while the overview is up — scrolling walks
    /// workspaces (GNOME), one step per wheel notch (±15.0).
    pub overview_scroll_accum: f64,
    /// PHYSICAL keys ((device id, keycode) -> press time) whose VT-chord release
    /// is still owed. Exact per-key ownership: another keyboard's identical F key
    /// can never consume this key's pending state. A PLAIN re-press of the same
    /// physical key clears its entry (a clean new pair begins); [`VT_PENDING_TTL`]
    /// is map hygiene only and never gates swallowing.
    pub pending_vt_release: std::collections::HashMap<(String, u32), std::time::Instant>,
    /// Physical keys ((device id, keycode)) pressed while a screen was frozen
    /// after a GPU loss. Their presses reached no client, so their releases
    /// are swallowed too.
    pub frozen_keys: std::collections::HashSet<(String, u32)>,
    /// A pointer focus update was held back while a screen was frozen after a
    /// GPU loss (see `TheCore::resume_pointer_after_freeze`).
    pub pointer_refresh_due: bool,
    /// The screens whose bars a fullscreen window hides, as last seen by
    /// `crate::barhide::note_change`.
    pub bars_covered: Vec<String>,
    /// An overview or workspace slide animation was running at the last frame
    /// (`crate::barhide::track_pointer`).
    pub bars_moving: bool,
    /// The keyboard is held by a `FreezeGrab` while a GPU loss freezes the
    /// screens, and the focus asked for meanwhile.
    pub freeze_grab: bool,
    pub focus_after_freeze: Option<Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>>,
    /// In-flight workspace-switch slide (purely visual; the logical switch is
    /// instant). `None` when settled. See workspace.rs / overview.rs.
    pub ws_slide: Option<crate::ws_slide::WsSlide>,
    /// wl_surfaces whose zwlr_layer_surface role object the client has destroyed.
    /// smithay 0.7.0 resets their cached layer state to size 0×0 / no anchors but
    /// leaves its validating pre-commit hook installed, so the client's perfectly
    /// legal teardown commit (attach nil + commit, as gtk4-layer-shell sends) would
    /// be answered with a fatal InvalidSize protocol error. Our own earlier-running
    /// hook (see `CompositorHandler::new_surface`) consults this set and legalizes
    /// the reset state instead of letting the client die.
    pub dead_layer_surfaces: std::collections::HashSet<crate::handlers::SurfaceId>,
    /// True when the backend sets the OUTPUT transform to `Flipped180` as its own
    /// scanout arrangement (winit renders into a window whose rows are already
    /// GL-oriented) rather than as a rotation the user asked for. Captures must
    /// not treat it as one: see [`TheCore::visible_transform`].
    pub nested_output_flip: bool,
    /// A window `reconcile_window_outputs` must leave alone, with its committed size
    /// at the time: the one `hand_window_to_output` just moved to another screen (a
    /// tile drop, an overview drop), whose COMMITTED size is still the old one (a
    /// drag-restored maximised window is waiting on the client to shed it), so its
    /// centre may lie on the screen it came from — reconcile would read that stale
    /// centre and undo the hand-over. Ends when a commit changes that size (the
    /// client caught up; its centre is the truth again), or when a new drag or
    /// hand-over of the window supersedes it — not after one arrange: a second
    /// arrange in the window (a work-area change, an output update) bounced it just
    /// the same (review).
    pub reconcile_exempt: Option<(crate::layout::WinId, smithay::utils::Size<i32, Logical>)>,
    /// The logout app teardown's completion flag (see `start_shutdown_fade`): the
    /// thread stopping `app.slice` sets it, and `finish_shutdown` holds the exit on
    /// it. `None` until a quit begins.
    pub apps_teardown: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Exactly one logout retry timer at a time (see `finish_shutdown`).
    pub shutdown_retry_armed: bool,
    /// Screencopy requests parked for the next drain tick (see
    /// `TheCore::screencopy_enqueue` for why they are not served inline).
    pub screencopy_pending: Vec<crate::screencopy::PendingCopy>,
    /// `copy_with_damage` requests waiting for their output to change (see
    /// `TheCore::screencopy_output_damaged`).
    pub screencopy_held: Vec<crate::screencopy::PendingCopy>,
    /// Kept render targets and per-client damage, one per capture shape.
    pub screencopy_shapes: Vec<crate::screencopy::Shape>,
    /// One screencopy drain timer at a time.
    pub screencopy_drain_armed: bool,
    /// One idle-target eviction timer at a time.
    pub screencopy_evict_armed: bool,
    /// A cursor-image wake for held captures is queued on the idle list.
    pub screencopy_cursor_wake_queued: bool,
    /// Whether a screencast runs, for `Core1.ScreencastActive`.
    pub screencopy_cast: crate::screencopy::CastActivity,
    /// The keyboard-interactive layer surface we currently treat as the keyboard-focus
    /// owner (e.g. the launcher), if any. Tracked so focus is only (re)assigned when
    /// the *owning layer* changes, never re-grabbed out from under a focus the user
    /// moved elsewhere. See [`TheCore::refresh_layer_keyboard_focus`].
    pub focused_layer: Option<WlSurface>,
    /// The screen of the user's LAST interaction: a pointer motion or press stamps
    /// the screen under the cursor, a key press the screen of whatever holds the
    /// keyboard. A BRAND-NEW window opens here (`new_window_layout_target`).
    ///
    /// Neither simpler rule survived contact with a real desk. The pointer alone
    /// routed keyboard launches to whatever monitor the cursor was RESTING on
    /// ("typed in the overview on the primary, the app opened tiled into the side
    /// monitor's portrait area"). The focused window's screen alone routed every
    /// launch to wherever an editor held the keyboard — clicking the launcher on
    /// the main screen still opened on the side monitor, because the launcher had
    /// closed and focus had returned to the editor by the time the app mapped
    /// ("new windows now all open on the left screen"). The last thing the user
    /// actually touched is the screen they mean.
    pub attention_output: Option<String>,
    /// Keyboard focus to restore (the window that had it) once the last interactive
    /// layer surface goes away. See [`TheCore::refresh_layer_keyboard_focus`].
    pub focus_before_layer: Option<WlSurface>,
    /// A gutter drag's motion, accumulated between frames: (the gutter, the screen
    /// it is on, the fraction of the split still to apply). Applied by
    /// [`TheCore::flush_gutter_resize`] on a 16 ms timer, so a drag arranges the
    /// screen once per frame instead of once per pointer event.
    pub gutter_pending: Option<(crate::layout::Gutter, String, f32)>,
    /// True while the flush timer for `gutter_pending` is armed.
    pub gutter_flush_armed: bool,
    /// The ON-DEMAND layer surface holding the keyboard non-modally, if any: a bar
    /// set to `keyboard: on-demand`, the wallpaper's edit HUD. It got the keyboard
    /// by being clicked, and a window click takes it back. Never a modal owner —
    /// only [`Self::focused_layer`] is. See [`TheCore::focus_on_demand_layer`].
    pub on_demand_layer: Option<WlSurface>,
    /// Keyboard focus to restore when the on-demand layer goes away, unless the
    /// user moved focus elsewhere meanwhile.
    pub focus_before_on_demand: Option<WlSurface>,
    /// Handle used to arm the one-shot redraw [`Timer`] from `commit()` (and the
    /// other damage sources) without re-entering the winit event source.
    pub loop_handle: LoopHandle<'static, CalloopData>,
    /// Type-erased "ask the nested winit window to redraw" callback, installed by
    /// [`init_winit`](crate::winit::init_winit). `None` until the backend is up
    /// (e.g. in the bus-probe / tests, which never start winit), so
    /// [`Self::queue_redraw`] is a harmless no-op there. `Rc`-backed: shared with
    /// the winit source, both run on the single calloop thread.
    pub winit_redraw: Option<Rc<dyn Fn()>>,
    /// TTY-backend state (libseat session + per-GPU DRM/render backends). `None` on the
    /// winit backend (and in tests). Set by [`init_udev`](crate::udev::init_udev).
    pub udev: Option<crate::udev::UdevData>,

    // Minimal in-memory workspace state (no dynamic-workspace policy in M0).
    /// Index of the active workspace (`0..WORKSPACE_COUNT`).
    pub active_workspace: usize,
    /// Workspace counting policy (dynamic like GNOME, or a fixed count).
    /// Persisted in ~/.config/theshell/workspaces.json.
    pub workspace_policy: crate::workspace::WorkspacePolicy,
    /// Where a macOS-style fullscreened window returns to: window id → the
    /// ORIGIN workspace's stable id (indexes shift; identities don't).
    pub fullscreen_origins: std::collections::HashMap<crate::layout::WinId, u64>,
    /// Windows whose workspace of their own came from a maximise (not from
    /// fullscreen). Fullscreen and maximise share that one home; this says which
    /// state brought it, so clearing the other one does not take it away.
    pub maximize_homes: std::collections::HashSet<crate::layout::WinId>,
    /// Windows the user minimised (see [`crate::layout::Minimized`]). The taskbar
    /// lists them from the Windows1 snapshot with state `minimized`; `Activate`
    /// or `SetState(id, "minimized", false)` puts one back.
    pub minimized: Vec<crate::layout::Minimized>,
    /// Sysnames of the libinput devices that are touchpads, so a scroll or button
    /// event is charged to the right class's settings (mouse vs touchpad).
    pub touchpad_ids: std::collections::HashSet<String>,
    /// Extra-button presses an action consumed; the matching release is swallowed
    /// too so no client ever sees a bare mouse-up.
    pub swallowed_buttons: std::collections::HashSet<(String, u32)>,
    /// Fractional v120 scroll left over after scaling, per (device, axis): the
    /// wire carries whole units, and dropping the fraction on every event would
    /// under-scroll a high-resolution wheel forever (review).
    pub scroll_v120_carry: std::collections::HashMap<(String, u8), f64>,
    /// Re-entrancy guard for [`TheCore::ensure_workspace_invariant`].
    pub workspace_invariant_running: bool,
    /// The fixed set of workspaces. Each owns its placement [`Layout`] and, while
    /// inactive, its stashed windows; the ACTIVE workspace keeps its windows in
    /// [`Self::space`] instead (so the `Space` stays authoritative for what is on
    /// screen). Indexed by workspace.
    pub workspaces: Vec<Workspace>,
    /// Monotonic allocator for the stable [`WinId`](crate::layout::WinId) minted
    /// at `new_toplevel`.
    pub win_ids: WinIdAllocator,
    /// Lock-free snapshot the bus thread reads (active workspace, workspace ids).
    pub shared: Arc<SharedState>,
    /// Channel to the dedicated bus-emit thread: the compositor sends a [`BusSignal`]
    /// here and that thread does the blocking zbus emit (`ActiveChanged`,
    /// `Overview1.StateChanged`) — which must NOT run on the calloop thread. `None` if
    /// no session bus was available at startup (or the emit thread couldn't spawn).
    pub bus_signal_tx: Option<bus::SignalSender>,
    /// A clone of the calloop `DbusCmd` sender, so the private control channel's reader
    /// thread (see [`crate::control`]) can marshal privileged captures onto the same
    /// compositor-thread dispatch the session bus uses. `None` if the bus never started.
    pub dbus_cmd_tx: Option<calloop::channel::Sender<DbusCmd>>,
    /// The SYSTEM MODAL surface (S2), or `None`. Set ONLY over the private control
    /// channel (a `MODAL <ns>` request from the-prompt, which the Core spawned with the
    /// control fd), so no untrusted app can claim it. While set, ALL pointer and
    /// keyboard input routes to this surface and nothing else — a password/consent
    /// prompt can't be clicked through, focus-stolen, or keylogged by another client.
    pub modal: Option<WlSurface>,
    /// A window that mapped while the OVERVIEW was showing and therefore hasn't
    /// taken keyboard focus yet (a fresh map must not steal the picker's
    /// keyboard). `set_overview(false)` drains it; an explicit window pick
    /// (`focus_window_by_id`) clears it — the user's choice wins.
    pub pending_map_focus: Option<Window>,

    /// A modal role requested for a namespace whose layer surface hasn't mapped yet.
    /// The control-channel `MODAL` message and the client's Wayland surface commit race
    /// through independent sockets; if the request wins, we stash the namespace here and
    /// apply it from [`handle_layer_commit`](crate::handlers) the moment the surface maps.
    pub pending_modal: Option<String>,

    /// The secret namespace token of the currently-granted (or pending) modal. `MODAL_OFF`
    /// must present the same token to clear the role, so no other control-channel holder
    /// (e.g. the-shot) can drop an unrelated prompt's input isolation.
    pub modal_ns: Option<String>,

    /// The live the-prompt process, if one is up. The modal role is claimed
    /// asynchronously (the child sends `MODAL` back over the socket), so gating a second
    /// confirm on `self.modal` alone races two back-to-back spawns — gate on the PROCESS,
    /// which is alive for the whole in-flight+visible window.
    pub prompt_child: Option<std::process::Child>,
    /// Prompts killed by a cancel or the deadline, waiting to be reaped off the
    /// dispatch path (see `kill_prompt_reap_later`). Out of `prompt_child` at
    /// once, so a confirm arriving within the reap window is not refused as
    /// "already active", nor reaped with a blocking wait.
    pub dying_prompts: Vec<std::process::Child>,

    /// The resident the-portal process (consent portal / polkit-agent host), spawned once at
    /// startup with a `Channel::Portal` control fd. Killed on Drop.
    pub portal_child: Option<std::process::Child>,
    /// Crash-loop guard for the portal respawn path (see [`Self::reap_launchers`]).
    pub portal_guard: RespawnGuard,
    /// Same for the pre-warmed app grid.
    pub grid_guard: RespawnGuard,
    /// Coalesce window for `OpenScreenshotUI` triggers (see [`Self::spawn_shot_ui`]).
    pub last_shot_spawn: Option<std::time::Instant>,

    /// Display configuration policy: saved EDID-keyed profiles, the desired
    /// per-connector config, and the live mirror/disabled/primary maps
    /// (see [`crate::displays`]).
    pub displays: crate::displays::DisplayState,
    /// The armed confirm-window watchdog for an unconfirmed `Outputs1.Apply`
    /// (fires [`Self::revert_pending_outputs`]). At most one outstanding.
    pub display_revert_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    /// Rate limit for commit-driven Windows1 publishes (see [`crate::windows`]).
    pub windows_throttle: crate::windows::WindowsThrottle,
    /// The timer that sends the trailing Windows1 publish, and when it fires.
    pub windows_publish_timer:
        Option<(smithay::reexports::calloop::RegistrationToken, std::time::Instant)>,
    /// Bumped by every [`Self::arrange_all`]. A window's per-commit autofloat check
    /// runs again after a change here, since an arrange can hand it to a layout
    /// that has not decided its placement yet.
    pub layout_epoch: u64,

    /// Session-exit fade: set (to the start instant, as start_time elapsed) by
    /// `Core1.Quit`; the scene fades to black over ~320ms, THEN the loop stops.
    pub shutdown_fade_started: Option<std::time::Duration>,
    /// A monitor was plugged in or unplugged: every screen's frame shrinks around
    /// its centre, holds while the bars re-home, and grows back. `Some(t)` is when
    /// it started (relative to `start_time`); see [`Self::hotplug_pulse_scale`].
    pub hotplug_pulse_started: Option<std::time::Duration>,
    /// The full-desktop black rect the fade renders (resized to the outputs bbox).
    pub shutdown_fade_buffer: SolidColorBuffer,
    /// Virtual-GPU damage forcer: a fully TRANSPARENT full-screen solid whose
    /// buffer is `update()`d every rendered frame — each update bumps its damage
    /// commit, so the damage tracker reports the whole output dirty and the
    /// commit's damage clips are full-frame. VirtualBox's emulated VMSVGA wedges
    /// the display engine on partial-damage uploads (kernel: `vmwgfx ... Failed
    /// to open channel`, the black-squares-then-black crash); full frames only
    /// never exercise that path. Unused (never updated) on real hardware.
    pub damage_all_buffer: SolidColorBuffer,
    /// Boot splash: a "Workspace" wordmark centered on the first output while
    /// the session assembles; dismissed (fade-out) when the first layer surface
    /// arrives (bar/wallpaper) or after a timeout. `None` = not yet dismissed;
    /// `Some((at, from_alpha))` — the fade-out starts from the alpha the
    /// fade-in had actually reached (no brightness jump on fast startups).
    pub boot_splash_dismissed: Option<(std::time::Duration, f32)>,
    /// Lazily rasterized wordmark (see overlay.rs; size in the tuple).
    pub boot_splash_buffer:
        Option<(smithay::backend::renderer::element::memory::MemoryRenderBuffer, (i32, i32))>,

    /// Whether the current prompt lifecycle has ever held the modal role. Distinguishes a
    /// prompt that is still IN-FLIGHT (spawned, not yet claimed — a second confirm must be
    /// refused to avoid the async-claim race) from one that already claimed and RELEASED
    /// the role (sent `MODAL_OFF`, now just exiting — a second confirm may proceed). Reset
    /// at each spawn; set when `apply_modal` grants.
    pub modal_claimed: bool,

    /// The confirm currently in flight: the awaiting caller's one-shot reply, paired with
    /// the SECRET namespace token minted for its prompt. The awaiting `Core1.Confirm` parks
    /// on the reply until the-prompt reports the decision. Matching `RESULT`'s token against
    /// THIS stored token (not the live `modal_ns`, which surface teardown clears) ties the
    /// decision to the right prompt AND survives the prompt tearing down its surface before
    /// the control message is processed. Resolved exactly once — on a matching `RESULT`, or
    /// `cancel` if the prompt dies / is superseded — so the caller never hangs.
    pub pending_confirm: Option<(async_channel::Sender<String>, String)>,

    // Smithay protocol state.
    pub compositor_state: CompositorState,
    /// wp_fractional_scale_v1 + wp_viewporter — clients that speak them render
    /// natively at fractional output scales (crisp text at 125%/150%) instead
    /// of integer-scaling and being resampled.
    pub fractional_scale_state: smithay::wayland::fractional_scale::FractionalScaleManagerState,
    /// xdg-system-bell: terminals ring this on e.g. backspace-at-empty; we
    /// answer with the user's chosen alert sound (see `Self::ring_bell`).
    pub system_bell_state: smithay::wayland::xdg_system_bell::XdgSystemBellState,
    /// Monotonic gate so a bell storm (hold backspace) can't stack players.
    pub last_bell: std::cell::Cell<std::time::Duration>,
    /// Every libinput device the TTY backend currently owns, so a settings
    /// change can be re-applied to the hardware that's already plugged in (a
    /// device that arrives later is configured on its `DeviceAdded`). Empty on
    /// the nested winit backend, which has no libinput devices of its own.
    pub input_devices: Vec<smithay::reexports::input::Device>,
    /// The last `input` section that PARSED. Device hot-plug must not re-read
    /// the file: a replug that races a settings write would see the half-written
    /// document, get `None`, and — because an absent key now actively restores
    /// the device default — reset the arriving device to factory settings
    /// instead of applying the user's. Reads happen only on an explicit reload.
    pub input_cfg: crate::inputcfg::InputCfg,
    pub viewporter_state: smithay::wayland::viewporter::ViewporterState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_activation_state: smithay::wayland::xdg_activation::XdgActivationState,
    /// Rio mode's menu, sweep and pending swept rectangle (see [`crate::rio`]).
    pub rio: crate::rio::RioState,
    /// Escape asked to end the rio interaction; acted on once the keyboard
    /// filter has returned, where dropping a pointer grab is safe.
    pub rio_cancel_pending: bool,
    /// "New window" placeholders the compositor spawned (rio sweeps), reaped by
    /// [`TheCore::reap_placeholders`].
    pub placeholder_children: Vec<std::process::Child>,
    /// "New window" placeholders waiting for the app they launched (see
    /// [`crate::windows::PlaceholderWait`]).
    pub placeholders: Vec<crate::windows::PlaceholderWait>,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<TheCore>,
    pub data_device_state: DataDeviceState,
    pub popups: PopupManager,
    /// The popup grab currently installed on the seat, if any.
    ///
    /// smithay keeps its grab stack in the SEAT's user_data — one stack shared by every
    /// client — and `PopupPointerGrab::unset` tears down only the KEYBOARD grab. So
    /// dropping the pointer grab from outside (a workspace switch, the overview opening,
    /// a modal appearing) leaves the popup alive AND still recorded as the seat's
    /// topmost grab, with nothing left that could ever dismiss it. From that moment the
    /// next `xdg_popup.grab` from ANY client whose parent is not that orphan is killed
    /// with `not_the_topmost_popup` — one client's stale menu executing another client's
    /// process. Holding the grab here is what lets [`Self::dismiss_popup_grab`] unwind it
    /// properly instead of orphaning it.
    pub popup_grab: Option<smithay::desktop::PopupGrab<TheCore>>,
    /// The client that received the latest button or key event, with the serials it
    /// has received since. An `xdg_popup.grab` must come from that client and name one
    /// of them.
    pub recent_inputs: crate::inputserial::RecentInputs<smithay::reexports::wayland_server::backend::ClientId>,

    pub seat: Seat<Self>,
}

/// Crash-loop guard for resident components (the-portal, the pre-warmed grid).
/// A child that dies within [`RespawnGuard::MIN_UPTIME`] counts as a "fast
/// crash"; consecutive fast crashes back off exponentially (2/4/8/16s, capped)
/// and after [`RespawnGuard::MAX_FAST_CRASHES`] the component is abandoned for
/// the session — a persistently crashing child must not be fork+exec'd at ~1Hz
/// forever (each spawn blocks the compositor thread, and for the portal it
/// re-publishes privileged D-Bus names every time).
#[derive(Default)]
pub struct RespawnGuard {
    consecutive_fast: u32,
    spawned_at: Option<std::time::Instant>,
    not_before: Option<std::time::Instant>,
    gave_up: bool,
}

impl RespawnGuard {
    const MIN_UPTIME: std::time::Duration = std::time::Duration::from_secs(5);
    const MAX_FAST_CRASHES: u32 = 5;
    const BACKOFF_CAP: std::time::Duration = std::time::Duration::from_secs(16);

    /// Record a spawn (for uptime measurement on the next exit).
    fn note_spawn(&mut self) {
        self.spawned_at = Some(std::time::Instant::now());
    }

    /// Record an observed exit: classify fast/slow, set the backoff (or give up).
    fn note_exit(&mut self) {
        let fast = self
            .spawned_at
            .is_some_and(|t| t.elapsed() < Self::MIN_UPTIME);
        self.consecutive_fast = if fast { self.consecutive_fast + 1 } else { 0 };
        if self.consecutive_fast >= Self::MAX_FAST_CRASHES {
            if !self.gave_up {
                tracing::error!(
                    "resident component crash-looping ({} fast crashes); \
                     not respawning it again this session",
                    self.consecutive_fast
                );
            }
            self.gave_up = true;
            return;
        }
        let secs = if self.consecutive_fast == 0 {
            0
        } else {
            1u64 << self.consecutive_fast.min(4)
        };
        let delay = std::time::Duration::from_secs(secs).min(Self::BACKOFF_CAP);
        self.not_before = Some(std::time::Instant::now() + delay);
    }

    fn gave_up(&self) -> bool {
        self.gave_up
    }

    /// Still inside the MIN_UPTIME classification window of the last spawn — a
    /// crash now would be "fast", so the reaper should keep watching promptly.
    fn monitoring(&self) -> bool {
        self.spawned_at
            .is_some_and(|t| t.elapsed() < Self::MIN_UPTIME)
    }

    /// Time until a respawn is allowed, or `None` if one is allowed now.
    fn wait_remaining(&self) -> Option<std::time::Duration> {
        self.not_before
            .and_then(|t| t.checked_duration_since(std::time::Instant::now()))
    }
}

impl TheCore {

    /// The primary output per the displays config, falling back to the first
    /// mapped output (None only while no output exists at all). Everything that
    /// needs "the main screen" (default layer-surface placement, default bar
    /// homes) resolves through here so one definition of primary exists.
    pub fn primary_output(&self) -> Option<smithay::output::Output> {
        self.displays
            .primary
            .as_deref()
            .and_then(|p| self.space.outputs().find(|o| o.name() == p))
            .or_else(|| self.space.outputs().next())
            .cloned()
    }
    pub fn new(event_loop: &mut EventLoop<'static, CalloopData>, display: Display<Self>) -> Self {
        let start_time = std::time::Instant::now();
        let dh = display.handle();
        // Captured before `event_loop` is borrowed for the socket/bus sources; the
        // redraw Timer is armed through this from commit() and friends.
        let loop_handle = event_loop.handle();

        // Boot-splash timeout backstop: a REAL timer — the alpha path only runs
        // while frames render, so an idle session whose bar/wallpaper failed to
        // start would otherwise show the wordmark forever.
        if let Err(e) = loop_handle.insert_source(
            smithay::reexports::calloop::timer::Timer::from_duration(Self::SPLASH_TIMEOUT),
            |_, _, data| {
                data.state.dismiss_boot_splash();
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            },
        ) {
            tracing::warn!(error = %e, "boot splash: timeout backstop failed to arm");
        }

        let compositor_state = CompositorState::new::<Self>(&dh);
        let fractional_scale_state =
            smithay::wayland::fractional_scale::FractionalScaleManagerState::new::<Self>(&dh);
        let system_bell_state =
            smithay::wayland::xdg_system_bell::XdgSystemBellState::new::<Self>(&dh);
        let viewporter_state = smithay::wayland::viewporter::ViewporterState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xdg_activation_state =
            smithay::wayland::xdg_activation::XdgActivationState::new::<Self>(&dh);
        // Hidden from Flatpak and Snap clients (see `ClientState::layer_shell_allowed`).
        let layer_shell_state =
            WlrLayerShellState::new_with_filter::<Self, _>(&dh, layer_shell_visible);
        // Keep Abgr8888 available for the dormant, future portal-authorized screencopy
        // path so it can accept the GL read-back without a swizzle.
        let shm_state = ShmState::new::<Self>(
            &dh,
            vec![smithay::reexports::wayland_server::protocol::wl_shm::Format::Abgr8888],
        );
        // zwlr_screencopy IS advertised — but only to the screencast portal, via
        // `GlobalDispatch::can_view` on the manager (see `crate::screencopy`). The
        // protocol has no consent step, so every other client is denied even the sight
        // of the global; the portal is what asks the user. This is what lets
        // xdg-desktop-portal-wlr serve `org.freedesktop.impl.portal.ScreenCast`, which
        // is how OBS and friends capture the screen.
        dh.create_global::<Self, crate::screencopy::ScreencopyManager, _>(3, ());
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let popups = PopupManager::default();

        // One seat with a keyboard and pointer. M0 assumes both are always
        // present (no hot-plug tracking).
        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "winit");
        // Keep a keyboard present even if the user's XKB_DEFAULT_* env points at a
        // keymap libxkbcommon can't compile: a bad env shouldn't abort the whole
        // compositor at startup. Try the env-derived default, then fall back to an
        // explicit, always-compilable us layout. (Other code assumes a keyboard exists,
        // so we keep one rather than continuing keyboardless.)
        // Key repeat comes from config.json's `input.keyboard` section (Settings ->
        // Keyboard -> Repeat rate); an absent section — or an unreadable config,
        // which is all we can do at startup — yields the Core's historical
        // 200 ms / 25 Hz, so nothing changes for a user who never touched it.
        let input_cfg_at_start = crate::inputcfg::read().unwrap_or_default();
        let repeat = input_cfg_at_start.keyboard;
        if let Err(e) = seat.add_keyboard(Default::default(), repeat.repeat_delay, repeat.repeat_rate) {
            tracing::warn!(
                error = ?e,
                "keyboard init failed with the default xkb config (bad XKB_DEFAULT_*?); \
                 falling back to the us layout"
            );
            let fallback = smithay::input::keyboard::XkbConfig {
                rules: "evdev",
                model: "pc105",
                layout: "us",
                variant: "",
                options: None,
            };
            seat.add_keyboard(fallback, repeat.repeat_delay, repeat.repeat_rate)
                .expect("keyboard init failed even with the us fallback xkb config");
        }
        seat.add_pointer();

        let space = Space::default();
        let socket_name = Self::init_wayland_listener(display, event_loop);
        let loop_signal = event_loop.get_signal();

        // Virtual-GPU detection happens HERE, before the bus name goes up:
        // clients read Core1.ReducedAnimations exactly once at startup, so the
        // value must be final before the supervisor can start them. All DRM
        // cards must be virtual/software to qualify — a hybrid box with one
        // real GPU keeps full animations and plane offloads.
        let virtual_gpu_detected = {
            let virt = is_virtual_driver;
            let mut drivers: Vec<String> = Vec::new();
            if let Ok(dir) = std::fs::read_dir("/sys/class/drm") {
                for entry in dir.flatten() {
                    let name = entry.file_name();
                    let name = name.to_string_lossy().into_owned();
                    if !name.starts_with("card") || name.contains('-') {
                        continue;
                    }
                    if let Ok(link) = std::fs::read_link(entry.path().join("device/driver")) {
                        if let Some(driver) = link.file_name() {
                            drivers.push(driver.to_string_lossy().into_owned());
                        }
                    }
                }
            }
            let any_vmwgfx = drivers.iter().any(|d| d == "vmwgfx");
            (
                !drivers.is_empty() && drivers.iter().all(|d| virt(d)),
                any_vmwgfx,
            )
        };
        let (virtual_gpu_detected, vmwgfx_detected) = virtual_gpu_detected;
        if virtual_gpu_detected {
            tracing::info!(
                vmwgfx = vmwgfx_detected,
                "virtual GPU(s) detected — reduced animations, primary-plane compositing"
            );
        }

        // Workspace policy: GNOME-style dynamic by default (starts with one
        // workspace; the invariant grows it), or a persisted fixed count.
        let workspace_policy = crate::workspace::WorkspacePolicy::load();
        let initial_count = match workspace_policy {
            crate::workspace::WorkspacePolicy::Dynamic => 1,
            crate::workspace::WorkspacePolicy::Fixed { count } => count.clamp(1, 16),
        };
        let shared = SharedState::new(0, initial_count as u32);
        shared.set_reduced_animations(match std::env::var("THESHELL_REDUCED_ANIMATIONS") {
            Ok(v) => v == "1",
            Err(_) => virtual_gpu_detected,
        });
        shared.set_workspace_policy_json(
            serde_json::to_string(&workspace_policy).unwrap_or_default(),
        );
        let workspaces = (0..initial_count)
            .map(|_| Workspace::new_of(layout_config().new_workspaces))
            .collect();

        // Start the Shell Bus and bridge it onto this calloop loop. Bus method
        // calls arrive as DbusCmd on the channel and are applied here, on the
        // compositor thread; the returned sender lets us request signal emits.
        let (bus_signal_tx, dbus_cmd_tx) = Self::init_shell_bus(event_loop, shared.clone());

        let state = Self {
            start_time,
            display_handle: dh,
            space,
            loop_signal,
            shutdown_requested: false,
            fatal: None,
            redraw_queued: false,
            needs_pointer_refresh: false,
            cursor_status: smithay::input::pointer::CursorImageStatus::default_named(),
            cursor_fallback: None,
            cursor_shapes: Vec::new(),
            resize_hint: None,
            dmabuf_state: smithay::wayland::dmabuf::DmabufState::new(),
            dmabuf_global: None,
            dmabuf_main_node: None,
            winit_backend: None,
            drag_preview: None,
            drag_preview_since: None,
            drop_pill: SolidColorBuffer::new((0, 0), [0.0, 0.0, 0.0, 0.0]),
            tab_buffers: std::collections::HashMap::new(),
            constraint_buffers: std::collections::HashMap::new(),
            text_renderer: crate::text::TextRenderer::new(),
            tab_chrome: crate::overlay::TabChromeCache::default(),
            icons: crate::iconload::IconCache::default(),
            icon_worker: crate::iconload::IconWorker::default(),
            icon_retry_armed: false,
            pending_super_t_release: false,
            pending_super_space_release: false,
            pending_super_f_release: false,
            pending_logout_release: false,
            pending_super_m_release: false,
            pending_super_g_release: false,
            always_float_apps: std::collections::HashSet::new(),
            pending_tab_release: false,
            overview: crate::overview::OverviewMode::default(),
            screenshot_hook: None,
            capture_hook: None,
            pending_super_overview: false,
            last_super_tap: None,
            pending_esc_release: false,
            pending_print_release: false,
            last_screenshot: None,
            pending_overview_releases: std::collections::HashSet::new(),
            launcher_children: Vec::new(),
            shot_children: Vec::new(),
            grid_children: Vec::new(),
            hidden_dashes: Vec::new(),
            perf: crate::perf::PerfStats::new(),
            reduced_animations: match std::env::var("THESHELL_REDUCED_ANIMATIONS") {
                Ok(v) => v == "1",
                Err(_) => virtual_gpu_detected,
            },
            polish: crate::scene::Polish::default(),
            blur: crate::blur::BlurState::default(),
            backdrop: crate::backdrop::BackdropState::default(),
            virtual_gpu: virtual_gpu_detected,
            vmwgfx: vmwgfx_detected,
            hot_corner_inside: false,
            overview_scroll_accum: 0.0,
            pending_vt_release: std::collections::HashMap::new(),
            frozen_keys: std::collections::HashSet::new(),
            pointer_refresh_due: false,
            bars_covered: Vec::new(),
            bars_moving: false,
            freeze_grab: false,
            focus_after_freeze: None,
            ws_slide: None,
            dead_layer_surfaces: std::collections::HashSet::new(),
            nested_output_flip: false,
            reconcile_exempt: None,
            apps_teardown: None,
            shutdown_retry_armed: false,
            screencopy_pending: Vec::new(),
            screencopy_held: Vec::new(),
            screencopy_shapes: Vec::new(),
            screencopy_drain_armed: false,
            screencopy_evict_armed: false,
            screencopy_cursor_wake_queued: false,
            screencopy_cast: Default::default(),
            focused_layer: None,
            attention_output: None,
            focus_before_layer: None,
            gutter_pending: None,
            gutter_flush_armed: false,
            on_demand_layer: None,
            focus_before_on_demand: None,
            loop_handle,
            winit_redraw: None,
            active_workspace: 0,
            workspace_policy,
            fullscreen_origins: std::collections::HashMap::new(),
            maximize_homes: std::collections::HashSet::new(),
            minimized: Vec::new(),
            touchpad_ids: std::collections::HashSet::new(),
            swallowed_buttons: std::collections::HashSet::new(),
            scroll_v120_carry: std::collections::HashMap::new(),
            workspace_invariant_running: false,
            workspaces,
            win_ids: WinIdAllocator::default(),
            shared,
            bus_signal_tx,
            dbus_cmd_tx,
            modal: None,
            pending_map_focus: None,
            pending_modal: None,
            pending_confirm: None,
            modal_ns: None,
            prompt_child: None,
            dying_prompts: Vec::new(),
            modal_claimed: false,
            portal_child: None,
            portal_guard: RespawnGuard::default(),
            displays: crate::displays::DisplayState::new(),
            display_revert_timer: None,
            windows_throttle: Default::default(),
            windows_publish_timer: None,
            layout_epoch: 0,
            shutdown_fade_started: None,
            hotplug_pulse_started: None,
            shutdown_fade_buffer: SolidColorBuffer::new((0, 0), [0.0, 0.0, 0.0, 1.0]),
            damage_all_buffer: SolidColorBuffer::new((0, 0), [0.0, 0.0, 0.0, 0.0]),
            boot_splash_dismissed: None,
            boot_splash_buffer: None,
            grid_guard: RespawnGuard::default(),
            last_shot_spawn: None,
            socket_name,
            compositor_state,
            fractional_scale_state,
            system_bell_state,
            last_bell: std::cell::Cell::new(std::time::Duration::ZERO),
            input_devices: Vec::new(),
            input_cfg: input_cfg_at_start,
            viewporter_state,
            xdg_shell_state,
            xdg_activation_state,
            rio: crate::rio::RioState::default(),
            rio_cancel_pending: false,
            placeholder_children: Vec::new(),
            placeholders: Vec::new(),
            layer_shell_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            popups,
            popup_grab: None,
            recent_inputs: Default::default(),
            seat,
            udev: None,
        };
        // Publish an input state immediately, so `Core1.GetInputState` never
        // answers with a bare `{}` a client would have to special-case. With no
        // libinput devices yet (winit always; TTY until the first DeviceAdded)
        // this reports both classes absent, plus the repeat info actually in
        // force — which is a true answer, not a placeholder.
        state.publish_input_state();
        state
    }

    /// Spawn the Shell Bus on its own thread and insert its command channel into the
    /// event loop. Returns `(signal sender, DbusCmd sender clone)`: the first requests
    /// `ActiveChanged`-style emits (drained by a dedicated thread, `None` if no session
    /// bus is available), the second lets the private control channel marshal privileged
    /// commands onto this same dispatch. The DbusCmd sender is `Some` even when the
    /// session bus fails, because the calloop command source is inserted regardless — so
    /// the control channel works with or without a session bus.
    fn init_shell_bus(
        event_loop: &mut EventLoop<'static, CalloopData>,
        shared: Arc<SharedState>,
    ) -> (
        Option<bus::SignalSender>,
        Option<calloop::channel::Sender<DbusCmd>>,
    ) {
        let (cmd_tx, cmd_channel) = channel::<DbusCmd>();
        // Cloned before `bus::spawn` moves the original; the control channel gets this.
        let control_cmd_tx = cmd_tx.clone();

        event_loop
            .handle()
            .insert_source(cmd_channel, |event, _, data| {
                if let Event::Msg(cmd) = event {
                    match cmd {
                        DbusCmd::Activate(id) => data.state.activate_workspace(id),
                        DbusCmd::SetWorkspacePolicy(policy) => {
                            data.state.set_workspace_policy(policy)
                        }
                        DbusCmd::SetLayout { workspace, kind } => {
                            data.state.set_workspace_layout(workspace as usize, kind)
                        }
                        DbusCmd::OverviewToggle => data.state.toggle_overview(),
                        DbusCmd::SetPerfHud(enabled) => {
                            data.state.perf.hud = enabled;
                            if !enabled {
                                data.state.perf.hud_cache = None;
                            }
                            data.state.arm_hud_timer();
                            data.state.queue_redraw();
                        }
                        DbusCmd::OpenScreenshotUI => data.state.spawn_shot_ui(),
                        DbusCmd::SetModal { ns, grant } => data.state.set_modal(ns, grant),
                        DbusCmd::Confirm { title, body, reply, mode } => {
                            data.state.spawn_prompt_ui(&title, &body, reply, mode)
                        }
                        DbusCmd::CancelPrompt(owner) => data.state.cancel_prompt(&owner),
                        DbusCmd::ModalResult { choice, ns } => {
                            data.state.deliver_modal_result(choice, ns)
                        }
                        DbusCmd::ModalSecret { secret_b64, ns } => {
                            data.state.deliver_modal_secret(secret_b64, ns)
                        }
                        DbusCmd::PromptGone(token) => data.state.prompt_gone(token),
                        DbusCmd::OverviewSet { state, animate } => {
                            data.state.set_overview_stage(state, animate)
                        }
                        DbusCmd::GridLayout { reply } => {
                            // Bounded(1) with the caller parked on recv(): cannot block.
                            let _ = reply.send_blocking(data.state.grid_layout_info());
                        }
                        DbusCmd::ThemeDetected(dark) => {
                            data.state.overview.dark = dark;
                            if data.state.overview_render_active() {
                                data.state.queue_redraw();
                            }
                        }
                        DbusCmd::Screenshot { name, output } => {
                            if data.state.screenshot_rate_ok() {
                                data.state.take_screenshot_on(None, &name, output.as_deref());
                            }
                        }
                        DbusCmd::ScreenshotArea { x, y, w, h, name } => {
                            if data.state.screenshot_rate_ok() {
                                data.state.take_screenshot(
                                    Some(Rectangle::new((x, y).into(), (w, h).into())),
                                    &name,
                                );
                            }
                        }
                        DbusCmd::ScreenshotWindow { id, name } => {
                            if data.state.screenshot_rate_ok() {
                                data.state.screenshot_window(id, &name);
                            }
                        }
                        DbusCmd::ApplyOutputs { config_json, reply } => {
                            let result = data.state.apply_outputs(&config_json);
                            let msg = match result {
                                Ok(()) => "ok".to_string(),
                                Err(e) => {
                                    tracing::warn!(error = %e, "Outputs1.Apply rejected");
                                    format!("error: {e}")
                                }
                            };
                            // Bounded(1) with the caller parked on recv(): send_blocking
                            // cannot block; a vanished caller just drops the result.
                            let _ = reply.send_blocking(msg);
                        }
                        DbusCmd::ConfirmOutputs { reply } => {
                            let msg = match data.state.confirm_outputs() {
                                Ok(()) => "ok".to_string(),
                                Err(e) => format!("error: {e}"),
                            };
                            let _ = reply.send_blocking(msg);
                        }
                        DbusCmd::RevertOutputs { reply } => {
                            let msg = match data.state.revert_pending_outputs("user request") {
                                Ok(()) => "ok".to_string(),
                                Err(e) => format!("error: {e}"),
                            };
                            let _ = reply.send_blocking(msg);
                        }
                        DbusCmd::FocusWindow(id) => data.state.focus_window_by_id(id),
                        DbusCmd::ReplaceWhenMapped {
                            placeholder,
                            token,
                            app_id,
                            launched_pid,
                            caller_pid,
                        } => data.state.register_placeholder(placeholder, token, app_id, launched_pid, caller_pid),
                        DbusCmd::CloseWindow(id) => data.state.close_window_by_id(id),
                        DbusCmd::SetWindowState { id, state, value } => {
                            data.state.set_window_state_by_id(id, &state, value)
                        }
                        DbusCmd::MoveWindow { id, ws } => {
                            data.state.move_window_by_id(id, ws as usize)
                        }
                        DbusCmd::ReloadInput => data.state.apply_input_config(),
                        DbusCmd::Quit => {
                            // Fade the scene to black first (a session shouldn't
                            // vanish mid-frame); the fade's completion — or its
                            // safety timer — stops the loop with the shutdown flag.
                            tracing::info!("shutdown requested via Core1.Quit");
                            data.state.start_shutdown_fade();
                        }
                    }
                }
            })
            .expect("failed to insert the shell-bus command channel");

        // Bounded wait so a hung/slow session bus can't block compositor startup
        // indefinitely (an absent bus fails fast and returns Err immediately).
        let conn = match bus::spawn(shared, cmd_tx).recv_timeout(std::time::Duration::from_secs(5))
        {
            Ok(Ok(conn)) => conn,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "shell bus failed to start; the Core runs without D-Bus");
                return (None, Some(control_cmd_tx));
            }
            Err(_) => {
                tracing::warn!("shell bus did not start in time; the Core runs without D-Bus");
                return (None, Some(control_cmd_tx));
            }
        };

        // Emit signals from a DEDICATED thread, never the compositor: zbus's emit does
        // a `block_on` that drives the async socket send to completion, which would
        // stall the single calloop thread — freezing input AND render — if the bus
        // socket buffer were full (a slow/wedged dbus-daemon or an unresponsive peer).
        // The compositor just sends a BusSignal down this channel (non-blocking); this
        // thread owns the connection and does the blocking emit. The queue keeps one
        // waiting signal per kind (see `bus::SignalSender`): a newer `Changed` replaces
        // an unsent one, so a wedged bus holds at most a handful of entries however
        // fast a client changes its title. If the thread can't spawn, we degrade to
        // no signals rather than aborting. Method calls still work.
        let (sig_tx, sig_rx) = bus::signal_queue();
        match std::thread::Builder::new()
            .name("the-core-bus-emit".into())
            .spawn(move || {
                // recv() blocks (keeping `conn` alive) until the compositor drops the
                // Sender at shutdown, then the loop ends and the connection is dropped.
                while let Some(sig) = sig_rx.recv() {
                    let res = match &sig {
                        BusSignal::ActiveChanged(id) => bus::emit_active_changed(&conn, *id),
                        BusSignal::WorkspacesChanged(count) => {
                            bus::emit_workspaces_changed(&conn, *count)
                        }
                        BusSignal::OverviewChanged { state, progress } => {
                            bus::emit_overview_changed(&conn, *state, *progress)
                        }
                        BusSignal::WindowsChanged => bus::emit_windows_changed(&conn),
                        BusSignal::FocusChanged(id) => bus::emit_focus_changed(&conn, *id),
                        BusSignal::OutputsChanged => bus::emit_outputs_changed(&conn),
                        BusSignal::LayoutsChanged(json) => {
                            bus::emit_layouts_changed(&conn, json)
                        }
                        BusSignal::BlurActiveChanged => bus::emit_blur_active_changed(&conn),
                        BusSignal::ScreencastActiveChanged => {
                            bus::emit_screencast_active_changed(&conn)
                        }
                    };
                    if let Err(e) = res {
                        tracing::warn!(error = %e, ?sig, "failed to emit a bus signal");
                    }
                }
            }) {
            Ok(_) => (Some(sig_tx), Some(control_cmd_tx)),
            Err(e) => {
                tracing::warn!(error = %e, "bus-emit thread failed to spawn; bus signals disabled");
                (None, Some(control_cmd_tx))
            }
        }
    }

    /// Create the `zwp_linux_dmabuf_v1` global once (first backend to come up wins),
    /// advertising the formats its renderer can import. `main_device` (a DRM render-node
    /// dev_t) enables default feedback so clients pick the right GPU and modifiers;
    /// nested there is no DRM node, so we advertise a plain format list instead.
    /// Returns true when THIS call created the global (so the caller can record itself
    /// as the validation renderer).
    pub fn init_dmabuf_global(
        &mut self,
        main_device: Option<u64>,
        formats: impl IntoIterator<Item = smithay::backend::allocator::Format>,
    ) -> bool {
        use smithay::wayland::dmabuf::DmabufFeedbackBuilder;
        if self.dmabuf_global.is_some() {
            return false;
        }
        let formats: Vec<_> = formats.into_iter().collect();
        if formats.is_empty() {
            tracing::warn!("dmabuf: renderer reports no importable formats; global not created");
            return false;
        }
        let global = match main_device
            .and_then(|dev| DmabufFeedbackBuilder::new(dev, formats.clone()).build().ok())
        {
            Some(feedback) => self
                .dmabuf_state
                .create_global_with_default_feedback::<TheCore>(&self.display_handle, &feedback),
            None => {
                if main_device.is_some() {
                    tracing::warn!("dmabuf: feedback build failed; falling back to a plain format list");
                }
                self.dmabuf_state
                    .create_global::<TheCore>(&self.display_handle, formats)
            }
        };
        self.dmabuf_global = Some(global);
        true
    }

    /// Create the listening Wayland socket and wire both it and the display into
    /// calloop. New clients are inserted into the display from the socket
    /// callback; client requests are dispatched from the display source.
    /// See [`inherited_wayland_listener`] for the socket-activation path.
    fn init_wayland_listener(
        display: Display<TheCore>,
        event_loop: &mut EventLoop<'static, CalloopData>,
    ) -> OsString {
        let loop_handle = event_loop.handle();

        // A helper for the accept path shared by both socket modes: accept and
        // register the client, logging (not panicking) on a per-client failure.
        let insert_client = move |stream: std::os::unix::net::UnixStream, data: &mut CalloopData| {
            // Resolve the permission BEFORE the stream moves into insert_client.
            let client_state = Arc::new(ClientState::for_stream(&stream));
            if let Err(err) = data.display_handle.insert_client(stream, client_state) {
                tracing::warn!(?err, "failed to insert a new wayland client");
            }
        };

        // APP SURVIVAL (socket persistence): if the wayland listening socket was
        // handed to us by a parent (systemd socket activation, or the supervisor)
        // via an inherited fd, ADOPT it instead of binding our own. The socket
        // file then outlives THIS compositor process — on a crash+restart the
        // new instance re-adopts the same fd, so the socket never disappears and
        // reconnect-capable clients rejoin rather than being cut off. Falls back
        // to self-binding (unchanged behaviour) when no fd is inherited, so the
        // existing dev-supervisor path is untouched.
        let socket_name = if let Some(listener) = inherited_wayland_listener() {
            // The name isn't recoverable from the fd — the parent tells us via
            // WAYLAND_DISPLAY (which it also exports to clients).
            let name = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| {
                std::env::var_os("THESHELL_BIND_SOCKET").unwrap_or_else(|| "wayland-0".into())
            });
            tracing::info!(?name, "adopting an inherited wayland listening socket (socket activation)");
            let source = Generic::new(listener, Interest::READ, Mode::Level);
            loop_handle
                .insert_source(source, move |_, listener, data| {
                    // Accept every pending connection (level-triggered).
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => insert_client(stream, data),
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(e) => {
                                tracing::warn!(error = %e, "wayland accept failed");
                                break;
                            }
                        }
                    }
                    Ok(PostAction::Continue)
                })
                .expect("failed to init the inherited wayland socket source");
            name
        } else {
            // Self-bind: honor an explicit name from the supervisor
            // (THESHELL_BIND_SOCKET) so the session deterministically knows where
            // to point clients — else new_auto picks the first free wayland-N.
            // libwayland's flock-based bind replaces a STALE leftover socket, so a
            // name held by a crashed previous session still binds; a name held by
            // a LIVE compositor fails — fatal at startup either way.
            let listening_socket = match std::env::var_os("THESHELL_BIND_SOCKET") {
                Some(name) if !name.is_empty() => {
                    let name = name.to_string_lossy().into_owned();
                    ListeningSocketSource::with_name(&name)
                        .unwrap_or_else(|e| panic!("failed to bind wayland socket '{name}': {e}"))
                }
                _ => ListeningSocketSource::new_auto().unwrap(),
            };
            let socket_name = listening_socket.socket_name().to_os_string();
            loop_handle
                .insert_source(listening_socket, move |client_stream, _, data| {
                    insert_client(client_stream, data);
                })
                .expect("failed to init the wayland socket source");
            socket_name
        };

        loop_handle
            .insert_source(
                Generic::new(display, Interest::READ, Mode::Level),
                |_, display, data| {
                    // SAFETY: we never drop the `Display` for the lifetime of the
                    // loop; this is the canonical Smithay dispatch pattern (see
                    // smallvil/anvil). Not a borrow-checker workaround.
                    //
                    // Per-client protocol errors are already isolated by the backend
                    // (the offending client is disconnected, not us). An Err here is a
                    // catastrophic dispatch/IO failure (e.g. epoll) — log it and keep
                    // the loop running rather than unwinding and killing the session.
                    if let Err(e) = unsafe { display.get_mut().dispatch_clients(&mut data.state) } {
                        tracing::error!(?e, "wayland client dispatch failed");
                    }
                    Ok(PostAction::Continue)
                },
            )
            .expect("failed to init the wayland display source");

        socket_name
    }

    /// The union bounding box of every mapped output, in space coordinates — the
    /// frame the pointer is clamped to (multi-monitor: the cursor crosses between
    /// outputs but can't be lost in dead space). `None` with no outputs.
    ///
    /// MIRROR outputs are excluded: a mirror overlaps its source's region and
    /// contributes no desktop area — a projector with a LARGER mode than its
    /// source would otherwise extend the bbox into space where the cursor can't
    /// render. (If somehow every output is a mirror, fall back to all of them
    /// rather than returning no frame at all.)
    pub fn outputs_bbox(&self) -> Option<Rectangle<i32, Logical>> {
        let merge_all = |skip_mirrors: bool| {
            let mut bbox: Option<Rectangle<i32, Logical>> = None;
            for output in self.space.outputs() {
                if skip_mirrors && self.displays.mirrors.contains_key(&output.name()) {
                    continue;
                }
                let Some(geo) = self.space.output_geometry(output) else {
                    continue;
                };
                bbox = Some(match bbox {
                    Some(b) => b.merge(geo),
                    None => geo,
                });
            }
            bbox
        };
        merge_all(true).or_else(|| merge_all(false))
    }

    /// Clamp a pointer position to the visible outputs: first to the union bbox, and
    /// if that lands in a DEAD ZONE (mixed resolutions or a hotplug gap leave bbox
    /// pixels that belong to no output — where the cursor wouldn't render and nothing
    /// would take focus), snap to the nearest point on the nearest output.
    pub fn clamp_to_outputs(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        // Mirrors are excluded (matching outputs_bbox): the pointer lives on
        // the real desktop, not in a projector's letterbox margin.
        let mut geoms: Vec<Rectangle<i32, Logical>> = self
            .space
            .outputs()
            .filter(|o| !self.displays.mirrors.contains_key(&o.name()))
            .filter_map(|o| self.space.output_geometry(o))
            .collect();
        if geoms.is_empty() {
            geoms = self
                .space
                .outputs()
                .filter_map(|o| self.space.output_geometry(o))
                .collect();
        }
        if geoms.is_empty() {
            return pos;
        }
        let clamp_axis = |v: f64, lo: i32, hi: i32| {
            if hi <= lo {
                lo as f64
            } else {
                v.clamp(lo as f64, hi as f64 - 1.0)
            }
        };
        let mut p = pos;
        if let Some(bbox) = self.outputs_bbox() {
            p.x = clamp_axis(p.x, bbox.loc.x, bbox.loc.x + bbox.size.w);
            p.y = clamp_axis(p.y, bbox.loc.y, bbox.loc.y + bbox.size.h);
        }
        if geoms.iter().any(|g| g.to_f64().contains(p)) {
            return p;
        }
        // Dead zone: nearest point on the nearest output.
        let mut best = (f64::MAX, p);
        for g in geoms {
            let q = Point::from((
                clamp_axis(p.x, g.loc.x, g.loc.x + g.size.w),
                clamp_axis(p.y, g.loc.y, g.loc.y + g.size.h),
            ));
            let d = (p.x - q.x).powi(2) + (p.y - q.y).powi(2);
            if d < best.0 {
                best = (d, q);
            }
        }
        best.1
    }

    /// The surface (and its global location) under a given point, used for
    /// pointer focus. Hit-tests in the same z-order the output is composited:
    /// Overlay/Top layer surfaces (the bar) above windows, then windows, then
    /// Bottom/Background layer surfaces. Without the layer-surface checks the bar
    /// would render but never receive pointer input. Mirrors anvil.
    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        // Overlay/Top layers sit above app windows.
        if let Some(found) = self.chrome_surface_under(pos) {
            return Some(found);
        }

        let output = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|geo| geo.contains(pos.to_i32_round()))
        })?;
        let output_geo = self.space.output_geometry(output)?;
        let layers = layer_map_for_output(output);

        let layer_surface_under = |layer: &WlrDesktopLayerSurface| {
            let layer_loc = layers.layer_geometry(layer)?.loc;
            layer
                .surface_under(
                    pos - output_geo.loc.to_f64() - layer_loc.to_f64(),
                    WindowSurfaceType::ALL,
                )
                .map(|(s, p)| (s, (p + layer_loc + output_geo.loc).to_f64()))
        };

        // App windows.
        if let Some(found) = self
            .space
            .element_under(pos)
            .and_then(|(window, location)| {
                window
                    .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                    .map(|(s, p)| (s, (p + location).to_f64()))
            })
        {
            return Some(found);
        }

        // Bottom/Background layers sit below app windows.
        layers
            .layer_under(WlrLayer::Bottom, pos - output_geo.loc.to_f64())
            .or_else(|| layers.layer_under(WlrLayer::Background, pos - output_geo.loc.to_f64()))
            .and_then(&layer_surface_under)
    }

    /// Only the Overlay/Top layer chrome (the bar) under `pos` — the top slice of
    /// [`Self::surface_under`]. Stands alone because the overview needs it: while the
    /// overview owns the scene, chrome keeps normal input but windows must not.
    pub fn chrome_surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|geo| geo.contains(pos.to_i32_round()))
        })?;
        let output_geo = self.space.output_geometry(output)?;
        // Bars a fullscreen window covers take no input. While they slide in or
        // out they are hit where they are drawn (`crate::barhide`).
        let bars_hidden = crate::barhide::hidden(self, output);
        let screen = output_geo.size;
        let layers = layer_map_for_output(output);
        let drawn_at = |l: &WlrDesktopLayerSurface, geo: Rectangle<i32, Logical>| {
            if l.layer() == WlrLayer::Top {
                crate::barhide::place(l, geo, screen, bars_hidden).0
            } else {
                geo.loc
            }
        };
        let layer_surface_under = |layer: &WlrDesktopLayerSurface| {
            let layer_loc = drawn_at(layer, layers.layer_geometry(layer)?);
            layer
                .surface_under(
                    pos - output_geo.loc.to_f64() - layer_loc.to_f64(),
                    WindowSurfaceType::ALL,
                )
                .map(|(s, p)| (s, (p + layer_loc + output_geo.loc).to_f64()))
        };
        // The app grid client stays mapped for its fade-out after a hide; until the
        // overview heads for the app grid again it is a picture, not a target, so a
        // click meant for the desktop is not swallowed by it.
        // In the app grid the grid client sits under the bars (Top), like the
        // overview draws it, so the bars keep their clicks.
        // It takes no pointer during its entry motion either: it is drawn faded
        // and moving then, and a press could land on a different cell than the
        // one shown (presses are swallowed, as in GNOME). The bars stay usable.
        let skip_grid = !self.overview.app_grid || self.overview_anim_active();
        let local = pos - output_geo.loc.to_f64();
        let under = |kind: WlrLayer, grid: bool| {
            layers.layers_on(kind).rev().find(|l| {
                if (l.namespace() == crate::overview::GRID_NAMESPACE) != grid {
                    return false;
                }
                let Some(geo) = layers.layer_geometry(l) else { return false };
                let mut bbox = l.bbox_with_popups();
                bbox.loc += drawn_at(l, geo);
                bbox.to_f64().contains(local)
            })
        };
        under(WlrLayer::Overlay, false)
            .or_else(|| if bars_hidden >= 1.0 { None } else { under(WlrLayer::Top, false) })
            .or_else(|| if skip_grid { None } else { under(WlrLayer::Overlay, true) })
            .and_then(&layer_surface_under)
    }

    /// Show/hide GNOME-dash layers (`reveal:overview` bars, `theshell-dash:*`) to match
    /// the overview: the bar keeps them mapped its side, but WE (un)map them from the
    /// output's LayerMap so they only draw AND only take input while the overview is
    /// showing. the-bar can't hide a layer surface itself — `set_visible(false)` on a
    /// mapped wlr-layer-shell toplevel drops its whole Wayland connection. Idempotent;
    /// safe to call on every overview toggle and on a dash's commit.
    pub fn reconcile_dash_layers(&mut self) {
        if self.overview.showing {
            // Re-map every stashed dash. Skip any whose OUTPUT is no longer in
            // the space: layer_map_for_output would lazily CREATE a map on the
            // dead Output and map the dash into that orphan (invisible + leaks
            // the Output). Output removal already prunes hidden_dashes, so this
            // is belt-and-suspenders (resilience F3).
            let live: std::collections::HashSet<String> =
                self.space.outputs().map(|o| o.name()).collect();
            for (output, layer) in std::mem::take(&mut self.hidden_dashes) {
                if !live.contains(&output.name()) {
                    continue;
                }
                let mut map = layer_map_for_output(&output);
                let _ = map.map_layer(&layer);
            }
            // Stashed dashes are invisible to update_preferred_scales (it walks
            // MAPPED layers), so an output scale change while the overview was
            // closed left them at the old fractional scale — push the current
            // scales now that they're mapped again.
            self.update_preferred_scales();
        } else {
            // Unmap every currently-mapped dash and stash it for the next open.
            for output in self.space.outputs().cloned().collect::<Vec<_>>() {
                let mut map = layer_map_for_output(&output);
                let dashes: Vec<WlrDesktopLayerSurface> = map
                    .layers()
                    .filter(|l| is_dash_namespace(l.namespace()))
                    .cloned()
                    .collect();
                for d in &dashes {
                    map.unmap_layer(d);
                }
                drop(map);
                for d in dashes {
                    self.hidden_dashes.push((output.clone(), d));
                }
            }
        }
        self.queue_redraw();
    }

    /// What the POINTER should focus at `pos`: everything normally, chrome only while
    /// the overview is on screen (windows are miniatures then; hovering a card must
    /// not deliver wl_pointer focus to the window that happens to sit under the
    /// unscaled coordinates). Keyed on RENDER-active, not the target stage: during
    /// the leave motion the screen still shows miniatures, and presses there are
    /// swallowed (see the button handler).
    pub fn pointer_surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        // A system modal captures ALL pointer input: nothing behind it is clickable.
        // Resolve the exact (sub)surface under the cursor WITHIN the modal layer and its
        // GLOBAL origin, using the same coordinate math as `surface_under`. (Returning the
        // cursor position as the origin collapses surface-local coords to ~(0,0), so clicks
        // never reach the centred buttons.) Only the modal's own surfaces are returned, so
        // nothing behind it is reachable.
        if let Some(modal) = self.modal.as_ref().filter(|s| s.alive()) {
            return self.space.outputs().find_map(|output| {
                let output_geo = self.space.output_geometry(output)?;
                let layers = layer_map_for_output(output);
                let layer = layers.layer_for_surface(modal, WindowSurfaceType::TOPLEVEL)?;
                let layer_loc = layers.layer_geometry(layer)?.loc;
                layer
                    .surface_under(
                        pos - output_geo.loc.to_f64() - layer_loc.to_f64(),
                        WindowSurfaceType::ALL,
                    )
                    .map(|(s, p)| (s, (p + layer_loc + output_geo.loc).to_f64()))
            });
        }
        if self.overview_render_active() {
            self.chrome_surface_under(pos)
        } else {
            self.surface_under(pos)
        }
    }

    /// Bless the layer surface named `namespace` as the system modal, or clear it
    /// (`None`). Called only from the private-control dispatch, so a random app can't
    /// claim the role. Forces keyboard focus onto the modal (and restores focus when
    /// cleared), and repaints.
    /// Grant, defer, or clear the system-modal role for a control-channel `MODAL`/
    /// `MODAL_OFF` request. `namespace` is the per-spawn SECRET token the Core minted for
    /// the-prompt and handed it only over the private control fd (see `spawn_prompt_ui`) —
    /// an untrusted app can't guess it, so it can't create a colliding layer surface to
    /// hijack the role. If the surface hasn't mapped yet the request is stashed in
    /// `pending_modal` and applied from `handle_layer_commit`; if *more than one* live
    /// surface claims the token (a leaked-secret squat attempt), the role is refused
    /// outright — failing closed (no grab) beats blessing the wrong client.
    pub fn set_modal(&mut self, ns: String, grant: bool) {
        if !grant {
            // `MODAL_OFF <token>` must prove identity: only the client that holds the
            // secret token owning the active (or pending) modal may clear it. Otherwise
            // any other control-channel holder (e.g. the-shot) could drop an unrelated
            // prompt's input isolation.
            if self.modal_ns.as_deref() == Some(&ns) || self.pending_modal.as_deref() == Some(&ns)
            {
                self.pending_modal = None;
                self.modal_ns = None;
                self.apply_modal(None);
            } else {
                tracing::warn!("MODAL_OFF token does not match the active modal; ignoring");
            }
            return;
        }
        // A modal is EXCLUSIVE: once one is active (or pending), a grant for a different
        // namespace is refused. Channel scoping already stops a non-prompt channel from
        // sending MODAL at all; this is defence in depth and blocks a second the-prompt
        // from preempting the first. A repeat grant for the same token is idempotent.
        if let Some(current) = self.modal_ns.as_deref().or(self.pending_modal.as_deref()) {
            if current != ns {
                tracing::warn!("refusing MODAL grant: a different modal is already active");
                return;
            }
        }
        match self.find_modal_surfaces(&ns).as_slice() {
            [surface] => {
                self.pending_modal = None;
                let surface = surface.clone();
                self.modal_ns = Some(ns);
                self.apply_modal(Some(surface));
            }
            [] => {
                // The layer surface hasn't reached us yet; apply on its commit.
                tracing::debug!(namespace = loggable_namespace(&ns), "modal role pending (surface not mapped yet)");
                self.pending_modal = Some(ns);
            }
            _ => {
                tracing::warn!(namespace = loggable_namespace(&ns), "refusing modal role: multiple surfaces claim this namespace");
                self.pending_modal = None;
                self.apply_modal(None);
            }
        }
    }

    /// Force-clear ALL modal state because the owning the-prompt process is gone (crash /
    /// SIGKILL, so no `MODAL_OFF` arrived). Called from the spawn guard and `reap_launchers`
    /// when `try_wait` confirms the process died: without this, a stale `modal_ns` makes the
    /// *next* prompt's grant hit the "already active" refusal and never get the input grab.
    /// A still-live dead surface is cleaned up by `layer_destroyed` momentarily.
    fn clear_modal_state(&mut self) {
        self.pending_modal = None;
        self.modal_ns = None;
        // NOTE: we deliberately do NOT resolve `pending_confirm` here. This runs on
        // process-reap, which can race ahead of a `RESULT` still queued from the prompt's
        // control thread — cancelling now would drop the real decision. The cancel-fallback
        // is instead ordered after any RESULT via `DbusCmd::PromptGone` (see
        // `deliver_prompt_gone`), which the serve thread emits on EOF.
        self.apply_modal(None); // releases the keyboard/pointer focus the dead modal held
    }

    /// A prompt's control channel closed. If its confirm is still pending (no matching
    /// `RESULT` arrived — a crash / no decision), resolve it to `cancel` so `Core1.Confirm`
    /// never hangs. Token-scoped so a superseded prompt's close can't cancel a newer one.
    pub fn prompt_gone(&mut self, token: String) {
        if matches!(&self.pending_confirm, Some((_, expected)) if *expected == token) {
            if let Some((reply, _)) = self.pending_confirm.take() {
                let _ = reply.try_send("cancel".to_string());
            }
        }
    }

    /// Core-side deadline backstop for a HUNG prompt. the-prompt has its own
    /// timeout, but if it wedges (maps its un-spoofable modal surface, grabs
    /// the keyboard/pointer, then never exits) there is otherwise NO escape:
    /// the modal gate in `input.rs` suppresses every compositor chord and the
    /// grab pins focus, so a hung prompt locks the whole session out. If the
    /// confirm for `token` is STILL pending when this fires (well past the
    /// prompt's own timeout), force-cancel it, kill the child, and release the
    /// modal grab. Token-scoped so it can never disturb a newer prompt.
    pub fn enforce_prompt_deadline(&mut self, token: String) {
        // This prompt is "current" while EITHER its confirm is still pending
        // (never answered) OR it still owns the modal namespace (answered via
        // RESULT/SECRET but then wedged while holding the grab — the second
        // High case). A newer prompt would carry a different token in both, so
        // this can never disturb it.
        let pending = matches!(&self.pending_confirm, Some((_, t)) if *t == token);
        let still_grabbing = self.modal_ns.as_deref() == Some(token.as_str());
        if !pending && !still_grabbing {
            return; // resolved and released — healthy, nothing to do.
        }
        tracing::warn!(
            "the-prompt exceeded the Core deadline while holding the modal;              force-cancelling and releasing the grab"
        );
        if let Some((reply, _)) = self.pending_confirm.take() {
            let _ = reply.try_send("cancel".to_string());
        }
        // Kill but DO NOT wait() here (see `kill_prompt_reap_later`).
        self.kill_prompt_reap_later();
        self.clear_modal_state();
        self.modal = None;
        self.modal_claimed = false;
        self.queue_redraw();
    }

    /// Route the-prompt's reported decision (`RESULT <choice> <ns>`) to the awaiting caller.
    ///
    /// Two independent checks tie the decision to the right, trusted prompt:
    /// - `ns` must match the token stored WITH this pending confirm (minted for its prompt).
    ///   A superseded prompt's late/buffered RESULT carries its own now-stale token, so it
    ///   can't resolve a different prompt's request (no cross-talk). Matching the STORED
    ///   token — not the live `modal_ns`, which surface teardown clears — means a RESULT that
    ///   races the prompt's own surface-destroy still resolves correctly (no lost decision,
    ///   no hang).
    /// - `modal_claimed` must be set: the prompt actually HELD the un-spoofable modal. A
    ///   prompt that never claimed (surface never mapped / grant refused) never became the
    ///   trusted dialog, so its choice isn't consent — deny as `cancel`.
    pub fn deliver_modal_result(&mut self, choice: String, ns: String) {
        match &self.pending_confirm {
            Some((_, expected)) if *expected == ns => {}
            Some(_) => {
                tracing::warn!("modal RESULT token does not match the pending confirm; ignoring");
                return;
            }
            None => return,
        }
        let (reply, _) = self.pending_confirm.take().expect("checked Some above");
        let answer = if !self.modal_claimed {
            tracing::warn!("RESULT from a prompt that never held the modal; denying as cancel");
            "cancel".to_string()
        } else if matches!(choice.as_str(), "confirm" | "cancel" | "timeout") {
            choice
        } else {
            // control.rs already constrains the token; clamp again so an out-of-contract
            // value can never reach a D-Bus caller regardless of the producer.
            tracing::warn!(%choice, "out-of-contract modal result; denying as cancel");
            "cancel".to_string()
        };
        let _ = reply.try_send(answer);
    }

    /// Route a password-mode secret (`SECRET <base64> <ns>`) to the awaiting AUTH caller.
    /// Same token + `modal_claimed` gate as [`deliver_modal_result`]. The secret is RELAYED
    /// AS BASE64 (`SECRET:<base64>`) and is never decoded, logged, or otherwise inspected
    /// here — the Core only forwards it from the trusted modal to the trusted caller.
    /// Every copy the Core made is zeroed once it is handed on or dropped.
    pub fn deliver_modal_secret(&mut self, secret_b64: String, ns: String) {
        self.relay_modal_secret(&secret_b64, &ns);
        crate::control::wipe_string(secret_b64);
    }

    fn relay_modal_secret(&mut self, secret_b64: &str, ns: &str) {
        match &self.pending_confirm {
            Some((_, expected)) if *expected == ns => {}
            Some(_) => {
                tracing::warn!("modal SECRET token does not match the pending confirm; ignoring");
                return;
            }
            None => return,
        }
        let (reply, _) = self.pending_confirm.take().expect("checked Some above");
        if !self.modal_claimed {
            // A prompt that never held the un-spoofable modal can't submit a trusted secret.
            tracing::warn!("SECRET from a prompt that never held the modal; denying");
            let _ = reply.try_send("cancel".to_string());
            return;
        }
        // Sized up front, so the string never reallocates and leaves a copy behind.
        let mut answer = String::with_capacity("SECRET:".len() + secret_b64.len());
        answer.push_str("SECRET:");
        answer.push_str(secret_b64);
        if let Err(e) = reply.try_send(answer) {
            crate::control::wipe_string(e.into_inner());
        }
    }

    /// Live, MAPPED layer surfaces whose namespace equals `ns`, across every output. The
    /// committed-buffer check matters: an unmapped (null-buffer) surface still shows in
    /// `layers()`, and blessing an invisible surface would route all input to nothing and
    /// wedge the session — so only a surface the user can actually see becomes the modal.
    fn find_modal_surfaces(&self, ns: &str) -> Vec<WlSurface> {
        self.space
            .outputs()
            .flat_map(|o| {
                layer_map_for_output(o)
                    .layers()
                    .filter(|l| l.namespace() == ns)
                    .filter(|l| {
                        with_renderer_surface_state(l.wl_surface(), |s| s.buffer().is_some())
                            .unwrap_or(false)
                    })
                    .map(|l| l.wl_surface().clone())
                    .collect::<Vec<_>>()
            })
            .filter(|s| s.alive())
            .collect()
    }

    /// A pending modal (deferred because its surface hadn't mapped when the request
    /// arrived) resolves here — called from `handle_layer_commit` after a layer maps.
    pub(crate) fn try_apply_pending_modal(&mut self) {
        let Some(ns) = self.pending_modal.clone() else {
            return;
        };
        match self.find_modal_surfaces(&ns).as_slice() {
            [surface] => {
                self.pending_modal = None;
                let surface = surface.clone();
                self.modal_ns = Some(ns);
                self.apply_modal(Some(surface));
            }
            [] => {} // still not mapped; stay pending
            _ => {
                tracing::warn!(namespace = loggable_namespace(&ns), "refusing modal role: multiple surfaces claim this namespace");
                self.pending_modal = None;
            }
        }
    }

    /// Set/clear `self.modal` and move the keyboard grab accordingly. The role is what
    /// `pointer_surface_under` and `refresh_layer_keyboard_focus` consult to force all
    /// input to the modal (or, on clear, hand focus back).
    fn apply_modal(&mut self, surface: Option<WlSurface>) {
        let had = self.modal.is_some();
        // A RE-grant of the surface already holding the role is not a transition:
        // running the grab-revocation below again would needlessly drop a popup or
        // drag INSIDE the modal. Only a real change (None -> modal, or a different
        // surface) tears down pre-existing grabs.
        let regrant = had && self.modal.as_ref() == surface.as_ref();
        self.modal = surface.filter(|s| s.alive());
        if self.modal.is_some() && !regrant {
            // Granting: revoke any PRE-EXISTING grabs first. A popup keyboard grab
            // installed before the prompt appeared would keep intercepting
            // keystrokes (an active grab beats focus in delivery) and a pointer
            // grab would keep clicks routed to its client — both break the modal's
            // input isolation even with the set_focus below.
            //
            // Balance the pointer sequence BEFORE unsetting: the grab's client saw
            // the initiating press, so it must see its release (routed through the
            // grab — ClickGrab forwards to the client) before the grab is revoked,
            // or the physical release goes to the modal and the old client keeps a
            // stuck click/drag. (A second button pressed alongside is a rare edge
            // the PointerHandle API doesn't let us enumerate; the initiating button
            // covers real-world holds.)
            // Same hazard as `cancel_pointer_grab`: a popup grab dropped from outside
            // survives on the seat-wide stack and poisons every later client's popup.
            // A modal taking the seat is exactly when a menu should be closed anyway.
            self.dismiss_popup_grab();
            if let Some(pointer) = self.seat.get_pointer() {
                if let Some(start_data) = pointer.grab_start_data() {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    let time = self.start_time.elapsed().as_millis() as u32;
                    pointer.button(
                        self,
                        &smithay::input::pointer::ButtonEvent {
                            button: start_data.button,
                            state: smithay::backend::input::ButtonState::Released,
                            serial,
                            time,
                        },
                    );
                    pointer.frame(self);
                    pointer.unset_grab(self, serial, time);
                }
            }
            if let Some(keyboard) = self.seat.get_keyboard() {
                keyboard.unset_grab(self);
            }
            // This lifecycle has now held the role — so a later "process alive but role
            // released" state reads as tearing-down, not still-in-flight.
            self.modal_claimed = true;
        }
        tracing::info!(active = self.modal.is_some(), "modal role updated");
        if let Some(keyboard) = self.seat.get_keyboard() {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            if let Some(modal) = self.modal.clone() {
                // Grab the keyboard for the modal — focus can't be stolen while it's up.
                keyboard.set_focus(self, Some(modal), serial);
            } else if had {
                // A modal granted during a GPU freeze took FreezeGrab with it.
                // Put it back first, so the focus change below waits for the
                // thaw like any other made while the screen is frozen.
                if crate::udev::frozen_now(self) {
                    self.start_input_freeze();
                }
                // Cleared: hand focus back to whatever should have it now.
                self.refresh_layer_keyboard_focus();
            }
        }
        // Move pointer focus onto (or off) the modal now, so the very first click lands
        // on it even if the cursor never moved after it appeared. The full-screen scrim
        // means `pointer_surface_under` returns the modal wherever the cursor sits. While a
        // button is held (an implicit client grab is in flight) refreshing now is a no-op —
        // the grab holds focus — so defer it: the pointer-button path refreshes once that
        // grab's release ends it, otherwise a stationary click after the release would hit
        // the surface behind the modal, breaking isolation.
        if self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            self.needs_pointer_refresh = true;
        } else {
            self.refresh_pointer_focus();
        }
        self.queue_redraw();
    }

    /// The bounded area the active layout may use this frame: the non-exclusive
    /// zone (output minus the bar) with a zero scroll offset (static layouts).
    pub fn area(&self) -> LayoutArea {
        LayoutArea {
            rect: self.non_exclusive_geometry(),
            scroll: (0.0, 0.0).into(),
        }
    }

    /// Whether a layout on the active workspace is mid-animation (a Smeary view
    /// glide): the render loops then re-arrange and keep painting until it settles.
    pub fn layout_anim_active(&self) -> bool {
        self.workspaces
            .get(self.active_workspace)
            .is_some_and(|ws| ws.layouts.values().any(|l| l.anim_active()))
    }

    /// Keyboard focus landed on `window`: tell its screen's layout, which may bring
    /// the window into view (Smeary scrolls its lane on screen).
    pub fn layout_note_focus(&mut self, window: &Window) {
        let Some(id) = crate::layout::window_state(window).map(|s| s.id) else {
            return;
        };
        let idx = self.active_workspace;
        let out = self.workspaces[idx]
            .layouts
            .iter()
            .find(|(_, l)| l.tracks(id))
            .map(|(name, _)| name.clone())
            .unwrap_or_else(|| self.output_name_for_window(window));
        let moved = self.with_layout_on(&out, |layout, _space, _area| layout.focus(id));
        if moved {
            self.arrange_all();
            self.queue_redraw();
        }
    }

    /// Pan the layout under `pos` by `delta` logical pixels (Smeary). Returns
    /// whether a layout consumed it; a static layout leaves the event alone.
    pub fn layout_scroll_at(&mut self, pos: Point<f64, Logical>, delta: f64) -> bool {
        let out = self.output_name_at(pos);
        let consumed = self.with_layout_on(&out, |layout, _space, _area| layout.scroll(delta));
        if consumed {
            self.arrange_all();
            self.queue_redraw();
        }
        consumed
    }

    /// Recompute the drag-to-tile preview for a cursor at `pos` (the active layout's
    /// [`drop_target`](crate::layout::Layout::drop_target)) and request a repaint.
    /// Driven by [`DragTileGrab`](crate::grabs::DragTileGrab) on each motion.
    pub fn update_drag_preview(&mut self, pos: Point<f64, Logical>) {
        let out = self.output_name_at(pos);
        let preview =
            self.with_layout_on(&out, |layout, space, area| layout.drop_target(space, area, pos));
        if preview != self.drag_preview {
            // Restart the fade/scale-in only when the drop ZONE changes (not when the
            // pill merely follows the cursor within the same zone).
            let zone = preview.map(|(z, _)| z);
            let prev_zone = self.drag_preview.map(|(z, _)| z);
            if zone.is_none() {
                // Cursor left every drop zone (over a gap): no pill, no animation clock.
                self.drag_preview_since = None;
            } else if zone != prev_zone {
                self.drag_preview_since = Some(self.start_time.elapsed());
            }
            self.drag_preview = preview;
            self.queue_redraw();
        }
    }

    /// Clear the drag preview (drop / cancel) and repaint if one was showing.
    pub fn clear_drag_preview(&mut self) {
        self.drag_preview_since = None;
        if self.drag_preview.take().is_some() {
            self.queue_redraw();
        }
    }

    /// Borrow-safe access to the ACTIVE workspace's layout.
    ///
    /// The layout and [`Self::space`] cannot both be borrowed mutably at once
    /// (they are sibling fields, but the trait methods need `&mut Space`), so we
    /// take the boxed layout out, run `f` with `&mut self.space`, then put it back.
    /// A drop guard restores the real layout even if `f` panics — otherwise
    /// unwinding would leave the zero-sized placeholder `Floating` in its place and
    /// silently lose the workspace's layout state.
    pub fn with_layout<R>(
        &mut self,
        f: impl FnOnce(&mut dyn Layout, &mut Space<Window>, LayoutArea) -> R,
    ) -> R {
        let output = self.layout_output_name();
        let area = self.area();
        self.with_layout_in(&output, area, f)
    }

    /// The outputs the tiling layout runs on, in a stable order: every non-mirror
    /// output. A MIRROR shows its source's pixels, so laying out into it separately
    /// would fight the source.
    pub fn layout_outputs(&self) -> Vec<smithay::output::Output> {
        self.space
            .outputs()
            .filter(|o| !self.displays.mirrors.contains_key(&o.name()))
            .cloned()
            .collect()
    }

    /// The output whose layout answers workspace-wide questions (mode name, whether a
    /// window floats): the one the layout is "anchored" to. See `layout_output`.
    pub fn layout_output_name(&self) -> String {
        self.layout_output().map(|o| o.name()).unwrap_or_default()
    }

    /// The output `window` belongs to: the one containing the centre of its geometry.
    /// A window straddling two screens has ONE owner, so it cannot be laid out twice.
    pub fn output_name_for_window(&self, window: &Window) -> String {
        let centre = self.space.element_location(window).map(|loc| {
            let size = window.geometry().size;
            loc + smithay::utils::Point::<i32, Logical>::from((size.w / 2, size.h / 2))
        });
        centre
            .and_then(|c| {
                self.space
                    .outputs()
                    .find(|o| {
                        !self.displays.mirrors.contains_key(&o.name())
                            && self.space.output_geometry(o).is_some_and(|g| g.contains(c))
                    })
                    .map(|o| o.name())
            })
            .unwrap_or_else(|| self.layout_output_name())
    }

    /// The name of the output the window's CENTRE sits on, or `None` when it sits on
    /// no output at all. Unlike [`Self::output_name_for_window`] this does not fall
    /// back to the primary, so a caller can tell "somewhere else" from "nowhere".
    pub fn output_under_window(&self, window: &Window) -> Option<String> {
        let loc = self.space.element_location(window)?;
        let size = window.geometry().size;
        let centre = loc + smithay::utils::Point::<i32, Logical>::from((size.w / 2, size.h / 2));
        self.space
            .outputs()
            .find(|o| {
                !self.displays.mirrors.contains_key(&o.name())
                    && self.space.output_geometry(o).is_some_and(|g| g.contains(centre))
            })
            .map(|o| o.name())
    }

    /// Record where the user's attention is (see `attention_output`): the output
    /// under `pos`, when there is one. A position in the dead zone between
    /// monitors stamps nothing rather than guessing.
    pub fn note_attention_at(&mut self, pos: Point<f64, Logical>) {
        let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
        let name = self
            .space
            .outputs()
            .find(|o| {
                !self.displays.mirrors.contains_key(&o.name())
                    && self.space.output_geometry(o).is_some_and(|g| g.contains(p))
            })
            .map(|o| o.name());
        if name.is_some() {
            self.attention_output = name;
        }
    }

    /// The keyboard half of [`Self::note_attention_at`]: the screen of whatever
    /// holds the keyboard — a window's screen, or the output whose layer map holds
    /// the focused layer surface (the launcher, a panel).
    pub fn note_attention_keyboard(&mut self) {
        let Some(focus) = self.seat.get_keyboard().and_then(|k| k.current_focus()) else {
            return;
        };
        if let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| *t.wl_surface() == focus))
            .cloned()
        {
            if let Some(name) = self.output_under_window(&window) {
                self.attention_output = Some(name);
            }
            return;
        }
        let mut owner = None;
        for output in self.space.outputs() {
            let map = smithay::desktop::layer_map_for_output(output);
            if map.layers().any(|l| *l.wl_surface() == focus) {
                owner = Some(output.name());
                break;
            }
        }
        if owner.is_some() {
            self.attention_output = owner;
        }
    }

    /// The screen a window fullscreens or maximises ONTO: the one under its centre
    /// (`output_name_for_window` — the ownership rule the layouts use, not "any
    /// screen its bbox overlaps": a client-side shadow reaching onto the next monitor
    /// sent a video fullscreen there), else the first live output. `None` only with
    /// no output at all. Resolve it ONCE, before a `fullscreen_to_new_workspace`
    /// move: the move remaps the window at the home's origin while it still has its
    /// old size, and a window wider than twice a portrait side screen then has its
    /// centre on the neighbouring primary — re-asking afterwards sized the
    /// fullscreen for the wrong monitor (review).
    pub fn home_output_for(&self, window: &Window) -> Option<Output> {
        let name = self.output_name_for_window(window);
        self.space
            .outputs()
            .find(|o| o.name() == name)
            .or_else(|| self.space.outputs().next())
            .cloned()
    }

    /// The stash entry (window + parked location) holding `surface`, if any.
    pub fn stashed_entry(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> Option<(Window, Point<i32, Logical>)> {
        self.workspaces.iter().find_map(|ws| {
            ws.stashed
                .iter()
                .find(|(w, _)| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
                .cloned()
        })
    }

    /// The output under `pos` (global logical), else the layout output.
    /// The rotation the user sees on `output` — its transform, except under the
    /// nested backend, whose `Flipped180` is a scanout arrangement, not a rotation
    /// (see `nested_output_flip`). What the capture paths map regions and choose
    /// their render transform by.
    pub fn visible_transform(&self, output: &Output) -> smithay::utils::Transform {
        if self.nested_output_flip {
            smithay::utils::Transform::Normal
        } else {
            output.current_transform()
        }
    }

    pub fn output_name_at(&self, pos: Point<f64, Logical>) -> String {
        let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
        self.space
            .outputs()
            .find(|o| {
                !self.displays.mirrors.contains_key(&o.name())
                    && self.space.output_geometry(o).is_some_and(|g| g.contains(p))
            })
            .map(|o| o.name())
            .unwrap_or_else(|| self.layout_output_name())
    }

    /// Run `f` against the active workspace's layout FOR ONE OUTPUT, with that
    /// output's own work area. Every layout operation is scoped to a screen — which
    /// is what lets a window tile, resize and reflow on the monitor it is actually on.
    pub fn with_layout_on<R>(
        &mut self,
        output_name: &str,
        f: impl FnOnce(&mut dyn Layout, &mut Space<Window>, LayoutArea) -> R,
    ) -> R {
        let area = self.work_area_for(output_name);
        self.with_layout_in(output_name, area, f)
    }

    /// Arrange EVERY output's layout. Replaces the old single `arrange`, which laid
    /// every window in the session out over one screen's rect.
    pub fn arrange_all(&mut self) {
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        // Prune layouts for monitors that are gone first, or every connector name ever
        // seen would keep a layout (and its per-window state) alive for the session.
        let live: std::collections::HashSet<String> =
            self.space.outputs().map(|o| o.name()).collect();
        // A window the dead screen's layout still tracks has already been moved onto
        // a surviving screen (udev rehomes by geometry before the output goes). Hand
        // it to THAT screen's layout while the old tree still knows it was tiled or
        // floating: pruning first would leave it tracked by nothing, and a window no
        // layout owns is exactly what ends up the wrong size in the wrong corner.
        let idx = self.active_workspace;
        let orphans: Vec<(Window, String)> = self
            .space
            .elements()
            .filter_map(|w| {
                let id = crate::layout::window_state(w).map(|s| s.id)?;
                let tracked_by_dead = self.workspaces[idx]
                    .layouts
                    .iter()
                    .any(|(name, l)| !live.contains(name) && l.tracks(id));
                if !tracked_by_dead {
                    return None;
                }
                Some((w.clone(), self.output_under_window(w)?))
            })
            .collect();
        for (window, output) in orphans {
            self.hand_window_to_output(&window, &output);
        }
        // Prune the ACTIVE workspace only. An inactive workspace's windows are
        // stashed, not mapped, so they cannot be handed over here; its dead layout
        // stays until that workspace is activated, when the step above finds the
        // windows still tracked by a layout no live output owns and adopts them
        // (review). Bounded: a workspace is pruned the first time it is arranged.
        self.workspaces[idx].retain_outputs(&live);
        // Before laying anything out: make sure each window belongs to the screen it
        // is on. Arranging first would just re-confirm a stray window's old tile.
        self.reconcile_window_outputs();
        // Every arrange decides afresh which windows a stack covers; a layout that
        // has no stacks (floating) must not inherit a stale flag from one that did.
        for window in self.space.elements() {
            crate::layout::set_covered(window, false);
        }
        self.reclaim_side_screen_stashes();
        self.refresh_screen_kinds();
        for output in self.layout_outputs() {
            let name = output.name();
            self.with_layout_on(&name, |layout, space, area| layout.arrange(space, area));
        }
        // The tiled states follow OWNERSHIP, decided here where every layout is
        // visible: a window no tiled tree tracks is a float — on a floating screen
        // (whose layout tracks nothing), a tile unstashed or rebuilt into one, the
        // maximise home — and sheds them; a window a tiled tree tracks keeps them,
        // even while its committed centre still lies on the screen it came from (a
        // hand-over in flight, `reconcile_exempt`), which a geometry sweep on that
        // screen got wrong (review). The shed is a no-op configure once clear; the
        // placement mark is repaired below, with one exception.
        let idx = self.active_workspace;
        let floats: Vec<Window> = self
            .space
            .elements()
            .filter(|w| {
                let Some(id) = crate::layout::window_state(w).map(|s| s.id) else {
                    return false;
                };
                !self.workspaces[idx]
                    .layouts
                    .values()
                    .any(|l| l.tracks(id) && !l.floats(id))
            })
            .cloned()
            .collect();
        let mut marks_changed = false;
        for window in &floats {
            crate::layout::shed_tiled_states(window);
            // The placement mark follows, for ORDINARY floats: a workspace switched to
            // Floating must report its windows as floats and rebuild them as such
            // later (review). Not for a tile parked in its maximise/fullscreen home —
            // a floating layout — whose origin mark is what brings it back as the tile
            // it was: stamping Floating there sent a Console back as a float nobody
            // could tile (report). `fullscreen_origins` knows exactly which those are.
            let Some(st) = crate::layout::window_state(window) else {
                continue;
            };
            let parked = self.fullscreen_origins.contains_key(&st.id);
            if !parked && !matches!(st.placement, crate::layout::Placement::Floating) {
                crate::layout::set_placement(window, crate::layout::Placement::Floating);
                marks_changed = true;
            }
        }
        if marks_changed {
            // Windows1 reports the mark: a layout switched to Floating must say so —
            // but not from inside this arrange, which can run mid-activation before
            // the keyboard focus has moved (the snapshot would name a hidden window as
            // focused, then correct itself — review). An idle runs once the operation
            // on the stack has finished; diff-guarded, silent when unchanged.
            let _ = self.loop_handle.insert_idle(|data| {
                data.state.refresh_windows_snapshot();
            });
        }
        // Windows move screens through arranges (tiling, drags, rehomes): this is
        // where their preferred fractional scale has to follow, now that the
        // per-commit snapshot refresh no longer walks every surface each frame.
        self.update_preferred_scales();
        self.note_windows_placed();
    }

    /// Where the layouts have every window now: a window whose rectangle moved
    /// since the last pass glides there over the next frames instead of
    /// snapping. Called after every arrangement, and after a new window's map,
    /// which reflows its neighbours without a full pass.
    pub fn note_windows_placed(&mut self) {
        let placed: Vec<(crate::layout::WinId, smithay::utils::Rectangle<i32, smithay::utils::Logical>)> = self
            .space
            .elements()
            .filter_map(|w| Some((crate::layout::window_state(w)?.id, self.space.element_geometry(w)?)))
            .collect();
        self.polish.note_arranged(&placed);
        if self.window_animations() {
            // The next frame notices the moves and starts the glides.
            self.queue_redraw();
        }
    }

    /// Whether windows animate: the `windows.animations` setting, unless the
    /// session runs with reduced animations.
    pub fn window_animations(&self) -> bool {
        crate::scene::windows_config().animations && !self.reduced_animations
    }

    /// The work area of the output named `output_name`, falling back to the layout
    /// output's when that output is gone.
    pub fn work_area_for(&self, output_name: &str) -> LayoutArea {
        let rect = self
            .space
            .outputs()
            .find(|o| o.name() == output_name)
            .and_then(|o| self.work_area_of(o))
            .unwrap_or_else(|| self.non_exclusive_geometry());
        LayoutArea {
            rect,
            scroll: (0.0, 0.0).into(),
        }
    }

    /// Drop `window` from EVERY output's layout in the active workspace. A window is
    /// only ever tracked by one screen's layout, but which one is not always known at
    /// the call site (it may already have been unmapped), and `forget` is idempotent.
    pub fn forget_window_everywhere(&mut self, window: &Window) {
        let idx = self.active_workspace;
        for layout in self.workspaces[idx].layouts.values_mut() {
            layout.forget(window);
        }
    }

    /// Whether a STASHED window belongs to `output_name`. A stash entry carries a
    /// global location and no output of its own, so ownership is decided the same way
    /// as for live windows: the screen its centre lands on.
    pub fn stash_belongs_to(
        &self,
        window: &Window,
        loc: Point<i32, Logical>,
        output_name: &str,
    ) -> bool {
        let size = window.geometry().size;
        let centre = loc + Point::<i32, Logical>::from((size.w / 2, size.h / 2));
        let owner = self
            .space
            .outputs()
            .find(|o| {
                !self.displays.mirrors.contains_key(&o.name())
                    && self.space.output_geometry(o).is_some_and(|g| g.contains(centre))
            })
            .map(|o| o.name())
            .unwrap_or_else(|| self.layout_output_name());
        owner == output_name
    }

    /// Whether the screen `window` is on participates in workspace switching. With
    /// `layout.workspacesOnlyOnPrimary` only the primary does, so a maximise on a
    /// secondary screen must not conjure a workspace that screen never shows.
    pub fn screen_has_workspaces(&self, window: &Window) -> bool {
        if !layout_config().workspaces_only_on_primary {
            return true;
        }
        self.output_name_for_window(window) == self.layout_output_name()
    }

    /// Every output's tab bars. Shell chrome is drawn for the whole desk, so it has to
    /// come from every screen's layout, not just one.
    pub fn all_tab_bars(&mut self) -> Vec<crate::layout::TabBar> {
        let mut out = Vec::new();
        for output in self.layout_outputs() {
            let name = output.name();
            out.extend(self.with_layout_on(&name, |layout, _, _| layout.tab_bars().to_vec()));
        }
        out
    }

    /// Every output's tile rects (see [`Self::all_tab_bars`]).
    pub fn all_tiles(&mut self) -> Vec<(crate::layout::WinId, Rectangle<i32, Logical>)> {
        let mut out = Vec::new();
        for output in self.layout_outputs() {
            let name = output.name();
            out.extend(self.with_layout_on(&name, |layout, _, _| layout.tiles()));
        }
        out
    }

    /// Hand `window` to the layout of the output under `pos`, if it is not already
    /// there. A drag that crosses monitors has to MOVE the window between layouts:
    /// every other output forgets it and the target adopts it, because the target's
    /// `drag_end` relocate only works on a window already in its tree. Returns true
    /// when a handover happened, so the caller knows the drop point was consumed.
    pub fn hand_window_to_output(&mut self, window: &Window, output_name: &str) -> bool {
        let Some(id) = crate::layout::window_state(window).map(|s| s.id) else {
            return false;
        };
        let idx = self.active_workspace;
        if self.workspaces[idx]
            .layout(output_name)
            .is_some_and(|l| l.tracks(id))
        {
            return false; // already this screen's window
        }
        let others: Vec<String> = self.workspaces[idx]
            .layouts
            .keys()
            .filter(|n| n.as_str() != output_name)
            .cloned()
            .collect();
        // What was it doing on the screen it came from? Read this BEFORE forgetting it
        // there, and carry it over. Letting the target decide afresh asks "is this a
        // dialog?" about a window that has been open and tiled for an hour.
        let was_floating = others.iter().any(|name| {
            self.workspaces[idx]
                .layout(name)
                .is_some_and(|l| l.tracks(id) && l.floats(id))
        });
        for name in others {
            if let Some(layout) = self.workspaces[idx].layouts.get_mut(&name) {
                layout.forget(window);
            }
        }
        let w = window.clone();
        self.with_layout_on(output_name, |layout, space, area| {
            layout.adopt(space, area, w, was_floating)
        });
        // The hand-over decides where the window lives until the client has committed
        // its new size; reconcile must not re-file it by the stale centre meanwhile.
        // Set HERE so every hand-over + arrange_all path is covered — a tile drop, an
        // overview drop across screens — not just the one that was reported (review).
        self.reconcile_exempt = Some((id, window.geometry().size));
        true
    }

    /// `layout.workspacesOnlyOnPrimary`: a screen other than the primary shows one
    /// set of windows, always — so a window stashed on an INACTIVE workspace while it
    /// sat on such a screen (stashed under the old rule, before the option was
    /// switched on) has nowhere to come back from: that screen never activates a
    /// workspace again, and the window is simply gone (report: "the window is just
    /// gone and hidden"). Bring every such window back onto its screen, into the
    /// active layout there. Cheap when there is nothing to do; idempotent.
    fn reclaim_side_screen_stashes(&mut self) {
        if !layout_config().workspaces_only_on_primary {
            return;
        }
        let primary = self.layout_output_name();
        let active = self.active_workspace;
        let mut back: Vec<(Window, Point<i32, Logical>)> = Vec::new();
        for i in 0..self.workspaces.len() {
            if i == active {
                continue;
            }
            let mut keep = Vec::new();
            for (w, loc) in std::mem::take(&mut self.workspaces[i].stashed) {
                if w.alive() && !self.stash_belongs_to(&w, loc, &primary) {
                    back.push((w, loc));
                } else {
                    keep.push((w, loc));
                }
            }
            self.workspaces[i].stashed = keep;
        }
        if back.is_empty() {
            return;
        }
        // The top of the stack before any reclaim: `map_element` restacks each
        // reclaimed window to the top, and activate_workspace's focus pass takes the
        // topmost — a reclaimed side-screen window would take the keyboard from the
        // window the user is typing in (review).
        let top = self.space.elements().last().cloned();
        for (w, loc) in back {
            let id = crate::layout::window_state(&w).map(|s| s.id);
            // What it was doing where it came from — read BEFORE any layout forgets
            // it: the inactive workspace's side layout is the only one that knows,
            // and a floating window adopted as tiled would join the tree.
            let was_floating = id.is_some_and(|id| {
                self.workspaces
                    .iter()
                    .any(|ws| ws.layouts.values().any(|l| l.tracks(id) && l.floats(id)))
            });
            // Whatever an inactive workspace's side layout remembered about it is
            // stale by construction (side layouts travel with the active workspace
            // and replace what the target held): forget it everywhere first.
            for ws in &mut self.workspaces {
                for layout in ws.layouts.values_mut() {
                    layout.forget(&w);
                }
            }
            self.space.map_element(w.clone(), loc, false);
            let name = self.output_name_for_window(&w);
            let adopted = w.clone();
            self.with_layout_on(&name, |layout, space, area| {
                layout.adopt(space, area, adopted, was_floating)
            });
            tracing::info!(
                output = %name,
                "workspaces-only-on-primary: reclaimed a window stashed on a side screen"
            );
        }
        if let Some(top) = top {
            self.space.raise_element(&top, false);
        }
        // `Tiled::map_new` maps with activate=true, and smithay's insert_elem then
        // pending-clears Activated on every OTHER mapped window — the focused one
        // would draw unfocused at its next configure. Re-assert the seat's focus
        // (an unchanged state sends no configure).
        let focus = self.seat.get_keyboard().and_then(|k| k.current_focus());
        self.set_window_activation(focus.as_ref());
        self.queue_redraw();
    }

    /// Put every window in the layout of the screen it is actually ON.
    ///
    /// A window can end up tracked by one screen's layout while sitting on another —
    /// dragged by a path that does not hand it over, left behind when a monitor's
    /// geometry changed, or adopted by nothing at all. Nothing corrects that on its
    /// own, and the tiled arrange makes it permanent: it only re-maps tiles whose
    /// computed geometry CHANGED, and a window that never moved within its old tree
    /// has no change to notice. The result sits there indefinitely wearing the other
    /// screen's tile — a terminal at the left monitor's origin, 1276px wide on a
    /// 1080px screen (triple-head report).
    ///
    /// Cheap and idempotent: `hand_window_to_output` returns early when the target
    /// already tracks the window, so the common case is one lookup per window.
    fn reconcile_window_outputs(&mut self) {
        let idx = self.active_workspace;
        let strays: Vec<(Window, String)> = self
            .space
            .elements()
            .filter_map(|w| {
                let id = crate::layout::window_state(w).map(|s| s.id)?;
                if self.reconcile_exempt.is_some_and(|(x, _)| x == id) {
                    return None; // the drop decided; its committed size is not yet the truth
                }
                // A window whose centre is over NO output is mid-move, off to the side,
                // or on a screen that just went away. `output_name_for_window` answers
                // "the primary" for those, and acting on that answer would drag windows
                // onto the primary that nobody asked to move.
                let on = self.output_under_window(w)?;
                if self.workspaces[idx]
                    .layout(&on)
                    .is_some_and(|l| l.tracks(id))
                {
                    return None;   // already this screen's window
                }
                // Only move a window that some OTHER screen is holding. "This layout
                // does not track it" is not evidence of anything on its own: a purely
                // floating layout tracks nothing at all by design, and treating that as
                // misfiled would re-map every floating window to the work-area origin
                // on every single arrange, rewriting z-order each time.
                let misfiled = self.workspaces[idx]
                    .layouts
                    .iter()
                    .any(|(name, l)| name.as_str() != on && l.tracks(id));
                if !misfiled {
                    return None;
                }
                Some((w.clone(), on))
            })
            .collect();
        for (window, output) in strays {
            self.hand_window_to_output(&window, &output);
        }
    }

    /// Where a window the user is mapping RIGHT NOW should go: the name and work area
    /// of the output under the pointer. A desktop puts a window you just opened on the
    /// screen you are working on.
    /// The layout target under the POINTER. Name first, then its area: the old order
    /// resolved the rect and round-tripped rect -> centre -> name, so the two came from
    /// different lookups and agreed only by luck of the monitor arrangement.
    pub fn pointer_layout_target(&self) -> (String, LayoutArea) {
        let rect = self.pointer_work_area();
        let name = self.output_name_at(smithay::utils::Point::<f64, Logical>::from((
            (rect.loc.x + rect.size.w / 2) as f64,
            (rect.loc.y + rect.size.h / 2) as f64,
        )));
        self.layout_target_named(name)
    }

    /// The layout target for a window that is already placed at `loc`.
    ///
    /// Migrations (a window returning from another workspace, a drop from the overview)
    /// have a real location and must be adopted by the screen they are ON. Routing them
    /// by pointer or by focus would re-home a window the user just put somewhere.
    pub fn layout_target_at(
        &self,
        window: &Window,
        loc: smithay::utils::Point<i32, Logical>,
    ) -> (String, LayoutArea) {
        // The window's CENTRE, not its top-left. A floating window straddling two
        // screens has its corner on one and its body on the other, and ownership
        // everywhere else in the compositor (output_name_for_window) is decided by the
        // centre. Using the corner here adopted such a window into the wrong layout and
        // made it jump on the next arrange.
        let size = window.geometry().size;
        let centre = smithay::utils::Point::<f64, Logical>::from((
            loc.x as f64 + size.w as f64 / 2.0,
            loc.y as f64 + size.h as f64 / 2.0,
        ));
        let name = self.output_name_at(centre);
        if name.is_empty() {
            return self.pointer_layout_target();
        }
        self.layout_target_named(name)
    }

    /// The layout target for a BRAND-NEW window.
    ///
    /// The screen of the user's LAST interaction wins (`attention_output` — see the
    /// field for why neither the pointer alone nor the focused window's screen alone
    /// was right); the focused window's screen and then the pointer are the fallbacks
    /// for a session nothing has touched yet.
    ///
    /// Only NEW windows use this. An existing window being re-homed goes through
    /// [`Self::layout_target_at`], which keeps the location it already has.
    pub fn new_window_layout_target(&self) -> (String, LayoutArea) {
        if let Some(name) = self.attention_output.clone() {
            if self.space.outputs().any(|o| o.name() == name)
                && !self.displays.mirrors.contains_key(&name)
            {
                return self.layout_target_named(name);
            }
        }
        if let Some(focused) = self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .and_then(|surface| {
                self.space
                    .elements()
                    .find(|w| w.toplevel().is_some_and(|t| *t.wl_surface() == surface))
                    .cloned()
            })
        {
            let name = self.output_name_for_window(&focused);
            if !name.is_empty() {
                return self.layout_target_named(name);
            }
        }
        self.pointer_layout_target()
    }

    /// Pair an output NAME with its work area. One lookup, one answer.
    fn layout_target_named(&self, name: String) -> (String, LayoutArea) {
        let rect = self.work_area_for(&name).rect;
        (
            name,
            LayoutArea {
                rect,
                scroll: (0.0, 0.0).into(),
            },
        )
    }

    /// [`Self::with_layout_on`] against an explicit area. Used for placing a NEW
    /// window, which goes on the output under the POINTER (see
    /// [`Self::pointer_work_area`]).
    pub fn with_layout_in<R>(
        &mut self,
        output_name: &str,
        area: LayoutArea,
        f: impl FnOnce(&mut dyn Layout, &mut Space<Window>, LayoutArea) -> R,
    ) -> R {
        // The configurable tile gutter rides along on every layout pass — the
        // TTL-cached read keeps a Settings change (`layout.gap`) live within
        // seconds without a config-watch thread.
        crate::layout::tiled::set_gap(layout_config().gap);
        crate::layout::smeary::set_gap(layout_config().gap);
        let idx = self.active_workspace;
        // Which kind this SCREEN uses: the workspace's own on the main screen, the
        // `layout.outputs` entry on the others. A layout already built in another
        // kind is left alone here and rebuilt by `arrange_all` (see
        // `refresh_screen_kinds`): this is called from render passes and grabs too,
        // where tearing a layout down under the caller is not an option.
        let want = self.kind_for_output(self.workspaces[idx].kind, output_name);
        // Disjoint field borrows: `workspaces` and `space` are sibling fields, so both
        // can be borrowed mutably at once. The layout is created on demand for an
        // output that has not been laid out on yet.
        let space = &mut self.space;
        let layout = self.workspaces[idx].layout_mut_with(output_name, want);
        f(layout.as_mut(), space, area)
    }

    /// Rebuild every screen layout of the active workspace whose kind no longer
    /// matches `layout.outputs`, around that screen's own windows. Runs at the
    /// start of [`Self::arrange_all`], never from a render pass or inside a grab;
    /// a grab in flight is cancelled first, since its gutter would point into the
    /// tree being replaced.
    fn refresh_screen_kinds(&mut self) {
        let idx = self.active_workspace;
        let Some(ws_kind) = self.workspaces.get(idx).map(|w| w.kind) else {
            return;
        };
        // Only screens that run a layout of their own: a mirror shows its source's
        // pixels and must not be rebuilt around the source's windows.
        let laid_out: Vec<String> = self.layout_outputs().iter().map(|o| o.name()).collect();
        let stale: Vec<(String, crate::layout::LayoutKind)> = self.workspaces[idx]
            .kinds
            .iter()
            .filter(|(name, _)| laid_out.iter().any(|n| n == *name))
            .filter_map(|(name, have)| {
                let want = self.kind_for_output(ws_kind, name);
                (*have != want).then(|| (name.clone(), want))
            })
            .collect();
        if stale.is_empty() {
            return;
        }
        self.cancel_pointer_grab();
        for (name, want) in stale {
            // Only THIS screen's windows go into the new layout: a floating layout's
            // snapshot lists every window in the Space, and a tree built from all of
            // them would pull the other monitors' windows onto this one. A screen
            // whose geometry is gone keeps its old layout until it is pruned.
            let Some(geo) = self
                .space
                .outputs()
                .find(|o| o.name() == name)
                .and_then(|o| self.space.output_geometry(o))
            else {
                continue;
            };
            let area = self.work_area_for(&name);
            let mut snap = {
                let space = &mut self.space;
                let layout = self.workspaces[idx].layout_mut(&name);
                layout.snapshot(space)
            };
            snap.items.retain(|(_, r, _)| {
                geo.contains((r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2))
            });
            tracing::info!(output = %name, kind = want.mode_str(), "layout: screen switches mode");
            self.workspaces[idx].install_layout(&name, want, crate::layout::build(want, snap, area));
        }
        // Windows moved under a pointer that did not: the next click must go to
        // what is under it now, as after a layout swap.
        self.refresh_pointer_focus();
    }

    /// The layout kind screen `output` uses for a workspace whose own kind is
    /// `ws_kind`: the workspace's kind on the main screen, else `layout.outputs`.
    pub fn kind_for_output(&self, ws_kind: crate::layout::LayoutKind, output: &str) -> crate::layout::LayoutKind {
        let primary = self.layout_output_name();
        let cfg = layout_config();
        crate::layout::mode_for_output(ws_kind, output == primary, output, &cfg.output_modes)
    }

    /// Show/hide the app launcher (bound to `Super+Space`; see [`crate::input`]).
    ///
    /// The Core pre-warms one launcher at startup ([`Self::spawn_launcher`] with
    /// `hidden = true`), so the costly gjs/GTK/app-discovery work happens once. This
    /// just signals the resident process to toggle its window, which is instant. If
    /// no launcher is running (it crashed, or pre-warm failed), spawn one visible.
    pub fn toggle_launcher(&mut self) {
        self.reap_launchers();
        if let Some(pid) = self.launcher_children.first().map(|c| c.id()) {
            // SIGUSR1 toggles the resident launcher's window. The pid is our own
            // child, which `reap_launchers` just found not yet reaped, so it cannot
            // have been reused: an exited child stays a zombie holding its pid until
            // we wait for it. Signalled directly; the old `kill` subprocess was a
            // fork, an exec through PATH and a blocking wait on this thread.
            match signal_child(pid, libc::SIGUSR1) {
                Ok(()) => return, // toggled the resident launcher
                // The signal didn't land. Drop the stale handle unconditionally
                // (don't rely on `try_wait` observing the exit) so the spawn guard
                // below can't block the replacement, then spawn one shown.
                Err(e) => {
                    tracing::warn!(pid, error = %e, "launcher SIGUSR1 not delivered; respawning");
                    self.launcher_children.clear();
                }
            }
        }
        // No launcher running (or the signal failed): spawn one, shown.
        self.spawn_launcher(false);
    }

    /// Spawn the GJS app launcher pointed at this Core's own Wayland socket. It runs
    /// as a separate process (component isolation — a crash there can't take the Core
    /// down). Path comes from `$THESHELL_LAUNCHER`, else the in-tree dev script. With
    /// `hidden`, it starts without showing a window (pre-warm); otherwise it shows
    /// immediately. Prefer [`Self::toggle_launcher`] for the keybind.
    ///
    /// Failure surfacing (no failure should be silent):
    /// - **Bad path** (missing / not executable / bad `$THESHELL_LAUNCHER`): a
    ///   pre-flight `metadata` check logs and bails before spawning, and `spawn()`
    ///   itself returns `Err` for the same cases as a backstop.
    /// - **Runtime failure** (bad shebang, missing dependency, GJS exception, exit
    ///   before connecting): the launcher inherits the Core's stderr, so its errors
    ///   print to the Core's terminal immediately; its non-zero exit status is also
    ///   logged when reaped. We do NOT block the single calloop thread waiting on a
    ///   long-lived GUI process.
    ///
    /// We keep each spawned [`Child`](std::process::Child) in `launcher_children` and
    /// reap finished ones via [`Self::reap_launchers`] — both from a short one-shot
    /// timer armed right after spawning (so an *immediate* startup failure is logged
    /// promptly, not deferred) and at the next spawn as a backstop. So no zombie
    /// accumulates and the Core never blocks. The vec is bounded by the number of
    /// launchers running at once (normally one).
    pub fn spawn_launcher(&mut self, hidden: bool) {
        if self.shutdown_fade_started.is_some() {
            return; // logging out: no launch surface spawns or respawns (review)
        }
        self.reap_launchers(); // clear any finished prior launcher first
        if !self.launcher_children.is_empty() {
            // A launcher is already running (pre-warmed or open) — don't stack a
            // second one. Toggling visibility of the existing one is handled by
            // [`Self::toggle_launcher`] via SIGUSR1.
            return;
        }

        let script = component_script("THESHELL_LAUNCHER", "the-launcher/run-launcher.sh");
        // Pre-flight the path so a missing / non-executable / bad `$THESHELL_LAUNCHER`
        // is logged with a clear message rather than only an opaque `spawn()` error.
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&script) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            Ok(_) => {
                tracing::warn!(?script, "launcher is not an executable file; not spawning");
                return;
            }
            Err(e) => {
                tracing::warn!(?script, error = %e, "launcher not found; not spawning");
                return;
            }
        }
        // Spawn the launcher directly (no `sh` wrapper) with inherited stdio, so an
        // exec failure surfaces as `Err` here and any runtime error prints to the
        // Core's terminal. CORE_WAYLAND_DISPLAY steers it at the Core's socket (not
        // the host's ambient WAYLAND_DISPLAY). `--start-hidden` pre-warms it without
        // showing a window (toggled later via SIGUSR1; see [`Self::toggle_launcher`]).
        let mut command = std::process::Command::new(&script);
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        if hidden {
            command.arg("--start-hidden");
        }
        match command.spawn() {
            Ok(child) => {
                let pid = child.id();
                self.launcher_children.push(child);
                // Reap it the moment it exits, so a launcher that dies on startup
                // (bad shebang, missing dep, startup exception) is reported when it
                // fails rather than on the next Super+Space. Without a pidfd, poll
                // once shortly after spawning; the backstop reap at the next spawn
                // still covers later exits.
                if !self.watch_child_exit(pid) {
                    let timer = Timer::from_duration(Duration::from_millis(800));
                    let _ = self.loop_handle.insert_source(timer, |_, _, data| {
                        data.state.reap_launchers();
                        TimeoutAction::Drop
                    });
                }
            }
            Err(e) => tracing::warn!(?script, error = %e, "failed to spawn the app launcher"),
        }
    }

    /// Pre-warm the app grid (the-grid): spawn it hidden at startup so the first open
    /// is instant instead of cold-starting gjs + app discovery (~1s) on the click path.
    /// Mirrors [`Self::spawn_launcher`] — it's a unique GApplication, so the dock
    /// button's later spawn just activates this resident instance. Fire-and-forget: a
    /// missing/non-executable script logs and does nothing. Guarded against stacking a
    /// second copy.
    pub fn spawn_grid(&mut self, hidden: bool) {
        if self.shutdown_fade_started.is_some() {
            return; // logging out: no launch surface spawns or respawns (review)
        }
        self.reap_launchers(); // drop a finished prior grid first
        if !self.grid_children.is_empty() {
            return; // already running (pre-warmed or open)
        }
        let script = component_script("THESHELL_GRID", "the-grid/run-grid.sh");
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&script) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            Ok(_) => {
                tracing::warn!(?script, "the-grid is not an executable file; not spawning");
                return;
            }
            Err(e) => {
                tracing::warn!(?script, error = %e, "the-grid not found; not spawning");
                return;
            }
        }
        let mut command = std::process::Command::new(&script);
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        if hidden {
            command.arg("--start-hidden");
        }
        match command.spawn() {
            Ok(child) => {
                let pid = child.id();
                self.grid_children.push(child);
                self.grid_guard.note_spawn();
                if !self.watch_child_exit(pid) {
                    self.arm_reap_watch();
                }
            }
            Err(e) => tracing::warn!(?script, error = %e, "failed to spawn the app grid"),
        }
    }

    /// Arm the post-spawn reap timer, re-arming itself while any guarded resident
    /// (portal, grid) is still inside its MIN_UPTIME classification window — a fast
    /// crash is then OBSERVED within ~800ms of the real exit, so the crash-loop
    /// guard classifies uptime at death, not at whenever the next unrelated spawn
    /// happens to reap.
    /// Arm the post-spawn reap timer, re-arming itself while any guarded resident
    /// (portal, grid) is still inside its MIN_UPTIME classification window — a fast
    /// crash is then OBSERVED within ~800ms of the real exit, so the crash-loop
    /// guard classifies uptime at death, not at whenever the next unrelated spawn
    /// happens to reap.
    fn arm_reap_watch(&mut self) {
        self.arm_reap_watch_in(Duration::from_millis(800));
    }

    /// Reap as soon as child `pid` exits: its pidfd turns readable at exit, so
    /// nothing polls while the child lives. False when no pidfd can be had
    /// (kernel before 5.3, or a sandbox that blocks the call); the caller then
    /// arms the reap timer instead.
    fn watch_child_exit(&mut self, pid: u32) -> bool {
        use std::os::fd::{FromRawFd, OwnedFd};
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        if pid <= 0 {
            return false;
        }
        // SAFETY: plain syscall with no pointers; the fd is owned below. The pid
        // is our unreaped child, so it names that process and no other.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        let Ok(fd) = std::os::fd::RawFd::try_from(fd) else {
            return false;
        };
        if fd < 0 {
            return false;
        }
        // SAFETY: `fd` is a fresh descriptor nothing else owns.
        let pidfd = unsafe { OwnedFd::from_raw_fd(fd) };
        let source = Generic::new(pidfd, Interest::READ, Mode::Level);
        match self.loop_handle.insert_source(source, |_, _, data| {
            data.state.reap_launchers();
            Ok(PostAction::Remove)
        }) {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "child exit watch failed to register; polling instead");
                false
            }
        }
    }

    fn arm_reap_watch_in(&mut self, delay: Duration) {
        let timer = Timer::from_duration(delay);
        let _ = self.loop_handle.insert_source(timer, |_, _, data| {
            data.state.reap_launchers();
            // Keep watching resident children for their whole life: a crash OUTSIDE
            // the classification window must still be reaped and respawned (the
            // deferred-respawn timers only cover the dead-and-waiting case) — but at
            // an idle cadence, not the prompt 800ms the window needs.
            if data.state.portal_guard.monitoring() || data.state.grid_guard.monitoring() {
                data.state.arm_reap_watch();
            } else if data.state.portal_child.is_some() || !data.state.grid_children.is_empty() {
                data.state.arm_reap_watch_in(Duration::from_secs(5));
            }
            TimeoutAction::Drop
        });
    }

    /// Reap any finished launcher children (non-blocking `try_wait`), logging a
    /// non-zero exit. Drives both the post-spawn timer and the next-spawn backstop
    /// in [`Self::spawn_launcher`]; keeps `launcher_children` (and zombies) bounded.
    pub fn reap_launchers(&mut self) {
        // Prompts killed by a cancel or the deadline: reap the ones that are waitable,
        // keep trying the rest on later passes. Their modal state was cleared when
        // they were killed.
        self.dying_prompts
            .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));
        // The-prompt: reap it when it exits, and drop any modal role it never claimed so a
        // prompt that died before mapping its surface can't wedge every future confirm.
        if let Some(child) = self.prompt_child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                if !status.success() {
                    tracing::warn!(?status, "the-prompt exited with an error");
                }
                self.prompt_child = None;
                // Drop any role the prompt never cleared (crash before MODAL_OFF), so a
                // stale namespace can't wedge every future confirm.
                self.clear_modal_state();
            }
        }
        // The resident the-portal should live for the whole session. On exit, reap and
        // respawn through the crash-loop guard (backoff, then give up) — an unguarded
        // respawn fork+exec's a persistently-crashing child at ~1Hz forever.
        if let Some(child) = self.portal_child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                tracing::warn!(?status, "the-portal exited");
                self.portal_child = None;
                self.portal_guard.note_exit();
                self.maybe_respawn_portal();
            }
        }
        self.shot_children.retain_mut(|child| match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    tracing::warn!(?status, "the screenshot UI exited with an error");
                }
                false
            }
            Ok(None) => true,
            Err(_) => false,
        });
        self.launcher_children
            .retain_mut(|child| match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        tracing::warn!(?status, "the app launcher exited with an error");
                    }
                    false // reaped — drop the handle
                }
                Ok(None) => true, // still running — keep tracking it
                Err(e) => {
                    tracing::warn!(error = %e, "failed to poll launcher status");
                    false
                }
            });
        // If the pre-warmed grid died, respawn it hidden (like the-portal). The dock
        // button's own spawn would recover it, but double-Super shows the grid purely by
        // driving Overview1 state — a dead resident can't react to that StateChanged, so
        // without a respawn double-Super would silently do nothing until a button press.
        let grid_died = {
            let before = self.grid_children.len();
            self.grid_children.retain_mut(|child| match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        tracing::warn!(?status, "the app grid exited with an error");
                    }
                    false
                }
                Ok(None) => true,
                Err(e) => {
                    tracing::warn!(error = %e, "failed to poll app grid status");
                    false
                }
            });
            before > 0 && self.grid_children.is_empty()
        };
        if grid_died {
            self.grid_guard.note_exit();
            // A grid that died during the app grid stage leaves the core in a stage
            // nobody draws; the respawn starts hidden and does not know it. Back to
            // the window picker, which re-emits StateChanged.
            if self.overview.app_grid {
                tracing::warn!("the app grid died during the app grid; back to the window picker");
                self.set_overview_stage(1, true);
            }
            self.maybe_respawn_grid();
        }
    }

    /// Respawn the-portal when the crash-loop guard allows it — immediately, or via a
    /// deferred one-shot timer for the backoff window. Does nothing while one is
    /// running or the guard has given up (a crash-looping portal stays down for the
    /// session rather than fork+exec forever).
    fn maybe_respawn_portal(&mut self) {
        if self.portal_child.is_some() || self.portal_guard.gave_up() {
            return;
        }
        if let Some(wait) = self.portal_guard.wait_remaining() {
            let timer = Timer::from_duration(wait);
            let _ = self.loop_handle.insert_source(timer, |_, _, data| {
                data.state.maybe_respawn_portal();
                TimeoutAction::Drop
            });
            return;
        }
        self.spawn_portal();
    }

    /// Same deferred respawn for the pre-warmed app grid. Without a respawn,
    /// double-Super would silently do nothing (the grid drives Overview1 state purely
    /// by reacting to StateChanged).
    fn maybe_respawn_grid(&mut self) {
        if !self.grid_children.is_empty() || self.grid_guard.gave_up() {
            return;
        }
        if let Some(wait) = self.grid_guard.wait_remaining() {
            let timer = Timer::from_duration(wait);
            let _ = self.loop_handle.insert_source(timer, |_, _, data| {
                data.state.maybe_respawn_grid();
                TimeoutAction::Drop
            });
            return;
        }
        self.spawn_grid(true);
    }

    /// Spawn (or toggle — it's a unique GApplication, a second spawn activates the
    /// resident instance) the screenshot UI. Fire-and-forget like the launcher spawn:
    /// a missing script logs and does nothing.
    /// Attach a PRIVATE control socket to `command`: the child inherits its end on fd 3
    /// (`THESHELL_CONTROL_FD`), we keep the Core end. Returns `(core_end, child_end)` —
    /// the caller must hold `child_end` across `spawn()` (its raw fd is used in the
    /// child's `pre_exec`), then drop it and [`control::serve`](crate::control::serve)
    /// the `core_end`. `None` when the DbusCmd dispatch isn't up or the socketpair fails.
    fn attach_control_fd(
        &self,
        command: &mut std::process::Command,
    ) -> Option<(std::os::unix::net::UnixStream, std::os::unix::net::UnixStream)> {
        self.dbus_cmd_tx.as_ref()?;
        let (core_end, child_end) = std::os::unix::net::UnixStream::pair()
            .map_err(|e| tracing::warn!(error = %e, "control: socketpair failed"))
            .ok()?;
        use std::os::unix::io::AsRawFd;
        let child_fd = child_end.as_raw_fd();
        command.env("THESHELL_CONTROL_FD", "3");
        // pre_exec runs post-fork/pre-exec in the child: dup the inherited end onto fd 3.
        // dup2 clears CLOEXEC only when src != dst, so clear it unconditionally — else a
        // kernel-assigned fd 3 would close at execve and silently break the channel. Only
        // async-signal-safe calls here; dup2/fcntl qualify.
        unsafe {
            use std::os::unix::process::CommandExt;
            command.pre_exec(move || {
                if libc::dup2(child_fd, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Some((core_end, child_end))
    }

    /// Spawn the-prompt (S2) to show a system-modal confirm dialog. The Core spawns it so
    /// it inherits the control fd — it blesses its own surface as the modal over that
    /// channel (`MODAL <ns>`), which no untrusted app can do. `title`/`body` reach it via
    /// env. Held in `prompt_child` (reaped in `reap_launchers` / killed on Drop) so a
    /// second confirm can tell a modal is already up.
    ///
    /// `reply` returns the user's decision to the caller. It is resolved EXACTLY ONCE on
    /// every path: `cancel` on any early bail (busy / no script / no control fd), stashed in
    /// `pending_confirm` with the prompt's token on success (delivered later on a
    /// token-matched `RESULT`, or `cancel` if the prompt then dies) — so `Core1.Confirm`
    /// never hangs.
    pub fn spawn_prompt_ui(
        &mut self,
        title: &str,
        body: &str,
        reply: async_channel::Sender<String>,
        mode: crate::bus::PromptMode,
    ) {
        // One system modal at a time. The role is claimed ASYNCHRONOUSLY (the child sends
        // `MODAL` back over the socket), so gating on `self.modal`/`pending_modal` alone
        // races two back-to-back Confirms — both would pass before either claimed. Gate on
        // the prompt PROCESS instead, alive for the whole in-flight+visible window. Reap a
        // finished one first, and drop any role it never claimed (a prompt that died before
        // mapping must not wedge every future confirm via a stuck `pending_modal`).
        match self.prompt_child.as_mut().map(|c| c.try_wait()) {
            Some(Ok(None)) => {
                // Previous prompt still alive. If it holds/pends the role, or hasn't
                // claimed yet (in-flight — refusing avoids the async-claim race), reject.
                // But if it already claimed AND released (sent MODAL_OFF, now just exiting),
                // free the slot: park the exiting process for async reaping and proceed, so
                // back-to-back confirms in that brief teardown window aren't dropped.
                let released = self.modal_claimed
                    && self.modal.is_none()
                    && self.pending_modal.is_none()
                    && self.modal_ns.is_none();
                if !released {
                    tracing::warn!("a system modal is already active; ignoring the new confirm request");
                    let _ = reply.try_send("cancel".to_string());
                    return;
                }
                if let Some(mut dying) = self.prompt_child.take() {
                    // Kill and reap the superseded prompt BEFORE spawning its replacement:
                    // while alive it still holds its private control fd, and its serve
                    // thread would keep honoring MODAL/MODAL_OFF — letting a stale prompt
                    // steal or drop the new prompt's grab during startup. It has already
                    // released the role and is exiting, so this reaps almost immediately.
                    let _ = dying.kill();
                    let _ = dying.wait();
                }
            }
            Some(_) => {
                // The previous prompt already exited — reap it and force-clear any modal
                // state it left behind (a crash without MODAL_OFF), so this new grant isn't
                // refused by a stale `modal_ns`.
                self.prompt_child = None;
                self.clear_modal_state();
            }
            None => {}
        }
        // A fresh lifecycle begins: the new prompt has not claimed the role yet.
        self.modal_claimed = false;
        let script = component_script("THESHELL_PROMPT", "the-prompt/run-prompt.sh");
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&script) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            _ => {
                tracing::warn!(?script, "the-prompt not found/executable; not spawning");
                let _ = reply.try_send("cancel".to_string());
                return;
            }
        }
        // The per-spawn secret namespace. Without kernel randomness there is no secret,
        // so no prompt and no modal role: a guessable token would let any client claim it.
        let token = match modal_namespace_token() {
            Ok(token) => token,
            Err(e) => {
                tracing::error!(error = %e, "no kernel randomness for the modal namespace; not spawning the-prompt");
                let _ = reply.try_send("cancel".to_string());
                return;
            }
        };
        let mut command = std::process::Command::new(&script);
        // A password typed into this prompt must not reach a core dump.
        deny_core_dumps(&mut command);
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        command.env("THESHELL_PROMPT_TITLE", title);
        command.env("THESHELL_PROMPT_BODY", body);
        // Set the mode explicitly — never inherit it from the compositor's ambient env.
        match mode {
            crate::bus::PromptMode::Confirm => {
                command.env_remove("THESHELL_PROMPT_MODE");
            }
            crate::bus::PromptMode::Info => {
                command.env("THESHELL_PROMPT_MODE", "info");
            }
            crate::bus::PromptMode::Secret => {
                command.env("THESHELL_PROMPT_MODE", "password");
            }
            crate::bus::PromptMode::VisibleInput => {
                command.env("THESHELL_PROMPT_MODE", "text");
            }
        }
        // the-prompt's THESHELL_PROMPT_AUTO test hook auto-DECIDES the modal, which would
        // bypass consent. Never let it ride in from the ambient environment: strip it unless
        // the Core itself was started with THESHELL_DEV_PROMPT_AUTO (a deliberate dev opt-in
        // an untrusted process can't plant on the compositor).
        if std::env::var_os("THESHELL_DEV_PROMPT_AUTO").is_none() {
            command.env_remove("THESHELL_PROMPT_AUTO");
        }
        // The-prompt is useless without the control fd (it refuses to show a spoofable
        // dialog and quits), so bail BEFORE spawn if the socket couldn't be set up —
        // otherwise we'd spawn a doomed child that briefly holds the single-modal slot.
        let Some(control_pair) = self.attach_control_fd(&mut command) else {
            tracing::warn!("control fd unavailable; not spawning the-prompt");
            let _ = reply.try_send("cancel".to_string());
            return;
        };
        match command.spawn() {
            Ok(child) => {
                self.prompt_child = Some(child);
                let (mut core_end, child_end) = control_pair;
                if let Some(tx) = self.dbus_cmd_tx.clone() {
                    drop(child_end);
                    // Hand the per-spawn SECRET namespace to the-prompt over the
                    // private fd (never env — env leaks via /proc/<pid>/environ). the-prompt
                    // maps its surface with this namespace and echoes it back as `MODAL <ns>`
                    // / `RESULT <choice> <ns>`; because only the fd holder learns the token,
                    // no other client can match it to steal the role or forge a decision.
                    use std::io::Write;
                    if writeln!(core_end, "NS {token}").is_err() {
                        // Without its namespace the-prompt refuses and quits, so don't leave
                        // it holding the single-modal slot: kill it now, otherwise every
                        // confirm is rejected as "already active" until reap next runs. The
                        // caller's reply was not yet stashed, so answer it directly.
                        tracing::warn!("failed to send modal namespace to the-prompt; aborting it");
                        if let Some(mut child) = self.prompt_child.take() {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                        let _ = reply.try_send("cancel".to_string());
                    } else {
                        // The awaiting caller gets its answer via a token-matched `RESULT`
                        // (or `cancel` via PromptGone if the prompt dies without one).
                        self.pending_confirm = Some((reply, token.clone()));
                        crate::control::serve(
                            core_end,
                            tx,
                            crate::control::Channel::Modal,
                            Some(token.clone()),
                        );
                        // Core-side hung-prompt backstop: 150s is safely past
                        // the-prompt's own ~120s timeout, so a HEALTHY prompt
                        // has already exited by the time this fires — it only
                        // ever catches a genuinely wedged one.
                        let deadline_token = token.clone();
                        let deadline = Timer::from_duration(Duration::from_secs(150));
                        if self
                            .loop_handle
                            .insert_source(deadline, move |_, _, data| {
                                data.state.enforce_prompt_deadline(deadline_token.clone());
                                TimeoutAction::Drop
                            })
                            .is_err()
                        {
                            tracing::error!(
                                "failed to arm the hung-prompt deadline timer;                                  relying on the-prompt's own timeout only"
                            );
                        }
                    }
                }
                let timer = Timer::from_duration(Duration::from_millis(800));
                let _ = self.loop_handle.insert_source(timer, |_, _, data| {
                    data.state.reap_launchers();
                    TimeoutAction::Drop
                });
            }
            Err(e) => {
                tracing::warn!(?script, error = %e, "failed to spawn the-prompt");
                let _ = reply.try_send("cancel".to_string());
            }
        }
    }

    /// Cancel the active trusted prompt and resolve its caller immediately, but only if
    /// that prompt answers `owner`'s request. The portal reaches this only through its
    /// inherited capability fd. A cancel for a request that was already answered (an
    /// AUTH refused because the bar's confirm was up, racing its CANCEL_AUTH) or for
    /// some other request leaves the current prompt alone.
    pub fn cancel_prompt(&mut self, owner: &async_channel::WeakSender<String>) {
        if !cancel_owns_pending(self.pending_confirm.as_ref().map(|(r, _)| r), owner) {
            tracing::debug!("prompt cancel does not match the pending request; ignoring");
            return;
        }
        if let Some((reply, _)) = self.pending_confirm.take() {
            let _ = reply.try_send("cancel".to_string());
        }
        // Kill, never wait: this runs on the compositor thread (polkit's
        // CancelAuthentication reaches it through the portal's control fd), and
        // a `Child::wait()` here stalls input and frames on a child that is not
        // immediately waitable. The reap timer drains it off the dispatch path.
        self.kill_prompt_reap_later();
        self.clear_modal_state();
    }

    /// Kill the-prompt and arm the reap timer — never `wait()` on this thread.
    /// `Child::wait()` on the compositor dispatch thread blocks if the child is
    /// not immediately waitable, freezing input and render. The child moves to
    /// `dying_prompts` — out of the active slot, so the next confirm is neither
    /// refused as "already active" nor made to reap it synchronously — and
    /// [`Self::reap_launchers`] drains it 100 ms later (a SIGKILLed child is
    /// waitable almost at once). Shared by the deadline path and
    /// [`Self::cancel_prompt`].
    fn kill_prompt_reap_later(&mut self) {
        if let Some(mut child) = self.prompt_child.take() {
            let _ = child.kill();
            self.dying_prompts.push(child);
        }
        let reap = Timer::from_duration(Duration::from_millis(100));
        if self
            .loop_handle
            .insert_source(reap, |_, _, data| {
                data.state.reap_launchers();
                TimeoutAction::Drop
            })
            .is_err()
        {
            tracing::warn!("could not arm prompt-reap timer; relying on the next reap pass");
        }
    }

    pub fn spawn_shot_ui(&mut self) {
        if self.shutdown_fade_started.is_some() {
            return; // logging out: no launch surface spawns or respawns (review)
        }
        // Coalesce triggers: every spawn fork+execs ON the compositor thread (a peer
        // looping OpenScreenshotUI froze frames and piled up processes between reaps).
        // the-shot is a unique GApplication — a trigger within the window adds nothing
        // the first didn't already deliver.
        if self
            .last_shot_spawn
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.last_shot_spawn = Some(std::time::Instant::now());
        let script = component_script("THESHELL_SHOT", "the-shot/run-shot.sh");
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&script) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            _ => {
                tracing::warn!(?script, "screenshot UI not found/executable; not spawning");
                return;
            }
        }
        let mut command = std::process::Command::new(&script);
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        // A PRIVATE control socket on fd 3: the screenshot methods live only here (not
        // the session bus), so possession of the fd is the capability. A random app
        // never gets it, so it can never reach the captures.
        let control_pair = self.attach_control_fd(&mut command);

        match command.spawn() {
            Ok(child) => {
                self.shot_children.push(child);
                // Serve the control channel on the Core end; the-shot's end (fd 3) is now
                // held by the child, so drop our copy. A transient the-shot (a re-spawn
                // that just activates the resident and exits) closes its end at once and
                // its reader thread ends; the resident's thread lives and serves.
                if let (Some((core_end, child_end)), Some(tx)) =
                    (control_pair, self.dbus_cmd_tx.clone())
                {
                    drop(child_end);
                    // No gone-token: the-shot has no pending confirm to resolve on exit.
                    crate::control::serve(core_end, tx, crate::control::Channel::Screenshot, None);
                }
                let timer = Timer::from_duration(Duration::from_millis(800));
                let _ = self.loop_handle.insert_source(timer, |_, _, data| {
                    data.state.reap_launchers();
                    TimeoutAction::Drop
                });
            }
            Err(e) => tracing::warn!(?script, error = %e, "failed to spawn the screenshot UI"),
        }
    }

    /// Spawn the RESIDENT consent portal / polkit-agent host (the-portal) once at startup.
    /// The Core spawns it so it inherits the private control fd (`Channel::Portal`): it
    /// brokers a portal Screenshot request into a `CONFIRM` (consent) + a `FULL` (capture)
    /// over that fd. No untrusted app can send those verbs. Headless — no Wayland surface —
    /// so it needs no `CORE_WAYLAND_DISPLAY`. Held in `portal_child` (killed on Drop).
    pub fn spawn_portal(&mut self) {
        let script = component_script("THESHELL_PORTAL", "the-portal/run-portal.sh");
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&script) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            _ => {
                tracing::warn!(?script, "the-portal not found/executable; not spawning");
                return;
            }
        }
        let mut command = std::process::Command::new(&script);
        // The polkit agent relays passwords through this process.
        deny_core_dumps(&mut command);
        let Some(control_pair) = self.attach_control_fd(&mut command) else {
            tracing::warn!("control fd unavailable; not spawning the-portal");
            return;
        };
        match command.spawn() {
            Ok(child) => {
                let pid = child.id();
                self.portal_child = Some(child);
                self.portal_guard.note_spawn();
                let (core_end, child_end) = control_pair;
                if let Some(tx) = self.dbus_cmd_tx.clone() {
                    drop(child_end);
                    crate::control::serve(core_end, tx, crate::control::Channel::Portal, None);
                }
                // Watch for its exit so a crash is observed promptly (and the
                // crash-loop guard applied); the reap timer when no pidfd is
                // available, see arm_reap_watch.
                if !self.watch_child_exit(pid) {
                    self.arm_reap_watch();
                }
            }
            Err(e) => tracing::warn!(?script, error = %e, "failed to spawn the-portal"),
        }
    }

    /// Rate-gate for captures: at most one per [`SCREENSHOT_MIN_GAP`]. A capture is a
    /// full offscreen render + a blocking read-back on this thread, so an unthrottled
    /// bus peer looping captures would starve input and frames. The floor is far above
    /// any human/UI cadence (the-shot fires one per user action), and a dropped capture
    /// is handled by the-shot's existing file-poll timeout.
    pub fn screenshot_rate_ok(&mut self) -> bool {
        const SCREENSHOT_MIN_GAP: std::time::Duration = std::time::Duration::from_millis(50);
        let now = self.start_time.elapsed();
        if let Some(prev) = self.last_screenshot {
            if now.saturating_sub(prev) < SCREENSHOT_MIN_GAP {
                tracing::debug!("screenshot: rate-limited, dropping request");
                return false;
            }
        }
        self.last_screenshot = Some(now);
        true
    }

    /// Run a screenshot (optionally cropped to a LOGICAL region) through the render
    /// backend hook. The bus validated the name; the path is always inside the
    /// shell's private screenshot dir.
    pub fn take_screenshot(&mut self, region: Option<Rectangle<i32, Logical>>, name: &str) {
        self.take_screenshot_on(region, name, None)
    }

    /// As [`Self::take_screenshot`], but `output` names the screen to capture. A
    /// whole-screen capture had no way to say WHICH screen, so it always fell to the
    /// one under the pointer — and the screenshot tool grabs the pointer, so any other
    /// monitor was simply unreachable (report: "it can't do screens other than the
    /// main one").
    pub fn take_screenshot_on(
        &mut self,
        region: Option<Rectangle<i32, Logical>>,
        name: &str,
        output: Option<&str>,
    ) {
        match (crate::screenshot::path_for(name), self.screenshot_hook.clone()) {
            (Some(path), Some(hook)) => hook(self, region, &path, output),
            (None, _) => tracing::warn!("Screenshot: XDG_RUNTIME_DIR unset"),
            (_, None) => tracing::warn!("Screenshot: no render backend hook (TTY/tests)"),
        }
    }

    /// `Core1.ScreenshotWindow`: crop to the window's current geometry. Only windows
    /// on the ACTIVE workspace are on screen to capture; stashed ones are rejected
    /// with a log (the caller sees no file appear — the documented failure mode).
    pub fn screenshot_window(&mut self, id: u32, name: &str) {
        let Some(window) = self
            .space
            .elements()
            .find(|w| crate::layout::window_state(w).is_some_and(|s| s.id as u32 == id))
            .cloned()
        else {
            tracing::warn!(id, "ScreenshotWindow: not a visible window on the active workspace");
            return;
        };
        let Some(loc) = self.space.element_location(&window) else {
            return;
        };
        let geo = Rectangle::new(loc, window.geometry().size);
        self.take_screenshot(Some(geo), name);
    }

    /// Turn "damage exists" into "exactly one upcoming [`WinitEvent::Redraw`]".
    ///
    /// Called from every on-screen damage source (client commit, resize, the
    /// move/resize grabs, workspace switch, layer (un)map). Idempotent: if a
    /// redraw is already armed it returns; otherwise it arms a one-shot ~60 Hz
    /// [`Timer`] that asks the nested winit window to redraw once. When nothing is
    /// queued the backend idles (this is what kills the old busy-loop). A no-op
    /// before the winit backend is up (probe/tests).
    /// Begin the session-exit fade (idempotent). The scene fades to black over
    /// [`Self::SHUTDOWN_FADE`]; completion (checked in the render path via
    /// [`Self::shutdown_fade_alpha`]) stops the loop; the duration comes from
    /// `self.shutdown_fade()` (shorter under reduced animations). A safety
    /// timer also stops it ~2× later, so a session with no repainting output
    /// still exits.
    pub fn start_shutdown_fade(&mut self) {
        // A pulse mid-flight would scale the black fade too and leave the clear
        // colour showing around it on the last frame (review).
        self.hotplug_pulse_started = None;
        if self.shutdown_fade_started.is_some() {
            return;
        }
        self.shutdown_fade_started = Some(self.start_time.elapsed());
        // The apps go FIRST, while the display they are connected to still exists:
        // `systemctl --user stop app.slice` SIGTERMs every client (and the shell's
        // own components) so they exit cleanly under the fade. Left running, they
        // crashed on the dead socket after logout, and systemd-coredump chewed
        // their multi-GB cores right as the NEXT session logged in (report:
        // "visuals hung a couple of seconds after startup"). Off-thread — the
        // compositor keeps compositing meanwhile — and time-bounded twice over:
        // `timeout 8` on the stop, and finish_shutdown's own deadline. The flag is
        // set on EVERY path out of the thread, so the exit is never held forever.
        // Same explicit opt-in as `launch_into_app_slice` — exactly "1" — AND the
        // TTY backend. The env alone is not enough: the session script exports it
        // session-wide, so a NESTED dev compositor launched from a terminal inside
        // the managed session inherits it, and quitting that nested instance would
        // stop the real desktop's apps (review). The backend cannot be inherited:
        // only the managed session runs on udev; nested is winit, and never tears
        // anything down. One user running two desktops concurrently still shares
        // app.slice; a Workspace-owned slice would isolate that, later.
        if self.udev.is_some()
            && std::env::var("THESHELL_APP_SLICE").ok().as_deref() == Some("1")
        {
            let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            self.apps_teardown = Some(done.clone());
            // The resident launch surfaces die NOW, not in Drop: the pre-warmed
            // launcher, grid and shot are our own children (session.slice), so the
            // app teardown does not touch them, and a queued Enter or click could
            // mint a fresh app scope after the final enumeration (review). No
            // launch surface, no late launches; Drop reaps the zombies.
            for child in self
                .launcher_children
                .iter_mut()
                .chain(self.grid_children.iter_mut())
                .chain(self.shot_children.iter_mut())
            {
                let _ = child.kill();
            }
            // The slice's active MEMBERS — its .service and .scope units — never the
            // slice itself: `dbus.socket` and `pipewire.socket` default into
            // app.slice too, and stopping the slice pulls the session BUS and audio
            // down (RequiredBy propagation into their session.slice services) in the
            // same transaction that SIGTERMs the apps — recreating the unclean
            // deaths this exists to stop (review). Active members are exactly the
            // slice's cgroup children (a socket unit holds no cgroup; systemctl has
            // no slice filter for list-units), and a plain `stop` does not trigger
            // Restart= the way `kill` would.
            // RECURSIVE: D-Bus-activated apps live in generated child slices
            // (app-…Nautilus.slice/dbus-….service), which a flat listing missed
            // (review). -prune stops at each matched unit so a unit's own
            // sub-cgroups (delegated trees) are never mistaken for units.
            const STOP_APPS: &str = r#"d=/sys/fs/cgroup/user.slice/user-$(id -u).slice/user@$(id -u).service/app.slice
[ -d "$d" ] || exit 3
list() { find "$d" -mindepth 1 -type d \( -name '*.service' -o -name '*.scope' \) -prune -printf '%f\n' 2>/dev/null | grep -E '\.scope$|^app-.*\.service$|^dbus-:.*\.service$|^workspace-(bar|wallpaper|notifications)\.service$|^xdg-desktop-portal.*\.service$' || true; }
units=$(list); [ -z "$units" ] && exit 0
timeout 8 systemctl --user stop -- $units
units=$(list); [ -z "$units" ] && exit 0
timeout 2 systemctl --user stop -- $units
rest=$(list); [ -z "$rest" ] && exit 0
systemctl --user stop --no-block -- $rest 2>/dev/null || true
systemctl --user kill --signal=SIGKILL -- $rest 2>/dev/null || true
exit 0"#;
            // Members are SELECTED, not everything: every .scope (interactive
            // launches, Flatpak's app-*.scope — the coredump sources), bus-activated
            // every app-*.service — the XDG prefix that MARKS a unit as a desktop
            // application, covering autostarts (an autostarted browser is the
            // original multi-GB coredump source) and static DBus-activated apps
            // like Ghostty's — dbus-:*.service units, the shell's own three
            // components, and the portal frontend/backends (display clients). The
            // stop runs twice — 8 s then 2 s, so with the fallback it always fits
            // inside the outer 12 s: three 8 s passes let a single hung client eat
            // the whole budget and the SIGKILL fallback never ran (review). The
            // second pass catches activations that raced the first snapshot. NAMED user services are spared: this user lingers,
            // and a lingering daemon is supposed to outlive logout — stopping it
            // here would be a permanent stop, the opposite of what linger asks
            // (review). The script: stop the selection; whatever survives the 8 s
            // grace — a
            // client ignoring SIGTERM, a launch that raced the snapshot — gets
            // SIGKILL while the display still exists. SIGKILL never dumps core,
            // which is the point: a hard kill under our control beats a segfault
            // and a multi-GB coredump after logout (review). Exit 3 = no cgroup
            // v2 dir where expected: logged, logout proceeds without teardown.
            let spawned = std::thread::Builder::new()
                .name("logout-app-teardown".into())
                .spawn(move || {
                    let status = std::process::Command::new("timeout")
                        .args(["12", "sh", "-c", STOP_APPS])
                        .status();
                    match status {
                        Ok(st) if st.success() => tracing::info!("logout: app.slice members stopped"),
                        Ok(st) if st.code() == Some(3) => {
                            tracing::warn!("logout: no app.slice cgroup dir (cgroup v1/odd mount?); apps not torn down")
                        }
                        Ok(st) => tracing::warn!(status = ?st, "logout: app teardown did not finish cleanly"),
                        Err(e) => tracing::warn!(error = %e, "logout: could not run the app teardown"),
                    }
                    done.store(true, std::sync::atomic::Ordering::Release);
                });
            if let Err(e) = spawned {
                // No thread, no teardown — logout must degrade, never crash
                // (std::thread::spawn would panic here). The flag is set so
                // finish_shutdown does not wait on nothing.
                tracing::warn!(error = %e, "logout: could not spawn the app teardown thread");
                if let Some(done) = &self.apps_teardown {
                    done.store(true, std::sync::atomic::Ordering::Release);
                }
            }
        }
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(
            self.shutdown_fade() * 2,
        );
        if let Err(e) = self.loop_handle.insert_source(timer, |_, _, data| {
            data.state.finish_shutdown();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        }) {
            // No safety timer: exit immediately rather than risk hanging the logout.
            tracing::warn!(error = %e, "shutdown fade: no safety timer; exiting now");
            self.finish_shutdown();
            return;
        }
        self.queue_redraw();
    }

    const SHUTDOWN_FADE: std::time::Duration = std::time::Duration::from_millis(320);
    const SPLASH_FADE: std::time::Duration = std::time::Duration::from_millis(420);
    const SPLASH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    /// The exit-fade duration under the current animation policy: very short
    /// (but still a visible confirmation) when animations are reduced.
    fn shutdown_fade(&self) -> std::time::Duration {
        if self.reduced_animations {
            std::time::Duration::from_millis(100)
        } else {
            Self::SHUTDOWN_FADE
        }
    }

    fn splash_fade(&self) -> std::time::Duration {
        if self.reduced_animations {
            std::time::Duration::from_millis(120)
        } else {
            Self::SPLASH_FADE
        }
    }

    /// Re-read `config.json`'s `input` section and push it at the hardware:
    /// every libinput device we own, plus the seat keyboard's repeat info.
    /// Driven by `Core1.ReloadInput` right after the settings app writes the
    /// file, so a slider drag moves the real pointer.
    ///
    /// Best-effort by design — a device that rejects a setting keeps its old
    /// one and the rest still apply. Input tuning must never take the session
    /// down with it.
    pub fn apply_input_config(&mut self) {
        // No usable answer (unreadable file, half-written JSON, malformed
        // section) means change NOTHING — not "apply the defaults". A reload
        // that races another writer must never yank the user's settings back.
        let Some(cfg) = crate::inputcfg::read() else {
            tracing::warn!("input: config unusable; leaving the current input settings in place");
            return;
        };
        // Cache BEFORE applying: everything downstream (hot-plug, state
        // publishing) reads this, never the file.
        self.input_cfg = cfg;
        let cfg = self.input_cfg.clone();
        for device in &mut self.input_devices {
            crate::inputcfg::apply_to_device(device, &cfg);
        }
        if let Some(kbd) = self.seat.get_keyboard() {
            // NOTE the flipped argument order vs add_keyboard: (rate, delay).
            kbd.change_repeat_info(cfg.keyboard.repeat_rate, cfg.keyboard.repeat_delay);
        }
        self.publish_input_state();
        tracing::info!(
            devices = self.input_devices.len(),
            repeat_delay = cfg.keyboard.repeat_delay,
            repeat_rate = cfg.keyboard.repeat_rate,
            "input: re-applied the config.json input section"
        );
    }

    /// Read the effective settings back off the hardware and publish them for
    /// `Core1.GetInputState`. The settings app renders its switches from this,
    /// so it never has to invent a "libinput default" that differs per device.
    pub fn publish_input_state(&self) {
        // The CACHED repeat info, which is what is actually in force on the
        // seat — re-reading the file here would report values that were never
        // applied (and do file I/O on a hot-plug path).
        let state =
            crate::inputcfg::state_of_devices(&self.input_devices, &self.input_cfg);
        let json = serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string());
        self.shared.set_input_state_json(json);
    }

    /// A libinput device appeared (TTY backend): configure it before its first
    /// event and remember it for later reloads.
    pub fn input_device_added(&mut self, mut device: smithay::reexports::input::Device) {
        let cfg = self.input_cfg.clone();
        crate::inputcfg::apply_to_device(&mut device, &cfg);
        let id = smithay::backend::input::Device::id(&device);
        if crate::inputcfg::is_touchpad(&device) {
            self.touchpad_ids.insert(id);
        } else {
            self.touchpad_ids.remove(&id);
        }
        // Replug of a device we already track (libinput can re-add after a
        // suspend/VT cycle): replace rather than accumulate duplicates.
        if let Some(slot) = self.input_devices.iter_mut().find(|d| **d == device) {
            *slot = device;
        } else {
            self.input_devices.push(device);
        }
        self.publish_input_state();
    }

    /// A libinput device went away: stop holding a reference to it.
    pub fn input_device_removed(&mut self, device: &smithay::reexports::input::Device) {
        self.input_devices.retain(|d| d != device);
        self.touchpad_ids
            .remove(&smithay::backend::input::Device::id(device));
        // A release we were waiting to swallow will never come from a device that
        // is gone; a stale entry would swallow a real click of that code later.
        let gone = smithay::backend::input::Device::id(device);
        self.swallowed_buttons.retain(|(dev, _)| *dev != gone);
        self.frozen_keys.retain(|(dev, _)| *dev != gone);
        self.scroll_v120_carry.retain(|(dev, _), _| *dev != gone);
        self.publish_input_state();
    }

    /// Ring the system bell: play the user's alert sound (`shell.alertSound`
    /// in config.json — same contract as the notification daemon; 'none'
    /// silences). Rate-limited so holding backspace can't stack players;
    /// fire-and-forget via paplay, silence on any failure — a bell must never
    /// cost the compositor anything.
    pub fn ring_bell(&mut self) {
        use std::sync::{mpsc, Mutex, OnceLock};
        use std::time::Duration;
        let now = self.start_time.elapsed();
        if now.saturating_sub(self.last_bell.get()) < Duration::from_millis(300) {
            return;
        }
        self.last_bell.set(now);
        // Config-chosen sound, cached until the config changes (or for 2s while
        // the config watch polls) so a bell does no file I/O on the compositor
        // thread per ring. THREE states matter: an
        // explicit "none" is SILENCE (not the default!), a configured file
        // plays, and unset/missing falls back to GNOME's click.
        /// The file the setting named. The inner Option is meaningful on its
        /// own: `None` is an explicit "silence", not "unread".
        static SOUND: Mutex<Option<crate::cfgwatch::Cached<Option<String>>>> = Mutex::new(None);
        let file = {
            let mut guard = SOUND.lock().unwrap_or_else(|e| e.into_inner());
            crate::cfgwatch::cached(&mut guard, |doc| {
                (|| match doc?.get("shell")?.get("alertSound")?.as_str()? {
                    "none" => Some(None), // explicit silence
                    p if std::path::Path::new(p).exists() => Some(Some(p.to_string())),
                    _ => None, // configured but missing → default below
                })()
                .unwrap_or_else(|| {
                    let d = "/usr/share/sounds/gnome/default/alerts/click.ogg";
                    Some(d.to_string()).filter(|p| std::path::Path::new(p).exists())
                })
            })
        };
        // This read happens outside a reload, so a failure here needs its own
        // retry, or the cache keeps the value from before until the next change.
        crate::cfgwatch::retry_failed_read(&self.loop_handle);
        let Some(file) = file else { return };
        // ONE long-lived reaper (not a thread per ring). The compositor thread
        // only does a non-blocking send — NEVER a wait()/kill() (those can stall
        // event dispatch). All process lifecycle lives in the reaper thread,
        // which enforces the real bound: a hung paplay (no audio socket → its
        // connect blocks forever) can't accumulate processes because the reaper
        // kills any child past a 5s deadline AND caps the live set, killing the
        // oldest beyond the cap. (Pre-release resilience audit.)
        static REAPER: OnceLock<mpsc::Sender<std::process::Child>> = OnceLock::new();
        let tx = REAPER.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<std::process::Child>();
            std::thread::spawn(move || {
                use std::time::{Duration, Instant};
                const MAX_LIVE: usize = 16; // hard cap on concurrent paplay children
                let mut live: Vec<(std::process::Child, Instant)> = Vec::new();
                loop {
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(child) => live.push((child, Instant::now())),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    // Reap the finished; kill anything past the play deadline.
                    live.retain_mut(|(child, started)| match child.try_wait() {
                        Ok(Some(_)) => false,
                        Ok(None) => {
                            if started.elapsed() > Duration::from_secs(5) {
                                let _ = child.kill();
                                let _ = child.wait();
                                false
                            } else {
                                true
                            }
                        }
                        Err(_) => false,
                    });
                    // Over the cap (sustained bell + hung audio): kill oldest
                    // first until back under it.
                    while live.len() > MAX_LIVE {
                        let (mut child, _) = live.remove(0);
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                }
            });
            tx
        });
        if let Ok(child) = std::process::Command::new("paplay")
            .arg(file)
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            // Non-blocking hand-off; if the reaper thread is gone the child is
            // dropped (std does not reap on drop, but the reaper's absence only
            // happens at shutdown).
            let _ = tx.send(child);
        }
    }

    pub(crate) fn finish_shutdown(&mut self) {
        if self.shutdown_requested {
            return;
        }
        // The last black frame may already be on screen, but the apps are still
        // being told to leave (start_shutdown_fade). Hold the exit until the
        // teardown thread reports — it always does; its stop is time-bounded —
        // re-checking on a short timer, since no more frames are coming to
        // re-enter here from the render path. The hard deadline caps everything:
        // logout is delayed by seconds at most, never hung.
        let pending = self
            .apps_teardown
            .as_ref()
            .is_some_and(|done| !done.load(std::sync::atomic::Ordering::Acquire));
        let overdue = self.shutdown_fade_started.is_some_and(|since| {
            // Past the teardown thread's own 12 s outer bound, with a margin.
            self.start_time.elapsed().saturating_sub(since) > std::time::Duration::from_secs(15)
        });
        if pending && !overdue {
            // ONE retry timer at a time: clients keep producing damage while they
            // are being told to leave, so every post-fade render calls back in
            // here — a timer per call multiplied into concurrent chains for the
            // whole teardown (review).
            if self.shutdown_retry_armed {
                return;
            }
            let timer = smithay::reexports::calloop::timer::Timer::from_duration(
                std::time::Duration::from_millis(200),
            );
            if self
                .loop_handle
                .insert_source(timer, |_, _, data| {
                    data.state.shutdown_retry_armed = false;
                    data.state.finish_shutdown();
                    smithay::reexports::calloop::timer::TimeoutAction::Drop
                })
                .is_ok()
            {
                self.shutdown_retry_armed = true;
                return; // re-checked in 200ms; the loop keeps running meanwhile
            }
            // No timer to wait on — exit now rather than risk hanging the logout.
        }
        self.shutdown_requested = true;
        self.loop_signal.stop();
    }

    /// Give up: end the event loop with a failure `run()` reports as an `Err`. Use only
    /// where continuing would leave the user with a session they can neither see nor
    /// escape — a restart by the supervisor is strictly better than sitting there. The
    /// FIRST reason wins, so the original cause survives any later cascade.
    pub(crate) fn fail_fatally(&mut self, reason: impl Into<String>) {
        // A logout already in flight WINS. Outputs legitimately go away during the exit
        // fade, and turning that into a non-zero exit would make the supervisor relaunch
        // the compositor the user just asked to close.
        if self.shutdown_requested || self.shutdown_fade_started.is_some() {
            return;
        }
        if self.fatal.is_none() {
            self.fatal = Some(reason.into());
            self.loop_signal.stop();
        }
    }

    /// The current exit-fade alpha (0..1), or `None` when no fade is running.
    /// Reaching 1.0 finishes the shutdown (the last black frame is on screen).
    /// Begin (or, mid-pulse, re-open) the hotplug pulse. A second change while one
    /// is running — an unplug followed by the replug — lands at the start of the
    /// hold rather than snapping back to full size and zooming out again.
    pub fn start_hotplug_pulse(&mut self) {
        // The same switch that quiets the drop pill and the bar's slides.
        if self.reduced_animations {
            return;
        }
        let now = self.start_time.elapsed();
        self.hotplug_pulse_started = match self.hotplug_pulse_started {
            Some(started) if pulse_scale_at(now.saturating_sub(started)).is_some() => {
                Some(now.saturating_sub(hotplug_pulse::OUT))
            }
            _ => Some(now),
        };
        self.queue_redraw();
    }
    /// The scale every screen's frame is drawn at right now, `None` when no pulse
    /// is running (the common case: no wrapper, no cost).
    pub fn hotplug_pulse_scale(&self) -> Option<f64> {
        let started = self.hotplug_pulse_started?;
        pulse_scale_at(self.start_time.elapsed().saturating_sub(started))
    }
    /// True while the pulse still needs frames (drives the bounded keep-painting
    /// burst, like the overview zoom and the shutdown fade).
    pub fn hotplug_pulse_active(&self) -> bool {
        self.hotplug_pulse_scale().is_some()
    }
    pub fn shutdown_fade_alpha(&mut self) -> Option<f32> {
        let started = self.shutdown_fade_started?;
        let t = (self.start_time.elapsed().saturating_sub(started)).as_secs_f32()
            / self.shutdown_fade().as_secs_f32();
        if t >= 1.0 {
            self.finish_shutdown();
            return Some(1.0);
        }
        Some(t * t) // ease-in: slow start, decisive finish
    }

    const SPLASH_MAX_ALPHA: f32 = 0.85;

    fn boot_splash_fade_in_alpha(&self) -> f32 {
        Self::SPLASH_MAX_ALPHA * (self.start_time.elapsed().as_secs_f32() / 0.3).min(1.0)
    }

    /// Dismiss the boot splash (first layer surface arrived — the desktop is
    /// assembling); begins its fade-out FROM the alpha the fade-in reached, so
    /// a fast startup doesn't flash brighter before fading. Idempotent.
    pub fn dismiss_boot_splash(&mut self) {
        if self.boot_splash_dismissed.is_none() {
            self.boot_splash_dismissed =
                Some((self.start_time.elapsed(), self.boot_splash_fade_in_alpha()));
            self.queue_redraw();
        }
    }

    /// The splash wordmark's current alpha, `None` once fully faded out.
    /// The timeout backstop is a real timer (armed in `new()`) — this method
    /// only runs while rendering, and an idle session with a failed
    /// bar/wallpaper would otherwise never re-evaluate it.
    pub fn boot_splash_alpha(&mut self) -> Option<f32> {
        let now = self.start_time.elapsed();
        match self.boot_splash_dismissed {
            // Quick fade-in (300ms) then steady.
            None => Some(self.boot_splash_fade_in_alpha()),
            Some((at, from)) => {
                let t = now.saturating_sub(at).as_secs_f32() / self.splash_fade().as_secs_f32();
                if t >= 1.0 {
                    None
                } else {
                    Some(from * (1.0 - t) * (1.0 - t)) // ease-out fade
                }
            }
        }
    }

    /// Whether a splash/exit animation needs continued repaints.
    pub fn session_anim_active(&self) -> bool {
        // Only while the fade is actually progressing — once complete the loop
        // is stopping and extra queued frames are waste.
        if let Some(started) = self.shutdown_fade_started {
            return self.start_time.elapsed().saturating_sub(started) < self.shutdown_fade();
        }
        match self.boot_splash_dismissed {
            // Fade-in phase.
            None => self.start_time.elapsed().as_secs_f32() < 0.35,
            Some((at, _)) => self.start_time.elapsed().saturating_sub(at) < self.splash_fade(),
        }
    }


    /// While the perf HUD is on, a 500 ms repeating redraw keeps it LIVE — an
    /// idle (demand-rendered) session would otherwise freeze the numbers at
    /// their last value. Self-terminating: the timer drops itself the moment
    /// the HUD is switched off. No-op if already armed.
    pub fn arm_hud_timer(&mut self) {
        if !self.perf.hud || self.perf.hud_timer_armed {
            return;
        }
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(
            std::time::Duration::from_millis(500),
        );
        match self.loop_handle.insert_source(timer, |_, _, data| {
            if !data.state.perf.hud {
                data.state.perf.hud_timer_armed = false;
                return smithay::reexports::calloop::timer::TimeoutAction::Drop;
            }
            data.state.queue_redraw();
            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(
                std::time::Duration::from_millis(500),
            )
        }) {
            Ok(_) => self.perf.hud_timer_armed = true,
            Err(e) => tracing::warn!(error = ?e, "perf: HUD refresh timer failed to arm"),
        }
    }

    /// Re-arrange when `layout.gap` or `layout.outputs` change on disk, so a
    /// Settings change lands on an idle desktop too, not only on the next window
    /// or screen event. An inotify watch reports changes (see
    /// [`crate::cfgwatch`]); without one, a two-second poll does.
    pub fn arm_layout_config_watch(&mut self) {
        crate::cfgwatch::start(&self.loop_handle);
        // Record what the gap and modes are now, so the first change after
        // startup is compared against something and re-arranges.
        self.config_file_changed(false);
    }

    /// `config.json` may have changed: re-arrange if the gap or the per-screen
    /// modes did. `observed` is true when a watch saw the file change (as
    /// opposed to a poll tick), and then the next frame picks up the rest of the
    /// config too, such as the window corner radius. A read that failed is
    /// tried again later (see [`crate::cfgwatch::retry_failed_read`]).
    pub fn config_file_changed(&mut self, observed: bool) {
        static SEEN: std::sync::Mutex<Option<SeenLayoutCfg>> = std::sync::Mutex::new(None);
        let cfg = layout_config();
        // Read now as well, so a failed read of any is retried below.
        let windows = crate::scene::windows_config();
        let blur = crate::blur::blur_config();
        let now = (cfg.gap, cfg.output_modes.as_ref().clone());
        let changed = {
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let changed = seen.as_ref().is_some_and(|s| *s != now);
            *seen = Some(now);
            changed
        };
        // Corners and blur show only in the picture: a change of either repaints,
        // also when the poll (not a watch event) found it and nothing else moves.
        let looks_changed = {
            static SEEN_LOOK: std::sync::Mutex<Option<(crate::scene::WindowsCfg, Arc<crate::blur::BlurCfg>)>> =
                std::sync::Mutex::new(None);
            let mut seen = SEEN_LOOK.lock().unwrap_or_else(|e| e.into_inner());
            let look = (windows, blur);
            let changed = seen.as_ref().is_some_and(|s| *s != look);
            *seen = Some(look);
            changed
        };
        if changed {
            tracing::info!("layout: config changed on disk, re-arranging");
            self.arrange_all();
        }
        if changed || looks_changed || observed {
            self.queue_redraw();
        }
        crate::cfgwatch::retry_failed_read(&self.loop_handle);
    }

    /// Push every mapped surface's preferred FRACTIONAL scale (windows by the
    /// output they sit on, layer surfaces by their output). Called after
    /// output (re)configuration so a scale change reaches fractional-scale
    /// clients without a remap; integer-scale clients follow wl_output.
    pub fn update_preferred_scales(&mut self) {
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        for output in &outputs {
            let scale = output.current_scale().fractional_scale();
            let layers: Vec<_> = smithay::desktop::layer_map_for_output(output)
                .layers()
                .map(|l| l.wl_surface().clone())
                .collect();
            for surface in layers {
                set_scale_tree(&surface, scale);
            }
        }
        let windows: Vec<smithay::desktop::Window> = self.space.elements().cloned().collect();
        for w in windows {
            let scale = self.window_scale(&w);
            apply_window_scale(&w, scale);
        }
    }

    /// The fractional scale `window` should render at, 1.0 when it is on no screen.
    ///
    /// Computed from where the Space has the window NOW, not from
    /// `outputs_for_element`, which only catches up at the next `space.refresh()`:
    /// right after a drag or a Rio move it still names the screen the window left.
    /// The screen is the one under the window's centre (as for Windows1's
    /// `output`), else the first it overlaps; mirrors are skipped, they only copy
    /// another screen.
    pub(crate) fn window_scale(&self, window: &smithay::desktop::Window) -> f64 {
        let Some(loc) = self.space.element_location(window) else {
            return 1.0;
        };
        let size = window.geometry().size;
        let rect = Rectangle::new(loc, size);
        let centre = loc + Point::<i32, Logical>::from((size.w / 2, size.h / 2));
        let shown = |o: &&Output| !self.displays.mirrors.contains_key(&o.name());
        let geo = |o: &Output| self.space.output_geometry(o);
        self.space
            .outputs()
            .filter(shown)
            .find(|o| geo(o).is_some_and(|g| g.contains(centre)))
            .or_else(|| {
                self.space
                    .outputs()
                    .filter(shown)
                    .find(|o| geo(o).is_some_and(|g| g.overlaps(rect)))
            })
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or(1.0)
    }

    /// The fractional scale a new surface should start at: its window's (by the
    /// same rule as [`Self::window_scale`], so the per-commit check that skips
    /// unchanged scales agrees with it), else its layer surface's output, else
    /// the first screen. Subsurface parents and xdg popup parents lead to the
    /// window. A surface with no role yet gets the first screen's scale and is
    /// seeded again when it becomes a popup or a subsurface.
    pub(crate) fn surface_scale(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> f64 {
        use smithay::wayland::compositor::get_parent;
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if let Some(parent) = self
            .popups
            .find_popup(&root)
            .and_then(|p| smithay::desktop::find_popup_root_surface(&p).ok())
        {
            root = parent;
        }
        if let Some(w) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
        {
            return self.window_scale(w);
        }
        self.space
            .outputs()
            .find(|o| {
                smithay::desktop::layer_map_for_output(o)
                    .layer_for_surface(&root, smithay::desktop::WindowSurfaceType::ALL)
                    .is_some()
            })
            .or_else(|| self.space.outputs().next())
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or(1.0)
    }

    /// Send a new popup or subsurface (and anything below it) the scale of the
    /// window it belongs to. Clients often create the fractional-scale object
    /// before the role, when the parent is not known yet.
    pub(crate) fn seed_surface_scale(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        set_scale_tree(surface, self.surface_scale(surface));
    }

    /// Re-send one window's preferred scale if the output under it has a different
    /// one than it was last sent. For the commit path: a window dragged onto
    /// another screen gets that screen's scale at once, while the Windows1
    /// snapshot (and the full [`Self::update_preferred_scales`] walk that comes
    /// with it) is rate-limited. Costs an output scan per call and walks the
    /// surface tree only when the scale changed.
    pub fn update_preferred_scale_of(&mut self, window: &smithay::desktop::Window) {
        let scale = self.window_scale(window);
        let sent = window
            .user_data()
            .get::<SentScale>()
            .map(|s| s.0.get());
        if sent != Some(scale) {
            apply_window_scale(window, scale);
        }
    }

    pub fn queue_redraw(&mut self) {
        // Either backend can take a redraw: winit asks its nested window to repaint; the
        // TTY backend renders its DRM surfaces. No backend (bus-probe / tests) → no-op.
        if (self.winit_redraw.is_none() && self.udev.is_none()) || self.redraw_queued {
            return;
        }
        self.redraw_queued = true;

        let timer = Timer::from_duration(FRAME_INTERVAL);
        if let Err(err) = self
            .loop_handle
            .insert_source(timer, move |_deadline, _, data| {
                if let Some(request_redraw) = &data.state.winit_redraw {
                    request_redraw(); // winit's Redraw handler clears redraw_queued
                } else if data.state.udev.is_some() {
                    data.state.redraw_queued = false; // clear so new damage re-arms
                    crate::udev::render(&mut data.state);
                }
                TimeoutAction::Drop // one-shot
            })
        {
            // If the Timer can't be inserted, re-open the gate so a later
            // queue_redraw() retries — otherwise redraw_queued stays stuck true and
            // the compositor would never repaint again.
            tracing::error!(%err, "failed to schedule a redraw");
            self.redraw_queued = false;
        }
    }
}

impl Drop for TheCore {
    /// Reap launchers we spawned so they don't orphan when the Core exits or panics —
    /// Rust's `Child` does NOT kill the process on drop. Belt-and-suspenders with the
    /// supervisor (which also reaps the Core's children): this covers a Core exit that
    /// the supervisor doesn't tear the session down for, e.g. a panic that unwinds out
    /// of the event loop. NOTE: the panic path relies on the default `panic = "unwind"`
    /// — a `panic = "abort"` profile would skip Drop (the supervisor still reaps then).
    fn drop(&mut self) {
        if let Some(child) = &mut self.prompt_child {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(child) = &mut self.portal_child {
            let _ = child.kill();
            let _ = child.wait();
        }
        for child in self.shot_children.iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for child in &mut self.launcher_children {
            let _ = child.kill(); // SIGKILL — we're shutting down
            let _ = child.wait(); // reap the zombie
        }
        for child in &mut self.grid_children {
            let _ = child.kill();
            let _ = child.wait();
        }
        for child in &mut self.placeholder_children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// One frame at ~60 Hz. The redraw [`Timer`] coalesces all damage accrued within
/// a frame into a single [`WinitEvent::Redraw`](crate::winit).
const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

/// Map-hygiene age for pending VT-chord entries. This NEVER gates release
/// swallowing (a held key owns its entry for as long as it takes); it only
/// bounds the map against entries whose key never speaks again, and only
/// once the map exceeds any plausible live set (see input.rs).
pub const VT_PENDING_TTL: Duration = Duration::from_secs(60);

/// Whether a DRM driver is a virtual or software one (a VM's display adapter,
/// or the firmware framebuffer).
pub fn is_virtual_driver(driver: &str) -> bool {
    matches!(
        driver,
        "vmwgfx" | "virtio_gpu" | "virtio-gpu" | "vboxvideo" | "bochs-drm" | "bochs" | "cirrus" | "qxl" | "hyperv_drm" | "simpledrm"
    )
}

/// Per-client data. Smithay requires the compositor's per-client state to be
/// reachable via [`ClientData`].
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// May this client bind `zwlr_screencopy_v1`? Decided ONCE, from the connecting
    /// socket's peer credentials, before the client has sent a single request — so the
    /// answer cannot be influenced by anything the client does later. See
    /// [`crate::authz::peer_is_screencast_portal`].
    pub screencast_allowed: bool,
    /// May this client see `zwlr_layer_shell_v1`? False for Flatpak and Snap apps: a
    /// layer surface can cover the shell, look like the-prompt, take the keyboard and
    /// with it the clipboard. Decided once at accept time, like `screencast_allowed`.
    /// See [`crate::authz::peer_sandbox`].
    pub layer_shell_allowed: bool,
}

impl ClientState {
    /// Build the per-client state for a freshly accepted connection, resolving the
    /// screencast and layer-shell permissions from the socket's peer credentials while
    /// they are still unambiguous (the peer is alive and has done nothing yet).
    fn for_stream(stream: &std::os::unix::net::UnixStream) -> Self {
        use std::os::fd::AsFd;
        let screencast_allowed = crate::authz::peer_is_screencast_portal(stream.as_fd());
        let sandbox = crate::authz::peer_sandbox(stream.as_fd());
        if let Some(sandbox) = sandbox {
            tracing::info!(?sandbox, "layer-shell hidden from a sandboxed wayland client");
        }
        Self {
            compositor_state: CompositorClientState::default(),
            screencast_allowed,
            layer_shell_allowed: sandbox.is_none(),
        }
    }
}

/// The `zwlr_layer_shell_v1` global filter: only clients whose accept-time check found
/// no sandbox see it. A client with no state at all is refused, as for screencopy.
pub(crate) fn layer_shell_visible(client: &smithay::reexports::wayland_server::Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(|d| d.layer_shell_allowed)
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, reason: DisconnectReason) {
        // Log WHY a client died — a protocol error kills the connection silently
        // otherwise (the client just prints "Lost connection to Wayland compositor",
        // which told us nothing when the launcher/grid kept dying on TTY).
        match reason {
            DisconnectReason::ProtocolError(err) => {
                tracing::warn!(
                    object = %err.object_id,
                    interface = %err.object_interface,
                    code = err.code,
                    message = %err.message,
                    "wayland client killed by protocol error"
                );
            }
            DisconnectReason::ConnectionClosed => {
                tracing::debug!("wayland client disconnected (closed)");
            }
        }
    }
}

/// Does a cancel from `owner` belong to the pending prompt request? Only when the
/// pending reply channel is the very channel `owner` points at. A dropped owner (its
/// request was already answered) matches nothing.
fn cancel_owns_pending(
    pending: Option<&async_channel::Sender<String>>,
    owner: &async_channel::WeakSender<String>,
) -> bool {
    match (pending, owner.upgrade()) {
        (Some(pending), Some(owner)) => pending.same_channel(&owner),
        _ => false,
    }
}

/// The public prefix of every modal namespace token.
const MODAL_NS_PREFIX: &str = "theshell-prompt-";

/// A layer namespace as it may appear in the log. The modal's namespace is a secret
/// (see [`modal_namespace_token`]) and logs are readable by more than the prompt, so
/// anything with the modal prefix keeps only the prefix.
pub(crate) fn loggable_namespace(ns: &str) -> &str {
    if ns.starts_with(MODAL_NS_PREFIX) {
        "theshell-prompt-<redacted>"
    } else {
        ns
    }
}

/// Stop `command`'s child from ever writing a core dump. the-prompt and the-portal carry
/// polkit passwords as JS strings that nothing can zero, so a crash under systemd-coredump
/// (or a plain `core` file pattern) would put the password on disk. The child gets
/// RLIMIT_CORE 0 for both the soft and the hard limit, so it cannot raise it again;
/// systemd-coredump honors the limit and stores no core. Only these two components get it.
/// setrlimit is a single syscall with no allocation or locking, so it is safe in pre_exec.
fn deny_core_dumps(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(|| {
            let none = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::setrlimit(libc::RLIMIT_CORE, &none) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// A per-spawn, unguessable namespace for the-prompt's modal layer surface. The security
/// of the modal role rests on this being secret: 128 bits from getrandom(2), hex-encoded
/// onto a `theshell-prompt-` prefix (kept for log/debug legibility). A local attacker who
/// can't read the private control fd can't learn it, so can't squat a colliding surface.
///
/// Fails closed: when the kernel can't supply randomness this returns the error and the
/// caller spawns no prompt. There is no fallback, because any fallback is guessable.
/// `GRND_NONBLOCK` keeps the compositor thread from stalling on an RNG that is not yet
/// seeded at early boot; that case is an error like any other.
fn modal_namespace_token() -> std::io::Result<String> {
    let mut buf = [0u8; 16];
    let mut filled = 0;
    while filled < buf.len() {
        // SAFETY: the pointer and length describe the unfilled tail of `buf`, which
        // stays alive and writable for the whole call.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_getrandom,
                buf[filled..].as_mut_ptr(),
                buf.len() - filled,
                libc::GRND_NONBLOCK,
            )
        };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(std::io::Error::other("getrandom returned no bytes"));
        }
        filled += rc as usize;
    }
    Ok(modal_token_from_bytes(&buf))
}

/// The modal namespace for 16 secret bytes: the public prefix, then 32 lowercase hex digits.
fn modal_token_from_bytes(bytes: &[u8; 16]) -> String {
    let mut s = String::from(MODAL_NS_PREFIX);
    for b in bytes {
        s.push(char::from_digit((b >> 4) as u32, 16).unwrap());
        s.push(char::from_digit((b & 0xf) as u32, 16).unwrap());
    }
    s
}

#[cfg(test)]
mod tests {
    use super::{cancel_owns_pending, loggable_namespace, modal_namespace_token, modal_token_from_bytes};

    #[test]
    fn a_cancel_only_reaches_its_own_request() {
        let (bar_reply, _bar_rx) = async_channel::bounded::<String>(1);
        let (auth_reply, _auth_rx) = async_channel::bounded::<String>(1);
        let auth_owner = auth_reply.downgrade();
        // The portal's AUTH is the pending prompt: its cancel applies.
        assert!(cancel_owns_pending(Some(&auth_reply), &auth_owner));
        // The bar's confirm is pending: the portal's cancel must not touch it.
        assert!(!cancel_owns_pending(Some(&bar_reply), &auth_owner));
        // The AUTH was refused and answered (its sender dropped): nothing matches,
        // not even when nothing else is pending.
        drop(auth_reply);
        assert!(!cancel_owns_pending(Some(&bar_reply), &auth_owner));
        assert!(!cancel_owns_pending(None, &auth_owner));
    }

    #[test]
    fn the_modal_namespace_never_reaches_the_log() {
        let token = modal_namespace_token().expect("kernel randomness");
        assert_eq!(loggable_namespace(&token), "theshell-prompt-<redacted>");
        assert!(!loggable_namespace(&token).contains(&token[16..]));
        assert_eq!(loggable_namespace("theshell-bar"), "theshell-bar");
    }
    use super::RespawnGuard;

    #[test]
    fn deny_core_dumps_zeroes_both_core_limits_in_the_child() {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "ulimit -S -c; ulimit -H -c"]);
        super::deny_core_dumps(&mut command);
        let out = command.output().expect("spawn /bin/sh");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "0\n0\n");
    }

    #[test]
    fn modal_namespace_token_is_unique_and_well_formed() {
        let a = modal_namespace_token().expect("kernel randomness");
        let b = modal_namespace_token().expect("kernel randomness");
        // Prefix kept for log legibility; 16 bytes -> 32 hex chars of secret.
        assert!(a.starts_with("theshell-prompt-"));
        assert_eq!(a.len(), "theshell-prompt-".len() + 32);
        assert!(a["theshell-prompt-".len()..].bytes().all(|c| c.is_ascii_hexdigit()));
        // A bare, whitespace-free token (control.rs `valid_name` must accept it).
        assert!(!a.contains('/') && !a.contains("..") && !a.chars().any(char::is_whitespace));
        // Two draws must differ — a guessable/constant token would defeat the modal role.
        assert_ne!(a, b);
    }

    #[test]
    fn modal_token_format_is_prefix_then_lowercase_hex() {
        let bytes = [
            0x00, 0x01, 0x0f, 0x10, 0x7f, 0x80, 0xab, 0xcd, 0xef, 0xff, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc,
        ];
        assert_eq!(
            modal_token_from_bytes(&bytes),
            "theshell-prompt-00010f107f80abcdefff123456789abc"
        );
    }

    #[test]
    fn layer_shell_is_hidden_from_a_sandboxed_client() {
        use smithay::reexports::wayland_server::Display;
        use std::sync::Arc;
        let display: Display<()> = Display::new().expect("wayland display");
        let mut dh = display.handle();
        let client_with = |dh: &mut smithay::reexports::wayland_server::DisplayHandle, allowed: bool| {
            let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            let data = super::ClientState {
                layer_shell_allowed: allowed,
                ..Default::default()
            };
            (dh.insert_client(ours, Arc::new(data)).unwrap(), _theirs)
        };
        let (native, _n) = client_with(&mut dh, true);
        let (sandboxed, _s) = client_with(&mut dh, false);
        assert!(super::layer_shell_visible(&native));
        assert!(!super::layer_shell_visible(&sandboxed));
    }

    #[test]
    fn respawn_guard_backs_off_then_gives_up() {
        let mut g = RespawnGuard::default();
        assert!(!g.gave_up());
        // First fast crash (spawned seconds ago, dies immediately): a backoff
        // window opens (no instant respawn) but the guard hasn't given up.
        g.note_spawn();
        g.note_exit();
        assert!(g.wait_remaining().is_some());
        assert!(!g.gave_up());
        // Repeated fast crashes escalate until MAX_FAST_CRASHES -> gave up.
        for _ in 1..RespawnGuard::MAX_FAST_CRASHES {
            g.note_spawn();
            g.note_exit();
        }
        assert!(g.gave_up());
    }
}


/// `layout` config section (`config.json`): tile gap + the mode NEW workspaces
/// start in. Cached until [`crate::cfgwatch`] reports a change (or for two
/// seconds while it polls): the compositor must never sync-read a file per
/// layout pass.
#[derive(Clone)]
pub struct LayoutCfg {
    pub gap: i32,
    pub new_workspaces: crate::layout::LayoutKind,
    /// `layout.workspacesOnlyOnPrimary` — switching workspace only changes the PRIMARY
    /// screen; every other monitor keeps its windows, the way GNOME's
    /// `workspaces-only-on-primary` behaves. Off by default: it changes what a
    /// workspace switch does, which should be the user's explicit choice.
    pub workspaces_only_on_primary: bool,
    /// `layout.maximize` — what the maximise button does; see [`MaximizeMode`].
    /// Only ever a workspace of its own on screens that HAVE workspaces: with
    /// `workspaces_only_on_primary` that is the primary alone.
    pub maximize: MaximizeMode,
    /// `layout.outputs`: the layout mode a screen other than the main one uses,
    /// keyed by connector name, with `secondary` standing for every other screen.
    /// See [`crate::layout::mode_for_output`].
    pub output_modes: std::sync::Arc<Vec<(String, crate::layout::LayoutKind)>>,
    /// `layout.workspaceStrip`: where the overview's workspace strip sits and so
    /// which way workspaces slide. `None` = `auto`: follow the bar (a side bar puts
    /// the strip beside it; otherwise on top).
    pub workspace_strip: Option<crate::overview::StripEdge>,
}

/// What maximising a window does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaximizeMode {
    /// Fill the screen's work area where the window is. In a tiled layout with
    /// neighbours this is the tile it already has — the tiling wins.
    InPlace,
    /// A workspace of its own, created on the fly and collapsed when the window is
    /// restored (`layout.maximizeToNewWorkspace: true` in older configs).
    OwnWorkspace,
    /// Own workspace when the window is TILED WITH NEIGHBOURS — where filling the
    /// screen in place would mean un-tiling everyone else — and in place when it
    /// floats or is alone. The default.
    Auto,
}

impl MaximizeMode {
    /// `layout.maximize` ("inPlace" / "ownWorkspace" / "auto"), falling back to the
    /// older boolean `layout.maximizeToNewWorkspace`, then to `Auto`.
    pub fn from_layout(l: &serde_json::Value) -> Self {
        match l.get("maximize").and_then(|m| m.as_str()) {
            Some("inPlace") | Some("in-place") | Some("inplace") => return Self::InPlace,
            Some("ownWorkspace") | Some("own-workspace") | Some("workspace") => {
                return Self::OwnWorkspace
            }
            Some("auto") => return Self::Auto,
            _ => {}
        }
        match l.get("maximizeToNewWorkspace").and_then(|b| b.as_bool()) {
            Some(true) => Self::OwnWorkspace,
            Some(false) => Self::InPlace,
            None => Self::Auto,
        }
    }
}

/// What [`TheCore::config_file_changed`] compares between reads: the gap and the
/// per-screen modes, the two values a change of which re-arranges.
type SeenLayoutCfg = (i32, Vec<(String, crate::layout::LayoutKind)>);

pub fn layout_config() -> LayoutCfg {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<LayoutCfg>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, parse_layout_cfg)
}

/// The `layout` section of a config document; defaults for anything missing.
fn parse_layout_cfg(doc: Option<&serde_json::Value>) -> LayoutCfg {
    (|| {
        let l = doc?.get("layout")?;
        let gap = l.get("gap").and_then(|g| g.as_i64()).map(|g| g.clamp(0, 128) as i32);
        let mode = l
            .get("newWorkspaces")
            .and_then(|m| m.as_str())
            .and_then(crate::layout::LayoutKind::from_mode);
        Some(LayoutCfg {
            gap: gap.unwrap_or(4),
            new_workspaces: mode
                .unwrap_or(crate::layout::LayoutKind::Mixed(crate::layout::tiled::TilingStrategy::Bsp)),
            workspaces_only_on_primary: l
                .get("workspacesOnlyOnPrimary")
                .and_then(|b| b.as_bool())
                .unwrap_or(false),
            maximize: MaximizeMode::from_layout(l),
            output_modes: std::sync::Arc::new(
                l.get("outputs")
                    .and_then(|o| o.as_object())
                    .map(|o| {
                        o.iter()
                            .filter_map(|(name, v)| {
                                let mode = v.as_str()?;
                                let kind = crate::layout::LayoutKind::from_mode(mode);
                                if kind.is_none() {
                                    tracing::warn!(output = %name, mode, "layout.outputs: unknown mode, ignored");
                                }
                                Some((name.clone(), kind?))
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            ),
            workspace_strip: l
                .get("workspaceStrip")
                .and_then(|s| s.as_str())
                .and_then(crate::overview::StripEdge::from_config),
        })
    })()
    .unwrap_or(LayoutCfg {
        gap: 4,
        new_workspaces: crate::layout::LayoutKind::Mixed(crate::layout::tiled::TilingStrategy::Bsp),
        workspaces_only_on_primary: false,
        maximize: MaximizeMode::Auto,
        output_modes: std::sync::Arc::new(Vec::new()),
        workspace_strip: None,
    })
}


/// Send `sig` to child process `pid`. The caller must hold the unreaped
/// [`std::process::Child`] for `pid`, so the pid cannot name another process.
/// Refuses pids that `kill(2)` would read as a process group or "everyone".
fn signal_child(pid: u32, sig: libc::c_int) -> std::io::Result<()> {
    let pid = libc::pid_t::try_from(pid)
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a single process id"))?;
    // SAFETY: plain syscall with no pointers.
    if unsafe { libc::kill(pid, sig) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Resolve a shell component's launch script: an explicit per-component env
/// override wins; else `$THESHELL_ROOT/<rel>` (the installed prefix — the fix
/// for the pre-release audit's "five components vanish on install"); else the
/// in-tree dev path baked at build time.
pub(crate) fn component_script(env_var: &str, rel: &str) -> OsString {
    if let Some(explicit) = std::env::var_os(env_var) {
        if !explicit.is_empty() {
            return explicit;
        }
    }
    if let Some(root) = std::env::var_os("THESHELL_ROOT") {
        if !root.is_empty() {
            let mut p = std::path::PathBuf::from(root);
            p.push(rel);
            return p.into_os_string();
        }
    }
    let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("..");
    p.push(rel);
    p.into_os_string()
}

/// The wayland listening socket handed to us by a parent, if any — supporting
/// two conventions:
///
/// - **systemd socket activation**: `LISTEN_FDS` / `LISTEN_PID` are set and the
///   first listen fd (SD_LISTEN_FDS_START = 3) is our socket. We check
///   `LISTEN_PID` matches our own PID so a leaked value from an ancestor can't
///   trick us into adopting the wrong fd.
/// - **supervisor-passed**: `THESHELL_WAYLAND_FD=<n>` names an inherited fd the
///   supervisor bound and holds open across compositor restarts.
///
/// Returns an owned [`UnixListener`] set non-blocking (the accept loop is
/// level-triggered). `None` when neither convention applies → self-bind.
fn inherited_wayland_listener() -> Option<std::os::unix::net::UnixListener> {
    use std::os::unix::io::FromRawFd;
    use std::os::unix::net::UnixListener;

    let fd: i32 = if let Some(n) = std::env::var_os("THESHELL_WAYLAND_FD") {
        let n = n.to_string_lossy().trim().parse::<i32>().ok()?;
        if n < 3 {
            tracing::warn!(fd = n, "THESHELL_WAYLAND_FD below 3; ignoring");
            return None;
        }
        n
    } else {
        // systemd socket activation. LISTEN_PID must be PRESENT, parseable, and
        // equal to our PID: a leaked LISTEN_FDS from a parent must NOT make us
        // adopt an unrelated inherited descriptor instead of self-binding.
        let count = std::env::var("LISTEN_FDS").ok()?.trim().parse::<i32>().ok()?;
        if count < 1 {
            return None;
        }
        let pid = std::env::var("LISTEN_PID").ok()?.trim().parse::<i32>().ok()?;
        if pid != std::process::id() as i32 {
            tracing::warn!(listen_pid = pid, "LISTEN_PID is not us; ignoring socket activation");
            return None;
        }
        3 // SD_LISTEN_FDS_START
    };

    // Validate the raw fd BEFORE taking ownership: a non-socket (e.g. a readable
    // pipe) or a connected/non-listening socket would let `set_nonblocking`
    // succeed and then spin the level-triggered accept loop forever (every
    // accept() fails while the source keeps firing). Require AF_UNIX + a
    // listening socket; otherwise fall back to self-bind.
    if !fd_is_listening_unix_socket(fd) {
        tracing::warn!(fd, "inherited wayland fd is not a listening AF_UNIX socket; self-binding");
        return None;
    }

    // The activation fd arrives without FD_CLOEXEC (systemd/the supervisor pass
    // it bare). Set it so children we later spawn do NOT inherit the compositor's
    // listening socket (they could accept() clients meant for us, and it would
    // leak into long-lived apps).
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }

    // SAFETY: validated above as an owned, bound AF_UNIX listening socket passed
    // to exactly us; we take sole ownership of it here.
    let listener = unsafe { UnixListener::from_raw_fd(fd) };
    if let Err(e) = listener.set_nonblocking(true) {
        tracing::error!(error = %e, "could not set the inherited wayland socket non-blocking");
        return None;
    }

    // Clear the activation state (as sd_listen_fds(1) does) so children do not
    // re-interpret it and try to adopt the same fd.
    std::env::remove_var("LISTEN_FDS");
    std::env::remove_var("LISTEN_PID");
    std::env::remove_var("LISTEN_FDNAMES");
    std::env::remove_var("THESHELL_WAYLAND_FD");

    Some(listener)
}

/// True iff `fd` is an AF_UNIX socket in the listening state — the exact shape a
/// Wayland listener must have. Guards against adopting a pipe or a connected
/// socket (both of which would busy-loop the level-triggered accept source).
fn fd_is_listening_unix_socket(fd: i32) -> bool {
    unsafe {
        // Must be a socket whose accept-conn flag is set.
        let mut accepting: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        if libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ACCEPTCONN,
            &mut accepting as *mut _ as *mut libc::c_void,
            &mut len,
        ) != 0
            || accepting == 0
        {
            return false;
        }
        // Must be in the AF_UNIX family.
        let mut fam: libc::c_int = 0;
        let mut flen = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        if libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_DOMAIN,
            &mut fam as *mut _ as *mut libc::c_void,
            &mut flen,
        ) != 0
            || fam != libc::AF_UNIX as libc::c_int
        {
            return false;
        }
        true
    }
}

#[cfg(test)]
mod maximize_mode_tests {
    use super::MaximizeMode;
    #[test]
    fn maximize_mode_reads_the_new_key_then_the_old_bool_then_auto() {
        let v = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        let m = |s: &str| MaximizeMode::from_layout(&v(s));
        assert_eq!(m(r#"{"maximize":"inPlace"}"#), MaximizeMode::InPlace);
        let own = MaximizeMode::OwnWorkspace;
        assert_eq!(m(r#"{"maximize":"ownWorkspace"}"#), own);
        assert_eq!(m(r#"{"maximize":"auto"}"#), MaximizeMode::Auto);
        // the new key wins over the old bool
        let both = r#"{"maximize":"inPlace","maximizeToNewWorkspace":true}"#;
        assert_eq!(m(both), MaximizeMode::InPlace);
        // the old bool still means what it meant
        assert_eq!(m(r#"{"maximizeToNewWorkspace":true}"#), own);
        let in_place = MaximizeMode::InPlace;
        assert_eq!(m(r#"{"maximizeToNewWorkspace":false}"#), in_place);
        // nothing said: auto; garbage: auto
        assert_eq!(m(r#"{}"#), MaximizeMode::Auto);
        assert_eq!(m(r#"{"maximize":"sideways"}"#), MaximizeMode::Auto);
    }
}

/// The hotplug pulse: out, hold, in. The hold is long enough for the bar process
/// to notice the new monitor set (a 250 ms debounce), rebuild its bars and slide
/// them in (380 ms) — so the bars arrive while the screens are still small and
/// the zoom back is the reveal.
pub mod hotplug_pulse {
    use std::time::Duration;
    /// Shrinking: 1.0 → [`MIN_SCALE`].
    pub const OUT: Duration = Duration::from_millis(220);
    /// Held small while the bars re-home.
    pub const HOLD: Duration = Duration::from_millis(700);
    /// Growing back: [`MIN_SCALE`] → 1.0.
    pub const IN: Duration = Duration::from_millis(260);
    /// How small the screens get. Visibly a step back, not a flinch.
    pub const MIN_SCALE: f64 = 0.86;
}

/// The frame scale `elapsed` into a pulse: `None` once it is over. Ease-in-out
/// on both slopes so neither end snaps.
pub fn pulse_scale_at(elapsed: std::time::Duration) -> Option<f64> {
    use hotplug_pulse::{HOLD, IN, MIN_SCALE, OUT};
    let ease = |t: f64| {
        if t < 0.5 {
            4.0 * t * t * t
        } else {
            1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
        }
    };
    let e = elapsed.as_secs_f64();
    let (out, hold, inn) = (OUT.as_secs_f64(), HOLD.as_secs_f64(), IN.as_secs_f64());
    if e < out {
        Some(1.0 - (1.0 - MIN_SCALE) * ease(e / out))
    } else if e < out + hold {
        Some(MIN_SCALE)
    } else if e < out + hold + inn {
        Some(MIN_SCALE + (1.0 - MIN_SCALE) * ease((e - out - hold) / inn))
    } else {
        None
    }
}

#[cfg(test)]
mod hotplug_pulse_tests {
    use super::hotplug_pulse::{HOLD, IN, MIN_SCALE, OUT};
    use super::pulse_scale_at;
    use std::time::Duration;

    #[test]
    fn the_pulse_goes_out_holds_and_comes_back() {
        assert_eq!(pulse_scale_at(Duration::ZERO), Some(1.0));
        let mid_out = pulse_scale_at(OUT / 2).unwrap();
        assert!(mid_out < 1.0 && mid_out > MIN_SCALE, "{mid_out}");
        assert_eq!(pulse_scale_at(OUT), Some(MIN_SCALE));
        assert_eq!(pulse_scale_at(OUT + HOLD / 2), Some(MIN_SCALE));
        let mid_in = pulse_scale_at(OUT + HOLD + IN / 2).unwrap();
        assert!(mid_in > MIN_SCALE && mid_in < 1.0, "{mid_in}");
        assert_eq!(pulse_scale_at(OUT + HOLD + IN), None, "over: no wrapper");
    }

    #[test]
    fn the_out_slope_never_grows_and_never_snaps() {
        let mut last = 1.0;
        for ms in 0..=OUT.as_millis() as u64 {
            let s = pulse_scale_at(Duration::from_millis(ms)).unwrap();
            assert!(s <= last + 1e-9, "grew at {ms}ms");
            assert!(last - s < 0.02, "snapped at {ms}ms: {last} -> {s}");
            last = s;
        }
    }

    #[test]
    fn the_hold_outlasts_the_bars_rebuild_and_slide() {
        // the-bar: 250 ms debounce after the monitor set changes, then a 380 ms
        // slide-in. Those must land while the screens are still small.
        assert!(HOLD >= Duration::from_millis(250 + 380));
    }
}

#[cfg(test)]
mod signal_child_tests {
    use super::signal_child;

    #[test]
    fn group_and_broadcast_pids_are_refused() {
        // kill(0, ..) signals our own process group and kill(-1, ..) everyone we
        // may signal; u32::MAX wraps to -1 as a pid_t.
        assert!(signal_child(0, 0).is_err());
        assert!(signal_child(u32::MAX, 0).is_err());
        assert!(signal_child(i32::MAX as u32 + 1, 0).is_err());
    }

    #[test]
    fn signals_reach_our_own_child() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("spawn sleep");
        // Signal 0 checks the pid without delivering anything.
        assert!(signal_child(child.id(), 0).is_ok());
        assert!(signal_child(child.id(), libc::SIGTERM).is_ok());
        let status = child.wait().expect("reap sleep");
        assert!(!status.success());
    }
}

/// The preferred scale last sent to a window's surface tree, so the per-commit
/// check in [`TheCore::update_preferred_scale_of`] can skip the walk.
struct SentScale(std::cell::Cell<f64>);

/// Send `scale` to a window's whole surface tree and remember it.
fn apply_window_scale(window: &smithay::desktop::Window, scale: f64) {
    let Some(surface) = window.toplevel().map(|t| t.wl_surface().clone()) else {
        return;
    };
    set_scale_tree(&surface, scale);
    window
        .user_data()
        .insert_if_missing(|| SentScale(std::cell::Cell::new(scale)));
    if let Some(sent) = window.user_data().get::<SentScale>() {
        sent.0.set(scale);
    }
}

/// Whole TREES, not just the root: subsurfaces and xdg popups carry their own
/// wp_fractional_scale objects. Smithay only sends on an actual change.
fn set_scale_tree(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    scale: f64,
) {
    use smithay::desktop::utils::with_surfaces_surface_tree;
    use smithay::wayland::fractional_scale::with_fractional_scale;
    with_surfaces_surface_tree(surface, |_, states| {
        with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
    });
    for (popup, _) in smithay::desktop::PopupManager::popups_for_surface(surface) {
        with_surfaces_surface_tree(popup.wl_surface(), |_, states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
        });
    }
}
