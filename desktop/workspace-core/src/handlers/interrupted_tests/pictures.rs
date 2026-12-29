//! Big pictures in shared memory: see `crate::pictures`.
use smithay::backend::renderer::utils::with_renderer_surface_state;

use super::*;

const BIG: (i32, i32) = (1400, 800);

/// How many pictures with something new the window has shown, and how many pieces that was.
fn shown(window: &Window) -> (usize, usize) {
    let surface = window.toplevel().unwrap().wl_surface();
    with_renderer_surface_state(surface, |s| {
        let count = s.current_commit().distance(Some(Default::default()));
        (count.unwrap(), s.damage().raw().next().unwrap().count())
    })
    .unwrap()
}

/// Lets some time pass.
fn wait(desk: &mut Desk, ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
    desk.pump();
}

#[test]
fn a_big_picture_waits_while_the_workspaces_move() {
    let mut desk = Desk::new("floating");
    let (small, small_window) = desk.open();
    let (big, big_window) = desk.open();
    desk.draw_as(big, BIG);
    let before = shown(&big_window).0;
    desk.draw_as(big, BIG);
    assert_eq!(shown(&big_window), (before + 1, 13), "nothing moves");

    desk.state().activate_workspace(1);
    assert!(desk.state().ws_slide.is_some());
    let small_before = shown(&small_window).0;
    desk.draw_as(big, BIG);
    desk.draw_as(small, (300, 200));
    assert_eq!(shown(&big_window).0, before + 1, "it slides");
    assert_eq!(shown(&small_window), (small_before + 1, 1));
    desk.state().ws_slide = None;
    wait(&mut desk, 40);
    assert_eq!(shown(&big_window).0, before + 2, "it is over");
    assert!(desk.state().waiting_pictures.is_empty());

    // A picture of another size does not wait, and none waits for good.
    desk.state().activate_workspace(0);
    desk.draw_as(big, (1410, 800));
    assert_eq!(shown(&big_window).0, before + 3);
    desk.state().set_overview(true, false);
    let half = crate::overview::Weights::default();
    desk.state().overview.anim.hold(half);
    desk.draw_as(big, (1410, 800));
    assert_eq!(shown(&big_window).0, before + 3);
    wait(&mut desk, 620);
    assert_eq!(
        shown(&big_window).0,
        before + 4,
        "fingers rest on the touchpad"
    );
}

#[test]
fn a_window_that_paints_on_waits_only_once() {
    let mut desk = Desk::new("floating");
    let (_other, _) = desk.open();
    let (big, window) = desk.open();
    desk.draw_as(big, BIG);
    let before = shown(&window).0;
    desk.state().activate_workspace(1);
    for _ in 0..50 {
        desk.draw_as(big, BIG);
    }
    assert_eq!(shown(&window).0, before);
    assert_eq!(desk.state().waiting_pictures.len(), 1);
    desk.state().ws_slide = None;
    wait(&mut desk, 40);
    assert_eq!(shown(&window).0, before + 50, "all at once");
    assert!(desk.state().waiting_pictures.is_empty());

    // One of a new size takes the waiting one with it.
    desk.state().activate_workspace(0);
    desk.draw_as(big, BIG);
    assert_eq!(shown(&window).0, before + 50);
    desk.draw_as(big, (1410, 800));
    assert_eq!(shown(&window).0, before + 52);
}

#[test]
fn a_window_that_closes_gets_its_waiting_pictures_back() {
    let mut desk = Desk::new("floating");
    let (_other, _) = desk.open();
    let (big, _window) = desk.open();
    desk.draw_as(big, BIG);
    desk.state().activate_workspace(1);
    desk.draw_as(big, BIG);
    desk.draw_as(big, BIG);
    let before = desk.app.buffers;
    desk.windows[big].0.destroy();
    desk.pump();
    wait(&mut desk, 40);
    // The one on the screen and the two that waited, each once.
    assert_eq!(desk.app.buffers, before + 3);
    assert!(desk.state().waiting_pictures.is_empty());
}
