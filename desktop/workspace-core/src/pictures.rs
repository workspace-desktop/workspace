//! Big pictures in shared memory. Firefox and GTK 3 apps hand over their windows this way,
//! 35 MB for a big one, and copying one to the graphics card keeps this process busy for
//! 12 ms and more. When the window in use changes, such an app paints its whole window again,
//! several times in a row.
//!
//! So a big new picture waits while the overview or a switch between workspaces moves. The
//! window keeps its last picture until then, and most apps paint no further ones. Whatever is
//! copied goes over in strips: one big piece makes the driver look for new memory, which has
//! taken 70 ms.
//!
//! Smithay copies a picture when it is first drawn. For windows out of sight that is the first
//! frame of the overview, all of them at once. So they are copied before, one at a time, while
//! nothing moves.
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::{
    import_surface_tree, with_renderer_surface_state, RendererSurfaceStateUserData,
};
use smithay::backend::renderer::{buffer_dimensions, Renderer};
use smithay::backend::session::Session;
use smithay::desktop::utils::bbox_from_surface_tree;
use smithay::desktop::Window;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Buffer, Rectangle, Size};
use smithay::wayland::compositor::{
    add_blocker, get_children, get_parent, is_sync_subsurface, with_states, Barrier,
    BufferAssignment, CompositorHandler, Damage, SurfaceAttributes,
};
use smithay::wayland::shm::with_buffer_contents;
use smithay::wayland::viewporter::ViewportCachedState;

use crate::state::WorkspaceCore;

/// Pixels. The graphics card has a smaller picture in less than 2 ms.
const BIG: i64 = 1 << 20;
/// Rows of one strip, and the most strips of one piece. A picture may be one pixel wide and
/// millions of rows high.
const STRIP: i32 = 64;
const STRIPS: i32 = 128;
/// An app that names more pieces than this has them small already, or means harm.
const PIECES: usize = 16;
/// No picture waits longer than this, for example while fingers hold the overview half open.
const LONGEST: Duration = Duration::from_millis(600);
/// One window after the other, each in a frame of its own.
const NEXT: Duration = Duration::from_millis(16);
/// With many windows, the last ones do not wait for their turn any longer than this.
const LAST: Duration = Duration::from_secs(1);
/// A window out of sight is copied once it has not painted for this long.
const QUIET: Duration = Duration::from_millis(200);
/// The time between two such windows, for whatever else there is to do.
const NEXT_UNSEEN: Duration = Duration::from_millis(50);

/// A window whose new picture waits. What it commits after that comes after it: smithay keeps
/// the order.
pub(crate) struct Waiting {
    surface: WlSurface,
    client: Client,
    barrier: Barrier,
    /// The pictures behind the closed barrier. If the window closes, nobody else gives them back.
    buffers: Vec<WlBuffer>,
    since: Instant,
}

impl Waiting {
    /// For a commit of the same window: smithay takes all of them with it, and gives them back
    /// later on.
    fn let_go(&mut self) {
        self.barrier.signal();
        self.buffers.clear();
    }
}

/// The surface of the window that `surface` is in.
fn window_of(surface: &WlSurface) -> WlSurface {
    let mut window = surface.clone();
    while let Some(parent) = get_parent(&window) {
        window = parent;
    }
    window
}

/// The size of the new picture, if it is in shared memory and much of it is new.
fn big_new_picture(new: &SurfaceAttributes) -> Option<Size<i32, Buffer>> {
    let Some(BufferAssignment::NewBuffer(buffer)) = new.buffer.as_ref() else {
        return None;
    };
    with_buffer_contents(buffer, |_, _, _| ()).ok()?;
    let size = buffer_dimensions(buffer)?;
    // An app may name more than there is, or less than nothing.
    let of = |w: i32, h: i32| i64::from(w.max(0)).saturating_mul(i64::from(h.max(0)));
    let scale = i64::from(new.buffer_scale).pow(2);
    let sum = new.damage.iter().fold(0i64, |sum, damage| {
        sum.saturating_add(match damage {
            Damage::Buffer(d) => of(d.size.w, d.size.h),
            Damage::Surface(d) => of(d.size.w, d.size.h).saturating_mul(scale),
        })
    });
    (sum.min(of(size.w, size.h)) >= BIG).then_some(size)
}

/// `damage` within a picture of `size`, in strips of `rows` rows.
fn strips<Kind>(
    damage: Rectangle<i32, Kind>,
    size: Size<i32, Kind>,
    rows: i32,
) -> impl Iterator<Item = Rectangle<i32, Kind>> {
    let damage = damage.intersection(Rectangle::from_size(size));
    let rows = rows.max(size.h / STRIPS + 1);
    damage.into_iter().flat_map(move |d| {
        let end = d.loc.y + d.size.h;
        (d.loc.y..end).step_by(rows as usize).map(move |y| {
            let height = rows.min(end - y);
            Rectangle::new((d.loc.x, y).into(), (d.size.w, height).into())
        })
    })
}

/// Cuts what is new in the picture of this commit into strips. Runs before smithay takes it.
pub(crate) fn cut_into_strips(surface: &WlSurface) {
    with_states(surface, |states| {
        let mut attributes = states.cached_state.get::<SurfaceAttributes>();
        let new = attributes.current();
        let Some(size) = big_new_picture(new).filter(|_| new.damage.len() <= PIECES) else {
            return;
        };
        let scale = new.buffer_scale.max(1);
        let window = size.to_logical(scale, new.buffer_transform.into());
        let mut view = states.cached_state.get::<ViewportCachedState>();
        let view = view.current().size().is_some();
        for damage in std::mem::take(&mut new.damage) {
            match damage {
                Damage::Buffer(d) => new
                    .damage
                    .extend(strips(d, size, STRIP).map(Damage::Buffer)),
                Damage::Surface(d) if !view => new
                    .damage
                    .extend(strips(d, window, (STRIP / scale).max(1)).map(Damage::Surface)),
                damage => new.damage.push(damage),
            }
        }
    });
}

/// [`copy`] with the renderer of a nested session.
pub(crate) type Copies = Rc<dyn Fn(&WlSurface)>;

/// Copies what is new in the pictures of `surface` and those in it to the graphics card. The
/// first frame that draws them does it otherwise.
pub(crate) fn copy(renderer: &mut GlesRenderer, surface: &WlSurface) {
    if let Err(e) = import_surface_tree(renderer, surface) {
        tracing::debug!(?e, "the picture of a window out of sight was not copied");
    }
    // A picture of a new size takes the place of the old one, which only goes here or with
    // the next frame. A window out of sight brings no frame.
    let _ = renderer.cleanup_texture_cache();
}

impl WorkspaceCore {
    /// Lets a big new picture wait while the workspaces move. Runs before each commit.
    pub(crate) fn hold_big_picture(&mut self, surface: &WlSurface) {
        // What is in a window and shows its pictures together with it. If such a part closes
        // while they wait, smithay forgets the picture of the part, and the app never gets it
        // back. So such a window does not wait.
        let together = is_sync_subsurface(surface);
        if !together && get_children(surface).iter().any(is_sync_subsurface) {
            let window = window_of(surface);
            for waiting in &mut self.waiting_pictures {
                if window_of(&waiting.surface) == window {
                    waiting.let_go();
                }
            }
            return;
        }
        let waits = |w: &Waiting| w.surface == *surface && !w.barrier.is_signaled();
        let waits = self.waiting_pictures.iter().position(waits);
        if waits.is_none() && (!self.workspaces_move() || self.locked()) {
            return;
        }
        let (buffer, same_size, big) = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let new = attributes.pending();
            let buffer = match new.buffer.as_ref() {
                None => return (None, true, false),
                Some(BufferAssignment::Removed) => return (None, false, false),
                Some(BufferAssignment::NewBuffer(buffer)) => buffer.clone(),
            };
            let size = buffer_dimensions(&buffer)
                .map(|size| size.to_logical(new.buffer_scale, new.buffer_transform.into()));
            let shown = states.data_map.get::<RendererSurfaceStateUserData>();
            let shown = shown.map(|shown| shown.lock().unwrap_or_else(|e| e.into_inner()));
            let same_size = size.is_some() && size == shown.as_ref().and_then(|s| s.buffer_size());
            // smithay gives back the one on the screen, also when the app shows it again.
            let on_screen = shown.is_some_and(|s| s.buffer().is_some_and(|b| **b == buffer));
            let buffer = Some(buffer).filter(|_| !on_screen);
            (buffer, same_size, big_new_picture(new).is_some())
        });
        if let Some(waiting) = waits.and_then(|at| self.waiting_pictures.get_mut(at)) {
            let buffer = buffer.filter(|buffer| !waiting.buffers.contains(buffer));
            waiting.buffers.extend(buffer);
            // The commit of a part takes nothing yet. That of its window does.
            if !same_size && !together {
                waiting.let_go();
            }
            return;
        }
        // A first picture, or one of a new size, is what the motion shows.
        let Some(client) = surface.client().filter(|_| big && same_size && !together) else {
            return;
        };
        if !self.counts_as_shown(surface) {
            return;
        }
        if self.waiting_pictures.is_empty() {
            let timer = Timer::from_duration(NEXT);
            let next = |_, _: &mut (), data: &mut crate::CalloopData| {
                if data.state.show_waiting_pictures() {
                    TimeoutAction::ToDuration(NEXT)
                } else {
                    TimeoutAction::Drop
                }
            };
            if self.loop_handle.insert_source(timer, next).is_err() {
                return;
            }
        }
        let barrier = Barrier::new(false);
        add_blocker(surface, barrier.clone());
        self.waiting_pictures.push(Waiting {
            surface: surface.clone(),
            client,
            barrier,
            buffers: buffer.into_iter().collect(),
            since: Instant::now(),
        });
    }

    /// Whether the window of `surface` counts as large as it is. One that got another size out of
    /// sight counts as large as before until its first picture in sight: see
    /// `committed_out_of_sight`.
    fn counts_as_shown(&self, surface: &WlSurface) -> bool {
        let root = window_of(surface);
        // The one that just left the screen is not in the space any more.
        let is = |w: &Window| w.toplevel().is_some_and(|t| *t.wl_surface() == root);
        let minimized = || self.minimized.iter().find(|m| is(&m.window));
        let window = self
            .window_for_surface(&root)
            .or_else(|| Some(self.stashed_entry(&root)?.0))
            .or_else(|| Some(minimized()?.window.clone()));
        window.is_none_or(|w| w.bbox() == bbox_from_surface_tree(&root, (0, 0)))
    }

    /// Shows the picture that has waited longest, if it may. False once none waits any more.
    fn show_waiting_pictures(&mut self) -> bool {
        let moves = self.workspaces_move();
        let mut shown = false;
        let (ready, wait) = std::mem::take(&mut self.waiting_pictures)
            .into_iter()
            .partition::<Vec<_>, _>(|w| {
                let age = w.since.elapsed();
                if w.barrier.is_signaled() || !w.surface.is_alive() || age >= LAST {
                    return true;
                }
                let turn = !shown && (!moves || age >= LONGEST);
                shown |= turn;
                turn
            });
        self.waiting_pictures = wait;
        let dh = self.display_handle.clone();
        for waiting in ready {
            waiting.barrier.signal();
            self.client_compositor_state(&waiting.client)
                .blocker_cleared(self, &dh);
            if !waiting.surface.is_alive() {
                waiting.buffers.iter().for_each(WlBuffer::release);
            }
        }
        !self.waiting_pictures.is_empty()
    }

    /// Runs when a window out of sight has painted: `painted` is its surface or one in it.
    pub(crate) fn copy_out_of_sight(&mut self, window: &WlSurface, painted: &WlSurface) {
        let now = Instant::now();
        if let Some(window) = self.unseen_pictures.iter_mut().find(|w| w.0 == *window) {
            window.1 = now;
            return;
        }
        let in_shared_memory = with_renderer_surface_state(painted, |state| {
            let buffer = state.buffer()?;
            with_buffer_contents(buffer, |_, _, _| ()).ok()
        });
        if in_shared_memory.flatten().is_none() || self.nobody_looks() {
            return;
        }
        if self.unseen_pictures.is_empty() {
            let next = |_, _: &mut (), data: &mut crate::CalloopData| {
                let copied = data.state.copy_next_out_of_sight();
                if data.state.unseen_pictures.is_empty() {
                    TimeoutAction::Drop
                } else {
                    TimeoutAction::ToDuration(if copied { NEXT_UNSEEN } else { QUIET })
                }
            };
            let timer = Timer::from_duration(QUIET);
            if self.loop_handle.insert_source(timer, next).is_err() {
                return;
            }
        }
        self.unseen_pictures.push((window.clone(), now));
    }

    /// True while the screen is locked or dark, or another session has it. What windows
    /// paint until then is copied by the frame that shows it.
    fn nobody_looks(&self) -> bool {
        let away = self.udev.as_ref().is_some_and(|u| !u.session.is_active());
        self.locked() || self.idle.blanked() || away
    }

    /// Copies one window that has painted out of sight and is quiet since. Returns whether
    /// there was one.
    fn copy_next_out_of_sight(&mut self) -> bool {
        let keep = !self.nobody_looks();
        self.unseen_pictures
            .retain(|(surface, _)| keep && surface.is_alive());
        if self.workspaces_move() {
            return false;
        }
        let quiet = |w: &(_, Instant)| w.1.elapsed() >= QUIET;
        let Some(at) = self.unseen_pictures.iter().position(quiet) else {
            return false;
        };
        let (surface, _) = self.unseen_pictures.remove(at);
        // One that is in sight by now is copied already.
        let Some((window, loc)) = self.stashed_entry(&surface) else {
            return true;
        };
        if let Some(copy) = self.nested_copy.clone() {
            copy(&surface);
        } else if self.udev.is_some() {
            let screen = self.stash_screen(&window, loc);
            crate::udev::capture_with(self, None, Some(&screen), |_, renderer, _, _| {
                copy(renderer, &surface);
            });
        }
        true
    }

    /// True while the overview opens or closes, or a switch between workspaces runs.
    fn workspaces_move(&self) -> bool {
        self.overview_moving()
            || self
                .ws_slide
                .as_ref()
                .is_some_and(|s| !s.settled(Instant::now()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_cover_what_is_new_and_no_more() {
        let rect = |x, y, w, h| Rectangle::<i32, Buffer>::new((x, y).into(), (w, h).into());
        let cut = |d| strips(d, (1000, 150).into(), 64).collect::<Vec<_>>();
        // Some apps name all there could ever be.
        assert_eq!(
            cut(rect(0, 0, i32::MAX, i32::MAX)),
            [
                rect(0, 0, 1000, 64),
                rect(0, 64, 1000, 64),
                rect(0, 128, 1000, 22)
            ]
        );
        assert_eq!(
            cut(rect(10, 30, 20, 70)),
            [rect(10, 30, 20, 64), rect(10, 94, 20, 6)]
        );
        assert_eq!(cut(rect(2000, 0, 10, 10)), []);
        assert_eq!(cut(rect(0, 0, 0, 0)), []);
        // One pixel wide and as high as shared memory allows.
        let high = Size::from((1, i32::MAX / 4));
        let whole = Rectangle::<i32, Buffer>::from_size(high);
        assert_eq!(strips(whole, high, 64).count(), 128);
    }
}
