//! What a stop, a refusal or a correction does to the tasks of a session.
use super::*;

fn seat() -> Seat {
    Seat {
        output: "DP-1".into(),
        window: Some(1),
        hands: true,
    }
}

const SEARCH: &str = "Find me a hotel in London";

/// A search in the focused window, with what it sent already read.
fn searching() -> Session {
    let mut s = Session {
        focused: Some(1),
        ..Session::default()
    };
    begin(&mut s, SEARCH);
    s
}

fn begin(s: &mut Session, words: &str) {
    let t = s.add(seat().grant(words), words, VecDeque::from([words.into()]));
    t.unwrap().read_only = words.starts_with("What ");
    s.drain();
}

fn finished(s: &mut Session) {
    let last = s.tasks.len() - 1;
    s.tasks[last].stop(&mut s.out, TaskState::Done);
    s.drain();
}

/// The first word arrives early, then the whole sentence, as in `serve`.
fn say(s: &mut Session, words: &str) -> Vec<Effect> {
    let first = words.split([' ', ',', '.']).next().unwrap();
    s.reply_text = None;
    if meaning::open(first) {
        hear(s, first, false, seat().grant(first), "DP-1");
    }
    if !stop(words, s) {
        hear(s, words, true, seat().grant(words), "DP-1");
    }
    s.drain()
}

fn looks(sent: &[Effect]) -> bool {
    sent.iter().any(|e| {
        matches!(
            e,
            Effect::Core(
                ToCore::Watch {
                    per_second: 1..,
                    ..
                } | ToCore::Act { .. }
            )
        )
    })
}

// One letter for each state of the session when the words come: nothing runs,
// the search runs, the user paused it, the user declined its last step, and
// it is done and a question about the page has been answered since.
//   -  nothing starts, nothing changes, and Voice says so
//   S  the search is stopped
//   P  the search is paused and Voice asks what to do instead
//   C  the words go to the search and it goes on
//   G  the search goes on as it was
//   M  only the router model is asked. It sees no screen
//   N  a new task begins
const SAID: &str = "
-SS--|Stop.
-SS--|Stop that.
-SS--|Stop, thank you.
-SS--|Stop, thanks.
-SS--|Okay, stop.
-SS--|Wait, stop.
-SS--|Oh, stop please.
-SS--|Please stop it now.
-SS--|No, stop.
-SS--|No, stop that.
-SS--|Actually stop
-SS--|Actually, stop that.
-SS--|Actually, stop it, thanks.
-SS--|Cancel that.
-SS--|Actually, cancel that.
-SS--|Never mind.
-SS--|Never mind, thanks.
-SS--|Actually, never mind.
-SS--|No, never mind.
-SS--|Forget it.
-SS--|Forget about it.
-SS--|Leave it.
-SS--|No, leave it.
-SS--|Actually, leave that.
-SS--|Don't do that.
-SS--|Please don't.
-SS--|No, don't.
-SS--|No, don't do that.
-SS--|No, don't click that, please.
-SS--|No thanks.
-SS--|No, thank you.
-SS--|No, that's fine, thanks.
-SS--|No, not now.
-SS--|Stopp!
-SS--|Nein, stopp.
-SS--|Halt!
-SS--|Nein danke.
-SS--|Lass das.
-SS--|Nein, lass das bitte.
-SS--|Hör auf.
-SS--|Nein, hör auf damit.
-SS--|No, cancel the hotel search.
-SS--|No, stop the search please.
-SS--|This is wrong, stop it.
-SS--|Stop it, I'll do it myself.
-SS--|Cancel the hotel search.
-SS--|Never mind, show me something else.
-PP--|No.
-PP--|No, no, no.
-PP--|Nein.
-PP--|Actually.
-PP--|No, wait.
-PP--|No, hold on.
-PP--|No, that's wrong.
-PP--|No, not London.
-PP--|No, don't book that one.
-PP--|No, stop at the first result.
-PP--|Don't book the first hotel.
-PP--|Hold on.
-PP--|Let me do it.
-PP--|No, I'll do it myself.
-PP--|Okay.
-PP--|Danke.
-PP--|Nein, das will ich nicht.
-PP--|Find me a hotel, actually no.
-CC-C|No, the cheaper one.
-CC-C|No, Edinburgh instead.
-CC-C|No, not London, Edinburgh.
-CC-C|Actually, make it two people.
-CC-C|Instead, look at Bristol.
-CC-C|No, that's wrong, take the cheaper one.
-CC-C|The cheaper one, please.
-GG--|Don't stop.
-GG--|Nicht aufhören.
-GG--|No, go on.
-GG--|Mach weiter.
NNNNN|Find me a train to Leeds.
";

#[test]
fn every_stop_refusal_and_correction_does_what_it_says() {
    let rows: Vec<_> = SAID.trim().lines().collect();
    assert!(rows.len() >= 60);
    let mut wrong = Vec::new();
    for row in rows {
        let (want, words) = row.split_once('|').unwrap();
        let mut got = String::new();
        for state in 0..5 {
            let mut s = if state == 0 {
                Session::default()
            } else {
                searching()
            };
            match state {
                2 => s.control(TaskId(1), Control::Pause),
                3 => {
                    s.tasks[0].pending = Some(Pending::Ask(9));
                    let Session { tasks, out, .. } = &mut s;
                    tasks[0].outcome(out, voice_protocol::live::Outcome::Declined, &Numbered);
                }
                4 => {
                    finished(&mut s);
                    begin(&mut s, "What is this?");
                    finished(&mut s);
                }
                _ => {}
            }
            s.drain();
            let before: Vec<_> = s
                .tasks
                .iter()
                .map(|t| (t.record.state, t.record.words.len()))
                .collect();
            let sent = say(&mut s, words);
            let after: Vec<_> = s
                .tasks
                .iter()
                .map(|t| (t.record.state, t.record.words.len()))
                .collect();
            let asked = sent.iter().any(|e| matches!(e, Effect::Infer(_)));
            let asks = s
                .reply_text
                .as_deref()
                .is_some_and(|r| r.ends_with('?') || r.contains("go on"));
            let search = after.first().copied();
            got.push(if after.len() > before.len() {
                'N'
            } else if search.is_some_and(|(_, n)| n > 1) && after[1..] == before[1..] {
                assert!(looks(&sent) && s.tasks[0].watching, "{words}");
                'C'
            } else if s.reply_text.as_deref() == Some("Going on.") {
                assert!(s.tasks[0].watching, "{words}");
                'G'
            } else if looks(&sent) {
                '!'
            } else if asked && after == before {
                'M'
            } else if state != 3 && search.is_some_and(|(v, _)| v == TaskState::Stopped) {
                'S'
            } else if search.is_some_and(|(v, _)| v == TaskState::Paused) && asks {
                'P'
            } else if after == before && s.reply_text.is_some() {
                '-'
            } else {
                '?'
            });
            assert!(s.held.is_empty());
        }
        if got != want {
            wrong.push(format!("{words}: {got} instead of {want}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// The whole way: a button the user declined, "No, don't do that.", and the
// picture that would have led to the next click.
#[test]
fn a_declined_click_stays_declined_after_a_no() {
    for words in [
        "No, don't do that.",
        "No.",
        "No thanks.",
        "Actually, never mind.",
    ] {
        let frame = |frame| Picture {
            caret: None,
            frame,
            place: Place::Window { window: 1 },
            width: 64,
            height: 64,
            windows: vec![],
            boxes: vec![Area {
                x: 10.,
                y: 10.,
                w: 40.,
                h: 24.,
            }],
            bgra: vec![(frame * 40) as u8; 64 * 64 * 4].into(),
        };
        let mut s = searching();
        s.enable_judge();
        s.tasks[0].needs_input = true;
        s.frame_for(TaskId(1), frame(1), false);
        let job = s.drain().into_iter().find_map(|e| match e {
            Effect::Infer(j) => Some(j.id),
            _ => None,
        });
        let click = r#"{"actions":[{"action":"click","target":"Book","number":1}]}"#;
        s.reply(job.unwrap(), Ok(click.into()), &Numbered);
        let review = s.drain().into_iter().find_map(|e| match e {
            Effect::Judge(id, _) => Some(id),
            _ => None,
        });
        s.reviewed(review.unwrap(), Verdict::Ask("Click Book?".into()));
        let ask = s.drain().into_iter().find_map(|e| match e {
            Effect::Core(ToCore::Act {
                id, words: Some(_), ..
            }) => Some(id),
            _ => None,
        });
        let declined = ToHelper::Outcome {
            id: ask.unwrap(),
            result: voice_protocol::live::Outcome::Declined,
        };
        s.event(declined, &Numbered);
        s.drain();
        assert!(!looks(&say(&mut s, words)), "{words}");
        s.frame_for(TaskId(1), frame(2), false);
        let sent = s.drain();
        let plans = sent.iter().any(|e| matches!(e, Effect::Infer(_)));
        assert!(!looks(&sent) && !plans, "{words}");
        assert_eq!(s.tasks[0].record.state, TaskState::Stopped, "{words}");
        assert!(s.reply_text.is_some());
    }
}

#[test]
fn declining_the_screen_itself_is_also_a_no() {
    let mut s = searching();
    s.event(
        ToHelper::Watching {
            task: TaskId(1),
            place: Place::Window { window: 1 },
            result: voice_protocol::live::Outcome::Declined,
        },
        &Numbered,
    );
    s.drain();
    assert!(!looks(&say(&mut s, "No, the cheaper one.")));
    assert_eq!(s.tasks[0].record.state, TaskState::Stopped);
}

#[test]
fn a_correction_goes_to_the_search_and_not_to_the_question_after_it() {
    for search_done in [true, false] {
        for words in [
            "No, Edinburgh instead.",
            "No, in Manchester instead.",
            "No, the cheaper one.",
        ] {
            let mut s = searching();
            if search_done {
                finished(&mut s);
            }
            begin(&mut s, "What is this?");
            finished(&mut s);
            assert!(looks(&say(&mut s, words)), "{words}");
            assert_eq!(s.tasks[0].record.words.back().unwrap(), words);
            assert!(s.tasks[0].watching && !s.tasks[1].watching);
            assert_eq!(s.reply_text, None, "{words} {search_done}");
        }
    }
    // While the question itself is still open, the words are about it.
    let mut s = searching();
    finished(&mut s);
    begin(&mut s, "What is this?");
    say(&mut s, "No, the other one.");
    assert_eq!(s.tasks[1].record.words.len(), 2);
}

#[test]
fn a_stop_with_several_searches_ends_the_one_it_names() {
    let two = || {
        let mut s = searching();
        begin(&mut s, "Find me a train to Paris in the background");
        s
    };
    let states = |s: &Session| [s.tasks[0].record.state, s.tasks[1].record.state];
    use TaskState::{Paused, Stopped, Thinking};

    let mut s = two();
    say(&mut s, "Cancel the train search.");
    assert_eq!(states(&s), [Thinking, Stopped]);
    // It names neither. Both wait until the user says which one.
    let mut s = two();
    say(&mut s, "Cancel my request.");
    assert_eq!(states(&s), [Paused, Paused]);
    assert_eq!(
        s.reply_text.as_deref(),
        Some("I paused them. Which task should I stop?")
    );
    // "No" paused the search in this window. "Stop that" means the same one.
    let mut s = two();
    say(&mut s, "No, stop that.");
    assert_eq!(states(&s), [Stopped, Thinking]);

    // Two hotel searches and a word they share: both wait for the answer.
    let mut s = searching();
    begin(&mut s, "Find me a hotel in Paris in the background");
    hear(
        &mut s,
        "No, the cheaper hotel",
        false,
        seat().grant("No"),
        "DP-1",
    );
    let words = "No, the cheaper hotel.";
    hear(&mut s, words, true, seat().grant(words), "DP-1");
    assert_eq!(states(&s), [Paused, Paused]);
    assert_eq!(
        s.reply_text.as_deref(),
        Some("I paused them. Which task do you mean?")
    );
    say(&mut s, "No, the one in Paris.");
    assert!(s.tasks[1].watching);
    assert_eq!(
        s.tasks[1].record.words.back().unwrap(),
        "No, the one in Paris."
    );
}

// The recogniser first hears "no" and then something else. The search it
// paused must not stay paused.
#[test]
fn a_first_word_that_was_heard_wrong_pauses_nothing_for_good() {
    let mut s = searching();
    hear(&mut s, "No", false, seat().grant("No"), "DP-1");
    assert_eq!(s.tasks[0].record.state, TaskState::Paused);
    let words = "Now, what is running?";
    assert!(!stop(words, &mut s));
    hear(&mut s, words, true, seat().grant(words), "DP-1");
    assert!(s.tasks[0].watching);

    // One the user paused before stays paused.
    let mut s = searching();
    s.control(TaskId(1), Control::Pause);
    hear(&mut s, "No", false, seat().grant("No"), "DP-1");
    hear(&mut s, words, true, seat().grant(words), "DP-1");
    assert_eq!(s.tasks[0].record.state, TaskState::Paused);
}

// The router has not answered yet, so there is no task to stop.
#[test]
fn a_stop_also_ends_what_is_not_a_task_yet() {
    for words in ["Cancel the booking.", "Never mind.", "No."] {
        let mut s = Session::default();
        let request = "Book me a table for two";
        hear(&mut s, request, true, seat().grant(request), "DP-1");
        let job = s.finals[0].0.job;
        say(&mut s, words);
        assert!(s.finals.is_empty(), "{words}");
        s.reply(job, Ok(r#"{"route":"interact"}"#.into()), &Numbered);
        assert!(s.tasks.is_empty(), "{words}");
    }
}

#[test]
fn an_answer_is_not_put_away_by_opening_the_last_search_again() {
    for words in ["Hide that.", "Put that away.", "Hide it."] {
        let mut s = searching();
        finished(&mut s);
        begin(&mut s, "What is this?");
        finished(&mut s);
        assert!(!looks(&say(&mut s, words)), "{words}");
        assert_eq!(
            s.reply_text.as_deref(),
            Some("There is nothing to put away.")
        );
    }
    // The search itself still goes away while it works.
    let mut s = searching();
    assert!(looks(&say(&mut s, "Put that away, keep working.")));
}

#[test]
fn only_a_request_to_look_something_up_is_a_search() {
    for words in [
        "Look for errors in this log",
        "Look for the receipt in my mail",
        "Find Anna's message about lunch",
        "Find someone to cover my shift",
        "Find your settings",
        "Find our last chat",
        "Find Anna and tell her I'm late",
        "Find a hotel and book it",
        "Find flowers and send them to Anna",
        "Get me two tickets for Hamlet in the background",
        "Find out who called",
        "Search my mail for the invoice",
        "Search the page for Anna",
        "Find the Save button",
    ] {
        assert!(!search(words), "{words}");
    }
    for words in [
        "Find me a hotel in London",
        "Find a train to Leeds and back",
        "Find a recipe for bread and butter pudding",
        "Look for running shoes",
        "Get me a hotel in Paris in the background",
        "Find flights from London to Rome in the background",
        "Search for hotels in Leeds",
        "Look up the weather",
        "Could you find me some books about birds?",
    ] {
        assert!(search(words), "{words}");
    }
}

/// Nothing yet, running, paused by the user, declined, done with a question
/// after it, and done.
fn in_state(state: usize) -> Session {
    let mut s = if state == 0 {
        Session::default()
    } else {
        searching()
    };
    match state {
        2 => s.control(TaskId(1), Control::Pause),
        3 => {
            s.tasks[0].pending = Some(Pending::Ask(9));
            let Session { tasks, out, .. } = &mut s;
            tasks[0].outcome(out, voice_protocol::live::Outcome::Declined, &Numbered);
        }
        4 => {
            finished(&mut s);
            begin(&mut s, "What is this?");
            finished(&mut s);
        }
        5 => finished(&mut s),
        _ => {}
    }
    s.drain();
    s
}

// The lists of the review and the ones written for this rule. No sentence in
// them may start a task, go on with one or even reach the router model.
#[test]
fn words_that_ask_for_nothing_start_and_continue_nothing() {
    let lists = [
        include_str!("../../../voice-protocol/src/said/stops.txt"),
        include_str!("../../../voice-protocol/src/said/more-stops.txt"),
    ];
    let mut wrong = Vec::new();
    for words in lists.iter().flat_map(|l| l.lines()) {
        for state in 0..6 {
            let mut s = in_state(state);
            let before = s.tasks.len();
            let sent = say(&mut s, words);
            let asked = sent.iter().any(|e| matches!(e, Effect::Infer(_)));
            let more = s.tasks.iter().any(|t| t.record.words.len() > 1);
            let runs = s.tasks.iter().any(|t| t.watching);
            // It asks what Voice does, so it gets an answer and no pause.
            let answered = words == "What are you doing?" && state == 1;
            if s.tasks.len() > before || more || asked || runs && !answered {
                wrong.push(format!("{words} in state {state}"));
            }
            assert!(s.finals.is_empty() && s.held.is_empty(), "{words}");
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_model_can_always_stop_pause_or_do_nothing() {
    // The words ask for something as far as anybody can tell from them.
    let words = "Play nice.";
    for state in 0..6 {
        for (route, want) in [
            ("stop", TaskState::Stopped),
            ("pause", TaskState::Paused),
            ("nothing", TaskState::Paused),
            ("stopAll", TaskState::Stopped),
        ] {
            let mut s = in_state(state);
            let before = s.tasks.len();
            let sent = say(&mut s, words);
            let job = sent.iter().find_map(|e| match e {
                Effect::Infer(j) => Some(j),
                _ => None,
            });
            let job = job.unwrap();
            // While the model thinks, the search waits.
            assert!(s.tasks.iter().all(|t| !t.watching), "{state}");
            let schema = plan::schema(true, &job.text).to_string();
            assert!(schema.contains("\"stop\"") && schema.contains("\"pause\""));
            assert!(schema.contains("\"nothing\""));
            s.reply(job.id, Ok(format!(r#"{{"route":"{route}"}}"#)), &Numbered);
            assert!(!looks(&s.drain()), "{route} {state}");
            assert!(s.tasks.len() == before && s.tasks.iter().all(|t| !t.watching));
            if state == 1 {
                assert_eq!(s.tasks[0].record.state, want, "{route}");
            }
        }
    }
}

#[test]
fn a_question_leaves_no_search_paused() {
    for words in [
        "How far are you?",
        "What is this?",
        "So, what are you doing?",
        "Okay, where is the station?",
    ] {
        let mut s = in_state(1);
        let sent = say(&mut s, words);
        let job = sent.iter().find_map(|e| match e {
            Effect::Infer(j) => Some(j.id),
            _ => None,
        });
        if !s.finals.is_empty() {
            let read = r#"{"route":"read"}"#;
            s.reply(job.unwrap(), Ok(read.into()), &Numbered);
        }
        assert!(s.tasks[0].watching, "{words}");
        // The user's own pause is not undone by a question.
        let mut s = in_state(2);
        say(&mut s, words);
        assert_eq!(s.tasks[0].record.state, TaskState::Paused, "{words}");
    }
}

// The desktop did it, for example "next workspace".
#[test]
fn a_search_goes_on_after_a_command_for_the_desktop() {
    let mut s = in_state(1);
    hear(&mut s, "Next", false, seat().grant("Next"), "DP-1");
    assert_eq!(s.tasks[0].record.state, TaskState::Paused);
    s.go_on();
    assert!(s.tasks[0].watching);
    // Not if the user pressed pause meanwhile.
    hear(&mut s, "Next", false, seat().grant("Next"), "DP-1");
    let pause = ToHelper::Control {
        task: TaskId(1),
        action: Control::Pause,
    };
    s.event(pause, &Numbered);
    s.go_on();
    assert_eq!(s.tasks[0].record.state, TaskState::Paused);
}

mod only_looks {
    use super::*;

    const PAGE: Area = Area {
        x: 0.,
        y: 0.,
        w: 64.,
        h: 64.,
    };

    fn seat() -> Seat {
        Seat {
            output: "DP-1".into(),
            window: Some(7),
            hands: false,
        }
    }

    fn say(s: &mut Session, words: &str) {
        let seat = seat();
        s.focused = seat.window;
        s.out.look_only = !seat.hands;
        s.reply_text = None;
        if !stop(words, s) {
            hear(s, words, true, seat.grant(words), &seat.output)
        }
    }

    fn look(s: &mut Session, frame: u64) -> Option<Job> {
        s.picture(Picture {
            caret: None,
            frame,
            place: Place::Window { window: 7 },
            width: 64,
            height: 64,
            windows: vec![WindowInfo {
                window: 7,
                app: "firefox".into(),
                title: "Shop".into(),
                area: PAGE,
                focused: true,
            }],
            boxes: vec![Area {
                x: 10.,
                y: 10.,
                w: 40.,
                h: 24.,
            }],
            bgra: vec![0; 64 * 64 * 4].into(),
        });
        s.drain().into_iter().find_map(|e| match e {
            Effect::Infer(j) => Some(j),
            Effect::Core(ToCore::Act { step, .. }) => panic!("{step:?}"),
            Effect::Core(ToCore::Ask { text, .. }) => panic!("{text}"),
            _ => None,
        })
    }

    /// The note Voice draws. Nothing else may go to Core.
    fn note(s: &mut Session) -> Option<String> {
        let mut note = None;
        for e in s.drain() {
            match e {
                Effect::Core(ToCore::Draw { id, shapes, .. }) => {
                    if let Some(Shape::Note { text, .. }) = shapes.first() {
                        note = Some(text.clone());
                    }
                    s.event(
                        ToHelper::Outcome {
                            id,
                            result: Outcome::Done,
                        },
                        &Numbered,
                    );
                }
                Effect::Core(m @ (ToCore::Act { .. } | ToCore::Ask { .. })) => panic!("{m:?}"),
                _ => {}
            }
        }
        note
    }

    #[test]
    fn voice_says_that_it_can_only_look_and_offers_to_point() {
        for (words, actions, says) in [
            (
                "Click the first one",
                json!([{"action":"click","target":"Buy now","number":1}]),
                "I can look here, but I can't click. Should I point at it?",
            ),
            (
                "Click the first one",
                json!([{"action":"click","target":"control","number":1}]),
                "I can look here, but I can't click.",
            ),
            (
                "Click the first one",
                json!([{"action":"press","key":"Enter"}]),
                "I can look here, but I can't type.",
            ),
            (
                "Open the menu",
                json!([{"action":"link","url":"https://shop.example/"}]),
                "I can look here, but I can't open anything.",
            ),
            (
                "Click the first one",
                json!([{"action":"ask","text":"Which one do you mean?"}]),
                "Which one do you mean?",
            ),
        ] {
            let mut s = Session::default();
            s.enable_judge();
            say(&mut s, words);
            let j = look(&mut s, 1).expect(words);
            let plan = json!({ "actions": actions }).to_string();
            s.reply(j.id, Ok(plan), &Numbered);
            assert_eq!(note(&mut s).as_deref(), Some(says), "{actions}");
        }
        // A scroll needs no model, and gets the same answer.
        let mut s = Session::default();
        say(&mut s, "Scroll down");
        assert!(look(&mut s, 1).is_none());
        let t = s.tasks.back().unwrap();
        assert!(t
            .record
            .observations
            .iter()
            .any(|o| o.text.ends_with("I can't scroll.")));
    }

    #[test]
    fn a_yes_to_the_offer_points_and_any_other_words_end_it() {
        for (words, points) in [
            ("Yes.", true),
            ("Yes, please.", true),
            ("Point at it.", true),
            ("Show me where.", true),
            ("Ja, bitte.", true),
            ("What is this?", false),
            ("Yes, buy it.", false),
        ] {
            let mut s = Session::default();
            s.out.offer = Some("Buy now".into());
            say(&mut s, words);
            assert!(s.out.offer.is_none());
            let last = s.tasks.back().and_then(|t| t.record.words.back().cloned());
            assert_eq!(
                last.as_deref() == Some("Point at Buy now"),
                points,
                "{words}"
            );
            if points {
                let t = s.tasks.back().unwrap();
                assert!(t.read_only && t.place == Place::Window { window: 7 });
            }
        }
        let mut s = Session::default();
        s.out.offer = Some("Buy now".into());
        say(&mut s, "No, thanks.");
        assert_eq!(s.reply_text.as_deref(), Some("Okay."));
        assert!(s.out.offer.is_none() && s.tasks.is_empty());
    }

    #[test]
    fn a_correction_goes_to_the_hidden_search() {
        let mut s = Session::default();
        for words in ["What is this?", "Find me a hotel in Leeds"] {
            say(&mut s, words);
            finished(&mut s);
        }
        assert!(matches!(s.tasks[1].place, Place::Hidden { .. }));
        s.drain();
        say(&mut s, "No, the cheaper one.");
        assert_eq!(s.tasks[1].record.words.len(), 2);
        assert_eq!(s.tasks[0].record.words.len(), 1);
    }

    #[test]
    fn a_search_still_runs_in_the_hidden_browser() {
        let mut s = Session::default();
        say(&mut s, "Find me a hotel in Leeds");
        assert!(matches!(s.tasks[0].place, Place::Hidden { .. }));
        say(&mut s, "What is this?");
        assert_eq!(s.tasks[1].place, Place::Window { window: 7 });
        // It may not bring another window to the front either.
        s.out.look_only = true;
        s.tasks[1].needs_input = true;
        s.drain();
        s.route(
            Speech {
                job: 0,
                complete: true,
                grant: seat().grant("show me"),
            },
            Route {
                route: Intent::Show,
                task: Some(s.tasks[1].id()),
                _text: None,
            },
        );
        let shows = |e: &Effect| matches!(e, Effect::Core(ToCore::Show { .. }));
        assert!(!s.drain().iter().any(shows));
    }
}
