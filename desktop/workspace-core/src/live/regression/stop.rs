//! Two quick taps of the Voice key, through the same path as every real key.
use super::*;
use crate::gamepad::backend::{Button as Event, PadBackend, PadDevice, PadEvent};
use smithay::backend::input::InputEvent;
use smithay::backend::input::KeyState::{Pressed, Released};

const F8: u32 = 74;

impl World {
    fn tap(&mut self) {
        for state in [Pressed, Released] {
            let us = crate::voice::monotonic_ns().unwrap() / 1000;
            self.data
                .state
                .route_keyboard_key(("kbd".into(), F8), state, us);
        }
    }
}

fn mouse() -> PadDevice {
    PadDevice("mouse".into())
}

fn button(state: &mut crate::state::WorkspaceCore, pressed: bool) {
    state.process_input_event::<PadBackend>(InputEvent::PointerButton {
        event: PadEvent {
            device: mouse(),
            usec: 0,
            what: Event {
                code: 0x110,
                pressed,
            },
        },
    });
}

/// A window that is about to come forward for an app stays where it is.
#[test]
fn a_click_that_voice_keeps_drops_a_waiting_window() {
    let mut w = World::new();
    let _h = w.live();
    let state = &mut w.data.state;
    let mut session = state.live.session.take().unwrap();
    // The pointer is at 0,0, the middle of the face.
    session.put_face_for_test(smithay::utils::Rectangle::new(
        (-40, -40).into(),
        (80, 80).into(),
    ));
    state.live.session = Some(session);
    state.pending_forward = Some((7, Instant::now()));
    button(state, true);
    assert!(state.live.button_pending());
    assert!(state.pending_forward.is_none());
}

/// The screen locks, or the mouse is gone, while a button is down on Voice's label.
/// A later click belongs to the window under it, press and release.
#[test]
fn a_button_held_on_voice_does_not_eat_a_later_release() {
    let mut w = World::new();
    let state = &mut w.data.state;
    button(state, true);
    state.live.swallowed = Some("mouse".into());
    state.reset_lock_shortcuts();
    button(state, false);
    assert!(!state.live.button_pending());

    state.live.swallowed = Some("mouse".into());
    state.process_input_event::<PadBackend>(InputEvent::DeviceRemoved { device: mouse() });
    assert!(!state.live.button_pending());
}

#[test]
fn two_taps_end_both_tasks_and_release_what_they_hold() {
    let Some((mut w, mut p, s, mut h, app, _keep)) = one_page() else {
        return;
    };
    w.data.state.voice.turn_on_for_test();
    // The second task has a question open and one more step behind it.
    w.handle(watch(2), true);
    assert_eq!(result(&mut h), Outcome::Done);
    app.show(&[fake::button("Photos", (190, 182, 120, 36))]);
    paint(&p, &s, busy_page(0, "12"));
    let picture = w.look(&mut p, &mut h);
    let middle = w.middle();
    let click = Step::Click {
        at: middle,
        button: Button::Left,
    };
    let hold = Step::Hold {
        keys: vec!["w".into(), "a".into()],
        buttons: vec![Button::Left],
        look: None,
        ms: 60_000,
    };
    let core = &mut w.data.state;
    let mut session = core.live.session.take().unwrap();
    let task = picture.0;
    session
        .act(core, 1, task, picture.1, &Step::Move { to: middle })
        .unwrap();
    session.act(core, 2, task, picture.1, &hold).unwrap();
    session.queue.push_back(act(3, &picture, click.clone()));
    core.live.session = Some(session);
    assert!(w.session().held.is_some());
    assert_eq!(w.data.state.live.unfinished(false).len(), 2);
    assert!(!w.data.state.live.approved.is_empty());
    w.pump(&mut p);
    let seat = w.data.state.seat.clone();
    let keyboard = seat.get_keyboard().unwrap();
    assert_eq!(keyboard.pressed_keys().len(), 2);

    // A key that the task sends is none of the user's. Two of them do nothing.
    let core = &mut w.data.state;
    for _ in 0..2 {
        hands::tests_key(core, F8);
    }
    assert!(w.data.state.live.connected());

    w.tap();
    // The first tap leaves the tasks alone.
    assert_eq!(w.data.state.live.unfinished(false).len(), 2);
    assert_eq!(keyboard.pressed_keys().len(), 2);
    let presses = p.app.presses;
    let start = Instant::now();
    w.tap();
    // This includes the text of the label, which comes after the release.
    eprintln!("the whole second tap: {:?}", start.elapsed());
    // It takes 16 ms alone, and more while the other tests use every core.
    assert!(start.elapsed() < Duration::from_secs(1));
    let core = &w.data.state;
    assert!(!core.live.connected() && !core.voice.staying());
    assert!(core.live.approved.is_empty());
    assert!(keyboard.pressed_keys().is_empty());
    assert!(!seat.get_pointer().unwrap().is_grabbed());

    // A step that was on its way finds nobody.
    let late = serde_json::to_vec(&act(4, &picture, click)).unwrap();
    let _ = h.0.write_all(&(late.len() as u32).to_be_bytes());
    let _ = h.0.write_all(&late);
    let end = Instant::now() + Duration::from_millis(150);
    while Instant::now() < end {
        w.events.dispatch(Duration::ZERO, &mut w.data).unwrap();
        w.pump(&mut p);
    }
    assert_eq!(p.app.presses, presses);
    assert!(!w.data.state.live.connected());
    assert!(w.data.state.live.unfinished(false).is_empty());
    assert_eq!(w.data.state.voice.says(), Some("Stopped everything."));
    // A new voice process starts with nothing.
    std::thread::sleep(Duration::from_millis(450));
    let _h = w.live();
    assert!(w.session().grants.is_empty() && w.session().queue.is_empty());
}
