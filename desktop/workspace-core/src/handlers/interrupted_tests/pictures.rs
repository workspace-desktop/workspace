//! Big pictures in shared memory: see `crate::pictures`.
use std::cell::RefCell;
use std::rc::Rc;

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
    // What the app does right before it closes, and how many pictures it has on the way then:
    // the one on the screen, the two that waited, and maybe a last one.
    for (last, pictures) in [("nothing", 3), ("unmaps", 3), ("another size", 4)] {
        let mut desk = Desk::new("floating");
        let (_other, _) = desk.open();
        let (big, _window) = desk.open();
        desk.draw_as(big, BIG);
        desk.state().activate_workspace(1);
        desk.draw_as(big, BIG);
        desk.draw_as(big, BIG);
        assert_eq!(desk.state().waiting_pictures.len(), 1);
        let before = desk.app.buffers;
        match last {
            "unmaps" => {
                desk.windows[big].0.attach(None, 0, 0);
                desk.windows[big].0.commit();
            }
            "another size" => desk.draw_as(big, (1410, 800)),
            _ => {}
        }
        desk.windows[big].0.destroy();
        desk.pump();
        wait(&mut desk, 40);
        assert_eq!(desk.app.buffers, before + pictures, "{last}");
        assert!(desk.state().waiting_pictures.is_empty());
    }
}

/// Some apps draw into the picture that is on the screen and show it again.
#[test]
fn the_picture_on_the_screen_comes_back_once() {
    let mut desk = Desk::new("floating");
    let (_other, _) = desk.open();
    let (big, _window) = desk.open();
    let (q, format) = (desk.queue.handle(), wl_shm::Format::Xrgb8888);
    let (w, h) = BIG;
    let buffer = desk.pool.create_buffer(0, w, h, 4 * w, format, &q, ());
    let show = |desk: &mut Desk| {
        let surface = &desk.windows[big].0;
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        desk.pump();
    };
    show(&mut desk);
    desk.state().activate_workspace(1);
    show(&mut desk);
    assert_eq!(desk.state().waiting_pictures.len(), 1);
    let before = desk.app.buffers;
    desk.windows[big].0.destroy();
    desk.pump();
    wait(&mut desk, 40);
    assert_eq!(desk.app.buffers, before + 1);
}

/// It counts as large as before until its first picture in sight. If that one waits, the window
/// has the wrong size while the workspaces move.
#[test]
fn a_window_that_got_another_size_out_of_sight_has_it_at_once() {
    for paints_while_it_leaves in [false, true] {
        let mut desk = Desk::new("floating");
        let (_other, _) = desk.open();
        let (big, window) = desk.open();
        desk.draw_as(big, BIG);
        desk.state().activate_workspace(1);
        if !paints_while_it_leaves {
            desk.state().ws_slide = None;
        }
        let new = (1410, 800);
        desk.draw_as(big, new);
        desk.draw_as(big, new);
        assert_eq!(window.geometry().size, BIG.into());
        desk.state().activate_workspace(0);
        assert!(desk.state().ws_slide.is_some());
        desk.draw_as(big, new);
        assert_eq!(window.geometry().size, new.into());
        // From now on they wait.
        let before = shown(&window).0;
        desk.draw_as(big, new);
        assert_eq!(shown(&window).0, before);
    }
}

/// The same for one that was minimized meanwhile.
#[test]
fn a_minimized_window_that_got_another_size_has_it_at_once() {
    let mut desk = Desk::new("floating");
    let (_other, _) = desk.open();
    let (big, window) = desk.open();
    desk.draw_as(big, BIG);
    assert!(desk.state().minimize_window(&window));
    desk.state().activate_workspace(1);
    let new = (1410, 800);
    desk.draw_as(big, new);
    desk.draw_as(big, new);
    assert!(desk.state().waiting_pictures.is_empty());
}

/// A part of a window that shows its pictures together with it. If it closes while they wait,
/// nobody would give the app its picture back.
#[test]
fn a_window_with_such_a_part_does_not_wait() {
    // Whether the window waits already when the part comes, and how many pictures there are.
    for (waits, pictures) in [(false, 3), (true, 4)] {
        let mut desk = Desk::new("floating");
        let (_other, _) = desk.open();
        let (big, window) = desk.open();
        desk.draw_as(big, BIG);
        desk.state().activate_workspace(1);
        let (shown_before, before) = (shown(&window).0, desk.app.buffers);
        if waits {
            desk.draw_as(big, BIG);
            assert_eq!(desk.state().waiting_pictures.len(), 1);
        }

        let q = desk.queue.handle();
        let surface = desk.app.compositor.as_ref().unwrap().create_surface(&q, ());
        let parts = desk.app.parts.as_ref().unwrap();
        let part = parts.get_subsurface(&surface, &desk.windows[big].0, &q, ());
        let format = wl_shm::Format::Xrgb8888;
        let buffer = desk.pool.create_buffer(0, 100, 100, 400, format, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        desk.draw_as(big, BIG);
        assert!(desk.state().ws_slide.is_some());
        let now = shown_before + 1 + usize::from(waits);
        assert_eq!(shown(&window).0, now);

        part.destroy();
        surface.destroy();
        desk.windows[big].0.destroy();
        desk.pump();
        wait(&mut desk, 40);
        assert_eq!(desk.app.buffers, before + pictures);
        assert!(desk.state().waiting_pictures.is_empty());
    }
}

/// Otherwise the first frame of the overview copies the pictures of all hidden windows.
#[test]
fn a_window_out_of_sight_is_copied_when_nothing_moves() {
    let mut desk = Desk::new("floating");
    let (_other, _) = desk.open();
    let (big, window) = desk.open();
    desk.draw_as(big, BIG);
    let copied = Rc::new(RefCell::new(Vec::new()));
    let to = copied.clone();
    desk.state().nested_copy = Some(Rc::new(move |surface| {
        to.borrow_mut().push(surface.clone());
    }));
    // In sight, the next frame copies it.
    wait(&mut desk, 300);
    assert!(copied.borrow().is_empty());
    desk.state().activate_workspace(1);
    desk.state().ws_slide = None;
    desk.draw_as(big, BIG);
    desk.draw_as(big, BIG);
    assert!(copied.borrow().is_empty());
    wait(&mut desk, 300);
    let surface = window.toplevel().unwrap().wl_surface().clone();
    assert_eq!(*copied.borrow(), [surface]);
    assert!(desk.state().unseen_pictures.is_empty());
    // Not while fingers hold the overview part way.
    desk.state().overview.anim.hold([0.5, 0.5, 0.0]);
    desk.draw_as(big, BIG);
    wait(&mut desk, 300);
    assert_eq!(copied.borrow().len(), 1);
    desk.state().overview.anim = crate::overview::StageAnim::settled(0);
    wait(&mut desk, 300);
    assert_eq!(copied.borrow().len(), 2);
    // Not once it is in sight.
    desk.draw_as(big, BIG);
    desk.state().activate_workspace(0);
    desk.state().ws_slide = None;
    wait(&mut desk, 300);
    assert_eq!(copied.borrow().len(), 2);
    assert!(desk.state().unseen_pictures.is_empty());
}
