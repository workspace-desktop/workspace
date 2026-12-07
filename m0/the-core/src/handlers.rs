//! Protocol handler implementations and `delegate_*!` wiring.
//!
//! M0.1 covers compositor, shm, xdg-shell, seat, data-device and output. Later
//! sub-milestones extend this file with the `wlr-layer-shell` handler.

use smithay::{
    backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state},
    delegate_compositor, delegate_data_device, delegate_dmabuf, delegate_layer_shell,
    delegate_output, delegate_seat, delegate_shm, delegate_xdg_shell,
    desktop::{
        find_popup_root_surface, layer_map_for_output, LayerSurface, PopupKeyboardGrab, PopupKind,
        PopupManager, PopupPointerGrab, Space, Window, WindowSurfaceType,
    },
    input::{
        pointer::{Focus, GrabStartData as PointerGrabStartData},
        Seat, SeatHandler, SeatState,
    },
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            protocol::{wl_buffer, wl_output::WlOutput, wl_seat, wl_surface::WlSurface},
            Client, Resource,
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle, Serial, SERIAL_COUNTER},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            add_pre_commit_hook, get_parent, is_sync_subsurface, with_states,
            CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes,
        },
        output::OutputHandler,
        selection::{
            data_device::{
                set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
                ServerDndGrabHandler,
            },
            SelectionHandler,
        },
        shell::{
            wlr_layer::{
                KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData,
                WlrLayerShellHandler, WlrLayerShellState,
            },
            xdg::{
                PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
                XdgToplevelSurfaceData,
            },
        },
        shm::{ShmHandler, ShmState},
    },
};

use crate::grabs::{resize_grab, DragTileGrab, MoveSurfaceGrab, ResizeSurfaceGrab};
use crate::state::{ClientState, TheCore};

//
// Compositor + buffers + shm
//

/// The id type keyed in [`TheCore::dead_layer_surfaces`] (a wl_surface's
/// protocol object id).
pub type SurfaceId = smithay::reexports::wayland_server::backend::ObjectId;

impl CompositorHandler for TheCore {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn new_subsurface(&mut self, surface: &WlSurface, _parent: &WlSurface) {
        // Its fractional-scale object may predate the role: send it the scale of
        // the window it now belongs to.
        self.seed_surface_scale(surface);
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        // Upstream workaround (smithay 0.7.0): when a client destroys its
        // zwlr_layer_surface role object, smithay resets the surface's cached
        // layer state to size 0×0 with no anchors — but leaves its validating
        // pre-commit hook installed. The client's LEGAL unmap sequence
        // (zwlr destroy → wl_surface.attach(nil) → commit, exactly what
        // gtk4-layer-shell sends on window destroy) then trips "width 0
        // requested without setting left and right anchors" and the whole
        // client connection is killed. Hooks run in registration order, so
        // this one — registered at wl_surface creation, before any role
        // exists — runs ahead of smithay's and legalizes the reset state for
        // surfaces we know lost their layer role. Verified live: without this
        // the notification daemon died the moment its last toast closed.
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            if state.dead_layer_surfaces.is_empty()
                || !state.dead_layer_surfaces.contains(&surface.id())
            {
                return;
            }
            with_states(surface, |states| {
                use smithay::wayland::shell::wlr_layer::{Anchor, LayerSurfaceCachedState};
                let mut guard = states.cached_state.get::<LayerSurfaceCachedState>();
                let pending = guard.pending();
                if (pending.size.w == 0 && !pending.anchor.anchored_horizontally())
                    || (pending.size.h == 0 && !pending.anchor.anchored_vertically())
                {
                    // All four anchors make a 0×0 size legal ("stretch"); the
                    // surface is role-less and unmapped, so nothing renders.
                    pending.anchor = Anchor::all();
                }
            });
        });
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.dead_layer_surfaces.remove(&surface.id());
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        // GTK changes its cursor image (arrow to hand, say) with wl_surface.offset
        // instead of a new set_cursor. The protocol moves the hotspot by that offset;
        // without it the picture sits beside the point that takes the click.
        with_states(surface, |states| {
            use smithay::input::pointer::CursorImageSurfaceData;
            if let Some(cursor) = states.data_map.get::<CursorImageSurfaceData>() {
                let delta = states.cached_state.get::<SurfaceAttributes>().current().buffer_delta.take();
                if let (Some(delta), Ok(mut attrs)) = (delta, cursor.lock()) {
                    attrs.hotspot -= delta;
                }
            }
        });
        // A client cursor (an animated one, say) changed what a cursor capture
        // shows. Only checked while a screencopy is held.
        if !self.screencopy_held.is_empty() {
            if let smithay::input::pointer::CursorImageStatus::Surface(cursor) = &self.cursor_status {
                let mut root = surface.clone();
                while let Some(parent) = get_parent(&root) {
                    root = parent;
                }
                if &root == cursor {
                    self.screencopy_cursor_image_changed();
                }
            }
        }

        // Whether this commit's ROOT surface is a real toplevel (mapped or stashed) —
        // the only commits that can change the Windows1 snapshot. Popup, subsurface
        // and layer-surface commits (the bar repaints at frame rate) must not trigger
        // O(windows) snapshot rebuilds, nor storm FocusChanged while a popup grab
        // holds keyboard focus.
        let mut toplevel_committed = false;
        // The toplevel's own surface, for the snapshot guard: a desynchronized
        // subsurface (a browser's video) commits on its own, and asking about the
        // child would find no window and refresh every frame.
        let mut toplevel_root: Option<WlSurface> = None;
        let mut newly_mapped: Option<Window> = None;

        if !is_sync_subsurface(surface) {
            // Walk up to the root surface and let its window update its state.
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self
                .space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
            {
                window.on_commit();
                // The drop's reconcile exemption ends once the client has shed the
                // pre-drop size: from here its centre is the truth again.
                if let Some((id, size)) = self.reconcile_exempt {
                    if crate::layout::window_state(window).is_some_and(|s| s.id == id)
                        && window.geometry().size != size
                    {
                        self.reconcile_exempt = None;
                    }
                }
                toplevel_committed = true;
                toplevel_root = Some(root.clone());
                // First buffer = the window just became visible: hand it the
                // keyboard (GNOME's new-window focus; see FocusOnMap).
                if window
                    .user_data()
                    .get::<FocusOnMap>()
                    .is_some_and(|f| f.0.get())
                    && smithay::backend::renderer::utils::with_renderer_surface_state(&root, |s| {
                        s.buffer().is_some()
                    })
                    .unwrap_or(false)
                {
                    newly_mapped = Some(window.clone());
                }
            } else if let Some(stashed) = self.workspaces.iter().find_map(|ws| {
                ws.stashed
                    .iter()
                    .map(|(w, _)| w)
                    .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
                    .cloned()
            }) {
                // A STASHED window can still commit (title changes while off-screen).
                toplevel_committed = true;
                toplevel_root = Some(root.clone());
                // Its FIRST BUFFER may arrive here too — the user switched away between
                // new_toplevel and the client's first frame. The startup marker is
                // consumed all the same, so a later maximise there is the user's, not
                // the app restoring its state (review). Focus is not touched: the
                // window is off-screen.
                if let Some(f) = stashed.user_data().get::<FocusOnMap>() {
                    if f.0.get()
                        && smithay::backend::renderer::utils::with_renderer_surface_state(
                            &root,
                            |s| s.buffer().is_some(),
                        )
                        .unwrap_or(false)
                    {
                        f.0.set(false);
                    }
                }
            } else if self
                .minimized
                .iter()
                .any(|m| m.window.toplevel().is_some_and(|t| t.wl_surface() == &root))
            {
                // A minimised window is listed too, and can retitle itself while
                // hidden (a music player showing the next track).
                toplevel_committed = true;
                toplevel_root = Some(root.clone());
            }
        }

        handle_commit(&mut self.popups, &self.space, surface);
        resize_grab::handle_commit(&mut self.space, surface);
        self.handle_layer_commit(surface);
        // A dialog may set its parent AFTER the initial map; in Mixed mode, re-check
        // on commit and float it if it now qualifies (no-op for other layouts). Only
        // the toplevel's own commits can change what the check reads.
        if toplevel_committed && toplevel_root.as_ref() == Some(surface) {
            self.maybe_autofloat(surface);
            // The commit that acks fullscreen hides the bars (`crate::barhide`).
            crate::barhide::note_change(self);
        }

        // Title/app_id/state/size changes arrive as commits: publish the Windows1
        // snapshot, but only when THIS window's record changed, and at a limited
        // rate. Building it walks every window and every surface tree (preferred
        // scales), and each publish makes every bar re-read the window list.
        if toplevel_committed {
            if let Some(change) = toplevel_root
                .as_ref()
                .and_then(|root| self.toplevel_snapshot_change(root))
            {
                // A window that moved may now sit on a screen with another scale.
                // That must not wait for the rate-limited publish below.
                if change != crate::windows::WindowsChange::Focus {
                    let moved = toplevel_root.as_ref().and_then(|root| {
                        self.space
                            .elements()
                            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == root))
                            .cloned()
                    });
                    if let Some(w) = moved {
                        self.update_preferred_scale_of(&w);
                    }
                }
                self.note_windows_change(change);
            }
        }

        if let Some(win) = newly_mapped {
            if let Some(f) = win.user_data().get::<FocusOnMap>() {
                f.0.set(false); // one shot — later commits are ordinary
            }
            // A "New window" placeholder may be waiting for exactly this window,
            // or a rio sweep for this placeholder. Outside the commit dispatch,
            // like the focus below: the swap sends configures and a close to
            // other clients.
            if !self.placeholders.is_empty() || !self.rio.pending_sweeps.is_empty() {
                let handle = self.loop_handle.clone();
                let w = win.clone();
                handle.insert_idle(move |data| {
                    data.state.try_place_swept(&w);
                    data.state.try_replace_placeholder(&w);
                });
            }
            if self.overview_showing() || self.focused_layer.as_ref().is_some_and(|l| l.alive()) {
                // A window mapping BEHIND the overview/app-grid — or while a
                // keyboard-interactive LAYER (the launcher) holds focus — must
                // not steal the keyboard. It gets focused when the overview
                // closes (set_overview drains this) or when the layer goes
                // away (refresh_layer_keyboard_focus drains it).
                self.pending_map_focus = Some(win);
            } else {
                // Focus OUTSIDE the commit dispatch: set_focus fans out enter/
                // leave + configures to arbitrary clients, and doing that from
                // inside a client's commit handler is the same re-entrancy
                // family as the historical pointer-grab freeze. An idle runs
                // on the next loop turn with no dispatch on the stack.
                let handle = self.loop_handle.clone();
                handle.insert_idle(move |data| {
                    data.state.focus_new_window(&win);
                });
            }
        }

        // A client committed new content => damage to paint. On-demand redraw:
        // no commit, no frame (the damage tracker may still find nothing and skip
        // the swap, e.g. a sync-subsurface-only commit).
        self.queue_redraw();
    }
}

impl BufferHandler for TheCore {
    fn buffer_destroyed(&mut self, buffer: &wl_buffer::WlBuffer) {
        self.screencopy_buffer_destroyed(buffer);
    }
}

impl ShmHandler for TheCore {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl smithay::wayland::dmabuf::DmabufHandler for TheCore {
    fn dmabuf_state(&mut self) -> &mut smithay::wayland::dmabuf::DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &smithay::wayland::dmabuf::DmabufGlobal,
        dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
        notifier: smithay::wayland::dmabuf::ImportNotifier,
    ) {
        use smithay::backend::renderer::ImportDma;
        // Eagerly test-import into the renderer that CREATED the global (clients
        // allocate against its formats/feedback), so a bogus buffer fails HERE and the
        // client falls back. udev: the primary GPU's backend, falling back to any live
        // one after a hot-remove. winit: the nested renderer, kept reachable in state.
        // No live renderer at all → FAIL the import: with every GPU gone there is no
        // render path left to validate later, so accepting would strand the buffer.
        if self.udev.is_some() {
            crate::udev::import_dmabuf(self, dmabuf, notifier);
            return;
        }
        let importable = match &self.winit_backend {
            Some(b) => b.borrow_mut().renderer().import_dmabuf(&dmabuf, None).is_ok(),
            None => false,
        };
        if importable {
            let _ = notifier.successful::<TheCore>();
        } else {
            notifier.failed();
        }
    }
}

delegate_compositor!(TheCore);
delegate_shm!(TheCore);
delegate_dmabuf!(TheCore);

//
// Xdg shell (application windows)
//

/// Per-window marker: focus this window when its FIRST buffer maps (GNOME's
/// new-window-takes-focus). Consumed (set false) by the commit handler.
pub struct FocusOnMap(pub std::cell::Cell<bool>);

impl XdgShellHandler for TheCore {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window = Window::new_wayland_window(surface);
        // GNOME semantics: a freshly opened window takes keyboard focus — but
        // only once it actually MAPS (first buffer), not here pre-commit where
        // a wl_keyboard.enter would land on an unmapped surface. The commit
        // handler consumes this marker.
        window
            .user_data()
            .insert_if_missing(|| FocusOnMap(std::cell::Cell::new(true)));
        // Place the new window inside the area not claimed by exclusive layer
        // surfaces (the bar), and advertise that area as its bounds, so it does
        // not overlap the bar (acceptance criterion 3). The Floating layout's
        // `map_new` reproduces exactly the old direct bounds + map_element.
        let geo = self.non_exclusive_geometry();
        // Mint the stable WinId + per-window state on the toplevel surface's
        // UserDataMap (same with_states/RefCell mechanism as resize_grab.rs).
        let id = self.win_ids.mint();
        crate::layout::init_window_state(&window, id, geo);
        tracing::info!(
            at = ?geo.loc,
            size = ?geo.size,
            win = id,
            "placing window in the non-exclusive zone"
        );
        let (out, at) = self.new_window_layout_target();
        self.with_layout_in(&out, at, |layout, space, area| layout.map_new(space, area, window));
        let animate = self.window_animations();
        self.polish.note_opened(id, animate);
        // The neighbours a tiled map just reflowed glide to their new tiles.
        self.note_windows_placed();
        self.refresh_windows_snapshot(); // a window appeared (Windows1)
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        let wl = surface.wl_surface().clone();
        let _ = self.popups.track_popup(PopupKind::Xdg(surface));
        // The fractional-scale object may predate the role: send the popup its
        // window's scale now that the parent is known.
        self.seed_surface_scale(&wl);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        let Some(window) = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .is_some_and(|t| t.wl_surface() == surface.wl_surface())
            })
            .cloned()
        else {
            // Not in the Space: on an inactive workspace (stashed), or already
            // minimised. A stashed window's request is honoured in place (review).
            let stashed = self.workspaces.iter().find_map(|ws| {
                ws.stashed
                    .iter()
                    .map(|(w, _)| w)
                    .find(|w| {
                        w.toplevel()
                            .is_some_and(|t| t.wl_surface() == surface.wl_surface())
                    })
                    .cloned()
            });
            if let Some(w) = stashed {
                self.minimize_stashed(&w);
            }
            return;
        };
        self.minimize_window(&window);
    }
    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        // A minimised window that closes must not stay restorable as a ghost —
        // nor keep pinning the workspace it went fullscreen from (review): the
        // origin cleanup below only looks in the Space and the stashes.
        let dead_minimised: Vec<crate::layout::WinId> = self
            .minimized
            .iter()
            .filter(|m| {
                m.window
                    .toplevel()
                    .is_some_and(|t| t.wl_surface() == surface.wl_surface())
            })
            .filter_map(|m| crate::layout::window_state(&m.window).map(|s| s.id))
            .collect();
        for id in &dead_minimised {
            self.fullscreen_origins.remove(id);
            self.maximize_homes.remove(id);
        }
        self.minimized.retain(|m| {
            m.window
                .toplevel()
                .is_some_and(|t| t.wl_surface() != surface.wl_surface())
        });
        // A window that dies while macOS-fullscreened must not leak its origin
        // record; its dedicated workspace collapses via the invariant.
        let dead = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .is_some_and(|t| t.wl_surface() == surface.wl_surface())
            })
            .cloned()
            .or_else(|| {
                // A fullscreen window can die while STASHED (session logic
                // moved on) — its origin record must not leak either way.
                self.workspaces.iter().find_map(|ws| {
                    ws.stashed
                        .iter()
                        .map(|(w, _)| w)
                        .find(|w| {
                            w.toplevel()
                                .is_some_and(|t| t.wl_surface() == surface.wl_surface())
                        })
                        .cloned()
                })
            });
        if let Some(w) = dead.as_ref() {
            if let Some(st) = crate::layout::window_state(w) {
                self.fullscreen_origins.remove(&st.id);
                self.maximize_homes.remove(&st.id);
            }
        }
        // Reap the window from the active space AND every inactive-workspace
        // stash. Space::refresh() only reaps the active space, so without this a
        // window closed while on another workspace would linger (and be re-mapped
        // dead on the next switch).
        self.remove_window(surface.wl_surface());
        // A fullscreen window that closes gives its screen's bars back.
        crate::barhide::note_change(self);
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
    ) {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        let Some(window) = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .is_some_and(|t| t.wl_surface() == surface.wl_surface())
            })
            .cloned()
        else {
            // Stashed on an inactive workspace (or not mapped yet): fullscreen
            // in place — state + the size of the screen it is stashed ON (not
            // the first output's: a window parked on a portrait side screen was
            // configured to the primary's size) — without yanking the user
            // there. It shows fullscreen when its workspace is next activated.
            let size = self
                .stashed_output(surface.wl_surface())
                .or_else(|| self.space.outputs().next().cloned())
                .and_then(|o| self.space.output_geometry(&o))
                .map(|g| g.size);
            // As for maximise: remember the parked geometry for the return leg.
            if let Some((w, loc)) = self.stashed_entry(surface.wl_surface()) {
                if crate::layout::prefullscreen_geometry(&w).is_none() {
                    let rect = Rectangle::new(loc, w.geometry().size);
                    crate::layout::set_prefullscreen_geometry(&w, Some(rect));
                }
            }
            surface.with_pending_state(|st| {
                st.states.set(XdgState::Fullscreen);
                if let Some(size) = size {
                    st.size = Some(size);
                }
            });
            surface.send_configure();
            return;
        };
        // Remember the pre-fullscreen placement for the return leg — only the
        // FIRST time (a re-request while fullscreen must not overwrite the
        // original placement with the fullscreen geometry).
        let prev = Rectangle::new(
            self.space.element_location(&window).unwrap_or_default(),
            window.geometry().size,
        );
        if crate::layout::prefullscreen_geometry(&window).is_none() {
            crate::layout::set_prefullscreen_geometry(&window, Some(prev));
        }

        // The screen it is ON, by its centre (`home_output_for`) — resolved ONCE,
        // before the move below remaps the window with its old size. With no
        // output at all: fullscreen in place, at its own size.
        let home = self.home_output_for(&window);
        let out_geo = home
            .as_ref()
            .and_then(|o| self.space.output_geometry(o))
            .unwrap_or(prev);

        // macOS behavior under the dynamic policy: the window gets a workspace
        // of its own (no-op under Fixed or when it is already alone).
        let moved = match &home {
            Some(home) => self.fullscreen_to_new_workspace(&window, home),
            None => {
                tracing::warn!("fullscreen: no output to build a home on; staying in place");
                false
            }
        };
        surface.with_pending_state(|st| {
            st.states.set(XdgState::Fullscreen);
            st.size = Some(out_geo.size);
        });
        surface.send_configure();
        // Pin it to the output origin so the fullscreen buffer covers the
        // output (its stash location already is the origin when it moved).
        if !moved {
            self.space.map_element(window.clone(), out_geo.loc, true);
        }
        self.queue_redraw();
        self.refresh_windows_snapshot();
    }

    /// The maximise button. Two behaviours, because a tiling desktop and a floating
    /// one want different things from it:
    ///
    /// - `layout.maximizeToNewWorkspace` ON: the window gets a workspace of ITS OWN,
    ///   created on the fly and collapsing again when it unmaximises — the same
    ///   machinery fullscreen already uses, so nothing else can tile alongside it.
    ///   Only on screens that HAVE workspaces: with `workspacesOnlyOnPrimary` a
    ///   secondary screen never shows a workspace switch, so conjuring one there
    ///   would move the window somewhere the user cannot follow it to.
    /// - otherwise: the ordinary thing — fill the current screen's work area.
    ///
    /// Either way the window is left MAXIMIZED (not fullscreen): it keeps the bar,
    /// which is what a maximise button means, and what the client asked for.
    fn maximize_request(&mut self, surface: ToplevelSurface) {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        let Some(window) = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .is_some_and(|t| t.wl_surface() == surface.wl_surface())
            })
            .cloned()
        else {
            // Stashed on an inactive workspace: record the state in place and let it
            // take effect when that workspace is next activated, rather than yanking
            // the user across (mirrors fullscreen_request). Sized for the work area
            // of the screen it is stashed on, not the primary's.
            let size = match self.stashed_output(surface.wl_surface()) {
                Some(out) => self.work_area_for(&out.name()).rect.size,
                None => self.non_exclusive_geometry().size,
            };
            // Remember where it was parked, as the mapped branch does below: a genuine
            // unmaximise later needs a size to give back (review).
            if let Some((w, loc)) = self.stashed_entry(surface.wl_surface()) {
                if crate::layout::premaximize_geometry(&w).is_none() {
                    let rect = Rectangle::new(loc, w.geometry().size);
                    crate::layout::set_premaximize_geometry(&w, Some(rect));
                }
            }
            surface.with_pending_state(|st| {
                st.states.set(XdgState::Maximized);
                st.size = Some(size);
            });
            surface.send_configure();
            return;
        };
        // Remember where it was, but only the FIRST time — a re-request while
        // maximised must not overwrite the original with the maximised geometry.
        if crate::layout::premaximize_geometry(&window).is_none() {
            let prev = Rectangle::new(
                self.space.element_location(&window).unwrap_or_default(),
                window.geometry().size,
            );
            crate::layout::set_premaximize_geometry(&window, Some(prev));
        }

        // The screen it is ON, by its centre — resolved BEFORE the move below, which
        // remaps the window at the home's origin with its old size (see
        // `home_output_for`); the home and the maximised size must agree on it.
        let home = self.home_output_for(&window);
        let home_name = home
            .as_ref()
            .map(|o| o.name())
            .unwrap_or_else(|| self.output_name_for_window(&window));
        // A maximise request BEFORE the first buffer is the app restoring its
        // remembered window state at startup (GNOME Console, every GTK app that saves
        // it), not the user asking: it must not carry the window off to a workspace
        // of its own (report: "Console opened on a second workspace I didn't want").
        // Maximise in place — a tile with neighbours is un-maximised by the arrange
        // that follows, a lone tile fills the work area either way.
        let startup = window
            .user_data()
            .get::<FocusOnMap>()
            .is_some_and(|f| f.0.get());
        // `layout.maximize`: in place, a workspace of its own, or automatic — own
        // workspace exactly when the window is tiled with neighbours, where filling
        // the screen in place would either un-tile everyone else or (as tiled.rs
        // does) be undone by the next arrange, which is the "maximise does nothing"
        // the user reported.
        let mode = crate::state::layout_config().maximize;
        let own_workspace = !startup
            && self.screen_has_workspaces(&window)
            && match mode {
                crate::state::MaximizeMode::OwnWorkspace => true,
                crate::state::MaximizeMode::InPlace => false,
                crate::state::MaximizeMode::Auto => self.tiled_with_neighbours(&window),
            };
        if let (true, Some(home)) = (own_workspace, &home) {
            // Records the origin workspace and collapses the home on the way back.
            if self.fullscreen_to_new_workspace(&window, home) {
                if let Some(st) = crate::layout::window_state(&window) {
                    self.maximize_homes.insert(st.id);
                }
            }
        }

        // The work area of the screen it is ON — maximise fills the screen minus the
        // bar; the home workspace (if any) was built on that same screen.
        let area = self.work_area_for(&home_name).rect;
        surface.with_pending_state(|st| {
            st.states.set(XdgState::Maximized);
            st.size = Some(area.size);
        });
        surface.send_configure();
        if self.space.elements().any(|w| w == &window) {
            self.space.map_element(window.clone(), area.loc, true);
        }
        self.arrange_all();
        self.queue_redraw();
        self.refresh_windows_snapshot();
    }

    /// Restore a maximised window: back to its remembered geometry, and back to the
    /// workspace it came from if maximising gave it one of its own (which then
    /// collapses, exactly as an unfullscreen does).
    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        let window = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .is_some_and(|t| t.wl_surface() == surface.wl_surface())
            })
            .cloned()
            .or_else(|| {
                self.workspaces.iter().find_map(|ws| {
                    ws.stashed
                        .iter()
                        .map(|(w, _)| w)
                        .find(|w| {
                            w.toplevel()
                                .is_some_and(|t| t.wl_surface() == surface.wl_surface())
                        })
                        .cloned()
                })
            });
        let prev = window.as_ref().and_then(crate::layout::premaximize_geometry);
        // Nothing to unmaximise: a client restoring its remembered "not maximised"
        // state at startup (Nautilus, and every GNOME app that saves its window)
        // sends this for a window that never was. Answering with a size-less
        // configure — 0×0, "choose your own size" — made it choose LAST TIME's size
        // over the tile it had just been given: a lone Nautilus came up at the
        // 1274×1400 half tile it was closed at, and stayed there until some later
        // arrange changed its rect (report: "opens half the screen"). A no-op
        // request gets no configure at all; a real one without a remembered
        // geometry keeps the size it has.
        let maximized = surface.with_pending_state(|st| st.states.contains(XdgState::Maximized));
        if prev.is_none() && !maximized {
            return;
        }
        let still_fullscreen = surface.with_pending_state(|st| {
            st.states.unset(XdgState::Maximized);
            // The remembered size — or, with none recorded, 0×0: "choose your own
            // size", the xdg meaning, right for a float; a tile is re-laid by the
            // arrange that follows (review).
            st.size = prev.map(|r| r.size);
            st.states.contains(XdgState::Fullscreen)
        });
        surface.send_configure();
        if let Some(window) = window {
            crate::layout::set_premaximize_geometry(&window, None);
            // No-op unless maximising actually moved it. A window still fullscreen
            // keeps the home, which from here on is fullscreen's.
            if let Some(st) = crate::layout::window_state(&window) {
                self.maximize_homes.remove(&st.id);
            }
            if crate::workspace::unmaximize_leaves_home(still_fullscreen) {
                self.return_from_fullscreen_workspace(&window);
            }
            if let Some(prev) = prev {
                if self.space.elements().any(|w| w == &window) {
                    self.space.map_element(window.clone(), prev.loc, true);
                }
            }
            self.arrange_all();
        }
        self.queue_redraw();
        self.refresh_windows_snapshot();
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        let window = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .is_some_and(|t| t.wl_surface() == surface.wl_surface())
            })
            .cloned()
            .or_else(|| {
                self.workspaces.iter().find_map(|ws| {
                    ws.stashed
                        .iter()
                        .map(|(w, _)| w)
                        .find(|w| {
                            w.toplevel()
                                .is_some_and(|t| t.wl_surface() == surface.wl_surface())
                        })
                        .cloned()
                })
            });
        let prev = window
            .as_ref()
            .and_then(crate::layout::prefullscreen_geometry);
        // Same rule as unmaximize_request: no size-less configure for a window that
        // is not fullscreen, and no size change without a remembered geometry.
        let fullscreen = surface.with_pending_state(|st| st.states.contains(XdgState::Fullscreen));
        if prev.is_none() && !fullscreen {
            return;
        }
        let still_maximized = surface.with_pending_state(|st| {
            st.states.unset(XdgState::Fullscreen);
            st.size = prev.map(|r| r.size); // none recorded: the client chooses
            st.states.contains(XdgState::Maximized)
        });
        surface.send_configure();
        if let Some(window) = window {
            crate::layout::set_prefullscreen_geometry(&window, None);
            // Return leg (no-op if it never moved). A window still maximised on a
            // home its maximise made keeps it.
            let maximize_owns = crate::layout::window_state(&window)
                .is_some_and(|st| self.maximize_homes.contains(&st.id));
            if crate::workspace::unfullscreen_leaves_home(still_maximized, maximize_owns) {
                self.return_from_fullscreen_workspace(&window);
            }
            if let Some(prev) = prev {
                if self.space.elements().any(|w| w == &window) {
                    self.space.map_element(window.clone(), prev.loc, true);
                }
            }
        }
        // The bars come back now, not at the client's next commit (`crate::barhide`).
        crate::barhide::note_change(self);
        self.queue_redraw();
        self.refresh_windows_snapshot();
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        // `seat` is a client-supplied argument; don't panic if it isn't one of ours.
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let wl_surface = surface.wl_surface();

        if let Some(start_data) = check_grab(&seat, wl_surface, serial) {
            let Some(window) = self
                .space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == wl_surface))
                .cloned()
            else {
                return;
            };
            self.start_window_move(window, start_data, serial);
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: wl_seat::WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        // `seat` is a client-supplied argument; don't panic if it isn't one of ours.
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let wl_surface = surface.wl_surface();

        if let Some(start_data) = check_grab(&seat, wl_surface, serial) {
            let pointer = seat.get_pointer().unwrap();
            let Some(window) = self
                .space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == wl_surface))
                .cloned()
            else {
                return;
            };
            // Tiled windows resize via GUTTERS, not an xdg edge-drag: the grab's
            // final configure would bypass the layout, leaving the window stuck at
            // its drag size inside its tile (the tile rect never changes, so the
            // layout diff never re-configures it back). Same gate as
            // start_window_resize (the Super+right-drag path).
            if !self.window_floats(&window) {
                return;
            }
            let Some(initial_window_location) = self.space.element_location(&window) else {
                return;
            };
            self.cancel_pending_centre(&window);
            let initial_window_size = window.geometry().size;

            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Resizing);
            });
            surface.send_pending_configure();

            let grab = ResizeSurfaceGrab::start(
                start_data,
                window,
                edges.into(),
                Rectangle::new(initial_window_location, initial_window_size),
            );
            pointer.set_grab(self, grab, serial, Focus::Clear);
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        // Give the popup an interactive grab so it dismisses on a click outside it or
        // on Escape (e.g. the bar's settings menu, or any app dropdown/context menu).
        // Standard smithay flow: root the grab on the popup's root surface, then route
        // the keyboard + pointer through PopupKeyboard/PointerGrab. Focus is WlSurface
        // here, which implements both WaylandFocus and From<PopupKind>, so the grab is
        // usable directly.
        let Some(seat): Option<Seat<Self>> = Seat::from_resource(&seat) else {
            return;
        };
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };

        // A live system modal holds the keyboard exclusively (S2): a popup keyboard
        // grab from ANY other client would take input out from under the prompt.
        // Only the modal's OWN popups (rooted at the modal surface) may grab.
        if self.modal.as_ref().is_some_and(|m| m.alive() && *m != root) {
            return;
        }

        // The serial must name input the user gave THIS client: a recent button or key
        // event the shell delivered to it, with no input to anyone else since. smithay's `grab_popup` takes any serial, and
        // with no grab on the seat the device checks further down pass too, so without
        // this any client (one on another workspace included) could take the keyboard
        // focus and the clipboard offer whenever it liked. Checked before anything is
        // touched, so a refused request leaves another client's open menu alone.
        // Refusing is the protocol's own outcome: the popup is dismissed below.
        let Some(client) = kind.wl_surface().client() else {
            return;
        };
        let serial_is_recent_input = self.recent_inputs.permits_grab(
            serial.into(),
            &client.id(),
            std::time::Instant::now(),
        );
        let client_holds_live_grab = self.popup_grab.as_ref().is_some_and(|g| {
            !g.has_ended()
                && g
                    .current_grab()
                    .and_then(|s| s.client())
                    .is_some_and(|c| c.id() == client.id())
        });
        if !crate::inputserial::popup_grab_allowed(serial_is_recent_input, client_holds_live_grab) {
            tracing::debug!(serial = u32::from(serial), "popup grab refused: serial names no recent input to this client");
            if let PopupKind::Xdg(popup) = &kind {
                popup.send_popup_done();
            }
            return;
        }

        // Retire our own stale grab BEFORE asking smithay for a new one. `grab_popup`
        // posts a FATAL protocol error when the seat's current grab is not this popup's
        // parent, and it posts it on the REQUESTING client — so a menu left behind by
        // some other component would kill whoever opened a popup next. We must never let
        // one client's leftover state execute another's (reliability-first). A grab we
        // still hold is ours to unwind; unwinding it also sends popup_done, which is the
        // correct outcome anyway: opening a menu closes the previous one.
        // `PopupKind::parent()` is private in smithay 0.7; the xdg surface knows it.
        let parent_of_new = match &kind {
            PopupKind::Xdg(x) => x.get_parent_surface(),
            _ => None,
        };
        if self
            .popup_grab
            .as_ref()
            // Compared against the new popup's PARENT, not the tree's root.
            // `current_grab()` is the topmost live popup, and it only reports the root
            // once the grab has ended — so a submenu, which shares its parent menu's
            // root but not its current grab, looked like an unrelated popup and got the
            // parent dismissed out from under it before the nested grab could be made.
            .is_some_and(|g| !g.has_ended() && g.current_grab() != parent_of_new)
        {
            self.dismiss_popup_grab();
        }

        let grab = match self.popups.grab_popup(root, kind, &seat, serial) {
            Ok(grab) => grab,
            Err(_) => return,
        };

        // Validate BOTH devices before mutating EITHER grab — otherwise a pointer that
        // fails validation after the keyboard was already switched leaves the popup
        // half-grabbed (keyboard captured, pointer not), breaking dismissal.
        let keyboard = seat.get_keyboard();
        let pointer = seat.get_pointer();
        let kbd_ok = keyboard.as_ref().is_none_or(|k| {
            !k.is_grabbed()
                || k.has_grab(serial)
                || k.has_grab(grab.previous_serial().unwrap_or(serial))
        });
        let ptr_ok = pointer.as_ref().is_none_or(|p| {
            !p.is_grabbed()
                || p.has_grab(serial)
                || p.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial()))
        });
        if !kbd_ok || !ptr_ok {
            // `grab_popup` ALREADY pushed this popup onto the seat's grab stack, so a
            // bare `return` here would strand it exactly as an external unset does:
            // registered as topmost, with no grab installed to ever dismiss it. Unwind
            // what we asked for before giving up.
            let mut grab = grab;
            let _ = grab.ungrab(smithay::desktop::PopupUngrabStrategy::All);
            return;
        }

        if let Some(keyboard) = keyboard {
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = pointer {
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
        // Both devices are installed: the grab is live and OURS to unwind later.
        self.popup_grab = Some(grab);
    }
}

delegate_xdg_shell!(TheCore);

/// Activation tokens older than this claim nothing and are swept away.
const TOKEN_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// Live activation tokens across all clients.
const TOKEN_MAX: usize = 128;
/// Live activation tokens one client may hold. Presenting a token frees its slot at
/// once, so this only limits tokens minted and left unused within a minute.
const TOKEN_MAX_PER_CLIENT: usize = 16;

/// May one more token be minted, given how many are live in total and how many of
/// those the minting client holds?
fn token_fits(live: usize, held_by_client: usize) -> bool {
    live < TOKEN_MAX && held_by_client < TOKEN_MAX_PER_CLIENT
}

impl smithay::wayland::xdg_activation::XdgActivationHandler for TheCore {
    fn activation_state(&mut self) -> &mut smithay::wayland::xdg_activation::XdgActivationState {
        &mut self.xdg_activation_state
    }

    /// Any client may mint tokens. Ones nobody presents are dropped after a
    /// minute and the pool is capped, so minting tokens cannot grow the
    /// compositor without bound. Each client also has its own cap, so one client
    /// minting in a loop cannot take every slot and leave the New-window
    /// placeholder unable to mint the token its launch needs.
    fn token_created(
        &mut self,
        _token: smithay::wayland::xdg_activation::XdgActivationToken,
        data: smithay::wayland::xdg_activation::XdgActivationTokenData,
    ) -> bool {
        self.xdg_activation_state.retain_tokens(|_, data| data.timestamp.elapsed() < TOKEN_TTL);
        let held_by_client = self
            .xdg_activation_state
            .tokens()
            .filter(|(_, d)| d.client_id == data.client_id)
            .count();
        token_fits(self.xdg_activation_state.tokens().count(), held_by_client)
    }

    /// A client presented a token on one of its surfaces. The only tokens the shell
    /// acts on are the ones a "New window" placeholder launched an app with: that
    /// surface's window takes the placeholder's place. Anything else is ignored;
    /// focus stealing through activation is not offered.
    fn request_activation(
        &mut self,
        token: smithay::wayland::xdg_activation::XdgActivationToken,
        token_data: smithay::wayland::xdg_activation::XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // One shot: the token goes whatever happens next. Stale tokens are only
        // swept when a new one is minted, so the age is checked here as well; a
        // token older than the sweep's limit claims nothing.
        self.xdg_activation_state.remove_token(&token);
        if token_data.timestamp.elapsed() >= TOKEN_TTL {
            return;
        }
        if !self.placeholder_claimed(token.as_str(), surface.clone()) {
            return;
        }
        // Already mapped (the token arrived after the first buffer): replace now,
        // outside this dispatch.
        let mapped = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| *t.wl_surface() == surface))
            .cloned();
        if let Some(window) = mapped {
            let handle = self.loop_handle.clone();
            handle.insert_idle(move |data| data.state.try_replace_placeholder(&window));
        }
    }
}
smithay::delegate_xdg_activation!(TheCore);

/// Only allow a move/resize grab if the client has a current pointer grab from a
/// matching click (mirrors smallvil).
fn check_grab(
    seat: &Seat<TheCore>,
    surface: &WlSurface,
    serial: Serial,
) -> Option<PointerGrabStartData<TheCore>> {
    let pointer = seat.get_pointer()?;
    if !pointer.has_grab(serial) {
        return None;
    }
    let start_data = pointer.grab_start_data()?;
    let (focus, _) = start_data.focus.as_ref()?;
    if !focus.id().same_client_as(&surface.id()) {
        return None;
    }
    Some(start_data)
}

impl TheCore {
    /// Reposition a popup so it stays inside ITS output — the one actually showing its
    /// root surface, not blindly the space's first output (a second-monitor popover must
    /// be constrained against the second monitor). Mirrors smallvil plus the layer case.
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        use smithay::desktop::{find_popup_root_surface, get_popup_toplevel_coords};

        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else {
            return;
        };

        // Global position of the popup's ROOT surface + the geometry of the output that
        // owns it. The root can be a toplevel WINDOW (constrain against the output showing
        // it; first of them if it straddles) *or* a LAYER surface, e.g. the bar (constrain
        // against the output whose layer map holds it): without the layer case a bar
        // popover — the settings gear menu — was never constrained and overflowed off
        // the screen edge.
        let (root_loc, output_geo, on_layer) = if let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
        {
            let Some(g) = self.space.element_geometry(window) else {
                return;
            };
            // The output with the LARGEST overlap with the window — not merely
            // the first in the straddle list. Constraining against a barely-
            // touched neighbor shoved popups onto the wrong monitor (user
            // report: a dropdown opened on another screen than its menu).
            // Mirrors are excluded from the ranking: a mirror maps at its
            // source's location (possibly larger) and can beat the real output,
            // constraining the popup against the wrong display (bot review).
            let Some(output) = self
                .space
                .outputs()
                .filter(|o| !self.displays.mirrors.contains_key(&o.name()))
                .filter_map(|o| {
                    let og = self.space.output_geometry(o)?;
                    let ov = og.intersection(g)?;
                    Some((o.clone(), ov.size.w as i64 * ov.size.h as i64))
                })
                .max_by_key(|(_, area)| *area)
                .map(|(o, _)| o)
                .or_else(|| self.space.outputs().next().cloned())
            else {
                return;
            };
            let Some(og) = self.space.output_geometry(&output) else {
                return;
            };
            (g.loc, og, false)
        } else {
            let Some((output, layer_loc)) = self.space.outputs().find_map(|o| {
                let map = layer_map_for_output(o);
                let layer = map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL)?;
                let g = map.layer_geometry(layer)?;
                Some((o.clone(), g.loc))
            }) else {
                return;
            };
            let Some(og) = self.space.output_geometry(&output) else {
                return;
            };
            (og.loc + layer_loc, og, true)
        };

        let toplevel_coords = get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        let mut target = output_geo;
        target.loc -= toplevel_coords;
        target.loc -= root_loc;

        let geo = popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
            state.geometry
        });
        // Kept from the off-screen-popover hunt (resolved: the layer-shell new_popup hook
        // below was missing) — still handy at debug level, LAYER-rooted popups only.
        if on_layer {
            tracing::debug!(
                ?output_geo,
                ?root_loc,
                ?toplevel_coords,
                ?target,
                placed = ?geo,
                "unconstrain_popup (layer-rooted)"
            );
        }
    }

    /// The output the tiling layout lives on: the user's configured PRIMARY, else the
    /// first non-mirror output. It used to be unconditionally the FIRST output, which
    /// ignored the primary the user had actually chosen — on a three-head desk whose
    /// primary is the middle screen, every window was laid out on the far-LEFT one
    /// ("new apps all end on the left screen").
    ///
    /// MIRROR outputs are skipped — a mirror occupies its source's region (and may be
    /// smaller, e.g. a projector); using it as the work area would shrink the tiling
    /// grid to the projector's size.
    pub(crate) fn layout_output(&self) -> Option<smithay::output::Output> {
        let usable = |o: &smithay::output::Output| !self.displays.mirrors.contains_key(&o.name());
        self.primary_output()
            .filter(usable)
            .or_else(|| self.space.outputs().find(|o| usable(o)).cloned())
            .or_else(|| self.space.outputs().next().cloned())
    }

    /// `output`'s area not covered by exclusive layer surfaces, in global logical
    /// coordinates.
    pub(crate) fn work_area_of(
        &self,
        output: &smithay::output::Output,
    ) -> Option<Rectangle<i32, Logical>> {
        Some(output)
            .and_then(|o| {
                let geo = self.space.output_geometry(o)?;
                let zone = layer_map_for_output(o).non_exclusive_zone();
                // A hostile layer client can declare an exclusive zone/margin of
                // billions, driving the non-exclusive zone to a huge NEGATIVE
                // rect that collapses every app window to 1x1 (release) or panics
                // (debug). The work area is the compositor's to decide — clamp
                // the client-influenced zone to a sane floor and the output size.
                const MIN_W: i32 = 320;
                const MIN_H: i32 = 200;
                let w = zone.size.w.clamp(MIN_W.min(geo.size.w), geo.size.w.max(1));
                let h = zone.size.h.clamp(MIN_H.min(geo.size.h), geo.size.h.max(1));
                // The zone loc can likewise be pushed off-screen; keep it within
                // the output.
                let lx = zone.loc.x.clamp(0, (geo.size.w - w).max(0));
                let ly = zone.loc.y.clamp(0, (geo.size.h - h).max(0));
                let loc = smithay::utils::Point::<i32, Logical>::from((lx, ly));
                let size = smithay::utils::Size::<i32, Logical>::from((w, h));
                Some(Rectangle::new(geo.loc + loc, size))
            })
    }

    /// The layout's work area (see [`Self::layout_output`]). Falls back to a default
    /// rect when there is no output at all.
    pub(crate) fn non_exclusive_geometry(&self) -> Rectangle<i32, Logical> {
        self.layout_output()
            .and_then(|o| self.work_area_of(&o))
            .unwrap_or_else(|| Rectangle::from_size((800, 600).into()))
    }

    /// Where a window the user is opening RIGHT NOW should land: the work area of the
    /// output under the pointer. A desktop puts a new window on the screen you are
    /// working on, not on whichever one the compositor enumerated first. Falls back to
    /// the layout output when the pointer is off every output.
    ///
    /// Only [`Layout::map_new`] uses this: `Floating::arrange` is a no-op, so a floating
    /// window STAYS where it is mapped. A tiled window is still pulled back into the
    /// layout output by the next `arrange` — tiling is single-output until per-output
    /// layouts land, and placing it elsewhere would only make it jump.
    pub(crate) fn pointer_work_area(&self) -> Rectangle<i32, Logical> {
        let under = self.seat.get_pointer().map(|p| p.current_location()).and_then(|loc| {
            let p = smithay::utils::Point::<i32, Logical>::from((loc.x as i32, loc.y as i32));
            self.space
                .outputs()
                .find(|o| {
                    !self.displays.mirrors.contains_key(&o.name())
                        && self.space.output_geometry(o).is_some_and(|g| g.contains(p))
                })
                .cloned()
        });
        under
            .and_then(|o| self.work_area_of(&o))
            .unwrap_or_else(|| self.non_exclusive_geometry())
    }
}

//
// wlr-layer-shell (the bar, and any other anchored surfaces)
//

impl WlrLayerShellHandler for TheCore {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    // A popup parented to a LAYER surface (a bar popover) reaches the compositor in two
    // steps: `xdg_surface.get_popup(parent: nil)` — which fires XdgShellHandler::new_popup
    // BEFORE the popup has any root, so unconstrain_popup can't resolve one and bails —
    // then `zwlr_layer_surface_v1.get_popup`, which lands HERE with the parent finally
    // known. Unconstraining at this point is what keeps a bar popover's very FIRST
    // configure on-screen (e.g. the gear menu at the far right edge); without it only a
    // later reposition_request would get constrained, and a popover whose content never
    // changes would sit half off-screen forever.
    fn new_popup(&mut self, _parent: WlrLayerSurface, popup: PopupSurface) {
        self.unconstrain_popup(&popup);
        // PROMOTE it, do not track it again. `XdgShellHandler::new_popup` already
        // called track_popup for this surface; a layer popup has no parent yet at that
        // point, so it went to Smithay's unmapped list rather than the tree. Tracking a
        // second time here — now that the layer parent IS set — puts it in the tree
        // while the unmapped entry survives, and the next commit promotes that one too,
        // so `popups_for_surface` returns the popup twice and it renders twice.
        //
        // Committing promotes the entry that already exists, which is all that was ever
        // wanted: a popup in the tree, so XdgShellHandler::grab can build the pointer
        // grab that dismisses a popover on a click outside it. Without one the
        // quick-settings panel stayed open when you clicked away (user report).
        self.popups.commit(popup.wl_surface());
        // XdgShellHandler::new_popup could not find a parent for the scale either:
        // send the popover its layer surface's screen scale now.
        self.seed_surface_scale(popup.wl_surface());
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        wl_output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        // No client-chosen output → the PRIMARY one (the user's "main" screen),
        // not whichever output happened to be inserted first. This is what puts
        // the default bars/launcher on the selected main monitor (triple-head
        // first-hour report).
        let output = wl_output
            .as_ref()
            .and_then(Output::from_resource)
            .or_else(|| self.primary_output());
        let Some(output) = output else {
            tracing::warn!("layer surface created but the Core has no output");
            return;
        };
        tracing::info!(
            namespace = crate::state::loggable_namespace(&namespace),
            ?_layer,
            "mapping layer surface"
        );
        // A remap on the same wl_surface (a fresh role after an earlier destroy)
        // is live again — stop legalizing its commits.
        self.dead_layer_surfaces.remove(&surface.wl_surface().id());
        // The first shell surface (bar/wallpaper) means the desktop is
        // assembling: fade the boot splash out under it.
        self.dismiss_boot_splash();
        let mut map = layer_map_for_output(&output);
        if let Err(err) = map.map_layer(&LayerSurface::new(surface, namespace.clone())) {
            tracing::warn!(?err, "failed to map layer surface");
        }
        drop(map);
        // The screenshot tool used to CLOSE the overview here, so its keybindings
        // (Esc-leaves, type-to-search) could not sit behind the tool eating input.
        // That cure was worse than the disease: closing the overview immediately
        // unmaps every `reveal: overview` dash (state::reconcile_dash_layers), so the
        // frame the tool then froze had no dock in it — the overview-only dock could
        // not be screenshotted at all, while OBS, which never maps a shot surface, saw
        // it fine (user report). The input problem is now solved where it lives: every
        // overview key path, Esc included, is gated on `focused_layer.is_none()`, and a
        // keyboard-interactive layer holds that focus. So: map it and leave the scene
        // exactly as the user is looking at it, which is what "freeze at open" means.
        // Now that the layer is IN the map, it can receive its output's
        // preferred fractional scale.
        self.update_preferred_scales();
        // A new anchored surface (e.g. the bar) changes the scene: repaint.
        self.queue_redraw();
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        // From here on this wl_surface's commits must dodge smithay's stale
        // layer validation (see `new_surface` for the full story).
        self.dead_layer_surfaces.insert(surface.wl_surface().id());
        let mut was_grid = false;
        if let Some((mut map, layer)) = self.space.outputs().find_map(|o| {
            let map = layer_map_for_output(o);
            let layer = map
                .layers()
                .find(|&layer| layer.layer_surface() == &surface)
                .cloned();
            layer.map(|layer| (map, layer))
        }) {
            map.unmap_layer(&layer);
            was_grid = layer.namespace() == crate::overview::GRID_NAMESPACE;
        }
        // The app grid client went away (it crashed, or was killed) while the
        // overview showed the app grid: a grid stage with no grid would hold the
        // keyboard for nothing. Back to the window picker.
        if was_grid && self.overview.app_grid {
            tracing::warn!("the app grid's surface went away during the app grid; back to the window picker");
            self.set_overview_stage(1, true);
        }
        // A GNOME-dash we'd stashed (unmapped because the overview was closed) can be
        // destroyed while stashed — drop it so we never try to re-map a dead surface.
        self.hidden_dashes
            .retain(|(_, l)| l.layer_surface() != &surface);
        // Crash-safety: if the destroyed surface was the system modal (the-prompt exited
        // or died before sending MODAL_OFF), drop the role now. Otherwise a crashed prompt
        // would leave `self.modal` pointing at a dead surface and wedge input recovery.
        if self.modal.as_ref() == Some(surface.wl_surface()) {
            self.modal = None;
            self.modal_ns = None;
            // The seat still holds the dead surface as pointer focus until the next motion;
            // re-resolve it now so the first click after the modal goes to the real target.
            self.refresh_pointer_focus();
        }
        // The set of mapped layers changed: re-derive keyboard focus (the launcher
        // closing via Esc/launch returns focus to the window, or to another still-up
        // keyboard-interactive layer).
        self.refresh_layer_keyboard_focus();
        // An anchored surface went away: repaint to fill where it was.
        self.queue_redraw();
    }
}

delegate_layer_shell!(TheCore);

impl TheCore {
    /// Whether `window` floats in the active layout (per-window in Mixed).
    fn window_floats(&self, window: &Window) -> bool {
        // The layout of the screen the window is ON — each output has its own.
        let output = self.output_name_for_window(window);
        let ws = &self.workspaces[self.active_workspace];
        match ws.layout(&output) {
            Some(layout) => crate::layout::window_state(window)
                .map(|s| layout.floats(s.id))
                .unwrap_or_else(|| layout.allows_floating()),
            // Nothing laid out on that screen yet: the workspace's MODE decides.
            None => matches!(ws.kind, crate::layout::LayoutKind::Floating),
        }
    }

    /// Start a pointer-driven move of `window`. A TILED window is engine-authoritative
    /// so it routes through DragTileGrab (re-tile/swap at the drop zone, or snap back);
    /// a FLOATING window gets the plain MoveSurfaceGrab. Shared by the client move
    /// request and the Super+left-drag shortcut.
    /// The user started moving or resizing `window`: a one-shot centre still
    /// pending for it (held back by an earlier grab) must not undo that later.
    pub(crate) fn cancel_pending_centre(&mut self, window: &Window) {
        let Some(id) = crate::layout::window_state(window).map(|s| s.id) else {
            return;
        };
        let out = self.output_name_for_window(window);
        self.with_layout_on(&out, |layout, _space, _area| layout.cancel_recenter(id));
    }

    pub(crate) fn start_window_move(
        &mut self,
        window: Window,
        start_data: PointerGrabStartData<Self>,
        serial: Serial,
    ) -> bool {
        self.cancel_pending_centre(&window);
        let pointer = self.seat.get_pointer().unwrap();
        let Some(mut initial_window_location) = self.space.element_location(&window) else {
            return false;
        };
        // GNOME: dragging a MAXIMISED window restores it first, at its pre-maximise
        // size under the pointer. Dragged at the maximised size, its centre could
        // never cross into a screen narrower than the window — a 2560-wide browser
        // could be dragged UP onto the 1920-wide top screen (whose span already
        // contained its centre) but never LEFT onto the 1080-wide portrait one
        // ("sometimes dragging to the upper screen works, but I can't drag it to
        // the left screen anymore"). The maximise bookkeeping goes with it: an
        // origin workspace pinned for its return would otherwise keep an empty
        // workspace alive.
        // A fresh drag of the window supersedes a drop's reconcile exemption for it.
        if self
            .reconcile_exempt
            .is_some_and(|(id, _)| crate::layout::window_state(&window).is_some_and(|s| s.id == id))
        {
            self.reconcile_exempt = None;
        }
        if let Some(prev) = crate::layout::premaximize_geometry(&window) {
            use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
            let cur = Rectangle::new(initial_window_location, window.geometry().size);
            let p = pointer.current_location();
            // Keep the pointer at the same relative position across the restore, on
            // both axes: a Super+drag that started low in a tall maximised window
            // would otherwise leave the restored window hanging above the pointer.
            let frac = |along: f64, from: i32, span: i32| {
                if span > 0 {
                    ((along - from as f64) / span as f64).clamp(0.0, 1.0)
                } else {
                    0.5
                }
            };
            let fx = frac(p.x, cur.loc.x, cur.size.w);
            let fy = frac(p.y, cur.loc.y, cur.size.h);
            let loc = Point::<i32, Logical>::from((
                (p.x - fx * prev.size.w as f64).round() as i32,
                (p.y - fy * prev.size.h as f64).round() as i32,
            ));
            crate::layout::set_premaximize_geometry(&window, None);
            if let Some(id) = crate::layout::window_state(&window).map(|s| s.id) {
                // A maximise that gave the window a workspace of its own pinned the
                // origin for the return leg. The drag keeps the window where the user
                // is dragging it — returning it (return_from_fullscreen_workspace)
                // would switch workspaces under the drag — so the pin goes, and the
                // home stops being a temporary one: it is an ordinary workspace now,
                // collapsing when it empties like any other.
                self.maximize_homes.remove(&id);
                if self.fullscreen_origins.remove(&id).is_some() {
                    let idx = self.active_workspace;
                    self.workspaces[idx].fullscreen_home = false;
                }
            }
            if let Some(t) = window.toplevel() {
                t.with_pending_state(|st| {
                    st.states.unset(XdgState::Maximized);
                    st.size = Some(prev.size);
                });
                t.send_pending_configure();
            }
            self.space.map_element(window.clone(), loc, true);
            initial_window_location = loc;
        }
        if self.window_floats(&window) {
            let grab = MoveSurfaceGrab {
                start_data,
                window,
                initial_window_location,
            };
            pointer.set_grab(self, grab, serial, Focus::Clear);
        } else {
            let grab = DragTileGrab {
                start_data,
                window,
                initial_window_location,
                last_location: pointer.current_location(),
                released: false,
                applied: false,
            };
            pointer.set_grab(self, grab, serial, Focus::Clear);
        }
        true
    }

    /// Start a pointer-driven resize of a FLOATING `window` from the corner nearest the
    /// `cursor`. Tiled windows resize via gutters, so this no-ops (returns false) for
    /// them. Returns whether a grab was started. Drives the Super+right-drag shortcut.
    pub(crate) fn start_window_resize(
        &mut self,
        window: Window,
        start_data: PointerGrabStartData<Self>,
        serial: Serial,
        cursor: Point<f64, Logical>,
    ) -> bool {
        if !self.window_floats(&window) {
            return false;
        }
        self.cancel_pending_centre(&window);
        let pointer = self.seat.get_pointer().unwrap();
        let Some(loc) = self.space.element_location(&window) else {
            return false;
        };
        let size = window.geometry().size;
        // Pick the corner nearest the cursor (split the window at its mid-lines).
        let mut edges = resize_grab::ResizeEdge::empty();
        let midx = loc.x as f64 + size.w as f64 / 2.0;
        let midy = loc.y as f64 + size.h as f64 / 2.0;
        edges.set(resize_grab::ResizeEdge::RIGHT, cursor.x >= midx);
        edges.set(resize_grab::ResizeEdge::LEFT, cursor.x < midx);
        edges.set(resize_grab::ResizeEdge::BOTTOM, cursor.y >= midy);
        edges.set(resize_grab::ResizeEdge::TOP, cursor.y < midy);
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Resizing);
            });
            toplevel.send_pending_configure();
        }
        let grab = ResizeSurfaceGrab::start(start_data, window, edges, Rectangle::new(loc, size));
        pointer.set_grab(self, grab, serial, Focus::Clear);
        true
    }

    /// If the toplevel for `surface` is a tiled window that has become a dialog (its
    /// parent was set after mapping) — or whose app the user pinned to always-float —
    /// in a Mixed workspace, float it. Cheap no-op for non-toplevel surfaces and
    /// non-Mixed layouts.
    fn maybe_autofloat(&mut self, surface: &WlSurface) {
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .cloned()
        else {
            return;
        };
        // Most commits are new frames of a video or a game and change nothing the
        // check below reads: skip them. It runs when the window's inputs changed,
        // after an arrange, and on the first commit once a pointer grab that held
        // back the settle centre is over.
        let grabbed = self.seat.get_pointer().is_some_and(|p| p.is_grabbed());
        if !autofloat_gate(&window, self.layout_epoch, grabbed) {
            return;
        }
        // Per-app permanent float: sync this window's force_float flag from the app_id
        // set (app_id may only arrive a commit or two after mapping), so the autofloat
        // check below sees it — but NOT once the window's placement was already decided
        // (auto or a manual Super+F), or the re-sync would fight that decision.
        let output = self.output_name_for_window(&window);
        let decided = crate::layout::window_state(&window).is_some_and(|s| {
            self.workspaces[self.active_workspace]
                .layout(&output)
                .is_some_and(|l| l.is_user_decided(s.id))
        });
        if !decided {
            let force = crate::layout::app_id_of(&window)
                .is_some_and(|id| self.always_float_apps.contains(&id));
            crate::layout::set_force_float(&window, force);
        }
        let out = self.output_name_for_window(&window);
        let floated = self.with_layout_on(&out, |layout, space, area| {
            layout.autofloat_dialog(space, area, &window)
        });
        if floated {
            self.arrange_all();
            self.space.raise_element(&window, true);
            self.queue_redraw();
            // Auto-floating moved the window out from under the cursor; without this a
            // click/scroll before the next motion would hit the wrong (old) surface.
            self.refresh_pointer_focus();
            return;
        }
        // Not a fresh float, but a just-floated dialog settles its natural size a beat
        // after we drop its forced size; centre it ONCE then (settle_recenter consumes
        // its pending flag, so it stays put afterwards and is freely movable). Skip
        // while a pointer grab is live — a Super+drag mustn't be fought by the centre —
        // the flag survives, so the next post-grab commit retries it (the gate above
        // lets that commit through).
        if !grabbed {
            let recentered = self
                .with_layout_on(&out, |layout, space, area| {
                    layout.settle_recenter(space, area, &window)
                });
            if recentered {
                self.queue_redraw();
                // The centre can move the dialog out from under the cursor.
                self.refresh_pointer_focus();
            }
        }
    }

    /// On a layer surface commit, (re)arrange the output's layer map (honouring
    /// anchors + exclusive zones) and send the initial configure once. Mirrors
    /// anvil's `ensure_initial_configure` for layer surfaces.
    ///
    /// Before arranging, the map is forced into a canonical order (see
    /// [`layer_arrange_rank`]): smithay's `arrange()` walks surfaces in MAPPING
    /// order while the usable zone shrinks, so a zone-respecting dock that happened
    /// to map before the top bar was placed against the still-empty screen and the
    /// bar then overlapped it. Canonical order makes corners deterministic and
    /// GNOME-like: top/bottom bars span the full edge, side docks tuck in between,
    /// zone-respecting surfaces fit the remaining area.
    fn handle_layer_commit(&mut self, surface: &WlSurface) {
        let Some(output) = self
            .space
            .outputs()
            .find(|o| {
                layer_map_for_output(o)
                    .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                    .is_some()
            })
            .cloned()
        else {
            return;
        };

        let mut map = layer_map_for_output(&output);
        // Re-establish the canonical arrange order when it drifted (a surface mapped,
        // or an edge/exclusivity edit changed its rank). Stable within a rank, so
        // same-rank surfaces keep their mapping order. unmap/map each re-arrange
        // internally, so churn is kept down two ways: the reorder only runs when the
        // order is actually wrong (rare: a mapping or an edge edit), and the longest
        // already-sorted PREFIX stays put — only the surfaces after it are remapped.
        // All of it happens synchronously inside this commit handler, and arrange()
        // only configures surfaces whose size actually changed.
        let layers: Vec<LayerSurface> = map.layers().cloned().collect();
        let ranks: Vec<u8> = layers.iter().map(layer_arrange_rank).collect();
        if ranks.windows(2).any(|w| w[0] > w[1]) {
            let mut order: Vec<(u8, LayerSurface)> = ranks.into_iter().zip(layers).collect();
            order.sort_by_key(|(rank, _)| *rank); // sort_by_key is stable
            let keep = map
                .layers()
                .zip(order.iter())
                .take_while(|(current, (_, target))| *current == target)
                .count();
            for (_, layer) in &order[keep..] {
                map.unmap_layer(layer);
            }
            for (_, layer) in &order[keep..] {
                if let Err(err) = map.map_layer(layer) {
                    tracing::warn!(?err, "layer re-order: remap failed");
                }
            }
        }
        // Arrange before the initial configure so the client's requested size is
        // respected and the exclusive zone is accounted for. `arrange()` returns true
        // when the layer layout (and thus the exclusive/non-exclusive zones) actually
        // changed — e.g. a bar mapped, resized, or moved to another edge.
        let zones_changed = map.arrange();

        let initial_configure_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<LayerSurfaceData>()
                .unwrap()
                .lock()
                .unwrap()
                .initial_configure_sent
        });
        if !initial_configure_sent {
            if let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL) {
                layer.layer_surface().send_configure();
            }
        }
        // A GNOME-dash layer that just committed while it's still mapped: gate it on the
        // overview. This is how a freshly-mapped dash gets HIDDEN after its first commit
        // (the map above completes the handshake; then, overview closed, we unmap it).
        let mapped_dash_committed = map
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .is_some_and(|l| crate::state::is_dash_namespace(l.namespace()));
        drop(map);
        if mapped_dash_committed {
            self.reconcile_dash_layers();
        }

        // A bar mapping / resizing / changing edge changes the work area (the
        // non-exclusive zone the tiling layout uses). Smithay's `arrange()` repositions
        // the LAYER surfaces but does NOT reflow app windows, so re-run the layout here —
        // otherwise already-tiled windows keep their old geometry and overlap or leave a
        // gap under the bar until the next unrelated window event.
        if zones_changed {
            self.arrange_all();
            self.queue_redraw();
        }

        // If a modal role was requested before its surface reached the layer map, this
        // commit may have just mapped it — apply the pending grant now (before the focus
        // refresh below, which then early-returns because the modal holds the keyboard).
        self.try_apply_pending_modal();

        // This commit may have mapped (attached a buffer to) a keyboard-interactive
        // layer surface like the launcher, or unmapped one (null buffer). Re-derive
        // keyboard focus from the current layer stack either way.
        self.refresh_layer_keyboard_focus();
    }

    /// Is `surface` a window stashed on a workspace that is not showing?
    fn is_stashed_surface(&self, surface: &WlSurface) -> bool {
        surface.alive()
            && self.workspaces.iter().any(|ws| {
                ws.stashed
                    .iter()
                    .any(|(w, _)| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            })
    }

    /// The toplevel surface of the topmost window on the active workspace, on the
    /// pointer's screen when that has one, else anywhere.
    fn top_window_surface(&self) -> Option<WlSurface> {
        let pointer_output = self.seat.get_pointer().map(|p| self.output_name_at(p.current_location()));
        let on_pointer = self
            .space
            .elements()
            .rev()
            .find(|w| w.alive() && pointer_output.as_ref().is_some_and(|o| self.output_name_for_window(w) == *o));
        on_pointer
            .or_else(|| self.space.elements().rev().find(|w| w.alive()))
            .and_then(|w| w.toplevel())
            .map(|t| t.wl_surface().clone())
    }

    /// Re-derive keyboard focus from the layer stack whenever it changes (map, unmap,
    /// destroy). The focus "owner" is the topmost layer that is **mapped, visible
    /// (has a committed buffer), and keyboard-interactive** — topmost-first so LIFO
    /// holds (closing the front launcher returns focus to one still behind it), and
    /// the buffer check ignores null-buffer (unmapped) surfaces.
    ///
    /// We only move keyboard focus when that owner *changes*, tracked in
    /// `focused_layer`. That keeps two things correct at once:
    /// - We never re-grab focus that the user deliberately moved elsewhere (clicking a
    ///   window, switching workspace) while an interactive layer stayed up — the owner
    ///   is unchanged, so we leave focus alone.
    /// - When the owning layer disappears we restore the window saved on the
    ///   window→layer transition, but ONLY if the keyboard was still on that layer
    ///   (or already cleared). If the user had moved focus to another window, we
    ///   respect that and just drop the saved state.
    pub(crate) fn refresh_layer_keyboard_focus(&mut self) {
        // A system modal holds the keyboard exclusively (set_modal grabbed it); no
        // layer/window focus change may take it while the modal is up.
        if self.modal.as_ref().is_some_and(|s| s.alive()) {
            return;
        }
        // The modal owner is the topmost EXCLUSIVE layer with a buffer — the launcher,
        // the app grid, the screenshot tool — on any output, the pointer's screen
        // first when several qualify. ON-DEMAND layers (a bar set to `keyboard:
        // on-demand`, the wallpaper's edit HUD) are NOT owners: counting them made
        // the first on-demand panel on the first output modal for the whole session,
        // with no window click able to take the keyboard back. They get the keyboard
        // by being clicked (`focus_on_demand_layer`) and give it up on unmap, below.
        let pointer_output = self
            .seat
            .get_pointer()
            .map(|p| self.output_name_at(p.current_location()));
        let mut outputs: Vec<_> = self.space.outputs().cloned().collect();
        outputs.sort_by_key(|o| Some(o.name()) != pointer_output);
        let mut target: Option<WlSurface> = None;
        let mut on_demand_mapped: Vec<WlSurface> = Vec::new();
        for output in &outputs {
            // Bars a fullscreen window hides count as unmapped: the keyboard must not
            // stay on, or go to, a surface the user cannot see (`crate::barhide`).
            let bars_hidden = crate::barhide::hidden(self, output) >= 1.0;
            let map = layer_map_for_output(output);
            // `layers()` is bottom-to-top; walk it top-down.
            for l in map.layers().rev() {
                if bars_hidden && l.layer() == smithay::wayland::shell::wlr_layer::Layer::Top {
                    continue;
                }
                let has_buffer =
                    with_renderer_surface_state(l.wl_surface(), |s| s.buffer().is_some())
                        .unwrap_or(false);
                if !has_buffer {
                    continue;
                }
                // The app grid client keeps the keyboard only while the overview
                // shows the app grid: it stays mapped through its fade-out.
                let grid_away = !self.overview.app_grid && l.namespace() == crate::overview::GRID_NAMESPACE;
                match layer_keyboard_interactivity(l) {
                    KeyboardInteractivity::Exclusive if grid_away => {}
                    KeyboardInteractivity::Exclusive => {
                        target.get_or_insert_with(|| l.wl_surface().clone());
                    }
                    KeyboardInteractivity::OnDemand => on_demand_mapped.push(l.wl_surface().clone()),
                    KeyboardInteractivity::None => {}
                }
            }
        }

        let keyboard = self.seat.get_keyboard().unwrap();

        // The on-demand grant, if one is live: `on_demand_layer` holds the keyboard
        // non-modally, `focus_before_on_demand` is the window to hand it back to.
        // What has become of it is decided here, BEFORE the exclusive owner, and
        // every outcome is explicit:
        //  - a window holds the keyboard (a click took it back) → the grant is over;
        //  - the layer is gone → the keyboard goes back to the saved window, unless
        //    an exclusive owner is taking over (it inherits the saved window below);
        //  - nothing alive holds the keyboard (a modal just closed, the focused
        //    surface went away) → back to the layer, which held it when that
        //    happened. A live surface that is neither (a popup grab) is left alone.
        if let Some(layer) = self.on_demand_layer.clone() {
            let current = keyboard.current_focus();
            let current_is_window = current.as_ref().is_some_and(|s| self.is_mapped_toplevel(s));
            let nothing_holds = current.as_ref().is_none_or(|s| !s.alive());
            if current_is_window {
                self.on_demand_layer = None;
                self.focus_before_on_demand = None;
            } else if !on_demand_mapped.contains(&layer) {
                self.on_demand_layer = None;
                if target.is_none() {
                    let restore = self
                        .focus_before_on_demand
                        .take()
                        .filter(|s| self.is_mapped_toplevel(s));
                    self.set_window_activation(restore.as_ref());
                    keyboard.set_focus(self, restore, SERIAL_COUNTER.next_serial());
                }
            } else if target.is_none() && nothing_holds {
                self.set_window_activation(None);
                keyboard.set_focus(self, Some(layer), SERIAL_COUNTER.next_serial());
            }
        }

        if target == self.focused_layer && keyboard.current_focus() == target {
            // Owner unchanged and it still holds keyboard focus: nothing to do.
            return;
        }

        let prev = self.focused_layer.take();
        self.focused_layer = target.clone();

        match target {
            Some(layer) => {
                if prev.is_none() {
                    // window -> layer: remember the window to return to. A live
                    // on-demand grant hands over the window IT took the keyboard
                    // from (the block above has already forgotten a grant a window
                    // click ended); otherwise it is whatever holds the keyboard now.
                    let current = keyboard.current_focus();
                    self.on_demand_layer = None;
                    let saved = self.focus_before_on_demand.take();
                    self.focus_before_layer = match saved {
                        Some(w) if self.is_mapped_toplevel(&w) => Some(w),
                        _ => current,
                    };
                }
                // A keyboard-interactive layer (the launcher) owns focus: it is modal,
                // so deactivate every window (none should still render as active) and
                // reclaim focus even if some other path moved it away while the layer
                // stayed mapped (set_focus alone doesn't touch xdg_toplevel.activated).
                self.set_window_activation(None);
                keyboard.set_focus(self, Some(layer), SERIAL_COUNTER.next_serial());
            }
            None => {
                // The owning layer went away. Restore the saved window only if the
                // keyboard was still on that layer (or smithay already cleared it on
                // destroy); if the user moved focus to another surface, leave it.
                let current = keyboard.current_focus();
                if current.is_none() || current == prev {
                    // A window that mapped WHILE the layer held focus is the
                    // NEWER intent (launcher → app started → launcher closed):
                    // it wins over restoring the pre-layer window — but only if
                    // it still EXISTS in the active Space; a dead/stashed one
                    // falls through to the normal restore below instead of
                    // leaving the keyboard focused on nothing.
                    if let Some(win) = self.pending_map_focus.take() {
                        if win.alive() && self.space.elements().any(|w| w == &win) {
                            self.focus_before_layer = None;
                            self.focus_new_window(&win);
                            return;
                        }
                    }
                    let saved = self.focus_before_layer.take();
                    let showing = |s: &WlSurface| {
                        s.alive()
                            && self
                                .space
                                .elements()
                                .any(|w| w.toplevel().is_some_and(|t| t.wl_surface() == s))
                    };
                    let restore = match saved {
                        Some(s) if showing(&s) => Some(s),
                        // The saved window is now on another workspace (a switch
                        // from inside the app grid): the top window of the
                        // workspace showing, on the pointer's screen first, as a
                        // workspace switch would focus. Anything else (a closed
                        // window, a layer that held the keyboard) keeps none.
                        Some(s) if self.is_stashed_surface(&s) => self.top_window_surface(),
                        _ => None,
                    };
                    self.set_window_activation(restore.as_ref());
                    keyboard.set_focus(self, restore, SERIAL_COUNTER.next_serial());
                } else {
                    self.focus_before_layer = None;
                    self.pending_map_focus = None; // the user moved on — respect it
                }
            }
        }
    }

    /// The screen a window stashed on an inactive workspace sits on, from its saved
    /// location — by its toplevel surface. `None` when it is not stashed anywhere
    /// (or its location is on no live screen).
    fn stashed_output(&self, surface: &WlSurface) -> Option<smithay::output::Output> {
        let (window, loc) = self
            .workspaces
            .iter()
            .flat_map(|ws| ws.stashed.iter())
            .find(|(w, _)| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .map(|(w, loc)| (w.clone(), *loc))?;
        // By its CENTRE, as `output_name_for_window` and the stash bookkeeping
        // decide ownership — a window straddling two screens must resolve to the
        // same one everywhere.
        let size = window.geometry().size;
        let centre = Point::<i32, Logical>::from((loc.x + size.w / 2, loc.y + size.h / 2));
        let name = self.output_name_at(centre.to_f64());
        self.space.outputs().find(|o| o.name() == name).cloned()
    }

    /// The topmost ON-DEMAND layer surface under `pos` on the Overlay or Top layer
    /// (where bars and HUDs live; windows sit above Bottom/Background), if any.
    pub(crate) fn on_demand_layer_under(&self, pos: Point<f64, Logical>) -> Option<WlSurface> {
        let output = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|geo| geo.contains(pos.to_i32_round()))
        })?;
        let local = pos - self.space.output_geometry(output)?.loc.to_f64();
        // A bar under a fullscreen window is not there to click, and one sliding
        // in or out is where it is drawn (`crate::barhide`).
        let bars_hidden = crate::barhide::hidden(self, output);
        let screen = self.space.output_geometry(output)?.size;
        let map = layer_map_for_output(output);
        let top_under = || {
            if bars_hidden >= 1.0 {
                return None;
            }
            map.layers_on(Layer::Top).rev().find(|l| {
                map.layer_geometry(l).is_some_and(|geo| {
                    let at = crate::barhide::place(l, geo, screen, bars_hidden).0;
                    Rectangle::new(at, geo.size).to_f64().contains(local)
                })
            })
        };
        let found = map
            .layer_under(Layer::Overlay, local)
            .or_else(top_under)
            .filter(|l| {
                matches!(layer_keyboard_interactivity(l), KeyboardInteractivity::OnDemand)
            })
            .map(|l| l.wl_surface().clone());
        found
    }

    /// A click on an ON-DEMAND layer hands it the keyboard — non-modally: the next
    /// window click takes it back (the window path in `input.rs` is not gated on
    /// this), and `refresh_layer_keyboard_focus` restores the window it came from
    /// when the layer unmaps. Never called while an exclusive layer owns the keyboard.
    pub(crate) fn focus_on_demand_layer(&mut self, layer: WlSurface, serial: Serial) {
        let keyboard = self.seat.get_keyboard().unwrap();
        // The window to return to is the one holding the keyboard now. A second
        // click on the layer, or a click on ANOTHER on-demand layer while this one
        // holds it, keeps the saved window — a layer is not a place to return to.
        let current = keyboard.current_focus();
        if current.as_ref().is_some_and(|s| self.is_mapped_toplevel(s)) {
            self.focus_before_on_demand = current;
        }
        self.on_demand_layer = Some(layer.clone());
        self.set_window_activation(None);
        keyboard.set_focus(self, Some(layer), serial);
    }

    /// Is `surface` the toplevel of a window mapped in the Space right now — a place
    /// keyboard focus can be handed back to?
    fn is_mapped_toplevel(&self, surface: &WlSurface) -> bool {
        surface.alive()
            && self
                .space
                .elements()
                .any(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
    }

    /// Set `xdg_toplevel.activated` on every mapped window: `true` only for the one
    /// whose surface is `active` (or none if `None`), and push the configure. Keeps
    /// activation in step with keyboard focus when it moves to/from a layer surface,
    /// matching the window-focus paths in `input.rs` / `workspace.rs`.
    pub(crate) fn set_window_activation(&mut self, active: Option<&WlSurface>) {
        for window in self.space.elements() {
            let is_active = window
                .toplevel()
                .is_some_and(|t| Some(t.wl_surface()) == active);
            window.set_activated(is_active);
            if let Some(toplevel) = window.toplevel() {
                toplevel.send_pending_configure();
            }
        }
    }
}

/// What `maybe_autofloat` read on its last run for one toplevel, and whether a
/// pointer grab made it skip the settle centre. Generic over the key so the
/// decision can be tested without a Wayland surface.
#[derive(Debug)]
struct GateMemory<K> {
    key: Option<K>,
    retry_after_grab: bool,
}

impl<K> Default for GateMemory<K> {
    fn default() -> Self {
        Self {
            key: None,
            retry_after_grab: false,
        }
    }
}

impl<K> GateMemory<K> {
    /// Whether the check should run on this commit. `same` compares the stored key
    /// with the inputs now; `make` builds a new key only when they differ.
    fn step(
        &mut self,
        same: impl FnOnce(&K) -> bool,
        make: impl FnOnce() -> K,
        grabbed: bool,
    ) -> bool {
        if !self.key.as_ref().is_some_and(same) {
            self.key = Some(make());
            self.retry_after_grab = grabbed;
            return true;
        }
        if self.retry_after_grab && !grabbed {
            self.retry_after_grab = false;
            return true;
        }
        // Inputs unchanged. A grab that starts now cannot need the settle
        // centre: that is only ever pending right after a run.
        false
    }
}

/// The inputs `maybe_autofloat` decides from: the app_id (per-app float pins),
/// the parent (a dialog), the size limits (a fixed-size window), the arrange
/// epoch (an arrange may move the window into a layout that has not placed it),
/// and whether the window has a size yet (the settle centre waits for its first
/// sized commit, which otherwise changes none of the other inputs).
#[derive(Debug)]
struct AutofloatKey {
    app_id: Option<String>,
    parent: Option<smithay::reexports::wayland_server::backend::ObjectId>,
    min_size: (i32, i32),
    max_size: (i32, i32),
    epoch: u64,
    sized: bool,
}

struct AutofloatSeen(std::cell::RefCell<GateMemory<AutofloatKey>>);

/// Whether `maybe_autofloat` needs to run for this commit of `window`. Compares in
/// place, so an unchanged commit allocates nothing.
fn autofloat_gate(window: &Window, epoch: u64, grabbed: bool) -> bool {
    let Some(toplevel) = window.toplevel() else {
        return false;
    };
    let parent = toplevel.parent().map(|p| p.id());
    // Read before with_states: Window::geometry takes the same surface lock.
    let size = window.geometry().size;
    let sized = size.w > 0 && size.h > 0;
    with_states(toplevel.wl_surface(), |states| {
        let (min_size, max_size) = {
            let mut cached = states
                .cached_state
                .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
            let c = cached.current();
            ((c.min_size.w, c.min_size.h), (c.max_size.w, c.max_size.h))
        };
        let data = states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .map(|d| d.lock().unwrap_or_else(|e| e.into_inner()));
        let app_id = data.as_ref().and_then(|g| g.app_id.as_deref());
        states
            .data_map
            .insert_if_missing(|| AutofloatSeen(std::cell::RefCell::new(GateMemory::default())));
        let Some(seen) = states.data_map.get::<AutofloatSeen>() else {
            return true;
        };
        let mut memory = seen.0.borrow_mut();
        memory.step(
            |k| {
                k.epoch == epoch
                    && k.min_size == min_size
                    && k.max_size == max_size
                    && k.app_id.as_deref() == app_id
                    && k.parent == parent
                    && k.sized == sized
            },
            || AutofloatKey {
                app_id: app_id.map(str::to_string),
                parent: parent.clone(),
                min_size,
                max_size,
                epoch,
                sized,
            },
            grabbed,
        )
    })
}

/// How a layer surface asked for the keyboard: exclusive (a modal owner), on demand
/// (keyboard on click, given back on a window click), or not at all.
fn layer_keyboard_interactivity(layer: &LayerSurface) -> KeyboardInteractivity {
    use smithay::wayland::shell::wlr_layer::LayerSurfaceCachedState;
    with_states(layer.wl_surface(), |states| {
        states
            .cached_state
            .get::<LayerSurfaceCachedState>()
            .current()
            .keyboard_interactivity
    })
}

/// Send initial configures on commit, for both toplevels and popups.
pub fn handle_commit(popups: &mut PopupManager, space: &Space<Window>, surface: &WlSurface) {
    if let Some(window) = space
        .elements()
        .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
        .cloned()
    {
        let initial_configure_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap()
                .initial_configure_sent
        });
        if !initial_configure_sent {
            window.toplevel().unwrap().send_configure();
        }
    }

    popups.commit(surface);
    if let Some(popup) = popups.find_popup(surface) {
        match popup {
            PopupKind::Xdg(ref xdg) => {
                if !xdg.is_initial_configure_sent() {
                    // Log instead of panicking: a misbehaving client must not be
                    // able to bring the whole compositor down.
                    if let Err(err) = xdg.send_configure() {
                        tracing::warn!(?err, "popup initial configure failed");
                    }
                }
            }
            PopupKind::InputMethod(ref _input_method) => {}
        }
    }
}

//
// Seat / input focus
//

impl SeatHandler for TheCore {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<TheCore> {
        &mut self.seat_state
    }

    fn cursor_image(
        &mut self,
        _seat: &Seat<Self>,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        self.cursor_status = image;
        self.screencopy_cursor_image_changed();
        // Only the udev backend draws the cursor (nested, the host compositor owns it),
        // so only it needs a frame for the new image.
        if self.udev.is_some() {
            self.queue_redraw();
        }
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client);
        // A toplevel gaining focus may need bringing into view (a Smeary lane that
        // is scrolled off screen).
        let window = focused.and_then(|s| {
            self.space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == s))
                .cloned()
        });
        if let Some(window) = window {
            self.layout_note_focus(&window);
        }
    }
}

delegate_seat!(TheCore);

/// Arrange priority for a layer surface — the order smithay's `arrange()` must
/// process surfaces in for exclusive zones to compose GNOME-like, mirroring the
/// reservation arms in smithay's zone subtraction:
///   0: reserves HEIGHT (a top/bottom bar) — claims the full edge first
///   1: reserves WIDTH (a side dock) — tucks between the horizontal bars
///   2: zone-respecting (`exclusive: 0`) — fits the remaining usable area
///   3: zone-ignoring (`exclusive: -1`, free bars / overlays) — full screen
fn layer_arrange_rank(layer: &LayerSurface) -> u8 {
    use smithay::wayland::shell::wlr_layer::{Anchor, ExclusiveZone, LayerSurfaceCachedState};
    let data = with_states(layer.wl_surface(), |states| {
        *states
            .cached_state
            .get::<LayerSurfaceCachedState>()
            .current()
    });
    match data.exclusive_zone {
        // Which dimension a surface reserves is decided by arrange()'s match arms,
        // tested in ITS order: the TOP+BOTTOM arm (reserves width) is checked before
        // the LEFT+RIGHT arm (reserves height), then single-edge anchors. The rank
        // then sorts height-reservers (0) ahead of width-reservers (1).
        ExclusiveZone::Exclusive(_) => {
            let a = data.anchor;
            if a == Anchor::all() {
                // arrange() has a zone-zeroing arm for all-edges anchors, but it is
                // unreachable — the TOP+BOTTOM arm above it matches first — so an
                // all-anchored surface really reserves width. Rank it with those.
                1
            } else if a.contains(Anchor::TOP) && a.contains(Anchor::BOTTOM) {
                1 // reserves width (a side dock spanning full height)
            } else if a.contains(Anchor::LEFT) && a.contains(Anchor::RIGHT) {
                0 // reserves height (a top/bottom bar spanning full width)
            } else if a.contains(Anchor::LEFT) || a.contains(Anchor::RIGHT) {
                1
            } else if a.contains(Anchor::TOP) || a.contains(Anchor::BOTTOM) {
                0
            } else {
                2 // exclusive without anchors reserves nothing in arrange()
            }
        }
        ExclusiveZone::Neutral => 2,
        ExclusiveZone::DontCare => 3,
    }
}

//
// Data device (clipboard / DnD plumbing)
//

impl SelectionHandler for TheCore {
    type SelectionUserData = ();
}

impl DataDeviceHandler for TheCore {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for TheCore {}
impl ServerDndGrabHandler for TheCore {}

delegate_data_device!(TheCore);

//
// Output
//

impl OutputHandler for TheCore {}
delegate_output!(TheCore);

impl smithay::wayland::fractional_scale::FractionalScaleHandler for TheCore {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        // Seed from the window or layer surface this one belongs to, by the same
        // rule the later per-window updates use. A surface without a role yet
        // gets the first screen's scale; new_popup and new_subsurface correct it.
        let scale = self.surface_scale(&surface);
        with_states(&surface, |states| {
            smithay::wayland::fractional_scale::with_fractional_scale(states, |fs| {
                fs.set_preferred_scale(scale);
            });
        });
    }
}
smithay::delegate_fractional_scale!(TheCore);

impl smithay::wayland::xdg_system_bell::XdgSystemBellHandler for TheCore {
    fn ring(&mut self, _surface: Option<WlSurface>) {
        self.ring_bell();
    }
}
smithay::delegate_xdg_system_bell!(TheCore);
smithay::delegate_viewporter!(TheCore);

#[cfg(test)]
mod tests {
    use super::{token_fits, TOKEN_MAX, TOKEN_MAX_PER_CLIENT};

    #[test]
    fn one_client_cannot_take_every_activation_token() {
        // A client at its own cap is refused even with the pool nearly empty...
        assert!(!token_fits(TOKEN_MAX_PER_CLIENT, TOKEN_MAX_PER_CLIENT));
        // ...so the pool still has room for another client (the placeholder).
        const { assert!(TOKEN_MAX_PER_CLIENT < TOKEN_MAX) };
        assert!(token_fits(TOKEN_MAX_PER_CLIENT, 0));
        // The global cap still holds.
        assert!(!token_fits(TOKEN_MAX, 0));
        assert!(token_fits(0, 0));
    }
}

#[cfg(test)]
mod autofloat_gate_tests {
    use super::GateMemory;

    #[test]
    fn runs_on_first_commit_and_on_change_only() {
        let mut m = GateMemory::<u32>::default();
        assert!(m.step(|k| *k == 1, || 1, false));
        // A video's frames: same inputs, nothing to do.
        for _ in 0..100 {
            assert!(!m.step(|k| *k == 1, || 1, false));
        }
        assert!(m.step(|k| *k == 2, || 2, false));
        assert!(!m.step(|k| *k == 2, || 2, false));
    }

    #[test]
    fn a_run_during_a_grab_retries_once_the_grab_ends() {
        let mut m = GateMemory::<u32>::default();
        assert!(m.step(|k| *k == 1, || 1, true));
        // Still grabbed: the settle centre is still held back.
        assert!(!m.step(|k| *k == 1, || 1, true));
        // First commit after the grab: run once more, then rest.
        assert!(m.step(|k| *k == 1, || 1, false));
        assert!(!m.step(|k| *k == 1, || 1, false));
    }

    #[test]
    fn a_grab_that_starts_later_does_not_reopen_the_gate() {
        let mut m = GateMemory::<u32>::default();
        assert!(m.step(|k| *k == 1, || 1, false));
        assert!(!m.step(|k| *k == 1, || 1, true));
        assert!(!m.step(|k| *k == 1, || 1, false));
    }
}
