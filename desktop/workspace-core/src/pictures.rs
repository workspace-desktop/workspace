//! Big pictures in shared memory. Firefox and GTK 3 apps hand over their windows this way,
//! 35 MB for a big one, and copying one to the graphics card keeps this process busy for
//! 12 ms and more. When the window in use changes, such an app paints its whole window again,
//! several times in a row.
//!
//! So a big new picture waits while the overview or a switch between workspaces moves. The
//! window keeps its last picture until then, and the app paints no further ones. Whatever is
//! copied goes over in strips: one big piece makes the driver look for new memory, which has
//! taken 70 ms.
use std::time::{Duration, Instant};

use smithay::backend::renderer::buffer_dimensions;
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Buffer, Rectangle, Size};
use smithay::wayland::compositor::{
    add_blocker, with_states, Barrier, BufferAssignment, CompositorHandler, Damage,
    SurfaceAttributes,
};
use smithay::wayland::shm::with_buffer_contents;
use smithay::wayland::viewporter::ViewportCachedState;

use crate::state::WorkspaceCore;

/// Pixels. The graphics card has a smaller picture in less than 2 ms.
const BIG: i64 = 1 << 20;
/// Rows of one strip.
const STRIP: i32 = 64;
/// An app that names more pieces than this has them small already, or means harm.
const PIECES: usize = 16;
/// No picture waits longer than this, for example while fingers hold the overview half open.
const LONGEST: Duration = Duration::from_millis(600);
/// One window after the other, each in a frame of its own.
const NEXT: Duration = Duration::from_millis(16);

/// A new picture that waits.
pub(crate) struct Waiting {
    barrier: Barrier,
    client: Client,
    since: Instant,
}

/// The size of the new picture, if it is in shared memory and much of it is new.
fn big_new_picture(new: &SurfaceAttributes) -> Option<Size<i32, Buffer>> {
    let Some(BufferAssignment::NewBuffer(buffer)) = new.buffer.as_ref() else {
        return None;
    };
    with_buffer_contents(buffer, |_, _, _| ()).ok()?;
    let size = buffer_dimensions(buffer)?;
    // An app may name more than there is.
    let of = |w: i32, h: i32| i64::from(w).saturating_mul(i64::from(h));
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

impl WorkspaceCore {
    /// Lets a big new picture wait while the workspaces move. Runs before each commit.
    pub(crate) fn hold_big_picture(&mut self, surface: &WlSurface) {
        if !self.workspaces_move() || self.locked() {
            return;
        }
        let big = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let new = attributes.pending();
            let Some(size) = big_new_picture(new) else {
                return false;
            };
            // A first picture, or one of a new size, is what the motion shows.
            let size = size.to_logical(new.buffer_scale, new.buffer_transform.into());
            let shown = states.data_map.get::<RendererSurfaceStateUserData>();
            shown.is_some_and(|shown| {
                let shown = shown.lock().unwrap_or_else(|e| e.into_inner());
                shown.buffer_size() == Some(size)
            })
        });
        let Some(client) = surface.client().filter(|_| big) else {
            return;
        };
        if self.waiting_pictures.is_empty() {
            let timer = Timer::from_duration(NEXT);
            let next = |_, _: &mut (), data: &mut crate::CalloopData| {
                if data.state.show_waiting_picture() {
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
        self.waiting_pictures.push_back(Waiting {
            barrier,
            client,
            since: Instant::now(),
        });
    }

    /// Shows the picture that has waited longest, if it may. False once none waits any more.
    fn show_waiting_picture(&mut self) -> bool {
        let moves = self.workspaces_move();
        let due = |w: &Waiting| !moves || w.since.elapsed() >= LONGEST;
        let due = self.waiting_pictures.front().is_some_and(due);
        if let Some(next) = due.then(|| self.waiting_pictures.pop_front()).flatten() {
            next.barrier.signal();
            let dh = self.display_handle.clone();
            self.client_compositor_state(&next.client)
                .blocker_cleared(self, &dh);
        }
        !self.waiting_pictures.is_empty()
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
    }
}
