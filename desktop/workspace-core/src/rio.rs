//! Rio mode: Plan 9's window management on top of the floating layout.
//!
//! Super + right button opens rio's button-3 menu where the pointer is: New, New
//! Terminal, Resize, Move, Delete, Hide, then one entry per hidden window. New
//! sweeps a rectangle (press, drag, release) and opens a "New window" placeholder
//! in it, so the app is picked after the window exists, the way rio starts a
//! shell in the swept rectangle. Resize, Move, Delete and Hide first ask for a
//! window with a click, then act on it. Everything happens inside one pointer
//! grab ([`crate::grabs::RioGrab`]) that walks these phases and ends when the
//! interaction completes or is cancelled with Escape.
//!
//! Rio is a workspace layout kind ([`LayoutKind::Rio`]) that places windows like
//! the floating layout; this module only adds the menu and the sweeps.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::desktop::Window;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Scale, Transform};

use crate::layout::LayoutKind;
use crate::overlay::OverlayElement;
use crate::state::WorkspaceCore;

/// Menu row height, width, padding and font, in logical pixels.
const ITEM_H: i32 = 28;
const MENU_W: i32 = 220;
const PAD: i32 = 6;
const FONT_PX: f32 = 14.0;
/// rio refuses very small sweeps; so does this.
const MIN_SWEEP: (i32, i32) = (100, 60);
/// A swept rectangle waits this long for the placeholder it opened.
const SWEEP_WAIT: Duration = Duration::from_secs(20);
/// Outline thickness of the sweep rectangle.
const OUTLINE: i32 = 2;

// rio's palette: a pale menu with the current-window greygreen for the hover row,
// and the red sweep outline.
const MENU_BG: [f32; 4] = [0.93, 0.93, 0.87, 0.98];
const MENU_HOVER: [f32; 4] = [0.33, 0.67, 0.67, 1.0];
const MENU_TEXT: [u8; 3] = [24, 24, 24];
const SWEEP_LINE: [f32; 4] = [0.85, 0.10, 0.10, 1.0];
const SWEEP_FILL: [f32; 4] = [1.0, 1.0, 1.0, 0.18];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RioAction {
    New,
    NewTerminal,
    Resize,
    Move,
    /// Not a menu row: [`crate::forceclose`] waits for its click here.
    ForceClose,
    Delete,
    Hide,
    /// Bring a hidden window back (its `Windows1` id).
    Unhide(u32),
}

#[derive(Clone, Debug)]
pub struct RioMenuItem {
    pub label: String,
    pub action: RioAction,
}

#[derive(Clone, Debug)]
pub struct RioMenu {
    /// Top-left corner, global logical (clamped into the pointer's output).
    pub origin: Point<i32, Logical>,
    pub items: Vec<RioMenuItem>,
    pub hover: Option<usize>,
    /// The release of the opening press has gone by. Until then a release on no
    /// row keeps the menu open, so a plain right click followed by a left click
    /// on a row works, as in rio; after it, a release on no row dismisses.
    pub armed: bool,
}

impl RioMenu {
    pub fn rect(&self) -> Rectangle<i32, Logical> {
        Rectangle::new(
            self.origin,
            (MENU_W, self.items.len() as i32 * ITEM_H + 2 * PAD).into(),
        )
    }

    pub fn row_rect(&self, i: usize) -> Rectangle<i32, Logical> {
        Rectangle::new(
            (self.origin.x + PAD, self.origin.y + PAD + i as i32 * ITEM_H).into(),
            (MENU_W - 2 * PAD, ITEM_H).into(),
        )
    }

    pub fn hit(&self, pos: Point<f64, Logical>) -> Option<usize> {
        let p: Point<i32, Logical> = (pos.x.floor() as i32, pos.y.floor() as i32).into();
        (0..self.items.len()).find(|&i| self.row_rect(i).contains(p))
    }
}

/// What a sweep is for.
#[derive(Clone, Debug)]
pub enum SweepPurpose {
    New,
    NewTerminal,
    Resize(Window),
}

#[derive(Clone, Debug)]
pub enum RioPhase {
    Menu(RioMenu),
    /// Waiting for a click on the window to act on.
    Pick(RioAction),
    /// Sweeping a rectangle; `anchor` is set once the button went down.
    Sweep {
        purpose: SweepPurpose,
        anchor: Option<Point<f64, Logical>>,
        current: Point<f64, Logical>,
    },
    /// rio's Move: the picked window follows the pointer until the button lifts.
    Moving {
        window: Window,
        start: Point<f64, Logical>,
        initial: Point<i32, Logical>,
    },
}

/// A swept rectangle waiting for the placeholder it spawned to map.
#[derive(Clone, Debug)]
pub struct PendingSweep {
    pub rect: Rectangle<i32, Logical>,
    pub since: Instant,
    /// The placeholder process this sweep spawned: the run script execs gjs, so
    /// the window's client pid is this pid, and no other placeholder can take
    /// the rectangle.
    pub pid: u32,
}

pub struct RioState {
    pub phase: Option<RioPhase>,
    /// The buttons held inside the grab, each with the device it came from. The
    /// grab took those presses with a cleared focus, so no client saw them; when
    /// Escape drops the grab, their releases must not reach one.
    pub held: Vec<(String, u32)>,
    /// Swept rectangles whose placeholders have not mapped yet, oldest first: each
    /// placeholder maps in the order it was spawned and takes the oldest one.
    pub pending_sweeps: VecDeque<PendingSweep>,
    /// Rasterised labels, keyed by text; the menu's rows never change while open.
    labels: HashMap<String, MemoryRenderBuffer>,
    bg: SolidColorBuffer,
    hover: SolidColorBuffer,
    outline: [SolidColorBuffer; 4],
    fill: SolidColorBuffer,
}

impl Default for RioState {
    fn default() -> Self {
        Self {
            phase: None,
            held: Vec::new(),
            pending_sweeps: VecDeque::new(),
            labels: HashMap::new(),
            bg: SolidColorBuffer::new((0, 0), MENU_BG),
            hover: SolidColorBuffer::new((0, 0), MENU_HOVER),
            outline: [
                SolidColorBuffer::new((0, 0), SWEEP_LINE),
                SolidColorBuffer::new((0, 0), SWEEP_LINE),
                SolidColorBuffer::new((0, 0), SWEEP_LINE),
                SolidColorBuffer::new((0, 0), SWEEP_LINE),
            ],
            fill: SolidColorBuffer::new((0, 0), SWEEP_FILL),
        }
    }
}

/// The rectangle between two sweep corners, in whichever order they were given.
pub fn sweep_rect(a: Point<f64, Logical>, b: Point<f64, Logical>) -> Rectangle<i32, Logical> {
    let x0 = a.x.min(b.x).round() as i32;
    let y0 = a.y.min(b.y).round() as i32;
    let x1 = a.x.max(b.x).round() as i32;
    let y1 = a.y.max(b.y).round() as i32;
    Rectangle::new((x0, y0).into(), ((x1 - x0).max(0), (y1 - y0).max(0)).into())
}

/// rio's rule: a sweep too small to hold anything creates nothing.
pub fn sweep_is_big_enough(rect: Rectangle<i32, Logical>) -> bool {
    rect.size.w >= MIN_SWEEP.0 && rect.size.h >= MIN_SWEEP.1
}

/// A window's title, for the hidden-window entries.
fn title_of(window: &Window) -> Option<String> {
    let toplevel = window.toplevel()?;
    smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .and_then(|d| d.lock().ok().and_then(|d| d.title.clone()))
    })
}

/// Shorten a label for a menu row, the way rio's `shortlabel` does.
fn short_label(s: &str) -> String {
    const MAX: usize = 24;
    let s = s.trim();
    if s.chars().count() <= MAX {
        return s.to_string();
    }
    let mut out: String = s.chars().take(MAX - 1).collect();
    out.push('…');
    out
}

impl WorkspaceCore {
    /// Whether the screen under `pos` runs Rio mode on the active workspace: the
    /// workspace's own kind on the main screen, the `layout.outputs` entry on
    /// another (a side screen may run Rio while the main one tiles, or the reverse).
    pub fn rio_active_at(&self, pos: Point<f64, Logical>) -> bool {
        let Some(ws) = self.workspaces.get(self.active_workspace) else {
            return false;
        };
        let out = self.output_name_at(pos);
        self.kind_for_output(self.active_workspace, ws.kind, &out) == LayoutKind::Rio
    }

    pub fn rio_interaction_active(&self) -> bool {
        self.rio.phase.is_some()
    }

    /// Whether the layer surface holding keyboard focus sits in the Top or Overlay
    /// layer (the launcher, a bar's popover): those own the pointer's press. The
    /// wallpaper and other background layers do not.
    pub fn focused_layer_is_chrome(&self) -> bool {
        use smithay::wayland::shell::wlr_layer::Layer;
        let Some(surface) = self.focused_layer.as_ref().filter(|s| s.alive()) else {
            return false;
        };
        self.space.outputs().any(|o| {
            let map = smithay::desktop::layer_map_for_output(o);
            map.layer_for_surface(surface, smithay::desktop::WindowSurfaceType::ALL)
                .is_some_and(|l| matches!(l.layer(), Layer::Top | Layer::Overlay))
        })
    }

    /// Open the menu at `at`. The caller sets the [`crate::grabs::RioGrab`].
    pub fn rio_open_menu(&mut self, at: Point<f64, Logical>) {
        let mut items = vec![
            RioMenuItem {
                label: "New".into(),
                action: RioAction::New,
            },
            RioMenuItem {
                label: "New Terminal".into(),
                action: RioAction::NewTerminal,
            },
            RioMenuItem {
                label: "Resize".into(),
                action: RioAction::Resize,
            },
            RioMenuItem {
                label: "Move".into(),
                action: RioAction::Move,
            },
            RioMenuItem {
                label: "Delete".into(),
                action: RioAction::Delete,
            },
            RioMenuItem {
                label: "Hide".into(),
                action: RioAction::Hide,
            },
        ];
        // Hidden windows of this workspace, newest last, like rio's menu tail.
        let ws_id = self
            .workspaces
            .get(self.active_workspace)
            .map(|w| w.stable_id);
        for m in self
            .minimized
            .iter()
            .filter(|m| Some(m.workspace_id) == ws_id)
        {
            if !m.window.alive() {
                continue;
            }
            let Some(id) = crate::layout::window_state(&m.window).map(|s| s.id as u32) else {
                continue;
            };
            let label = title_of(&m.window)
                .filter(|t| !t.trim().is_empty())
                .or_else(|| crate::layout::app_id_of(&m.window))
                .unwrap_or_else(|| "Window".to_string());
            items.push(RioMenuItem {
                label: short_label(&label),
                action: RioAction::Unhide(id),
            });
        }
        // Keep the menu inside the screen it opened on. The origin floors the
        // pointer position exactly as `hit` and the press test do: rounding up
        // put an opening press at y.6 one pixel above its own menu, and the grab
        // ended on the spot (VM finding).
        let h = items.len() as i32 * ITEM_H + 2 * PAD;
        let mut origin: Point<i32, Logical> = (at.x.floor() as i32, at.y.floor() as i32).into();
        if let Some(geo) = self
            .space
            .outputs()
            .find(|o| {
                self.space
                    .output_geometry(o)
                    .is_some_and(|g| g.to_f64().contains(at))
            })
            .and_then(|o| self.space.output_geometry(o))
        {
            origin.x = origin.x.min(geo.loc.x + geo.size.w - MENU_W).max(geo.loc.x);
            origin.y = origin.y.min(geo.loc.y + geo.size.h - h).max(geo.loc.y);
        }
        let menu = RioMenu {
            origin,
            items,
            hover: None,
            armed: false,
        };
        let hover = menu.hit(at);
        self.rio.phase = Some(RioPhase::Menu(RioMenu { hover, ..menu }));
        self.queue_redraw();
    }

    /// Pointer moved while the Rio grab is held.
    pub fn rio_motion(&mut self, pos: Point<f64, Logical>) {
        match self.rio.phase.as_mut() {
            Some(RioPhase::Menu(menu)) => {
                let hit = menu.hit(pos);
                if hit != menu.hover {
                    menu.hover = hit;
                    self.queue_redraw();
                }
            }
            Some(RioPhase::Sweep {
                anchor: Some(_),
                current,
                ..
            }) => {
                *current = pos;
                self.queue_redraw();
            }
            Some(RioPhase::Moving {
                window,
                start,
                initial,
            }) => {
                if !window.alive() {
                    self.rio.phase = None;
                    return;
                }
                let delta = pos - *start;
                let loc = (initial.to_f64() + delta).to_i32_round();
                let window = window.clone();
                self.space.map_element(window.clone(), loc, true);
                // Moved without a commit: the scale follows the screen now.
                self.update_preferred_scale_of(&window);
                self.queue_redraw();
            }
            Some(RioPhase::Pick(RioAction::ForceClose)) => self.force_close_hover(pos),
            _ => {}
        }
    }

    /// A button changed while the Rio grab is held; `any_down` says whether any
    /// button is still held after it. Ends the interaction (the grab checks
    /// `phase` afterwards) once it is complete or cancelled.
    pub fn rio_button(
        &mut self,
        pressed: bool,
        any_down: bool,
        pos: Point<f64, Logical>,
        left: bool,
    ) {
        let Some(phase) = self.rio.phase.take() else {
            return;
        };
        match phase {
            RioPhase::Menu(menu) => {
                if pressed {
                    // The opening press itself always keeps the menu; afterwards a
                    // press outside dismisses it and one inside waits for the release.
                    let p: Point<i32, Logical> =
                        (pos.x.floor() as i32, pos.y.floor() as i32).into();
                    if !menu.armed || menu.rect().contains(p) {
                        self.rio.phase = Some(RioPhase::Menu(menu));
                    }
                    return;
                }
                match menu.hit(pos).map(|i| menu.items[i].action.clone()) {
                    Some(action) => self.rio_select(action),
                    None if !menu.armed => {
                        // The opening press let go on no row: the menu stays for a click.
                        self.rio.phase = Some(RioPhase::Menu(RioMenu {
                            armed: true,
                            ..menu
                        }));
                    }
                    None => {}
                }
            }
            RioPhase::Pick(action) => {
                if !pressed {
                    // The release of the click that picked the menu row: keep waiting.
                    self.rio.phase = Some(RioPhase::Pick(action));
                    return;
                }
                if action == RioAction::ForceClose {
                    if self.force_close_press(left, pos) {
                        self.rio.phase = Some(RioPhase::Pick(action));
                    } else {
                        self.rio_swallow_held();
                        self.rio_end();
                    }
                    return;
                }
                let Some((window, _)) = self.window_under(pos).map(|(w, l)| (w.clone(), l)) else {
                    return; // clicked on nothing: rio cancels
                };
                let Some(id) = crate::layout::window_state(&window).map(|s| s.id as u32) else {
                    return;
                };
                // A fullscreen window stays on its screen, as with the other ways to
                // move and resize.
                if matches!(action, RioAction::Resize | RioAction::Move)
                    && crate::layout::is_fullscreen(&window)
                {
                    return;
                }
                match action {
                    RioAction::Resize => {
                        self.rio.phase = Some(RioPhase::Sweep {
                            purpose: SweepPurpose::Resize(window),
                            anchor: None,
                            current: pos,
                        });
                    }
                    RioAction::Move => {
                        // The user places it now; a pending dialog centre must not undo it.
                        self.cancel_pending_centre(&window);
                        self.forget_away(&window);
                        let initial = self.space.element_location(&window).unwrap_or_default();
                        self.space.raise_element(&window, true);
                        self.rio.phase = Some(RioPhase::Moving {
                            window,
                            start: pos,
                            initial,
                        });
                    }
                    // Closing and hiding refresh pointer focus or drop the grab, which
                    // must not happen inside this grab's own button callback: an idle
                    // runs them once the dispatch is over.
                    RioAction::Delete => {
                        let handle = self.loop_handle.clone();
                        handle.insert_idle(move |data| data.state.close_window_by_id(id));
                    }
                    RioAction::Hide => {
                        let handle = self.loop_handle.clone();
                        handle.insert_idle(move |data| {
                            data.state.minimize_window(&window);
                        });
                    }
                    _ => {}
                }
            }
            RioPhase::Sweep {
                purpose,
                anchor,
                current,
            } => {
                match anchor {
                    None if pressed => {
                        self.rio.phase = Some(RioPhase::Sweep {
                            purpose,
                            anchor: Some(pos),
                            current: pos,
                        });
                    }
                    None => {
                        // The release of the picking click: keep waiting for the sweep.
                        self.rio.phase = Some(RioPhase::Sweep {
                            purpose,
                            anchor,
                            current,
                        });
                    }
                    Some(a) if !pressed && !any_down => {
                        let rect = sweep_rect(a, pos);
                        if sweep_is_big_enough(rect) {
                            self.rio_sweep_done(purpose, rect);
                        }
                    }
                    Some(a) => {
                        self.rio.phase = Some(RioPhase::Sweep {
                            purpose,
                            anchor: Some(a),
                            current,
                        });
                    }
                }
            }
            RioPhase::Moving {
                window,
                start,
                initial,
            } => {
                // A second button going up and down mid-drag changes nothing; the
                // drag ends when the last button lifts, and the window stays put.
                if pressed || any_down {
                    self.rio.phase = Some(RioPhase::Moving {
                        window,
                        start,
                        initial,
                    });
                } else {
                    self.rio_hand_over_after_move(window);
                }
            }
        }
        if self.rio.phase.is_none() {
            // The button that picked the window is still down.
            self.rio_swallow_held();
            self.rio_end();
        } else {
            self.rio_cursor();
        }
        self.queue_redraw();
    }

    fn rio_select(&mut self, action: RioAction) {
        match action {
            RioAction::New => {
                self.rio.phase = Some(RioPhase::Sweep {
                    purpose: SweepPurpose::New,
                    anchor: None,
                    current: (0.0, 0.0).into(),
                });
            }
            RioAction::NewTerminal => {
                self.rio.phase = Some(RioPhase::Sweep {
                    purpose: SweepPurpose::NewTerminal,
                    anchor: None,
                    current: (0.0, 0.0).into(),
                });
            }
            RioAction::Resize
            | RioAction::Move
            | RioAction::ForceClose
            | RioAction::Delete
            | RioAction::Hide => {
                self.rio.phase = Some(RioPhase::Pick(action));
            }
            RioAction::Unhide(id) => {
                let handle = self.loop_handle.clone();
                handle.insert_idle(move |data| {
                    data.state.restore_window_by_id(id);
                });
            }
        }
    }

    fn rio_sweep_done(&mut self, purpose: SweepPurpose, rect: Rectangle<i32, Logical>) {
        match purpose {
            SweepPurpose::New | SweepPurpose::NewTerminal => {
                let launch = matches!(purpose, SweepPurpose::NewTerminal).then_some("terminal");
                // Only a placeholder that really started can claim the rectangle.
                if let Some(pid) = self.spawn_placeholder(launch) {
                    self.rio.pending_sweeps.push_back(PendingSweep {
                        rect,
                        since: Instant::now(),
                        pid,
                    });
                }
            }
            // From an idle: this runs inside the pointer's dispatch, where an arrange
            // must not touch the pointer.
            SweepPurpose::Resize(window) => {
                let _ = self.loop_handle.insert_idle(move |data| {
                    if window.alive() && data.state.space.elements().any(|w| *w == window) {
                        data.state.float_window_at(&window, rect);
                    }
                });
            }
        }
    }

    /// Put a floating window exactly into `rect`. A maximised or fullscreen window
    /// drops that state first: under it a client ignores the configure's size.
    fn place_window_at(&mut self, window: &Window, rect: Rectangle<i32, Logical>) {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        // A placement the user swept wins over a pending dialog centre.
        self.cancel_pending_centre(window);
        self.forget_away(window);
        self.space.map_element(window.clone(), rect.loc, true);
        self.update_preferred_scale_of(window);
        crate::layout::set_premaximize_geometry(window, None);
        if let Some(t) = window.toplevel() {
            t.with_pending_state(|state| {
                crate::layout::set_tiled_states(state, false);
                state.states.unset(XdgState::Maximized);
                state.states.unset(XdgState::Fullscreen);
                state.size = Some(rect.size);
            });
            t.send_pending_configure();
        }
        crate::layout::set_placement(window, crate::layout::Placement::Floating);
        self.queue_redraw();
    }

    /// The placeholder a sweep opened just mapped: give it the swept rectangle.
    pub fn try_place_swept(&mut self, window: &Window) {
        self.rio
            .pending_sweeps
            .retain(|p| p.since.elapsed() <= SWEEP_WAIT);
        if self.rio.pending_sweeps.is_empty() || !window.alive() {
            return;
        }
        if crate::layout::app_id_of(window).as_deref() != Some("org.workspacedesktop.Placeholder") {
            return;
        }
        // The rectangle belongs to the placeholder process that was spawned for it.
        let dh = self.display_handle.clone();
        let pid = window
            .toplevel()
            .and_then(|t| dh.get_client(t.wl_surface().id()).ok())
            .and_then(|c| c.get_credentials(&dh).ok())
            .map(|c| c.pid as u32);
        let Some(idx) = self
            .rio
            .pending_sweeps
            .iter()
            .position(|p| Some(p.pid) == pid)
        else {
            return;
        };
        let Some(pending) = self.rio.pending_sweeps.remove(idx) else {
            return;
        };
        let rect = pending.rect;
        self.float_window_at(window, rect);
        tracing::info!(?rect, "rio: placed a swept placeholder");
    }

    /// Float `window` wherever its layout put it, then place it.
    fn float_window_at(&mut self, window: &Window, rect: Rectangle<i32, Logical>) {
        // It can have gone fullscreen during the sweep.
        if crate::layout::is_fullscreen(window) {
            return;
        }
        let out = self.layout_output_for_window(window);
        if !self.window_floats(window) {
            let w = window.clone();
            self.with_layout_on(&out, |layout, space, area| {
                layout.toggle_float(space, area, &w)
            });
            // A mode with nothing but tiles keeps the window in its tile.
            if !self.window_floats(window) {
                return;
            }
        }
        self.place_window_at(window, rect);
        self.arrange_all();
        // The rectangle can be on another screen. One with nothing but tiles has just
        // given the window a tile.
        if self.window_floats(window) {
            self.place_window_at(window, rect);
        }
    }

    /// The grab ends with a button down. No app saw the press, so none may see
    /// the release.
    pub(crate) fn rio_swallow_held(&mut self) {
        for held in std::mem::take(&mut self.rio.held) {
            self.swallowed_buttons.insert(held);
        }
    }

    pub(crate) fn rio_cursor(&mut self) {
        let icon = match self.rio.phase {
            Some(RioPhase::Pick(_)) | Some(RioPhase::Sweep { .. }) => Some(CursorIcon::Crosshair),
            Some(RioPhase::Moving { .. }) => Some(CursorIcon::Move),
            _ => None,
        };
        self.cursor_status = match icon {
            Some(i) => CursorImageStatus::Named(i),
            None => CursorImageStatus::default_named(),
        };
        self.screencopy_cursor_image_changed();
    }

    /// The grab ended (done or cancelled): clear everything the menu showed.
    pub fn rio_end(&mut self) {
        // A Move cut short (Escape, a workspace switch) leaves the window where the
        // pointer took it, so it needs the same hand-over as a finished one.
        if let Some(RioPhase::Moving { window, .. }) = self.rio.phase.take() {
            self.rio_hand_over_after_move(window);
        }
        self.force_close_end();
        self.rio.held.clear();
        self.rio.labels.clear();
        self.cursor_status = CursorImageStatus::default_named();
        self.screencopy_cursor_image_changed();
        self.queue_redraw();
    }

    /// A Move ended: hand `window` to the layout of the screen it now sits on, as
    /// a released `MoveSurfaceGrab` does. A window moved off a Rio screen, whose
    /// layout tracks nothing, onto a Mixed or tiled one was otherwise owned by no
    /// layout, so the next drag took it for a tile and snapped it back. From an
    /// idle: this runs inside the pointer's dispatch (see `end_floating_move`).
    fn rio_hand_over_after_move(&mut self, window: Window) {
        let _ = self.loop_handle.insert_idle(move |d| {
            d.state.end_floating_move(&window, None, false);
        });
    }

    /// Escape: drop the grab; its `unset` calls [`Self::rio_end`].
    pub fn rio_cancel(&mut self) {
        if self.rio.phase.is_none() {
            return;
        }
        // The grab's `unset` moves the buttons still held into the swallowed set.
        self.cancel_pointer_grab();
        self.rio_end();
    }

    /// Spawn the "New window" placeholder; `launch` names an app to open right
    /// away (`terminal`). Returns the child's pid, which is also the pid of the
    /// window it will map (the run script execs gjs).
    pub fn spawn_placeholder(&mut self, launch: Option<&str>) -> Option<u32> {
        if self.shutdown_fade_started.is_some() {
            return None;
        }
        let script = crate::state::component_script(
            "WORKSPACE_PLACEHOLDER",
            "workspace-placeholder/run-placeholder.sh",
        );
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(&script) {
            Ok(m) if m.is_file() && m.permissions().mode() & 0o111 != 0 => {}
            Ok(_) => {
                tracing::warn!(
                    ?script,
                    "placeholder is not an executable file; not spawning"
                );
                return None;
            }
            Err(e) => {
                tracing::warn!(?script, error = %e, "placeholder not found; not spawning");
                return None;
            }
        }
        let mut command = std::process::Command::new(&script);
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        crate::state::apply_gjs_glibc_tunables(&mut command);
        crate::state::usual_memory_score(&mut command);
        if let Some(l) = launch {
            command.arg("--launch").arg(l);
        }
        self.reap_placeholders();
        match command.spawn() {
            Ok(child) => {
                let pid = child.id();
                // Its own list: the launcher's list is what `toggle_launcher` signals
                // and what stops a second launcher from spawning.
                let first = self.placeholder_children.is_empty();
                self.placeholder_children.push(child);
                // One slow repeating reaper while any placeholder is alive, so one
                // that exits later is never left a zombie until the next sweep. A
                // second placeholder joins the timer that is already running.
                if first {
                    let timer = smithay::reexports::calloop::timer::Timer::from_duration(
                        Duration::from_millis(800),
                    );
                    let _ = self.loop_handle.insert_source(timer, |_, _, data| {
                        data.state.reap_placeholders();
                        if data.state.placeholder_children.is_empty() {
                            smithay::reexports::calloop::timer::TimeoutAction::Drop
                        } else {
                            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(
                                Duration::from_secs(5),
                            )
                        }
                    });
                }
                Some(pid)
            }
            Err(e) => {
                tracing::warn!(?script, error = %e, "failed to spawn the placeholder");
                None
            }
        }
    }

    /// Reap placeholder processes that have exited; the rest are checked again on
    /// the next spawn or timer.
    pub fn reap_placeholders(&mut self) {
        self.placeholder_children
            .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));
    }
}

/// Build the Rio overlay (menu or sweep rectangle) in global logical coordinates.
pub fn rio_elements(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    scale: f64,
) -> Vec<OverlayElement> {
    let sscale = Scale::from(scale);
    let mut out = Vec::new();
    let WorkspaceCore {
        rio, text_renderer, ..
    } = state;
    match rio.phase.as_ref() {
        Some(RioPhase::Menu(menu)) => {
            let rect = menu.rect();
            // Labels above the hover row above the background.
            for (i, item) in menu.items.iter().enumerate() {
                let row = menu.row_rect(i);
                let key = item.label.clone();
                let text = &mut *text_renderer;
                let buf = rio.labels.entry(key).or_insert_with(|| {
                    let rgba = text.rasterize(
                        &item.label,
                        row.size.w - 2 * PAD,
                        ITEM_H,
                        FONT_PX,
                        MENU_TEXT,
                        false,
                    );
                    MemoryRenderBuffer::from_slice(
                        &rgba,
                        Fourcc::Abgr8888,
                        (row.size.w - 2 * PAD, ITEM_H),
                        1,
                        Transform::Normal,
                        None,
                    )
                });
                let loc: Point<i32, Logical> = (row.loc.x + PAD, row.loc.y).into();
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc.to_physical_precise_round(sscale),
                    buf,
                    Some(1.0),
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(OverlayElement::Memory(e.into()));
                }
            }
            if let Some(i) = menu.hover {
                let row = menu.row_rect(i);
                rio.hover.update(row.size, MENU_HOVER);
                out.push(OverlayElement::Solid(SolidColorRenderElement::from_buffer(
                    &rio.hover,
                    row.loc.to_physical_precise_round(sscale),
                    sscale,
                    1.0,
                    Kind::Unspecified,
                )));
            }
            rio.bg.update(rect.size, MENU_BG);
            out.push(OverlayElement::Solid(SolidColorRenderElement::from_buffer(
                &rio.bg,
                rect.loc.to_physical_precise_round(sscale),
                sscale,
                1.0,
                Kind::Unspecified,
            )));
        }
        Some(RioPhase::Sweep {
            anchor: Some(a),
            current,
            ..
        }) => {
            let rect = sweep_rect(*a, *current);
            if rect.size.w <= 0 || rect.size.h <= 0 {
                return out;
            }
            let edges = [
                Rectangle::new(rect.loc, (rect.size.w, OUTLINE).into()),
                Rectangle::new(
                    (rect.loc.x, rect.loc.y + rect.size.h - OUTLINE).into(),
                    (rect.size.w, OUTLINE).into(),
                ),
                Rectangle::new(rect.loc, (OUTLINE, rect.size.h).into()),
                Rectangle::new(
                    (rect.loc.x + rect.size.w - OUTLINE, rect.loc.y).into(),
                    (OUTLINE, rect.size.h).into(),
                ),
            ];
            for (buf, edge) in rio.outline.iter_mut().zip(edges) {
                buf.update(edge.size, SWEEP_LINE);
                out.push(OverlayElement::Solid(SolidColorRenderElement::from_buffer(
                    buf,
                    edge.loc.to_physical_precise_round(sscale),
                    sscale,
                    1.0,
                    Kind::Unspecified,
                )));
            }
            rio.fill.update(rect.size, SWEEP_FILL);
            out.push(OverlayElement::Solid(SolidColorRenderElement::from_buffer(
                &rio.fill,
                rect.loc.to_physical_precise_round(sscale),
                sscale,
                1.0,
                Kind::Unspecified,
            )));
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweeps_normalise_and_refuse_tiny_rectangles() {
        let r = sweep_rect((300.0, 200.0).into(), (100.0, 50.0).into());
        assert_eq!(r, Rectangle::new((100, 50).into(), (200, 150).into()));
        assert!(sweep_is_big_enough(r));
        assert!(!sweep_is_big_enough(sweep_rect(
            (0.0, 0.0).into(),
            (99.0, 400.0).into()
        )));
        assert!(!sweep_is_big_enough(sweep_rect(
            (0.0, 0.0).into(),
            (400.0, 59.0).into()
        )));
        assert!(sweep_is_big_enough(sweep_rect(
            (0.0, 0.0).into(),
            (100.0, 60.0).into()
        )));
    }

    #[test]
    fn menu_rows_hit_test_in_order() {
        let menu = RioMenu {
            origin: (10, 20).into(),
            items: (0..3)
                .map(|i| RioMenuItem {
                    label: format!("row {i}"),
                    action: RioAction::New,
                })
                .collect(),
            hover: None,
            armed: false,
        };
        assert_eq!(menu.rect().size.h, 3 * ITEM_H + 2 * PAD);
        assert_eq!(menu.hit((15.0, 21.0).into()), None, "padding is not a row");
        assert_eq!(menu.hit((20.0, (20 + PAD + 1) as f64).into()), Some(0));
        assert_eq!(
            menu.hit((20.0, (20 + PAD + ITEM_H + 1) as f64).into()),
            Some(1)
        );
        assert_eq!(
            menu.hit((20.0, (20 + PAD + 2 * ITEM_H + 1) as f64).into()),
            Some(2)
        );
        assert_eq!(
            menu.hit((20.0, (20 + PAD + 3 * ITEM_H + 1) as f64).into()),
            None
        );
        assert_eq!(menu.hit((500.0, 30.0).into()), None);
    }

    #[test]
    fn labels_are_shortened_like_rio() {
        assert_eq!(short_label("Files"), "Files");
        let long = "A very long window title that keeps going";
        let s = short_label(long);
        assert!(s.chars().count() <= 24);
        assert!(s.ends_with('…'));
    }
}
