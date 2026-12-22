//! Core keeps Voice out of some places, whatever Voice says.
use super::*;

pub(super) const AREA: (i32, i32, i32, i32) = (190, 182, 120, 36);

pub(super) type Browser = (World, Peer, WlSurface, Helper, fake::App, Keep);

/// A browser that tells Core its address. No site is agreed to yet.
fn browser() -> Option<Browser> {
    window_of("Page", "firefox")
}

pub(super) fn window_of(title: &'static str, app_id: &str) -> Option<Browser> {
    let mut w = World::new();
    if !w.graphics() {
        return None;
    }
    w.data.state.live.sites = Default::default();
    let mut p = w.client();
    let (s, x, t) = w.window(&mut p, title, app_id);
    let seat = p.app.seat.as_ref().unwrap();
    let pointer = seat.get_pointer(&p.queue.handle(), ());
    w.settle();
    let h = w.live();
    let mut app = fake::App::start((500, 400));
    app.title = title;
    let session = w.data.state.live.session.as_mut().unwrap();
    session.reads.test_bus = Some(app.socket.clone());
    Some((w, p, s, h, app, (x, t, pointer)))
}

impl World {
    #[track_caller]
    pub(super) fn until(&mut self, what: &str, mut done: impl FnMut(&mut World) -> bool) {
        let end = Instant::now() + Duration::from_secs(6);
        while !done(self) {
            self.turn();
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub(super) fn question(&self) -> Option<&str> {
        Some(&self.session().prompt.as_ref()?.body)
    }

    /// The next question of Core, without its dialog.
    #[track_caller]
    pub(super) fn asked(&mut self) -> String {
        self.until("no question", |w| w.question().is_some());
        self.question().unwrap().to_owned()
    }

    pub(super) fn reply(&mut self, yes: bool) {
        self.press(yes);
        self.settle();
    }

    /// Answer and go on at once.
    pub(super) fn press(&mut self, yes: bool) {
        let core = &mut self.data.state;
        let mut s = core.live.session.take().unwrap();
        let p = s.prompt.as_mut().unwrap();
        core.cancel_prompt(&p.owner);
        p.answer = Some(yes);
        core.live.session = Some(s);
        let end = Instant::now() + Duration::from_secs(6);
        loop {
            self.data.state.reap_launchers();
            let Some(asks) = self.question().map(String::from) else {
                break;
            };
            assert!(Instant::now() < end, "it still asks {asks:?}");
            self.turn();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub(super) fn frames(&mut self, h: &mut Helper, time: u64) -> usize {
        let end = Instant::now() + Duration::from_millis(time);
        let mut count = 0;
        while Instant::now() < end {
            self.turn();
            while let Some(msg) = h.next() {
                count += usize::from(matches!(msg, ToHelper::Frame { .. }));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        count
    }
}

#[test]
fn no_picture_of_a_site_leaves_core_before_the_user_agrees() {
    let Some((mut w, mut p, s, mut h, app, _keep)) = browser() else {
        return;
    };
    app.browse("https://www.booking.example/hotels", &[]);
    paint(&p, &s, busy_page(0, "12"));
    w.pump(&mut p);
    // The first question of the login covers the screen and the site.
    w.handle(watch(1), false);
    let question = w.asked();
    assert!(
        question.contains("DP-1") && question.contains("booking.example"),
        "{question}"
    );
    w.reply(true);
    w.look(&mut p, &mut h);

    // The next site is another question, as Core read it and not as the
    // title says.
    app.browse("https://booking.example.evil.test/", &[]);
    paint(&p, &s, busy_page(1, "12"));
    w.pump(&mut p);
    // A dialog would cut off a sentence, so it waits for the end of it.
    w.data.state.voice.record(true);
    w.data.state.live.metadata_changed();
    assert_eq!(w.frames(&mut h, 300), 0);
    assert!(w.question().is_none());
    // Until then Core looks now and then, not all the time.
    let core = &mut w.data.state;
    let s = core.live.session.as_mut().unwrap();
    assert!(!s.waiting.is_empty() && s.look.is_none());
    if let Some((_, token)) = s.timer.take() {
        core.loop_handle.remove(token);
    }
    let before = Instant::now();
    w.turn();
    let next = w.session().timer.as_ref().unwrap().0;
    assert!(next >= before + RETRY, "{:?}", next - before);
    w.data.state.voice.record(false);
    let question = w.asked();
    assert!(
        question.starts_with("Let Voice use booking.example.evil.test?"),
        "{question}"
    );
    assert!(question.contains("It belongs to evil.test."), "{question}");
    assert_eq!(w.frames(&mut h, 100), 0);
    w.reply(false);
    w.until("the task goes on", |w| w.session().grants.is_empty());
    assert_eq!(result(&mut h), Outcome::Declined);

    // A bank is no question at all.
    app.browse("https://meine.sparkasse.de/konto", &[]);
    w.handle(watch(2), false);
    w.frames(&mut h, 300);
    assert!(w.question().is_none());
    let grants = &w.session().grants;
    let seen = |g: &Grant| g.pictures.iter().any(|p| !p.windows.is_empty());
    assert!(!grants.values().any(seen));
}

#[test]
fn a_link_to_a_closed_site_does_not_open() {
    let Some((mut w, mut p, _s, mut h, app, _keep)) = browser() else {
        return;
    };
    app.browse("https://shop.example/", &[]);
    w.handle(watch(1), false);
    w.asked();
    w.reply(true);
    let picture = w.look(&mut p, &mut h);
    let url = "https://www.paypal.com/send".into();
    w.handle(act(1, &picture, Step::OpenLink { url }), false);
    assert_eq!(w.outcome(&mut h), Outcome::NotAllowed);
}
