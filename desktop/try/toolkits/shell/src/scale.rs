//! Fractional scaling: the compositor says which scale it wants for each surface, we draw a buffer
//! of that size and wp_viewporter shows it at the logical size.

use crate::{App, State, Surf};
use sctk::reexports::protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use sctk::reexports::protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use smithay_client_toolkit as sctk;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

#[derive(Default)]
pub struct Scaling {
    globals: Option<(WpFractionalScaleManagerV1, WpViewporter)>,
    surfaces: [Option<(WpViewport, WpFractionalScaleV1)>; 3],
    /// In 120ths, as the protocol sends them. 0 until the compositor has said.
    scales: [u32; 3],
}

impl Scaling {
    pub fn bind<A: App>(globals: &GlobalList, qh: &QueueHandle<State<A>>) -> Self {
        let globals = (globals.bind(qh, 1..=1, ()), globals.bind(qh, 1..=1, ()));
        let globals = match globals {
            (Ok(scale), Ok(viewporter)) => Some((scale, viewporter)),
            _ => None,
        };
        Self { globals, ..Default::default() }
    }

    pub fn attach<A: App>(&mut self, s: Surf, wl: &WlSurface, qh: &QueueHandle<State<A>>) {
        if let Some((manager, viewporter)) = &self.globals {
            let viewport = viewporter.get_viewport(wl, qh, ());
            let scale = manager.get_fractional_scale(wl, qh, s);
            self.surfaces[s as usize] = Some((viewport, scale));
        }
    }

    pub fn detach(&mut self, s: Surf) {
        if let Some((viewport, scale)) = self.surfaces[s as usize].take() {
            viewport.destroy();
            scale.destroy();
        }
        self.scales[s as usize] = 0;
    }

    /// Call before drawing a frame of a surface of this logical size. Returns the scale to draw at.
    pub fn apply(&self, s: Surf, (w, h): (u32, u32)) -> f32 {
        let Some((viewport, _)) = &self.surfaces[s as usize] else {
            return 1.0;
        };
        viewport.set_destination(w as i32, h as i32);
        // Only to try two scales in one process: the dock at a scale of its own.
        if s == Surf::Dock
            && let Some(forced) = std::env::var("DOCK_SCALE").ok().and_then(|v| v.parse().ok())
        {
            return forced;
        }
        match self.scales[s as usize] {
            0 => 1.0,
            n => n as f32 / 120.0,
        }
    }
}

/// The size of the buffer, rounded the way the protocol says.
pub fn physical((w, h): (u32, u32), scale: f32) -> (u32, u32) {
    let up = |v: u32| (v as f32 * scale).round() as u32;
    (up(w), up(h))
}

impl<A: App> Dispatch<WpFractionalScaleV1, Surf> for State<A> {
    fn event(state: &mut Self, _: &WpFractionalScaleV1, event: wp_fractional_scale_v1::Event, s: &Surf, _: &Connection, _: &QueueHandle<Self>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            eprintln!("scale surf={} value={}", *s as usize, scale as f32 / 120.0);
            state.scaling.scales[*s as usize] = scale;
            state.slots[*s as usize].dirty = true;
        }
    }
}

macro_rules! no_events {
    ($($t:ty),*) => {$(
        impl<A: App> Dispatch<$t, ()> for State<A> {
            fn event(_: &mut Self, _: &$t, _: <$t as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}
no_events!(WpFractionalScaleManagerV1, WpViewporter, WpViewport);
