//! Compositor state and Wayland listener wiring.
//!
//! This is the smallvil `Smallvil` state, renamed and trimmed for M0. It owns the
//! Smithay protocol-state objects, the desktop [`Space`] (where windows live), the
//! seat, and the listening Wayland socket.

use std::{ffi::OsString, rc::Rc, sync::Arc, time::Duration};

use crate::bus::{self, BusSignal, DbusCmd, SharedState};
use crate::layout::{DropZone, Layout, LayoutArea, WinId, WinIdAllocator, Workspace};
use crate::workspace::WORKSPACE_COUNT;
use crate::CalloopData;
use smithay::{
    backend::renderer::element::solid::SolidColorBuffer,
    desktop::{
        layer_map_for_output, LayerSurface as WlrDesktopLayerSurface, PopupManager, Space, Window,
        WindowSurfaceType,
    },
    input::{Seat, SeatState},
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
    utils::{Logical, Point, Rectangle},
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

    /// True once damage exists and a frame is owed; cleared at the top of the
    /// [`WinitEvent::Redraw`](crate::winit) handler. When false the winit backend
    /// idles (no busy-loop redraw). See [`Self::queue_redraw`].
    pub redraw_queued: bool,
    /// Set when a grab teardown changed which surface is under the cursor but
    /// couldn't refresh pointer focus itself (doing so inside the grab callback
    /// re-enters the PointerHandle). The input handler refreshes after the current
    /// pointer dispatch returns. See [[smithay-pointer-grab-reentrancy]].
    pub needs_pointer_refresh: bool,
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
    /// Cached stack-tab chrome (title labels, the "×" glyph, app icons), rebuilt only
    /// when the underlying title/icon/width changes. See [`crate::overlay`].
    pub tab_chrome: crate::overlay::TabChromeCache,
    /// True between intercepting a `Super+T` press and its matching `t` release, so
    /// the release is swallowed too even if the user lets go of Super first (the
    /// client must not see an unmatched key-up). See [`crate::input`].
    pub pending_super_t_release: bool,
    /// Same swallow-the-release dance for `Super+Space` (summon the app launcher).
    pub pending_super_space_release: bool,
    /// Same swallow-the-release dance for `Super+F` (toggle the focused window float).
    pub pending_super_f_release: bool,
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
    /// Type-erased "render the scene offscreen and save a PNG" hook, installed by
    /// [`init_winit`](crate::winit::init_winit) (None on the TTY backend / in tests —
    /// `Core1.Screenshot` then logs and no-ops). Deliberately NOT frame-coupled: the
    /// nested window only gets host frames while visible. See [`crate::screenshot`].
    #[allow(clippy::type_complexity)]
    pub winit_screenshot:
        Option<Rc<dyn Fn(&mut TheCore, Option<Rectangle<i32, Logical>>, &std::path::Path)>>,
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
    /// The keyboard-interactive layer surface we currently treat as the keyboard-focus
    /// owner (e.g. the launcher), if any. Tracked so focus is only (re)assigned when
    /// the *owning layer* changes, never re-grabbed out from under a focus the user
    /// moved elsewhere. See [`TheCore::refresh_layer_keyboard_focus`].
    pub focused_layer: Option<WlSurface>,
    /// Keyboard focus to restore (the window that had it) once the last interactive
    /// layer surface goes away. See [`TheCore::refresh_layer_keyboard_focus`].
    pub focus_before_layer: Option<WlSurface>,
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
    pub bus_signal_tx: Option<std::sync::mpsc::Sender<BusSignal>>,
    /// A clone of the calloop `DbusCmd` sender, so the private control channel's reader
    /// thread (see [`crate::control`]) can marshal privileged captures onto the same
    /// compositor-thread dispatch the session bus uses. `None` if the bus never started.
    pub dbus_cmd_tx: Option<calloop::channel::Sender<DbusCmd>>,

    // Smithay protocol state.
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<TheCore>,
    pub data_device_state: DataDeviceState,
    pub popups: PopupManager,

    pub seat: Seat<Self>,
}

impl TheCore {
    pub fn new(event_loop: &mut EventLoop<'static, CalloopData>, display: Display<Self>) -> Self {
        let start_time = std::time::Instant::now();
        let dh = display.handle();
        // Captured before `event_loop` is borrowed for the socket/bus sources; the
        // redraw Timer is armed through this from commit() and friends.
        let loop_handle = event_loop.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&dh);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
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
        if let Err(e) = seat.add_keyboard(Default::default(), 200, 25) {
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
            seat.add_keyboard(fallback, 200, 25)
                .expect("keyboard init failed even with the us fallback xkb config");
        }
        seat.add_pointer();

        let space = Space::default();
        let socket_name = Self::init_wayland_listener(display, event_loop);
        let loop_signal = event_loop.get_signal();

        // Minimal workspace state: WORKSPACE_COUNT workspaces, ids 0..N, active 0.
        // Each defaults to a Floating layout (today's behaviour).
        let workspace_ids: Vec<u32> = (0..WORKSPACE_COUNT as u32).collect();
        let shared = SharedState::new(0, workspace_ids);
        let workspaces = (0..WORKSPACE_COUNT)
            .map(|_| Workspace::new_mixed())
            .collect();

        // Start the Shell Bus and bridge it onto this calloop loop. Bus method
        // calls arrive as DbusCmd on the channel and are applied here, on the
        // compositor thread; the returned sender lets us request signal emits.
        let (bus_signal_tx, dbus_cmd_tx) = Self::init_shell_bus(event_loop, shared.clone());

        Self {
            start_time,
            display_handle: dh,
            space,
            loop_signal,
            shutdown_requested: false,
            redraw_queued: false,
            needs_pointer_refresh: false,
            drag_preview: None,
            drag_preview_since: None,
            drop_pill: SolidColorBuffer::new((0, 0), [0.0, 0.0, 0.0, 0.0]),
            tab_buffers: std::collections::HashMap::new(),
            constraint_buffers: std::collections::HashMap::new(),
            text_renderer: crate::text::TextRenderer::new(),
            tab_chrome: crate::overlay::TabChromeCache::default(),
            pending_super_t_release: false,
            pending_super_space_release: false,
            pending_super_f_release: false,
            pending_super_m_release: false,
            pending_super_g_release: false,
            always_float_apps: std::collections::HashSet::new(),
            pending_tab_release: false,
            overview: crate::overview::OverviewMode::default(),
            winit_screenshot: None,
            pending_super_overview: false,
            last_super_tap: None,
            pending_esc_release: false,
            pending_print_release: false,
            last_screenshot: None,
            pending_overview_releases: std::collections::HashSet::new(),
            launcher_children: Vec::new(),
            shot_children: Vec::new(),
            focused_layer: None,
            focus_before_layer: None,
            loop_handle,
            winit_redraw: None,
            active_workspace: 0,
            workspaces,
            win_ids: WinIdAllocator::default(),
            shared,
            bus_signal_tx,
            dbus_cmd_tx,
            socket_name,
            compositor_state,
            xdg_shell_state,
            layer_shell_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            popups,
            seat,
            udev: None,
        }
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
        Option<std::sync::mpsc::Sender<BusSignal>>,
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
                        DbusCmd::SetLayout { workspace, kind } => {
                            data.state.set_workspace_layout(workspace as usize, kind)
                        }
                        DbusCmd::OverviewToggle => data.state.toggle_overview(),
                        DbusCmd::OpenScreenshotUI => data.state.spawn_shot_ui(),
                        DbusCmd::OverviewSet { state, animate } => {
                            data.state.set_overview_stage(state, animate)
                        }
                        DbusCmd::ThemeDetected(dark) => {
                            data.state.overview.dark = dark;
                            if data.state.overview_render_active() {
                                data.state.queue_redraw();
                            }
                        }
                        DbusCmd::Screenshot(name) => {
                            if data.state.screenshot_rate_ok() {
                                data.state.take_screenshot(None, &name);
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
                        DbusCmd::FocusWindow(id) => data.state.focus_window_by_id(id),
                        DbusCmd::CloseWindow(id) => data.state.close_window_by_id(id),
                        DbusCmd::MoveWindow { id, ws } => {
                            data.state.move_window_by_id(id, ws as usize)
                        }
                        DbusCmd::Quit => {
                            // Marshal only: flag the request and stop the loop. run() reads the
                            // flag after the loop returns and exits with the shutdown code.
                            tracing::info!("shutdown requested via Core1.Quit");
                            data.state.shutdown_requested = true;
                            data.state.loop_signal.stop();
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
        // thread owns the connection and does the blocking emit. Strict FIFO (single
        // producer + consumer), so signals are never reordered. The channel is
        // UNBOUNDED: under a wedged bus it grows, but each entry is tiny and the
        // emission rate is human-driven, so this is the deliberate tradeoff vs.
        // stalling the calloop thread. (If a client ever drives changes fast enough to
        // matter, coalesce to the latest pending end-state.) If the thread can't
        // spawn, we degrade to no signals rather than aborting — method calls still work.
        let (sig_tx, sig_rx) = std::sync::mpsc::channel::<BusSignal>();
        match std::thread::Builder::new()
            .name("the-core-bus-emit".into())
            .spawn(move || {
                // recv() blocks (keeping `conn` alive) until the compositor drops the
                // Sender at shutdown, then the loop ends and the connection is dropped.
                while let Ok(sig) = sig_rx.recv() {
                    let res = match sig {
                        BusSignal::ActiveChanged(id) => bus::emit_active_changed(&conn, id),
                        BusSignal::OverviewChanged { state, progress } => {
                            bus::emit_overview_changed(&conn, state, progress)
                        }
                        BusSignal::WindowsChanged => bus::emit_windows_changed(&conn),
                        BusSignal::FocusChanged(id) => bus::emit_focus_changed(&conn, id),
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

    /// Create the listening Wayland socket and wire both it and the display into
    /// calloop. New clients are inserted into the display from the socket
    /// callback; client requests are dispatched from the display source.
    fn init_wayland_listener(
        display: Display<TheCore>,
        event_loop: &mut EventLoop<'static, CalloopData>,
    ) -> OsString {
        let listening_socket = ListeningSocketSource::new_auto().unwrap();
        let socket_name = listening_socket.socket_name().to_os_string();
        let loop_handle = event_loop.handle();

        loop_handle
            .insert_source(listening_socket, move |client_stream, _, data| {
                // Log and continue rather than panicking the whole compositor if a
                // single client can't be inserted.
                if let Err(err) = data
                    .display_handle
                    .insert_client(client_stream, Arc::new(ClientState::default()))
                {
                    tracing::warn!(?err, "failed to insert a new wayland client");
                }
            })
            .expect("failed to init the wayland socket source");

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
        layers
            .layer_under(WlrLayer::Overlay, pos - output_geo.loc.to_f64())
            .or_else(|| layers.layer_under(WlrLayer::Top, pos - output_geo.loc.to_f64()))
            .and_then(&layer_surface_under)
    }

    /// What the POINTER should focus at `pos`: everything normally, chrome only while
    /// the overview owns the scene (windows are miniatures then — hovering the tile
    /// must not deliver wl_pointer focus to the window that happens to sit under the
    /// unscaled coordinates). Keyed on RENDER-active, not the target stage: during the
    /// 220ms exit zoom the screen still shows miniatures, so input must still treat
    /// them as such.
    pub fn pointer_surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        if self.overview_render_active() {
            self.chrome_surface_under(pos)
        } else {
            self.surface_under(pos)
        }
    }

    /// The bounded area the active layout may use this frame: the non-exclusive
    /// zone (output minus the bar) with a zero scroll offset (static layouts).
    pub fn area(&self) -> LayoutArea {
        LayoutArea {
            rect: self.non_exclusive_geometry(),
            scroll: (0.0, 0.0).into(),
        }
    }

    /// Recompute the drag-to-tile preview for a cursor at `pos` (the active layout's
    /// [`drop_target`](crate::layout::Layout::drop_target)) and request a repaint.
    /// Driven by [`DragTileGrab`](crate::grabs::DragTileGrab) on each motion.
    pub fn update_drag_preview(&mut self, pos: Point<f64, Logical>) {
        let preview = self.with_layout(|layout, space, area| layout.drop_target(space, area, pos));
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
        let area = self.area();
        let idx = self.active_workspace;

        // Disjoint field borrows: the guard owns the layout slot, `f` gets the space.
        let space = &mut self.space;
        let slot = &mut self.workspaces[idx].layout;

        /// Restores the taken layout into its slot on drop (normal return or panic).
        struct Restore<'a> {
            slot: &'a mut Box<dyn Layout>,
            layout: Option<Box<dyn Layout>>,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                if let Some(layout) = self.layout.take() {
                    *self.slot = layout;
                }
            }
        }

        let taken = std::mem::replace(slot, Box::new(crate::layout::floating::Floating));
        let mut guard = Restore {
            slot,
            layout: Some(taken),
        };
        let layout = guard.layout.as_deref_mut().expect("layout taken above");
        f(layout, space, area)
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
            // SIGUSR1 toggles the resident launcher's window. Shell out to `kill` (no
            // unsafe, no extra dep); `status()` reaps the short-lived `kill`.
            match std::process::Command::new("kill")
                .arg("-USR1")
                .arg(pid.to_string())
                .status()
            {
                Ok(s) if s.success() => return, // toggled the resident launcher
                // Either failure means the signal didn't land. Drop the stale handle
                // unconditionally (don't rely on `try_wait` observing the exit) so the
                // spawn guard below can't block the replacement, then spawn one shown.
                Ok(_) => {
                    tracing::warn!(pid, "launcher SIGUSR1 not delivered (pid gone); respawning");
                    self.launcher_children.clear();
                }
                Err(e) => {
                    tracing::warn!(pid, error = %e, "failed to run kill; respawning the launcher");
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
        self.reap_launchers(); // clear any finished prior launcher first
        if !self.launcher_children.is_empty() {
            // A launcher is already running (pre-warmed or open) — don't stack a
            // second one. Toggling visibility of the existing one is handled by
            // [`Self::toggle_launcher`] via SIGUSR1.
            return;
        }

        let script = std::env::var_os("THESHELL_LAUNCHER").unwrap_or_else(|| {
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../the-launcher/run-launcher.sh"
            )
            .into()
        });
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
                self.launcher_children.push(child);
                // Poll once shortly after spawning so a launcher that dies on startup
                // (bad shebang, missing dep, startup exception) is reported at roughly
                // the time it fails rather than only on the next Super+Space. The
                // backstop reap at the next spawn still covers later exits.
                let timer = Timer::from_duration(Duration::from_millis(800));
                let _ = self.loop_handle.insert_source(timer, |_, _, data| {
                    data.state.reap_launchers();
                    TimeoutAction::Drop
                });
            }
            Err(e) => tracing::warn!(?script, error = %e, "failed to spawn the app launcher"),
        }
    }

    /// Reap any finished launcher children (non-blocking `try_wait`), logging a
    /// non-zero exit. Drives both the post-spawn timer and the next-spawn backstop
    /// in [`Self::spawn_launcher`]; keeps `launcher_children` (and zombies) bounded.
    pub fn reap_launchers(&mut self) {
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
    }

    /// Spawn (or toggle — it's a unique GApplication, a second spawn activates the
    /// resident instance) the screenshot UI. Fire-and-forget like the launcher spawn:
    /// a missing script logs and does nothing.
    pub fn spawn_shot_ui(&mut self) {
        let script = std::env::var_os("THESHELL_SHOT").unwrap_or_else(|| {
            concat!(env!("CARGO_MANIFEST_DIR"), "/../the-shot/run-shot.sh").into()
        });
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

        // Hand the-shot a PRIVATE control socket by fd inheritance: the screenshot
        // methods live only on this channel (not the session bus), so possession of the
        // fd is the capability. We keep the core end; the-shot's end is dup'd onto fd 3
        // in the child and named via THESHELL_CONTROL_FD. A random app never gets this
        // fd, so it can never reach the captures. Only wired when the DbusCmd dispatch
        // exists (it always does once the bus was set up).
        let control_pair = self.dbus_cmd_tx.as_ref().and_then(|_| {
            std::os::unix::net::UnixStream::pair()
                .map_err(|e| tracing::warn!(error = %e, "control: socketpair failed"))
                .ok()
        });
        if let Some((_core_end, shot_end)) = &control_pair {
            use std::os::unix::io::AsRawFd;
            let shot_fd = shot_end.as_raw_fd();
            command.env("THESHELL_CONTROL_FD", "3");
            // pre_exec runs post-fork/pre-exec in the child: dup the inherited end onto
            // fd 3 (dup2 clears CLOEXEC, so it survives exec). Only async-signal-safe
            // calls here — dup2 qualifies.
            unsafe {
                use std::os::unix::process::CommandExt;
                command.pre_exec(move || {
                    if libc::dup2(shot_fd, 3) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // dup2 clears CLOEXEC only when src != dst; when the kernel handed
                    // us fd 3 as the socket, dup2(3,3) is a no-op and CLOEXEC survives,
                    // which would close fd 3 at execve and silently break captures.
                    // Clear it unconditionally.
                    if libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        match command.spawn() {
            Ok(child) => {
                self.shot_children.push(child);
                // Serve the control channel on the core end; the-shot's end (fd 3) is
                // now held by the child, so drop our copy. A transient the-shot (a
                // re-spawn that just activates the resident and exits) closes its end at
                // once and its reader thread ends; the resident's thread lives and serves.
                if let (Some((core_end, shot_end)), Some(tx)) =
                    (control_pair, self.dbus_cmd_tx.clone())
                {
                    drop(shot_end);
                    crate::control::serve(core_end, tx);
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
        match (crate::screenshot::path_for(name), self.winit_screenshot.clone()) {
            (Some(path), Some(hook)) => hook(self, region, &path),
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
        for child in self.shot_children.iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for child in &mut self.launcher_children {
            let _ = child.kill(); // SIGKILL — we're shutting down
            let _ = child.wait(); // reap the zombie
        }
    }
}

/// One frame at ~60 Hz. The redraw [`Timer`] coalesces all damage accrued within
/// a frame into a single [`WinitEvent::Redraw`](crate::winit).
const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

/// Per-client data. Smithay requires the compositor's per-client state to be
/// reachable via [`ClientData`].
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
