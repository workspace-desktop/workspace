//! Protocol handler implementations and `delegate_*!` wiring.

use smithay::{
    backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state},
    delegate_compositor, delegate_data_device, delegate_dmabuf, delegate_layer_shell,
    delegate_output, delegate_seat, delegate_xdg_shell,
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
            protocol::{
                wl_buffer, wl_data_source::WlDataSource, wl_output::WlOutput, wl_seat,
                wl_surface::WlSurface,
            },
            Client, Resource,
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle, Serial, SERIAL_COUNTER},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            add_blocker, add_pre_commit_hook, get_parent, get_role, is_sync_subsurface,
            with_states, BufferAssignment, CompositorClientState, CompositorHandler,
            CompositorState, SurfaceAttributes,
        },
        dmabuf::get_dmabuf,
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
                XdgToplevelSurfaceData, XDG_TOPLEVEL_ROLE,
            },
        },
        shm::{ShmHandler, ShmState},
    },
};

use crate::grabs::{resize_grab, DragTileGrab, MoveSurfaceGrab, ResizeSurfaceGrab};
use crate::state::{ClientState, WorkspaceCore};

mod foreign;

//
// Compositor + buffers + shm
//

/// The id type keyed in [`WorkspaceCore::dead_layer_surfaces`] (a wl_surface's
/// protocol object id).
pub type SurfaceId = smithay::reexports::wayland_server::backend::ObjectId;

impl CompositorHandler for WorkspaceCore {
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
        // An app can hand over a picture before the graphics card has finished it.
        // Drawn right away, the whole screen would wait for it, half a second with
        // four browser windows on one workspace. The commit waits instead, and the
        // window keeps its last picture until then.
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            let dmabuf = with_states(surface, |states| {
                resize_grab::note_ack(states);
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                match attributes.pending().buffer.as_ref()? {
                    BufferAssignment::NewBuffer(buffer) => get_dmabuf(buffer).ok().cloned(),
                    BufferAssignment::Removed => None,
                }
            });
            let (Some(dmabuf), Some(client)) = (dmabuf, surface.client()) else {
                return;
            };
            let Ok((blocker, done)) = dmabuf.generate_blocker(calloop::Interest::READ) else {
                return; // finished already
            };
            let waits = state.loop_handle.insert_source(done, move |_, _, data| {
                let dh = data.display_handle.clone();
                let state = &mut data.state;
                state
                    .client_compositor_state(&client)
                    .blocker_cleared(state, &dh);
                Ok(())
            });
            if waits.is_ok() {
                add_blocker(surface, blocker);
            }
        });
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            state.hold_big_picture(surface);
        });
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.dead_layer_surfaces.remove(&surface.id());
        if self
            .drag_icon
            .as_ref()
            .is_some_and(|i| i.surface == *surface)
        {
            self.drag_icon = None;
            self.queue_redraw();
        }
        self.mark_inhibitors_dirty();
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        crate::pictures::cut_into_strips(surface);
        on_commit_buffer_handler::<Self>(surface);
        if self.lock.owns_surface(surface) {
            self.queue_redraw();
            return;
        }
        self.note_style_commit();
        if let Some(icon) = self.drag_icon.as_mut().filter(|i| i.surface == *surface) {
            icon.commit();
            self.queue_redraw();
        }
        // GTK changes its cursor image (arrow to hand, say) with wl_surface.offset
        // instead of a new set_cursor. The protocol moves the hotspot by that offset;
        // without it the picture sits beside the point that takes the click.
        with_states(surface, |states| {
            use smithay::input::pointer::CursorImageSurfaceData;
            if let Some(cursor) = states.data_map.get::<CursorImageSurfaceData>() {
                let delta = states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .buffer_delta
                    .take();
                if let (Some(delta), Ok(mut attrs)) = (delta, cursor.lock()) {
                    attrs.hotspot -= delta;
                }
            }
        });
        // A client cursor (an animated one, say) changed what a cursor capture
        // shows. Only checked while a screencopy is held or a capture shape is warm.
        if !self.screencopy_held.is_empty() || !self.screencopy_shapes.is_empty() {
            if let smithay::input::pointer::CursorImageStatus::Surface(cursor) = &self.cursor_status
            {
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
        // Capture pre-commit bounds before `window.on_commit()` replaces them,
        // so shrinking or detaching a subsurface still redraws every output it
        // previously touched.
        let mut prev_bbox: Option<Rectangle<i32, Logical>> = None;

        let mut opened_hidden = None;
        let mut out_of_sight = None;
        let mut new_size = false;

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
                prev_bbox = window_space_bbox(&self.space, window);
                crate::layout::chill::on_commit(window);
                let last = window.user_data().get_or_insert(LastSize::default);
                let size = window.geometry().size;
                new_size = last.0.replace(size) != size;
                // The drop's reconcile exemption ends once the client has shed the
                // pre-drop size: from here its centre is the truth again.
                if let Some(id) = crate::layout::window_state(window).map(|s| s.id) {
                    if self
                        .reconcile_exempt
                        .get(&id)
                        .is_some_and(|held| held.ends(window))
                    {
                        self.reconcile_exempt.remove(&id);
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
                forget_last_size(&stashed);
                // A STASHED window can still commit (title changes while off-screen).
                toplevel_committed = true;
                toplevel_root = Some(root.clone());
                // Its FIRST BUFFER may arrive here too — the user switched away between
                // new_toplevel and the client's first frame. The startup marker is
                // consumed all the same, so a later maximise there is the user's, not
                // the app restoring its state. The window is off-screen, so it gets the
                // keyboard when its workspace opens.
                if let Some(f) = stashed.user_data().get::<FocusOnMap>() {
                    if f.0.get()
                        && smithay::backend::renderer::utils::with_renderer_surface_state(
                            &root,
                            |s| s.buffer().is_some(),
                        )
                        .unwrap_or(false)
                    {
                        f.0.set(false);
                        crate::launchfail::window_opened(self.client_pid_of(&stashed));
                        opened_hidden = Some(stashed.clone());
                    }
                }
                out_of_sight = Some((stashed, false));
            } else if let Some(minimized) = self
                .minimized
                .iter()
                .map(|m| &m.window)
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
            {
                forget_last_size(minimized);
                // A minimised window is listed too, and can retitle itself while
                // hidden (a music player showing the next track).
                toplevel_committed = true;
                toplevel_root = Some(root.clone());
                out_of_sight = Some((minimized.clone(), true));
            }
        }

        if let Some((window, minimized)) = out_of_sight {
            self.committed_out_of_sight(&window, opened_hidden.is_some(), minimized);
            if let Some(toplevel) = window.toplevel().filter(|_| !minimized) {
                self.copy_out_of_sight(toplevel.wl_surface(), surface);
            }
        }
        if let Some(window) = &newly_mapped {
            self.tie_dialog(window);
        }
        if let Some(window) = opened_hidden {
            self.comes_first(&window);
            self.tie_dialog(&window);
            // Outside the commit dispatch, like the focus below.
            self.loop_handle.insert_idle(move |data| {
                data.state.dialog_joins_parent(&window);
                data.state.focus_new_window(&window);
            });
        }
        // Another window can be under a pointer that does not move now.
        if new_size {
            self.snap_refresh_pointer_soon();
        }

        handle_commit(&mut self.popups, &self.space, surface);
        let finished = resize_grab::handle_commit(&mut self.space, surface);
        // A Chill snap resized from an inner edge follows the window.
        self.snap_follow_resize(surface, finished.is_some());
        if let Some((resized, before)) = finished {
            // The last commit of a user resize: Chill centres the group again
            // around the new size, once. Outside the commit dispatch, like the focus
            // below: moving windows refreshes the pointer focus, which sends
            // enter and leave to other clients.
            self.queue_make_room(&resized, crate::layout::Settled::Resized(before));
        }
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
        let mut geometry_changed = newly_mapped.is_some();
        if toplevel_committed {
            if let Some(change) = toplevel_root
                .as_ref()
                .and_then(|root| self.toplevel_snapshot_change(root))
            {
                if change != crate::windows::WindowsChange::Focus {
                    geometry_changed = true;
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
            crate::launchfail::window_opened(self.client_pid_of(&win));
            if let Some(f) = win.user_data().get::<FocusOnMap>() {
                f.0.set(false); // one shot — later commits are ordinary
            }
            // A "New window" placeholder may be waiting for exactly this window,
            // or a rio sweep for this placeholder. Outside the commit dispatch,
            // like the focus below: the swap sends configures and a close to
            // other clients.
            if !self.placeholders.is_empty()
                || !self.rio.pending_sweeps.is_empty()
                || self.snap.has_pending_placeholder()
                || self.has_pending_taken()
            {
                let handle = self.loop_handle.clone();
                let w = win.clone();
                handle.insert_idle(move |data| {
                    data.state.try_place_swept(&w);
                    data.state.try_place_snap_placeholder(&w);
                    data.state.try_place_taken(&w);
                    data.state.try_replace_placeholder(&w);
                });
            }
            if self.overview_showing() || self.focused_layer.as_ref().is_some_and(|l| l.alive()) {
                // A window mapping BEHIND the overview/app-grid — or while a
                // keyboard-interactive LAYER (the launcher) holds focus — must
                // not steal the keyboard. It gets focused when the overview
                // closes (set_overview drains this) or when the layer goes
                // away (refresh_layer_keyboard_focus drains it).
                self.pending_map_focus = Some(win.clone());
                self.pending_forward = None;
                self.loop_handle
                    .insert_idle(move |data| data.state.dialog_joins_parent(&win));
            } else {
                // Focus OUTSIDE the commit dispatch: set_focus fans out enter/
                // leave + configures to arbitrary clients, and doing that from
                // inside a client's commit handler is the same re-entrancy
                // family as the historical pointer-grab freeze. An idle runs
                // on the next loop turn with no dispatch on the stack.
                let handle = self.loop_handle.clone();
                handle.insert_idle(move |data| {
                    data.state.dialog_joins_parent(&win);
                    data.state.focus_new_window(&win);
                });
            }
        }

        // A client committed new content => damage to paint. Route single-screen
        // commits to the affected output(s) so idle monitors skip compositing,
        // and skip redraws for offscreen stashed or minimized windows while the
        // overview and workspace slide are closed.
        if geometry_changed {
            self.reveal.windows_changed = true;
            self.queue_redraw();
        } else {
            self.queue_redraw_for_commit(surface, prev_bbox);
        }
    }
}

fn window_space_bbox(
    space: &smithay::desktop::Space<Window>,
    window: &Window,
) -> Option<Rectangle<i32, Logical>> {
    let actual = space.element_geometry(window)?;
    let mut bbox = window.bbox_with_popups();
    bbox.loc += actual.loc - window.geometry().loc;
    Some(bbox)
}

fn outputs_overlapping_window_bounds<'a>(
    outputs: impl IntoIterator<Item = (&'a str, Rectangle<i32, Logical>)>,
    current: Rectangle<i32, Logical>,
    previous: Option<Rectangle<i32, Logical>>,
    gliding: Option<Rectangle<i32, Logical>>,
) -> Vec<String> {
    outputs
        .into_iter()
        .filter(|(_, geo)| {
            geo.overlaps(current)
                || previous.is_some_and(|prev| geo.overlaps(prev))
                || gliding.is_some_and(|glide| geo.overlaps(glide))
        })
        .map(|(name, _)| name.to_string())
        .collect()
}

/// The screens to repaint for a window's commit while the overview is open.
/// `owners` are the screens whose overview draws the window (its home screen
/// for a window on the current workspace, the screens whose strip shows it for
/// a window of another workspace), or `None` when the commit is not a window's.
/// `None` back means every screen: the picture moves by itself (a stage motion,
/// a glide, a drag) or the surface could be anywhere. An empty list means no
/// screen draws it.
fn overview_commit_targets(moving: bool, owners: Option<Vec<String>>) -> Option<Vec<String>> {
    if moving {
        return None;
    }
    owners
}

impl WorkspaceCore {
    /// [`overview_commit_targets`] for `surface`'s commit: which screens show
    /// the window it belongs to while the overview is open.
    fn overview_commit_outputs(&self, surface: &WlSurface) -> Option<Vec<String>> {
        let moving = self.overview_moving()
            || self.overview_spread_gliding()
            || self.overview.drag.as_ref().is_some_and(|d| d.started);
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let is_root = |w: &Window| w.toplevel().is_some_and(|t| t.wl_surface() == &root);
        let owners = if let Some(window) = self.space.elements().find(|w| is_root(w)) {
            Some(vec![self.output_name_for_window(window)])
        } else if let Some((window, loc)) = self
            .workspaces
            .iter()
            .flat_map(|ws| ws.stashed.iter())
            .find(|(w, _)| is_root(w))
        {
            Some(
                self.space
                    .outputs()
                    .map(|o| o.name())
                    .filter(|name| self.stash_belongs_to(window, *loc, name))
                    .collect(),
            )
        } else {
            None
        };
        overview_commit_targets(moving, owners)
    }

    /// Queue a redraw narrowed to the output(s) touched by `surface`'s commit.
    /// Falls back to a global redraw when the surface spans unknown outputs or
    /// a multi-output transition is active.
    fn queue_redraw_for_commit(
        &mut self,
        surface: &WlSurface,
        prev_bbox: Option<Rectangle<i32, Logical>>,
    ) {
        if self.locked() || self.idle.blanked() {
            return;
        }
        if self.dirty_all
            || self.ws_slide.is_some()
            || self.modal.as_ref().is_some_and(|m| m == surface)
        {
            self.queue_redraw();
            return;
        }
        if self.overview_render_active() {
            match self.overview_commit_outputs(surface) {
                Some(names) => self.queue_redraw_output_names(names),
                None => self.queue_redraw(),
            }
            return;
        }

        // Cursor surface commits only affect the output(s) near the pointer.
        if let smithay::input::pointer::CursorImageStatus::Surface(cs) = &self.cursor_status {
            if cs == surface {
                if let Some(pointer) = self.seat.get_pointer() {
                    let loc = pointer.current_location();
                    self.queue_redraw_cursor_move(loc, loc);
                    return;
                }
            }
        }

        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }

        // Mapped toplevel window: redraw only the outputs overlapping its
        // current bounds, pre-commit bounds, or active glide rectangle.
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
            .cloned();
        if let Some(window) = window {
            if let (Some(actual), Some(bbox)) = (
                self.space.element_geometry(&window),
                window_space_bbox(&self.space, &window),
            ) {
                let now = std::time::Instant::now();
                let gliding = crate::layout::window_state(&window)
                    .map(|s| self.polish.peek_rect(s.id, actual, now));
                let out_rects: Vec<(String, Rectangle<i32, Logical>)> = self
                    .space
                    .outputs()
                    .filter_map(|o| self.space.output_geometry(o).map(|g| (o.name(), g)))
                    .collect();
                let hit = outputs_overlapping_window_bounds(
                    out_rects.iter().map(|(n, g)| (n.as_str(), *g)),
                    bbox,
                    prev_bbox,
                    gliding,
                );
                if !hit.is_empty() {
                    self.queue_redraw_output_names(hit);
                    return;
                }
            }
            self.queue_redraw();
            return;
        }

        // Layer surface (bar, wallpaper, toast): redraw only its own output.
        // Skip bars that are out of sight and not drawn in the scene. A commit
        // that moves a layer or the work area has queued its own redraw by now.
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            let bars_hidden = crate::barhide::hidden(self, &output);
            let suppressed = layer_map_for_output(&output)
                .layer_for_surface(&root, WindowSurfaceType::ALL)
                .map(|l| crate::barhide::out_of_sight(self, l, bars_hidden));
            if let Some(skip) = suppressed {
                if !skip {
                    self.queue_redraw_output(&output);
                }
                return;
            }
        }

        // Offscreen stashed or minimized toplevels draw nothing while overview
        // and workspace slide are closed, so skip waking any CRTC.
        let hidden_toplevel = self
            .minimized
            .iter()
            .any(|m| m.window.toplevel().is_some_and(|t| t.wl_surface() == &root))
            || self.workspaces.iter().any(|ws| {
                ws.stashed
                    .iter()
                    .any(|(w, _)| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
            });
        if hidden_toplevel {
            return;
        }

        self.queue_redraw();
    }
}

impl BufferHandler for WorkspaceCore {
    fn buffer_destroyed(&mut self, buffer: &wl_buffer::WlBuffer) {
        self.screencopy_buffer_destroyed(buffer);
    }
}

impl ShmHandler for WorkspaceCore {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl smithay::wayland::dmabuf::DmabufHandler for WorkspaceCore {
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
            Some(b) => b
                .borrow_mut()
                .renderer()
                .import_dmabuf(&dmabuf, None)
                .is_ok(),
            None => false,
        };
        if importable {
            let _ = notifier.successful::<WorkspaceCore>();
        } else {
            notifier.failed();
        }
    }
}

delegate_compositor!(WorkspaceCore);
crate::delegate_guarded_shm!(WorkspaceCore);
delegate_dmabuf!(WorkspaceCore);

//
// Xdg shell (application windows)
//

/// Per-window marker: focus this window when its FIRST buffer maps (GNOME's
/// new-window-takes-focus). Consumed (set false) by the commit handler.
pub struct FocusOnMap(pub std::cell::Cell<bool>);

impl XdgShellHandler for WorkspaceCore {
    fn title_changed(&mut self, _: ToplevelSurface) {
        self.live.metadata_changed();
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.note_agent_window(&surface);
        self.live.metadata_changed();
    }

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
        // not overlap the bar. The Floating layout's `map_new` reproduces exactly
        // the old direct bounds + map_element.
        let geo = self.non_exclusive_geometry();
        // Mint the stable WinId + per-window state on the toplevel surface's
        // UserDataMap (same with_states/RefCell mechanism as resize_grab.rs).
        let id = self.win_ids.mint();
        crate::layout::init_window_state(&window, id);
        tracing::info!(
            at = ?geo.loc,
            size = ?geo.size,
            win = id,
            "placing window in the non-exclusive zone"
        );
        // The placeholder the snap assist's search tile opened goes to that
        // tile's screen; every other window to the usual new-window screen.
        let chosen = self
            .snap_placeholder_output(&window)
            .or_else(|| self.taken_window_output(&window));
        let (out, at) = match chosen {
            Some(name) => self.layout_target_named(name),
            None => self.new_window_layout_target(&window),
        };
        self.with_layout_in(&out, at, |layout, space, area| {
            layout.map_new(space, area, window)
        });
        self.keep_tile_in_hand();
        let animate = self.window_animations();
        self.polish.note_opened(id, animate);
        // The neighbours a tiled map just reflowed glide to their new tiles.
        self.note_windows_placed();
        self.refresh_windows_snapshot(); // a window appeared (Windows1)
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        // The list of windows says whose dialog it is, and the client may never commit again.
        self.note_windows_change(crate::windows::WindowsChange::Metadata);
        // A client names a dialog's parent after creating the toplevel, so
        // `new_toplevel` placed the window before the parent was known. Until its
        // first buffer nobody has seen it: move it to its parent's screen then.
        // A parent set later leaves the window where it is.
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            return;
        };
        let unseen = window
            .user_data()
            .get::<FocusOnMap>()
            .is_some_and(|f| f.0.get());
        if unseen {
            self.join_parent_screen(&window);
        }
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
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            // Not in the Space: on an inactive workspace (stashed), or already
            // minimised. A stashed window's request is honoured in place.
            if let Some((w, _)) = self.stashed_entry(surface.wl_surface()) {
                self.minimize_stashed(&w);
            }
            return;
        };
        self.minimize_window(&window);
    }
    fn popup_destroyed(&mut self, _surface: PopupSurface) {
        self.reveal.popups_changed = true;
        self.reveal.input_changed = true;
        // The last menu of a grab going away ends the grab; the keyboard goes back
        // to where it was before the menu opened, not to the menu's root.
        self.popup_closed();
    }
    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.forget_agent_window(&surface);
        self.dialogs_lose_parent(&surface);
        // Whatever is kept by window ID goes, above all the workspace a fullscreen
        // window pins. Asked from the surface: a client can destroy the wl_surface
        // before its xdg_toplevel, and by then the space has dropped the window.
        if let Some(st) = crate::layout::surface_state(surface.wl_surface()) {
            self.unpark_origin(st.id);
            self.fullscreen_origins.remove(&st.id);
            self.home_spots.remove(&st.id);
            self.maximize_homes.remove(&st.id);
            self.note_window_removed(st.id);
            self.reconcile_exempt.remove(&st.id);
        }
        // A minimised window that closes must not stay restorable as a ghost.
        self.minimized.retain(|m| {
            m.window
                .toplevel()
                .is_some_and(|t| t.wl_surface() != surface.wl_surface())
        });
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
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            // Stashed on an inactive workspace (or not mapped yet): fullscreen
            // in place — state + the size of the screen it is stashed ON (not
            // the first output's: a window parked on a portrait side screen was
            // configured to the primary's size) — without yanking the user
            // there. It shows fullscreen when its workspace is next activated.
            let screen = self
                .stashed_output(surface.wl_surface())
                .or_else(|| self.space.outputs().next().cloned())
                .and_then(|o| self.space.output_geometry(&o));
            // As for maximise: remember the parked geometry for the return leg.
            if let Some((w, loc)) = self.stashed_entry(surface.wl_surface()) {
                // Full screen in the compositor's own mode already: the app takes
                // over with real fullscreen, in the home it has.
                crate::compositor_fullscreen::hand_over_to_real_fullscreen(&w);
                self.remember_fullscreen_placement(&w, loc);
                // In the corner of that screen, as an open one, which says whose it is.
                if let Some(screen) = screen {
                    self.move_stashed(&w, screen.loc);
                }
            }
            surface.with_pending_state(|st| {
                st.states.set(XdgState::Fullscreen);
                if let Some(screen) = screen {
                    st.size = Some(screen.size);
                }
            });
            surface.send_configure();
            return;
        };
        // Full screen in the compositor's own mode: the app takes over with real
        // fullscreen in place. Its remembered placement and its home stay; no
        // second home.
        let handed_over = crate::compositor_fullscreen::hand_over_to_real_fullscreen(&window);
        let loc = self.space.element_location(&window).unwrap_or_default();
        self.remember_fullscreen_placement(&window, loc);

        // The screen it is ON, by its centre (`home_output_for`) — resolved ONCE,
        // before the move below remaps the window with its old size. With no
        // output at all: fullscreen in place, at its own size.
        let home = self.home_output_for(&window);
        let out_geo = home
            .as_ref()
            .and_then(|o| self.space.output_geometry(o))
            .unwrap_or_else(|| Rectangle::new(loc, window.geometry().size));

        // Even a lone window can get its own workspace.
        let own_workspace = crate::workspace::fullscreen_gets_own_workspace(
            crate::state::layout_config().fullscreen_own_workspace,
            self.screen_has_workspaces(&window),
        );
        // Activating a new workspace arranges it immediately. Set fullscreen
        // first so screenfit leaves the window at the output origin even when
        // it was maximised with an edge margin, and defer the configure until
        // after the move or arrange so tiled-state shedding coalesces into one.
        let before_serial = crate::compositor_fullscreen::last_sent_configure_serial(&surface);
        resize_grab::cancel(&window);
        let unchanged_fullscreen = surface.with_pending_state(|st| {
            let unchanged = st.states.contains(XdgState::Fullscreen)
                && !st.states.contains(XdgState::Resizing)
                && st.size == Some(out_geo.size);
            st.states.set(XdgState::Fullscreen);
            // A resize of this window ends on its next motion (see below); the
            // fullscreen configure does not tell the client it is still resizing.
            st.states.unset(XdgState::Resizing);
            st.size = Some(out_geo.size);
            unchanged
        });
        let on_own_home = self.workspaces[self.active_workspace].fullscreen_home
            && crate::layout::window_state(&window)
                .is_some_and(|st| self.fullscreen_origins.contains_key(&st.id));
        let would_move = home.is_some() && !handed_over && own_workspace && !on_own_home;
        if unchanged_fullscreen && !handed_over && !would_move && loc == out_geo.loc {
            surface.send_configure();
            return;
        }
        // A move, tile drag or resize of THIS window ends on its next motion now
        // that the window is fullscreen (see the grabs), so it stays on the output
        // origin. A drag of another window keeps going.
        let moved = match &home {
            Some(_) if handed_over => false,
            Some(home) if own_workspace => self.fullscreen_to_new_workspace(&window, home, out_geo),
            Some(_) => false,
            None => {
                tracing::warn!("fullscreen: no output to build a home on; staying in place");
                false
            }
        };
        // Pin it to the output origin so the fullscreen buffer covers the
        // output (its stash location already is the origin when it moved).
        if !moved {
            self.pin_fullscreen_in_place(&window, home.as_ref(), out_geo);
        }
        if crate::compositor_fullscreen::last_sent_configure_serial(&surface) == before_serial {
            surface.send_configure();
        } else {
            surface.send_pending_configure();
        }
        if !moved {
            if let Some(output) = home.as_ref() {
                self.queue_redraw_output(output);
            } else {
                self.queue_redraw();
            }
            self.refresh_windows_snapshot();
        }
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
        // Full screen in the compositor's own mode wears the maximised state already;
        // the app cannot change it from inside (as on macOS).
        if crate::compositor_fullscreen::surface_is_on(surface.wl_surface()) {
            return;
        }
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            // Stashed on an inactive workspace: record the state in place and let it
            // take effect when that workspace is next activated, rather than yanking
            // the user across (mirrors fullscreen_request). Sized for the work area
            // of the screen it is stashed on, not the primary's.
            let area = match self.stashed_output(surface.wl_surface()) {
                Some(out) => self.maximize_area_for(&out.name()),
                None => crate::state::maximize_area(self.non_exclusive_geometry()),
            };
            // Remember where it was parked, as the mapped branch does below: a genuine
            // unmaximise later needs a size to give back.
            if let Some((w, loc)) = self.stashed_entry(surface.wl_surface()) {
                // A maximised window is not snapped; this configure clears the
                // snap's tiled states.
                self.snap_forget(&w);
                self.remember_maximize_placement(&w, loc);
                crate::layout::set_prefullscreen_geometry(&w, area);
                self.move_stashed(&w, area.loc);
            }
            surface.with_pending_state(|st| {
                st.states.set(XdgState::Maximized);
                st.size = Some(area.size);
            });
            surface.send_configure();
            return;
        };
        // A maximised window is no longer its snap rectangle, even when maximise
        // keeps its origin: drop the record and close the assist it owns.
        self.snap_forget(&window);
        let loc = self.space.element_location(&window).unwrap_or_default();
        self.remember_maximize_placement(&window, loc);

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
        // A finished resize no longer moves it: it fills the screen now.
        resize_grab::cancel(&window);
        // The work area of the screen it is ON — maximise fills the screen minus the
        // bar; the home workspace (if any) was built on that same screen. With
        // `layout.maximizeGap` on it keeps the screen edge margin.
        let area = self.maximize_area_for(&home_name);
        crate::layout::set_prefullscreen_geometry(&window, area);
        surface.with_pending_state(|st| {
            st.states.set(XdgState::Maximized);
            st.size = Some(area.size);
        });
        // Activation arranges and configures the destination. Give it the
        // final state and location before that pass, as fullscreen does.
        if let (true, Some(home)) = (own_workspace, &home) {
            let before = crate::compositor_fullscreen::last_sent_configure_serial(&surface);
            if self.fullscreen_to_new_workspace(&window, home, area) {
                if let Some(st) = crate::layout::window_state(&window) {
                    self.maximize_homes.insert(st.id);
                }
                if crate::compositor_fullscreen::last_sent_configure_serial(&surface) == before {
                    surface.send_configure();
                } else {
                    surface.send_pending_configure();
                }
                return;
            }
        }
        surface.send_configure();
        if self.space.elements().any(|w| w == &window) {
            self.space.map_element(window.clone(), area.loc, false);
        }
        self.arrange_all();
        self.keep_behind_focused(&window);
        self.queue_redraw();
        self.refresh_windows_snapshot();
    }

    /// Restore a maximised window: back to its remembered geometry, and back to the
    /// workspace it came from if maximising gave it one of its own (which then
    /// collapses, exactly as an unfullscreen does).
    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        // See maximize_request: a double-click on the title bar does not end full
        // screen; the shortcut or the window menu does.
        if crate::compositor_fullscreen::surface_is_on(surface.wl_surface()) {
            return;
        }
        let window = self
            .window_for_surface(surface.wl_surface())
            .or_else(|| self.stashed_entry(surface.wl_surface()).map(|(w, _)| w));
        let prev = window
            .as_ref()
            .and_then(crate::layout::premaximize_geometry);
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
            // arrange that follows.
            st.size = prev.map(|r| r.size);
            st.states.contains(XdgState::Fullscreen)
        });
        surface.send_configure();
        if let Some(window) = window {
            crate::layout::set_premaximize_geometry(&window, None);
            self.forget_maximise(&window);
            // No-op unless maximising actually moved it. A window still fullscreen
            // keeps the home, which from here on is fullscreen's.
            if let Some(st) = crate::layout::window_state(&window) {
                self.maximize_homes.remove(&st.id);
            }
            // Its old screen may be gone.
            let prev = prev.map(|r| self.place_in_view(&window, r));
            if crate::workspace::unmaximize_leaves_home(still_fullscreen)
                && self.return_from_fullscreen_workspace_with(&window, prev.map(|r| (r, None)))
            {
                return;
            }
            if let Some(prev) = prev {
                crate::layout::set_prefullscreen_geometry(&window, prev);
                if self.space.elements().any(|w| w == &window) {
                    self.space.map_element(window.clone(), prev.loc, false);
                } else if !still_fullscreen {
                    self.move_stashed(&window, prev.loc);
                }
                if !still_fullscreen {
                    self.hold_on_screen(&window, prev.size);
                }
            }
            self.arrange_all();
            self.keep_behind_focused(&window);
        }
        self.queue_redraw();
        self.refresh_windows_snapshot();
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        let window = self
            .window_for_surface(surface.wl_surface())
            .or_else(|| self.stashed_entry(surface.wl_surface()).map(|(w, _)| w));
        let fullscreen = surface.with_pending_state(|st| st.states.contains(XdgState::Fullscreen));
        // Full screen in the compositor's own mode is not the app's to end: it was
        // never told it is fullscreen, and an unset_fullscreen from it (a stale F11
        // toggle) would shrink the window while the mode holds the screen.
        if !fullscreen
            && window
                .as_ref()
                .is_some_and(crate::compositor_fullscreen::is_on)
        {
            return;
        }
        let prev = window.as_ref().and_then(crate::layout::take_prefullscreen);
        if prev.is_none() && !fullscreen {
            return;
        }
        let before_serial = crate::compositor_fullscreen::last_sent_configure_serial(&surface);
        let still_maximized = surface.with_pending_state(|st| {
            st.states.unset(XdgState::Fullscreen);
            st.size = prev.as_ref().map(|p| p.rect.size); // none recorded: the client chooses
            st.states.contains(XdgState::Maximized)
        });
        if let Some(window) = window {
            self.finish_unfullscreen(&window, prev, still_maximized);
            if crate::compositor_fullscreen::last_sent_configure_serial(&surface) == before_serial {
                surface.send_configure();
            } else {
                surface.send_pending_configure();
            }
        } else {
            surface.send_configure();
            // The bars come back now, not at the client's next commit (`crate::barhide`).
            crate::barhide::note_change(self);
            self.queue_redraw();
            self.refresh_windows_snapshot();
        }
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
            let Some(window) = self.window_for_surface(wl_surface) else {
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
            let Some(window) = self.window_for_surface(wl_surface) else {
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
            // A fullscreen window keeps the size of its screen.
            if crate::layout::is_fullscreen(&window) {
                return;
            }
            let Some(initial_window_location) = self.space.element_location(&window) else {
                return;
            };
            self.cancel_pending_centre(&window);
            // The user sizes it now: it stays when its old screen returns.
            self.forget_away(&window);
            // A fresh resize supersedes a drop's reconcile exemption, as a drag does.
            if let Some(id) = crate::layout::window_state(&window).map(|s| s.id) {
                self.reconcile_exempt.remove(&id);
            }
            self.snap_resize_start(
                &window,
                crate::snap::Edges::from(resize_grab::ResizeEdge::from(edges)),
            );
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

        if self.locked() {
            return;
        }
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
        let serial_is_recent_input =
            self.recent_inputs
                .permits_grab(serial.into(), &client.id(), std::time::Instant::now());
        let client_holds_live_grab = self.popup_grab.as_ref().is_some_and(|g| {
            !g.has_ended()
                && g.current_grab()
                    .and_then(|s| s.client())
                    .is_some_and(|c| c.id() == client.id())
        });
        if !crate::inputserial::popup_grab_allowed(serial_is_recent_input, client_holds_live_grab) {
            tracing::debug!(
                serial = u32::from(serial),
                "popup grab refused: serial names no recent input to this client"
            );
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
        // A menu replacing or nested in a live one keeps the first menu's record of
        // where the keyboard was (see `note_popup_opened`).
        let chain_live = self.popup_grab.as_ref().is_some_and(|g| !g.has_ended());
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

        let root_weak = root.downgrade();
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
        // A menu may take over only a click's grab or another menu's. Replacing a
        // running move or resize would end it and let a client restart the
        // make-room work over and over without any input.
        let prev = grab.previous_serial().unwrap_or_else(|| grab.serial());
        let ptr_ok = pointer.as_ref().is_none_or(|p| {
            !p.is_grabbed()
                || p.with_grab(|s, g| {
                    (s == serial || s == prev)
                        && (g.is::<smithay::input::pointer::ClickGrab<WorkspaceCore>>()
                            || g.is::<PopupPointerGrab<WorkspaceCore>>())
                })
                .unwrap_or(false)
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

        self.note_popup_opened(root_weak, chain_live);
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

delegate_xdg_shell!(WorkspaceCore);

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

impl smithay::wayland::xdg_activation::XdgActivationHandler for WorkspaceCore {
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
        self.xdg_activation_state
            .retain_tokens(|_, data| data.timestamp.elapsed() < TOKEN_TTL);
        let held_by_client = self
            .xdg_activation_state
            .tokens()
            .filter(|(_, d)| d.client_id == data.client_id)
            .count();
        token_fits(self.xdg_activation_state.tokens().count(), held_by_client)
    }

    /// A client presented a token on one of its surfaces. A token that a "New window"
    /// placeholder launched an app with gives that surface's window the placeholder's
    /// place. Any other token brings the window forward if the user asked for it, see
    /// [`WorkspaceCore::window_asked_for`].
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
            if let Some(asked) = self.window_asked_for(&token_data, &surface) {
                self.pending_forward = Some(asked);
                self.bring_waiting_forward();
            }
            return;
        }
        // Already mapped (the token arrived after the first buffer): replace now,
        // outside this dispatch.
        if let Some(window) = self.window_for_surface(&surface) {
            let handle = self.loop_handle.clone();
            handle.insert_idle(move |data| data.state.try_replace_placeholder(&window));
        }
    }
}
smithay::delegate_xdg_activation!(WorkspaceCore);

impl WorkspaceCore {
    /// Moves `window`, which nobody has seen yet, to the screen of its parent.
    pub(crate) fn join_parent_screen(&mut self, window: &Window) {
        let Some(target) = self.parent_screen(window) else {
            return;
        };
        if self.layout_output_for_window(window) == target
            || !self.space.elements().any(|w| w == window)
        {
            return;
        }
        tracing::debug!(output = %target, "new dialog: moved to its parent's screen");
        let names: Vec<String> = self.layout_outputs().iter().map(|o| o.name()).collect();
        for name in &names {
            self.with_layout_on(name, |layout, _space, _area| layout.forget(window));
        }
        let (out, at) = self.layout_target_named(target);
        self.with_layout_in(&out, at, |layout, space, area| {
            layout.map_new(space, area, window.clone())
        });
        self.arrange_all();
    }

    /// The id of the window `surface` belongs to, if the user asked for it, and until
    /// when it may come forward.
    ///
    /// They did if the app that made the token got the latest click or key press, a
    /// moment ago: an app shows a window it already has ("Preferences" a second time),
    /// or hands its token to another (a link that opens in the browser). The serial in
    /// the token counts for nothing, because an app can write any number there.
    ///
    /// Many programs pass no token on, and the other app then asks for itself (a button
    /// that opens a log in the editor). That is taken as the answer to a click or Enter
    /// of the last moments, once, and not in front of a fullscreen window. A new window
    /// may do more: it always gets the focus. Once the user types or presses something else,
    /// only the app that got it may bring a window forward.
    fn window_asked_for(
        &mut self,
        token: &smithay::wayland::xdg_activation::XdgActivationTokenData,
        surface: &WlSurface,
    ) -> Option<(u32, std::time::Instant)> {
        let now = std::time::Instant::now();
        if self.locked() {
            return None;
        }
        // A window that is being dragged stays in the user's hand.
        let pointer = self.seat.get_pointer()?;
        if Self::button_grab(&pointer) == crate::inputserial::ButtonGrab::Other {
            return None;
        }
        let id = crate::layout::surface_state(surface)?.id as u32;
        let (window, _) = self.window_by_id(id)?;
        // An open menu counts as its window.
        let front = self
            .focused_window_id()
            .and_then(|id| self.window_by_id(id as u32))
            .map(|(front, _)| front);
        if front.as_ref() == Some(&window) {
            return None;
        }
        // All X11 apps are one client here, so the press may have gone to another of
        // them. A game must not lose the screen to a launcher's pop-up.
        let other_x11 = front.as_ref().is_some_and(|f| {
            f.toplevel()
                .is_some_and(|t| t.wl_surface().id().same_client_as(&surface.id()))
                && crate::layout::app_id_of(f) != crate::layout::app_id_of(&window)
        }) && self.is_x11_bridge(surface);
        let owner = token.client_id.as_ref().filter(|_| !other_x11);
        let until = owner
            .and_then(|c| self.recent_inputs.owner_until(c, now))
            .map(|end| end.min(now + crate::inputserial::CLICK_ANSWER))
            .or_else(|| {
                self.recent_inputs
                    .answer_until(now)
                    .filter(|_| !front.as_ref().is_some_and(crate::layout::is_fullscreen))
            })?;
        self.recent_inputs.answered();
        Some((id, until))
    }

    /// Does this client call itself what the bridge for X11 apps is called? Any program can. That
    /// is enough here, where it only costs the program that says so, and it also finds a bridge
    /// that somebody installed elsewhere. For more, see [`ClientState::x11_bridge`].
    fn is_x11_bridge(&self, surface: &WlSurface) -> bool {
        self.display_handle
            .get_client(surface.id())
            .ok()
            .and_then(|c| c.get_credentials(&self.display_handle).ok())
            .is_some_and(|c| crate::authz::named_like_x11_bridge(c.pid as u32))
    }
}

/// Only allow a move/resize grab if the client has a current pointer grab from a
/// matching click (mirrors smallvil).
fn check_grab(
    seat: &Seat<WorkspaceCore>,
    surface: &WlSurface,
    serial: Serial,
) -> Option<PointerGrabStartData<WorkspaceCore>> {
    let pointer = seat.get_pointer()?;
    // Only the click's own grab may become a move or resize. The click's serial
    // stays valid while a move or resize grab holds it, so without this a client
    // could replace the grab over and over, across all its windows, and every
    // replaced grab would leave work for Chill. A menu's grab is refused too: it
    // keeps the serial of the click that opened the menu, with no button held
    // and a start position of (0, 0).
    let from_click = pointer
        .with_grab(|s, g| {
            s == serial && g.is::<smithay::input::pointer::ClickGrab<WorkspaceCore>>()
        })
        .unwrap_or(false);
    if !from_click {
        return None;
    }
    let start_data = pointer.grab_start_data()?;
    let (focus, _) = start_data.focus.as_ref()?;
    if !focus.id().same_client_as(&surface.id()) {
        return None;
    }
    Some(start_data)
}

/// Logical-pixel gap kept between a layer-rooted popup (bar menus, quick
/// settings, notification center) and every edge of its output. Matches the
/// 12 px outer margin used by floating bars and notification toasts, and maps
/// to whole physical pixels at 100%, 125%, 150%, and 200% scale.
const LAYER_POPUP_EDGE_GAP: i32 = 12;

/// Shrink `rect` inward by `gap` on all four sides, keeping at least a 1x1
/// target when the output is small.
fn inset_popup_bounds(rect: Rectangle<i32, Logical>, gap: i32) -> Rectangle<i32, Logical> {
    let gap = gap.max(0);
    let gx = gap.min(rect.size.w.saturating_sub(1).max(0) / 2);
    let gy = gap.min(rect.size.h.saturating_sub(1).max(0) / 2);
    Rectangle::new(
        (rect.loc.x.saturating_add(gx), rect.loc.y.saturating_add(gy)).into(),
        (rect.size.w - 2 * gx, rect.size.h - 2 * gy).into(),
    )
}

/// Resolve the constraining bounds for a layer-rooted popup in global logical
/// coordinates. Background and Bottom layer popups (desktop icons, stacks,
/// wallpaper menus) stay inside the output's non-exclusive zone so bars and
/// docks never cover them. Top and Overlay popups (bars, docks, quick
/// settings) keep the full output. Falls back to `output_geo` if `zone` is
/// empty, smaller than the work-area floor, or outside the output (such as a
/// hostile exclusive zone).
fn layer_popup_bounds(
    output_geo: Rectangle<i32, Logical>,
    layer: Layer,
    zone: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    if !matches!(layer, Layer::Background | Layer::Bottom) {
        return output_geo;
    }
    const MIN_W: i32 = 320;
    const MIN_H: i32 = 200;
    let min_w = MIN_W.min(output_geo.size.w);
    let min_h = MIN_H.min(output_geo.size.h);
    let valid = zone.size.w > 0
        && zone.size.h > 0
        && zone.size.w >= min_w
        && zone.size.h >= min_h
        && zone.loc.x >= 0
        && zone.loc.y >= 0
        && zone
            .loc
            .x
            .checked_add(zone.size.w)
            .is_some_and(|r| r <= output_geo.size.w)
        && zone
            .loc
            .y
            .checked_add(zone.size.h)
            .is_some_and(|b| b <= output_geo.size.h);
    if valid {
        Rectangle::new(output_geo.loc + zone.loc, zone.size)
    } else {
        output_geo
    }
}

/// Place a popup inside `bounds`, expressed relative to `origin`
/// (`root_loc + toplevel_coords`), returning `(placed, effective_target)`.
///
/// Layer-rooted popups try `bounds` inset by 12 px first so menus sit off every
/// edge. Smithay applies flip, slide, and resize independently on X and Y, so
/// each axis picks inset or full `bounds` on its own: an axis falls back to
/// full `bounds` if the inset result reaches outside `bounds` on that axis, or
/// if full `bounds` flips on that axis while the inset does not (which would
/// otherwise drop the flip and slide over the anchor or shrink the popup). A popup
/// placed exactly at the left edge stays there: the Start menu of a taskbar.
fn place_popup_geometry(
    positioner: PositionerState,
    bounds: Rectangle<i32, Logical>,
    origin: Point<i32, Logical>,
    on_layer: bool,
) -> (Rectangle<i32, Logical>, Rectangle<i32, Logical>) {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_positioner::ConstraintAdjustment;

    let mut full = bounds;
    full.loc -= origin;
    if !on_layer {
        return (positioner.get_unconstrained_geometry(full), full);
    }

    let mut inset = inset_popup_bounds(bounds, LAYER_POPUP_EDGE_GAP);
    inset.loc -= origin;

    let placed_inset = positioner.get_unconstrained_geometry(inset);
    let placed_full = positioner.get_unconstrained_geometry(full);

    let base = positioner.get_geometry();
    let flip_only = PositionerState {
        constraint_adjustment: positioner.constraint_adjustment
            & (ConstraintAdjustment::FlipX | ConstraintAdjustment::FlipY),
        ..positioner
    };
    let flip_inset = flip_only.get_unconstrained_geometry(inset);
    let flip_full = flip_only.get_unconstrained_geometry(full);

    let inset_x_fits = placed_inset.loc.x >= full.loc.x
        && placed_inset.loc.x.saturating_add(placed_inset.size.w)
            <= full.loc.x.saturating_add(full.size.w);
    let inset_y_fits = placed_inset.loc.y >= full.loc.y
        && placed_inset.loc.y.saturating_add(placed_inset.size.h)
            <= full.loc.y.saturating_add(full.size.h);

    let full_flipped_x = flip_full.loc.x != base.loc.x;
    let inset_flipped_x = flip_inset.loc.x != base.loc.x;
    let asked_for_edge = base.loc.x == full.loc.x;
    let use_full_x = !inset_x_fits || (full_flipped_x && !inset_flipped_x) || asked_for_edge;

    let full_flipped_y = flip_full.loc.y != base.loc.y;
    let inset_flipped_y = flip_inset.loc.y != base.loc.y;
    let use_full_y = !inset_y_fits || (full_flipped_y && !inset_flipped_y);

    let (x, w, tx, tw) = if use_full_x {
        (
            placed_full.loc.x,
            placed_full.size.w,
            full.loc.x,
            full.size.w,
        )
    } else {
        (
            placed_inset.loc.x,
            placed_inset.size.w,
            inset.loc.x,
            inset.size.w,
        )
    };
    let (y, h, ty, th) = if use_full_y {
        (
            placed_full.loc.y,
            placed_full.size.h,
            full.loc.y,
            full.size.h,
        )
    } else {
        (
            placed_inset.loc.y,
            placed_inset.size.h,
            inset.loc.y,
            inset.size.h,
        )
    };

    (
        Rectangle::new((x, y).into(), (w, h).into()),
        Rectangle::new((tx, ty).into(), (tw, th).into()),
    )
}

/// Place a popup inside `bounds` and keep it on its output.
///
/// `bounds` is the non-exclusive zone for Background and Bottom layer popups
/// and the full output for everything else. The zone can be too small for a
/// popup to fit (a short screen, an 8 px strip of wallpaper under a floating
/// bar, a large exclusive zone from a hostile client), and then flip and slide
/// leave the popup off screen. Each axis whose zone result reaches outside
/// `output_geo` is placed again against the full output. An axis that already
/// fits on the output keeps the zone result.
fn place_popup_on_output(
    positioner: PositionerState,
    output_geo: Rectangle<i32, Logical>,
    bounds: Rectangle<i32, Logical>,
    origin: Point<i32, Logical>,
    on_layer: bool,
) -> (Rectangle<i32, Logical>, Rectangle<i32, Logical>) {
    let (placed, target) = place_popup_geometry(positioner, bounds, origin, on_layer);
    if bounds == output_geo {
        return (placed, target);
    }

    let mut out = output_geo;
    out.loc -= origin;
    let x_fits = placed.loc.x >= out.loc.x
        && placed.loc.x.saturating_add(placed.size.w) <= out.loc.x.saturating_add(out.size.w);
    let y_fits = placed.loc.y >= out.loc.y
        && placed.loc.y.saturating_add(placed.size.h) <= out.loc.y.saturating_add(out.size.h);
    if x_fits && y_fits {
        return (placed, target);
    }

    let (placed_out, target_out) = place_popup_geometry(positioner, output_geo, origin, true);
    let (x, w, tx, tw) = if x_fits {
        (placed.loc.x, placed.size.w, target.loc.x, target.size.w)
    } else {
        (
            placed_out.loc.x,
            placed_out.size.w,
            target_out.loc.x,
            target_out.size.w,
        )
    };
    let (y, h, ty, th) = if y_fits {
        (placed.loc.y, placed.size.h, target.loc.y, target.size.h)
    } else {
        (
            placed_out.loc.y,
            placed_out.size.h,
            target_out.loc.y,
            target_out.size.h,
        )
    };
    (
        Rectangle::new((x, y).into(), (w, h).into()),
        Rectangle::new((tx, ty).into(), (tw, th).into()),
    )
}

impl WorkspaceCore {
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
        let (root_loc, output_geo, bounds, on_layer) = if let Some(window) = self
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
            // A window that a strip has scrolled over the edge shows on its own screen only.
            let strip = self.strip_screen(window, g.loc);
            let Some(output) = self
                .space
                .outputs()
                .filter(|o| !self.displays.mirrors.contains_key(&o.name()))
                .filter(|o| strip.is_none_or(|name| name == o.name()))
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
            (g.loc, og, og, false)
        } else {
            // Read geometry, layer kind, and non-exclusive zone under one
            // layer_map_for_output guard and drop it before doing anything else.
            let Some((output, layer_loc, layer_kind, zone)) = self.space.outputs().find_map(|o| {
                let map = layer_map_for_output(o);
                let layer = map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL)?;
                let g = map.layer_geometry(layer)?;
                Some((o.clone(), g.loc, layer.layer(), map.non_exclusive_zone()))
            }) else {
                return;
            };
            let Some(og) = self.space.output_geometry(&output) else {
                return;
            };
            let bounds = layer_popup_bounds(og, layer_kind, zone);
            (og.loc + layer_loc, og, bounds, true)
        };

        let toplevel_coords = get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        let origin = root_loc + toplevel_coords;
        let (geo, target) = popup.with_pending_state(|state| {
            let (geo, target) =
                place_popup_on_output(state.positioner, output_geo, bounds, origin, on_layer);
            state.geometry = geo;
            (geo, target)
        });
        // Kept from the off-screen-popover hunt (resolved: the layer-shell new_popup hook
        // below was missing) — still handy at debug level, LAYER-rooted popups only.
        if on_layer {
            tracing::debug!(
                ?output_geo,
                ?bounds,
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
        Self::work_area_in(&self.space, output)
    }

    fn work_area_in(
        space: &Space<Window>,
        output: &smithay::output::Output,
    ) -> Option<Rectangle<i32, Logical>> {
        Some(output).and_then(|o| {
            let geo = space.output_geometry(o)?;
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

    /// `output`'s [`LayoutArea`]: its work area ([`Self::work_area_of`]) and,
    /// inside that, the part no shell bar covers ([`crate::layout::clear_of_bars`]).
    /// Takes the output's layer map: call it with no layer map held.
    pub(crate) fn layout_area_of(
        &self,
        output: &smithay::output::Output,
    ) -> Option<crate::layout::LayoutArea> {
        Self::layout_area_in(&self.space, output)
    }

    /// [`Self::layout_area_of`] where the rest of the core is borrowed.
    pub(crate) fn layout_area_in(
        space: &Space<Window>,
        output: &smithay::output::Output,
    ) -> Option<crate::layout::LayoutArea> {
        use smithay::wayland::shell::wlr_layer::{Anchor, LayerSurfaceCachedState};
        let work = Self::work_area_in(space, output)?;
        let geo = space.output_geometry(output)?;
        let bars: Vec<_> = {
            let map = layer_map_for_output(output);
            map.layers()
                .filter(|l| l.namespace().starts_with("workspace-bar:"))
                .filter_map(|l| {
                    let g = map.layer_geometry(l)?;
                    let anchor =
                        smithay::wayland::compositor::with_states(l.wl_surface(), |states| {
                            states
                                .cached_state
                                .get::<LayerSurfaceCachedState>()
                                .current()
                                .anchor
                        });
                    let edge = crate::layout::BarEdge::of_anchor(
                        anchor.contains(Anchor::TOP),
                        anchor.contains(Anchor::BOTTOM),
                        anchor.contains(Anchor::LEFT),
                        anchor.contains(Anchor::RIGHT),
                    )?;
                    Some((Rectangle::new(geo.loc + g.loc, g.size), edge))
                })
                .collect()
        };
        Some(crate::layout::LayoutArea {
            rect: work,
            clear: crate::layout::clear_of_bars(work, &bars),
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
    /// Only [`Layout::map_new`] uses this: a floating window STAYS on the
    /// screen where it is mapped. A tiled window is still pulled back into the
    /// layout output by the next `arrange` — tiling is single-output until per-output
    /// layouts land, and placing it elsewhere would only make it jump.
    pub(crate) fn pointer_work_area(&self) -> Rectangle<i32, Logical> {
        let under = self
            .seat
            .get_pointer()
            .map(|p| p.current_location())
            .and_then(|loc| {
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

impl WlrLayerShellHandler for WorkspaceCore {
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
        self.reveal.popups_changed = true;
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
        self.reveal.panels_changed = true;
        // A remap on the same wl_surface (a fresh role after an earlier destroy)
        // is live again — stop legalizing its commits.
        self.dead_layer_surfaces.remove(&surface.wl_surface().id());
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
        self.reveal.panels_changed = true;
        self.reveal.layers_changed = true;
        // From here on this wl_surface's commits must dodge smithay's stale
        // layer validation (see `new_surface` for the full story).
        self.dead_layer_surfaces.insert(surface.wl_surface().id());
        let mut was_grid = false;
        let mut zones_changed = false;
        let mut free_changed = false;
        if let Some((mut map, layer)) = self.space.outputs().find_map(|o| {
            let map = layer_map_for_output(o);
            let layer = map
                .layers()
                .find(|&layer| layer.layer_surface() == &surface)
                .cloned();
            layer.map(|layer| (map, layer))
        }) {
            let before = map.non_exclusive_zone();
            map.unmap_layer(&layer);
            map.arrange();
            free_changed = map.non_exclusive_zone() != before;
            // A shell bar's band counts in the clear area Chill and the snaps use,
            // even when it reserves no space (a floating dock).
            zones_changed = map.non_exclusive_zone() != before
                || layer.namespace().starts_with("workspace-bar:");
            was_grid = layer.namespace() == crate::overview::GRID_NAMESPACE;
        }
        // Whether the grid surface was on screen. A hidden grid keeps its surface
        // with no buffer until it exits.
        let grid_was_showing = was_grid && self.grid_buffer_attached;
        if was_grid {
            self.grid_buffer_attached = false;
        }
        // A bar that went away (a profile switch, a crash) gives its space back:
        // reflow the windows (and refit the snapped ones), as a bar that maps does.
        if zones_changed {
            self.arrange_all();
        }
        if free_changed {
            self.publish_free_areas();
        }
        if was_grid && self.overview.app_grid {
            if grid_was_showing {
                // The grid crashed or was killed while it drew stage 2: a grid
                // stage with no grid would hold the keyboard for nothing. Back to
                // the window picker.
                tracing::warn!("the app grid's surface went away during the app grid; back to the window picker");
                self.set_overview_stage(1, true);
            } else if self.grid_retries < crate::state::GRID_RETRY_LIMIT {
                // A hidden grid went away, most likely on its idle exit, and the
                // StateChanged(2) it got on the way out is lost. Start a grid for
                // stage 2. A grid child that crashed before its first buffer
                // still falls back to the picker when it is reaped. The respawn
                // counts against the same budget as the reaper's, so a grid that
                // dies before its first buffer cannot respawn forever when its
                // reap is handled before its disconnect.
                self.grid_retries += 1;
                self.ensure_grid_for_overview();
            } else {
                tracing::warn!("the hidden app grid kept going away during the app grid; back to the window picker");
                self.set_overview_stage(1, true);
            }
        }
        // A GNOME-dash we'd stashed (unmapped because the overview was closed) can be
        // destroyed while stashed — drop it so we never try to re-map a dead surface.
        self.hidden_dashes
            .retain(|(_, l)| l.layer_surface() != &surface);
        // Crash-safety: if the destroyed surface was the system modal (workspace-prompt exited
        // or died before sending MODAL_OFF), drop the role now. Otherwise a crashed prompt
        // would leave `self.modal` pointing at a dead surface and wedge input recovery.
        if self.modal.as_ref() == Some(surface.wl_surface()) {
            let memory = self.memory_shows();
            self.modal = None;
            self.memory_swap(memory);
            self.modal_ns = None;
            self.ensure_workspace_invariant();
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

delegate_layer_shell!(WorkspaceCore);

impl WorkspaceCore {
    /// The screen whose layout answers for `window` on the active workspace: the one
    /// that tracks it, else the one under its centre. Right after a hand-over (a
    /// float dropped on another screen) the centre can still lie on the screen it
    /// came from until the client commits the size its new screen gave it, and that
    /// screen's layout no longer holds it (see `layout::tracked_floats`).
    pub(crate) fn layout_output_for_window(&self, window: &Window) -> String {
        let under = self.output_name_for_window(window);
        let Some(id) = crate::layout::window_state(window).map(|s| s.id) else {
            return under;
        };
        let ws = &self.workspaces[self.active_workspace];
        if ws.layout(&under).is_some_and(|l| l.tracks(id)) {
            return under;
        }
        ws.layouts
            .iter()
            .find(|(_, l)| l.tracks(id))
            .map_or(under, |(name, _)| name.clone())
    }

    /// Whether `window` floats in the active layout (per-window in Mixed).
    pub(crate) fn window_floats(&self, window: &Window) -> bool {
        let ws = &self.workspaces[self.active_workspace];
        // The layout that tracks the window decides; see `layout::tracked_floats`.
        if let Some(floats) = crate::layout::window_state(window).and_then(|s| {
            crate::layout::tracked_floats(ws.layouts.values().map(|l| l.as_ref()), s.id)
        }) {
            return floats;
        }
        // Tracked by none: the layout of the screen the window is ON.
        let output = self.output_name_for_window(window);
        match ws.layout(&output) {
            Some(layout) => crate::layout::window_state(window)
                .map(|s| layout.floats(s.id))
                .unwrap_or_else(|| layout.allows_floating()),
            // Nothing laid out on that screen yet: the mode it would get decides.
            None => {
                let kind = self.kind_for_output(self.active_workspace, ws.kind, &output);
                kind.floats_everything() || kind == crate::layout::LayoutKind::Chill
            }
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
        // The screen it opened on can be another one than where it is now.
        let ws = &mut self.workspaces[self.active_workspace];
        for layout in ws.layouts.values_mut() {
            layout.cancel_recenter(id);
        }
    }

    /// Queue `make_room_around` for a window whose move or resize ended, as `why`
    /// says. Only the first window in an empty queue inserts the idle, and a
    /// window already queued is not added again: it keeps its place in the queue
    /// and takes the newer `why`.
    pub(crate) fn queue_make_room(&mut self, window: &Window, why: crate::layout::Settled) {
        if let Some(queued) = self.make_room_queue.iter_mut().find(|(w, _)| w == window) {
            queued.1 = why;
            return;
        }
        let first = self.make_room_queue.is_empty();
        self.make_room_queue.push((window.clone(), why));
        if first {
            let _ = self.loop_handle.insert_idle(|d| d.state.drain_make_room());
        }
    }

    /// Run `make_room_around` for up to `MAKE_ROOM_PER_IDLE` queued windows, and
    /// queue another idle for the rest. calloop runs an idle inserted during a
    /// dispatch on the next dispatch, so a frame can render in between. The loop
    /// blocks in poll until an event arrives, so the re-arm also wakes it.
    pub(crate) fn drain_make_room(&mut self) {
        const MAKE_ROOM_PER_IDLE: usize = 4;
        // A push now could move the window the user is dragging or resizing, and
        // its grab would put it back where it started on the next motion. The
        // queue waits, and the event loop drains it once the grab is over.
        if crate::grabs::interactive_grab_held() {
            self.make_room_parked = true;
            return;
        }
        let n = self.make_room_queue.len().min(MAKE_ROOM_PER_IDLE);
        let batch: Vec<(Window, crate::layout::Settled)> =
            self.make_room_queue.drain(..n).collect();
        if !self.make_room_queue.is_empty() {
            let _ = self.loop_handle.insert_idle(|d| d.state.drain_make_room());
            self.loop_signal.wakeup();
        }
        for (window, why) in batch {
            self.make_room_around(&window, why);
        }
    }

    /// A user move or resize of `window` ended: let the layout of the screen it is
    /// on make room around it (Chill fits it back into its group and centres the
    /// group again). Runs
    /// from an idle after the grab is gone, never inside a grab callback, so the
    /// windows it moves glide and the pointer can be re-focused.
    pub(crate) fn make_room_around(&mut self, window: &Window, why: crate::layout::Settled) {
        if !window.alive() || self.space.element_location(window).is_none() {
            return; // closed, or stashed by a workspace switch that ended the grab
        }
        let out = self.screen_to_join(window);
        let out = out.unwrap_or_else(|| self.layout_output_name());
        // A drag across screens leaves the source screen's layout counting it as
        // its own; a later close there would close a gap it no longer leaves.
        // Chill closes that gap now instead, on the arrange the event loop runs
        // after this dispatch.
        if let Some(id) = crate::layout::window_state(window).map(|s| s.id) {
            let ws = &mut self.workspaces[self.active_workspace];
            for (_, layout) in ws.layouts.iter_mut().filter(|(name, _)| **name != out) {
                layout.release(id);
            }
        }
        let moved = self.with_layout_on(&out, |layout, space, area| {
            layout.make_room(space, area, window, why)
        });
        if moved {
            self.queue_redraw();
            self.refresh_pointer_focus();
            // The moved windows moved without a commit of their own: the
            // workspace switcher's miniatures read this snapshot.
            self.refresh_windows_snapshot();
        }
    }

    pub(crate) fn start_window_move(
        &mut self,
        window: Window,
        mut start_data: PointerGrabStartData<Self>,
        serial: Serial,
    ) -> bool {
        // A fullscreen window stays where it is: the drag would restore a
        // maximised one's old size below, with the Fullscreen state still set.
        // The grabs still end on their own if a window goes fullscreen mid-drag.
        if crate::layout::is_fullscreen(&window) {
            return false;
        }
        self.cancel_pending_centre(&window);
        // The user places it now: it stays when its old screen returns.
        self.forget_away(&window);
        let pointer = self.seat.get_pointer().unwrap();
        let Some(mut initial_window_location) = self.space.element_location(&window) else {
            return false;
        };
        let moved = window.clone();
        // The size the move asks the window for when it gives back a size
        // (an unmaximise or an unsnap); see `snap_grab_end`.
        let mut restore_size = None;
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
        if let Some(id) = crate::layout::window_state(&window).map(|s| s.id) {
            self.reconcile_exempt.remove(&id);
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
                // collapsing when it empties like any other. A fixed number of
                // workspaces has no room for another, so there it stays temporary.
                self.maximize_homes.remove(&id);
                self.home_spots.remove(&id);
                if self.fullscreen_origins.remove(&id).is_some()
                    && self.workspace_policy == crate::workspace::WorkspacePolicy::Dynamic
                {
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
            let leads = self.leads(&window);
            self.space.map_element(window.clone(), loc, leads);
            initial_window_location = loc;
            restore_size = Some(prev.size);
            // The restored window is anchored at the pointer as it is now, which a
            // client's late move request can put past the press: measure the
            // grab's motion from there too, as the unsnap below does.
            start_data.location = p;
        }
        // Pick the grab while the window still sits where the snap put it. The
        // unsnap below moves it but its old size stays committed until the client
        // answers, so its centre can land on another screen whose layout tiles.
        // A window whose snap still holds floats on the screen it is
        // snapped on, whatever size the client still has committed.
        let floats = self.snap_holds_now(&window) || self.window_floats(&window);
        // Dragging an edge-snapped window away gives back its size from before
        // the snap, the same way (`crate::snap`).
        if let Some((loc, size)) = self.snap_unsnap_for_drag(&window, pointer.current_location()) {
            initial_window_location = loc;
            restore_size = Some(size);
            // The restored window is anchored at the pointer as it is now, which
            // a client's late move request can put past the press: the grab
            // measures its motion from there too.
            start_data.location = pointer.current_location();
        }
        if floats {
            let grab = MoveSurfaceGrab {
                start_data,
                window,
                initial_window_location,
                restore_size,
                released: false,
                hold: crate::grabs::GrabHold::new(),
            };
            pointer.set_grab(self, grab, serial, Focus::Clear);
        } else {
            let grab = DragTileGrab {
                start_data,
                output: self.layout_output_for_window(&window),
                window,
                initial_window_location,
                last_location: pointer.current_location(),
                released: false,
                applied: false,
            };
            pointer.set_grab(self, grab, serial, Focus::Clear);
            // After set_grab, whose teardown of another drag clears this.
            let id = crate::layout::window_state(&moved).map(|s| s.id);
            self.tile_in_hand = id.map(|id| (id, initial_window_location));
        }
        // The user moves it now: a late commit of an earlier resize must not pull
        // it back. After set_grab, whose teardown of a live resize starts a wait.
        resize_grab::cancel(&moved);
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
        if !self.window_floats(&window) || crate::layout::is_fullscreen(&window) {
            return false;
        }
        self.cancel_pending_centre(&window);
        self.forget_away(&window);
        let pointer = self.seat.get_pointer().unwrap();
        let Some(loc) = self.space.element_location(&window) else {
            return false;
        };
        // A fresh resize supersedes a drop's reconcile exemption, as a drag does.
        if let Some(id) = crate::layout::window_state(&window).map(|s| s.id) {
            self.reconcile_exempt.remove(&id);
        }
        let size = window.geometry().size;
        // Pick the corner nearest the cursor (split the window at its mid-lines).
        let mut edges = resize_grab::ResizeEdge::empty();
        let midx = loc.x as f64 + size.w as f64 / 2.0;
        let midy = loc.y as f64 + size.h as f64 / 2.0;
        edges.set(resize_grab::ResizeEdge::RIGHT, cursor.x >= midx);
        edges.set(resize_grab::ResizeEdge::LEFT, cursor.x < midx);
        edges.set(resize_grab::ResizeEdge::BOTTOM, cursor.y >= midy);
        edges.set(resize_grab::ResizeEdge::TOP, cursor.y < midy);
        self.snap_resize_start(&window, crate::snap::Edges::from(edges));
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
    pub(crate) fn maybe_autofloat(&mut self, surface: &WlSurface) {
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
        // Asked of the layout that holds the window: one just handed to a narrower
        // screen can still have its centre on the old one, whose layout forgot it and
        // would float it again as a new dialog.
        let output = self.layout_output_for_window(&window);
        let decided = crate::layout::window_state(&window).is_some_and(|s| {
            self.workspaces[self.active_workspace]
                .layout(&output)
                .is_some_and(|l| l.is_user_decided(s.id))
        });
        if !decided {
            // The file picker is a dialog also for an app that does not name its window.
            let force = crate::layout::app_id_of(&window).is_some_and(|id| {
                id == "org.workspacedesktop.Picker" || self.always_float_apps.contains(&id)
            });
            crate::layout::set_force_float(&window, force);
        }
        let out = output;
        let floated = self.with_layout_on(&out, |layout, space, area| {
            layout.autofloat_dialog(space, area, &window)
        });
        if floated {
            self.arrange_all();
            // The keyboard stays where it is, and with it the mark of the active window.
            self.space.raise_element(&window, false);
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
            // A new window waits for its first placement on the screen it opened
            // on. A first buffer more than twice as wide as that screen puts its
            // centre on the next one, which knows nothing of it.
            let id = crate::layout::window_state(&window).map(|s| s.id);
            let ws = &self.workspaces[self.active_workspace];
            let settle_out = id
                .and_then(|id| {
                    self.layout_outputs()
                        .into_iter()
                        .map(|o| o.name())
                        .find(|name| ws.layout(name).is_some_and(|l| l.awaits_placement(id)))
                })
                .unwrap_or(out);
            let recentered = self.with_layout_on(&settle_out, |layout, space, area| {
                layout.settle_recenter(space, area, &window)
            });
            if recentered {
                self.reveal.windows_changed = true;
                self.queue_redraw();
                // The centre can move the dialog out from under the cursor.
                self.refresh_pointer_focus();
            }
        } else if let Some(id) = crate::layout::window_state(&window).map(|s| s.id) {
            // Held back by the grab. A Chill window waiting for its place gets it
            // when the grab ends, also if its client never commits again. The
            // event loop arranges only once no pointer grab is left, so a client
            // holding its own popup grab gets one arrange when that ends, not one
            // per dispatch.
            let ws = &self.workspaces[self.active_workspace];
            if ws.layouts.values().any(|l| l.awaits_placement(id)) {
                crate::layout::chill::place_after_grab();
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
        let free = map.non_exclusive_zone();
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
        let reordered = ranks.windows(2).any(|w| w[0] > w[1]);
        if reordered {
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
        // changed — e.g. a bar mapped, resized, or moved to another edge. A reorder
        // has arranged the map already, so `arrange()` cannot tell what that moved.
        let zones_changed = map.arrange() || reordered;
        let free_changed = map.non_exclusive_zone() != free;
        // A bar that goes behind a fullscreen window is out of sight from now on,
        // but what it drew in front still has to go.
        let layer_changed = map
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .is_some_and(crate::barhide::layer_changed);
        self.reveal.layers_changed |= zones_changed
            || map
                .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .is_some_and(|l| self.reveal.changed(l, &map, &output));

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
        let mapped_grid_committed = map
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .is_some_and(|l| l.namespace() == crate::overview::GRID_NAMESPACE);
        drop(map);
        if mapped_dash_committed {
            self.reconcile_dash_layers();
        }

        // A bar mapping / resizing / changing edge changes the work area (the
        // non-exclusive zone the tiling layout uses). Smithay's `arrange()` repositions
        // the LAYER surfaces but does NOT reflow app windows, so re-run the layout here —
        // otherwise already-tiled windows keep their old geometry and overlap or leave a
        // gap under the bar until the next unrelated window event. A bar that only
        // reserves more or less space changes no layer, but does change the area.
        if zones_changed || free_changed {
            self.arrange_all();
            self.queue_redraw();
        } else if layer_changed {
            self.queue_redraw_output(&output);
        }
        if free_changed {
            self.publish_free_areas();
        }

        // If a modal role was requested before its surface reached the layer map, this
        // commit may have just mapped it — apply the pending grant now (before the focus
        // refresh below, which then early-returns because the modal holds the keyboard).
        self.try_apply_pending_modal();

        // This commit may have mapped (attached a buffer to) a keyboard-interactive
        // layer surface like the launcher, or unmapped one (null buffer). Re-derive
        // keyboard focus from the current layer stack either way.
        self.refresh_layer_keyboard_focus();

        // When an on-demand app grid maps after the stage-2 entry animation has
        // already settled, hand pointer focus to it so a stationary cursor can
        // click immediately without moving first. Only on the commit that first
        // attaches a buffer: the grid commits on every hover and page change, and
        // a pointer walk per commit is work for nothing.
        if mapped_grid_committed {
            let has_buffer =
                with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false);
            let first_buffer = has_buffer && !self.grid_buffer_attached;
            self.grid_buffer_attached = has_buffer;
            if first_buffer
                && self.overview.app_grid
                && !self.overview_anim_active()
                && self
                    .seat
                    .get_pointer()
                    .is_some_and(|p| !p.is_grabbed() && p.current_focus().as_ref() != Some(surface))
            {
                self.refresh_pointer_focus();
            }
        }
    }

    /// The toplevel surface of the window the user would type in on the active workspace: the
    /// topmost one with a picture on the pointer's screen, else anywhere.
    pub(crate) fn top_window_surface(&self) -> Option<WlSurface> {
        let pointer = self.seat.get_pointer();
        let screen = pointer.map(|p| self.output_name_at(p.current_location()));
        let stack: Vec<Window> = self.space.elements().cloned().collect();
        let drawn = |w: &&Window| w.alive() && crate::switcher::window_has_buffer(w);
        let mut drawn = stack.iter().rev().filter(drawn);
        let here = |w: &&Window| screen.as_ref() == Some(&self.shown_screen(w));
        let top = drawn.clone().find(here).or_else(|| drawn.next())?;
        let window = self.answering(&self.typed_in(&stack, top)?);
        Some(window.toplevel()?.wl_surface().clone())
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
        if self.locked() {
            return;
        }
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
                if self.reveal.hidden(l)
                    || self.magic.takes_no_input(l.namespace())
                    || (bars_hidden && l.layer() == smithay::wayland::shell::wlr_layer::Layer::Top)
                {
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
                let grid_away =
                    !self.overview.app_grid && l.namespace() == crate::overview::GRID_NAMESPACE;
                match layer_keyboard_interactivity(l) {
                    KeyboardInteractivity::Exclusive if grid_away => {}
                    KeyboardInteractivity::Exclusive => {
                        target.get_or_insert_with(|| l.wl_surface().clone());
                    }
                    KeyboardInteractivity::OnDemand => {
                        on_demand_mapped.push(l.wl_surface().clone())
                    }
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
                // An exclusive keyboard layer (launcher, app grid, screenshot)
                // preempts any open Alt+Tab switcher so keys go to the layer
                // and releasing Alt cannot pull focus back underneath it.
                self.cancel_switcher();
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
                // A shake ends with a stationary pointer. Route the first
                // wheel notch to the sheet, even before the next motion.
                if self.magic.sheet_open()
                    && self.focused_layer_namespace().as_deref() == Some("workspace-magic")
                    && self.seat.get_pointer().is_some_and(|p| !p.is_grabbed())
                {
                    self.refresh_pointer_focus();
                }
            }
            None => {
                // The owning layer went away. Restore the saved window only if the
                // keyboard was still on that layer (or smithay already cleared it on
                // destroy); if the user moved focus to another surface, leave it.
                let current = keyboard.current_focus();
                if current.is_none() || current == prev {
                    self.bring_waiting_forward();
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
                    // The layer is still up and only stopped asking for the keyboard
                    // alone (exclusive to on-demand): it keeps the keyboard as if
                    // it had been clicked, so Tab goes on working in it.
                    if let Some(layer) = prev.filter(|l| on_demand_mapped.contains(l)) {
                        self.focus_before_on_demand = self.focus_before_layer.take();
                        self.on_demand_layer = Some(layer);
                        return;
                    }
                    let saved = self.focus_before_layer.take();
                    let stack: Vec<Window> = self.space.elements().cloned().collect();
                    let surface = |w: &Window| w.toplevel().map(|t| t.wl_surface().clone());
                    let saved_window = saved.as_ref().filter(|s| s.alive()).and_then(|s| {
                        let window = stack.iter().find(|w| surface(w).as_ref() == Some(s))?;
                        // Another one can be fullscreen in front of it by now.
                        Some(self.typed_in(&stack, window).unwrap_or(window.clone()))
                    });
                    let restore = match saved {
                        Some(_) if saved_window.is_some() => saved_window
                            .as_ref()
                            .and_then(surface)
                            .map(|s| self.answering_surface(s)),
                        // The saved window is not here any more: it has closed, is
                        // minimised, or is on another workspace (a switch from
                        // inside the app grid). The top window of the workspace
                        // showing takes over, on the pointer's screen first.
                        Some(s) if get_role(&s) == Some(XDG_TOPLEVEL_ROLE) => {
                            self.top_window_surface()
                        }
                        // No window had the keyboard before.
                        _ => None,
                    };
                    self.set_window_activation(restore.as_ref());
                    keyboard.set_focus(self, restore, SERIAL_COUNTER.next_serial());
                } else {
                    self.focus_before_layer = None;
                    self.pending_map_focus = None; // the user moved on — respect it
                    self.pending_forward = None;
                }
            }
        }
    }

    /// A stashed or minimised window has committed, its `first` picture or another one. The
    /// layout needs its size to place it after the first one, and in place of a size that is an
    /// old one. Its reconcile exemption ends as that of a window in sight does. That of a
    /// minimised one can be left from an earlier move, and counts only for an old picture. One
    /// that still waits for its first place gets it for the last size its app has drawn. In all
    /// other cases the window keeps the size it was hidden with: one that grows could have its
    /// middle on the next screen, and would come up there.
    fn committed_out_of_sight(&mut self, window: &Window, first: bool, minimized: bool) {
        let Some(id) = crate::layout::window_state(window).map(|s| s.id) else {
            return;
        };
        let held = self.reconcile_exempt.get(&id);
        let waits = held.is_some_and(|held| held.old_picture || !minimized);
        let mut layouts = self.workspaces.iter().flat_map(|ws| ws.layouts.values());
        let unplaced = layouts.any(|l| l.awaits_placement(id));
        if first || waits || unplaced || crate::layout::chill::has_old_size(window) {
            crate::layout::chill::on_commit(window);
        } else {
            crate::layout::forget_opening_size(window);
        }
        if held.is_some_and(|held| held.ends(window)) {
            self.reconcile_exempt.remove(&id);
        }
    }

    /// The mapped window in `space` whose toplevel owns `surface`, if any.
    pub(crate) fn window_for_surface(&self, surface: &WlSurface) -> Option<Window> {
        self.space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .cloned()
    }

    /// Remember where `window` was before it is maximised, but only the FIRST time: a
    /// re-request while maximised must not overwrite the original with the maximised
    /// geometry. One that is fullscreen already goes back to where it was before that.
    fn remember_maximize_placement(&self, window: &Window, loc: Point<i32, Logical>) {
        if crate::layout::premaximize_geometry(window).is_some() {
            return;
        }
        let rect = crate::layout::prefullscreen_geometry(window).unwrap_or_else(|| {
            Rectangle::new(self.unscrolled(window, loc), self.size_to_come(window))
        });
        crate::layout::set_premaximize_geometry(window, Some(rect));
    }

    /// The screen a window stashed on an inactive workspace sits on, from its saved
    /// location — by its toplevel surface. `None` when it is not stashed anywhere
    /// (or its location is on no live screen).
    fn stashed_output(&self, surface: &WlSurface) -> Option<smithay::output::Output> {
        let (window, loc) = self.stashed_entry(surface)?;
        // As the stash bookkeeping decides ownership: a window straddling two screens
        // must resolve to the same one everywhere.
        let name = self.stash_screen(&window, loc);
        self.space.outputs().find(|o| o.name() == name).cloned()
    }

    /// The topmost ON-DEMAND layer surface under `pos` on the Overlay or Top layer
    /// (where bars and HUDs live; windows sit above Bottom/Background), if any.
    /// A desktop widget (Bottom) counts where no window covers it. While Super is
    /// down every widget does: the keyboard tells it that the press moves it.
    pub(crate) fn on_demand_layer_under(&self, pos: Point<f64, Logical>) -> Option<WlSurface> {
        let output = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|geo| geo.to_f64().contains(pos))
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
                    if self.reveal.hidden(l) {
                        return false;
                    }
                    let at = self.reveal.place(l, geo, screen, bars_hidden).0;
                    Rectangle::new(at, geo.size).to_f64().contains(local)
                })
            })
        };
        let found = map
            .layer_under(Layer::Overlay, local)
            .or_else(top_under)
            .filter(|l| {
                matches!(
                    layer_keyboard_interactivity(l),
                    KeyboardInteractivity::OnDemand
                )
            })
            .map(|l| l.wl_surface().clone());
        if found.is_some() || map.layer_under(Layer::Overlay, local).is_some() {
            return found;
        }
        let logo = || {
            self.seat
                .get_keyboard()
                .is_some_and(|k| k.modifier_state().logo)
        };
        let widget = map
            .layer_under(Layer::Bottom, local)
            .filter(|l| l.namespace().starts_with(crate::blur::WIDGET_NAMESPACE))
            .filter(|l| {
                logo() || layer_keyboard_interactivity(l) == KeyboardInteractivity::OnDemand
            })
            .map(|l| l.wl_surface().clone())?;
        drop(map);
        // Nothing may be in front of it: no bar, no window, no menu.
        (self.surface_under(pos)?.0 == widget).then_some(widget)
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
    pub(crate) fn is_mapped_toplevel(&self, surface: &WlSurface) -> bool {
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

/// The size a window had after its last commit. smithay has an app's new window geometry in
/// place before the commit handler runs, so asking for the size there says nothing about before.
#[derive(Default)]
struct LastSize(std::cell::Cell<smithay::utils::Size<i32, Logical>>);

/// `window` commits while it is hidden. The next picture that shows counts as another size.
fn forget_last_size(window: &Window) {
    if let Some(last) = window.user_data().get::<LastSize>() {
        last.0.take();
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
/// whether the window has a size yet (the settle centre waits for its first
/// sized commit, which otherwise changes none of the other inputs), and whether
/// it fills its screen (Chill places a window that opened fullscreen or
/// maximised on the commit that leaves that state, review).
#[derive(Debug)]
struct AutofloatKey {
    app_id: Option<String>,
    parent: Option<smithay::reexports::wayland_server::backend::ObjectId>,
    min_size: (i32, i32),
    max_size: (i32, i32),
    epoch: u64,
    sized: bool,
    filled: bool,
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
        let filled = data.as_ref().is_some_and(|g| {
            use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
            g.current.states.contains(XdgState::Fullscreen) || g.current.states.contains(XdgState::Maximized)
        });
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
                    && k.filled == filled
            },
            || AutofloatKey {
                app_id: app_id.map(str::to_string),
                parent: parent.clone(),
                min_size,
                max_size,
                epoch,
                sized,
                filled,
            },
            grabbed,
        )
    })
}

/// How a layer surface asked for the keyboard: exclusive (a modal owner), on demand
/// (keyboard on click, given back on a window click), or not at all.
pub(crate) fn layer_keyboard_interactivity(layer: &LayerSurface) -> KeyboardInteractivity {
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

impl SeatHandler for WorkspaceCore {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<WorkspaceCore> {
        &mut self.seat_state
    }

    fn cursor_image(
        &mut self,
        _seat: &Seat<Self>,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        use smithay::input::pointer::CursorImageStatus;
        if matches!(
            (&self.cursor_status, &image),
            (CursorImageStatus::Hidden, CursorImageStatus::Hidden)
        ) || matches!(
            (&self.cursor_status, &image),
            (CursorImageStatus::Named(a), CursorImageStatus::Named(b)) if a == b
        ) {
            return;
        }
        let prev_pad = self.cursor_padding_logical();
        self.cursor_status = image;
        self.cursors
            .sync_animation_status(&self.loop_handle, &self.cursor_status);
        self.screencopy_cursor_image_changed();
        // Only the udev backend draws the cursor (nested, the host compositor owns it),
        // so only it needs a frame for the new image.
        if self.udev.is_some() {
            self.queue_redraw_cursor_change(prev_pad);
        }
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        self.live.fields.focus(focused);
        self.usage_focus(focused);
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        self.shortcut_focus_changed(client.as_ref().map(|c| c.id()));
        smithay::wayland::selection::primary_selection::set_primary_focus(
            &self.display_handle,
            seat,
            client.clone(),
        );
        set_data_device_focus(&self.display_handle, seat, client);
        // A toplevel gaining focus may need bringing into view (a Smeary lane that
        // is scrolled off screen).
        let window = focused.and_then(|s| {
            self.space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == s))
                .cloned()
        });
        if let Some(window) = window {
            if let Some(st) = crate::layout::window_state(&window) {
                self.note_mru_focus(st.id);
            }
            self.layout_note_focus(&window);
        }
        // Focus moving off the window that opened the snap assist dismisses it.
        self.snap_focus_changed(focused);
        self.voice_focus_changed();
        // A pointer constraint needs its window to have the keyboard. This runs
        // inside keyboard focus handling, so the check waits for the idle queue.
        self.constraint_queue_refresh();
    }
}

delegate_seat!(WorkspaceCore);

/// Arrange priority for a layer surface — the order smithay's `arrange()` must
/// process surfaces in for exclusive zones to compose GNOME-like, mirroring the
/// reservation arms in smithay's zone subtraction:
///   0: reserves HEIGHT (a top/bottom bar) — claims the full edge first
///   1: reserves WIDTH (a side dock) — tucks between the horizontal bars
///   2: notifications — zone-respecting too, but under the others of their layer
///   3: zone-respecting (`exclusive: 0`) — fits the remaining usable area
///   4: zone-ignoring (`exclusive: -1`, free bars / overlays) — full screen
///
/// The map's order is also the stacking order of a layer, later ones in front. So a
/// notification never covers a recording's stop button or a panel there.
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
                3 // exclusive without anchors reserves nothing in arrange()
            }
        }
        ExclusiveZone::Neutral if layer.namespace() == "workspace-notifications" => 2,
        ExclusiveZone::Neutral => 3,
        ExclusiveZone::DontCare => 4,
    }
}

//
// Data device (clipboard / DnD plumbing)
//

impl SelectionHandler for WorkspaceCore {
    type SelectionUserData = u64;

    fn new_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        _source: Option<smithay::wayland::selection::SelectionSource>,
        _seat: Seat<Self>,
    ) {
        if ty == smithay::wayland::selection::SelectionTarget::Clipboard {
            self.clipboard_id = self.clipboard_id.wrapping_add(1);
            self.clipboard = None;
        }
    }

    fn send_selection(
        &mut self,
        _ty: smithay::wayland::selection::SelectionTarget,
        mime_type: String,
        fd: std::os::fd::OwnedFd,
        _seat: Seat<Self>,
        id: &Self::SelectionUserData,
    ) {
        if *id == self.clipboard_id {
            if let Some(content) = &self.clipboard {
                crate::search_panel::write_selection(fd, content.clone(), mime_type == "image/png");
            }
        }
    }
}

impl DataDeviceHandler for WorkspaceCore {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for WorkspaceCore {
    fn started(
        &mut self,
        _source: Option<WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        self.drags += 1;
        self.drag_icon = icon.map(crate::cursor::DragIcon::new);
        self.queue_redraw();
        // Smithay looks for the window under a drag when the pointer moves next.
        // Until then the app does not know whether the drag is still over the
        // window it came from. Runs once the drag holds the pointer.
        self.loop_handle.insert_idle(|data| {
            if data.state.drags > 0 {
                data.state.refresh_pointer_focus();
            }
        });
    }

    // Runs while smithay holds the pointer, so nothing here may ask for it.
    fn dropped(&mut self, _target: Option<WlSurface>, validated: bool, _seat: Seat<Self>) {
        self.drags = self.drags.saturating_sub(1);
        if self.drags > 0 {
            // The picture is already that of the next drag.
            return;
        }
        if validated {
            self.hold_drag_icon();
        } else {
            self.drag_icon = None;
        }
        self.queue_redraw();
    }
}
impl ServerDndGrabHandler for WorkspaceCore {}

delegate_data_device!(WorkspaceCore);
impl smithay::wayland::selection::primary_selection::PrimarySelectionHandler for WorkspaceCore {
    fn primary_selection_state(
        &self,
    ) -> &smithay::wayland::selection::primary_selection::PrimarySelectionState {
        &self.primary
    }
}
smithay::delegate_primary_selection!(WorkspaceCore);

//
// Output
//

impl OutputHandler for WorkspaceCore {}
delegate_output!(WorkspaceCore);
crate::imagecopy::delegate_image_copy!(WorkspaceCore);

impl smithay::wayland::fractional_scale::FractionalScaleHandler for WorkspaceCore {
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
smithay::delegate_fractional_scale!(WorkspaceCore);

impl smithay::wayland::xdg_system_bell::XdgSystemBellHandler for WorkspaceCore {
    fn ring(&mut self, _surface: Option<WlSurface>) {
        self.ring_bell();
    }
}
smithay::delegate_xdg_system_bell!(WorkspaceCore);
smithay::delegate_viewporter!(WorkspaceCore);
// Smithay checks the pointer focus and enter serial before calling cursor_image.
// The shape manager also accepts tablet tools if we add a tablet seat later.
impl smithay::wayland::tablet_manager::TabletSeatHandler for WorkspaceCore {}
smithay::delegate_cursor_shape!(WorkspaceCore);
smithay::delegate_pointer_gestures!(WorkspaceCore);

#[cfg(test)]
mod tests {
    use super::{
        outputs_overlapping_window_bounds, overview_commit_targets, token_fits, TOKEN_MAX,
        TOKEN_MAX_PER_CLIENT,
    };
    use smithay::utils::Rectangle;

    #[test]
    fn a_settled_overview_repaints_only_the_screen_showing_the_window() {
        // A video in a miniature on DP-1 repaints DP-1, not every monitor.
        assert_eq!(
            overview_commit_targets(false, Some(vec!["DP-1".into()])),
            Some(vec!["DP-1".to_string()])
        );
        // A window of another workspace owned by no screen's strip repaints nothing.
        assert_eq!(
            overview_commit_targets(false, Some(Vec::new())),
            Some(Vec::new())
        );
        // A surface that is not a window (a popup) could be anywhere: every screen.
        assert_eq!(overview_commit_targets(false, None), None);
        // While the picture moves by itself, every screen paints anyway.
        assert_eq!(
            overview_commit_targets(true, Some(vec!["DP-1".into()])),
            None
        );
    }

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

    #[test]
    fn shrinking_subsurface_commit_redraws_previously_overlapped_output() {
        let outputs = [
            ("DP-1", Rectangle::new((0, 0).into(), (1920, 1080).into())),
            (
                "DP-2",
                Rectangle::new((1920, 0).into(), (1920, 1080).into()),
            ),
            (
                "DP-3",
                Rectangle::new((3840, 0).into(), (1920, 1080).into()),
            ),
        ];
        // Pre-commit subsurface extended onto DP-2; after shrinking, the window
        // sits strictly on DP-1. Both DP-1 and DP-2 must redraw while DP-3 stays idle.
        let prev = Rectangle::new((1600, 100).into(), (500, 400).into());
        let current = Rectangle::new((1600, 100).into(), (300, 400).into());
        let hit = outputs_overlapping_window_bounds(outputs, current, Some(prev), None);
        assert_eq!(hit, vec!["DP-1".to_string(), "DP-2".to_string()]);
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

#[cfg(test)]
mod layer_popup_bounds_tests {
    use super::{
        inset_popup_bounds, layer_popup_bounds, place_popup_geometry, place_popup_on_output,
        LAYER_POPUP_EDGE_GAP,
    };
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_positioner::{
        Anchor, ConstraintAdjustment, Gravity,
    };
    use smithay::utils::{Logical, Point, Rectangle, Size};
    use smithay::wayland::shell::wlr_layer::Layer;
    use smithay::wayland::shell::xdg::PositionerState;

    const ALL_ADJUSTMENTS: ConstraintAdjustment = ConstraintAdjustment::SlideX
        .union(ConstraintAdjustment::SlideY)
        .union(ConstraintAdjustment::FlipX)
        .union(ConstraintAdjustment::FlipY)
        .union(ConstraintAdjustment::ResizeX)
        .union(ConstraintAdjustment::ResizeY);

    // GTK 4.24 gtkpopover.c (create_popup_layout) sends FLIP_Y | SLIDE_X for
    // TOP/BOTTOM popovers and FLIP_X | SLIDE_Y for LEFT/RIGHT popovers.
    const GTK_VERTICAL_HINTS: ConstraintAdjustment =
        ConstraintAdjustment::FlipY.union(ConstraintAdjustment::SlideX);
    const GTK_HORIZONTAL_HINTS: ConstraintAdjustment =
        ConstraintAdjustment::FlipX.union(ConstraintAdjustment::SlideY);

    fn popover_positioner(
        anchor_rect: Rectangle<i32, Logical>,
        size: (i32, i32),
        anchor: Anchor,
        gravity: Gravity,
        constraint_adjustment: ConstraintAdjustment,
    ) -> PositionerState {
        PositionerState {
            rect_size: Size::from(size),
            anchor_rect,
            anchor_edges: anchor,
            gravity,
            constraint_adjustment,
            ..PositionerState::default()
        }
    }

    fn assert_bar_edges_keep_gap(
        vertical_hints: ConstraintAdjustment,
        horizontal_hints: ConstraintAdjustment,
    ) {
        let output = Rectangle::new((0, 0).into(), (1280, 800).into());

        // Top bar, quick settings button near the right edge.
        let top_root = Point::<i32, Logical>::from((0, 0));
        let top_pos = popover_positioner(
            Rectangle::new((1180, 0).into(), (92, 32).into()),
            (410, 477),
            Anchor::Bottom,
            Gravity::Bottom,
            vertical_hints,
        );
        let (placed, _) = place_popup_geometry(top_pos, output, top_root, true);
        assert_eq!(placed.loc.x + placed.size.w, 1280 - LAYER_POPUP_EDGE_GAP);
        assert_eq!(placed.loc.y, 32);

        // Bottom bar, quick settings button near the right edge.
        let bottom_root = Point::<i32, Logical>::from((0, 768));
        let bottom_pos = popover_positioner(
            Rectangle::new((1180, 0).into(), (92, 32).into()),
            (410, 477),
            Anchor::Top,
            Gravity::Top,
            vertical_hints,
        );
        let (placed, _) = place_popup_geometry(bottom_pos, output, bottom_root, true);
        assert_eq!(placed.loc.x + placed.size.w, 1280 - LAYER_POPUP_EDGE_GAP);
        assert_eq!(bottom_root.y + placed.loc.y + placed.size.h, 768);

        // Left vertical bar, quick settings button near the bottom edge.
        let left_root = Point::<i32, Logical>::from((0, 0));
        let left_pos = popover_positioner(
            Rectangle::new((0, 764).into(), (64, 28).into()),
            (422, 465),
            Anchor::Right,
            Gravity::Right,
            horizontal_hints,
        );
        let (placed, _) = place_popup_geometry(left_pos, output, left_root, true);
        assert_eq!(placed.loc.y + placed.size.h, 800 - LAYER_POPUP_EDGE_GAP);
        assert_eq!(placed.loc.x, 64);

        // Right vertical bar, quick settings button near the bottom edge.
        let right_root = Point::<i32, Logical>::from((1216, 0));
        let right_pos = popover_positioner(
            Rectangle::new((0, 764).into(), (64, 28).into()),
            (422, 465),
            Anchor::Left,
            Gravity::Left,
            horizontal_hints,
        );
        let (placed, _) = place_popup_geometry(right_pos, output, right_root, true);
        assert_eq!(placed.loc.y + placed.size.h, 800 - LAYER_POPUP_EDGE_GAP);
        assert_eq!(right_root.x + placed.loc.x + placed.size.w, 1216);

        // Floating top bar (12 px margin): popover aligns with the bar's right edge.
        let float_root = Point::<i32, Logical>::from((12, 12));
        let float_pos = popover_positioner(
            Rectangle::new((1156, 0).into(), (92, 32).into()),
            (410, 477),
            Anchor::Bottom,
            Gravity::Bottom,
            vertical_hints,
        );
        let (placed, _) = place_popup_geometry(float_pos, output, float_root, true);
        assert_eq!(
            float_root.x + placed.loc.x + placed.size.w,
            1280 - LAYER_POPUP_EDGE_GAP
        );
    }

    #[test]
    fn inset_keeps_margin_and_clamps_small_outputs() {
        let out = Rectangle::new((1920, 0).into(), (1280, 800).into());
        assert_eq!(
            inset_popup_bounds(out, LAYER_POPUP_EDGE_GAP),
            Rectangle::new((1932, 12).into(), (1256, 776).into())
        );

        let tiny = Rectangle::new((0, 0).into(), (20, 10).into());
        let shrunk = inset_popup_bounds(tiny, LAYER_POPUP_EDGE_GAP);
        assert_eq!(shrunk, Rectangle::new((9, 4).into(), (2, 2).into()));

        let unit = Rectangle::new((5, 7).into(), (1, 1).into());
        assert_eq!(inset_popup_bounds(unit, LAYER_POPUP_EDGE_GAP), unit);
    }

    #[test]
    fn layer_popovers_stop_short_of_screen_edges_on_all_bar_edges() {
        assert_bar_edges_keep_gap(ALL_ADJUSTMENTS, ALL_ADJUSTMENTS);
    }

    #[test]
    fn a_popup_placed_at_the_left_edge_stays_there() {
        let output = Rectangle::new((1920, 0).into(), (1280, 800).into());
        let bar = Point::<i32, Logical>::from((1920, 760));
        for (x, left) in [(0, 1920), (1, 1920 + LAYER_POPUP_EDGE_GAP)] {
            let start = popover_positioner(
                Rectangle::new((x, 0).into(), (100, 40).into()),
                (420, 500),
                Anchor::TopLeft,
                Gravity::TopRight,
                GTK_VERTICAL_HINTS,
            );
            let (placed, _) = place_popup_geometry(start, output, bar, true);
            assert_eq!(bar.x + placed.loc.x, left);
            assert_eq!(bar.y + placed.loc.y + placed.size.h, 760);
        }
    }

    #[test]
    fn quick_settings_keeps_edge_gap_with_gtk_hints() {
        assert_bar_edges_keep_gap(GTK_VERTICAL_HINTS, GTK_HORIZONTAL_HINTS);
    }

    #[test]
    fn edge_anchored_gtk_menus_fall_back_to_full_output() {
        let output = Rectangle::new((0, 0).into(), (1280, 800).into());
        let root = Point::<i32, Logical>::from((0, 0));

        // Desktop right-click at the bottom pixel (y = H - 1), BOTTOM popover
        // with GTK's real FLIP_Y | SLIDE_X hints. Flipping above y = 799 lands
        // inside the 12 px inset band, so Y falls back to the full output while
        // X keeps the inset target.
        let bottom_pixel = popover_positioner(
            Rectangle::new((640, 799).into(), (1, 1).into()),
            (220, 160),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, target) = place_popup_geometry(bottom_pixel, output, root, true);
        assert!(
            output.contains_rect(placed),
            "placed {placed:?} off output {output:?}"
        );
        assert_eq!(placed, Rectangle::new((530, 639).into(), (220, 160).into()));
        assert_eq!(target, Rectangle::new((12, 0).into(), (1256, 800).into()));

        // Bottom-right corner right-click (x = W - 1, y = H - 1): Y flips using
        // the full output and X keeps the 12 px right-edge gap.
        let bottom_right = popover_positioner(
            Rectangle::new((1279, 799).into(), (1, 1).into()),
            (220, 160),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, target) = place_popup_geometry(bottom_right, output, root, true);
        assert!(output.contains_rect(placed));
        assert_eq!(
            placed,
            Rectangle::new((1048, 639).into(), (220, 160).into())
        );
        assert_eq!(target, Rectangle::new((12, 0).into(), (1256, 800).into()));

        // Same BOTTOM popover anchored 10 px above the bottom edge (y = H - 10).
        let near_bottom = popover_positioner(
            Rectangle::new((640, 790).into(), (1, 1).into()),
            (220, 160),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, _) = place_popup_geometry(near_bottom, output, root, true);
        assert!(
            output.contains_rect(placed),
            "placed {placed:?} off output {output:?}"
        );
        assert_eq!(placed, Rectangle::new((530, 630).into(), (220, 160).into()));

        // RIGHT popover anchored 10 px inside the right edge (x = W - 10) with
        // GTK's real FLIP_X | SLIDE_Y hints.
        let near_right = popover_positioner(
            Rectangle::new((1270, 400).into(), (1, 1).into()),
            (220, 160),
            Anchor::Right,
            Gravity::Right,
            GTK_HORIZONTAL_HINTS,
        );
        let (placed, target) = place_popup_geometry(near_right, output, root, true);
        assert!(
            output.contains_rect(placed),
            "placed {placed:?} off output {output:?}"
        );
        assert_eq!(
            placed,
            Rectangle::new((1050, 320).into(), (220, 160).into())
        );
        assert_eq!(target, Rectangle::new((0, 12).into(), (1280, 776).into()));
    }

    #[test]
    fn inset_rejected_flip_falls_back_per_axis_for_resize_and_slide() {
        let root = Point::<i32, Logical>::from((0, 0));

        // 1. Desktop Stacks popover (442 px tall) on row 4 (y = 448..536) of a
        // 1280x720 output with FlipY | SlideX | ResizeY. Against the 12 px
        // inset, flipping to y = 6 is rejected and ResizeY would shrink it to
        // 172 px below the icon. Per-axis fallback flips on Y at full height
        // and keeps the 12 px X gap.
        let out_720 = Rectangle::new((0, 0).into(), (1280, 720).into());
        let stacks_pos = popover_positioner(
            Rectangle::new((116, 448).into(), (88, 88).into()),
            (410, 442),
            Anchor::Bottom,
            Gravity::Bottom,
            ConstraintAdjustment::FlipY
                | ConstraintAdjustment::SlideX
                | ConstraintAdjustment::ResizeY,
        );
        let (placed, target) = place_popup_geometry(stacks_pos, out_720, root, true);
        assert_eq!(placed, Rectangle::new((12, 6).into(), (410, 442).into()));
        assert_eq!(target, Rectangle::new((12, 0).into(), (1256, 720).into()));

        // 2. 780 px tall resizable popover anchored at y = 786 on 1280x800:
        // inset would reject the flip (y = 6 < 12) and shrink it to 1 px tall.
        let out_800 = Rectangle::new((0, 0).into(), (1280, 800).into());
        let tall_resizable = popover_positioner(
            Rectangle::new((640, 786).into(), (1, 1).into()),
            (220, 780),
            Anchor::Bottom,
            Gravity::Bottom,
            ConstraintAdjustment::FlipY
                | ConstraintAdjustment::SlideX
                | ConstraintAdjustment::ResizeY,
        );
        let (placed, target) = place_popup_geometry(tall_resizable, out_800, root, true);
        assert_eq!(placed, Rectangle::new((530, 6).into(), (220, 780).into()));
        assert_eq!(target, Rectangle::new((12, 0).into(), (1256, 800).into()));

        // 3. FlipY | SlideY near row 4: inset rejects flip (y = 8 < 12) and
        // SlideY would drag the popup across its own anchor (y = 450..490).
        // Per-axis fallback flips cleanly above the anchor instead.
        let flip_slide_y = popover_positioner(
            Rectangle::new((640, 450).into(), (88, 40).into()),
            (220, 442),
            Anchor::Bottom,
            Gravity::Bottom,
            ConstraintAdjustment::FlipY | ConstraintAdjustment::SlideY,
        );
        let (placed, target) = place_popup_geometry(flip_slide_y, out_720, root, true);
        assert_eq!(placed.loc.y, 8);
        assert_eq!(placed.loc.y + placed.size.h, 450);
        assert_eq!(target, Rectangle::new((12, 0).into(), (1256, 720).into()));

        // 4. Tall non-resizable top-bar popover that overflows Y on 1280x720:
        // Y falls back to full output while X keeps the 12 px right-edge gap.
        let tall_fixed = popover_positioner(
            Rectangle::new((1180, 0).into(), (92, 32).into()),
            (410, 700),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, target) = place_popup_geometry(tall_fixed, out_720, root, true);
        assert_eq!(placed.loc.x + placed.size.w, 1280 - LAYER_POPUP_EDGE_GAP);
        assert_eq!(placed.loc.y, 32);
        assert_eq!(placed.size.h, 700);
        assert_eq!(target, Rectangle::new((12, 0).into(), (1256, 720).into()));
    }

    #[test]
    fn offset_second_output_keeps_edge_gap_and_toplevel_popups_stay_full() {
        let output = Rectangle::new((1920, 0).into(), (1280, 800).into());

        // Top bar on a second output at (1920, 0).
        let top_root = Point::<i32, Logical>::from((1920, 0));
        let top_pos = popover_positioner(
            Rectangle::new((1180, 0).into(), (92, 32).into()),
            (410, 477),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, _) = place_popup_geometry(top_pos, output, top_root, true);
        let global = Rectangle::new(placed.loc + top_root, placed.size);
        assert!(output.contains_rect(global));
        assert_eq!(
            global.loc.x + global.size.w,
            1920 + 1280 - LAYER_POPUP_EDGE_GAP
        );
        assert_eq!(global.loc.y, 32);

        // Floating top bar (12 px margin) on the same second output.
        let float_root = Point::<i32, Logical>::from((1932, 12));
        let float_pos = popover_positioner(
            Rectangle::new((1156, 0).into(), (92, 32).into()),
            (410, 477),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, _) = place_popup_geometry(float_pos, output, float_root, true);
        let global = Rectangle::new(placed.loc + float_root, placed.size);
        assert!(output.contains_rect(global));
        assert_eq!(
            global.loc.x + global.size.w,
            1920 + 1280 - LAYER_POPUP_EDGE_GAP
        );

        // Non-layer toplevel popups still constrain to the full output (no inset).
        let (placed_toplevel, target_toplevel) =
            place_popup_geometry(top_pos, output, top_root, false);
        let global_toplevel = Rectangle::new(placed_toplevel.loc + top_root, placed_toplevel.size);
        assert_eq!(global_toplevel.loc.x + global_toplevel.size.w, 1920 + 1280);
        assert_eq!(
            target_toplevel,
            Rectangle::new((0, 0).into(), (1280, 800).into())
        );
    }

    #[test]
    fn wallpaper_popups_stay_by_the_click_on_rotated_offset_outputs() {
        use smithay::desktop::{Space, Window};
        use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
        use smithay::utils::Transform;

        for (transform, origin) in [(Transform::_90, (-864, 80)), (Transform::_270, (2048, 80))] {
            let output = Output::new(
                "portrait".into(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "test".into(),
                    model: "test".into(),
                },
            );
            output.change_current_state(
                Some(Mode {
                    size: (1920, 1080).into(),
                    refresh: 60_000,
                }),
                Some(transform),
                Some(Scale::Fractional(1.25)),
                None,
            );
            let mut space = Space::<Window>::default();
            space.map_output(&output, origin);
            let screen = space.output_geometry(&output).unwrap();
            assert_eq!(screen.size, (864, 1536).into());

            let click = (18, 560).into();
            let positioner = popover_positioner(
                Rectangle::new(click, (1, 1).into()),
                (180, 340),
                Anchor::Bottom,
                Gravity::Bottom,
                GTK_VERTICAL_HINTS,
            );
            let work_area = Rectangle::new((0, 32).into(), (864, 1472).into());
            let bounds = layer_popup_bounds(screen, Layer::Background, work_area);
            let (placed, _) = place_popup_on_output(positioner, screen, bounds, screen.loc, true);
            assert!(screen.contains_rect(Rectangle::new(screen.loc + placed.loc, placed.size)));
            assert_eq!(placed.loc.y, click.y + 1);
            assert!(placed.loc.x <= click.x && click.x < placed.loc.x + placed.size.w);
        }
    }

    #[test]
    fn background_and_bottom_popups_stay_inside_non_exclusive_zone() {
        let output = Rectangle::new((0, 0).into(), (1280, 720).into());
        let root = Point::<i32, Logical>::from((0, 0));

        // 1. Desktop Stacks under a 32 px top bar: zone is y = 32..720, inset
        // is y = 44..708. A Stack that fits above row 4 inside the zone flips
        // above the icon and never goes behind the top bar; one taller than the
        // 416 px above row 4 stays below the icon and shrinks via ResizeY, also
        // staying inside the non-exclusive zone.
        let top_bar_zone = Rectangle::new((0, 32).into(), (1280, 688).into());
        let bounds = layer_popup_bounds(output, Layer::Background, top_bar_zone);
        assert_eq!(bounds, top_bar_zone);
        let stack_hints = ConstraintAdjustment::SlideX
            | ConstraintAdjustment::FlipY
            | ConstraintAdjustment::ResizeX
            | ConstraintAdjustment::ResizeY;

        // 16-file Stack (390 px tall) at row 4: flips cleanly inside inset
        // (y = 58, 26 px below the 32 px top bar) with 12 px left gap.
        let stack_fits_inset = popover_positioner(
            Rectangle::new((116, 448).into(), (88, 88).into()),
            (410, 390),
            Anchor::Bottom,
            Gravity::Bottom,
            stack_hints,
        );
        let (placed, target) = place_popup_on_output(stack_fits_inset, output, bounds, root, true);
        assert!(top_bar_zone.contains_rect(placed));
        assert_eq!(placed, Rectangle::new((12, 58).into(), (410, 390).into()));
        assert_eq!(target, Rectangle::new((12, 44).into(), (1256, 664).into()));

        // 410 px Stack at row 4: flipping lands at y = 38 (inside the 12 px
        // top inset band below the 32 px bar, still inside top_bar_zone), so Y
        // falls back to top_bar_zone and keeps full height without touching the
        // top bar, while X keeps the 12 px gap.
        let stack_fits_zone = popover_positioner(
            Rectangle::new((116, 448).into(), (88, 88).into()),
            (410, 410),
            Anchor::Bottom,
            Gravity::Bottom,
            stack_hints,
        );
        let (placed, target) = place_popup_on_output(stack_fits_zone, output, bounds, root, true);
        assert!(top_bar_zone.contains_rect(placed));
        assert_eq!(placed, Rectangle::new((12, 38).into(), (410, 410).into()));
        assert_eq!(target, Rectangle::new((12, 32).into(), (1256, 688).into()));

        // 24-file Stack (454 px tall) at row 4: flipping above would cross the
        // 32 px top bar (y = -6 < 32), so it stays below the icon and shrinks
        // to 172 px inside inset, with nothing hidden behind the top bar.
        let stack_too_tall = popover_positioner(
            Rectangle::new((116, 448).into(), (88, 88).into()),
            (410, 454),
            Anchor::Bottom,
            Gravity::Bottom,
            stack_hints,
        );
        let (placed, target) = place_popup_on_output(stack_too_tall, output, bounds, root, true);
        assert!(top_bar_zone.contains_rect(placed));
        assert_eq!(placed, Rectangle::new((12, 536).into(), (410, 172).into()));
        assert_eq!(target, Rectangle::new((12, 44).into(), (1256, 664).into()));

        // 24-file Stack (454 px tall) at row 5 (y = 548): flips above at full
        // height (y = 94, 62 px below the 32 px top bar).
        let stack_row5 = popover_positioner(
            Rectangle::new((116, 548).into(), (88, 88).into()),
            (410, 454),
            Anchor::Bottom,
            Gravity::Bottom,
            stack_hints,
        );
        let (placed, target) = place_popup_on_output(stack_row5, output, bounds, root, true);
        assert!(top_bar_zone.contains_rect(placed));
        assert_eq!(placed, Rectangle::new((12, 94).into(), (410, 454).into()));
        assert_eq!(target, Rectangle::new((12, 44).into(), (1256, 664).into()));

        // Same behavior on Layer::Bottom (used by desktop layers).
        assert_eq!(
            layer_popup_bounds(output, Layer::Bottom, top_bar_zone),
            top_bar_zone
        );

        // 2. Desktop right-click near the bottom with a 48 px bottom bar
        // (zone y = 0..672): opens above the bottom bar, and keeps the 12 px X
        // gap near the right edge.
        let bottom_bar_zone = Rectangle::new((0, 0).into(), (1280, 672).into());
        let bounds = layer_popup_bounds(output, Layer::Background, bottom_bar_zone);
        assert_eq!(bounds, bottom_bar_zone);
        let menu_pos = popover_positioner(
            Rectangle::new((1279, 670).into(), (1, 1).into()),
            (220, 160),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, target) = place_popup_on_output(menu_pos, output, bounds, root, true);
        assert!(bottom_bar_zone.contains_rect(placed));
        assert_eq!(
            placed,
            Rectangle::new((1048, 510).into(), (220, 160).into())
        );
        assert_eq!(target, Rectangle::new((12, 0).into(), (1256, 672).into()));

        // 3. Degenerate or hostile exclusive zones fall back to the full output.
        let mut negative_w = Rectangle::new((0, 0).into(), (100, 720).into());
        negative_w.size.w = -5000;
        for bad in [
            Rectangle::new((0, 0).into(), (0, 0).into()),
            negative_w,
            Rectangle::new((0, 0).into(), (50, 50).into()),
            Rectangle::new((-10, 0).into(), (1280, 720).into()),
            Rectangle::new((100, 0).into(), (1280, 720).into()),
        ] {
            assert_eq!(layer_popup_bounds(output, Layer::Background, bad), output);
        }

        // 4. Top and Overlay layer popups ignore the non-exclusive zone and
        // keep the full output target unchanged.
        let dual_bar_zone = Rectangle::new((0, 32).into(), (1280, 640).into());
        assert_eq!(
            layer_popup_bounds(output, Layer::Top, dual_bar_zone),
            output
        );
        assert_eq!(
            layer_popup_bounds(output, Layer::Overlay, dual_bar_zone),
            output
        );
        let qs_pos = popover_positioner(
            Rectangle::new((1186, 0).into(), (86, 32).into()),
            (410, 477),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let top_bounds = layer_popup_bounds(output, Layer::Top, dual_bar_zone);
        let (placed, target) = place_popup_geometry(qs_pos, top_bounds, root, true);
        assert_eq!(placed, Rectangle::new((858, 32).into(), (410, 477).into()));
        assert_eq!(target, Rectangle::new((12, 12).into(), (1256, 696).into()));
    }

    #[test]
    fn zone_popups_fall_back_to_the_output_per_axis_when_the_zone_cannot_hold_them() {
        let root = Point::<i32, Logical>::from((0, 0));
        let output = Rectangle::new((0, 0).into(), (1280, 720).into());
        let on_output = |r: Rectangle<i32, Logical>, o: Rectangle<i32, Logical>| {
            r.loc.x >= o.loc.x
                && r.loc.y >= o.loc.y
                && r.loc.x + r.size.w <= o.loc.x + o.size.w
                && r.loc.y + r.size.h <= o.loc.y + o.size.h
        };

        // 1. Asthma preset: 46 px bottom bar with an 8 px bottom margin, so the
        // zone is y = 0..666 while the strip under the bar is still wallpaper.
        // A right-click there cannot fit the desktop menu inside the zone, so Y
        // falls back to the output and the menu flips above the click.
        let asthma_zone = Rectangle::new((0, 0).into(), (1280, 666).into());
        let bounds = layer_popup_bounds(output, Layer::Background, asthma_zone);
        assert_eq!(bounds, asthma_zone);
        let under_bar = popover_positioner(
            Rectangle::new((640, 716).into(), (1, 1).into()),
            (220, 160),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, _) = place_popup_on_output(under_bar, output, bounds, root, true);
        assert!(on_output(placed, output), "{placed:?}");
        assert_eq!(placed, Rectangle::new((530, 556).into(), (220, 160).into()));

        // Bottom-left corner beside the bar: X keeps the zone's 12 px gap, Y
        // falls back to the output.
        let corner = popover_positioner(
            Rectangle::new((5, 690).into(), (1, 1).into()),
            (220, 160),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, target) = place_popup_on_output(corner, output, bounds, root, true);
        assert!(on_output(placed, output), "{placed:?}");
        assert_eq!(placed, Rectangle::new((12, 530).into(), (220, 160).into()));
        assert_eq!(target.loc.x, 12);
        assert_eq!(target.size.w, 1256);

        // 2. Hostile zone at the 200 px height floor: a client reserving 520 px
        // at the top leaves y = 520..720. A 300 px menu at y = 650 flips above
        // the click on the output instead of running off the bottom.
        let short_zone = Rectangle::new((0, 520).into(), (1280, 200).into());
        let bounds = layer_popup_bounds(output, Layer::Background, short_zone);
        assert_eq!(bounds, short_zone);
        let tall_menu = popover_positioner(
            Rectangle::new((640, 650).into(), (1, 1).into()),
            (220, 300),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, _) = place_popup_on_output(tall_menu, output, bounds, root, true);
        assert!(on_output(placed, output), "{placed:?}");
        assert_eq!(placed, Rectangle::new((530, 350).into(), (220, 300).into()));

        // Hostile zone at the 320 px width floor: x = 960..1280. A 410 px
        // SlideX popover cannot fit, so X slides on the output and Y keeps the
        // zone result.
        let narrow_zone = Rectangle::new((960, 0).into(), (320, 720).into());
        let bounds = layer_popup_bounds(output, Layer::Background, narrow_zone);
        assert_eq!(bounds, narrow_zone);
        let wide_menu = popover_positioner(
            Rectangle::new((1100, 300).into(), (1, 1).into()),
            (410, 200),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, _) = place_popup_on_output(wide_menu, output, bounds, root, true);
        assert!(on_output(placed, output), "{placed:?}");
        assert_eq!(placed, Rectangle::new((858, 301).into(), (410, 200).into()));

        // 3. Short screen: 1024x640 with a 32 px top bar. A 340 px menu at
        // y = 350 overflows the bottom, and the flip to y = 10 would cross the
        // bar, so the zone rejects both. The output accepts the flip.
        let small = Rectangle::new((0, 0).into(), (1024, 640).into());
        let small_zone = Rectangle::new((0, 32).into(), (1024, 608).into());
        let bounds = layer_popup_bounds(small, Layer::Background, small_zone);
        assert_eq!(bounds, small_zone);
        let menu = popover_positioner(
            Rectangle::new((500, 350).into(), (1, 1).into()),
            (220, 340),
            Anchor::Bottom,
            Gravity::Bottom,
            GTK_VERTICAL_HINTS,
        );
        let (placed, _) = place_popup_on_output(menu, small, bounds, root, true);
        assert!(on_output(placed, small), "{placed:?}");
        assert_eq!(placed, Rectangle::new((390, 10).into(), (220, 340).into()));

        // 4. Zones are output-local, bounds are global: an output at x = 1920
        // with a 32 px top bar.
        let second = Rectangle::new((1920, 0).into(), (1280, 720).into());
        let zone = Rectangle::new((0, 32).into(), (1280, 688).into());
        assert_eq!(
            layer_popup_bounds(second, Layer::Background, zone),
            Rectangle::new((1920, 32).into(), (1280, 688).into())
        );
    }
}

#[cfg(test)]
mod activation_tests;
#[cfg(test)]
mod fullscreen_tests;
#[cfg(test)]
mod interrupted_tests;
