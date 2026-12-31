//! Compositor state and Wayland listener wiring.
//!
//! This is the smallvil `Smallvil` state, renamed and extended. It owns the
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
    utils::{IsAlive, Logical, Point, Rectangle, Size},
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

/// A GNOME-dash layer surface (a `reveal:overview` bar) — workspace-bar tags these so the Core
/// can gate their visibility on the overview.
pub fn is_dash_namespace(ns: &str) -> bool {
    ns.starts_with("workspace-dash:")
}

/// The whole compositor state, owned on the single calloop thread.
pub struct WorkspaceCore {
    pub start_time: std::time::Instant,
    /// Windows whose move or resize ended, that Chill still has to make room
    /// around. A window is listed once, and each idle takes at most
    /// `MAKE_ROOM_PER_IDLE` of them, so a burst cannot hold up a frame.
    pub(crate) make_room_queue: Vec<(smithay::desktop::Window, crate::layout::Settled)>,
    /// The queue's idle found a move or resize grab alive and left the queue
    /// for the event loop to drain after the grab ends.
    pub(crate) make_room_parked: bool,
    /// Set while the compositor sends a grab its own button release to end it
    /// (a modal taking the seat). A move grab then knows the release is a
    /// cancel, not a drop, and makes no room.
    pub(crate) ending_grab: bool,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,
    pub(crate) lock: crate::session_lock::Lock,
    pub(crate) idle: crate::idle::Idle,
    pub(crate) memory: crate::memory::Monitor,

    /// Desktop helper for the **active** workspace: its windows (and the output)
    /// are mapped onto this plane. Inactive workspaces' windows live in their
    /// [`Workspace::stashed`](crate::layout::Workspace::stashed).
    pub space: Space<Window>,
    pub loop_signal: LoopSignal,

    /// Set true when a client asks the shell to exit (`org.workspacedesktop.Core1.Quit`), then the
    /// event loop is stopped. `run()` surfaces this so the process exits with a distinct code
    /// the supervisor reads as "end the session" rather than "restart the compositor".
    pub shutdown_requested: bool,
    pub(crate) live: crate::live::Live,
    pub(crate) magic: crate::magic::Magic,
    pub(crate) style_fade: crate::stylefade::StyleFade,
    pub(crate) voice: crate::voice::Voice,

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
    /// When the last render pass started, so redraws after an idle gap fire
    /// without waiting a full frame interval while active animations pace to
    /// [`FRAME_INTERVAL`].
    pub(crate) last_redraw_at: Option<std::time::Instant>,
    /// When true, the next udev render pass repaints every active CRTC.
    pub dirty_all: bool,
    /// Output names marked dirty for the next udev render pass when `dirty_all`
    /// is false, so single-screen commits and cursor motion leave idle CRTCs
    /// untouched.
    pub dirty_outputs: std::collections::HashSet<String>,
    /// Set when a grab teardown changed which surface is under the cursor but
    /// couldn't refresh pointer focus itself (doing so inside the grab callback
    /// re-enters the PointerHandle). The input handler refreshes after the current
    /// pointer dispatch returns. See [[smithay-pointer-grab-reentrancy]].
    pub needs_pointer_refresh: bool,
    /// Latest client-requested cursor image (`wl_pointer.set_cursor` / cursor-shape).
    /// Only the udev backend draws it — nested, the host compositor owns the pointer.
    pub cursor_status: smithay::input::pointer::CursorImageStatus,
    /// What an app shows under the pointer while the user drags.
    pub(crate) drag_icon: Option<crate::cursor::DragIcon>,
    /// Drags that started and did not end yet. When an app starts another one,
    /// smithay reports it before the end of the first.
    pub(crate) drags: u32,
    pub(crate) cursors: crate::cursor::CursorCache,
    #[allow(dead_code)] // Kept alive to hold the Wayland protocol global.
    pub cursor_shape_state: smithay::wayland::cursor_shape::CursorShapeManagerState,
    /// Coalesced idle redraw for `SeatHandler::cursor_image` (avoids locking
    /// the pointer mutex while Smithay holds it during pointer motion).
    pub(crate) cursor_redraw_queued: bool,
    /// Directional padding of the previous cursor before a shape/surface change.
    pub(crate) cursor_redraw_pad: Option<(i32, i32, i32, i32)>,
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
    /// Cached DMABUF capture constraints for the nested winit renderer.
    pub winit_capture_dmabuf: Option<crate::imagecopy::DmabufConstraints>,
    /// Live drag-to-tile preview: the drop zone + the rect to highlight, set by
    /// [`DragTileGrab`](crate::grabs::DragTileGrab) on each motion and cleared on
    /// release. Rendered as a translucent pill over the scene.
    pub drag_preview: Option<(DropZone, Rectangle<i32, Logical>)>,
    /// `start_time`-relative instant the current preview ZONE appeared, for the
    /// pill's fade/scale-in animation. Reset when the drop zone changes.
    pub drag_preview_since: Option<std::time::Duration>,
    /// The tile a [`DragTileGrab`](crate::grabs::DragTileGrab) carries, and where. Until the
    /// drop it stays with the layout it was taken from, whatever screen it is over.
    pub tile_in_hand: Option<(crate::layout::WinId, Point<i32, Logical>)>,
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
    pub(crate) shortcuts: Arc<crate::shortcuts::Table>,
    pub(crate) shortcut_inhibit:
        smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
    pub(crate) revoked_shortcuts: Option<ClientId>,
    /// The picker activates Enter on release. Other captured keys only need a matching release.
    pub(crate) picker_keys: std::collections::HashMap<(String, u32), bool>,
    pub(crate) shortcut_keys: std::collections::HashMap<(String, u32), std::time::Instant>,
    pub(crate) switcher_hold: Option<smithay::input::keyboard::ModifiersState>,
    /// `app_id`s the user pinned to ALWAYS float (per-app permanent float, toggled with
    /// Super+Shift+F). Windows of these apps get `WindowState.force_float` set, so the
    /// Mixed layout floats them. Global across workspaces.
    pub always_float_apps: std::collections::HashSet<String>,
    /// True after a left-press was consumed as a tab / detach-button click, so the
    /// matching left-release is swallowed too (the client must not see a bare mouse-up
    /// with no preceding mouse-down). See [`crate::input`].
    pub pending_tab_release: bool,
    /// The overview state machine + its persistent render chrome.
    pub overview: crate::overview::OverviewMode,
    /// Type-erased "render the scene offscreen and save a PNG" hook, installed by the
    /// active backend (winit or udev; `None` in tests — `Core1.Screenshot` then logs
    /// and no-ops). Deliberately NOT frame-coupled: the winit window only gets host
    /// frames while visible, and a udev CRTC may be mid-flip. See [`crate::screenshot`].
    #[allow(clippy::type_complexity)]
    pub screenshot_hook: Option<
        Rc<
            dyn Fn(
                &mut WorkspaceCore,
                Option<Rectangle<i32, Logical>>,
                &std::path::Path,
                Option<&str>,
            ),
        >,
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
                &mut WorkspaceCore,
                Option<Rectangle<i32, Logical>>,
                // The cursor (screencopy's `overlay_cursor`) and the orientation:
                // screencopy wants the panel's, a recording the upright one.
                crate::screenshot::CaptureScene,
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
    /// `start_time`-relative instant of the last accepted screenshot. Each capture
    /// renders the scene offscreen + blocks on glReadPixels on THIS (compositor)
    /// thread; any session-bus peer can enqueue captures unboundedly, so we rate-limit
    /// to keep a flood from starving input/frames. Dropped captures degrade cleanly:
    /// workspace-shot already polls for the file with a timeout.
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
    /// When the Core last sent SIGUSR2 (show) to a launcher with no launcher
    /// surface on screen. A launcher that exits shortly
    /// after (its idle exit ran first) lost that request; see [`Self::reap_launchers`].
    pub launcher_show_signalled_at: Option<std::time::Instant>,
    /// Same reap-only tracking for the screenshot UI — SEPARATE from the launcher's
    /// vec, which toggle_launcher treats as "the running launcher" (signal target);
    /// mixing them in would make Super+Space signal the wrong process.
    pub shot_children: Vec<std::process::Child>,
    /// True only while a capture workspace-shot asked for renders (see
    /// [`Self::take_screenshot_on`]): the scene then leaves workspace-shot's own layer
    /// surfaces out ([`Self::is_shot_surface`]). Never true during a live render.
    pub capture_hides_shot: bool,
    /// True while a capture the user started renders (see
    /// [`crate::screenshot::CaptureScene::marks`]): the scene then draws the
    /// Magic Cursor glow. Never true during a live render.
    pub capture_marks: bool,
    /// Voice's marks (its card, label and pill) of the last frame of each
    /// screen, by output name. A capture the user starts draws these copies,
    /// so it shows what the screen showed without drawing them again.
    pub shown_marks: std::collections::HashMap<String, Vec<crate::overlay::OverlayElement>>,
    /// Whether the capture that renders now draws the pointer: set around the
    /// screenshot hook exactly like [`Self::capture_hides_shot`], read by
    /// [`crate::screenshot::capture_to_png`]. Off during any live render.
    pub capture_pointer: crate::screenshot::Pointer,
    /// The screen recording workspace-shot asked for, while it runs
    /// ([`crate::recording`]).
    pub recording: Option<crate::recording::Recording>,
    /// Recorders whose recording has ended and which are finishing their file:
    /// reaped like the other children, never killed (the file would be lost).
    pub recorder_children: Vec<std::process::Child>,
    /// The app grid process, spawned on demand when entering `Overview1` stage 2
    /// and reaped cleanly when it exits after idle. It is a unique GApplication, so
    /// a dock button click activates the live instance or starts a fresh one.
    /// See [`Self::ensure_grid_for_overview`].
    pub grid_children: Vec<std::process::Child>,
    /// GNOME-dash layer surfaces (`reveal:overview` bars, namespace `workspace-dash:*`)
    /// that we've UNMAPPED from their output's LayerMap because the overview is closed.
    /// The client keeps them mapped its side; we stash them here so they can be re-mapped
    /// (shown) the moment the overview opens. See [`Self::reconcile_dash_layers`].
    pub hidden_dashes: Vec<(Output, WlrDesktopLayerSurface)>,
    /// Frame-timing diagnostics (Diagnostics1 + the perf HUD).
    pub perf: crate::perf::PerfStats,
    /// GNOME-style reduced animations: set on virtual/software GPUs (vmwgfx,
    /// virtio, …) where every animation frame is a full software composite
    /// that starves input. Stage changes jump, fades run very short. Override
    /// with WORKSPACE_REDUCED_ANIMATIONS=1/0.
    pub reduced_animations: bool,
    /// Rounded corners and the open, close and move animations (see `scene`).
    pub polish: crate::scene::Polish,
    /// Blur behind shell surfaces (see `blur`).
    pub blur: crate::blur::BlurState,
    /// Night light (see `crate::nightlight`).
    pub night: crate::nightlight::NightLight,
    /// Game controllers (see `crate::gamepad`).
    pub(crate) gamepads: crate::gamepad::Gamepads,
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
    /// The live hot corners, one entry per corner of a screen whose action is
    /// not off, with each one's trigger hysteresis and barrier state.
    pub hot_corners: crate::overview::HotCorners,
    /// Windows hidden by the Show desktop hot-corner action, with the screen and
    /// workspace they were hidden on, so the next visit there restores them.
    /// `restore_minimized` drops each window it brings back, whatever restores it.
    pub show_desktop: Option<crate::overview::ShowDesktopBatch>,
    /// Accumulated wheel travel while the overview is up — scrolling walks
    /// workspaces (GNOME), one step per wheel notch (±15.0).
    pub overview_scroll_accum: f64,
    /// PHYSICAL keys ((device id, keycode) -> press time) whose VT-chord release
    /// is still owed. Exact per-key ownership: another keyboard's identical F key
    /// can never consume this key's pending state. A PLAIN re-press of the same
    /// physical key clears its entry (a clean new pair begins); [`VT_PENDING_TTL`]
    /// is map hygiene only and never gates swallowing.
    pub pending_vt_release: std::collections::HashMap<(String, u32), std::time::Instant>,
    /// Physical keys pressed during Watch or a GPU freeze. Only modifier
    /// releases reach the client, to clear its modifier state.
    pub frozen_keys: std::collections::HashSet<(String, u32)>,
    /// A pointer focus update was held back while a screen was frozen after a
    /// GPU loss (see `WorkspaceCore::resume_pointer_after_freeze`).
    pub pointer_refresh_due: bool,
    /// The screens whose bars a fullscreen window hides, as last seen by
    /// `crate::barhide::note_change`.
    pub bars_covered: Vec<String>,
    /// An overview or workspace slide animation was running at the last frame
    /// (`crate::barhide::track_pointer`).
    pub bars_moving: bool,
    pub(crate) reveal: crate::reveal::Reveal,
    /// The keyboard is held by a `FreezeGrab` while a GPU loss freezes the
    /// screens, and the focus asked for meanwhile.
    pub freeze_grab: bool,
    pub focus_after_freeze:
        Option<Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>>,
    /// In-flight workspace-switch slide (purely visual; the logical switch is
    /// instant). `None` when settled. See workspace.rs / overview.rs.
    pub ws_slide: Option<crate::ws_slide::WsSlide>,
    /// Windows with a big new picture that waits until nothing moves any more: see `pictures`.
    pub(crate) waiting_pictures: Vec<crate::pictures::Waiting>,
    /// Windows out of sight that have painted, and when they last did.
    pub(crate) unseen_pictures: Vec<(WlSurface, std::time::Instant)>,
    /// Copies the pictures of a window to the graphics card of the nested window. `None` on a TTY.
    pub(crate) nested_copy: Option<crate::pictures::Copies>,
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
    /// not treat it as one: see [`WorkspaceCore::visible_transform`].
    pub nested_output_flip: bool,
    /// Windows `reconcile_window_outputs` must leave alone, each with its committed
    /// size at the time: one `hand_window_to_output` just moved to another screen (a
    /// tile drop, an overview drop, an edge snap), or one entering or leaving
    /// fullscreen, whose COMMITTED size is still the old one (a drag-restored
    /// maximised window is waiting on the client to shed it), so its centre may lie
    /// on the screen it came from — reconcile would read that stale centre and undo
    /// the hand-over. An entry ends when a commit changes that size (the client
    /// caught up; its centre is the truth again), when a new drag or hand-over of the
    /// window supersedes it, or when the window dies — not after one arrange: a
    /// second arrange in the window (a work-area change, an output update) bounced it
    /// just the same. One entry per window, so one client's requests or a
    /// second snap never end another window's exemption.
    pub reconcile_exempt: std::collections::HashMap<crate::layout::WinId, crate::layout::Held>,
    /// The logout app teardown's completion flag (see `start_shutdown_fade`): the
    /// thread stopping `app.slice` sets it, and `finish_shutdown` holds the exit on
    /// it. `None` until a quit begins.
    pub apps_teardown: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Exactly one logout retry timer at a time (see `finish_shutdown`).
    pub shutdown_retry_armed: bool,
    /// Screencopy requests parked for the next drain tick (see
    /// `WorkspaceCore::screencopy_enqueue` for why they are not served inline).
    pub screencopy_pending: Vec<crate::screencopy::PendingCopy>,
    /// `copy_with_damage` requests waiting for their output to change (see
    /// `WorkspaceCore::screencopy_output_damaged`).
    pub screencopy_held: Vec<crate::screencopy::PendingCopy>,
    /// Kept render targets and per-client damage, one per capture shape.
    pub screencopy_shapes: Vec<crate::screencopy::Shape>,
    /// One screencopy drain timer or idle callback at a time.
    pub screencopy_drain_armed: bool,
    /// When the screencopy queue last drained, for the minimum drain interval.
    pub screencopy_last_drain: Option<std::time::Instant>,
    /// One idle-target eviction timer at a time.
    pub screencopy_evict_armed: bool,
    /// A cursor-image wake for held captures is queued on the idle list.
    pub screencopy_cursor_wake_queued: bool,
    /// Whether a screencast runs, for `Core1.ScreencastActive`.
    pub screencopy_cast: crate::screencopy::CastActivity,
    /// Running `ext-image-copy-capture-v1` sessions (see [`crate::imagecopy`]).
    pub image_copy: crate::imagecopy::ImageCopyState,
    /// The keyboard-interactive layer surface we currently treat as the keyboard-focus
    /// owner (e.g. the launcher), if any. Tracked so focus is only (re)assigned when
    /// the *owning layer* changes, never re-grabbed out from under a focus the user
    /// moved elsewhere. See [`WorkspaceCore::refresh_layer_keyboard_focus`].
    pub focused_layer: Option<WlSurface>,
    /// The screen each recent shell launch came from, so the app's windows open
    /// there (see `new_window_layout_target`).
    pub launch_screens: crate::launchscreen::LaunchScreens,
    /// Keyboard focus to restore (the window that had it) once the last interactive
    /// layer surface goes away. See [`WorkspaceCore::refresh_layer_keyboard_focus`].
    pub focus_before_layer: Option<WlSurface>,
    /// A gutter drag's motion, accumulated between frames: (the gutter, the screen
    /// it is on, the fraction of the split still to apply). Applied by
    /// [`WorkspaceCore::flush_gutter_resize`] on a 16 ms timer, so a drag arranges the
    /// screen once per frame instead of once per pointer event.
    pub gutter_pending: Option<(crate::layout::Gutter, String, f32)>,
    /// True while the flush timer for `gutter_pending` is armed.
    pub gutter_flush_armed: bool,
    /// The ON-DEMAND layer surface holding the keyboard non-modally, if any: a bar
    /// set to `keyboard: on-demand`, the wallpaper's edit HUD. It got the keyboard
    /// by being clicked, and a window click takes it back. Never a modal owner —
    /// only [`Self::focused_layer`] is. See [`WorkspaceCore::focus_on_demand_layer`].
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

    /// Index of the active workspace in [`Self::workspaces`].
    pub active_workspace: usize,
    /// Workspace counting policy (dynamic like GNOME, or a fixed count).
    /// Persisted in ~/.config/workspace/workspaces.json.
    pub workspace_policy: crate::workspace::WorkspacePolicy,
    /// Where a macOS-style fullscreened window returns to: window id → the
    /// ORIGIN workspace's stable id (indexes shift; identities don't).
    pub fullscreen_origins: std::collections::HashMap<crate::layout::WinId, u64>,
    /// Where such a window had its tile there, if it was one.
    pub home_spots: std::collections::HashMap<crate::layout::WinId, crate::layout::Spot>,
    /// Origins that were left empty. They are out of the row until their window
    /// comes back (see [`WorkspaceCore::unpark_origin`]).
    pub parked_origins: Vec<crate::layout::Workspace>,
    /// Windows whose workspace of their own came from a maximise (not from
    /// fullscreen). Fullscreen and maximise share that one home; this says which
    /// state brought it, so clearing the other one does not take it away.
    pub maximize_homes: std::collections::HashSet<crate::layout::WinId>,
    /// Windows moved off a screen that went away, to put back when it returns
    /// (`crate::screenreturn`).
    pub away: std::collections::HashMap<crate::layout::WinId, crate::screenreturn::Away>,
    /// The windows before an arrangement that still waits for the user's yes
    /// (`DisplayState::pending_revert`).
    pub unconfirmed: Option<crate::screenreturn::Before>,
    /// The screens that are placed as copies of another one. `DisplayState::mirrors`
    /// already has the next arrangement while this one still stands.
    pub copies: std::collections::HashSet<String>,
    /// [`WorkspaceCore::layout_output_name`] at the last arrange. When that screen
    /// goes, the displays config already names the next one.
    pub main_screen: String,
    /// The mode of the ordinary workspace that was open last. The side screens run it
    /// while a fullscreen or maximise home is open ([`WorkspaceCore::kind_for_output`]).
    pub side_kind: crate::layout::LayoutKind,
    /// Windows the user minimised (see [`crate::layout::Minimized`]). The taskbar
    /// lists them from the Windows1 snapshot with state `minimized`; `Activate`
    /// or `SetState(id, "minimized", false)` puts one back.
    pub minimized: Vec<crate::layout::Minimized>,
    /// The libinput devices by sysname, so a scroll or button event follows the
    /// settings of the device it came from.
    pub pointers: std::collections::HashMap<String, crate::inputcfg::Pointer>,
    /// Extra-button presses an action consumed; the matching release is swallowed
    /// too so no client ever sees a bare mouse-up.
    pub swallowed_buttons: std::collections::HashSet<(String, u32)>,
    /// Fractional v120 scroll left over after scaling, per (device, axis): the
    /// wire carries whole units, and dropping the fraction on every event would
    /// under-scroll a high-resolution wheel forever.
    pub scroll_v120_carry: std::collections::HashMap<(String, u8), f64>,
    /// Re-entrancy guard for [`WorkspaceCore::ensure_workspace_invariant`].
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
    /// channel (a `MODAL <ns>` request from workspace-prompt, which the Core spawned with the
    /// control fd), so no untrusted app can claim it. While set, ALL pointer and
    /// keyboard input routes to this surface and nothing else — a password/consent
    /// prompt can't be clicked through, focus-stolen, or keylogged by another client.
    pub modal: Option<WlSurface>,
    /// A window that mapped while the OVERVIEW was showing and therefore hasn't
    /// taken keyboard focus yet (a fresh map must not steal the picker's
    /// keyboard). `set_overview(false)` drains it; an explicit window pick
    /// (`focus_window_by_id`) clears it — the user's choice wins.
    pub pending_map_focus: Option<Window>,
    /// The id of a window an app asked to bring forward, and until when it may come. It
    /// waits here while the overview or the launcher is open. The next press or a
    /// workspace switch drops it.
    /// See [`WorkspaceCore::bring_forward`].
    pub pending_forward: Option<(u32, std::time::Instant)>,

    /// A modal role requested for a namespace whose layer surface hasn't mapped yet.
    /// The control-channel `MODAL` message and the client's Wayland surface commit race
    /// through independent sockets; if the request wins, we stash the namespace here and
    /// apply it from [`handle_layer_commit`](crate::handlers) the moment the surface maps.
    pub pending_modal: Option<String>,

    /// The secret namespace token of the currently-granted (or pending) modal. `MODAL_OFF`
    /// must present the same token to clear the role, so no other control-channel holder
    /// (e.g. workspace-shot) can drop an unrelated prompt's input isolation.
    pub modal_ns: Option<String>,

    /// The live workspace-prompt process, if one is up. The modal role is claimed
    /// asynchronously (the child sends `MODAL` back over the socket), so gating a second
    /// confirm on `self.modal` alone races two back-to-back spawns — gate on the PROCESS,
    /// which is alive for the whole in-flight+visible window.
    pub prompt_child: Option<std::process::Child>,
    /// Prompts killed by a cancel or the deadline, waiting to be reaped off the
    /// dispatch path (see `kill_prompt_reap_later`). Out of `prompt_child` at
    /// once, so a confirm arriving within the reap window is not refused as
    /// "already active", nor reaped with a blocking wait.
    pub dying_prompts: Vec<std::process::Child>,

    /// The resident workspace-portal process (consent portal / polkit-agent host), spawned once at
    /// startup with a `Channel::Portal` control fd. Killed on Drop.
    pub portal_child: Option<std::process::Child>,
    /// Crash-loop guard for the portal respawn path (see [`Self::reap_launchers`]).
    pub portal_guard: RespawnGuard,
    /// A deferred [`Self::spawn_grid_if_needed`] check is armed.
    pub grid_check_pending: bool,
    /// Respawn checks used since stage 2 was entered, bounded by
    /// [`GRID_RETRY_LIMIT`] (see [`Self::reap_launchers`]).
    pub grid_retries: u8,
    /// When the overview last started the app grid ahead of an open
    /// (see [`Self::prewarm_grid`]).
    pub grid_prewarm_at: Option<std::time::Instant>,
    /// The app grid's layer surface has a buffer attached. Its first buffer hands
    /// it the pointer (see `handle_layer_commit` in handlers.rs).
    pub grid_buffer_attached: bool,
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
    pub windows_publish_timer: Option<(
        smithay::reexports::calloop::RegistrationToken,
        std::time::Instant,
    )>,
    /// Bumped by every [`Self::arrange_all`]. A window's per-commit autofloat check
    /// runs again after a change here, since an arrange can hand it to a layout
    /// that has not decided its placement yet.
    pub layout_epoch: u64,

    /// Session-exit fade: set (to the start instant, as start_time elapsed) by
    /// `Core1.Quit`; the scene fades to black over ~320ms, THEN the loop stops.
    pub shutdown_fade_started: Option<std::time::Duration>,
    pub power_action: crate::power_action::PowerAction,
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
    /// The session intro's clock (`shell.intro`, see crate::intro): the
    /// cover over every screen and the word on the primary one, until it lifts.
    pub intro: crate::intro::IntroClock,
    /// The intro's textures, built on its first frame and dropped when it lifts.
    pub intro_gfx: Option<crate::intro::IntroGfx>,
    /// The cover's flat fill, sized to every output's bounding box.
    pub intro_cover: SolidColorBuffer,

    /// Whether the current prompt lifecycle has ever held the modal role. Distinguishes a
    /// prompt that is still IN-FLIGHT (spawned, not yet claimed — a second confirm must be
    /// refused to avoid the async-claim race) from one that already claimed and RELEASED
    /// the role (sent `MODAL_OFF`, now just exiting — a second confirm may proceed). Reset
    /// at each spawn; set when `apply_modal` grants.
    pub modal_claimed: bool,

    /// The confirm currently in flight: the awaiting caller's one-shot reply, paired with
    /// the SECRET namespace token minted for its prompt. The awaiting `Core1.Confirm` parks
    /// on the reply until workspace-prompt reports the decision. Matching `RESULT`'s token against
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
    #[allow(dead_code)] // Kept alive to hold the Wayland protocol global.
    pub fractional_scale_state: smithay::wayland::fractional_scale::FractionalScaleManagerState,
    /// xdg-system-bell: terminals ring this on e.g. backspace-at-empty; we
    /// answer with the user's chosen alert sound (see `Self::ring_bell`).
    #[allow(dead_code)] // Kept alive to hold the Wayland protocol global.
    pub system_bell_state: smithay::wayland::xdg_system_bell::XdgSystemBellState,
    /// Monotonic gate so a bell storm (hold backspace) can't stack players.
    pub last_bell: std::cell::Cell<std::time::Duration>,
    pub(crate) devices: crate::sounds::Devices,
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
    #[allow(dead_code)] // Kept alive to hold the Wayland protocol global.
    pub viewporter_state: smithay::wayland::viewporter::ViewporterState,
    /// `zwp_pointer_gestures_v1`: touchpad swipes, pinches and holds the shell does
    /// not take reach the client under the pointer (see `crate::gesture_input`).
    #[allow(dead_code)] // Kept alive to hold the Wayland protocol global.
    pub pointer_gestures_state: smithay::wayland::pointer_gestures::PointerGesturesState,
    /// `zwp_pointer_constraints_v1` and `zwp_relative_pointer_manager_v1`: pointer
    /// lock and confinement for games and the browser Pointer Lock API (see
    /// `crate::constraints`).
    #[allow(dead_code)] // Kept alive to hold the Wayland protocol global.
    pub pointer_constraints_state: smithay::wayland::pointer_constraints::PointerConstraintsState,
    #[allow(dead_code)] // Kept alive to hold the Wayland protocol global.
    pub relative_pointer_state: smithay::wayland::relative_pointer::RelativePointerManagerState,
    /// The active pointer constraint and the per-client object counts.
    pub constraints: crate::constraints::ConstraintState,
    /// The touchpad gesture in progress and where it goes (`crate::gesture_input`).
    pub gesture: crate::gesture_input::GestureState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_activation_state: smithay::wayland::xdg_activation::XdgActivationState,
    /// Lets the window of a portal name the window of the app that called it as its parent.
    pub xdg_foreign_state: smithay::wayland::xdg_foreign::XdgForeignState,
    /// Lets a program say that it waits for a dialog.
    #[allow(dead_code)] // Kept alive to hold the Wayland protocol global.
    pub xdg_dialog_state: smithay::wayland::shell::xdg::dialog::XdgDialogState,
    pub(crate) dialogs: crate::dialogs::Dialogs,
    /// Rio mode's menu, sweep and pending swept rectangle (see [`crate::rio`]).
    pub rio: crate::rio::RioState,
    pub(crate) force_close: crate::forceclose::ForceClose,
    /// By screen name, while that screen has no wallpaper.
    pub(crate) bare_desktop: std::collections::HashMap<
        String,
        smithay::backend::renderer::element::solid::SolidColorBuffer,
    >,
    /// Edge snapping: the armed zone, its preview and the snap assist (see
    /// [`crate::snap`]).
    pub snap: crate::snap::SnapState,
    /// Escape asked to end the rio interaction; acted on once the keyboard
    /// filter has returned, where dropping a pointer grab is safe.
    pub rio_cancel_pending: bool,
    pub(crate) agent_watch: Option<crate::agent_watch::Watch>,
    /// Windows the user took out of AI workspaces.
    pub(crate) taken: crate::agent_desk::Taken,
    /// GNOME-style Alt+Tab window switcher state and swallowed key releases.
    pub switcher: crate::switcher::SwitcherState,
    /// Window ID to focus once the keyboard filter returns after releasing Alt
    /// or pressing Enter, so the outgoing client receives its matching key-up
    /// before focus moves.
    pub switcher_commit_pending: Option<crate::layout::WinId>,
    /// Most-recently-focused window IDs, newest first, pruned on window close.
    pub mru_windows: Vec<crate::layout::WinId>,
    /// "New window" placeholders the compositor spawned (rio sweeps), reaped by
    /// [`WorkspaceCore::reap_placeholders`].
    pub placeholder_children: Vec<std::process::Child>,
    /// "New window" placeholders waiting for the app they launched (see
    /// [`crate::windows::PlaceholderWait`]).
    pub placeholders: Vec<crate::windows::PlaceholderWait>,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    #[allow(dead_code)] // Kept alive to hold the Wayland protocol global.
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<WorkspaceCore>,
    pub(crate) primary: smithay::wayland::selection::primary_selection::PrimarySelectionState,
    pub data_device_state: DataDeviceState,
    pub(crate) clipboard_id: u64,
    pub(crate) clipboard: Option<Arc<crate::search_panel::Clipboard>>,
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
    pub popup_grab: Option<smithay::desktop::PopupGrab<WorkspaceCore>>,
    /// Where the keyboard was when the current menu chain opened, and the menu's root
    /// surface. Handed back when the grab ends (see [`crate::popupfocus`]); `None`
    /// while no menu holds a grab.
    pub popup_focus_return: Option<crate::popupfocus::Opened>,
    /// The client that received the latest button or key event, with the serials it
    /// has received since. An `xdg_popup.grab` must come from that client and name one
    /// of them.
    pub recent_inputs:
        crate::inputserial::RecentInputs<smithay::reexports::wayland_server::backend::ClientId>,

    pub seat: Seat<Self>,
}

/// Crash-loop guard for resident components (workspace-portal).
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

impl WorkspaceCore {
    /// Resolve the primary output from `space` and the configured primary name,
    /// falling back to the first mapped output (None when no output exists).
    pub(crate) fn pick_primary_output(
        space: &Space<Window>,
        primary: Option<&str>,
    ) -> Option<smithay::output::Output> {
        primary
            .and_then(|p| space.outputs().find(|o| o.name() == p))
            .or_else(|| space.outputs().next())
            .cloned()
    }

    /// The primary output per the displays config, falling back to the first
    /// mapped output (None only while no output exists at all). Everything that
    /// needs "the main screen" (default layer-surface placement, default bar
    /// homes) resolves through here so one definition of primary exists. The hot
    /// corner and the tiling layout use `layout_output`, which skips mirrors.
    pub fn primary_output(&self) -> Option<smithay::output::Output> {
        Self::pick_primary_output(&self.space, self.displays.primary.as_deref())
    }

    /// Put the pointer in the middle of the main screen when the session starts. A new
    /// pointer is at the origin, the top-left corner of a single screen, where it keeps
    /// a hidden bar shown until the mouse moves. A pointer that has moved stays.
    pub(crate) fn center_new_pointer(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let main = self.primary_output();
        let Some(geo) = main.and_then(|o| self.space.output_geometry(&o)) else {
            return;
        };
        if pointer.current_location() == (0.0, 0.0).into() {
            // Nothing is mapped yet, so there is no window to tell about it.
            let geo = geo.to_f64();
            pointer.set_location(geo.loc + geo.size.downscale(2.0).to_point());
        }
    }
    pub fn new(event_loop: &mut EventLoop<'static, CalloopData>, display: Display<Self>) -> Self {
        let start_time = std::time::Instant::now();
        let dh = display.handle();
        // Captured before `event_loop` is borrowed for the socket/bus sources; the
        // redraw Timer is armed through this from commit() and friends.
        let loop_handle = event_loop.handle();

        // The intro's backstop is a real timer: the clock only moves while
        // frames render, and a primary screen that never draws would keep the
        // cover up forever.
        if let Err(e) = loop_handle.insert_source(
            smithay::reexports::calloop::timer::Timer::from_duration(crate::intro::BACKSTOP),
            |_, _, data| {
                let (lifted, again) = data.state.intro.backstop(std::time::Instant::now());
                if lifted {
                    tracing::warn!("intro: lifted by the backstop");
                    data.state.on_intro_lifted();
                }
                match again {
                    Some(d) => smithay::reexports::calloop::timer::TimeoutAction::ToDuration(d),
                    None => smithay::reexports::calloop::timer::TimeoutAction::Drop,
                }
            },
        ) {
            tracing::warn!(error = %e, "intro: backstop failed to arm");
        }

        let compositor_state = CompositorState::new::<Self>(&dh);
        let fractional_scale_state =
            smithay::wayland::fractional_scale::FractionalScaleManagerState::new::<Self>(&dh);
        let system_bell_state =
            smithay::wayland::xdg_system_bell::XdgSystemBellState::new::<Self>(&dh);
        let viewporter_state = smithay::wayland::viewporter::ViewporterState::new::<Self>(&dh);
        let cursor_shape_state =
            smithay::wayland::cursor_shape::CursorShapeManagerState::new::<Self>(&dh);
        let pointer_gestures_state =
            smithay::wayland::pointer_gestures::PointerGesturesState::new::<Self>(&dh);
        let pointer_constraints_state =
            smithay::wayland::pointer_constraints::PointerConstraintsState::new::<Self>(&dh);
        let relative_pointer_state =
            smithay::wayland::relative_pointer::RelativePointerManagerState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        crate::live::purpose::Fields::install::<Self>(&dh);
        let xdg_activation_state =
            smithay::wayland::xdg_activation::XdgActivationState::new::<Self>(&dh);
        let xdg_foreign_state = smithay::wayland::xdg_foreign::XdgForeignState::new::<Self>(&dh);
        let xdg_dialog_state =
            smithay::wayland::shell::xdg::dialog::XdgDialogState::new::<Self>(&dh);
        // Hidden from Flatpak and Snap clients (see `ClientState::layer_shell_allowed`).
        let layer_shell_state =
            WlrLayerShellState::new_with_filter::<Self, _>(&dh, layer_shell_visible);
        // Abgr8888 and Xbgr8888 on top of the two every compositor offers: the screen
        // capture paths fill client buffers in these straight from the GL read-back,
        // and the screencast portal allocates Xbgr8888 when its consumer wants no
        // alpha (see `crate::imagecopy::SHM_FORMATS`). Both renderers import both.
        let shm_state = ShmState::new::<Self>(
            &dh,
            vec![
                smithay::reexports::wayland_server::protocol::wl_shm::Format::Abgr8888,
                smithay::reexports::wayland_server::protocol::wl_shm::Format::Xbgr8888,
            ],
        );
        // zwlr_screencopy IS advertised — but only to the screencast portal, via
        // `GlobalDispatch::can_view` on the manager (see `crate::screencopy`). The
        // protocol has no consent step, so every other client is denied even the sight
        // of the global; the portal is what asks the user. This is what lets
        // xdg-desktop-portal-wlr serve `org.freedesktop.impl.portal.ScreenCast`, which
        // is how OBS and friends capture the screen.
        dh.create_global::<Self, crate::screencopy::ScreencopyManager, _>(3, ());
        // ext-image-copy-capture and its output sources, behind the same gate.
        // xdg-desktop-portal-wlr 0.8.4 picks them over screencopy, and only on them
        // does its PipeWire stream keep asking for frames (see `crate::imagecopy`).
        let image_copy = crate::imagecopy::ImageCopyState::new::<Self>(&dh);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let popups = PopupManager::default();

        // One seat with a keyboard and pointer. Core assumes both are always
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
        if let Err(e) =
            seat.add_keyboard(Default::default(), repeat.repeat_delay, repeat.repeat_rate)
        {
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
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
            let path = std::path::Path::new(&runtime).join(&socket_name);
            let _ = shared.agents.desktop.set(path);
        }
        shared.set_reduced_animations(match std::env::var("WORKSPACE_REDUCED_ANIMATIONS") {
            Ok(v) => v == "1",
            Err(_) => virtual_gpu_detected,
        });
        // The intro plays once, with the settings the session started with.
        // A Core started again after a crash skips it: the user was already
        // at their desktop.
        let relaunch =
            crate::intro::is_relaunch(std::env::var("WORKSPACE_CORE_RELAUNCH").ok().as_deref());
        let intro = crate::intro::IntroClock::new(
            crate::intro::read_cfg(),
            shared.reduced_animations() || relaunch,
            start_time,
        )
        .slowed(crate::scene::animation_scale());
        tracing::info!(cfg = ?intro.cfg, relaunch, covers = intro.covers(), "intro");
        shared.set_intro_active(intro.covers());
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
            make_room_queue: Vec::new(),
            make_room_parked: false,
            ending_grab: false,
            lock: crate::session_lock::Lock::new(&dh),
            idle: crate::idle::Idle::new(&dh),
            memory: Default::default(),
            display_handle: dh.clone(),
            space,
            loop_signal,
            shutdown_requested: false,
            voice: crate::voice::Voice::new(),
            live: crate::live::Live::new(),
            magic: Default::default(),
            style_fade: Default::default(),
            clipboard_id: 0,
            clipboard: None,
            fatal: None,
            redraw_queued: false,
            last_redraw_at: None,
            dirty_all: true,
            dirty_outputs: std::collections::HashSet::new(),
            needs_pointer_refresh: false,
            cursor_status: smithay::input::pointer::CursorImageStatus::default_named(),
            drag_icon: None,
            drags: 0,
            cursors: crate::cursor::CursorCache::from_env(),
            cursor_shape_state,
            cursor_redraw_queued: false,
            cursor_redraw_pad: None,
            resize_hint: None,
            dmabuf_state: smithay::wayland::dmabuf::DmabufState::new(),
            dmabuf_global: None,
            dmabuf_main_node: None,
            winit_backend: None,
            winit_capture_dmabuf: None,
            drag_preview: None,
            drag_preview_since: None,
            tile_in_hand: None,
            drop_pill: SolidColorBuffer::new((0, 0), [0.0, 0.0, 0.0, 0.0]),
            tab_buffers: std::collections::HashMap::new(),
            constraint_buffers: std::collections::HashMap::new(),
            text_renderer: crate::text::TextRenderer::new(),
            tab_chrome: crate::overlay::TabChromeCache::default(),
            icons: crate::iconload::IconCache::default(),
            icon_worker: crate::iconload::IconWorker::default(),
            icon_retry_armed: false,
            shortcuts: Arc::new(crate::shortcuts::Table::parse(None)),
            shortcut_inhibit:
                smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState::new::<
                    Self,
                >(&dh),
            revoked_shortcuts: None,
            picker_keys: Default::default(),
            shortcut_keys: Default::default(),
            switcher_hold: None,
            always_float_apps: std::collections::HashSet::new(),
            pending_tab_release: false,
            overview: crate::overview::OverviewMode::default(),
            screenshot_hook: None,
            capture_hook: None,
            pending_super_overview: false,
            last_super_tap: None,
            last_screenshot: None,
            pending_overview_releases: std::collections::HashSet::new(),
            launcher_children: Vec::new(),
            launcher_show_signalled_at: None,
            shot_children: Vec::new(),
            capture_hides_shot: false,
            capture_marks: false,
            shown_marks: Default::default(),
            capture_pointer: crate::screenshot::Pointer::Off,
            recording: None,
            recorder_children: Vec::new(),
            grid_children: Vec::new(),
            hidden_dashes: Vec::new(),
            perf: crate::perf::PerfStats::new(),
            reduced_animations: match std::env::var("WORKSPACE_REDUCED_ANIMATIONS") {
                Ok(v) => v == "1",
                Err(_) => virtual_gpu_detected,
            },
            polish: crate::scene::Polish::default(),
            blur: crate::blur::BlurState::default(),
            night: crate::nightlight::NightLight::default(),
            gamepads: crate::gamepad::Gamepads::default(),
            backdrop: crate::backdrop::BackdropState::default(),
            virtual_gpu: virtual_gpu_detected,
            vmwgfx: vmwgfx_detected,
            hot_corners: crate::overview::HotCorners::default(),
            show_desktop: None,
            overview_scroll_accum: 0.0,
            pending_vt_release: std::collections::HashMap::new(),
            frozen_keys: std::collections::HashSet::new(),
            pointer_refresh_due: false,
            bars_covered: Vec::new(),
            bars_moving: false,
            reveal: Default::default(),
            freeze_grab: false,
            focus_after_freeze: None,
            ws_slide: None,
            waiting_pictures: Default::default(),
            unseen_pictures: Default::default(),
            nested_copy: None,
            dead_layer_surfaces: std::collections::HashSet::new(),
            nested_output_flip: false,
            reconcile_exempt: std::collections::HashMap::new(),
            apps_teardown: None,
            shutdown_retry_armed: false,
            screencopy_pending: Vec::new(),
            screencopy_held: Vec::new(),
            screencopy_shapes: Vec::new(),
            screencopy_drain_armed: false,
            screencopy_last_drain: None,
            screencopy_evict_armed: false,
            screencopy_cursor_wake_queued: false,
            screencopy_cast: Default::default(),
            image_copy,
            focused_layer: None,
            launch_screens: Default::default(),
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
            home_spots: std::collections::HashMap::new(),
            parked_origins: Vec::new(),
            maximize_homes: std::collections::HashSet::new(),
            away: std::collections::HashMap::new(),
            unconfirmed: None,
            copies: std::collections::HashSet::new(),
            main_screen: String::new(),
            side_kind: layout_config().new_workspaces,
            minimized: Vec::new(),
            pointers: std::collections::HashMap::new(),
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
            pending_forward: None,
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
            power_action: Default::default(),
            hotplug_pulse_started: None,
            shutdown_fade_buffer: SolidColorBuffer::new((0, 0), [0.0, 0.0, 0.0, 1.0]),
            damage_all_buffer: SolidColorBuffer::new((0, 0), [0.0, 0.0, 0.0, 0.0]),
            intro,
            intro_gfx: None,
            intro_cover: SolidColorBuffer::new((0, 0), crate::intro::COVER),
            grid_check_pending: false,
            grid_retries: 0,
            grid_prewarm_at: None,
            grid_buffer_attached: false,
            last_shot_spawn: None,
            socket_name,
            compositor_state,
            fractional_scale_state,
            system_bell_state,
            last_bell: std::cell::Cell::new(std::time::Duration::ZERO),
            devices: Default::default(),
            input_devices: Vec::new(),
            input_cfg: input_cfg_at_start,
            viewporter_state,
            pointer_gestures_state,
            pointer_constraints_state,
            relative_pointer_state,
            constraints: Default::default(),
            gesture: Default::default(),
            xdg_shell_state,
            xdg_activation_state,
            xdg_foreign_state,
            xdg_dialog_state,
            dialogs: Default::default(),
            rio: crate::rio::RioState::default(),
            force_close: Default::default(),
            bare_desktop: Default::default(),
            snap: crate::snap::SnapState::default(),
            rio_cancel_pending: false,
            agent_watch: None,
            taken: Default::default(),
            switcher: crate::switcher::SwitcherState::default(),
            switcher_commit_pending: None,
            mru_windows: Vec::new(),
            placeholder_children: Vec::new(),
            placeholders: Vec::new(),
            layer_shell_state,
            shm_state,
            output_manager_state,
            seat_state,
            primary: smithay::wayland::selection::primary_selection::PrimarySelectionState::new::<
                Self,
            >(&dh),
            data_device_state,
            popups,
            popup_grab: None,
            popup_focus_return: None,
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
                    if data.state.locked()
                        && !matches!(
                            &cmd,
                            DbusCmd::MemoryWarning(..)
                                | DbusCmd::AgentsChanged
                                | DbusCmd::AgentFrame
                                | DbusCmd::IdleOwners(..)
                                | DbusCmd::IconTheme(_)
                                | DbusCmd::DialogCalled(_)
                                | DbusCmd::DialogClasses(..)
                                | DbusCmd::DialogGone(_)
                                | DbusCmd::LockerGone(_)
                                | DbusCmd::PromptGone(_)
                                | DbusCmd::CancelPrompt(_)
                                | DbusCmd::RecordOwnerGone(_)
                                | DbusCmd::RecordStop { .. }
                                | DbusCmd::RecordState { .. }
                                | DbusCmd::ThemeDetected(_)
                                | DbusCmd::ReloadInput
                        )
                    {
                        // Dropping a reply sender cancels its pending call. A
                        // password must not stay behind in freed memory.
                        if let DbusCmd::ModalSecret { secret_b64, .. } = cmd {
                            crate::control::wipe_string(secret_b64);
                        }
                        return;
                    }
                    match cmd {
                        DbusCmd::MemoryWarning(w, review) => data.state.memory_warning(w, review),
                        DbusCmd::MemoryClose(ns, pids, force, reply) => {
                            data.state.memory_close(ns, pids, force, reply)
                        }
                        DbusCmd::AgentsChanged => {
                            if let Some(tx) = &data.state.bus_signal_tx {
                                let _ = tx.send(BusSignal::AgentsChanged);
                            }
                            let awake = data.state.shared.agents.keeps_awake();
                            data.state.idle_agents(awake);
                            data.state.agent_refresh();
                        }
                        DbusCmd::AgentFrame => {
                            data.state
                                .shared
                                .agents
                                .redraw
                                .store(false, std::sync::atomic::Ordering::Release);
                            data.state.agent_refresh();
                        }
                        DbusCmd::AgentWatch(id, output, reply) => {
                            let _ = reply.try_send(data.state.agent_open(&id, &output));
                        }
                        DbusCmd::IdleOwners(id, owners) => data.state.idle_owners(id, owners),
                        DbusCmd::IconTheme(name) => data.state.set_icon_theme(name),
                        DbusCmd::DialogCalled(call) => data.state.dialog_called(call),
                        DbusCmd::DialogClasses(id, classes) => {
                            data.state.dialog_classes(id, classes)
                        }
                        DbusCmd::DialogGone(id) => data.state.dialog_gone(id),
                        DbusCmd::Lock => data.state.request_lock(),
                        DbusCmd::LockerGone(id) => data.state.locker_gone(id),
                        DbusCmd::Activate(id) => data.state.activate_workspace(id),
                        DbusCmd::SetWorkspacePolicy(policy) => {
                            data.state.set_workspace_policy(policy)
                        }
                        DbusCmd::SetLayout { workspace, kind } => data
                            .state
                            .set_workspace_layout_by_user(workspace as usize, kind),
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
                        DbusCmd::RunFile { path, env, reply } => {
                            let label = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            crate::runfile::launch_file(
                                path,
                                label,
                                env,
                                data.state.socket_name.as_os_str(),
                                Some(reply),
                                None,
                            );
                        }
                        DbusCmd::NoteLaunch { pid, output } => data.state.note_launch(pid, &output),
                        DbusCmd::LaunchFailed(failure) => {
                            let socket = data.state.socket_name.clone();
                            let _ = std::thread::Builder::new()
                                .name("launch-failed".into())
                                .spawn(move || crate::launchfail::report(*failure, &socket));
                        }
                        DbusCmd::SetModal { ns, grant } => {
                            // A superseded memory prompt may still have a grant queued.
                            if !grant
                                || data
                                    .state
                                    .pending_confirm
                                    .as_ref()
                                    .is_some_and(|(_, token)| token == &ns)
                            {
                                data.state.set_modal(ns, grant);
                            }
                        }
                        DbusCmd::Confirm {
                            title,
                            body,
                            reply,
                            mode,
                        } => data.state.spawn_prompt_ui(&title, &body, reply, mode),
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
                        DbusCmd::BarPlaces { id, reply } => {
                            let _ = reply.try_send(data.state.bar_places(&id));
                        }
                        DbusCmd::GridLayout { reply } => {
                            // Bounded(1) with the caller parked on recv(): cannot block.
                            let _ = reply.send_blocking(data.state.grid_layout_info());
                        }
                        DbusCmd::ThemeDetected(dark) => data.state.style_changed(dark),
                        DbusCmd::SwitchStyle { dark, reply } => {
                            data.state.switch_style_for(dark, reply)
                        }
                        DbusCmd::FadeLook { reply } => data.state.fade_look_for(reply),
                        DbusCmd::FadeWallpaper { reply } => data.state.fade_wallpaper_for(reply),
                        DbusCmd::ForceClose { reply } => data.state.force_close_start(Some(reply)),
                        DbusCmd::ForceCloseFound(id, found) => {
                            data.state.force_close_found(id, found)
                        }
                        DbusCmd::ForceCloseDrop(pids) => data.state.force_close_drop(pids),
                        DbusCmd::Screenshot {
                            name,
                            output,
                            from_shot,
                            pointer,
                        } => {
                            if data.state.screenshot_rate_ok() {
                                data.state.take_screenshot_on(
                                    None,
                                    &name,
                                    output.as_deref(),
                                    from_shot,
                                    pointer,
                                );
                            }
                        }
                        DbusCmd::ScreenshotArea {
                            x,
                            y,
                            w,
                            h,
                            name,
                            from_shot,
                            pointer,
                        } => {
                            if data.state.screenshot_rate_ok() {
                                data.state.take_screenshot_on(
                                    Some(Rectangle::new((x, y).into(), (w, h).into())),
                                    &name,
                                    None,
                                    from_shot,
                                    pointer,
                                );
                            }
                        }
                        DbusCmd::ScreenshotWindow {
                            id,
                            name,
                            from_shot,
                            pointer,
                        } => {
                            if data.state.screenshot_rate_ok() {
                                data.state.screenshot_window(id, &name, from_shot, pointer);
                            }
                        }
                        DbusCmd::RecordStart { req, owner, reply } => {
                            let msg = match data.state.start_recording(req, owner) {
                                // The stop control runs on its own and owns the
                                // recording, so workspace-shot may exit. Without one,
                                // workspace-shot shows its own and keeps the recording.
                                Ok(()) => match data.state.spawn_rec_indicator() {
                                    Some(control) => {
                                        data.state.hand_recording_to(control);
                                        "OK recording indicator".to_string()
                                    }
                                    None => "OK recording".to_string(),
                                },
                                Err(e) => {
                                    tracing::warn!(error = %e, "recording refused");
                                    format!("ERR {e}")
                                }
                            };
                            // Bounded(1) with the caller parked on recv(): cannot block.
                            let _ = reply.send_blocking(msg);
                        }
                        DbusCmd::RecordStop { reply } => {
                            let ran = data.state.stop_recording();
                            let _ = reply.send_blocking(
                                if ran { "OK stopped" } else { "OK idle" }.to_string(),
                            );
                        }
                        DbusCmd::RecordState { reply } => {
                            let msg = match data.state.recording_elapsed_ms() {
                                Some(ms) => format!("OK recording {ms}"),
                                None => "OK idle".to_string(),
                            };
                            let _ = reply.send_blocking(msg);
                        }
                        DbusCmd::WindowStack { reply } => {
                            let mut msg = "OK windows".to_string();
                            for window in data.state.space.elements().rev() {
                                if let Some(s) = crate::layout::window_state(window) {
                                    msg.push_str(&format!(" {}", s.id));
                                }
                            }
                            let _ = reply.send_blocking(msg);
                        }
                        DbusCmd::RecordOwnerGone(owner) => data.state.recording_owner_gone(owner),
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
                        } => data.state.register_placeholder(
                            placeholder,
                            token,
                            app_id,
                            launched_pid,
                            caller_pid,
                        ),
                        DbusCmd::CloseWindow(id) => data.state.close_window_by_id(id),
                        DbusCmd::SetWindowState { id, state, value } => {
                            data.state.set_window_state_by_id(id, &state, value)
                        }
                        DbusCmd::MoveWindow { id, ws } => {
                            data.state.move_window_by_id(id, ws as usize)
                        }
                        DbusCmd::ReloadInput => data.state.apply_input_config(),
                        DbusCmd::VoiceAllowed(list) => data.state.live_taken_off(list),
                        DbusCmd::ToggleVoice => data.state.toggle_stay(),
                        DbusCmd::StopVoiceWork => data.state.stop_live(),
                        DbusCmd::PreviewNightLight(kelvin) => {
                            data.state.night_light_preview(kelvin)
                        }
                        DbusCmd::RecordGesture { reply, timeout } => {
                            data.state.start_gesture_recording(reply, timeout)
                        }
                        DbusCmd::CancelGestureRecording => data.state.cancel_gesture_recording(),
                        DbusCmd::InjectGesture(shape) => data.state.custom_gesture_done(shape),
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

        crate::launchfail::watch_logs();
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
            .name("workspace-core-bus-emit".into())
            .spawn(move || {
                // recv() blocks (keeping `conn` alive) until the compositor drops the
                // Sender at shutdown, then the loop ends and the connection is dropped.
                while let Some(sig) = sig_rx.recv() {
                    if let Err(e) = bus::emit_signal(&conn, &sig) {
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
        let global = match main_device.and_then(|dev| {
            DmabufFeedbackBuilder::new(dev, formats.clone())
                .build()
                .ok()
        }) {
            Some(feedback) => self
                .dmabuf_state
                .create_global_with_default_feedback::<WorkspaceCore>(
                    &self.display_handle,
                    &feedback,
                ),
            None => {
                if main_device.is_some() {
                    tracing::warn!(
                        "dmabuf: feedback build failed; falling back to a plain format list"
                    );
                }
                self.dmabuf_state
                    .create_global::<WorkspaceCore>(&self.display_handle, formats)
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
        display: Display<WorkspaceCore>,
        event_loop: &mut EventLoop<'static, CalloopData>,
    ) -> OsString {
        let loop_handle = event_loop.handle();

        // A helper for the accept path shared by both socket modes: accept and
        // register the client, logging (not panicking) on a per-client failure.
        let insert_client = move |stream: std::os::unix::net::UnixStream,
                                  data: &mut CalloopData| {
            // Resolve the permission BEFORE the stream moves into insert_client.
            let prompts = data.state.prompt_child.iter();
            let prompts = prompts.chain(&data.state.dying_prompts).map(|c| c.id());
            let client_state = Arc::new(ClientState::for_stream(&stream, prompts));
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
                std::env::var_os("WORKSPACE_BIND_SOCKET").unwrap_or_else(|| "wayland-0".into())
            });
            tracing::info!(
                ?name,
                "adopting an inherited wayland listening socket (socket activation)"
            );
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
            // (WORKSPACE_BIND_SOCKET) so the session deterministically knows where
            // to point clients — else new_auto picks the first free wayland-N.
            // libwayland's flock-based bind replaces a STALE leftover socket, so a
            // name held by a crashed previous session still binds; a name held by
            // a LIVE compositor fails — fatal at startup either way.
            let listening_socket = match std::env::var_os("WORKSPACE_BIND_SOCKET") {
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
                    data.state.wayland_inhibitors_dirty();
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

    /// Whether any xdg popup is currently alive in the compositor.
    ///
    /// Smithay adds every `xdg_popup` to `xdg_shell_state.popup_surfaces()` on
    /// creation and removes it on destroy or client disconnect. When false, no
    /// layer or window can have popups, so frame building and pointer hit
    /// testing can skip lower-layer popup passes and `PopupManager` lookups.
    #[inline]
    pub(crate) fn has_popups(&self) -> bool {
        !self.xdg_shell_state.popup_surfaces().is_empty()
    }

    /// Find the mapped output covering `pos` and its logical geometry in one pass.
    pub(crate) fn output_at(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(&smithay::output::Output, Rectangle<i32, Logical>)> {
        self.space.outputs().find_map(|o| {
            let geo = self.space.output_geometry(o)?;
            geo.to_f64().contains(pos).then_some((o, geo))
        })
    }

    /// `grid_w` is [`crate::barhide::grid_weight`] for `output`, taken before
    /// `layers` was locked.
    #[allow(clippy::too_many_arguments)]
    fn chrome_surface_under_in(
        &self,
        output: &smithay::output::Output,
        output_geo: Rectangle<i32, Logical>,
        layers: &smithay::desktop::LayerMap,
        buckets: &crate::popuporder::LayerBuckets<'_>,
        pos: Point<f64, Logical>,
        has_popups: bool,
        grid_w: f64,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        // Bars a fullscreen window covers take no input. While they slide in or
        // out they are hit where they are drawn (`crate::barhide`). So are the
        // bars the app grid pushes away.
        let bars_hidden = crate::barhide::hidden(self, output);
        let screen = output_geo.size;
        let surface_type = if has_popups {
            WindowSurfaceType::ALL
        } else {
            WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE
        };
        let drawn_at =
            |kind: WlrLayer, l: &WlrDesktopLayerSurface, geo: Rectangle<i32, Logical>| {
                if kind == WlrLayer::Top {
                    let away = crate::barhide::hidden_with_grid(l, bars_hidden, grid_w);
                    self.reveal.place(l, geo, screen, away).0
                } else {
                    geo.loc
                }
            };
        let layer_surface_under =
            |layer: &WlrDesktopLayerSurface, layer_loc: Point<i32, Logical>| {
                layer
                    .surface_under(
                        pos - output_geo.loc.to_f64() - layer_loc.to_f64(),
                        surface_type,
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
        let skip_grid = !self.overview.app_grid || self.overview_moving();
        let local = pos - output_geo.loc.to_f64();
        let under = |pass: crate::popuporder::ChromePass, grid: bool| {
            let kind = pass.layer();
            buckets.on(pass).find_map(|l| {
                if self.reveal.hidden(l)
                    || self.magic.takes_no_input(l.namespace())
                    || (l.namespace() == crate::overview::GRID_NAMESPACE) != grid
                    || (kind == WlrLayer::Top
                        && crate::barhide::hidden_with_grid(l, bars_hidden, grid_w) >= 1.0)
                {
                    return None;
                }
                if crate::popuporder::is_lower_layer(kind) {
                    return crate::popuporder::lower_layer_popups(layers, l)
                        .find_map(|(popup, origin)| {
                            smithay::desktop::utils::under_from_surface_tree(
                                popup.wl_surface(),
                                local,
                                origin,
                                WindowSurfaceType::ALL,
                            )
                        })
                        .map(|(s, p)| (s, (p + output_geo.loc).to_f64()));
                }
                let geo = layers.layer_geometry(l)?;
                let loc = drawn_at(kind, l, geo);
                if has_popups {
                    let mut bbox = l.bbox_with_popups();
                    bbox.loc += loc;
                    if !bbox.to_f64().contains(local) {
                        return None;
                    }
                }
                layer_surface_under(l, loc)
            })
        };
        buckets
            .chrome_passes(has_popups)
            .filter(|pass| {
                let kind = pass.layer();
                (kind != WlrLayer::Top || bars_hidden < 1.0)
                    && (has_popups || !crate::popuporder::is_lower_layer(kind))
            })
            .find_map(|pass| under(pass, false))
            .or_else(|| {
                if skip_grid {
                    None
                } else {
                    under(crate::popuporder::ChromePass::All(WlrLayer::Overlay), true)
                }
            })
    }

    /// The surface (and its global location) under a given point, used for
    /// pointer focus. Hit-tests in the same z-order the output is composited:
    /// Layer chrome and popups, then windows, then the lower layer surfaces.
    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let (output, output_geo) = self.output_at(pos)?;
        let grid_w = crate::barhide::grid_weight(self, output);
        let layers = layer_map_for_output(output);
        let buckets = crate::popuporder::LayerBuckets::from_map_rev(&layers, |_| true);
        let has_popups = self.has_popups();

        if let Some(found) = self.chrome_surface_under_in(
            output, output_geo, &layers, &buckets, pos, has_popups, grid_w,
        ) {
            return Some(found);
        }

        // App windows.
        let win_surface_type = if has_popups {
            WindowSurfaceType::ALL
        } else {
            WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE
        };
        if let Some(found) = self.window_under(pos).and_then(|(window, location)| {
            window
                .surface_under(pos - location.to_f64(), win_surface_type)
                .map(|(s, p)| (s, (p + location).to_f64()))
        }) {
            return Some(found);
        }

        // The lower layers' popups were already checked above the windows.
        let lower_surface_type = WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE;
        let under = buckets.lower().find_map(|layer| {
            let layer_loc = layers.layer_geometry(layer)?.loc;
            layer
                .surface_under(
                    pos - output_geo.loc.to_f64() - layer_loc.to_f64(),
                    lower_surface_type,
                )
                .map(|(s, p)| (s, (p + layer_loc + output_geo.loc).to_f64()))
        });
        under
    }

    /// Only the layer chrome and popups under `pos`, the top slice of
    /// [`Self::surface_under`]. Stands alone because the overview needs it: while the
    /// overview owns the scene, chrome keeps normal input but windows must not.
    pub fn chrome_surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let (output, output_geo) = self.output_at(pos)?;
        let grid_w = crate::barhide::grid_weight(self, output);
        let layers = layer_map_for_output(output);
        let buckets = crate::popuporder::LayerBuckets::from_map_rev(&layers, |_| true);
        self.chrome_surface_under_in(
            output,
            output_geo,
            &layers,
            &buckets,
            pos,
            self.has_popups(),
            grid_w,
        )
    }

    /// Show/hide GNOME-dash layers (`reveal:overview` bars, `workspace-dash:*`) to match
    /// the overview: the bar keeps them mapped its side, but WE (un)map them from the
    /// output's LayerMap so they only draw AND only take input while the overview is
    /// showing, or while the layout is being edited. workspace-bar can't hide a layer surface itself — `set_visible(false)` on a
    /// mapped wlr-layer-shell toplevel drops its whole Wayland connection. Idempotent;
    /// safe to call on every overview toggle and on a dash's commit.
    pub fn reconcile_dash_layers(&mut self) {
        self.shared.agents.overview(self.overview.showing);
        if self.overview.showing || self.reveal.editing {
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
        if self.voice.grabs_pointer() {
            return None;
        }
        self.pointer_target(pos)
    }

    // The voice key reserves physical pointer events for ink. A checked
    // helper click still needs the desktop target between strokes.
    pub(crate) fn pointer_target(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        if self.locked() || self.agent_watch.is_some() {
            return None;
        }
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
        } else if self
            .snap_assist_rect()
            .is_some_and(|r| r.to_f64().contains(pos))
        {
            // The snap assist is drawn over everything there and takes the
            // pointer itself (`crate::snap`).
            None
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
    /// workspace-prompt and handed it only over the private control fd (see `spawn_prompt_ui`) —
    /// an untrusted app can't guess it, so it can't create a colliding layer surface to
    /// hijack the role. If the surface hasn't mapped yet the request is stashed in
    /// `pending_modal` and applied from `handle_layer_commit`; if *more than one* live
    /// surface claims the token (a leaked-secret squat attempt), the role is refused
    /// outright — failing closed (no grab) beats blessing the wrong client.
    pub fn set_modal(&mut self, ns: String, grant: bool) {
        if !grant {
            // `MODAL_OFF <token>` must prove identity: only the client that holds the
            // secret token owning the active (or pending) modal may clear it. Otherwise
            // any other control-channel holder (e.g. workspace-shot) could drop an unrelated
            // prompt's input isolation.
            if self.modal_ns.as_deref() == Some(&ns) || self.pending_modal.as_deref() == Some(&ns) {
                self.pending_modal = None;
                self.modal_ns = None;
                self.apply_modal(None);
            } else {
                tracing::warn!("MODAL_OFF token does not match the active modal; ignoring");
            }
            return;
        }
        // Locking ends the prompt, but what it sent before that can still arrive.
        // Granting it then would take the keyboard from the lock screen.
        if self.locked() {
            tracing::warn!("refusing MODAL grant: the screen is locked");
            return;
        }
        // A modal is EXCLUSIVE: once one is active (or pending), a grant for a different
        // namespace is refused. Channel scoping already stops a non-prompt channel from
        // sending MODAL at all; this is defence in depth and blocks a second workspace-prompt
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
                tracing::debug!(
                    namespace = loggable_namespace(&ns),
                    "modal role pending (surface not mapped yet)"
                );
                self.pending_modal = Some(ns);
            }
            _ => {
                tracing::warn!(
                    namespace = loggable_namespace(&ns),
                    "refusing modal role: multiple surfaces claim this namespace"
                );
                self.pending_modal = None;
                self.apply_modal(None);
            }
        }
    }

    /// Force-clear ALL modal state because the owning workspace-prompt process is gone (crash /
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
        // The process ends just after its channel. Until it is reaped it counts
        // as an open dialog, which keeps Voice off.
        let mut tries = 20;
        let again = Duration::from_millis(50);
        let _ = self
            .loop_handle
            .insert_source(Timer::from_duration(again), move |_, _, data| {
                data.state.reap_launchers();
                tries -= 1;
                if tries == 0 || data.state.prompt_child.is_none() {
                    TimeoutAction::Drop
                } else {
                    TimeoutAction::ToDuration(again)
                }
            });
        if self.memory.token.as_ref() == Some(&token) {
            self.yield_memory_prompt();
        }
        if matches!(&self.pending_confirm, Some((_, expected)) if *expected == token) {
            if let Some((reply, _)) = self.pending_confirm.take() {
                let _ = reply.try_send("cancel".to_string());
            }
        }
    }

    /// Core-side deadline backstop for a HUNG prompt. workspace-prompt has its own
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
            "workspace-prompt exceeded the Core deadline while holding the modal;              force-cancelling and releasing the grab"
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

    /// Route workspace-prompt's reported decision (`RESULT <choice> <ns>`) to the awaiting caller.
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
        if self.modal_claimed && choice == "cancel" {
            self.memory.keep(&ns);
        }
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
        if self.locked() {
            return;
        }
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
                tracing::warn!(
                    namespace = loggable_namespace(&ns),
                    "refusing modal role: multiple surfaces claim this namespace"
                );
                self.pending_modal = None;
            }
        }
    }

    /// Set/clear `self.modal` and move the keyboard grab accordingly. The role is what
    /// `pointer_surface_under` and `refresh_layer_keyboard_focus` consult to force all
    /// input to the modal (or, on clear, hand focus back).
    pub(crate) fn apply_modal(&mut self, surface: Option<WlSurface>) {
        let had = self.modal.is_some();
        // A RE-grant of the surface already holding the role is not a transition:
        // running the grab-revocation below again would needlessly drop a popup or
        // drag INSIDE the modal. Only a real change (None -> modal, or a different
        // surface) tears down pre-existing grabs.
        let regrant = had && self.modal.as_ref() == surface.as_ref();
        self.modal = surface.filter(|s| s.alive());
        // A system modal ends any pointer lock or confinement.
        self.constraint_queue_refresh();
        if self.modal.is_some() && !regrant {
            self.agent_cancel();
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
            self.cancel_switcher();
            // The snap assist would sit under the modal, still taking clicks.
            self.snap_assist_dismiss();
            // A touchpad gesture in flight stops too: a shell swipe springs back
            // instead of sliding or changing the overview behind the prompt, and
            // an app's gesture gets a cancelled end.
            self.gesture_abort();
            if let Some(pointer) = self.seat.get_pointer() {
                if let Some(start_data) = pointer.grab_start_data() {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    let time = self.start_time.elapsed().as_millis() as u32;
                    // This release ends the grab, it is not a drop: a Chill move
                    // must not push neighbours aside for it.
                    self.ending_grab = true;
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
                    self.ending_grab = false;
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
                // A dialog can claim the modal before its layer gets a focus
                // pass. Save the previous toplevel for the normal layer restore.
                if self.focused_layer.is_none() && self.on_demand_layer.is_none() {
                    self.focus_before_layer = keyboard.current_focus();
                    self.focused_layer = Some(modal.clone());
                }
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
        if had && self.modal.is_none() {
            // A workspace that had to wait for the prompt goes now.
            self.ensure_workspace_invariant();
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
        self.layout_output()
            .and_then(|o| self.layout_area_of(&o))
            .unwrap_or_else(|| LayoutArea::new(self.non_exclusive_geometry()))
    }

    /// Whether a layout on the active workspace is mid-animation (a Smeary view
    /// glide): the render loops then re-arrange and keep painting until it settles.
    /// Only an arrange ends it, so the layout of a screen that shows a copy of another one,
    /// which gets none, does not count.
    pub fn layout_anim_active(&self) -> bool {
        let Some(ws) = self.workspaces.get(self.active_workspace) else {
            return false;
        };
        let mut moving = ws.layouts.iter().filter(|(_, l)| l.anim_active());
        moving.any(|(name, _)| self.layout_outputs().iter().any(|o| o.name() == *name))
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
            // `focus_changed` holds Smithay's keyboard mutex.
            self.arrange_all_in_callback();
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
        let preview = self.with_layout_on(&out, |layout, space, area| {
            layout.drop_target(space, area, pos)
        });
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

    /// The output `window` belongs to: the one containing the centre of its geometry,
    /// or the one whose strip it is in. A window straddling two screens has ONE owner,
    /// so it cannot be laid out twice.
    pub fn output_name_for_window(&self, window: &Window) -> String {
        self.output_under_window(window)
            .unwrap_or_else(|| self.layout_output_name())
    }

    /// The name of the output the window's CENTRE sits on, or `None` when it sits on
    /// no output at all. Unlike [`Self::output_name_for_window`] this does not fall
    /// back to the primary, so a caller can tell "somewhere else" from "nowhere". A
    /// window in a strip is on the strip's screen, wherever it is scrolled to.
    pub fn output_under_window(&self, window: &Window) -> Option<String> {
        let loc = self.space.element_location(window)?;
        if let Some(name) = self.strip_screen(window, loc) {
            return Some(name.to_string());
        }
        let size = window.geometry().size;
        let centre = loc + Point::<i32, Logical>::from((size.w / 2, size.h / 2));
        self.space
            .outputs()
            .find(|o| {
                !self.displays.mirrors.contains_key(&o.name())
                    && self
                        .space
                        .output_geometry(o)
                        .is_some_and(|g| g.contains(centre))
            })
            .map(|o| o.name())
    }

    /// The screen whose layout takes `window`, see [`Self::screen_at`].
    pub(crate) fn screen_to_join(&self, window: &Window) -> Option<String> {
        self.screen_at(window, self.space.element_location(window)?)
    }

    /// The live screen whose strip has `window` in a lane at `loc`
    /// ([`crate::layout::strip_of`]).
    pub(crate) fn strip_screen(&self, window: &Window, loc: Point<i32, Logical>) -> Option<&str> {
        let id = crate::layout::window_state(window)?.id;
        let name = crate::layout::strip_of(&self.workspaces, id, loc)?;
        let live = self.space.outputs().any(|o| o.name() == *name);
        (live && !self.displays.mirrors.contains_key(name)).then_some(name)
    }

    /// The place `loc` of `window`, inside its screen if a strip has scrolled it past the
    /// edge. For a window that leaves the strip.
    pub(crate) fn unscrolled(
        &self,
        window: &Window,
        loc: Point<i32, Logical>,
    ) -> Point<i32, Logical> {
        let screen = self.strip_screen(window, loc);
        let screen = screen.and_then(|name| self.space.outputs().find(|o| o.name() == name));
        let Some(geo) = screen.and_then(|o| self.space.output_geometry(o)) else {
            return loc;
        };
        let size = crate::layout::planned_size(window);
        crate::screenfit::moved_inside(Rectangle::new(loc, size), geo).loc
    }

    /// The strips of workspace `idx` on the screens that `goes` picks are about to go: puts
    /// the windows in their lanes inside their screen (`crate::layout::unscroll`).
    pub(crate) fn unscroll(&mut self, idx: usize, goes: impl Fn(&Self, &str) -> bool) {
        let open = (idx == self.active_workspace).then_some(0);
        for output in self.layout_outputs() {
            let name = output.name();
            if let (true, Some(geo)) = (goes(self, &name), self.space.output_geometry(&output)) {
                let ws = std::slice::from_mut(&mut self.workspaces[idx]);
                crate::layout::unscroll(ws, &mut self.space, open, &name, geo, None);
            }
        }
    }

    /// Whether the screen `name` shows `window` where it lies. A strip ends at the edge
    /// of its screen; any other window hangs over onto the next one. A mirror shows what
    /// its source shows.
    pub fn shown_on(&self, window: &Window, name: &str) -> bool {
        let loc = self.space.element_location(window);
        let strip = loc.and_then(|loc| self.strip_screen(window, loc));
        let source = self.displays.mirror_source(name);
        strip.is_none_or(|screen| screen == source.map_or(name, String::as_str))
    }

    /// The rectangle of `window`, if a part of it is to be seen on `output`.
    pub fn shown_rect(&self, window: &Window, output: &Output) -> Option<Rectangle<i32, Logical>> {
        let rect = self.space.element_geometry(window)?;
        let screen = self.space.output_geometry(output)?;
        (rect.overlaps(screen) && self.shown_on(window, &output.name())).then_some(rect)
    }

    /// The top window that is shown at `pos`, and where its surface starts.
    /// `Space::element_under` also finds one that a strip scrolled over this screen.
    pub fn window_under(&self, pos: Point<f64, Logical>) -> Option<(&Window, Point<i32, Logical>)> {
        use smithay::desktop::space::SpaceElement;
        let found = self.space.element_under(pos)?;
        let on = self.output_name_at(pos);
        if self.shown_on(found.0, &on) {
            return Some(found);
        }
        let mut windows = self.space.elements().rev();
        windows.find_map(|w| {
            let at = self.space.element_location(w)? - w.geometry().loc;
            let hit = self.space.element_bbox(w)?.to_f64().contains(pos)
                && SpaceElement::is_in_input_region(w, &(pos - at.to_f64()))
                && self.shown_on(w, &on);
            hit.then_some((w, at))
        })
    }

    /// The screen a window fullscreens or maximises ONTO: the one under its centre
    /// (`output_name_for_window` — the ownership rule the layouts use, not "any
    /// screen its bbox overlaps": a client-side shadow reaching onto the next monitor
    /// sent a video fullscreen there), else the first live output. `None` only with
    /// no output at all. Resolve it ONCE, before a `fullscreen_to_new_workspace`
    /// move: the move remaps the window at the home's origin while it still has its
    /// old size, and a window wider than twice a portrait side screen then has its
    /// centre on the neighbouring primary — re-asking afterwards sized the
    /// fullscreen for the wrong monitor.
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

    /// Move `window`, which is hidden, to `loc`: it is there once its workspace is shown.
    pub(crate) fn move_stashed(&mut self, window: &Window, loc: Point<i32, Logical>) {
        let mut stashed = self.workspaces.iter_mut().flat_map(|ws| &mut ws.stashed);
        if let Some(entry) = stashed.find(|(w, _)| w == window) {
            entry.1 = loc;
        }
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
        self.arrange(false);
    }

    /// [`Self::arrange_all`] from inside a callback of a pointer grab or `focus_changed`,
    /// where Smithay holds the pointer or the keyboard.
    pub(crate) fn arrange_all_in_callback(&mut self) {
        self.arrange(true);
    }

    /// `in_callback`: Smithay holds the pointer or the keyboard, and whoever touches
    /// it again waits for ever.
    fn arrange(&mut self, in_callback: bool) {
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        self.mark_inhibitors_dirty();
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
        let orphans: Vec<(Window, String, bool)> = self
            .space
            .elements()
            .filter_map(|w| {
                let id = crate::layout::window_state(w).map(|s| s.id)?;
                let (_, dead) = self.workspaces[idx]
                    .layouts
                    .iter()
                    .find(|(name, l)| !live.contains(*name) && l.tracks(id))?;
                Some((w.clone(), self.screen_to_join(w)?, dead.floats(id)))
            })
            .collect();
        let moved_in = !orphans.is_empty();
        // A layout that is about to be replaced does not get a window that the new one would
        // not find, because its middle is still outside of the screen. It waits for that
        // one.
        let (waiting, orphans): (Vec<_>, Vec<_>) = orphans.into_iter().partition(|(w, on, _)| {
            let ws = &self.workspaces[idx];
            let stale = |have: &_| *have != self.kind_for_output(idx, ws.kind, on);
            !in_callback
                && ws.kinds.get(on).is_some_and(stale)
                && self.output_under_window(w).is_none()
        });
        self.take_over(&orphans);
        // Prune the ACTIVE workspace only. An inactive workspace's windows are
        // stashed, not mapped, so they cannot be handed over here; its dead layout
        // stays until that workspace is activated, when the step above finds the
        // windows still tracked by a layout no live output owns and adopts them.
        // Bounded: a workspace is pruned the first time it is arranged.
        self.workspaces[idx].retain_outputs(&live);
        // Fullscreen and maximised windows that something moved without sizing them
        // (an unplug, a stash restored onto another screen) cover their own screen
        // again before ownership is decided: until then their size is another
        // screen's, and they hang over onto the neighbour (`crate::screenfit`).
        self.refit_screen_filling();
        // Before laying anything out: make sure each window belongs to the screen it
        // is on. Arranging first would just re-confirm a stray window's old tile.
        self.reconcile_window_outputs();
        // Every arrange decides afresh which windows a stack covers; a layout that
        // has no stacks (floating) must not inherit a stale flag from one that did.
        for window in self.space.elements() {
            crate::layout::set_covered(window, false);
        }
        self.main_screen = self.layout_output_name();
        self.reclaim_side_screen_stashes();
        self.leave_side_screen_homes();
        let new_layouts = self.refresh_screen_kinds(in_callback);
        let rebuilt = !new_layouts.is_empty();
        if !waiting.is_empty() || rebuilt {
            let mut waiting = waiting;
            if rebuilt {
                waiting.extend(self.left_out(&waiting));
            }
            let waiting: Vec<_> = waiting
                .into_iter()
                .filter(|(w, _, _)| {
                    let id = crate::layout::window_state(w).map(|s| s.id);
                    let mut layouts = self.workspaces[idx].layouts.values();
                    let held = id.is_some_and(|id| layouts.any(|l| l.tracks(id)));
                    !held && self.space.element_location(w).is_some()
                })
                .collect();
            self.take_over(&waiting);
            // Its new layout puts a maximised one at the edge of the working area.
            self.refit_screen_filling();
        }
        // Which windows carry a floating mark before the layouts run: a tiled arrange
        // that takes one into its tree re-marks it, and Windows1 has to hear of that
        // too (see `marks_changed` below).
        let marked_floating: std::collections::HashSet<crate::layout::WinId> = self
            .space
            .elements()
            .filter_map(crate::layout::window_state)
            .filter(|s| matches!(s.placement, crate::layout::Placement::Floating))
            .map(|s| s.id)
            .collect();
        // A screen changed under the snapped windows (a new resolution, scale or
        // position, a bar, an unplug that moved them, while their workspace was
        // hidden or a window was minimised): fit them again before the layouts
        // run, so a layout and the sweep below see the snaps where they hold.
        let refitted = self.snap_refit_all();
        for output in self.layout_outputs() {
            let name = output.name();
            self.with_layout_on(&name, |layout, space, area| layout.arrange(space, area));
        }
        self.keep_tile_in_hand();
        self.reveal.windows_changed = true;
        // The tiled states follow OWNERSHIP, decided here where every layout is
        // visible: a window no tiled tree tracks is a float — on a floating screen
        // (whose layout tracks nothing), a tile unstashed or rebuilt into one, the
        // maximise home — and sheds them; a window a tiled tree tracks keeps them,
        // even while its committed centre still lies on the screen it came from (a
        // hand-over in flight, `reconcile_exempt`), which a geometry sweep on that
        // screen got wrong. The shed is a no-op configure once clear; the
        // placement mark is repaired below, with one exception.
        let idx = self.active_workspace;
        // One pass splits floats from tiles. A window without layout state counts
        // as a tile here, as before.
        let (floats, tiles): (Vec<Window>, Vec<Window>) =
            self.space.elements().cloned().partition(|w| {
                let Some(id) = crate::layout::window_state(w).map(|s| s.id) else {
                    return false;
                };
                !self.workspaces[idx]
                    .layouts
                    .values()
                    .any(|l| l.tracks(id) && !l.floats(id))
            });
        // A tile is never snapped: a window tiled by any path (Super+F, a mode
        // change, a rebuilt layout) loses its snap record here, so a later return
        // to floating at the same origin does not bring the snap back.
        for window in &tiles {
            self.snap_forget_tile(window);
        }
        let mut marks_changed = self.space.elements().any(|w| {
            crate::layout::window_state(w).is_some_and(|s| {
                marked_floating.contains(&s.id)
                    && matches!(s.placement, crate::layout::Placement::Tiled(_))
            })
        });
        for window in &floats {
            // A window still where an edge snap put it keeps that snap's tiled
            // states (`crate::snap`); every other float sheds them.
            if !self.snap_keep_states(window) {
                crate::layout::shed_tiled_states(window);
            }
            // The placement mark follows, for ORDINARY floats: a workspace switched to
            // Floating must report its windows as floats and rebuild them as such
            // later. Not for a tile parked in its maximise/fullscreen home —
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
        if marks_changed || refitted {
            // Windows1 reports the mark and a refitted window's place: a layout switched
            // to Floating must say so, and one switched back to tiling must say that —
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
        if rebuilt {
            self.hold_tiles();
            self.note_new_layouts(&new_layouts);
        }
        // Windows moved under a pointer that did not: the next click must go to what is
        // under it now, as after a layout swap.
        if rebuilt {
            self.refresh_pointer_focus();
        } else if moved_in {
            self.snap_refresh_pointer_soon();
        }
    }

    /// Where the layouts have every window now: a window whose rectangle moved
    /// since the last pass glides there over the next frames instead of
    /// snapping. Called after every arrangement, and after a new window's map,
    /// which reflows its neighbours without a full pass.
    pub fn note_windows_placed(&mut self) {
        let placed = self.placed_windows();
        self.polish.note_arranged(&placed);
        if self.window_animations() {
            // The next frame notices the moves and starts the glides.
            self.queue_redraw();
        }
    }

    /// Every mapped window with the rectangle the layouts have for it now.
    fn placed_windows(
        &self,
    ) -> Vec<(
        crate::layout::WinId,
        smithay::utils::Rectangle<i32, smithay::utils::Logical>,
    )> {
        self.space
            .elements()
            .filter_map(|w| {
                Some((
                    crate::layout::window_state(w)?.id,
                    self.space.element_geometry(w)?,
                ))
            })
            .collect()
    }

    /// The overview drew the windows instead of the 1:1 scene, at the places
    /// the layouts have for them: the scene's next glide starts from there.
    /// See [`crate::scene::Polish::follow_layout`].
    pub fn note_windows_drawn_in_place(&mut self) {
        let placed = self.placed_windows();
        self.polish.follow_layout(&placed);
    }

    /// Whether windows animate: the `windows.animations` setting, unless the
    /// session runs with reduced animations.
    pub fn window_animations(&self) -> bool {
        crate::scene::windows_config().animations && !self.reduced_animations
    }

    /// The work area of the output named `output_name`, falling back to the layout
    /// output's when that output is gone.
    pub fn work_area_for(&self, output_name: &str) -> LayoutArea {
        self.space
            .outputs()
            .find(|o| o.name() == output_name)
            .and_then(|o| self.layout_area_of(o))
            .unwrap_or_else(|| self.area())
    }

    /// Where a window the user maximises on `output_name` goes: its work area,
    /// less `layout.edgeMargin` all round while `layout.maximizeGap` is on.
    /// Fullscreen never uses this.
    pub fn maximize_area_for(&self, output_name: &str) -> Rectangle<i32, Logical> {
        maximize_area(self.work_area_for(output_name).rect)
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

    /// The size `window` is about to have.
    pub(crate) fn size_to_come(&self, window: &Window) -> Size<i32, Logical> {
        crate::layout::size_to_come(&self.reconcile_exempt, window)
    }

    /// The screen a STASHED window is on. A stash entry carries a global location and no
    /// output of its own, so ownership is decided the same way as for live windows: the
    /// screen whose strip it is in, or the one its centre lands on. One in
    /// `reconcile_exempt` was put there for a size it has not drawn yet, and goes by that.
    pub fn stash_screen(&self, window: &Window, loc: Point<i32, Logical>) -> String {
        self.screen_at(window, loc)
            .unwrap_or_else(|| self.layout_output_name())
    }

    /// The screen `window` belongs to at `loc`, or `None` if it is on none there. A large one
    /// can reach past the edge of a smaller screen with its middle. Then it is the one that
    /// has its top left corner, which stays on a screen when a monitor goes
    /// (`udev::shifted_into`). One that fills its screen always goes by that corner, as in
    /// `crate::screenfit`.
    pub(crate) fn screen_at(&self, window: &Window, loc: Point<i32, Logical>) -> Option<String> {
        if let Some(name) = self.strip_screen(window, loc) {
            return Some(name.to_string());
        }
        let on = |at: Point<i32, Logical>| {
            let mut outputs = self.space.outputs();
            let output = outputs.find(|o| {
                !self.displays.mirrors.contains_key(&o.name())
                    && self
                        .space
                        .output_geometry(o)
                        .is_some_and(|g| g.contains(at))
            });
            output.map(|o| o.name())
        };
        let held = crate::layout::held_size(&self.reconcile_exempt, window);
        let size = held.unwrap_or_else(|| crate::layout::chill::size_ahead(window));
        let middle = loc + Point::from((size.w / 2, size.h / 2));
        let fills = crate::screenfit::fill_of(window).is_some();
        let (first, then) = if fills { (loc, middle) } else { (middle, loc) };
        on(first).or_else(|| on(then))
    }

    /// Who gets the keyboard for `window`: itself, or the one above it in `stack` that is
    /// fullscreen on its screen and hides it. Nobody while its app shows no picture.
    pub(crate) fn typed_in(&self, stack: &[Window], window: &Window) -> Option<Window> {
        let drawn = crate::switcher::window_has_buffer;
        let at = stack.iter().position(|w| w == window && drawn(w))?;
        let screen = self.shown_screen(window);
        let hides = |other: &&Window| {
            let full = crate::layout::is_fullscreen(other) && drawn(other);
            full && self.shown_screen(other) == screen
        };
        stack[at..]
            .iter()
            .rev()
            .find(hides)
            .or(Some(window))
            .cloned()
    }

    /// The screen that the MAPPED `window` belongs to: a tile to the one whose layout has it,
    /// also while its app still draws it wider than that.
    pub(crate) fn shown_screen(&self, window: &Window) -> String {
        let id = crate::layout::window_state(window).map(|s| s.id);
        let id = id.filter(|_| crate::screenfit::fill_of(window).is_none());
        let mut layouts = self.workspaces[self.active_workspace].layouts.iter();
        // A screen that has just become a copy of another one can still have its layout.
        let own = |name: &String| !self.displays.mirrors.contains_key(name);
        let tile = |id| {
            layouts.find(|(name, layout)| own(name) && layout.tracks(id) && !layout.floats(id))
        };
        let tile = id.and_then(tile);
        tile.map(|(name, _)| name.to_string()).unwrap_or_else(|| {
            let loc = self.space.element_location(window).unwrap_or_default();
            self.stash_screen(window, loc)
        })
    }

    /// Whether a STASHED window belongs to `output_name`.
    pub fn stash_belongs_to(
        &self,
        window: &Window,
        loc: Point<i32, Logical>,
        output_name: &str,
    ) -> bool {
        self.stash_screen(window, loc) == output_name
    }

    /// Whether `window` is on the main screen, so that it belongs to a workspace with
    /// `layout.workspacesOnlyOnPrimary`. A window with a workspace of its own sits in
    /// the corner of its screen, and one that waits for its own screen
    /// (`crate::screenreturn`) was put inside this one. Their size can still be
    /// another screen's, with the centre on the next one, so their corner counts too.
    pub fn lives_on_main(&self, window: &Window) -> bool {
        let loc = self.space.element_location(window).unwrap_or_default();
        self.lives_on_main_at(window, loc)
    }

    /// [`Self::lives_on_main`] for a window that goes back to `loc`.
    fn lives_on_main_at(&self, window: &Window, loc: Point<i32, Logical>) -> bool {
        if self.stash_belongs_to(window, loc, &self.layout_output_name()) {
            return true;
        }
        let corner = self.strip_screen(window, loc).is_none()
            && crate::layout::window_state(window).is_some_and(|s| {
                self.fullscreen_origins.contains_key(&s.id) || self.away.contains_key(&s.id)
            });
        let main = self.layout_output();
        let main = main.and_then(|o| self.space.output_geometry(&o));
        corner && main.is_some_and(|m| m.contains(loc))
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
        self.hand_window_to_output_as(window, output_name, None)
    }

    /// [`Self::hand_window_to_output`]; `floats_hint` answers "was it floating?" when
    /// no layout of the active workspace tracks the window but the caller knows from
    /// a stale claim it has just removed (see `end_floating_move`).
    pub fn hand_window_to_output_as(
        &mut self,
        window: &Window,
        output_name: &str,
        floats_hint: Option<bool>,
    ) -> bool {
        self.hand_window_to_spot(window, output_name, floats_hint, None)
    }

    /// [`Self::hand_window_to_output_as`] for a window that had its tile there at `spot`. The
    /// next arrange places it.
    pub(crate) fn hand_window_to_spot(
        &mut self,
        window: &Window,
        output_name: &str,
        floats_hint: Option<bool>,
        spot: Option<&crate::layout::Spot>,
    ) -> bool {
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
        // A window NO layout tracks came from a screen whose layout floats everything
        // (Floating, Rio), which says nothing about this window: decide it the way a
        // rebuild from such a layout does (see `layout::window_rule_floats`). Calling
        // it a tile, as before, tiled pinned apps and the user's own floats.
        let source = crate::layout::tracked_floats(
            others
                .iter()
                .filter_map(|name| self.workspaces[idx].layout(name)),
            id,
        );
        let was_floating = source
            .or(floats_hint)
            .unwrap_or_else(|| crate::layout::window_rule_floats(window));
        for name in others {
            if let Some(layout) = self.workspaces[idx].layouts.get_mut(&name) {
                layout.forget(window);
            }
        }
        let w = window.clone();
        let spot = spot.filter(|_| !was_floating);
        // The user can have gone to another tab or lane meanwhile. That one is in view.
        let typed_in = spot.and_then(|_| self.focused_window_id());
        self.with_layout_on(output_name, |layout, space, area| {
            if !spot.is_some_and(|spot| layout.put_back(id, spot, true)) {
                layout.adopt(space, area, w, was_floating)
            } else if let Some(id) = typed_in {
                layout.focus(id);
            }
        });
        // A screen without workspaces has no home for it. One whose own screen is gone
        // for now keeps it, for when that screen is back.
        if layout_config().workspaces_only_on_primary
            && output_name != self.layout_output_name()
            && !self.away.contains_key(&id)
        {
            self.leave_home(window);
        }
        // The hand-over decides where the window lives until the client has committed
        // its new size; reconcile must not re-file it by the stale centre meanwhile.
        // Set HERE so every hand-over + arrange_all path is covered — a tile drop, an
        // overview drop across screens — not just the one that was reported.
        let drawn = window.geometry().size;
        // A tile gets its size from the layout, some only at the next arrange. A float can
        // keep its own, and the one it was asked for last can be an old one.
        let layout = self.workspaces[idx].layout(output_name);
        let tile = layout.is_some_and(|l| l.tracks(id) && !l.floats(id));
        let ahead = crate::layout::chill::size_ahead(window) != drawn;
        let sized = tile
            || ahead
            || crate::layout::planned_size(window) != drawn
            || self.reconcile_exempt.get(&id).is_some_and(|h| h.sized);
        let held = crate::layout::Held {
            drawn,
            sized,
            old_picture: ahead && !tile,
        };
        self.reconcile_exempt.insert(id, held);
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
        // Which screen is the main one can still change back. The workspace of a window
        // that left it would be gone by then.
        if !layout_config().workspaces_only_on_primary || self.unconfirmed.is_some() {
            return;
        }
        let active = self.active_workspace;
        let mut back = Vec::new();
        for i in 0..self.workspaces.len() {
            if i == active {
                continue;
            }
            let mut keep = Vec::new();
            for (w, loc) in std::mem::take(&mut self.workspaces[i].stashed) {
                if w.alive() && !self.lives_on_main_at(&w, loc) {
                    // Its place among the tiles there, before the first of them leaves.
                    let id = crate::layout::window_state(&w).map(|s| s.id);
                    let mut layouts = self.workspaces[i].layouts.values();
                    let spot = id.and_then(|id| layouts.find_map(|l| l.tile_spot(id)));
                    back.push((w, loc, spot));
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
        // window the user is typing in.
        let top = self.space.elements().last().cloned();
        for (w, loc, spot) in back {
            let id = crate::layout::window_state(&w).map(|s| s.id);
            // What it was doing where it came from — read BEFORE any layout forgets
            // it: the inactive workspace's side layout is the only one that knows,
            // and a floating window adopted as tiled would join the tree.
            let was_floating = id.is_some_and(|id| {
                self.workspaces
                    .iter()
                    .any(|ws| ws.layouts.values().any(|l| l.tracks(id) && l.floats(id)))
            });
            // The same goes for its screen: only the strip it is in knows that one while it
            // is out of view.
            let name = self.stash_screen(&w, loc);
            let loc = self.unscrolled(&w, loc);
            // Whatever an inactive workspace's side layout remembered about it is
            // stale by construction (side layouts travel with the active workspace
            // and replace what the target held): forget it everywhere first.
            for ws in &mut self.workspaces {
                for layout in ws.layouts.values_mut() {
                    layout.forget(&w);
                }
            }
            self.space.map_element(w.clone(), loc, false);
            let adopted = w.clone();
            self.with_layout_on(&name, |layout, space, area| {
                let spot = id.zip(spot.as_ref());
                if !spot.is_some_and(|(id, spot)| layout.put_back(id, spot, true)) {
                    layout.adopt(space, area, adopted, was_floating)
                }
            });
            self.snap_keep_origin(&w, &name, loc);
            tracing::info!(
                output = %name,
                "workspaces-only-on-primary: reclaimed a window stashed on a side screen"
            );
        }
        if let Some(top) = top {
            self.space.raise_element(&top, false);
        }
        self.queue_redraw();
    }

    /// A layout that arranges puts the tile in the user's hand into its place too, a strip in
    /// every picture of a glide. Puts it back into the hand, on top of the others. One that
    /// fills the screen by now stays there.
    pub(crate) fn keep_tile_in_hand(&mut self) {
        let Some((id, at)) = self.tile_in_hand else {
            return;
        };
        let held = |w: &&Window| crate::layout::window_state(w).is_some_and(|s| s.id == id);
        let window = self.space.elements().find(held).cloned();
        if let Some(window) = window.filter(|w| crate::screenfit::fill_of(w).is_none()) {
            self.space.map_element(window, at, false);
        }
    }

    /// The windows that no layout has after screens got new ones, besides `waiting`: the middle of
    /// a large window can be on no screen. Each with the screen it belongs to, and whether it
    /// floats there.
    fn left_out(&self, waiting: &[(Window, String, bool)]) -> Vec<(Window, String, bool)> {
        let ws = &self.workspaces[self.active_workspace];
        let new = self.space.elements().filter_map(|w| {
            let id = crate::layout::window_state(w)?.id;
            if ws.layouts.values().any(|l| l.tracks(id)) || waiting.iter().any(|(o, ..)| o == w) {
                return None;
            }
            if self.snap_stays_home(w) {
                return None; // as in `reconcile_window_outputs`
            }
            let on = self.screen_to_join(w)?;
            let parked = self.fullscreen_origins.contains_key(&id);
            let floats = crate::layout::undecided_floats(parked, Some(w));
            let kind = self.kind_for_output(self.active_workspace, ws.kind, &on);
            kind.tracks_windows().then(|| (w.clone(), on, floats))
        });
        new.collect()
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
                if self.reconcile_exempt.contains_key(&id) {
                    return None; // the drop decided; its committed size is not yet the truth
                }
                if self.tile_in_hand.is_some_and(|(held, _)| held == id) {
                    return None; // the drop decides
                }
                // A snap whose screen moved (outputs rearranged, the window did
                // not) belongs to the screen it was snapped on: the refit right
                // after this puts it back there.
                if self.snap_stays_home(w) {
                    return None;
                }
                // A window whose centre is over NO output is mid-move, off to the side,
                // or on a screen that just went away. `output_name_for_window` answers
                // "the primary" for those, and acting on that answer would drag windows
                // onto the primary that nobody asked to move.
                let on = self.output_under_window(w)?;
                let holds = |on: &str| {
                    let layout = self.workspaces[idx].layout(on);
                    layout.is_some_and(|l| l.tracks(id))
                };
                if holds(&on) {
                    return None; // already this screen's window
                }
                // Only move a window that some OTHER screen is holding. "This layout
                // does not track it" is not evidence of anything on its own: a purely
                // floating layout tracks nothing at all by design, and treating that as
                // misfiled would re-map every floating window on every single arrange,
                // rewriting z-order each time.
                let misfiled = self.workspaces[idx]
                    .layouts
                    .iter()
                    .any(|(name, l)| name.as_str() != on && l.tracks(id));
                if !misfiled {
                    return None;
                }
                // Its app may have yet to draw the size it was asked for. The right one of two
                // tiles that was maximised before reaches over the edge until then. One that a
                // returned monitor put back starts on that monitor, not on the one that holds it.
                let at = self.space.element_location(w)?;
                let size = crate::layout::planned_size(w);
                let middle = at + Point::from((size.w / 2, size.h / 2));
                let stays = self.layout_outputs().iter().any(|o| {
                    let geo = self.space.output_geometry(o);
                    geo.is_some_and(|g| g.contains(at) && g.contains(middle)) && holds(&o.name())
                });
                (!stays).then(|| (w.clone(), on))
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
        // By the window's CENTRE or its strip (`stash_screen`), not its top-left. A
        // floating window straddling two screens has its corner on one and its body on
        // the other, and ownership everywhere else in the compositor
        // (output_name_for_window) is decided by the centre. Using the corner here
        // adopted such a window into the wrong layout and made it jump on the next
        // arrange.
        let name = self.stash_screen(window, loc);
        if name.is_empty() {
            return self.pointer_layout_target();
        }
        self.layout_target_named(name)
    }

    /// The layout target for a BRAND-NEW window. In order:
    ///
    /// 1. A dialog opens on its parent's screen.
    /// 2. An app the shell launched opens on the screen the launch came from, for
    ///    a few seconds after the launch (`launch_screens`).
    /// 3. Every other window opens on the screen under the pointer.
    ///
    /// Key presses play no part, because each older rule that used the keyboard
    /// failed on a real desk. The focused window's screen sent every launch to
    /// wherever an editor held the keyboard: clicking the launcher on the main
    /// screen still opened the app on the side monitor, because focus had gone
    /// back to the editor by the time the app mapped. The screen of the last
    /// input, pointer or key, did the same when the user typed into an app on one
    /// screen with the mouse resting on the other. The pointer alone sent a
    /// launch typed into the launcher on the main screen to the screen where the
    /// cursor rested. The launch record covers that case: the launcher, the app
    /// grid, the bar and the overview search each say which screen a launch came
    /// from.
    ///
    /// Only NEW windows use this. An existing window being re-homed goes through
    /// [`Self::layout_target_at`], which keeps the location it already has.
    pub fn new_window_layout_target(&self, window: &Window) -> (String, LayoutArea) {
        let parent = self.parent_screen(window);
        let client_pid = self.client_pid_of(window);
        self.new_window_target(parent, client_pid)
    }

    /// [`Self::new_window_layout_target`] for a window whose parent is on screen
    /// `parent` (None: no parent, or one on no screen) and whose client is
    /// process `client_pid` (0: unknown).
    pub(crate) fn new_window_target(
        &self,
        parent: Option<String>,
        client_pid: u32,
    ) -> (String, LayoutArea) {
        let live = |name: &String| {
            self.space.outputs().any(|o| o.name() == *name)
                && !self.displays.mirrors.contains_key(name)
        };
        if let Some(name) = parent.filter(live) {
            return self.layout_target_named(name);
        }
        if let Some(name) = self.launch_screen_of(client_pid).filter(live) {
            return self.layout_target_named(name);
        }
        self.pointer_layout_target()
    }

    /// The screen a recent shell launch of `client_pid`, or of one of its
    /// ancestors, came from.
    fn launch_screen_of(&self, client_pid: u32) -> Option<String> {
        if client_pid == 0 || self.launch_screens.is_empty() {
            return None;
        }
        self.launch_screens
            .screen_for(std::time::Instant::now(), |pid, start| {
                crate::windows::pid_descends_from(client_pid, pid, start)
            })
    }

    /// The screen whose layout holds `window`'s parent, when it is a dialog. The parent can be on
    /// a hidden workspace. One that is minimised is on no screen.
    pub(crate) fn parent_screen(&self, window: &Window) -> Option<String> {
        let parent = window.toplevel()?.parent()?;
        let is = |w: &Window| w.toplevel().is_some_and(|t| *t.wl_surface() == parent);
        let name = match self.space.elements().find(|w| is(w)) {
            Some(parent) => self.layout_output_for_window(parent),
            None => {
                let mut hidden = self.workspaces.iter().flat_map(|ws| &ws.stashed);
                let (parent, loc) = hidden.find(|(w, _)| is(w))?;
                self.stash_screen(parent, *loc)
            }
        };
        (!name.is_empty()).then_some(name)
    }

    /// The process behind `window`'s Wayland client, or 0 when unknown. For a
    /// window out of an AI workspace that is the app, not the worker that shows it.
    pub(crate) fn client_pid_of(&self, window: &Window) -> u32 {
        use smithay::reexports::wayland_server::Resource;
        if let Some(origin) = crate::agent_desk::origin(window) {
            return origin.pid;
        }
        let Some(toplevel) = window.toplevel() else {
            return 0;
        };
        let dh = &self.display_handle;
        dh.get_client(toplevel.wl_surface().id())
            .ok()
            .and_then(|c| c.get_credentials(dh).ok())
            .map_or(0, |c| c.pid.max(0) as u32)
    }

    /// Remember that process `pid` was launched from screen `output`, so its
    /// windows open there (see [`Self::new_window_layout_target`]). An empty or
    /// unknown `output` means the screen under the pointer now: a click on a bar
    /// or dock button is on that bar's screen, and the app should open there even
    /// if the pointer moves on while it starts.
    pub fn note_launch(&mut self, pid: u32, output: &str) {
        let output = if self.space.outputs().any(|o| o.name() == output)
            && !self.displays.mirrors.contains_key(output)
        {
            output.to_string()
        } else {
            self.pointer_layout_target().0
        };
        // The start time pins the pid to this process: a pid the kernel hands
        // out again later starts at another time.
        let Some(start) = crate::windows::proc_start_time(pid) else {
            return;
        };
        tracing::debug!(pid, output = %output, "launch: noted the screen it came from");
        crate::launchfail::started(pid);
        self.launch_screens
            .record_pid(pid, start, output, std::time::Instant::now());
    }

    /// Remember that a launch the Core is starting itself (the overview search)
    /// came from the screen under the pointer. The launch fills in the returned
    /// handle with its process once it has spawned.
    pub fn note_own_launch(&mut self) -> crate::launchscreen::LaunchedProcess {
        let output = self.pointer_layout_target().0;
        let now = std::time::Instant::now();
        // An app that already runs may bring its window forward instead of a new one.
        self.recent_inputs.expect_answer(now);
        self.launch_screens.record(output, now)
    }

    /// Pair an output NAME with its work area. One lookup, one answer.
    pub(crate) fn layout_target_named(&self, name: String) -> (String, LayoutArea) {
        let area = self.work_area_for(&name);
        (name, area)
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
        // The configurable tile gutter and edge margin ride along on every layout
        // pass. The TTL-cached read keeps a Settings change (`layout.gap`,
        // `layout.edgeMargin`) live within seconds without a config-watch thread.
        let spacing = layout_config();
        crate::layout::tiled::set_gap(spacing.gap);
        crate::layout::tiled::set_edge_margin(spacing.edge_margin);
        crate::layout::smeary::set_gap(spacing.gap);
        crate::layout::smeary::set_edge_margin(spacing.edge_margin);
        let idx = self.active_workspace;
        // Which kind this SCREEN uses: the workspace's own on the main screen, the
        // `layout.outputs` entry on the others. A layout already built in another
        // kind is left alone here and rebuilt by `arrange_all` (see
        // `refresh_screen_kinds`): this is called from render passes and grabs too,
        // where tearing a layout down under the caller is not an option.
        let want = self.kind_for_output(idx, self.workspaces[idx].kind, output_name);
        // Disjoint field borrows: `workspaces` and `space` are sibling fields, so both
        // can be borrowed mutably at once. The layout is created on demand for an
        // output that has not been laid out on yet.
        let space = &mut self.space;
        let layout = self.workspaces[idx].layout_mut_with(output_name, want);
        f(layout.as_mut(), space, area)
    }

    /// Hand each window to the layout of its new screen, with whether it floated before. A
    /// layout puts a tile it gets on top, also of a window that fills the screen, so the
    /// stacking order is put back.
    fn take_over(&mut self, windows: &[(Window, String, bool)]) {
        if windows.is_empty() {
            return;
        }
        let stack: Vec<Window> = self.space.elements().cloned().collect();
        for (window, output, floats) in windows {
            self.hand_window_to_output_as(window, output, Some(*floats));
        }
        crate::layout::restore_stacking(&mut self.space, &stack, |_| true);
    }

    /// Rebuild every screen layout of the active workspace whose kind no longer
    /// matches `layout.outputs`, around that screen's own windows. Runs at the
    /// start of [`Self::arrange_all`], never from a render pass. A grab in flight is
    /// cancelled first, since its gutter would point into the tree being replaced.
    /// Inside a callback of Smithay that cannot be done, so it happens right after.
    /// Returns the screens with a new layout: the pointer can be over another window then.
    fn refresh_screen_kinds(&mut self, in_callback: bool) -> Vec<String> {
        let idx = self.active_workspace;
        let Some(ws) = self.workspaces.get(idx) else {
            return Vec::new();
        };
        let ws_kind = ws.kind;
        if !ws.opened_as_home {
            self.side_kind = ws_kind;
        }
        // Only screens that run a layout of their own: a mirror shows its source's
        // pixels and must not be rebuilt around the source's windows.
        let laid_out: Vec<String> = self.layout_outputs().iter().map(|o| o.name()).collect();
        let stale: Vec<(String, crate::layout::LayoutKind)> = self.workspaces[idx]
            .kinds
            .iter()
            .filter(|(name, _)| laid_out.iter().any(|n| n == *name))
            .filter_map(|(name, have)| {
                let want = self.kind_for_output(idx, ws_kind, name);
                (*have != want).then(|| (name.clone(), want))
            })
            .collect();
        if stale.is_empty() {
            return Vec::new();
        }
        if in_callback {
            let _ = self
                .loop_handle
                .insert_idle(|data| data.state.arrange_all());
            return Vec::new();
        }
        self.cancel_pointer_grab();
        self.unscroll(idx, |_, name| stale.iter().any(|(n, _)| n == name));
        // Every rebuilt screen's snapshot first, then one owner per window, then the
        // builds (see `layout::assign_owners`): deciding screen by screen could put a
        // window into two rebuilt layouts, or into none.
        // The snapped windows that stay on their home screen, by home (`snap_stays_home`).
        let snap_homes: std::collections::HashMap<crate::layout::WinId, String> = self
            .space
            .elements()
            .filter(|w| self.snap_stays_home(w))
            .filter_map(|w| {
                Some((
                    crate::layout::window_state(w)?.id,
                    crate::snap::record(w)?.output?,
                ))
            })
            .collect();
        let mut pending = Vec::new();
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
            let have = self.workspaces[idx]
                .kinds
                .get(&name)
                .copied()
                .unwrap_or(ws_kind);
            let items = {
                let space = &mut self.space;
                let layout = self.workspaces[idx].layout_mut(&name);
                layout.snapshot(space).items
            };
            // A snap the reconcile left on another screen's place, because the refit
            // puts it back on its own screen, stays out of this rebuild: taking it
            // here would give it two owners. A window another layout
            // holds is `assign_owners`' job below.
            let items: Vec<_> = items
                .into_iter()
                .filter(|(id, _, _)| snap_homes.get(id).is_none_or(|h| *h == name))
                .collect();
            pending.push((name, want, have, geo, items));
        }
        // The screens actually rebuilt: one whose geometry is gone keeps its old
        // layout, and that layout's claims still count.
        let rebuilt: std::collections::HashSet<String> =
            pending.iter().map(|(name, ..)| name.clone()).collect();
        let owners = {
            let ws = &self.workspaces[idx];
            let screens: Vec<_> = pending
                .iter()
                .map(|(name, _, _, geo, items)| (name.clone(), *geo, items.clone()))
                .collect();
            crate::layout::assign_owners(
                &screens,
                |name, id| ws.layout(name).is_some_and(|l| l.tracks(id)),
                // One that a layout outside this rebuild tracks (a hand-over whose
                // client has not yet committed its new size) stays with that layout.
                |id| {
                    ws.layouts
                        .iter()
                        .any(|(n, l)| !rebuilt.contains(n) && l.tracks(id))
                },
            )
        };
        let by_id = self.mapped_windows_by_id();
        for (name, want, have, geo, items) in pending {
            let area = self.work_area_for(&name);
            let mut seen = std::collections::HashSet::new();
            let items: Vec<_> = items
                .into_iter()
                .filter(|(id, _, _)| owners.get(id) == Some(&name) && seen.insert(*id))
                .collect();
            // A floating layout's marks are not decisions: re-decide each window.
            let from_floating = have.floats_everything();
            let parked = &self.fullscreen_origins;
            let items = crate::layout::redecide_snapshot(
                items
                    .into_iter()
                    .map(|item| (item, from_floating))
                    .collect(),
                |id| crate::layout::undecided_floats(parked.contains_key(&id), by_id.get(&id)),
            );
            // The new layout places this screen's windows: a resize that just
            // ended must not pull one back out of its new place, as for
            // SetLayout. Other screens keep their layouts, so their
            // resizes finish as usual.
            for w in self.space.elements() {
                let size = w.geometry().size;
                let on_screen = self.space.element_location(w).is_some_and(|loc| {
                    geo.contains((
                        loc.x.saturating_add(size.w / 2),
                        loc.y.saturating_add(size.h / 2),
                    ))
                });
                if on_screen {
                    crate::grabs::resize_grab::cancel(w);
                }
            }
            tracing::info!(output = %name, kind = want.mode_str(), "layout: screen switches mode");
            // The new layout decides afresh what floats here: no snap made on
            // this screen carries over.
            self.snap_forget_all(Some((&name, geo)));
            let snap = crate::layout::LayoutSnapshot { items };
            self.workspaces[idx].install_layout(
                &name,
                want,
                crate::layout::build(want, snap, area),
            );
        }
        rebuilt.into_iter().collect()
    }

    /// The layout kind screen `output` uses on workspace `idx`, whose own kind is (or
    /// is about to be) `ws_kind`: the workspace's kind on the main screen, else
    /// `layout.outputs`. While `idx` was opened as a fullscreen or maximise home (also
    /// after a drag turned it into an ordinary workspace) and
    /// `layout.workspacesOnlyOnPrimary` is on, a side screen with no `layout.outputs`
    /// entry keeps the kind of the last ordinary workspace (see
    /// [`crate::layout::screen_kind`]). The kind its layout has does not tell: the screen
    /// can have been the home's main one while the main monitor was off.
    pub fn kind_for_output(
        &self,
        idx: usize,
        ws_kind: crate::layout::LayoutKind,
        output: &str,
    ) -> crate::layout::LayoutKind {
        let primary = self.layout_output_name();
        let cfg = layout_config();
        let in_home = cfg.workspaces_only_on_primary
            && self.workspaces.get(idx).is_some_and(|w| w.opened_as_home);
        crate::layout::screen_kind(
            ws_kind,
            output == primary,
            output,
            &cfg.output_modes,
            in_home,
            self.side_kind,
        )
    }

    /// The mapped windows of the active workspace by stable id, for re-deciding a
    /// snapshot (see [`crate::layout::redecide_snapshot`]).
    pub fn mapped_windows_by_id(&self) -> std::collections::HashMap<crate::layout::WinId, Window> {
        self.space
            .elements()
            .filter_map(|w| Some((crate::layout::window_state(w)?.id, w.clone())))
            .collect()
    }

    /// Show or hide the app launcher on `Super+Space`; see [`crate::input`].
    ///
    /// Spawns `workspace-launcher` on demand and keeps it warm across quick reopens.
    /// While a launcher child is alive, the Core sends `SIGUSR1` (hide) when a
    /// launcher surface is on screen and `SIGUSR2` (show) when none is. A press
    /// during a cold start, before the window maps, then cannot hide the window
    /// the user is still waiting for. Once the launcher exits after idle, the
    /// next trigger starts a fresh process.
    pub fn toggle_launcher(&mut self) {
        self.reap_launchers();
        if let Some(pid) = self.launcher_children.first().map(|c| c.id()) {
            // Signal the resident launcher to hide or show. The pid is our own
            // child, which `reap_launchers` just found not yet reaped, so it cannot
            // have been reused: an exited child stays a zombie holding its pid until
            // we wait for it. Signalled directly; the old `kill` subprocess was a
            // fork, an exec through PATH and a blocking wait on this thread.
            let showing = self.shows_layer_namespace(LAUNCHER_NAMESPACE);
            let signal = if showing {
                libc::SIGUSR1
            } else {
                libc::SIGUSR2
            };
            match signal_child(pid, signal) {
                Ok(()) => {
                    if !showing {
                        crate::usage::count("launcher");
                    }
                    // A show request is lost if the launcher's idle exit is already
                    // under way; reap_launchers then starts a fresh one shown.
                    self.launcher_show_signalled_at = (!showing).then(std::time::Instant::now);
                    return;
                }
                // The signal didn't land. Drop the stale handle unconditionally
                // (don't rely on `try_wait` observing the exit) so the spawn guard
                // below can't block the replacement, then spawn one shown.
                Err(e) => {
                    tracing::warn!(pid, error = %e, "launcher signal not delivered; respawning");
                    self.launcher_children.clear();
                }
            }
        }
        // No launcher running (or the signal failed): spawn one, shown.
        crate::usage::count("launcher");
        self.spawn_launcher();
    }

    /// Spawn the GJS app launcher pointed at this Core's own Wayland socket. It runs
    /// as a separate process (component isolation — a crash there can't take the Core
    /// down). Path comes from `$WORKSPACE_LAUNCHER`, else the in-tree dev script. It
    /// shows its window as soon as it starts. Prefer [`Self::toggle_launcher`] for
    /// the keybind.
    ///
    /// Failure surfacing (no failure should be silent):
    /// - **Bad path** (missing / not executable / bad `$WORKSPACE_LAUNCHER`): a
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
    pub fn spawn_launcher(&mut self) {
        if self.shutdown_fade_started.is_some() {
            return; // logging out: no launch surface spawns or respawns
        }
        self.reap_launchers(); // clear any finished prior launcher first
        if !self.launcher_children.is_empty() {
            // A launcher is already running (shown or hidden): don't stack a
            // second one. Toggling visibility of the existing one is handled by
            // [`Self::toggle_launcher`] via SIGUSR1 and SIGUSR2.
            return;
        }

        let script = component_script("WORKSPACE_LAUNCHER", "workspace-launcher/run-launcher.sh");
        // Pre-flight the path so a missing / non-executable / bad `$WORKSPACE_LAUNCHER`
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
        // the host's ambient WAYLAND_DISPLAY).
        let mut command = std::process::Command::new(&script);
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        apply_gjs_glibc_tunables(&mut command);
        usual_memory_score(&mut command);
        match command.spawn() {
            Ok(child) => {
                let pid = child.id();
                self.launcher_children.push(child);
                self.launcher_show_signalled_at = None;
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

    /// Whether any output has a layer surface with this namespace.
    pub fn has_layer_namespace(&self, namespace: &str) -> bool {
        self.space.outputs().any(|o| {
            layer_map_for_output(o)
                .layers()
                .any(|l| l.namespace() == namespace)
        })
    }

    /// Whether any output shows a layer surface with this namespace, that is, one
    /// with a committed buffer. A surface that unmapped by committing a null buffer
    /// still sits in `layers()`; see [`Self::find_modal_surfaces`].
    pub fn shows_layer_namespace(&self, namespace: &str) -> bool {
        self.space.outputs().any(|o| {
            layer_map_for_output(o).layers().any(|l| {
                l.namespace() == namespace
                    && with_renderer_surface_state(l.wl_surface(), |s| s.buffer().is_some())
                        .unwrap_or(false)
            })
        })
    }

    /// Whether any output has the app grid's layer surface. A grid that is still
    /// loading has its surface before its first buffer, so any surface counts.
    pub fn has_grid_surface(&self) -> bool {
        self.has_layer_namespace(crate::overview::GRID_NAMESPACE)
    }

    /// Make sure a grid will draw `Overview1` stage 2. A mapped grid surface or a
    /// grid child the Core spawned is woken by `StateChanged(2)` itself. Otherwise
    /// the spawn waits [`GRID_SPAWN_DEFER`]: a grid the dock started is not the
    /// Core's child, and its surface may still be on the way.
    pub fn ensure_grid_for_overview(&mut self) {
        if self.grid_needed() {
            self.schedule_grid_check(GRID_SPAWN_DEFER);
        }
    }

    /// Stage 2 is up and nothing will draw it: no grid surface and no grid child.
    fn grid_needed(&mut self) -> bool {
        if self.shutdown_fade_started.is_some()
            || !self.overview.app_grid
            || self.space.outputs().next().is_none()
        {
            return false;
        }
        self.reap_launchers();
        // The reap may have left stage 2 (a grid child that crashed).
        self.overview.app_grid && !self.has_grid_surface() && self.grid_children.is_empty()
    }

    /// Run [`Self::spawn_grid_if_needed`] once after `delay`. A check that is
    /// already armed covers this one too.
    fn schedule_grid_check(&mut self, delay: Duration) {
        if self.grid_check_pending {
            return;
        }
        self.grid_check_pending = true;
        let timer = Timer::from_duration(delay);
        let armed = self.loop_handle.insert_source(timer, |_, _, data| {
            data.state.grid_check_pending = false;
            data.state.spawn_grid_if_needed();
            TimeoutAction::Drop
        });
        if armed.is_err() {
            self.grid_check_pending = false;
            self.spawn_grid_if_needed();
        }
    }

    /// Spawn `workspace-grid --show` when stage 2 is still up with nothing to draw it.
    /// It is a unique GApplication under `org.workspacedesktop.Grid`: with an instance
    /// already running, `--show` hands over to it and exits, and the instance shows
    /// itself without toggling. A missing or non-executable script, or a failed
    /// spawn, logs a warning and leaves stage 2 for the window picker, since
    /// nothing would draw it.
    fn spawn_grid_if_needed(&mut self) {
        if !self.grid_needed() {
            return;
        }
        if let Err(why) = self.spawn_grid_child("--show") {
            tracing::warn!("{why}; back to the window picker");
            self.set_overview_stage(1, true);
        }
    }

    /// Start `workspace-grid <arg>` as a grid child, reaped when it exits. The error
    /// says what went wrong, for the caller's log line.
    fn spawn_grid_child(&mut self, arg: &str) -> Result<(), String> {
        let script = component_script("WORKSPACE_GRID", "workspace-grid/run-grid.sh");
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&script) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            Ok(_) => {
                return Err(format!(
                    "workspace-grid at {script:?} is not an executable file"
                ))
            }
            Err(e) => return Err(format!("workspace-grid not found at {script:?}: {e}")),
        }
        let mut command = std::process::Command::new(&script);
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        apply_gjs_glibc_tunables(&mut command);
        usual_memory_score(&mut command);
        command.arg(arg);
        match command.spawn() {
            Ok(child) => {
                let pid = child.id();
                self.grid_children.push(child);
                if !self.watch_child_exit(pid) {
                    self.arm_reap_watch();
                }
                Ok(())
            }
            Err(e) => Err(format!("failed to spawn the app grid {script:?}: {e}")),
        }
    }

    /// Start the app grid hidden when the overview opens, so a later app grid
    /// open finds it running instead of waiting for a cold start (about half a
    /// second). The grid builds its window and paints one frame the Core does
    /// not draw (see `grid_put_away`), then waits; it exits after a minute if
    /// nothing opens it. Skipped in low memory mode, while a grid runs, and
    /// within [`GRID_PREWARM_THROTTLE`] of the last start.
    pub fn prewarm_grid(&mut self) {
        if self.shutdown_fade_started.is_some() || self.space.outputs().next().is_none() {
            return;
        }
        let running = self.has_grid_surface() || !self.grid_children.is_empty();
        let since = self.grid_prewarm_at.map(|t| t.elapsed());
        if !grid_prewarm_wanted(low_memory_mode(), running, since) {
            return;
        }
        self.grid_prewarm_at = Some(std::time::Instant::now());
        if let Err(why) = self.spawn_grid_child("--prewarm") {
            tracing::debug!("app grid pre-warm skipped: {why}");
        }
    }

    /// Arm the post-spawn reap timer, re-arming itself while the guarded portal
    /// is still inside its MIN_UPTIME classification window. A fast
    /// crash is then OBSERVED within ~800ms of the real exit, so the crash-loop
    /// guard classifies uptime at death, not at whenever the next unrelated spawn
    /// happens to reap.
    pub(crate) fn arm_reap_watch(&mut self) {
        self.arm_reap_watch_in(Duration::from_millis(800));
    }

    /// Reap as soon as child `pid` exits: its pidfd turns readable at exit, so
    /// nothing polls while the child lives. False when no pidfd can be had
    /// (kernel before 5.3, or a sandbox that blocks the call); the caller then
    /// arms the reap timer instead.
    pub(crate) fn watch_child_exit(&mut self, pid: u32) -> bool {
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
            if data.state.portal_guard.monitoring() {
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
        self.lock
            .children
            .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));
        // Prompts killed by a cancel or the deadline: reap the ones that are waitable,
        // keep trying the rest on later passes. Their modal state was cleared when
        // they were killed.
        self.dying_prompts
            .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));
        // workspace-prompt: reap it when it exits, and drop any modal role it never claimed so a
        // prompt that died before mapping its surface can't wedge every future confirm.
        if let Some(child) = self.prompt_child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                if !status.success() {
                    tracing::warn!(?status, "workspace-prompt exited with an error");
                }
                self.prompt_child = None;
                // Drop any role the prompt never cleared (crash before MODAL_OFF), so a
                // stale namespace can't wedge every future confirm.
                self.clear_modal_state();
            }
        }
        // The resident workspace-portal should live for the whole session. On exit, reap and
        // respawn through the crash-loop guard (backoff, then give up) — an unguarded
        // respawn fork+exec's a persistently-crashing child at ~1Hz forever.
        if let Some(child) = self.portal_child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                tracing::warn!(?status, "workspace-portal exited");
                self.portal_child = None;
                self.idle_portal(0);
                self.portal_guard.note_exit();
                self.maybe_respawn_portal();
            }
        }
        self.shot_children
            .retain_mut(|child| match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        tracing::warn!(?status, "the screenshot UI exited with an error");
                    }
                    false
                }
                Ok(None) => true,
                Err(_) => false,
            });
        self.recorder_children
            .retain_mut(|child| match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        tracing::warn!(?status, "the screen recorder exited with an error");
                    }
                    false
                }
                Ok(None) => true,
                Err(_) => false,
            });
        let launchers_before = self.launcher_children.len();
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
        // A show toggle that reached a launcher on its way out (its idle exit had
        // already quit the main loop) is lost. Start a fresh launcher, shown, once
        // per toggle: the timestamp is taken, so a launcher that keeps failing at
        // startup is not respawned in a loop.
        if launchers_before > 0 && self.launcher_children.is_empty() {
            let lost_show = self
                .launcher_show_signalled_at
                .take()
                .is_some_and(|t| t.elapsed() < LAUNCHER_LOST_SHOW_WINDOW);
            if lost_show && !self.shows_layer_namespace(LAUNCHER_NAMESPACE) {
                tracing::info!("the launcher exited right after a show toggle; starting it again");
                self.spawn_launcher();
            }
        }
        // Reap any finished app-grid child. A clean exit is the idle exit or a
        // `--show` that handed over to a running instance. Any exit with stage 2
        // up and no grid surface may have raced an idle exit (the instance it
        // handed over to was quitting), so check again shortly, at most
        // GRID_RETRY_LIMIT times per stage 2 entry and once for a non-zero exit
        // (see `grid_exit_action`). Then the overview falls back to the window
        // picker. The check is a timer, never a spawn from here.
        let mut grid_crashed = false;
        let mut grid_clean_exit = false;
        self.grid_children
            .retain_mut(|child| match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        grid_clean_exit = true;
                    } else {
                        tracing::warn!(?status, "the app grid exited with an error");
                        grid_crashed = true;
                    }
                    false
                }
                Ok(None) => true,
                Err(e) => {
                    tracing::warn!(error = %e, "failed to poll app grid status");
                    grid_crashed = true;
                    false
                }
            });
        if self.grid_children.is_empty() && (grid_crashed || grid_clean_exit) {
            match grid_exit_action(
                grid_crashed,
                self.overview.app_grid,
                self.has_grid_surface(),
                self.grid_retries,
            ) {
                GridExitAction::None => {}
                GridExitAction::FallbackToPicker => {
                    tracing::warn!(
                        crashed = grid_crashed,
                        "no app grid surface during the app grid; back to the window picker"
                    );
                    self.set_overview_stage(1, true);
                }
                GridExitAction::CheckAgain => {
                    self.grid_retries += 1;
                    self.schedule_grid_check(GRID_RETRY_DELAY);
                }
            }
        }
    }

    /// Respawn workspace-portal when the crash-loop guard allows it, either immediately or
    /// via a deferred one-shot timer for the backoff window. Does nothing while one
    /// is running or the guard has given up.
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

    /// Spawn (or toggle — it's a unique GApplication, a second spawn activates the
    /// resident instance) the screenshot UI. Fire-and-forget like the launcher spawn:
    /// a missing script logs and does nothing.
    /// Attach a PRIVATE control socket to `command`: the child inherits its end on fd 3
    /// (`WORKSPACE_CONTROL_FD`), we keep the Core end. Returns `(core_end, child_end)` —
    /// the caller must hold `child_end` across `spawn()` (its raw fd is used in the
    /// child's `pre_exec`), then drop it and [`control::serve`](crate::control::serve)
    /// the `core_end`. `None` when the DbusCmd dispatch isn't up or the socketpair fails.
    pub(crate) fn attach_control_fd(
        &self,
        command: &mut std::process::Command,
    ) -> Option<(
        std::os::unix::net::UnixStream,
        std::os::unix::net::UnixStream,
    )> {
        self.dbus_cmd_tx.as_ref()?;
        let (core_end, child_end) = std::os::unix::net::UnixStream::pair()
            .map_err(|e| tracing::warn!(error = %e, "control: socketpair failed"))
            .ok()?;
        use std::os::unix::io::AsRawFd;
        command.env("WORKSPACE_CONTROL_FD", "3");
        inherit_control_fd(command, child_end.as_raw_fd());
        Some((core_end, child_end))
    }

    /// Spawn workspace-prompt (S2) to show a system-modal confirm dialog. The Core spawns it so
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
        self.interrupt_voice();
        self.spawn_prompt(title, body, reply, mode, false);
    }

    fn yield_memory_prompt(&mut self) {
        let Some(token) = self.memory.token.clone() else {
            return;
        };
        if self
            .pending_confirm
            .as_ref()
            .is_some_and(|(_, ns)| *ns != token)
        {
            return;
        }
        self.pending_confirm = None;
        self.kill_prompt_reap_later();
        self.clear_modal_state();
        // The other prompt took its place, so leave a notification behind.
        self.memory_finished(&token, false);
    }

    pub(crate) fn spawn_prompt(
        &mut self,
        title: &str,
        body: &str,
        reply: async_channel::Sender<String>,
        mode: crate::bus::PromptMode,
        voice: bool,
    ) {
        if mode != crate::bus::PromptMode::Memory {
            self.yield_memory_prompt();
        }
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
                    tracing::warn!(
                        "a system modal is already active; ignoring the new confirm request"
                    );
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
        let script = component_script("WORKSPACE_PROMPT", "workspace-prompt/run-prompt.sh");
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&script) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            _ => {
                tracing::warn!(
                    ?script,
                    "workspace-prompt not found/executable; not spawning"
                );
                let _ = reply.try_send("cancel".to_string());
                return;
            }
        }
        // The per-spawn secret namespace. Without kernel randomness there is no secret,
        // so no prompt and no modal role: a guessable token would let any client claim it.
        let token = match modal_namespace_token() {
            Ok(token) => token,
            Err(e) => {
                tracing::error!(error = %e, "no kernel randomness for the modal namespace; not spawning workspace-prompt");
                let _ = reply.try_send("cancel".to_string());
                return;
            }
        };
        let mut command = std::process::Command::new(&script);
        // A password typed into this prompt must not reach a core dump.
        deny_core_dumps(&mut command);
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        apply_gjs_glibc_tunables(&mut command);
        usual_memory_score(&mut command);
        command.env("WORKSPACE_PROMPT_TITLE", title);
        command.env("WORKSPACE_PROMPT_BODY", body);
        // Set the mode explicitly — never inherit it from the compositor's ambient env.
        match mode {
            crate::bus::PromptMode::Memory => {
                command.env("WORKSPACE_PROMPT_MODE", "memory");
            }
            crate::bus::PromptMode::Confirm => {
                command.env_remove("WORKSPACE_PROMPT_MODE");
            }
            crate::bus::PromptMode::Info => {
                command.env("WORKSPACE_PROMPT_MODE", "info");
            }
            crate::bus::PromptMode::Secret => {
                command.env("WORKSPACE_PROMPT_MODE", "password");
            }
            crate::bus::PromptMode::VisibleInput => {
                command.env("WORKSPACE_PROMPT_MODE", "text");
            }
        }
        // workspace-prompt's WORKSPACE_PROMPT_AUTO test hook auto-DECIDES the modal, which would
        // bypass consent. Never let it ride in from the ambient environment: strip it unless
        // the Core itself was started with WORKSPACE_DEV_PROMPT_AUTO (a deliberate dev opt-in
        // an untrusted process can't plant on the compositor).
        if voice {
            command.env("WORKSPACE_PROMPT_MODE", "voice");
        }
        if voice
            || mode == crate::bus::PromptMode::Memory
            || !crate::bus::dev_hatch("WORKSPACE_DEV_PROMPT_AUTO")
        {
            command.env_remove("WORKSPACE_PROMPT_AUTO");
        }
        // workspace-prompt is useless without the control fd (it refuses to show a spoofable
        // dialog and quits), so bail BEFORE spawn if the socket couldn't be set up —
        // otherwise we'd spawn a doomed child that briefly holds the single-modal slot.
        let Some(control_pair) = self.attach_control_fd(&mut command) else {
            tracing::warn!("control fd unavailable; not spawning workspace-prompt");
            let _ = reply.try_send("cancel".to_string());
            return;
        };
        match command.spawn() {
            Ok(child) => {
                if voice || mode == crate::bus::PromptMode::Memory {
                    self.watch_child_exit(child.id());
                }
                self.prompt_child = Some(child);
                let (mut core_end, child_end) = control_pair;
                if let Some(tx) = self.dbus_cmd_tx.clone() {
                    drop(child_end);
                    // Hand the per-spawn SECRET namespace to workspace-prompt over the
                    // private fd (never env — env leaks via /proc/<pid>/environ). workspace-prompt
                    // maps its surface with this namespace and echoes it back as `MODAL <ns>`
                    // / `RESULT <choice> <ns>`; because only the fd holder learns the token,
                    // no other client can match it to steal the role or forge a decision.
                    use std::io::Write;
                    if writeln!(core_end, "NS {token}").is_err() {
                        // Without its namespace workspace-prompt refuses and quits, so don't leave
                        // it holding the single-modal slot: kill it now, otherwise every
                        // confirm is rejected as "already active" until reap next runs. The
                        // caller's reply was not yet stashed, so answer it directly.
                        tracing::warn!(
                            "failed to send modal namespace to workspace-prompt; aborting it"
                        );
                        if let Some(mut child) = self.prompt_child.take() {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                        let _ = reply.try_send("cancel".to_string());
                    } else {
                        // The awaiting caller gets its answer via a token-matched `RESULT`
                        // (or `cancel` via PromptGone if the prompt dies without one).
                        self.pending_confirm = Some((reply, token.clone()));
                        self.memory.current =
                            self.memory.session.as_ref().map(|s| s.warning.clone());
                        self.memory.token = self.memory.session.as_ref().map(|_| token.clone());
                        crate::control::serve_with_memory(
                            core_end,
                            tx,
                            crate::control::Channel::Modal,
                            Some(token.clone()),
                            self.shared.session_locked.clone(),
                            self.memory.session.take(),
                        );
                        // Only the memory UI reports progress every 1.5 seconds.
                        let memory = mode == crate::bus::PromptMode::Memory;
                        let delay = if memory {
                            crate::memory::SILENCE
                        } else {
                            Duration::from_secs(150)
                        };
                        let deadline_token = token.clone();
                        let deadline = Timer::from_duration(delay);
                        if self
                            .loop_handle
                            .insert_source(deadline, move |_, _, data| {
                                if memory {
                                    let Some(left) = data.state.memory.remaining(&deadline_token)
                                    else {
                                        return TimeoutAction::Drop;
                                    };
                                    if !left.is_zero() {
                                        return TimeoutAction::ToDuration(left);
                                    }
                                    data.state
                                        .memory_finished(&deadline_token, data.state.modal_claimed);
                                }
                                data.state.enforce_prompt_deadline(deadline_token.clone());
                                TimeoutAction::Drop
                            })
                            .is_err()
                        {
                            tracing::error!(
                                "failed to arm the hung-prompt deadline timer;                                  relying on workspace-prompt's own timeout only"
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
                tracing::warn!(?script, error = %e, "failed to spawn workspace-prompt");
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

    /// Kill workspace-prompt and arm the reap timer — never `wait()` on this thread.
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
            return; // logging out: no launch surface spawns or respawns
        }
        // The screenshot key stops a running recording. workspace-shot itself may have
        // exited by now and left the stop control to rec-indicator.js
        // (spawn_rec_indicator), so the Core does it. It counts as a trigger, so a
        // second press right after does not open the tool.
        if self.recording.is_some() {
            if self
                .last_shot_spawn
                .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
            {
                return;
            }
            self.last_shot_spawn = Some(std::time::Instant::now());
            self.stop_recording();
            return;
        }
        // Coalesce triggers: every spawn fork+execs ON the compositor thread (a peer
        // looping OpenScreenshotUI froze frames and piled up processes between reaps).
        // workspace-shot is a unique GApplication — a trigger within the window adds nothing
        // the first didn't already deliver.
        if self
            .last_shot_spawn
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.last_shot_spawn = Some(std::time::Instant::now());
        crate::usage::count("screenshot");
        let script = component_script("WORKSPACE_SHOT", "workspace-shot/run-shot.sh");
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
        apply_gjs_glibc_tunables(&mut command);
        usual_memory_score(&mut command);
        // A PRIVATE control socket on fd 3: the screenshot methods live only here (not
        // the session bus), so possession of the fd is the capability. A random app
        // never gets it, so it can never reach the captures.
        let control_pair = self.attach_control_fd(&mut command);

        match command.spawn() {
            Ok(child) => {
                self.shot_children.push(child);
                // Serve the control channel on the Core end; workspace-shot's end (fd 3) is now
                // held by the child, so drop our copy. A transient workspace-shot (a re-spawn
                // that just activates the resident and exits) closes its end at once and
                // its reader thread ends; the resident's thread lives and serves.
                if let (Some((core_end, child_end)), Some(tx)) =
                    (control_pair, self.dbus_cmd_tx.clone())
                {
                    drop(child_end);
                    // No gone-token: workspace-shot has no pending confirm to resolve on exit.
                    crate::control::serve(
                        core_end,
                        tx,
                        crate::control::Channel::Screenshot,
                        None,
                        self.shared.session_locked.clone(),
                    );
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

    /// Spawn the recording's stop control (workspace-shot/run-indicator.sh): a small window
    /// with the time and a stop button, in a process of its own. workspace-shot is a big
    /// process (its GL renderer alone is most of it), and with the stop control
    /// elsewhere it can exit while the recording runs. The child counts as one of
    /// workspace-shot's (`shot_children`), so its window stays out of the video
    /// ([`Self::is_shot_surface`]), and it gets a control channel that can only stop
    /// the recording and ask how long it has run ([`crate::control::Channel::Recording`]).
    /// Returns that channel's connection number for the recording's owner, or None
    /// when the stop control could not start.
    pub fn spawn_rec_indicator(&mut self) -> Option<u64> {
        if self.shutdown_fade_started.is_some() {
            return None;
        }
        let script = component_script(
            "WORKSPACE_SHOT_INDICATOR",
            "workspace-shot/run-indicator.sh",
        );
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&script) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            _ => {
                tracing::warn!(?script, "recording stop control not found/executable");
                return None;
            }
        }
        let tx = self.dbus_cmd_tx.clone()?;
        let mut command = std::process::Command::new(&script);
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        apply_gjs_glibc_tunables(&mut command);
        usual_memory_score(&mut command);
        let (core_end, child_end) = self.attach_control_fd(&mut command)?;
        let child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                tracing::warn!(?script, error = %e, "failed to spawn the recording stop control");
                return None;
            }
        };
        drop(child_end);
        let pid = child.id();
        self.shot_children.push(child);
        if !self.watch_child_exit(pid) {
            let timer = Timer::from_duration(Duration::from_millis(800));
            let _ = self.loop_handle.insert_source(timer, |_, _, data| {
                data.state.reap_launchers();
                TimeoutAction::Drop
            });
        }
        // No thread to serve it: the child sees its channel closed and exits.
        crate::control::serve(
            core_end,
            tx,
            crate::control::Channel::Recording,
            None,
            self.shared.session_locked.clone(),
        )
    }

    /// Spawn the RESIDENT consent portal / polkit-agent host (workspace-portal) once at startup.
    /// The Core spawns it so it inherits the private control fd (`Channel::Portal`): it
    /// brokers a portal Screenshot request into a `CONFIRM` (consent) + a `FULL` (capture)
    /// over that fd. No untrusted app can send those verbs. It has no window itself, but it
    /// starts the file picker, which needs `CORE_WAYLAND_DISPLAY`. Held in `portal_child`
    /// (killed on Drop).
    pub fn spawn_portal(&mut self) {
        let script = component_script("WORKSPACE_PORTAL", "workspace-portal/run-portal.sh");
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&script) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            _ => {
                tracing::warn!(
                    ?script,
                    "workspace-portal not found/executable; not spawning"
                );
                return;
            }
        }
        let mut command = std::process::Command::new(&script);
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        // A newer portal can start under an older Core, after an update. That Core would
        // answer ICON_THEME with an error, and the portal would take it for the answer to
        // its next question.
        command.env("WORKSPACE_TAKES_ICON_THEME", "1");
        // The polkit agent relays passwords through this process.
        deny_core_dumps(&mut command);
        apply_gjs_glibc_tunables(&mut command);
        usual_memory_score(&mut command);
        let Some(control_pair) = self.attach_control_fd(&mut command) else {
            tracing::warn!("control fd unavailable; not spawning workspace-portal");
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
                    let id = crate::control::serve(
                        core_end,
                        tx,
                        crate::control::Channel::Portal,
                        None,
                        self.shared.session_locked.clone(),
                    );
                    self.idle_portal(id.unwrap_or_default());
                }
                // Watch for its exit so a crash is observed promptly (and the
                // crash-loop guard applied); the reap timer when no pidfd is
                // available, see arm_reap_watch.
                if !self.watch_child_exit(pid) {
                    self.arm_reap_watch();
                }
            }
            Err(e) => tracing::warn!(?script, error = %e, "failed to spawn workspace-portal"),
        }
    }

    /// Rate-gate for captures: at most one per [`SCREENSHOT_MIN_GAP`]. A capture is a
    /// full offscreen render + a blocking read-back on this thread, so an unthrottled
    /// bus peer looping captures would starve input and frames. The floor is far above
    /// any human/UI cadence (workspace-shot fires one per user action), and a dropped capture
    /// is handled by workspace-shot's existing file-poll timeout.
    pub fn screenshot_rate_ok(&mut self) -> bool {
        if self.locked() {
            return false;
        }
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
    /// shell's private screenshot dir. `output` names the screen to capture. A
    /// whole-screen capture had no way to say WHICH screen, so it always fell to the
    /// one under the pointer — and the screenshot tool grabs the pointer, so any other
    /// monitor was simply unreachable (report: "it can't do screens other than the
    /// main one").
    ///
    /// With `from_shot` set, workspace-shot asked for this capture, and its own overlay
    /// (the dim, the mode pill, the selection box) stays out of the picture. The
    /// empty frame workspace-shot paints before a live capture did not keep it out: saved
    /// files still showed the overlay's last real frame (shot-check runs, 2026-12).
    ///
    /// `pointer` says whether the picture shows the mouse pointer
    /// ([`crate::screenshot::Pointer`]).
    pub fn take_screenshot_on(
        &mut self,
        region: Option<Rectangle<i32, Logical>>,
        name: &str,
        output: Option<&str>,
        from_shot: bool,
        pointer: crate::screenshot::Pointer,
    ) {
        if self.locked() {
            return;
        }
        match (
            crate::screenshot::path_for(name),
            self.screenshot_hook.clone(),
        ) {
            (Some(path), Some(hook)) => {
                // The hook renders synchronously on this thread, so the flags cover
                // exactly this capture and no live frame.
                self.capture_hides_shot = from_shot;
                self.capture_pointer = pointer;
                hook(self, region, &path, output);
                self.capture_hides_shot = false;
                self.capture_pointer = crate::screenshot::Pointer::Off;
            }
            (None, _) => tracing::warn!("Screenshot: XDG_RUNTIME_DIR unset"),
            (_, None) => tracing::warn!("Screenshot: no render backend hook (TTY/tests)"),
        }
    }

    /// Is `surface` one of workspace-shot's own? True for a surface whose Wayland
    /// connection was opened by a workspace-shot process the Core spawned and has not
    /// reaped yet. The pid comes from the kernel (SO_PEERCRED at connect time), so
    /// no other client can claim it the way it could claim the `workspace-shot`
    /// layer namespace and hide itself from screenshots. An unreaped child's pid
    /// cannot be reused, and a reaped one is gone from `shot_children`.
    pub fn is_shot_surface(&self, surface: &WlSurface) -> bool {
        if self.shot_children.is_empty() {
            return false;
        }
        let id = smithay::reexports::wayland_server::Resource::id(surface);
        let Ok(client) = self.display_handle.get_client(id) else {
            return false;
        };
        let pids: Vec<u32> = self.shot_children.iter().map(|c| c.id()).collect();
        client_pid_in(&self.display_handle, &client, &pids)
    }

    /// Does `surface` belong to workspace-prompt? No capture may show its window, also in the
    /// moments before it has the modal role and after it gave the role back, when it is
    /// an ordinary layer. Known by the process, like [`Self::is_shot_surface`].
    pub fn is_prompt_surface(&self, surface: &WlSurface) -> bool {
        smithay::reexports::wayland_server::Resource::client(surface)
            .is_some_and(|c| c.get_data::<ClientState>().is_some_and(|d| d.prompt))
    }

    /// `Core1.ScreenshotWindow`: crop to the window's current geometry. Only windows
    /// on the ACTIVE workspace are on screen to capture; stashed ones are rejected
    /// with a log (the caller sees no file appear — the documented failure mode).
    pub fn screenshot_window(
        &mut self,
        id: u32,
        name: &str,
        from_shot: bool,
        pointer: crate::screenshot::Pointer,
    ) {
        let Some(window) = self
            .space
            .elements()
            .find(|w| crate::layout::window_state(w).is_some_and(|s| s.id as u32 == id))
            .cloned()
        else {
            tracing::warn!(
                id,
                "ScreenshotWindow: not a visible window on the active workspace"
            );
            return;
        };
        let Some(loc) = self.space.element_location(&window) else {
            return;
        };
        let geo = Rectangle::new(loc, window.geometry().size);
        // The middle of one in a strip can be over the next screen, which does not show it.
        let screen = self.output_name_for_window(&window);
        self.take_screenshot_on(Some(geo), name, Some(&screen), from_shot, pointer);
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
        if self.locked() {
            return;
        }
        self.voice_session(false);
        // A pulse mid-flight would scale the black fade too and leave the clear
        // colour showing around it on the last frame.
        self.hotplug_pulse_started = None;
        if self.shutdown_fade_started.is_some() {
            return;
        }
        self.agent_cancel();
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
        // stop the real desktop's apps. The backend cannot be inherited:
        // only the managed session runs on udev; nested is winit, and never tears
        // anything down. One user running two desktops concurrently still shares
        // app.slice; a Workspace-owned slice would isolate that, later.
        if self.udev.is_some() && std::env::var("WORKSPACE_APP_SLICE").ok().as_deref() == Some("1")
        {
            let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            self.apps_teardown = Some(done.clone());
            // The launch surfaces die NOW, not in Drop: a running
            // launcher, grid and shot are our own children (session.slice), so the
            // app teardown does not touch them, and a queued Enter or click could
            // mint a fresh app scope after the final enumeration. No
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
            // deaths this exists to stop. Active members are exactly the
            // slice's cgroup children (a socket unit holds no cgroup; systemctl has
            // no slice filter for list-units), and a plain `stop` does not trigger
            // Restart= the way `kill` would.
            // RECURSIVE: D-Bus-activated apps live in generated child slices
            // (app-…Nautilus.slice/dbus-….service), which a flat listing missed.
            // -prune stops at each matched unit so a unit's own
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
            // the whole budget and the SIGKILL fallback never ran. The
            // second pass catches activations that raced the first snapshot. NAMED user services are spared: this user lingers,
            // and a lingering daemon is supposed to outlive logout — stopping it
            // here would be a permanent stop, the opposite of what linger asks.
            // The script: stop the selection; whatever survives the 8 s
            // grace — a
            // client ignoring SIGTERM, a launch that raced the snapshot — gets
            // SIGKILL while the display still exists. SIGKILL never dumps core,
            // which is the point: a hard kill under our control beats a segfault
            // and a multi-GB coredump after logout. Exit 3 = no cgroup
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
        let timer =
            smithay::reexports::calloop::timer::Timer::from_duration(self.shutdown_fade() * 2);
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

    /// The exit-fade duration under the current animation policy: very short
    /// (but still a visible confirmation) when animations are reduced.
    fn shutdown_fade(&self) -> std::time::Duration {
        if self.reduced_animations {
            std::time::Duration::from_millis(100)
        } else {
            Self::SHUTDOWN_FADE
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
        let state = crate::inputcfg::state_of_devices(&self.input_devices, &self.input_cfg);
        let json = serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string());
        self.shared.set_input_state_json(json);
    }

    /// [`publish_input_state`](Self::publish_input_state) after a device came or
    /// went, with a signal when that changed anything: an open settings page lists
    /// the devices.
    fn publish_input_devices(&self) {
        let before = self.shared.input_state_json();
        self.publish_input_state();
        if self.shared.input_state_json() == before {
            return;
        }
        if let Some(tx) = &self.bus_signal_tx {
            let _ = tx.send(crate::bus::BusSignal::InputDevicesChanged);
        }
    }

    /// A libinput device appeared (TTY backend): configure it before its first
    /// event and remember it for later reloads.
    pub fn input_device_added(&mut self, mut device: smithay::reexports::input::Device) {
        let cfg = self.input_cfg.clone();
        crate::inputcfg::apply_to_device(&mut device, &cfg);
        let id = smithay::backend::input::Device::id(&device);
        self.pointers
            .insert(id, crate::inputcfg::Pointer::of(&device));
        // Replug of a device we already track (libinput can re-add after a
        // suspend/VT cycle): replace rather than accumulate duplicates.
        if let Some(slot) = self.input_devices.iter_mut().find(|d| **d == device) {
            *slot = device;
        } else {
            self.input_devices.push(device);
        }
        self.publish_input_devices();
    }

    /// A libinput device went away: stop holding a reference to it.
    pub fn input_device_removed(&mut self, device: &smithay::reexports::input::Device) {
        self.input_devices.retain(|d| d != device);
        // A release we were waiting to swallow will never come from a device that
        // is gone; a stale entry would swallow a real click of that code later.
        let gone = smithay::backend::input::Device::id(device);
        self.pointers.remove(&gone);
        self.gesture_device_removed(&gone);
        self.swallowed_buttons.retain(|(dev, _)| *dev != gone);
        self.lock.held_buttons.retain(|(dev, _)| *dev != gone);
        self.lock.released_buttons.retain(|(dev, _)| *dev != gone);
        self.shortcut_keys.retain(|(dev, _), _| *dev != gone);
        self.picker_keys.retain(|(dev, _), _| *dev != gone);
        self.pending_vt_release.retain(|(dev, _), _| *dev != gone);
        self.frozen_keys.retain(|(dev, _)| *dev != gone);
        self.switcher.swallowed_keys.retain(|(dev, _)| *dev != gone);
        if device.has_capability(smithay::reexports::input::DeviceCapability::Keyboard) {
            self.cancel_switcher();
        }
        self.scroll_v120_carry.retain(|(dev, _), _| *dev != gone);
        self.publish_input_devices();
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
            // whole teardown.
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

    /// The primary screen queued a frame; `modeset` says it changed the
    /// screen's mode. Starts the intro, or its after-wake hold, with a timer
    /// for the hold's end: nothing on screen moves while it holds.
    pub fn intro_note_frame(&mut self, output: &smithay::output::Output, modeset: bool) {
        if !self.intro.covers() || self.primary_output().as_ref() != Some(output) {
            return;
        }
        let now = std::time::Instant::now();
        let was_waiting = matches!(self.intro.phase, crate::intro::Phase::Waiting);
        match self.intro.note_primary_frame(now, modeset) {
            Some(until) => {
                tracing::info!(output = %output.name(), "intro: holding for the screen to wake");
                let timer = smithay::reexports::calloop::timer::Timer::from_deadline(until);
                if let Err(e) = self.loop_handle.insert_source(timer, |_, _, data| {
                    data.state.queue_redraw();
                    smithay::reexports::calloop::timer::TimeoutAction::Drop
                }) {
                    tracing::warn!(error = %e, "intro: hold timer failed to arm");
                }
            }
            None if was_waiting => {
                tracing::info!(style = ?self.intro.cfg.style, "intro: playing");
                self.queue_redraw();
            }
            None => {}
        }
    }

    /// Move the intro's clock to now; lifts the cover when the word is done.
    pub fn intro_tick(&mut self) {
        let now = std::time::Instant::now();
        if self.intro.tick(now) {
            self.on_intro_lifted();
        } else if self.intro.sound_due(now) {
            self.startup_sound();
        }
    }

    /// The cover just lifted: start the wallpaper entry, free the textures,
    /// tell the bars, and draw the desktop (crate::scene).
    pub fn on_intro_lifted(&mut self) {
        tracing::info!("intro: lifted");
        crate::scene::start_wallpaper_entries(self, std::time::Instant::now());
        self.intro_gfx = None;
        self.intro_cover = SolidColorBuffer::new((0, 0), crate::intro::COVER);
        self.shared.set_intro_active(false);
        if let Some(tx) = self.bus_signal_tx.as_ref() {
            let _ = tx.send(crate::bus::BusSignal::IntroActiveChanged);
        }
        self.queue_redraw();
    }

    /// Whether the intro or the exit fade needs continued repaints.
    pub fn session_anim_active(&self) -> bool {
        self.session_anim_active_at(self.start_time.elapsed())
    }

    fn session_anim_active_at(&self, now: std::time::Duration) -> bool {
        if let Some(started) = self.shutdown_fade_started {
            return now.saturating_sub(started) < self.shutdown_fade();
        }
        // The hold has its own timer; only the playing word needs every vblank.
        self.intro.animating()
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

    /// Re-arrange when `layout.gap`, `layout.edgeMargin`, `layout.snapGap`,
    /// `layout.maximizeGap` or `layout.outputs` change on disk, so a
    /// Settings change lands on an idle desktop too, not only on the next window
    /// or screen event. An inotify watch reports changes (see
    /// [`crate::cfgwatch`]); without one, a two-second poll does.
    pub fn arm_layout_config_watch(&mut self) {
        crate::cfgwatch::start(&self.loop_handle);
        // Record what the gap and modes are now, so the first change after
        // startup is compared against something and re-arranges.
        self.config_file_changed(false);
    }

    /// `config.json` may have changed: re-arrange if the gap, the snap gap
    /// switch or the per-screen modes did. `observed` is true when a watch saw the file change (as
    /// opposed to a poll tick), and then the next frame picks up the rest of the
    /// config too, such as the window corner radius. A read that failed is
    /// tried again later (see [`crate::cfgwatch::retry_failed_read`]).
    pub fn config_file_changed(&mut self, observed: bool) {
        static SEEN: std::sync::Mutex<Option<SeenLayoutCfg>> = std::sync::Mutex::new(None);
        let (cfg, windows, blur, agents, accent) = crate::cfgwatch::batch_reads(|| {
            crate::cfgwatch::with_document(|doc| {
                self.memory.configure(doc, self.dbus_cmd_tx.as_ref());
                self.reload_idle(doc);
                self.reload_usage(doc);
                self.reload_live(doc);
                self.reload_gamepad(doc);
                self.reload_magic(match doc {
                    crate::shellcfg::ConfigDoc::Parsed(value) => Some(value),
                    _ => None,
                });
            });
            self.reload_voice();
            self.shortcuts = crate::shortcuts::table();
            let cfg = layout_config();
            // Read now as well, so a failed read of any is retried below.
            let windows = crate::scene::windows_config();
            let blur = crate::blur::blur_config();
            let agents = crate::cfgwatch::agent_workspaces_config();
            let accent = crate::accent::key(crate::accent::rgb());
            // The hot corners rebuild on the next motion when this changed.
            let _ = crate::overview::hot_corners_config();
            (cfg, windows, blur, agents, accent)
        });
        self.shared.agents.configure(agents);
        // Turned on while a game is open, they lock right away.
        self.refresh_windows_snapshot();
        let now = (
            cfg.gap,
            cfg.edge_margin,
            cfg.snap_gap,
            cfg.maximize_gap,
            cfg.output_modes.as_ref().clone(),
        );
        let changed = {
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let changed = seen.as_ref().is_some_and(|s| *s != now);
            *seen = Some(now);
            changed
        };
        // Corners and blur show only in the picture: a change of either repaints,
        // also when the poll (not a watch event) found it and nothing else moves.
        let looks_changed = {
            static SEEN_LOOK: std::sync::Mutex<
                Option<(
                    crate::scene::WindowsCfg,
                    Arc<crate::blur::BlurCfg>,
                    crate::accent::Key,
                )>,
            > = std::sync::Mutex::new(None);
            let mut seen = SEEN_LOOK.lock().unwrap_or_else(|e| e.into_inner());
            let look = (windows, blur, accent);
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
        if !self.night.initialized || crate::nightlight::config() != self.night.cfg {
            self.night_light_refresh();
        }
        crate::cfgwatch::retry_failed_read(&self.loop_handle);
    }

    /// Re-read night light's settings and the clock: work out what the
    /// schedule says now, fade to it if that changed, arm the timer for the
    /// next change and publish `Core1.NightLight`. Cheap when nothing moved;
    /// the time zone's coordinates are read once per zone name and only for
    /// the sunset schedule.
    pub fn night_light_refresh(&mut self) {
        use crate::nightlight as nl;
        crate::nightlight::reload_time_zone();
        let cfg = nl::config();
        let zone = nl::local_zone_name();
        if cfg.schedule == nl::Schedule::Sunset
            && (!self.night.place_loaded || self.night.place.zone != zone)
        {
            self.night.place = nl::Place {
                coords: zone.as_deref().and_then(nl::zone_coords),
                zone,
            };
            self.night.place_loaded = true;
            tracing::info!(zone = ?self.night.place.zone, coords = ?self.night.place.coords, "night light: time zone");
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let plan = nl::plan(&cfg, self.night.place.coords, now, &nl::local_offset);
        let before = self.night.target();
        self.night.initialized = true;
        self.night.cfg = cfg;
        self.night.plan = plan;
        if self.night.target() != before {
            self.night_light_fade(nl::FADE);
        }
        self.night_light_arm_schedule(now);
        self.publish_night_light();
    }

    /// Arm at most one wall-clock timerfd for the next schedule change.
    /// Leaves no timer running while disabled, on Always, or on equal manual
    /// times.
    fn night_light_arm_schedule(&mut self, now: i64) {
        use crate::nightlight as nl;
        use smithay::reexports::calloop::{generic::Generic, Interest, Mode, PostAction};
        use std::os::fd::AsFd;

        let want = nl::next_wake(&self.night.cfg, &self.night.plan, now, &nl::local_offset);
        if want == self.night.scheduled_at
            && (want.is_none() || self.night.schedule_timer.is_some())
        {
            return;
        }
        if let Some(t) = self.night.schedule_timer.take() {
            self.loop_handle.remove(t);
        }
        self.night.scheduled_at = None;
        let Some(at) = want else {
            return;
        };
        match nl::create_wall_timer(at) {
            Ok(fd) => {
                let source = Generic::new(fd, Interest::READ, Mode::Level);
                match self.loop_handle.insert_source(source, |_, fd, data| {
                    if !nl::drain_wall_timer(fd.as_fd()) {
                        return Ok(PostAction::Continue);
                    }
                    data.state.night.schedule_timer = None;
                    data.state.night.scheduled_at = None;
                    data.state.night_light_refresh();
                    Ok(PostAction::Remove)
                }) {
                    Ok(t) => {
                        self.night.schedule_timer = Some(t);
                        self.night.scheduled_at = Some(at);
                        return;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "night light: could not insert wall timer")
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "night light: timerfd failed; falling back to periodic timer")
            }
        }
        let wait =
            Duration::from_secs(at.saturating_sub(now).max(0) as u64).min(nl::SCHEDULE_RECHECK);
        match self
            .loop_handle
            .insert_source(Timer::from_duration(wait), |_, _, data| {
                data.state.night.schedule_timer = None;
                data.state.night.scheduled_at = None;
                data.state.night_light_refresh();
                TimeoutAction::Drop
            }) {
            Ok(t) => {
                self.night.schedule_timer = Some(t);
                self.night.scheduled_at = Some(at);
            }
            Err(e) => tracing::warn!(error = %e, "night light: could not arm the schedule timer"),
        }
    }

    /// Fade from what the screens show now to [`crate::nightlight::NightLight::target`]
    /// over `dur`. The fade's timer runs only while it fades.
    fn night_light_fade(&mut self, dur: Duration) {
        use crate::nightlight as nl;
        let to = self.night.target() as f64;
        self.night.fade = Some(nl::Fade {
            from: self.night.shown,
            to,
            start: std::time::Instant::now(),
            dur,
        });
        if dur.is_zero() {
            if let Some(t) = self.night.fade_timer.take() {
                self.loop_handle.remove(t);
            }
            self.night_light_step();
            return;
        }
        if self.night.fade_timer.is_some() {
            return;
        }
        match self
            .loop_handle
            .insert_source(Timer::from_duration(Duration::ZERO), |_, _, data| {
                if data.state.night_light_step() {
                    TimeoutAction::ToDuration(crate::nightlight::FADE_STEP)
                } else {
                    data.state.night.fade_timer = None;
                    TimeoutAction::Drop
                }
            }) {
            Ok(t) => self.night.fade_timer = Some(t),
            Err(e) => {
                tracing::warn!(error = %e, "night light: could not arm the fade timer; switching at once");
                self.night.fade = Some(nl::Fade {
                    dur: Duration::ZERO,
                    ..self.night.fade.unwrap()
                });
                self.night_light_step();
            }
        }
    }

    /// One fade step: move `shown` on and send it to the screens. Returns
    /// whether the fade goes on.
    fn night_light_step(&mut self) -> bool {
        let Some(fade) = self.night.fade else {
            return false;
        };
        let (k, done) = fade.at(std::time::Instant::now());
        self.night.shown = k;
        if done {
            self.night.fade = None;
        }
        self.night_light_apply();
        !done
    }

    /// Send the shown temperature to the screens.
    fn night_light_apply(&mut self) {
        if self.udev.is_some() {
            crate::udev::gamma_kick_all(self);
        } else if self.perf.backend != "drm" {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::info!("night light: a nested session has no display gamma, so the colour shows only on a TTY session");
            });
        }
    }

    /// `Core1.PreviewNightLight`: show `kelvin` at once (paced to
    /// [`crate::nightlight::FADE_STEP`] during bursts), or go back to the
    /// schedule for 0.
    pub fn night_light_preview(&mut self, kelvin: u32) {
        use crate::nightlight as nl;
        if let Some(t) = self.night.preview_timer.take() {
            self.loop_handle.remove(t);
        }
        if kelvin == 0 {
            if let Some(t) = self.night.preview_pace_timer.take() {
                self.loop_handle.remove(t);
            }
            self.night.last_preview_apply = None;
            if self.night.preview.take().is_some() {
                self.night_light_fade(nl::FADE / 2);
            }
            return;
        }
        let now = std::time::Instant::now();
        let k = kelvin.clamp(nl::MIN_K, nl::MAX_K);
        self.night.preview = Some((k, now + nl::PREVIEW_TIMEOUT));
        let want_q = nl::NightLight::quantize_k(k as f64);
        if self.night.fade.is_none() && self.night.shown_k() == want_q {
            if let Some(t) = self.night.preview_pace_timer.take() {
                self.loop_handle.remove(t);
            }
        } else {
            match self.night.preview_pace_wait(now) {
                None => {
                    if let Some(t) = self.night.preview_pace_timer.take() {
                        self.loop_handle.remove(t);
                    }
                    self.night.last_preview_apply = Some(now);
                    self.night_light_fade(Duration::ZERO);
                }
                Some(wait) => {
                    if self.night.preview_pace_timer.is_none() {
                        match self.loop_handle.insert_source(
                            Timer::from_duration(wait),
                            |_, _, data| {
                                data.state.night.preview_pace_timer = None;
                                if data.state.night.preview.is_some() {
                                    data.state.night.last_preview_apply =
                                        Some(std::time::Instant::now());
                                    data.state.night_light_fade(Duration::ZERO);
                                }
                                TimeoutAction::Drop
                            },
                        ) {
                            Ok(t) => self.night.preview_pace_timer = Some(t),
                            Err(_) => {
                                self.night.last_preview_apply = Some(now);
                                self.night_light_fade(Duration::ZERO);
                            }
                        }
                    }
                }
            }
        }
        match self.loop_handle.insert_source(
            Timer::from_duration(nl::PREVIEW_TIMEOUT),
            |_, _, data| {
                data.state.night.preview_timer = None;
                data.state.night_light_preview(0);
                TimeoutAction::Drop
            },
        ) {
            Ok(t) => self.night.preview_timer = Some(t),
            Err(_) => self.night_light_preview(0),
        }
    }

    /// Publish `Core1.NightLight` when it changed.
    pub fn publish_night_light(&mut self) {
        let supported = crate::udev::gamma_supported(self);
        let json = self.night.state_json(supported);
        if json == self.night.published {
            return;
        }
        self.night.published = json.clone();
        self.shared.set_night_light_json(json);
        if let Some(tx) = self.bus_signal_tx.as_ref() {
            let _ = tx.send(crate::bus::BusSignal::NightLightChanged);
        }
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
        let rect = Rectangle::new(loc, window.geometry().size);
        let on = self.output_under_window(window);
        let shown = |o: &&Output| !self.displays.mirrors.contains_key(&o.name());
        let geo = |o: &Output| self.space.output_geometry(o);
        self.space
            .outputs()
            .find(|o| on.as_ref() == Some(&o.name()))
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
        let sent = window.user_data().get::<SentScale>().map(|s| s.0.get());
        if sent != Some(scale) {
            apply_window_scale(window, scale);
        }
    }

    pub fn queue_redraw(&mut self) {
        self.dirty_all = true;
        self.arm_redraw_timer();
    }

    /// Schedule a redraw only for `output` and any mirror displays showing it.
    pub fn queue_redraw_output(&mut self, output: &smithay::output::Output) {
        self.queue_redraw_output_names([output.name()]);
    }

    /// Mark the named outputs and any mirrors showing them as dirty without
    /// arming the redraw timer. Used by immediate render entry points.
    pub(crate) fn mark_dirty_output_names<I>(&mut self, names: I)
    where
        I: IntoIterator<Item = String>,
    {
        if !self.dirty_all {
            for name in names {
                for (mirror, src) in &self.displays.mirrors {
                    if *src == name {
                        self.dirty_outputs.insert(mirror.clone());
                    }
                }
                self.dirty_outputs.insert(name);
            }
        }
    }

    /// Schedule a redraw only for the named outputs and any mirrors showing them.
    pub fn queue_redraw_output_names<I>(&mut self, names: I)
    where
        I: IntoIterator<Item = String>,
    {
        self.mark_dirty_output_names(names);
        self.arm_redraw_timer();
    }

    /// The surfaces of apps that move with the pointer: its picture, and what the
    /// user drags. They need frame callbacks like any other.
    pub(crate) fn pointer_surfaces(&self) -> Vec<WlSurface> {
        let cursor = match &self.cursor_status {
            smithay::input::pointer::CursorImageStatus::Surface(s) => Some(s.clone()),
            _ => None,
        };
        let icon = self.drag_icon.as_ref().map(|i| i.surface.clone());
        cursor.into_iter().chain(icon).collect()
    }

    /// Compute directional logical padding around the pointer from the active
    /// cursor surface bbox and hotspot, keeping at least 64 logical px on every
    /// side so standard and oversized cursors dirty neighbor screens cleanly.
    pub(crate) fn cursor_padding_logical(&self) -> (i32, i32, i32, i32) {
        const MIN_PAD: i32 = 64;
        let smithay::input::pointer::CursorImageStatus::Surface(surface) = &self.cursor_status
        else {
            return (MIN_PAD, MIN_PAD, MIN_PAD, MIN_PAD);
        };
        let hotspot = smithay::wayland::compositor::with_states(surface, |states| {
            states
                .data_map
                .get::<smithay::input::pointer::CursorImageSurfaceData>()
                .and_then(|data| data.lock().ok().map(|attrs| attrs.hotspot))
                .unwrap_or_default()
        });
        let bbox =
            smithay::desktop::utils::bbox_from_surface_tree(surface, (-hotspot.x, -hotspot.y));
        cursor_padding_from_bbox(bbox, MIN_PAD)
    }

    fn queue_redraw_cursor_box(
        &mut self,
        from: smithay::utils::Point<f64, Logical>,
        to: smithay::utils::Point<f64, Logical>,
        extra_pad: (i32, i32, i32, i32),
    ) {
        if self.dirty_all || self.overview_render_active() || self.ws_slide.is_some() {
            self.queue_redraw();
            return;
        }
        let pad = self.cursor_padding_logical();
        let pad_left = pad.0.max(extra_pad.0);
        let pad_top = pad.1.max(extra_pad.1);
        let pad_right = pad.2.max(extra_pad.2);
        let pad_bottom = pad.3.max(extra_pad.3);
        let min_x = (from.x.min(to.x).floor() as i32).saturating_sub(pad_left);
        let min_y = (from.y.min(to.y).floor() as i32).saturating_sub(pad_top);
        let max_x = (from.x.max(to.x).ceil() as i32).saturating_add(pad_right);
        let max_y = (from.y.max(to.y).ceil() as i32).saturating_add(pad_bottom);
        let box_rect = Rectangle::new(
            (min_x, min_y).into(),
            (
                max_x.saturating_sub(min_x).max(1),
                max_y.saturating_sub(min_y).max(1),
            )
                .into(),
        );
        let hit: Vec<String> = self
            .space
            .outputs()
            .filter(|o| {
                self.space
                    .output_geometry(o)
                    .is_some_and(|g| g.overlaps(box_rect))
            })
            .map(|o| o.name())
            .collect();
        if hit.is_empty() {
            self.queue_redraw();
        } else {
            self.queue_redraw_output_names(hit);
        }
    }

    /// Mark outputs whose geometry overlaps a cursor moving between `from` and
    /// `to`, padded by the active cursor surface bounds or at least 64 logical
    /// px so border crossings never leave cursor trails on the neighbor screen.
    pub fn queue_redraw_cursor_move(
        &mut self,
        from: smithay::utils::Point<f64, Logical>,
        to: smithay::utils::Point<f64, Logical>,
    ) {
        self.queue_redraw_cursor_box(from, to, (0, 0, 0, 0));
    }

    /// Mark only the outputs overlapping the cursor after a cursor image
    /// change. Deferred onto the idle list because Smithay calls
    /// `SeatHandler::cursor_image` while holding the pointer mutex.
    pub(crate) fn queue_redraw_cursor_change(&mut self, prev_pad: (i32, i32, i32, i32)) {
        self.cursor_redraw_pad = Some(match self.cursor_redraw_pad {
            Some(old) => (
                old.0.max(prev_pad.0),
                old.1.max(prev_pad.1),
                old.2.max(prev_pad.2),
                old.3.max(prev_pad.3),
            ),
            None => prev_pad,
        });
        if self.cursor_redraw_queued {
            return;
        }
        self.cursor_redraw_queued = true;
        self.loop_handle.insert_idle(|data| {
            let state = &mut data.state;
            state.cursor_redraw_queued = false;
            let prev = state.cursor_redraw_pad.take().unwrap_or((64, 64, 64, 64));
            let Some(at) = state.seat.get_pointer().map(|p| p.current_location()) else {
                state.queue_redraw();
                return;
            };
            state.queue_redraw_cursor_box(at, at, prev);
        });
    }

    /// Consume the accumulated dirty-output set for one udev render pass.
    pub(crate) fn take_dirty_outputs(&mut self) -> (bool, std::collections::HashSet<String>) {
        let all = std::mem::take(&mut self.dirty_all);
        let outs = std::mem::take(&mut self.dirty_outputs);
        (all, outs)
    }

    fn arm_redraw_timer(&mut self) {
        // Either backend can take a redraw: winit asks its nested window to repaint; the
        // TTY backend renders its DRM surfaces. No backend (bus-probe / tests) -> no-op.
        if (self.winit_redraw.is_none() && self.udev.is_none()) || self.redraw_queued {
            return;
        }
        self.redraw_queued = true;

        let timer =
            Timer::from_duration(redraw_delay(self.last_redraw_at, std::time::Instant::now()));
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

impl Drop for WorkspaceCore {
    /// Reap launchers we spawned so they don't orphan when the Core exits or panics —
    /// Rust's `Child` does NOT kill the process on drop. Belt-and-suspenders with the
    /// supervisor (which also reaps the Core's children): this covers a Core exit that
    /// the supervisor doesn't tear the session down for, e.g. a panic that unwinds out
    /// of the event loop. NOTE: the panic path relies on the default `panic = "unwind"`
    /// — a `panic = "abort"` profile would skip Drop (the supervisor still reaps then).
    fn drop(&mut self) {
        self.close_magic();
        self.shared.agents.shutdown();
        if let Some(child) = &mut self.prompt_child {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(child) = &mut self.portal_child {
            let _ = child.kill();
            let _ = child.wait();
        }
        for child in self
            .shot_children
            .iter_mut()
            .chain(self.lock.children.iter_mut())
        {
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

/// One frame at ~60 Hz. The redraw [`Timer`] coalesces damage within a frame
/// into a single [`WinitEvent::Redraw`](crate::winit).
const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

/// Remaining wait before the next scheduled redraw. After an idle gap at least
/// `FRAME_INTERVAL` long this is zero so input and unlock changes paint on the
/// next loop turn instead of sitting for a full frame period.
fn redraw_delay(last_redraw_at: Option<std::time::Instant>, now: std::time::Instant) -> Duration {
    last_redraw_at.map_or(Duration::ZERO, |last| {
        FRAME_INTERVAL.saturating_sub(now.saturating_duration_since(last))
    })
}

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
        "vmwgfx"
            | "virtio_gpu"
            | "virtio-gpu"
            | "vboxvideo"
            | "bochs-drm"
            | "bochs"
            | "cirrus"
            | "qxl"
            | "hyperv_drm"
            | "simpledrm"
    )
}

/// Per-client data. Smithay requires the compositor's per-client state to be
/// reachable via [`ClientData`].
#[derive(Default)]
pub struct ClientState {
    pub(crate) wayland_peer: Option<crate::live::controls::PeerSocket>,
    pub compositor_state: CompositorClientState,
    pub(crate) flatpak_scope: Option<std::sync::Arc<str>>,
    pub(crate) locker: Option<calloop::channel::Sender<DbusCmd>>,
    /// May this client bind `zwlr_screencopy_v1` and the ext capture globals
    /// (see `crate::screencopy::screencast_visible`)? Decided ONCE, from the connecting
    /// socket's peer credentials, before the client has sent a single request — so the
    /// answer cannot be influenced by anything the client does later. See
    /// [`crate::authz::peer_is_screencast_portal`].
    pub screencast_allowed: bool,
    /// May this client see `zwlr_layer_shell_v1`? False for Flatpak and Snap apps: a
    /// layer surface can cover the shell, look like workspace-prompt, take the keyboard and
    /// with it the clipboard. Decided once at accept time, like `screencast_allowed`.
    /// See [`crate::authz::peer_sandbox`].
    pub layer_shell_allowed: bool,
    /// Is this workspace-prompt? Decided once at accept time from the pid, like the fields
    /// above. See [`WorkspaceCore::is_prompt_surface`].
    pub(crate) prompt: bool,
    /// Does it speak for the X11 apps? Decided once at accept time, like the fields above.
    /// See [`crate::authz::peer_is_x11_bridge`].
    pub(crate) x11_bridge: bool,
}

impl ClientState {
    /// Build the per-client state for a freshly accepted connection, resolving the
    /// screencast and layer-shell permissions from the socket's peer credentials while
    /// they are still unambiguous (the peer is alive and has done nothing yet).
    /// `prompts` are the processes of workspace-prompt that the Core started and has not reaped.
    fn for_stream(
        stream: &std::os::unix::net::UnixStream,
        mut prompts: impl Iterator<Item = u32>,
    ) -> Self {
        use std::os::fd::AsFd;
        let pid = smithay::reexports::rustix::net::sockopt::socket_peercred(stream)
            .map(|c| c.pid.as_raw_nonzero().get().unsigned_abs());
        let screencast_allowed = crate::authz::peer_is_screencast_portal(stream.as_fd());
        let mut flatpak_scope = None;
        let sandbox = crate::authz::peer_sandbox(stream.as_fd(), &mut flatpak_scope);
        if let Some(sandbox) = sandbox {
            tracing::info!(
                ?sandbox,
                "layer-shell hidden from a sandboxed wayland client"
            );
        }
        Self {
            compositor_state: CompositorClientState::default(),
            locker: None,
            wayland_peer: Some(crate::live::controls::PeerSocket::new(stream)),
            screencast_allowed,
            layer_shell_allowed: sandbox.is_none(),
            prompt: pid.is_ok_and(|pid| prompts.any(|p| p == pid)),
            x11_bridge: sandbox.is_none() && crate::authz::peer_is_x11_bridge(stream.as_fd()),
            flatpak_scope,
        }
    }
}

/// Did one of `pids` open `client`'s connection? The kernel records the peer's
/// credentials when it connects, so a client cannot pick its own answer.
pub(crate) fn client_pid_in(
    dh: &smithay::reexports::wayland_server::DisplayHandle,
    client: &smithay::reexports::wayland_server::Client,
    pids: &[u32],
) -> bool {
    client
        .get_credentials(dh)
        .is_ok_and(|c| u32::try_from(c.pid).is_ok_and(|pid| pids.contains(&pid)))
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
        if let Some(tx) = &self.locker {
            let _ = tx.send(DbusCmd::LockerGone(_client_id));
        }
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
const MODAL_NS_PREFIX: &str = "workspace-prompt-";

/// A layer namespace as it may appear in the log. The modal's namespace is a secret
/// (see [`modal_namespace_token`]) and logs are readable by more than the prompt, so
/// anything with the modal prefix keeps only the prefix.
pub(crate) fn loggable_namespace(ns: &str) -> &str {
    if ns.starts_with(MODAL_NS_PREFIX) {
        "workspace-prompt-<redacted>"
    } else {
        ns
    }
}

pub(crate) fn inherit_control_fd(
    command: &mut std::process::Command,
    child_fd: std::os::fd::RawFd,
) {
    // SAFETY: dup2 and fcntl are async-signal-safe after fork. Clear
    // CLOEXEC even when the kernel already assigned fd 3. In that case
    // dup2 leaves the flag in place and exec would close the channel.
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
}

/// Stop `command`'s child from ever writing a core dump. workspace-prompt and workspace-portal carry
/// polkit passwords as JS strings that nothing can zero, so a crash under systemd-coredump
/// (or a plain `core` file pattern) would put the password on disk. The child gets
/// RLIMIT_CORE 0 for both the soft and the hard limit, so it cannot raise it again;
/// systemd-coredump honors the limit and stores no core. Voice uses this limit too.
/// setrlimit is a single syscall with no allocation or locking, so it is safe in pre_exec.
pub(crate) fn deny_core_dumps(command: &mut std::process::Command) {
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

/// Start `command`'s child with the usual memory score of 0. The Core has -100, so Linux
/// closes it late when the memory is full. A child inherits that, and so does every app that
/// it opens. The child writes its own score before exec, so it can't start anything with the
/// old one. An error only leaves the score as it is.
///
/// The lock screen keeps the low score, because the session needs it and it opens nothing. So
/// do tools that end at once, like the one that plays a sound. The test
/// `every_start_sets_the_memory_score` has the whole list.
pub(crate) fn usual_memory_score(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `raise_low_score` makes only async-signal-safe calls.
    unsafe {
        command.pre_exec(|| {
            raise_low_score(c"/proc/self/oom_score_adj");
            Ok(())
        });
    }
}

/// Write 0 into a score file that has a number below 0. Runs between fork and exec: open,
/// pread, pwrite and close only.
fn raise_low_score(file: &std::ffi::CStr) {
    let mut sign = 0u8;
    // SAFETY: `file` ends in a zero byte, and `sign` has room for the one byte read.
    unsafe {
        let fd = libc::open(file.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC);
        if fd < 0 {
            return;
        }
        if libc::pread(fd, (&raw mut sign).cast(), 1, 0) == 1 && sign == b'-' {
            libc::pwrite(fd, c"0".as_ptr().cast(), 1, 0);
        }
        libc::close(fd);
    }
}

/// A per-spawn, unguessable namespace for workspace-prompt's modal layer surface. The security
/// of the modal role rests on this being secret: 128 bits from getrandom(2), hex-encoded
/// onto a `workspace-prompt-` prefix (kept for log/debug legibility). A local attacker who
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
    use super::{
        cancel_owns_pending, loggable_namespace, modal_namespace_token, modal_token_from_bytes,
    };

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
    fn a_locked_screen_grants_no_modal() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = super::WorkspaceCore::new(&mut events, display);
        state.set_modal("prompt".into(), true);
        assert_eq!(state.pending_modal.as_deref(), Some("prompt"));
        state.set_modal("prompt".into(), false);
        state.cover_session();
        state.set_modal("prompt".into(), true);
        assert!(state.pending_modal.is_none() && state.modal.is_none());
    }

    #[test]
    fn the_modal_namespace_never_reaches_the_log() {
        let token = modal_namespace_token().expect("kernel randomness");
        assert_eq!(loggable_namespace(&token), "workspace-prompt-<redacted>");
        assert!(!loggable_namespace(&token).contains(&token[16..]));
        assert_eq!(loggable_namespace("workspace-bar"), "workspace-bar");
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
        assert!(a.starts_with("workspace-prompt-"));
        assert_eq!(a.len(), "workspace-prompt-".len() + 32);
        assert!(a["workspace-prompt-".len()..]
            .bytes()
            .all(|c| c.is_ascii_hexdigit()));
        // A bare, whitespace-free token (control.rs `valid_name` must accept it).
        assert!(!a.contains('/') && !a.contains("..") && !a.chars().any(char::is_whitespace));
        // Two draws must differ — a guessable/constant token would defeat the modal role.
        assert_ne!(a, b);
    }

    #[test]
    fn modal_token_format_is_prefix_then_lowercase_hex() {
        let bytes = [
            0x00, 0x01, 0x0f, 0x10, 0x7f, 0x80, 0xab, 0xcd, 0xef, 0xff, 0x12, 0x34, 0x56, 0x78,
            0x9a, 0xbc,
        ];
        assert_eq!(
            modal_token_from_bytes(&bytes),
            "workspace-prompt-00010f107f80abcdefff123456789abc"
        );
    }

    #[test]
    fn layer_shell_is_hidden_from_a_sandboxed_client() {
        use smithay::reexports::wayland_server::Display;
        use std::sync::Arc;
        let display: Display<()> = Display::new().expect("wayland display");
        let mut dh = display.handle();
        let client_with = |dh: &mut smithay::reexports::wayland_server::DisplayHandle,
                           allowed: bool| {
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
    fn the_prompt_is_known_by_the_process_that_connected() {
        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let me = std::process::id();
        let prompt =
            |pids: &[u32]| super::ClientState::for_stream(&ours, pids.iter().copied()).prompt;
        assert!(prompt(&[1, me]));
        assert!(!prompt(&[1]));
        assert!(!prompt(&[]));
    }

    /// workspace-shot's overlay is recognised by the pid that opened its Wayland
    /// connection. A socketpair's peer is this test process.
    #[test]
    fn a_client_is_matched_by_the_pid_that_connected() {
        use smithay::reexports::wayland_server::Display;
        use std::sync::Arc;
        let display: Display<()> = Display::new().expect("wayland display");
        let mut dh = display.handle();
        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let client = dh
            .insert_client(ours, Arc::new(super::ClientState::default()))
            .unwrap();
        let me = std::process::id();
        assert!(super::client_pid_in(&dh, &client, &[me]));
        assert!(super::client_pid_in(&dh, &client, &[1, me]));
        assert!(!super::client_pid_in(&dh, &client, &[]));
        assert!(!super::client_pid_in(&dh, &client, &[me.wrapping_add(1)]));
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

/// `layout` config section (`config.json`): tile gap, edge margin + the mode
/// NEW workspaces start in. Cached until [`crate::cfgwatch`] reports a change (or for two
/// seconds while it polls): the compositor must never sync-read a file per
/// layout pass.
#[derive(Clone)]
pub struct LayoutCfg {
    /// `layout.gap`: px between the windows a layout places.
    pub gap: i32,
    /// `layout.edgeMargin`: px between those windows and the work-area edge.
    /// Equal to `gap` when the key is missing or not an integer.
    pub edge_margin: i32,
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
    /// `layout.fullscreenToNewWorkspace` (default on): a window that goes fullscreen
    /// gets a workspace of its own. Like `maximize`, only on screens that have
    /// workspaces.
    pub fullscreen_own_workspace: bool,
    /// `layout.outputs`: the layout mode a screen other than the main one uses,
    /// keyed by connector name, with `secondary` standing for every other screen.
    /// See [`crate::layout::mode_for_output`].
    pub output_modes: std::sync::Arc<Vec<(String, crate::layout::LayoutKind)>>,
    /// `layout.workspaceStrip`: where the overview's workspace strip sits and so
    /// which way workspaces slide. `None` = `auto`: follow the bar (a side bar puts
    /// the strip beside it; otherwise on top).
    pub workspace_strip: Option<crate::overview::StripEdge>,
    /// `layout.edgeSnap`: dragging a window to a screen edge snaps it. On by
    /// default. Keyboard snapping works either way.
    pub edge_snap: bool,
    /// `layout.snapGap`: snapped halves and quarters keep `edge_margin` from
    /// the work area's edges and half of `gap` on each side they share, so two
    /// snapped neighbours are `gap` apart, as tiles are. On by default; off
    /// puts them edge to edge.
    pub snap_gap: bool,
    /// `layout.maximizeGap`: a window the user maximises fills the work area
    /// less `edge_margin` all round instead of the whole work area. Off by
    /// default. Fullscreen never keeps a gap.
    pub maximize_gap: bool,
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

/// What [`WorkspaceCore::config_file_changed`] compares between reads: the gap, the
/// edge margin, the snap gap and maximise gap switches and the per-screen
/// modes, the values a change of which re-arranges (a re-arrange refits
/// snapped windows to the new gap).
type SeenLayoutCfg = (
    i32,
    i32,
    bool,
    bool,
    Vec<(String, crate::layout::LayoutKind)>,
);

/// The mode new workspaces start in when `layout.newWorkspaces` is missing or
/// not a mode the core knows: Chill.
pub const DEFAULT_LAYOUT: crate::layout::LayoutKind = crate::layout::LayoutKind::Chill;

/// Apply the same edge margin on a maximise request and a layout refit.
pub(crate) fn maximize_area(area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let cfg = layout_config();
    maximized_rect(
        area,
        cfg.maximize_gap,
        crate::layout::tiled::even_px(cfg.edge_margin),
    )
}

/// The rectangle a window the user maximises gets in
/// the work area `area`. With `layout.maximizeGap` on it keeps `edge` px from
/// every side, unless that would leave nothing. Pure.
pub fn maximized_rect(
    area: Rectangle<i32, Logical>,
    keep_gap: bool,
    edge: i32,
) -> Rectangle<i32, Logical> {
    if !keep_gap || edge <= 0 || area.size.w <= 2 * edge || area.size.h <= 2 * edge {
        return area;
    }
    Rectangle::new(
        (area.loc.x + edge, area.loc.y + edge).into(),
        (area.size.w - 2 * edge, area.size.h - 2 * edge).into(),
    )
}

#[cfg(test)]
thread_local! {
    /// Per-test `layout` section, so a test can run with other settings.
    static TEST_LAYOUT: std::cell::RefCell<Option<LayoutCfg>> =
        const { std::cell::RefCell::new(None) };
}

/// The user changes the config inside of [`with_test_layout`].
#[cfg(test)]
pub(crate) fn change_test_layout(layout: serde_json::Value) {
    let cfg = parse_layout_cfg(Some(&serde_json::json!({ "layout": layout })));
    TEST_LAYOUT.with(|t| *t.borrow_mut() = Some(cfg));
}

/// Run `f` with `layout` as that section of the config, on this thread only.
#[cfg(test)]
pub(crate) fn with_test_layout<R>(layout: serde_json::Value, f: impl FnOnce() -> R) -> R {
    change_test_layout(layout);
    let out = f();
    TEST_LAYOUT.with(|t| *t.borrow_mut() = None);
    out
}

pub fn layout_config() -> LayoutCfg {
    #[cfg(test)]
    if let Some(cfg) = TEST_LAYOUT.with(|t| t.borrow().clone()) {
        return cfg;
    }
    use std::sync::Mutex;
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<LayoutCfg>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, parse_layout_cfg)
}

/// The `layout` section of a config document; defaults for anything missing.
fn parse_layout_cfg(doc: Option<&serde_json::Value>) -> LayoutCfg {
    (|| {
        let l = doc?.get("layout")?;
        let px = |key: &str| l.get(key).and_then(|g| g.as_i64()).map(|g| g.clamp(0, 128) as i32);
        let gap = px("gap").unwrap_or(crate::layout::tiled::DEFAULT_GAP);
        let mode = l
            .get("newWorkspaces")
            .and_then(|m| m.as_str())
            .and_then(crate::layout::LayoutKind::from_mode);
        Some(LayoutCfg {
            gap,
            edge_margin: px("edgeMargin").unwrap_or(gap),
            new_workspaces: mode.unwrap_or(DEFAULT_LAYOUT),
            workspaces_only_on_primary: l
                .get("workspacesOnlyOnPrimary")
                .and_then(|b| b.as_bool())
                .unwrap_or(false),
            maximize: MaximizeMode::from_layout(l),
            fullscreen_own_workspace: l
                .get("fullscreenToNewWorkspace")
                .and_then(|b| b.as_bool())
                .unwrap_or(true),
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
            edge_snap: l.get("edgeSnap").and_then(|b| b.as_bool()).unwrap_or(true),
            snap_gap: l.get("snapGap").and_then(|b| b.as_bool()).unwrap_or(true),
            maximize_gap: l.get("maximizeGap").and_then(|b| b.as_bool()).unwrap_or(false),
        })
    })()
    .unwrap_or(LayoutCfg {
        gap: crate::layout::tiled::DEFAULT_GAP,
        edge_margin: crate::layout::tiled::DEFAULT_GAP,
        new_workspaces: DEFAULT_LAYOUT,
        workspaces_only_on_primary: false,
        maximize: MaximizeMode::Auto,
        fullscreen_own_workspace: true,
        output_modes: std::sync::Arc::new(Vec::new()),
        workspace_strip: None,
        edge_snap: true,
        snap_gap: true,
        maximize_gap: false,
    })
}

/// Send `sig` to child process `pid`. The caller must hold the unreaped
/// [`std::process::Child`] for `pid`, so the pid cannot name another process.
/// Refuses pids that `kill(2)` would read as a process group or "everyone".
fn signal_child(pid: u32, sig: libc::c_int) -> std::io::Result<()> {
    let pid = libc::pid_t::try_from(pid)
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a single process id")
        })?;
    // SAFETY: plain syscall with no pointers.
    if unsafe { libc::kill(pid, sig) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Default glibc malloc tunables for the GJS helpers the compositor spawns, so
/// large temporary buffers return to the kernel instead of staying pinned in
/// glibc arenas. session/lib/run-gjs.sh sets the same string for the systemd
/// components; a test below keeps the two equal.
pub(crate) const DEFAULT_GJS_GLIBC_TUNABLES: &str =
    "glibc.malloc.mmap_threshold=1048576:glibc.malloc.arena_max=2";

/// Set next to the default so apps.js strips it from launched apps, whose
/// threads arena_max=2 would throttle. A user's own GLIBC_TUNABLES has no marker.
const DEFAULT_GJS_GLIBC_TUNABLES_MARKER: &str = "WORKSPACE_DEFAULT_GLIBC_TUNABLES";

/// Apply the default `GLIBC_TUNABLES` and its marker on a GJS helper command
/// unless the compositor environment already provides a non-empty value.
pub(crate) fn apply_gjs_glibc_tunables(command: &mut std::process::Command) {
    apply_gjs_glibc_tunables_with(command, std::env::var_os("GLIBC_TUNABLES").as_deref());
}

fn apply_gjs_glibc_tunables_with(
    command: &mut std::process::Command,
    existing: Option<&std::ffi::OsStr>,
) {
    if existing.is_none_or(|v| v.is_empty()) {
        command.env("GLIBC_TUNABLES", DEFAULT_GJS_GLIBC_TUNABLES);
        command.env(DEFAULT_GJS_GLIBC_TUNABLES_MARKER, "1");
    }
}

/// The launcher's layer-shell namespace (launcher.js sets it).
const LAUNCHER_NAMESPACE: &str = "workspace-launcher";

/// Treat a held shortcut as a repeat until its release or a gap in events.
pub(crate) const SHORTCUT_REPEAT_WINDOW: Duration = Duration::from_secs(1);

/// A launcher that exits within this long of a show toggle lost that toggle.
const LAUNCHER_LOST_SHOW_WINDOW: Duration = Duration::from_secs(1);

/// How long stage 2 waits for a grid surface before spawning `workspace-grid --show`.
/// A grid the dock started sends `SetState(2)` right after presenting its
/// window, and the surface can reach the Core a little after the bus call.
const GRID_SPAWN_DEFER: Duration = Duration::from_millis(150);

/// How long after one app grid pre-warm the overview starts no other. A grid
/// the dock started is not a Core child and may have no surface yet; a pre-warm
/// then only hands its arguments to that grid and exits.
const GRID_PREWARM_THROTTLE: Duration = Duration::from_secs(10);

/// Whether opening the overview should start the app grid ahead of an open:
/// not in low memory mode, not while a grid runs (a hidden grid keeps its
/// surface, a starting one is a Core child), and not within
/// [`GRID_PREWARM_THROTTLE`] of the last start.
fn grid_prewarm_wanted(low_memory: bool, grid_running: bool, since_last: Option<Duration>) -> bool {
    !low_memory && !grid_running && since_last.is_none_or(|d| d >= GRID_PREWARM_THROTTLE)
}

/// `shell.lowMemory` in config.json: only `true` turns it on, as in the shell's
/// workspace-theme/idle-exit.js. Re-read after [`crate::cfgwatch`] reports a change.
pub fn low_memory_mode() -> bool {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<bool>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, parse_low_memory)
}

fn parse_low_memory(doc: Option<&serde_json::Value>) -> bool {
    doc.and_then(|d| d.get("shell"))
        .and_then(|s| s.get("lowMemory"))
        == Some(&serde_json::Value::Bool(true))
}

/// How long after a clean grid exit during stage 2 the Core checks again.
const GRID_RETRY_DELAY: Duration = Duration::from_millis(400);

/// Checks after clean grid exits per stage 2 entry.
pub(crate) const GRID_RETRY_LIMIT: u8 = 2;

/// Follow-up action when a core-spawned `workspace-grid` process exits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GridExitAction {
    None,
    FallbackToPicker,
    CheckAgain,
}

fn grid_exit_action(
    crashed: bool,
    app_grid: bool,
    has_surface: bool,
    retries: u8,
) -> GridExitAction {
    if !app_grid || has_surface {
        return GridExitAction::None;
    }
    // A `--show` that became a remote of an instance on its idle exit fails when
    // that instance quits before it answers, and exits non-zero although nothing
    // crashed. Check once more before giving up. A grid that really crashes at
    // startup costs one more spawn.
    if crashed && retries > 0 {
        return GridExitAction::FallbackToPicker;
    }
    if retries < GRID_RETRY_LIMIT {
        return GridExitAction::CheckAgain;
    }
    // The checks ran out and still nothing draws stage 2: the window picker is
    // better than an empty stage that holds the keyboard.
    GridExitAction::FallbackToPicker
}

/// Resolve a shell component's launch script: an explicit per-component env
/// override wins; else `$WORKSPACE_ROOT/<rel>` (the installed prefix, without
/// which an installed session finds none of them); else the in-tree dev path
/// baked at build time.
pub(crate) fn component_script(env_var: &str, rel: &str) -> OsString {
    if let Some(explicit) = std::env::var_os(env_var) {
        if !explicit.is_empty() {
            return explicit;
        }
    }
    component_path(rel)
}

/// A file of the shell, in the installed prefix or the source tree.
pub(crate) fn component_path(rel: &str) -> OsString {
    if let Some(root) = std::env::var_os("WORKSPACE_ROOT") {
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
/// - **supervisor-passed**: `WORKSPACE_WAYLAND_FD=<n>` names an inherited fd the
///   supervisor bound and holds open across compositor restarts.
///
/// Returns an owned [`UnixListener`] set non-blocking (the accept loop is
/// level-triggered). `None` when neither convention applies → self-bind.
fn inherited_wayland_listener() -> Option<std::os::unix::net::UnixListener> {
    use std::os::unix::io::FromRawFd;
    use std::os::unix::net::UnixListener;

    let fd: i32 = if let Some(n) = std::env::var_os("WORKSPACE_WAYLAND_FD") {
        let n = n.to_string_lossy().trim().parse::<i32>().ok()?;
        if n < 3 {
            tracing::warn!(fd = n, "WORKSPACE_WAYLAND_FD below 3; ignoring");
            return None;
        }
        n
    } else {
        // systemd socket activation. LISTEN_PID must be PRESENT, parseable, and
        // equal to our PID: a leaked LISTEN_FDS from a parent must NOT make us
        // adopt an unrelated inherited descriptor instead of self-binding.
        let count = std::env::var("LISTEN_FDS")
            .ok()?
            .trim()
            .parse::<i32>()
            .ok()?;
        if count < 1 {
            return None;
        }
        let pid = std::env::var("LISTEN_PID")
            .ok()?
            .trim()
            .parse::<i32>()
            .ok()?;
        if pid != std::process::id() as i32 {
            tracing::warn!(
                listen_pid = pid,
                "LISTEN_PID is not us; ignoring socket activation"
            );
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
        tracing::warn!(
            fd,
            "inherited wayland fd is not a listening AF_UNIX socket; self-binding"
        );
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
    std::env::remove_var("WORKSPACE_WAYLAND_FD");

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

    #[test]
    fn fullscreen_own_workspace_defaults_on() {
        let v = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        let cfg = |s: &str| super::parse_layout_cfg(Some(&v(s))).fullscreen_own_workspace;
        assert!(cfg(r#"{}"#));
        assert!(cfg(r#"{"layout":{}}"#));
        assert!(!cfg(r#"{"layout":{"fullscreenToNewWorkspace":false}}"#));
        assert!(cfg(r#"{"layout":{"fullscreenToNewWorkspace":"no"}}"#));
    }
}

#[cfg(test)]
mod layout_spacing_tests {
    use super::parse_layout_cfg;

    fn spacing(doc: &str) -> (i32, i32) {
        let v = serde_json::from_str::<serde_json::Value>(doc).unwrap();
        let cfg = parse_layout_cfg(Some(&v));
        (cfg.gap, cfg.edge_margin)
    }

    #[test]
    fn the_default_gap_and_edge_margin_are_8_px() {
        assert_eq!(crate::layout::tiled::DEFAULT_GAP, 8);
        let none = parse_layout_cfg(None);
        assert_eq!((none.gap, none.edge_margin), (8, 8), "no config file");
        assert_eq!(spacing("{}"), (8, 8), "no layout section");
        assert_eq!(spacing(r#"{"layout":{}}"#), (8, 8), "empty layout section");
    }

    #[test]
    fn the_edge_margin_falls_back_to_the_gap() {
        assert_eq!(
            spacing(r#"{"layout":{"gap":4}}"#),
            (4, 4),
            "an old config keeps its 4 px"
        );
        assert_eq!(spacing(r#"{"layout":{"gap":12}}"#), (12, 12));
        assert_eq!(
            spacing(r#"{"layout":{"gap":12,"edgeMargin":"wide"}}"#),
            (12, 12),
            "not a number"
        );
        assert_eq!(
            spacing(r#"{"layout":{"gap":12,"edgeMargin":2.5}}"#),
            (12, 12),
            "not an integer"
        );
        assert_eq!(
            spacing(r#"{"layout":{"gap":12,"edgeMargin":null}}"#),
            (12, 12)
        );
        assert_eq!(
            spacing(r#"{"layout":{"gap":500}}"#),
            (128, 128),
            "the fallback uses the clamped gap"
        );
    }

    #[test]
    fn a_set_edge_margin_is_used_and_clamped_like_the_gap() {
        assert_eq!(spacing(r#"{"layout":{"gap":8,"edgeMargin":24}}"#), (8, 24));
        assert_eq!(
            spacing(r#"{"layout":{"edgeMargin":0}}"#),
            (8, 0),
            "zero is a real value"
        );
        assert_eq!(spacing(r#"{"layout":{"edgeMargin":-5}}"#), (8, 0));
        assert_eq!(spacing(r#"{"layout":{"edgeMargin":1000}}"#), (8, 128));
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
        // workspace-bar: 250 ms debounce after the monitor set changes, then a 380 ms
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
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        // Signal 0 checks the pid without delivering anything.
        assert!(signal_child(child.id(), 0).is_ok());
        assert!(signal_child(child.id(), libc::SIGTERM).is_ok());
        let status = child.wait().expect("reap sleep");
        assert!(!status.success());
    }
}

#[cfg(test)]
mod helper_spawn_tests {
    use super::{
        apply_gjs_glibc_tunables_with, grid_exit_action, grid_prewarm_wanted, parse_low_memory,
        GridExitAction, DEFAULT_GJS_GLIBC_TUNABLES, DEFAULT_GJS_GLIBC_TUNABLES_MARKER,
        GRID_PREWARM_THROTTLE, GRID_RETRY_LIMIT,
    };
    use std::ffi::OsStr;
    use std::time::Duration;

    fn env_of(cmd: &std::process::Command, name: &str) -> Option<String> {
        cmd.get_envs()
            .find(|(k, _)| *k == OsStr::new(name))
            .and_then(|(_, v)| v.map(|s| s.to_string_lossy().into_owned()))
    }

    fn with_existing(existing: Option<&str>) -> std::process::Command {
        let mut cmd = std::process::Command::new("true");
        apply_gjs_glibc_tunables_with(&mut cmd, existing.map(OsStr::new));
        cmd
    }

    #[test]
    fn only_a_low_memory_score_is_raised() {
        use std::os::unix::ffi::OsStrExt;
        let file = std::env::temp_dir().join(format!("ws-score-{}", std::process::id()));
        let name = std::ffi::CString::new(file.as_os_str().as_bytes()).unwrap();
        // Linux takes the one byte as the whole number. A normal file keeps the rest.
        for (before, after) in [("-100\n", "0100\n"), ("0\n", "0\n"), ("200\n", "200\n")] {
            std::fs::write(&file, before).unwrap();
            super::raise_low_score(&name);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), after);
        }
        std::fs::remove_file(&file).unwrap();
        super::raise_low_score(&name);
        assert!(!file.exists());
    }

    #[test]
    fn a_started_program_never_has_a_low_memory_score() {
        use std::os::unix::process::CommandExt;
        let score = |first: &'static str| {
            let mut command = std::process::Command::new("cat");
            command.arg("/proc/self/oom_score_adj");
            // SAFETY: a test. The child writes a short string to a file.
            unsafe {
                command
                    .pre_exec(move || std::fs::write("/proc/self/oom_score_adj", first).or(Ok(())));
            }
            super::usual_memory_score(&mut command);
            let out = command.output().unwrap().stdout;
            String::from_utf8(out)
                .unwrap()
                .trim()
                .parse::<i32>()
                .unwrap()
        };
        // Everyone may raise a score, and only root may lower it. For others this checks
        // that the program starts and keeps what it had.
        assert!(score("-100") >= 0);
        assert_eq!(score("900"), 900);
    }

    /// A forgotten start gives the low score to a program and to everything it opens. So each
    /// function that starts one calls `usual_memory_score`, or stands here with the reason.
    #[test]
    fn every_start_sets_the_memory_score() {
        // The file, and the rest of the line after `Command::new(`.
        const OTHERS: &[(&str, &str)] = &[
            // The lock screen, which the session needs.
            ("session_lock.rs", "path);"),
            // They raise their own score.
            ("agent/live.rs", "\"/usr/bin/systemd-run\");"),
            ("iconhelper.rs", "exe);"),
            ("live/launch.rs", "\"/usr/bin/bwrap\");"),
            // The function that gets the command sets it.
            ("magic/mod.rs", "crate::state::component_script("),
            ("search_panel.rs", "\"gjs\");"),
            ("search_panel.rs", "GSETTINGS);"),
            ("voice/card.rs", "\"/usr/bin/gsettings\");"),
            // The program that starts this helper sets it.
            (
                "main.rs",
                "args.next().ok_or(io::ErrorKind::InvalidInput)?);",
            ),
            // They end at once and open nothing.
            ("agent/x11.rs", "\"timeout\")"),
            ("appsearch.rs", "\"systemd-run\")"),
            ("live/controls/bus/guard.rs", "\"/usr/bin/gsettings\")"),
            ("sounds.rs", "\"pw-play\")"),
            ("sounds.rs", "\"paplay\")"),
            ("state.rs", "\"timeout\")"),
            ("usage.rs", "program)"),
            ("voice/tools.rs", "\"/usr/bin/wpctl\");"),
        ];
        fn files(dir: &std::path::Path, all: &mut Vec<std::path::PathBuf>) {
            for path in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
                let name = path.file_name().unwrap().to_string_lossy();
                let tests = name.contains("test") || name == "regression" || name == "bin";
                if path.is_dir() && !tests {
                    files(&path, all);
                } else if name.ends_with(".rs") && !tests {
                    all.push(path);
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut all = Vec::new();
        files(&src, &mut all);
        let depth = |line: &str| line.len() - line.trim_start().len();
        let function = |line: &str| {
            let line = line.trim_start();
            line.starts_with("fn ") || line.starts_with("pub") && line.contains(" fn ")
        };
        let mut found = 0;
        let mut forgotten = Vec::new();
        for path in all {
            let code = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = code.lines().collect();
            let file = path.strip_prefix(&src).unwrap().to_str().unwrap();
            for (i, line) in lines.iter().enumerate() {
                let Some((_, program)) = line.split_once("Command::new(") else {
                    continue;
                };
                let around = |n: &usize| function(lines[*n]) && depth(lines[*n]) < depth(line);
                let Some(first) = (0..i).rev().find(around) else {
                    continue;
                };
                // Code of a module inside a file is a test, like a function marked as one.
                let mut above = lines[..=first].iter().rev();
                let outer = above.find(|l| l.starts_with(char::is_alphabetic));
                let module = outer.is_some_and(|l| l.starts_with("mod ") || l.contains(" mod "));
                if module || first > 0 && lines[first - 1].trim() == "#[test]" {
                    continue;
                }
                found += 1;
                let end = " ".repeat(depth(lines[first])) + "}";
                let mut body = lines[i..].iter().take_while(|l| **l != end);
                let sets = body.any(|l| l.contains("usual_memory_score("));
                if !sets && !OTHERS.contains(&(file, program)) {
                    forgotten.push(format!("{file}:{}: {}", i + 1, line.trim()));
                }
            }
        }
        assert!(found > 30, "only {found} starts found");
        assert!(forgotten.is_empty(), "{forgotten:#?}");
    }

    #[test]
    fn gjs_glibc_tunables_default_carries_its_marker() {
        for existing in [None, Some("")] {
            let cmd = with_existing(existing);
            assert_eq!(
                env_of(&cmd, "GLIBC_TUNABLES").as_deref(),
                Some(DEFAULT_GJS_GLIBC_TUNABLES)
            );
            assert_eq!(
                env_of(&cmd, DEFAULT_GJS_GLIBC_TUNABLES_MARKER).as_deref(),
                Some("1")
            );
        }
        let cmd = with_existing(Some("glibc.malloc.tcache_count=0"));
        assert_eq!(
            env_of(&cmd, "GLIBC_TUNABLES"),
            None,
            "the user's value is inherited"
        );
        assert_eq!(
            env_of(&cmd, DEFAULT_GJS_GLIBC_TUNABLES_MARKER),
            None,
            "and never marked"
        );
    }

    #[test]
    fn gjs_glibc_tunables_match_run_gjs() {
        let script = include_str!("../../session/lib/run-gjs.sh");
        assert!(
            script.contains(&format!("GLIBC_TUNABLES=\"{DEFAULT_GJS_GLIBC_TUNABLES}\"")),
            "session/lib/run-gjs.sh must set the same default as DEFAULT_GJS_GLIBC_TUNABLES"
        );
        let script = include_str!("../../workspace-grid/run-grid.sh");
        assert!(
            script.contains(&format!("GLIBC_TUNABLES=\"{DEFAULT_GJS_GLIBC_TUNABLES}\"")),
            "workspace-grid/run-grid.sh must set the same default as DEFAULT_GJS_GLIBC_TUNABLES"
        );
    }

    #[test]
    fn grid_prewarm_only_when_useful() {
        let long = Some(GRID_PREWARM_THROTTLE);
        assert!(
            grid_prewarm_wanted(false, false, None),
            "first overview open starts the grid"
        );
        assert!(
            grid_prewarm_wanted(false, false, long),
            "after the throttle it starts again"
        );
        assert!(
            !grid_prewarm_wanted(true, false, None),
            "never in low memory mode"
        );
        assert!(
            !grid_prewarm_wanted(false, true, None),
            "never while a grid runs"
        );
        assert!(
            !grid_prewarm_wanted(false, false, Some(Duration::from_secs(5))),
            "not again within the throttle"
        );
    }

    #[test]
    fn low_memory_reads_only_true() {
        let doc = |v: serde_json::Value| parse_low_memory(Some(&v));
        assert!(doc(serde_json::json!({"shell": {"lowMemory": true}})));
        assert!(!doc(serde_json::json!({"shell": {"lowMemory": "true"}})));
        assert!(!doc(serde_json::json!({"shell": {"lowMemory": false}})));
        assert!(!doc(serde_json::json!({"shell": []})));
        assert!(!doc(serde_json::json!({})));
        assert!(!parse_low_memory(None));
    }

    #[test]
    fn grid_exit_action_cases() {
        assert_eq!(
            grid_exit_action(false, false, false, 0),
            GridExitAction::None,
            "idle exit while closed"
        );
        assert_eq!(
            grid_exit_action(true, false, false, 0),
            GridExitAction::None,
            "crash while closed"
        );
        assert_eq!(
            grid_exit_action(true, true, false, 0),
            GridExitAction::CheckAgain,
            "the first non-zero exit during stage 2 may be a remote that lost its quitting instance"
        );
        assert_eq!(
            grid_exit_action(true, true, false, 1),
            GridExitAction::FallbackToPicker,
            "a second crash during stage 2 without a surface falls back"
        );
        assert_eq!(
            grid_exit_action(true, true, true, 0),
            GridExitAction::None,
            "a mapped surface keeps stage 2"
        );
        assert_eq!(
            grid_exit_action(false, true, false, 0),
            GridExitAction::CheckAgain,
            "a clean exit during stage 2 with no surface may have raced an idle exit"
        );
        assert_eq!(
            grid_exit_action(false, true, false, GRID_RETRY_LIMIT),
            GridExitAction::FallbackToPicker,
            "after the bounded checks, stage 2 with no grid falls back to the picker"
        );
        assert_eq!(
            grid_exit_action(false, true, true, 0),
            GridExitAction::None,
            "another instance drew it"
        );
    }
}

/// The preferred scale last sent to a window's surface tree, so the per-commit
/// check in [`WorkspaceCore::update_preferred_scale_of`] can skip the walk.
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

#[cfg(test)]
mod dirty_output_tests {
    use super::WorkspaceCore;
    use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::wayland_server::Display;
    use smithay::utils::Transform;

    fn make_output(name: &str, w: i32, h: i32) -> Output {
        let output = Output::new(
            name.to_string(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "test".into(),
                model: "test".into(),
            },
        );
        let mode = Mode {
            size: (w, h).into(),
            refresh: 60_000,
        };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            None,
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        output
    }

    #[test]
    fn dirty_outputs_track_single_screens_mirrors_and_cursor_borders() {
        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, display);

        let left = make_output("DP-1", 1920, 1080);
        let main = make_output("DP-2", 2560, 1440);
        let mirror = make_output("HDMI-A-1", 2560, 1440);
        state.space.map_output(&left, (0, 0));
        state.space.map_output(&main, (1920, 0));
        state.space.map_output(&mirror, (4480, 0));
        state
            .displays
            .mirrors
            .insert("HDMI-A-1".into(), "DP-2".into());

        // Startup marks all outputs dirty once.
        let (all, outs) = state.take_dirty_outputs();
        assert!(all);
        assert!(outs.is_empty());

        // Single-output redraw marks only that output and its mirror.
        state.queue_redraw_output(&main);
        let (all, outs) = state.take_dirty_outputs();
        assert!(!all);
        assert!(outs.contains("DP-2"));
        assert!(outs.contains("HDMI-A-1"));
        assert!(!outs.contains("DP-1"));

        // Cursor motion deep inside DP-1 wakes only DP-1.
        state.queue_redraw_cursor_move((500.0, 500.0).into(), (520.0, 510.0).into());
        let (all, outs) = state.take_dirty_outputs();
        assert!(!all);
        assert!(outs.contains("DP-1"));
        assert!(!outs.contains("DP-2"));

        // Cursor motion near the DP-1 / DP-2 border wakes both and DP-2's mirror.
        state.queue_redraw_cursor_move((1900.0, 500.0).into(), (1910.0, 500.0).into());
        let (all, outs) = state.take_dirty_outputs();
        assert!(!all);
        assert!(outs.contains("DP-1"));
        assert!(outs.contains("DP-2"));
        assert!(outs.contains("HDMI-A-1"));

        // Global redraw dominates per-output marks.
        state.queue_redraw_output(&left);
        state.queue_redraw();
        let (all, _) = state.take_dirty_outputs();
        assert!(all);
    }

    #[test]
    fn picker_drop_ignores_a_workspace_removed_halfway_through_a_jump() {
        use crate::overview::{layout, settled, OverviewHit, StageAnim, WINDOW_PICKER};
        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, Display::new().unwrap());
        let main = make_output("DP-1", 1920, 1080);
        let side = make_output("DP-2", 1920, 1080);
        state.space.map_output(&main, (0, 0));
        state.space.map_output(&side, (1920, 0));
        state.displays.primary = Some(main.name());
        state.workspace_policy = crate::workspace::WorkspacePolicy::Fixed { count: 5 };
        state.ensure_workspace_invariant();
        let row: Vec<_> = state.workspaces.iter().map(|w| w.stable_id).collect();
        state.overview.showing = true;
        state.overview.anim = StageAnim::settled(WINDOW_PICKER);
        state.active_workspace = 2;
        state.refresh_spread(&main);
        state.refresh_spread(&side);
        let at = state.start_time + state.overview.spread.screens["DP-1"].sampled();
        let half = std::time::Duration::from_millis(125).mul_f64(crate::scene::animation_scale());
        state.ws_slide = Some(crate::ws_slide::WsSlide::picker(
            None,
            row.clone(),
            0,
            2,
            at - half,
            None,
            crate::easing::Curve::Linear,
        ));
        let hit = |s: &WorkspaceCore| {
            s.overview_hit((1920, 1080).into(), (960.0, 540.0).into(), Some(&main))
        };
        assert_eq!(hit(&state), OverviewHit::Thumb(1));
        let full = (1920, 1080).into();
        let b = layout(full, state.overview_chrome(), 5, 2, settled(WINDOW_PICKER)).thumbs[1];
        let p = b.loc + smithay::utils::Point::from((b.size.w / 2, b.size.h / 2));
        let thumb = |s: &WorkspaceCore, output| s.overview_hit(full, p.to_f64(), Some(output));
        assert_eq!(thumb(&state, &main), OverviewHit::Thumb(1));

        // Keep A and D. Empty C is active, so B and the spare both disappear.
        state.fullscreen_origins.extend([(1, row[0]), (2, row[3])]);
        state.workspace_policy = crate::workspace::WorkspacePolicy::Dynamic;
        state.ensure_workspace_invariant();
        assert_eq!(state.active_workspace, 1);
        assert_eq!(hit(&state), OverviewHit::Ignore);
        assert_eq!(state.workspaces.len(), 3);
        assert_eq!(thumb(&state, &main), OverviewHit::Ignore);
        state.refresh_spread(&main);
        assert_eq!(thumb(&state, &main), OverviewHit::Thumb(0));
        if state.workspaces_for_output(&side) > 0 {
            assert_eq!(thumb(&state, &side), OverviewHit::Ignore);
            state.refresh_spread(&side);
            assert_eq!(thumb(&state, &side), OverviewHit::Thumb(0));
        }

        // A switch redraws the row too: until then the buttons are not there.
        state.activate_workspace(2);
        assert_eq!(thumb(&state, &main), OverviewHit::Ignore);
        state.refresh_spread(&main);
        assert_ne!(thumb(&state, &main), OverviewHit::Ignore);

        // Both screens drew the slide just before its end. The first one to
        // draw after it ends it for both, and the other one has to catch up.
        state.refresh_spread(&side);
        let at = state.start_time + state.overview.spread.screens["DP-2"].sampled();
        let left = std::time::Duration::from_millis(10);
        state.ws_slide = Some(crate::ws_slide::WsSlide::picker(
            None,
            row[..3].to_vec(),
            0,
            2,
            at + left - 2 * half,
            None,
            crate::easing::Curve::Linear,
        ));
        assert!(!state.overview.spread.screens["DP-2"].row_stale);
        let _ = state.take_dirty_outputs();
        std::thread::sleep(2 * left);
        state.ws_slide_tick();
        state.refresh_spread(&main);
        assert!(!state.ws_slide_anim_active());
        assert_ne!(thumb(&state, &main), OverviewHit::Ignore);
        assert!(state.overview.spread.screens["DP-2"].row_stale);
        assert!(state.take_dirty_outputs().1.contains("DP-2"));
    }

    #[test]
    fn settled_grid_only_slides_on_a_screen_with_a_picker() {
        use crate::overview::{StageAnim, APP_GRID};
        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, Display::new().unwrap());
        let main = make_output("DP-1", 1920, 1080);
        state.space.map_output(&main, (0, 0));
        state.workspace_policy = crate::workspace::WorkspacePolicy::Fixed { count: 2 };
        state.ensure_workspace_invariant();
        state.reduced_animations = false;
        state.overview.showing = true;
        state.overview.app_grid = true;
        state.overview.anim = StageAnim::settled(APP_GRID);
        state.activate_workspace(1);
        assert_eq!(state.active_workspace, 1);
        assert!(!state.ws_slide_anim_active());

        state.overview.anim = StageAnim::settled(crate::overview::WINDOW_PICKER);
        state.overview.anim.retarget(
            APP_GRID,
            state.start_time.elapsed(),
            true,
            std::time::Duration::from_secs(1),
            crate::easing::Curve::Linear,
        );
        state.activate_workspace(0);
        state.ws_slide_tick();
        assert!(state.ws_slide_anim_active());
        state.overview.anim = StageAnim::settled(APP_GRID);
        state.ws_slide_tick();
        assert!(!state.ws_slide_anim_active());

        // A swipe that reached the full grid and stays on the touchpad.
        state.overview.anim.hold([0.0, 0.5, 0.5]);
        state.activate_workspace(1);
        state.ws_slide_tick();
        assert!(state.ws_slide_anim_active());
        state.overview.anim.hold(crate::overview::settled(APP_GRID));
        state.ws_slide_tick();
        assert!(!state.ws_slide_anim_active());
        state.overview.anim = StageAnim::settled(APP_GRID);
        state.activate_workspace(0);

        let side = make_output("DP-2", 1920, 1080);
        state.space.map_output(&side, (1920, 0));
        state.activate_workspace(1);
        state.ws_slide_tick();
        let picker = state.workspaces_for_output(&side) > 0;
        assert_eq!(
            state.ws_slide_anim_active(),
            state.window_animations() && picker
        );
    }

    #[test]
    fn ws_slide_redraw_dirties_only_primary_and_mirrors_when_scoped() {
        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, display);

        let side = make_output("DP-1", 1920, 1080);
        let main = make_output("DP-2", 2560, 1440);
        let mirror = make_output("HDMI-A-1", 2560, 1440);
        state.space.map_output(&side, (0, 0));
        state.space.map_output(&main, (1920, 0));
        state.space.map_output(&mirror, (4480, 0));
        state
            .displays
            .mirrors
            .insert("HDMI-A-1".into(), "DP-2".into());
        state.displays.primary = Some(main.name());
        state.workspace_policy = crate::workspace::WorkspacePolicy::Fixed { count: 2 };
        state.ensure_workspace_invariant();
        state.reduced_animations = true;
        let _ = state.take_dirty_outputs();

        // The switch clears any window or drag that reached onto a side screen.
        state.activate_workspace(1);
        assert!(state.take_dirty_outputs().0);

        let now = std::time::Instant::now();
        state.ws_slide = Some(crate::ws_slide::WsSlide::picker(
            None,
            vec![1, 2],
            0,
            1,
            now,
            Some("DP-2".into()),
            crate::easing::Curve::Smooth,
        ));
        state.queue_ws_slide_redraw();
        let (all, outs) = state.take_dirty_outputs();
        assert!(!all);
        assert!(outs.contains("DP-2"));
        assert!(outs.contains("HDMI-A-1"));
        assert!(!outs.contains("DP-1"));

        state.ws_slide = Some(crate::ws_slide::WsSlide::picker(
            None,
            vec![1, 2],
            0,
            1,
            now,
            None,
            crate::easing::Curve::Smooth,
        ));
        state.queue_ws_slide_redraw();
        let (all, _) = state.take_dirty_outputs();
        assert!(all);
    }

    #[test]
    fn a_new_pointer_starts_in_the_middle_of_the_main_screen() {
        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let mut state = WorkspaceCore::new(&mut el, display);
        let pointer = state.seat.get_pointer().unwrap();

        // Without a screen there is no middle.
        state.center_new_pointer();
        assert_eq!(pointer.current_location(), (0.0, 0.0).into());

        let left = make_output("DP-1", 1920, 1080);
        let main = make_output("DP-2", 2560, 1440);
        state.space.map_output(&left, (0, 0));
        state.space.map_output(&main, (1920, 0));
        state.displays.primary = Some("DP-2".into());
        state.center_new_pointer();
        assert_eq!(pointer.current_location(), (3200.0, 720.0).into());

        // A second graphics card that opens later does not take the pointer back.
        pointer.set_location((10.0, 20.0).into());
        state.center_new_pointer();
        assert_eq!(pointer.current_location(), (10.0, 20.0).into());
    }

    #[test]
    fn cursor_image_change_dirties_only_the_pointer_output() {
        use smithay::input::pointer::MotionEvent;
        use smithay::utils::SERIAL_COUNTER;

        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let dh = display.handle();
        let mut state = WorkspaceCore::new(&mut el, display);

        let left = make_output("DP-1", 1920, 1080);
        let main = make_output("DP-2", 2560, 1440);
        let right = make_output("HDMI-A-1", 1920, 1080);
        state.space.map_output(&left, (0, 0));
        state.space.map_output(&main, (1920, 0));
        state.space.map_output(&right, (4480, 0));
        let _ = state.take_dirty_outputs();

        // Place pointer inside DP-2 (center) and queue a deferred cursor-change redraw.
        let pointer = state.seat.get_pointer().unwrap();
        pointer.motion(
            &mut state,
            None,
            &MotionEvent {
                location: (3000.0, 700.0).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            },
        );
        let _ = state.take_dirty_outputs();

        state.queue_redraw_cursor_change((64, 64, 64, 64));
        let mut data = crate::CalloopData {
            state,
            display_handle: dh,
        };
        el.dispatch(Some(std::time::Duration::ZERO), &mut data)
            .unwrap();
        let (all, outs) = data.state.take_dirty_outputs();
        assert!(!all);
        assert!(outs.contains("DP-2"));
        assert!(!outs.contains("DP-1"));
        assert!(!outs.contains("HDMI-A-1"));
    }

    #[test]
    fn oversized_cursor_bounds_expand_directional_padding() {
        use super::{cursor_padding_from_bbox, Rectangle};
        let small = Rectangle::new((-4, -4).into(), (24, 24).into());
        assert_eq!(cursor_padding_from_bbox(small, 64), (64, 64, 64, 64));

        let big = Rectangle::new((-20, -30).into(), (200, 180).into());
        assert_eq!(cursor_padding_from_bbox(big, 64), (64, 64, 180, 150));

        let shifted = Rectangle::new((-160, -140).into(), (180, 160).into());
        assert_eq!(cursor_padding_from_bbox(shifted, 64), (160, 140, 64, 64));
    }

    #[test]
    fn has_popups_tracks_lower_layer_popup_lifecycle_and_hit_order() {
        use smithay::output::Scale;
        use smithay::reexports::wayland_protocols::xdg::shell::client::{
            xdg_popup::XdgPopup,
            xdg_positioner::{self, XdgPositioner},
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::XdgToplevel,
            xdg_wm_base::{self, XdgWmBase},
        };
        use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::{
            zwlr_layer_shell_v1::{Layer as ClientLayer, ZwlrLayerShellV1},
            zwlr_layer_surface_v1::{self, Anchor, ZwlrLayerSurfaceV1},
        };
        use smithay::utils::{Logical, Point};
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;
        use std::time::Duration;
        use wayland_client::protocol::{
            wl_buffer::WlBuffer,
            wl_compositor::WlCompositor,
            wl_output::WlOutput,
            wl_registry,
            wl_shm::{self, WlShm},
            wl_shm_pool::WlShmPool,
            wl_surface::WlSurface,
        };
        use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

        #[derive(Default)]
        struct App {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
            layer_shell: Option<ZwlrLayerShellV1>,
            output: Option<WlOutput>,
            layer_acks: Vec<(ZwlrLayerSurfaceV1, u32)>,
            xdg_acks: Vec<(XdgSurface, u32)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for App {
            fn event(
                s: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            s.compositor = Some(reg.bind(name, version.min(4), qh, ()))
                        }
                        "wl_shm" => s.shm = Some(reg.bind(name, 1, qh, ())),
                        "xdg_wm_base" => s.wm_base = Some(reg.bind(name, version.min(2), qh, ())),
                        "zwlr_layer_shell_v1" => {
                            s.layer_shell = Some(reg.bind(name, version.min(4), qh, ()))
                        }
                        "wl_output" => s.output = Some(reg.bind(name, version.min(4), qh, ())),
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<XdgWmBase, ()> for App {
            fn event(
                _: &mut Self,
                wm: &XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<ZwlrLayerSurfaceV1, ()> for App {
            fn event(
                s: &mut Self,
                ls: &ZwlrLayerSurfaceV1,
                ev: zwlr_layer_surface_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = ev {
                    s.layer_acks.push((ls.clone(), serial));
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for App {
            fn event(
                s: &mut Self,
                xs: &XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    s.xdg_acks.push((xs.clone(), serial));
                }
            }
        }
        wayland_client::delegate_noop!(App: ignore WlCompositor);
        wayland_client::delegate_noop!(App: ignore WlSurface);
        wayland_client::delegate_noop!(App: ignore WlShm);
        wayland_client::delegate_noop!(App: ignore WlShmPool);
        wayland_client::delegate_noop!(App: ignore WlBuffer);
        wayland_client::delegate_noop!(App: ignore WlOutput);
        wayland_client::delegate_noop!(App: ignore ZwlrLayerShellV1);
        wayland_client::delegate_noop!(App: ignore XdgToplevel);
        wayland_client::delegate_noop!(App: ignore XdgPopup);
        wayland_client::delegate_noop!(App: ignore XdgPositioner);

        let pump = |el: &mut EventLoop<'static, crate::CalloopData>,
                    data: &mut crate::CalloopData,
                    conn: &Connection,
                    eq: &mut EventQueue<App>,
                    app: &mut App| {
            for _ in 0..8 {
                let _ = conn.flush();
                let _ = el.dispatch(Some(Duration::from_millis(1)), data);
                let _ = data.display_handle.flush_clients();
                let _ = eq.dispatch_pending(app);
                if let Some(guard) = eq.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(app);
            }
        };

        let make_buf = |shm: &WlShm, qh: &QueueHandle<App>, w: i32, h: i32| {
            let stride = w * 4;
            let len = (stride * h) as usize;
            let path = std::env::temp_dir().join(format!(
                "workspace-core-popup-test-{}-{w}x{h}.bin",
                std::process::id()
            ));
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            let _ = std::fs::remove_file(&path);
            file.set_len(len as u64).unwrap();
            let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
            let buf = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, qh, ());
            (file, pool, buf)
        };

        let mut el = EventLoop::<crate::CalloopData>::try_new().unwrap();
        let display = Display::<WorkspaceCore>::new().unwrap();
        let dh = display.handle();
        let state = WorkspaceCore::new(&mut el, display);
        let mut data = crate::CalloopData {
            state,
            display_handle: dh,
        };

        let output = make_output("DP-ROT", 1920, 1080);
        output.change_current_state(
            Some(Mode {
                size: (1920, 1080).into(),
                refresh: 60_000,
            }),
            Some(Transform::_90),
            Some(Scale::Fractional(1.25)),
            Some((-864, 80).into()),
        );
        let _global = output.create_global::<WorkspaceCore>(&data.display_handle);
        data.state.space.map_output(&output, (-864, 80));
        assert!(!data.state.has_popups());

        let (server_sock, client_sock) = UnixStream::pair().unwrap();
        let cstate = super::ClientState {
            layer_shell_allowed: true,
            ..Default::default()
        };
        data.display_handle
            .insert_client(server_sock, Arc::new(cstate))
            .unwrap();

        let conn = Connection::from_socket(client_sock).unwrap();
        let mut eq = conn.new_event_queue::<App>();
        let qh = eq.handle();
        let mut app = App::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump(&mut el, &mut data, &conn, &mut eq, &mut app);

        let comp = app.compositor.clone().unwrap();
        let shm = app.shm.clone().unwrap();
        let wm_base = app.wm_base.clone().unwrap();
        let layer_shell = app.layer_shell.clone().unwrap();
        let wl_out = app.output.clone().unwrap();

        // Map a Background wallpaper layer and an overlapping app window.
        let wp_surf = comp.create_surface(&qh, ());
        let wp_layer = layer_shell.get_layer_surface(
            &wp_surf,
            Some(&wl_out),
            ClientLayer::Background,
            "workspace-wallpaper:DP-ROT".into(),
            &qh,
            (),
        );
        wp_layer.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        wp_layer.set_exclusive_zone(-1);
        wp_surf.commit();
        pump(&mut el, &mut data, &conn, &mut eq, &mut app);
        for (ls, serial) in app.layer_acks.drain(..) {
            ls.ack_configure(serial);
        }
        let _wp_buf = make_buf(&shm, &qh, 256, 256);
        wp_surf.attach(Some(&_wp_buf.2), 0, 0);
        wp_surf.commit();

        let win_surf = comp.create_surface(&qh, ());
        let win_xdg = wm_base.get_xdg_surface(&win_surf, &qh, ());
        let win_top = win_xdg.get_toplevel(&qh, ());
        win_surf.commit();
        pump(&mut el, &mut data, &conn, &mut eq, &mut app);
        for (xs, serial) in app.xdg_acks.drain(..) {
            xs.ack_configure(serial);
        }
        let _win_buf = make_buf(&shm, &qh, 400, 400);
        win_surf.attach(Some(&_win_buf.2), 0, 0);
        win_surf.commit();
        pump(&mut el, &mut data, &conn, &mut eq, &mut app);
        let mapped_win = data.state.space.elements().next().cloned().unwrap();
        data.state
            .space
            .map_element(mapped_win.clone(), (-760, 200), false);
        let win_wl = mapped_win.toplevel().unwrap().wl_surface().clone();

        let probe: Point<f64, Logical> = (-684.0, 300.0).into();
        assert!(!data.state.has_popups());
        assert_eq!(
            data.state.surface_under(probe).map(|(s, _)| s),
            Some(win_wl.clone())
        );

        assert_eq!(data.state.magic_window(probe), Some(&mapped_win));
        assert!(crate::overview::wallpaper_shown(&output));

        // A system modal is on the screen, but not in a screenshot or a recording.
        if let Some(mut renderer) = crate::switcher::tests::headless_renderer() {
            use std::os::unix::fs::FileExt;
            _wp_buf
                .0
                .write_all_at(&vec![0xff; 256 * 256 * 4], 0)
                .unwrap();
            let mut white = |state: &mut WorkspaceCore| {
                #[derive(Default)]
                struct White(usize, usize);
                impl crate::screenshot::CaptureSink for White {
                    fn damage(
                        &mut self,
                        _: &[smithay::utils::Rectangle<i32, smithay::utils::Buffer>],
                        _: smithay::utils::Size<i32, smithay::utils::Buffer>,
                    ) -> bool {
                        true
                    }
                    fn pixels(
                        &mut self,
                        px: &[u8],
                        _: smithay::utils::Size<i32, smithay::utils::Buffer>,
                    ) {
                        self.0 = px.chunks(4).filter(|p| p[..3] == [0xff; 3]).count();
                        self.1 = px.chunks(4).filter(|p| p[..3] == [0xff, 0, 0]).count();
                    }
                }
                let on_screen =
                    crate::overview::modal_elements(state, &mut renderer, &output).len();
                let scene = crate::screenshot::CaptureScene {
                    cursor: false,
                    upright: true,
                    marks: true,
                };
                let mut sink = White::default();
                assert!(crate::screenshot::capture_offscreen(
                    state,
                    &mut renderer,
                    &output,
                    None,
                    scene,
                    None,
                    &mut sink
                ));
                (on_screen, sink.0, sink.1)
            };
            let layer = smithay::desktop::layer_map_for_output(&output)
                .layers()
                .next()
                .unwrap()
                .wl_surface()
                .clone();
            // Without the login animation, which covers everything at first.
            data.state.intro.lift(std::time::Instant::now());
            let reduced = std::mem::replace(&mut data.state.reduced_animations, true);
            let (elements, seen, _) = white(&mut data.state);
            assert!(elements == 0 && seen > 10_000, "{elements} {seen}");
            data.state.apply_modal(Some(layer));
            assert_eq!(white(&mut data.state), (1, 0, 0));
            data.state.apply_modal(None);

            // Nor before workspace-prompt has the modal role, or after it gave it back. A
            // window of another program in the same place shows that it would be seen.
            for prompt in [false, true] {
                let (server_sock, client_sock) = UnixStream::pair().unwrap();
                let cstate = super::ClientState {
                    layer_shell_allowed: true,
                    prompt,
                    ..Default::default()
                };
                data.display_handle
                    .insert_client(server_sock, Arc::new(cstate))
                    .unwrap();
                let conn = Connection::from_socket(client_sock).unwrap();
                let mut eq = conn.new_event_queue::<App>();
                let qh = eq.handle();
                let mut app = App::default();
                let _reg = conn.display().get_registry(&qh, ());
                pump(&mut el, &mut data, &conn, &mut eq, &mut app);
                let surf = app.compositor.clone().unwrap().create_surface(&qh, ());
                let role = app.layer_shell.clone().unwrap().get_layer_surface(
                    &surf,
                    app.output.as_ref(),
                    ClientLayer::Overlay,
                    "red".into(),
                    &qh,
                    (),
                );
                role.set_size(200, 200);
                surf.commit();
                pump(&mut el, &mut data, &conn, &mut eq, &mut app);
                for (ls, serial) in app.layer_acks.drain(..) {
                    ls.ack_configure(serial);
                }
                let buf = make_buf(app.shm.as_ref().unwrap(), &qh, 200, 200);
                buf.0
                    .write_all_at(&[0, 0, 0xff, 0xff].repeat(200 * 200), 0)
                    .unwrap();
                surf.attach(Some(&buf.2), 0, 0);
                surf.commit();
                pump(&mut el, &mut data, &conn, &mut eq, &mut app);

                let mut red = [0; 3];
                red[0] = white(&mut data.state).2;
                data.state.set_overview(true, false);
                assert!(data.state.overview_render_active());
                red[1] = white(&mut data.state).2;
                data.state.set_overview(false, false);
                data.state.reduced_animations = false;
                data.state.ws_slide = Some(crate::ws_slide::WsSlide::picker(
                    None,
                    data.state.workspaces.iter().map(|w| w.stable_id).collect(),
                    0,
                    1,
                    std::time::Instant::now(),
                    None,
                    crate::easing::Curve::default(),
                ));
                assert!(
                    data.state.scene_recomposed(&output) && !data.state.overview_render_active()
                );
                red[2] = white(&mut data.state).2;
                data.state.ws_slide = None;
                data.state.reduced_animations = true;
                assert!(
                    red.iter().all(|n| (*n > 10_000) != prompt),
                    "{prompt} {red:?}"
                );
                assert!(!prompt || red == [0; 3], "{red:?}");
                role.destroy();
                surf.destroy();
                pump(&mut el, &mut data, &conn, &mut eq, &mut app);
            }
            data.state.reduced_animations = reduced;
        }

        // Escape for a prompt or another layer on top leaves the sheet alone.
        {
            use std::io::Read;
            let (core, mut sheet) = std::os::unix::net::UnixStream::pair().unwrap();
            sheet.set_nonblocking(true).unwrap();
            data.state.set_test_sheet(Some(core), probe);
            let mut closed = |data: &mut crate::CalloopData| {
                data.state.magic_escape();
                let end = std::time::Instant::now() + std::time::Duration::from_millis(450);
                while std::time::Instant::now() < end {
                    el.dispatch(std::time::Duration::from_millis(20), data)
                        .unwrap();
                }
                matches!(sheet.read(&mut [0]), Ok(0))
            };
            data.state.apply_modal(Some(win_wl.clone()));
            assert!(!closed(&mut data));
            data.state.apply_modal(None);

            // Nor does the wheel behind a prompt count toward the next workspace,
            // also when a widget had the keyboard before it. Two of these are a step.
            let half_step = |state: &mut WorkspaceCore| {
                use crate::gamepad::backend::{PadBackend, PadDevice, PadEvent, Scroll};
                state.process_input_event::<PadBackend>(
                    smithay::backend::input::InputEvent::PointerAxis {
                        event: PadEvent {
                            device: PadDevice("wheel".into()),
                            usec: 0,
                            what: Scroll {
                                x: 0.0,
                                y: 8.0,
                                finger: false,
                                end: false,
                            },
                        },
                    },
                );
            };
            data.state.overview.showing = true;
            data.state.on_demand_layer = Some(win_wl.clone());
            data.state.apply_modal(Some(win_wl.clone()));
            half_step(&mut data.state);
            data.state.apply_modal(None);
            data.state.on_demand_layer = None;
            data.state.focused_layer = None;
            half_step(&mut data.state);
            assert_eq!(data.state.active_workspace, 0);
            half_step(&mut data.state);
            assert_eq!(data.state.active_workspace, 1);
            data.state.activate_workspace(0);
            data.state.overview.showing = false;
            let wallpaper = smithay::desktop::layer_map_for_output(&output)
                .layers()
                .next()
                .unwrap()
                .wl_surface()
                .clone();
            let focused = data.state.focused_layer.replace(wallpaper);
            assert!(!closed(&mut data));
            data.state.focused_layer = focused;
            assert!(closed(&mut data));
            data.state.set_test_sheet(None, probe);
        }

        // Open a Background layer popup over the window: has_popups flips true
        // and surface_under hits the popup ahead of the app window.
        let pop_surf = comp.create_surface(&qh, ());
        let pop_xdg = wm_base.get_xdg_surface(&pop_surf, &qh, ());
        let pos = wm_base.create_positioner(&qh, ());
        pos.set_size(200, 300);
        pos.set_anchor_rect(120, 140, 1, 1);
        pos.set_anchor(xdg_positioner::Anchor::BottomRight);
        pos.set_gravity(xdg_positioner::Gravity::BottomRight);
        let popup = pop_xdg.get_popup(None, &pos, &qh, ());
        wp_layer.get_popup(&popup);
        pop_surf.commit();
        pump(&mut el, &mut data, &conn, &mut eq, &mut app);
        for (xs, serial) in app.xdg_acks.drain(..) {
            xs.ack_configure(serial);
        }
        let pop_buf = make_buf(&shm, &qh, 200, 300);
        pop_surf.attach(Some(&pop_buf.2), 0, 0);
        pop_surf.commit();
        pump(&mut el, &mut data, &conn, &mut eq, &mut app);

        assert!(data.state.has_popups());
        assert!(data.state.magic_window(probe).is_none());
        let hit_open = data.state.surface_under(probe).map(|(s, _)| s);
        assert!(hit_open.is_some());
        assert_ne!(
            hit_open.as_ref(),
            Some(&win_wl),
            "desktop popup must hit ahead of app window"
        );

        // The desktop menu must take clicks over the tray, but a normal overlay
        // still covers both. Test the input path used in the overview too.
        let menu = hit_open.unwrap();
        let mut overlays = Vec::new();
        for namespace in [
            "workspace-edit-hud",
            "workspace-bar-tray",
            "workspace-launcher",
        ] {
            let surf = comp.create_surface(&qh, ());
            let role = layer_shell.get_layer_surface(
                &surf,
                Some(&wl_out),
                ClientLayer::Overlay,
                namespace.into(),
                &qh,
                (),
            );
            role.set_anchor(Anchor::Top | Anchor::Left);
            role.set_size(400, 400);
            role.set_exclusive_zone(-1);
            surf.commit();
            pump(&mut el, &mut data, &conn, &mut eq, &mut app);
            for (ls, serial) in app.layer_acks.drain(..) {
                ls.ack_configure(serial);
            }
            let buf = make_buf(&shm, &qh, 400, 400);
            surf.attach(Some(&buf.2), 0, 0);
            surf.commit();
            pump(&mut el, &mut data, &conn, &mut eq, &mut app);
            let wl = smithay::desktop::layer_map_for_output(&output)
                .layers()
                .find(|l| l.namespace() == namespace)
                .unwrap()
                .wl_surface()
                .clone();
            let expected = if namespace == "workspace-launcher" {
                &wl
            } else {
                &menu
            };
            assert_eq!(
                data.state.surface_under(probe).map(|p| p.0),
                Some(expected.clone()),
                "{namespace}"
            );
            assert_eq!(
                data.state.chrome_surface_under(probe).map(|p| p.0),
                Some(expected.clone())
            );
            overlays.push((role, surf, buf, wl));
        }
        let (role, surf, _, _) = overlays.pop().unwrap();
        role.destroy();
        surf.destroy();
        pump(&mut el, &mut data, &conn, &mut eq, &mut app);

        // Dismissing the popup gives the tray its clicks back.
        popup.destroy();
        pop_xdg.destroy();
        pop_surf.destroy();
        drop((pop_buf, pos));
        pump(&mut el, &mut data, &conn, &mut eq, &mut app);
        data.state.popups.cleanup();

        assert!(!data.state.has_popups());
        while let Some((role, surf, _buf, wl)) = overlays.pop() {
            assert_eq!(data.state.surface_under(probe).map(|p| p.0), Some(wl));
            role.destroy();
            surf.destroy();
            pump(&mut el, &mut data, &conn, &mut eq, &mut app);
        }
        assert_eq!(
            data.state.surface_under(probe).map(|(s, _)| s),
            Some(win_wl)
        );
        drop((win_top, win_xdg, win_surf, wp_layer, wp_surf));
    }
}

fn cursor_padding_from_bbox(bbox: Rectangle<i32, Logical>, min_pad: i32) -> (i32, i32, i32, i32) {
    let left = bbox.loc.x.saturating_neg().max(min_pad);
    let top = bbox.loc.y.saturating_neg().max(min_pad);
    let right = bbox.loc.x.saturating_add(bbox.size.w).max(min_pad);
    let bottom = bbox.loc.y.saturating_add(bbox.size.h).max(min_pad);
    (left, top, right, bottom)
}

#[cfg(test)]
mod snap_gap_cfg_tests {
    use super::parse_layout_cfg;

    fn snap_gap(doc: &str) -> bool {
        let v = serde_json::from_str::<serde_json::Value>(doc).unwrap();
        parse_layout_cfg(Some(&v)).snap_gap
    }

    #[test]
    fn the_maximize_gap_is_off_unless_set_on() {
        let max_gap = |doc: &str| {
            parse_layout_cfg(Some(
                &serde_json::from_str::<serde_json::Value>(doc).unwrap(),
            ))
            .maximize_gap
        };
        assert!(!parse_layout_cfg(None).maximize_gap, "no config file");
        assert!(!max_gap(r#"{"layout":{}}"#), "no key");
        assert!(max_gap(r#"{"layout":{"maximizeGap":true}}"#));
        assert!(
            !max_gap(r#"{"layout":{"maximizeGap":1}}"#),
            "not a boolean: the default"
        );
    }

    #[test]
    fn a_maximised_window_keeps_the_edge_margin_only_when_asked() {
        use super::maximized_rect;
        use smithay::utils::Rectangle;
        let area = Rectangle::new((1920, 32).into(), (2560, 1408).into());
        assert_eq!(
            maximized_rect(area, false, 8),
            area,
            "off: the whole work area"
        );
        assert_eq!(
            maximized_rect(area, true, 8),
            Rectangle::new((1928, 40).into(), (2544, 1392).into())
        );
        assert_eq!(maximized_rect(area, true, 0), area, "no margin set");
        let tiny = Rectangle::new((0, 0).into(), (16, 400).into());
        assert_eq!(maximized_rect(tiny, true, 8), tiny, "too small to keep it");
    }

    #[test]
    fn new_workspaces_start_in_chill_unless_the_config_says_otherwise() {
        use crate::layout::LayoutKind;
        let mode = |doc: &str| {
            parse_layout_cfg(Some(
                &serde_json::from_str::<serde_json::Value>(doc).unwrap(),
            ))
            .new_workspaces
        };
        assert_eq!(
            parse_layout_cfg(None).new_workspaces,
            LayoutKind::Chill,
            "no config file"
        );
        assert_eq!(mode(r#"{"layout":{}}"#), LayoutKind::Chill, "no key");
        assert_eq!(
            mode(r#"{"layout":{"newWorkspaces":"nonsense"}}"#),
            LayoutKind::Chill,
            "unknown mode"
        );
        assert_eq!(
            mode(r#"{"layout":{"newWorkspaces":"floating"}}"#),
            LayoutKind::Floating,
            "a set mode stays"
        );
        assert_eq!(
            mode(r#"{"layout":{"newWorkspaces":"mixed"}}"#),
            LayoutKind::Mixed(crate::layout::tiled::TilingStrategy::Bsp),
        );
    }

    #[test]
    fn edges_snap_unless_set_off() {
        let on = |doc: &str| parse_layout_cfg(serde_json::from_str(doc).ok().as_ref()).edge_snap;
        assert!(parse_layout_cfg(None).edge_snap, "no config file");
        assert!(on(r#"{"layout":{}}"#), "no key");
        assert!(!on(r#"{"layout":{"edgeSnap":false}}"#));
        assert!(
            on(r#"{"layout":{"edgeSnap":0}}"#),
            "not a boolean: the default"
        );
    }

    #[test]
    fn the_snap_gap_is_on_unless_set_off() {
        assert!(parse_layout_cfg(None).snap_gap, "no config file");
        assert!(snap_gap("{}"), "no layout section");
        assert!(snap_gap(r#"{"layout":{}}"#), "no key");
        assert!(snap_gap(r#"{"layout":{"snapGap":true}}"#));
        assert!(!snap_gap(r#"{"layout":{"snapGap":false}}"#));
        assert!(
            snap_gap(r#"{"layout":{"snapGap":"no"}}"#),
            "not a boolean: the default"
        );
    }

    #[test]
    fn redraw_delay_fires_immediately_when_idle_and_paces_active_frames() {
        use std::time::Duration;
        let now = std::time::Instant::now();
        assert_eq!(super::redraw_delay(None, now), Duration::ZERO);
        assert_eq!(super::redraw_delay(Some(now), now), super::FRAME_INTERVAL);
        assert_eq!(
            super::redraw_delay(Some(now), now + Duration::from_millis(4)),
            super::FRAME_INTERVAL - Duration::from_millis(4),
        );
        assert_eq!(
            super::redraw_delay(Some(now), now + super::FRAME_INTERVAL),
            Duration::ZERO,
        );
        assert_eq!(
            super::redraw_delay(Some(now), now + Duration::from_millis(100)),
            Duration::ZERO,
        );
    }
}
