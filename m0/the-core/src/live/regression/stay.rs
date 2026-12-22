//! Words about a running task that Core carries out without a model.
use super::*;

fn working(w: &mut World, state: TaskState) {
    let tasks = vec![TaskLine {
        task: TaskId(1),
        title: "Find a hotel".into(),
        state,
        place: Some(screen()),
    }];
    let status = Status {
        heard: String::new(),
        read: 0,
        tasks,
    };
    w.handle(ToCore::Status(status), false);
}

fn next_control(h: &mut Helper) -> Option<Control> {
    loop {
        if let ToHelper::Control {
            task: TaskId(1),
            action,
        } = h.next()?
        {
            return Some(action);
        }
    }
}

#[test]
fn pause_and_go_on_reach_the_running_task_at_once() {
    let mut w = World::new();
    let mut p = w.client();
    let _win = w.window(&mut p, "Editor", "org.example.Editor");
    w.settle();
    let mut h = w.live();
    // Nothing runs, so the words are not about a task.
    assert!(!w.data.state.live_control_all(Control::Pause));
    w.handle(watch(1), true);
    working(&mut w, TaskState::Working);
    let core = &mut w.data.state;
    assert!(core.live_control_all(Control::Pause));
    assert_eq!(next_control(&mut h), Some(Control::Pause));
    assert!(core.live.session.as_ref().unwrap().grants[&TaskId(1)].paused);
    // Twice changes nothing, and "ignore me, keep going" leaves a running
    // task alone.
    assert!(!core.live_control_all(Control::Pause));
    working(&mut w, TaskState::Paused);
    let core = &mut w.data.state;
    assert!(core.live_control_all(Control::Resume));
    assert_eq!(next_control(&mut h), Some(Control::Resume));
    assert!(!core.live.session.as_ref().unwrap().grants[&TaskId(1)].paused);
    working(&mut w, TaskState::Working);
    assert!(!w.data.state.live_control_all(Control::Resume));
}

#[test]
fn go_on_means_the_last_pause_only() {
    let mut w = World::new();
    let _h = w.live();
    w.handle(watch(1), true);
    let core = &mut w.data.state;
    assert!(core.live_control_all(Control::Pause));
    // The user asks for something else on the same screen, and pauses that.
    let long_ago = Instant::now() - Duration::from_secs(5);
    let session = core.live.session.as_mut().unwrap();
    session.grants.get_mut(&TaskId(1)).unwrap().paused_at = long_ago;
    w.handle(watch(2), false);
    let core = &mut w.data.state;
    assert!(core.live_control_all(Control::Pause));
    assert!(core.live_control_all(Control::Resume));
    assert_eq!(core.live.unfinished(false), [TaskId(2)]);
    assert_eq!(core.live.unfinished(true), [TaskId(1)]);
    // Two that ran together on one screen cannot both have it.
    let grants = &mut core.live.session.as_mut().unwrap().grants;
    grants.get_mut(&TaskId(1)).unwrap().paused = false;
    assert!(core.live_control_all(Control::Pause));
    assert!(core.live_control_all(Control::Resume));
    assert_eq!(core.live.unfinished(false), [TaskId(2)]);
}

fn now() -> Option<u64> {
    Some(crate::voice::monotonic_ns().unwrap())
}

#[test]
fn only_words_for_workspace_end_a_refusal() {
    let closed: [fn(&mut World); 1] = [|w| assert!(w.data.state.live_sentence("Stop that.", None))];
    for close in closed {
        let mut w = World::new();
        let mut h = w.live();
        w.handle(watch(1), true);
        assert_eq!(result(&mut h), Outcome::Done);
        close(&mut w);
        while h.next().is_some() {}
        // Somebody in the room says words that a follow-up may use.
        for words in ["The cheaper one.", "Go on.", "Next song."] {
            assert!(!w.data.state.live_sentence(words, None), "{words}");
            w.handle(watch(2), false);
            assert_eq!(result(&mut h), Outcome::Paused, "{words}");
        }
        // Pausing is never a request for more.
        assert!(w.data.state.live_sentence("Pause.", now()));
        w.handle(watch(2), false);
        assert_eq!(result(&mut h), Outcome::Paused);
        assert!(w.data.state.live_sentence("The cheaper one.", now()));
        w.handle(watch(2), false);
        assert_eq!(result(&mut h), Outcome::Done);
        // Without a takeover, a follow-up needs no name.
        assert!(w.data.state.live_sentence("The cheaper one.", None));
        w.handle(watch(3), false);
        assert_eq!(result(&mut h), Outcome::Done);
    }
}

// He keeps his hand on the mouse while he talks (2026-12-18, "Workspace, can
// you see T3 Code?" came back "Paused").
#[test]
fn a_hand_on_the_mouse_while_talking_stops_nothing() {
    let mut w = World::new();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    let began = now();
    w.data.state.live_pointer_distance(40.);
    w.data.state.live_physical(false);
    assert!(w.data.state.live_sentence("The cheaper one.", began));
    w.handle(watch(1), false);
    assert_eq!(result(&mut h), Outcome::Done);
    while let Some(m) = h.next() {
        assert_ne!(m, ToHelper::Takeover {});
    }
}

#[test]
fn a_hand_before_the_first_look_stops_nothing() {
    let mut w = World::new();
    let mut h = w.live();
    assert!(w.data.state.live_sentence("Find a hotel.", now()));
    w.data.state.live_pointer_distance(40.);
    w.data.state.live_physical(false);
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
}

#[test]
fn a_question_in_a_conversation_keeps_held_work_and_a_pause_ends_it() {
    let mut w = World::new();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    // Voice holds the task while the words are open.
    let mut hold = watch(1);
    if let ToCore::Watch { per_second, .. } = &mut hold {
        *per_second = 0;
    }
    w.handle(hold.clone(), false);
    assert!(w.data.state.live_sentence("What is this?", now()));
    w.handle(watch(1), false);
    assert_eq!(result(&mut h), Outcome::Done);
    w.handle(hold, false);
    let core = &mut w.data.state;
    assert!(core.live_sentence("Pause.", now()));
    assert!(core.live_control_all(Control::Pause));
    w.handle(watch(1), false);
    assert_eq!(next_control(&mut h), Some(Control::Pause));
    assert_eq!(result(&mut h), Outcome::Paused);
}
