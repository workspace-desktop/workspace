//! The small label as it is drawn: two displays with different scale, and the
//! pointer of a real mouse.
use super::*;
use crate::screenshot::{capture_offscreen, CaptureScene, CaptureSink};
use crate::voice::label::{MARGIN, REST, ROW, WIDEST, WORDS};
use smithay::backend::{
    allocator::Fourcc,
    renderer::{
        damage::OutputDamageTracker,
        gles::{GlesRenderer, GlesTexture},
        Bind, ExportMem, Offscreen,
    },
};
use smithay::output::{Mode, Scale};
use smithay::utils::{Logical, Point, Rectangle};

type Rect = Rectangle<i32, Logical>;

/// One display and what its last frame looked like.
struct Screen {
    output: Output,
    texture: GlesTexture,
    tracker: OutputDamageTracker,
    /// The elements of the last frame drawn.
    drawn: Vec<smithay::backend::renderer::element::Id>,
}

struct Shown {
    desk: Desk,
    renderer: GlesRenderer,
    screens: Vec<Screen>,
}

impl Shown {
    /// A conversation that waits. None where the machine has no render node.
    fn new() -> Option<Self> {
        let mut renderer = crate::switcher::tests::headless_renderer()?;
        let mut desk = Desk::new();
        let mut screens = vec![];
        for (output, (scale, x)) in desk.outputs.clone().into_iter().zip([(1, 0), (2, 1280)]) {
            let size = (1280 * scale, 720 * scale);
            let mode = Mode {
                size: size.into(),
                refresh: 60000,
            };
            let scale = Some(Scale::Integer(scale));
            output.change_current_state(Some(mode), None, scale, Some((x, 0).into()));
            desk.core().space.map_output(&output, (x, 0));
            smithay::desktop::layer_map_for_output(&output).arrange();
            screens.push(Screen {
                texture: renderer
                    .create_buffer(Fourcc::Abgr8888, size.into())
                    .unwrap(),
                tracker: OutputDamageTracker::from_output(&output),
                output,
                drawn: vec![],
            });
        }
        desk.core().reduced_animations = true;
        desk.core().say_yes();
        let mut shown = Self {
            desk,
            renderer,
            screens,
        };
        shown.point(200, 200);
        shown.desk.core().start_stay();
        shown.desk.listening();
        // As if the first seconds were over.
        shown.desk.core().voice.stay.as_mut().unwrap().go_on = None;
        shown.desk.core().fold_stay();
        shown.draw();
        Some(shown)
    }

    fn core(&mut self) -> &mut WorkspaceCore {
        self.desk.core()
    }

    /// Draw Voice on both displays. Returns the pixels of each.
    fn draw(&mut self) -> Vec<Vec<u8>> {
        let mut pictures = vec![];
        for s in &mut self.screens {
            let core = &mut self.desk.data.state;
            let scene: [crate::overlay::OverlayElement; 0] = [];
            let elements = core.voice_elements(&mut self.renderer, &s.output, &scene);
            core.keep_marks(&s.output, &[], &elements);
            s.drawn = elements
                .iter()
                .map(|e| smithay::backend::renderer::element::Element::id(e).clone())
                .collect();
            let size = s.output.current_mode().unwrap().size;
            let mut target = self.renderer.bind(&mut s.texture).unwrap();
            s.tracker
                .render_output(&mut self.renderer, &mut target, 0, &elements, [0.; 4])
                .unwrap();
            let all = Rectangle::from_size((size.w, size.h).into());
            let map = self
                .renderer
                .copy_framebuffer(&target, all, Fourcc::Abgr8888)
                .unwrap();
            pictures.push(self.renderer.map_texture(&map).unwrap().to_vec());
        }
        pictures
    }

    /// One frame of a real session, which tells Voice on which displays it
    /// drew something.
    fn frame(&mut self) -> [bool; 2] {
        let at = Instant::now();
        self.draw();
        let shows = [0, 1].map(|i| !self.screens[i].drawn.is_empty());
        for (i, shows) in shows.into_iter().enumerate() {
            let output = self.screens[i].output.clone();
            self.core().voice.submitted(&output, shows, at);
        }
        shows
    }

    /// Give the text worker time, then draw.
    fn settle(&mut self) -> Vec<Vec<u8>> {
        for _ in 0..12 {
            self.desk.turn();
            std::thread::sleep(Duration::from_millis(12));
        }
        self.draw()
    }

    fn point(&mut self, x: i32, y: i32) {
        let core = self.desk.core();
        let pointer = core.seat.get_pointer().unwrap();
        let event = smithay::input::pointer::MotionEvent {
            location: (f64::from(x), f64::from(y)).into(),
            serial: smithay::utils::SERIAL_COUNTER.next_serial(),
            time: 0,
        };
        pointer.motion(core, None, &event);
        core.voice_hover(event.location);
    }

    /// One click. Both halves belong to Voice or to the app below.
    fn press(&mut self, at: Point<i32, Logical>) -> bool {
        self.point(at.x, at.y);
        let taken = self.core().voice_button("one".into(), 0x110, true);
        assert_eq!(self.core().voice_button("one".into(), 0x110, false), taken);
        assert!(self.core().voice.input.pressed.is_none());
        taken
    }

    fn card(&mut self) -> &mut Card {
        self.desk.core().voice.card.as_mut().unwrap()
    }

    fn label(&mut self, screen: usize) -> Rect {
        self.card().labels[screen]
    }

    fn overhear(&mut self, text: &str) {
        self.desk.say(Body::Overheard { text: text.into() });
        // Four per second is the most that the text worker gets here.
        std::thread::sleep(Duration::from_millis(75));
    }
}

/// The middle of both buttons in this row, and a place beside them.
fn places(panel: Rect, bottom: bool) -> [Point<i32, Logical>; 3] {
    let right = panel.loc.x + panel.size.w;
    let y = if bottom {
        panel.loc.y + panel.size.h - ROW / 2
    } else {
        panel.loc.y + ROW / 2
    };
    [(right - 59, y), (right - 23, y), (right - 110, y)].map(Into::into)
}

/// Pixels of `rect` on a display, one line after the other.
fn part(picture: &[u8], rect: Rect, screen: usize) -> Vec<u8> {
    let scale = screen as i32 + 1;
    let x = rect.loc.x - 1280 * screen as i32;
    let width = 1280 * scale;
    (rect.loc.y * scale..(rect.loc.y + rect.size.h) * scale)
        .flat_map(|y| {
            let row = y * width;
            let from = ((row + x * scale) * 4) as usize;
            picture[from..from + (rect.size.w * scale * 4) as usize].to_vec()
        })
        .collect()
}

/// The two buttons, without the round end of the label.
fn buttons(label: Rect) -> Rect {
    let x = label.loc.x + label.size.w - 81;
    let y = label.loc.y + label.size.h - ROW + 7;
    Rect::new((x, y).into(), (74, ROW - 14).into())
}

#[test]
fn the_buttons_work_on_every_display() {
    if !isolated("label::the_buttons_work_on_every_display") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    for screen in [0, 1] {
        // The label shows on the pointer's screen only, and goes along.
        s.point(1280 * screen as i32 + 200, 200);
        let quiet = s.settle();
        let other = 1 - screen;
        assert_eq!(
            s.label(other),
            Rect::default(),
            "one label, on screen {screen}"
        );
        let label = s.label(screen);
        assert_eq!(label.size.h, ROW);
        assert!(label.size.w >= REST && label.size.w < 260, "{label:?}");
        if screen == 0 {
            assert_eq!(s.card().small, "Say \"Workspace\"");
        }
        // The W stands in the label, and nowhere else.
        let face = s.card().portrait.as_ref().unwrap().home();
        assert!(label.contains_rect(face), "{face:?} {label:?}");
        assert!(s.core().voice.has_face());
        let [mute, close, beside] = places(label, true);
        // Each button changes under the pointer, at both scales.
        for (at, button) in [(mute, "Mute"), (close, "Turn Voice off")] {
            s.point(at.x, at.y);
            assert!(s.core().voice.over_button(), "{button}");
            let hovered = s.settle();
            let label = s.label(screen);
            let row = buttons(label);
            assert!(
                part(&hovered[screen], row, screen) != part(&quiet[screen], row, screen),
                "{button} looks the same on display {screen}"
            );
            assert_eq!(
                label.loc.x + label.size.w,
                1280 * (screen as i32 + 1) - MARGIN
            );
        }
        s.point(beside.x, beside.y);
        assert!(!s.core().voice.over_button());
        // Muted, and only its own button turns it on again.
        assert!(s.press(mute));
        s.desk
            .until("muted", |v| v.phase == Phase::Muted && !v.microphone());
        s.point(1280 * screen as i32 + 200, 200);
        let muted = s.settle();
        assert_eq!(s.card().small, "Muted");
        let row = buttons(s.label(screen));
        assert!(part(&muted[screen], row, screen) != part(&quiet[screen], row, screen));
        for at in [
            beside,
            beside + Point::from((-60, 0)),
            mute + Point::from((-25, 0)),
        ] {
            assert!(s.press(at), "the label keeps its own clicks");
            s.settle();
            assert!(s.core().voice.muted() && !s.core().voice.microphone());
        }
        assert!(s.press(mute));
        assert!(!s.core().voice.muted());
        s.desk.listening();
        s.core().fold_stay();
        s.point(1280 * screen as i32 + 200, 200);
        s.settle();
    }
    let [_, close, _] = places(s.label(1), true);
    s.draw();
    assert!(s.press(close));
    assert!(!s.core().voice.staying());
    // The box goes away without another message.
    s.desk.until("closed", |v| !v.microphone());
    s.desk.turn();
    assert!(s.core().voice.card.is_none());
}

#[test]
fn the_card_has_the_same_buttons() {
    if !isolated("label::the_card_has_the_same_buttons") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    s.desk.hear("What is a worktree?");
    s.desk.asked();
    s.desk.say(Body::Result(Tool::Reply {
        text: "A second folder.".into(),
        mark: None,
    }));
    s.desk.next();
    s.settle();
    let card = s.card();
    assert!(!card.folded && card.go_on);
    assert!(card.label.starts_with("Listening"), "{}", card.label);
    let [mute, close, beside] = places(s.card().bounds, false);
    // The copy of the label on the other display has them, too.
    assert_eq!(s.label(0), Rect::default());
    assert_eq!(s.card().small, "Listening");
    assert!(s.press(mute));
    s.desk.until("muted", |v| !v.microphone());
    s.settle();
    assert_eq!(s.card().label, "Muted");
    assert_eq!(s.desk.words(), "A second folder.");
    assert!(s.press(mute));
    s.desk.listening();
    s.desk.hear("And what is a rebase?");
    s.desk.until("asked", |v| v.phase == Phase::Submitted);
    s.settle();
    // A press beside the buttons does nothing to the microphone.
    assert!(s.press(beside));
    assert!(s.core().voice.staying() && !s.core().voice.muted());
    let [_, close_now, _] = places(s.card().bounds, false);
    assert_eq!(close_now.x, close.x);
    assert!(s.press(close_now));
    assert!(!s.core().voice.staying());
    s.desk.ended();
}

#[test]
fn the_words_of_the_room_stay_on_the_label() {
    if !isolated("label::the_words_of_the_room_stay_on_the_label") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    let quiet = s.settle();
    let mut rest = s.label(0);
    let right = rest.loc.x + rest.size.w;
    // Without the W, which has its own gestures.
    rest.loc.x += crate::voice::label::FACE + 10;
    rest.size.w -= crate::voice::label::FACE + 10;
    s.desk.say(Body::Level { value: 120 });
    let loud = s.settle();
    assert!(part(&loud[0], rest, 0) != part(&quiet[0], rest, 0));
    s.desk.say(Body::Level { value: 0 });
    for _ in 0..30 {
        s.desk.turn();
        std::thread::sleep(Duration::from_millis(5));
    }
    // Silence: nothing moves, and nothing has to be drawn.
    assert!(s.card().deadline().is_none());
    assert!(part(&s.draw()[0], rest, 0) == part(&quiet[0], rest, 0));
    let mut text = String::new();
    let mut width = 0;
    let long = "so I told them that we should really go to the sea this summer \
        because the mountains were full of tourists and the hotel had no hot water";
    for word in long.split(' ') {
        text += word;
        s.overhear(&text);
        text.push(' ');
        let shown = s.settle();
        let label = s.label(0);
        assert!(label.size.w >= width && label.size.w <= WIDEST);
        width = label.size.w;
        // It grows to the left. The buttons stay, and no word is under them.
        assert_eq!(label.loc.x + label.size.w, right);
        assert_eq!(label.loc.y + label.size.h, rest.loc.y + ROW);
        assert!(label.size.h <= 64);
        let row = buttons(label);
        assert!(
            part(&shown[0], row, 0) == part(&quiet[0], row, 0),
            "{text:?} is under the buttons"
        );
        // The other display shows no words.
        let other = s.label(1);
        assert!(part(&shown[1], other, 1) == part(&quiet[1], other, 1));
    }
    assert!(width > 400);
    // Nothing that answers, remembers or tells other programs has them.
    let core = s.core();
    assert!(core.voice.hears().is_none());
    assert_eq!(core.shared.voice(), "on");
    assert_eq!(core.voice.conversation.last_request(), Last::Nothing);
    let card = s.card();
    assert!(card.words.is_empty() && card.transcript.is_empty() && card.said.is_none());
    assert!(!card.label.contains("summer") && !card.small.contains("summer"));
    // Not a request: the words go after two seconds, then comes the hint.
    let until = Instant::now() + WORDS;
    s.desk.say(Body::Attending {
        state: Attending::NeedsName,
    });
    assert!(!s.card().room.is_empty());
    while !s.card().room.is_empty() {
        assert!(Instant::now() < until + Duration::from_millis(400));
        s.desk.turn();
    }
    assert!(Instant::now() >= until - Duration::from_millis(50));
    assert!(s.card().room.words.is_empty() && s.card().room.page.is_none());
    s.settle();
    assert_eq!(s.card().small, "Start with \"Workspace\"");
    let hint = s.label(0);
    assert!(hint.size.w > REST && hint.size.w < 290, "{hint:?}");
    assert_eq!(hint.loc.x + hint.size.w, right);
}

#[test]
fn words_that_count_open_the_card_where_they_are() {
    if !isolated("label::words_that_count_open_the_card_where_they_are") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    s.core().reduced_animations = false;
    s.card().reduced = false;
    // The pointer is on the second display, so the words show up there.
    s.point(1500, 300);
    s.overhear("Workspace, how");
    s.settle();
    let label = s.label(1);
    assert!(!s.card().room.is_empty() && s.card().output() == s.desk.outputs[1]);
    s.desk.say(Body::Attending {
        state: Attending::Request,
    });
    s.desk.say(Body::Partial {
        revision: 1,
        text: "how".into(),
    });
    s.draw();
    let card = s.card().bounds;
    assert!(s.card().room.is_empty() && !s.card().folded);
    assert_eq!(card.loc + card.size, label.loc + label.size);
    // It opens for a moment, and then nothing of that is left.
    assert!(s.card().deadline().is_some());
    for _ in 0..20 {
        s.settle();
    }
    let card = s.card();
    assert!(card.deadline().is_none(), "{:?}", card.timers());
    // Reduced motion shows the card at once.
    s.core().reduced_animations = true;
    s.card().reduced = true;
    s.core().fold_stay();
    s.overhear("Workspace, how");
    s.settle();
    s.desk.say(Body::Attending {
        state: Attending::Request,
    });
    s.desk.turn();
    assert!(s.card().deadline().is_none());
}

#[test]
fn a_card_that_folded_takes_nothing_from_the_apps() {
    if !isolated("label::a_card_that_folded_takes_nothing_from_the_apps") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    s.desk.hear("What is a worktree?");
    s.desk.asked();
    s.desk.settled();
    s.core()
        .voice_done(Some("A second folder of one project.".into()), None);
    s.settle();
    let panel = s.card().bounds;
    s.point(panel.loc.x + 60, panel.loc.y + 60);
    assert!(!s.card().folded && s.core().scroll_voice(15.));
    s.core().fold_stay();
    s.settle();
    s.point(panel.loc.x + 60, panel.loc.y + 60);
    assert!(!s.core().scroll_voice(15.));
    // A mark that comes now still has a place on every display.
    let screens = s.card().screens.len();
    assert_eq!(s.card().outlines(), screens);
}

#[test]
fn a_click_finds_its_row_after_the_text_size_changed() {
    if !isolated("label::a_click_finds_its_row_after_the_text_size_changed") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    s.card().folded = false;
    s.card().answer = Some(card::Answer::Local);
    s.card().rows = vec!["Yes".into(), "No".into()];
    s.card().text_now("Sure?\u{2029}Yes\u{2029}No".into());
    s.settle();
    let row = |s: &mut Shown| {
        let (loc, top) = (s.card().bounds.loc, s.card().body_top);
        [54, 90, 126].map(|y| s.card().row_at(loc + Point::from((60, top + y))))
    };
    assert_eq!(row(&mut s), [Some(0), Some(1), None]);
    s.card().text_scale = 2.;
    assert_eq!(row(&mut s), [Some(0), Some(1), None]);
}

#[test]
fn every_answer_to_a_question_has_one_line() {
    if !isolated("label::every_answer_to_a_question_has_one_line") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    s.card().folded = false;
    for scale in [1., 1.5, 2., 3.] {
        s.card().text_scale = scale;
        s.card().answer = Some(card::Answer::Local);
        s.card().rows = conversation::answers(true).map(Into::into).into();
        let text = s.card().question_text("Forget everything?");
        s.card().text_now(text);
        s.settle();
        assert_eq!(s.card().lines(), Some((3, 0)), "{scale}");
    }
}

#[test]
fn words_from_before_a_mute_never_come_back() {
    if !isolated("label::words_from_before_a_mute_never_come_back") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    s.overhear("Something private");
    let now = Instant::now();
    s.core().shape_voice_text(now);
    assert!(s.card().drawing);
    // The page is ready, and nobody has read it yet.
    std::thread::sleep(Duration::from_millis(400));
    s.card().forget_room();
    s.card().hear_room("Hello".into(), 400, 1);
    s.desk
        .events
        .dispatch(Some(Duration::ZERO), &mut s.desk.data)
        .unwrap();
    assert!(s.card().room.page.is_none());
}

// The other display has no label, so nothing may wait for it.
#[test]
fn a_conversation_opens_the_microphone_with_its_one_label() {
    if !isolated("label::a_conversation_opens_the_microphone_with_its_one_label") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    let opens = |s: &mut Shown, what: &str| {
        let end = Instant::now() + Duration::from_secs(4);
        while !(s.core().voice.phase == Phase::Staying && s.core().voice.microphone) {
            assert!(Instant::now() < end, "{what}: {:?}", s.core().voice.phase);
            s.desk.turn();
            s.frame();
        }
        assert_eq!(s.frame(), [true, false], "{what}");
    };
    let off = |s: &mut Shown| {
        s.core().end_stay(stay::QUIETLY);
        s.desk.ended();
        pause();
    };
    s.core().mute_stay(true, 0);
    s.desk
        .until("muted", |v| v.phase == Phase::Muted && !v.microphone());
    s.core().mute_stay(false, stay::OPEN);
    opens(&mut s, "after a mute");
    off(&mut s);
    s.core().start_stay();
    opens(&mut s, "from quick settings");
    off(&mut s);
    // A tap that is over before the voice process is ready.
    s.core().voice.close();
    assert_ne!(s.desk.key(true), KeyAction::None);
    assert_eq!(s.frame(), [true, true]);
    assert_eq!(s.desk.key(false), KeyAction::Tap);
    opens(&mut s, "a tap");
}

#[test]
fn words_of_the_room_stay_out_of_pictures_while_the_card_opens() {
    if !isolated("label::words_of_the_room_stay_out_of_pictures_while_the_card_opens") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    s.overhear("the code of the door is four seven one one");
    s.settle();
    let range = s.card().overheard.as_ref().unwrap().1.clone();
    let secret = s.screens[0].drawn[range].to_vec();
    assert!(!secret.is_empty());
    s.core().reduced_animations = false;
    s.desk.say(Body::Attending {
        state: Attending::Request,
    });
    s.draw();
    // The words fade while the card opens.
    assert!(s.screens[0].drawn.iter().any(|id| secret.contains(id)));
    use smithay::backend::renderer::element::Element;
    let name = s.screens[0].output.name();
    let marks = &s.core().shown_marks[&name];
    assert!(!marks.is_empty());
    assert!(!marks.iter().any(|e| secret.contains(e.id())));
}

#[test]
fn a_button_forgets_a_mouse_that_is_gone() {
    if !isolated("label::a_button_forgets_a_mouse_that_is_gone") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    let [mute, ..] = places(s.label(0), false);
    s.point(mute.x, mute.y);
    assert!(s.core().voice_button("one".into(), 0x110, true));
    assert!(s.core().voice.input.pressed.is_some());
    s.core().voice_device_removed("two");
    assert!(s.core().voice.input.pressed.is_some());
    s.core().voice_device_removed("one");
    assert!(s.core().voice.input.pressed.is_none());
}

#[test]
fn a_held_key_has_a_way_out_on_every_display() {
    if !isolated("label::a_held_key_has_a_way_out_on_every_display") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    s.core().end_stay(stay::QUIETLY);
    s.desk.ended();
    pause();
    assert_ne!(s.desk.key(true), KeyAction::None);
    s.desk.ready();
    s.desk.until("listening", |v| v.phase == Phase::Listening);
    s.settle();
    let label = s.label(1);
    let [plain, close, _] = places(label, true);
    // The microphone is only a picture here. A press on it draws.
    assert!(s.press(plain));
    assert_eq!(s.core().voice.phase, Phase::Listening);
    assert!(s.press(close));
    assert!(!s.core().voice.held());
    s.desk.ended();
}

#[derive(Default)]
struct Pixels(Vec<u8>);

impl CaptureSink for Pixels {
    fn damage(
        &mut self,
        _: &[Rectangle<i32, smithay::utils::Buffer>],
        _: smithay::utils::Size<i32, smithay::utils::Buffer>,
    ) -> bool {
        true
    }
    fn pixels(&mut self, pixels: &[u8], _: smithay::utils::Size<i32, smithay::utils::Buffer>) {
        self.0 = pixels.to_vec();
    }
}

/// Screenshots, recordings and screen sharing all begin here. The ones the user
/// starts show the label as the screen does, without words overheard in the
/// room. Magic Cursor's own picture leaves the label out.
#[test]
fn no_picture_of_the_screen_has_the_words_of_the_room() {
    if !isolated("label::no_picture_of_the_screen_has_the_words_of_the_room") {
        return;
    }
    let Some(mut s) = Shown::new() else { return };
    let take = |s: &mut Shown, marks: bool| {
        let output = s.screens[0].output.clone();
        let scene = CaptureScene {
            cursor: false,
            upright: true,
            marks,
        };
        let mut pixels = Pixels::default();
        let core = &mut s.desk.data.state;
        let r = &mut s.renderer;
        assert!(capture_offscreen(
            core,
            r,
            &output,
            None,
            scene,
            None,
            &mut pixels
        ));
        assert_eq!(pixels.0.len(), 1280 * 720 * 4);
        pixels.0
    };
    let before = take(&mut s, false);
    s.overhear("the code of the door is four seven one one");
    let label = s.settle();
    assert!(!s.card().room.is_empty());
    let rect = s.label(0);
    assert!(part(&label[0], rect, 0).iter().any(|p| *p != 0));
    assert!(take(&mut s, false) == before);
    assert!(take(&mut s, true) != before);
    // The label is in the user's own pictures, but not the words from the room: they
    // were for nobody. The state line takes their place.
    use smithay::backend::renderer::element::Element;
    let output = s.screens[0].output.clone();
    let drawn = s.screens[0].drawn.clone();
    let core = s.core();
    let card = core.voice.card.as_ref().unwrap();
    let (_, words, state) = card.overheard.as_ref().expect("the words are marked");
    // The W is in front of them, and the mark has to know that.
    assert!(core.voice.has_face() && words.start > 0, "{words:?}");
    let shown: Vec<_> = core.shown_marks[&output.name()]
        .iter()
        .map(|e| e.id().clone())
        .collect();
    assert!(!words.is_empty() && !state.is_empty());
    assert!(drawn[words.clone()].iter().all(|id| !shown.contains(id)));
    assert!(state.iter().all(|e| shown.contains(e.id())));
    assert_eq!(shown.len(), drawn.len() - words.len() + state.len());
}
