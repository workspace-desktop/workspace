//! What a bar gets while a fullscreen window covers it.
use super::*;
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

impl Desk {
    /// A bar of 32 pixels that has asked when it may draw again.
    fn drawn_bar(&mut self) -> (WlSurface, ZwlrLayerSurfaceV1) {
        let (surface, layer) = self.bar(32);
        self.draw_bar(&surface);
        (surface, layer)
    }

    /// The bar draws and asks when it may draw again. Returns whether a screen repaints for it.
    fn draw_bar(&mut self, surface: &WlSurface) -> bool {
        let _ = self.state().take_dirty_outputs();
        let q = self.queue.handle();
        let format = wl_shm::Format::Xrgb8888;
        let buffer = self
            .pool
            .create_buffer(0, 1280, 32, 1280 * 4, format, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, 1280, 32);
        surface.frame(&q, ());
        surface.commit();
        self.pump();
        self.repaints()
    }

    fn repaints(&mut self) -> bool {
        let (all, some) = self.state().take_dirty_outputs();
        all || !some.is_empty()
    }

    /// How many surfaces a frame of the main screen tells to go on.
    fn frame(&mut self) -> usize {
        let before = self.app.frames;
        let state = self.state();
        let output = state.primary_output().unwrap();
        crate::barhide::send_frames(state, &output, state.start_time.elapsed(), None);
        self.pump();
        self.app.frames - before
    }
}

#[test]
fn a_covered_bar_waits_for_its_next_frame_until_it_shows() {
    let mut desk = Desk::new("floating");
    let (bar, layer) = desk.drawn_bar();
    assert_eq!(desk.frame(), 1);
    assert!(desk.draw_bar(&bar));
    assert_eq!(desk.frame(), 1);

    let (slot, _) = desk.open();
    desk.windows[slot].2.set_fullscreen(None);
    desk.pump();
    desk.draw(slot);
    desk.state().ws_slide = None;
    crate::barhide::note_change(desk.state());
    assert!(!desk.draw_bar(&bar), "nothing of it shows");
    assert_eq!(desk.frame(), 0);

    // It still takes its space, for the windows that are there afterwards.
    let area = desk.state().non_exclusive_geometry();
    layer.set_size(0, 40);
    layer.set_exclusive_zone(40);
    bar.commit();
    desk.pump();
    assert!(desk.repaints());
    assert_eq!(
        desk.state().non_exclusive_geometry().loc.y,
        area.loc.y + 8,
        "from {area:?}"
    );
    assert_eq!(desk.frame(), 0);
    let _ = desk.state().take_dirty_outputs();
    layer.set_exclusive_zone(48);
    bar.commit();
    desk.pump();
    assert!(desk.repaints());
    assert_eq!(
        desk.state().non_exclusive_geometry().loc.y,
        area.loc.y + 16,
        "the same size with more space"
    );

    // In front of the window for a moment, and behind it again.
    layer.set_layer(Layer::Overlay);
    assert!(desk.draw_bar(&bar));
    assert!(desk.draw_bar(&bar));
    assert_eq!(
        desk.frame(),
        3,
        "each picture gets its answer, the old one too"
    );
    layer.set_layer(Layer::Top);
    assert!(desk.draw_bar(&bar), "what it drew has to go");
    assert!(!desk.draw_bar(&bar));
    layer.set_layer(Layer::Overlay);
    layer.set_exclusive_zone(40);
    assert!(desk.draw_bar(&bar), "a new layer and less space at once");
    layer.set_layer(Layer::Top);
    assert!(desk.draw_bar(&bar), "that has to go as well");
    assert!(!desk.draw_bar(&bar));
    assert_eq!(desk.frame(), 0);

    desk.windows[slot].2.unset_fullscreen();
    desk.pump();
    assert!(desk.repaints(), "a frame comes on its own");
    desk.state().ws_slide = None;
    assert_eq!(desk.frame(), 5, "the answers it waited for");
    assert!(desk.draw_bar(&bar));
}

#[test]
fn a_covered_bar_that_moves_what_shows_repaints_the_screen() {
    let mut desk = Desk::new("floating");
    // Keeps out of the way of bars, and shows in front of everything.
    let (note, front) = desk.drawn_bar();
    front.set_layer(Layer::Overlay);
    front.set_exclusive_zone(0);
    desk.draw_bar(&note);
    let (bar, layer) = desk.drawn_bar();
    layer.set_exclusive_zone(-1);
    desk.draw_bar(&bar);
    let (slot, _) = desk.open();
    desk.windows[slot].2.set_fullscreen(None);
    desk.pump();
    desk.draw(slot);
    desk.state().ws_slide = None;
    crate::barhide::note_change(desk.state());
    assert!(!desk.draw_bar(&bar), "nothing of it shows");

    let top = |desk: &mut Desk| {
        let output = desk.state().primary_output().unwrap();
        let map = smithay::desktop::layer_map_for_output(&output);
        let note = map.layers().find(|l| l.layer() == WlrLayer::Overlay);
        map.layer_geometry(note.unwrap()).unwrap().loc.y
    };
    assert_eq!(top(&mut desk), 0);
    layer.set_exclusive_zone(32);
    bar.commit();
    desk.pump();
    assert_eq!(top(&mut desk), 32);
    assert!(desk.repaints(), "the one in front made room");
}

impl Desk {
    /// A box of 300 by 60 in the top right corner of the main screen, on the layer in
    /// front of everything, as notifications and the recording's stop control are.
    fn corner(&mut self, name: &str) -> (WlSurface, ZwlrLayerSurfaceV1) {
        use zwlr_layer_surface_v1::Anchor;
        let q = self.queue.handle();
        let surface = self.app.compositor.as_ref().unwrap().create_surface(&q, ());
        let shell = self.app.layers.as_ref().unwrap();
        let layer = shell.get_layer_surface(&surface, None, Layer::Overlay, name.into(), &q, ());
        layer.set_anchor(Anchor::Top | Anchor::Right);
        layer.set_size(300, 60);
        surface.commit();
        self.pump();
        let format = wl_shm::Format::Xrgb8888;
        let buffer = self.pool.create_buffer(0, 300, 60, 1200, format, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        self.pump();
        (surface, layer)
    }
}

#[test]
fn a_notification_lies_under_the_rest_of_its_layer() {
    // Whichever comes first, a notification never takes the clicks of another one there.
    for toast_first in [true, false] {
        let mut desk = Desk::new("floating");
        let mut names = ["workspace-notifications", "workspace-shot"];
        if !toast_first {
            names.reverse();
        }
        let _open: Vec<_> = names.iter().map(|name| desk.corner(name)).collect();
        let output = desk.state().primary_output().unwrap();
        let map = smithay::desktop::layer_map_for_output(&output);
        let front = map.layer_under(WlrLayer::Overlay, (1200.0, 30.0)).unwrap();
        assert_eq!(
            front.namespace(),
            "workspace-shot",
            "notification first: {toast_first}"
        );
    }
}
