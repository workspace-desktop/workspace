//! One plan owns one granted place. There is at most one outstanding
//! proposal and one newer picture. Acknowledgements for older ids expire.
use super::*;

pub(super) fn portable(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    uri.scheme_str() == Some("https")
        && uri.host().is_some()
        && !url.contains(['@', '?', '#', '%', '\\'])
        && matches!(
            uri.path(),
            "/" | "/search" | "/rooms" | "/results" | "/help" | "/about"
        )
        && valid(url, 512)
}

fn dictation(words: &str) -> Option<&str> {
    let prefix = "type here";
    let rest = words.get(prefix.len()..)?;
    if !words.get(..prefix.len())?.eq_ignore_ascii_case(prefix)
        || !rest.starts_with([' ', ',', ':', '.'])
    {
        return None;
    }
    let text = rest.trim_start_matches([' ', ',', ':', '.']);
    valid(text, MAX_TYPED_BYTES).then_some(text)
}

pub(super) fn contains(a: Area, p: Point) -> bool {
    a.x <= p.x && p.x < a.x + a.w && a.y <= p.y && p.y < a.y + a.h
}

/// The answer says that the thing is not on this page.
fn gives_up(text: &str) -> bool {
    let line = host::normalized(text);
    line.split(' ').any(|w| {
        matches!(
            w,
            "no" | "not" | "cannot" | "t" | "unable" | "nothing" | "nicht" | "kein" | "keine"
        )
    })
}

fn short_note(text: &str) -> bool {
    text.chars().count() <= 62
        && !text.contains(['\n', '…'])
        && !text.contains("...")
        && text
            .split_whitespace()
            .filter(|w| w.ends_with(['.', '?', '!']))
            .count()
            <= 2
}

/// What fits on a note card. A longer answer keeps its beginning.
fn card_text(text: &str) -> String {
    const ROOM: usize = 260;
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some((end, _)) = flat.char_indices().nth(ROOM) else {
        return flat;
    };
    // A space can separate the currency, sign or thousands in an amount.
    // Back up over the whole numeric phrase, even for one very long token.
    let mut cut = &flat[..end];
    while let Some((before, _)) = cut.rsplit_once(' ') {
        let word = before.rsplit(' ').next().unwrap_or_default();
        if !word.contains(char::is_numeric)
            && !matches!(
                word,
                "£" | "€" | "$" | "+" | "-" | "−" | "USD" | "EUR" | "GBP"
            )
        {
            return format!("{before}… Ask for the rest.");
        }
        cut = before;
    }
    "Ask for the full answer.".into()
}

#[test]
fn a_card_keeps_an_amount_or_omits_it_entirely() {
    for number in [
        "1 234 €",
        "− 1 234,50 €",
        "£ 1 234",
        "1 234 567",
        "1 234 USD",
        "€1,234.50",
    ] {
        for gap in 1..number.chars().count() + 1 {
            let prefix = "a".repeat(259 - gap);
            let text = format!("{prefix} {number} and the rest of the answer");
            let shown = card_text(&text);
            assert!(shown.starts_with(&prefix));
            let end = shown.strip_prefix(&prefix).unwrap();
            assert!(
                end.starts_with('…') || end.starts_with(&format!(" {number}")),
                "{number} / {end}"
            );
        }
    }
    let long = "1".repeat(300);
    assert!(!card_text(&long).contains('1'));
}

fn ink_area(p: &Picture, strokes: &[Vec<Point>]) -> Option<Area> {
    let mut points = strokes.iter().flatten();
    let first = points.next()?;
    let (mut x, mut y, mut right, mut bottom) = (first.x, first.y, first.x, first.y);
    for point in points {
        x = x.min(point.x);
        y = y.min(point.y);
        right = right.max(point.x);
        bottom = bottom.max(point.y);
    }
    if right - x < 28. || bottom - y < 28. {
        return None;
    }
    x = (x - 30.).max(0.);
    y = (y - 30.).max(0.);
    let a = Area {
        x,
        y,
        w: (right + 30.).min(p.width as f32) - x,
        h: (bottom + 30.).min(p.height as f32) - y,
    };
    picture::inside(a, p.width, p.height).then_some(a)
}

/// "I can't ..."
fn does(step: &Step) -> &'static str {
    match step {
        Step::Click { .. } | Step::Move { .. } => "click",
        Step::Drag { .. } => "move things",
        Step::Scroll { .. } => "scroll",
        Step::Type { .. } | Step::Press { .. } => "type",
        Step::OpenApp { .. } | Step::OpenLink { .. } | Step::Focus { .. } => "open anything",
        Step::Hold { .. } | Step::Desktop { .. } => "do that",
    }
}

impl Task {
    pub(super) fn new(record: Record, place: Place) -> Self {
        Self {
            record,
            needs_input: false,
            doubtful: false,
            read_only: false,
            place,
            until: Instant::now(),
            paused_for: None,
            last_frame: None,
            incoming: None,
            last_read: None,
            controls: None,
            fresh_controls: None,
            in_use: None,
            read: None,
            replans: 0,
            remaining: 0,
            picture: None,
            words: Words::default(),
            second_read: None,
            restoring: false,
            reference: None,
            said: None,
            reworded: false,
            resubmitted: false,
            look_at: None,
            blind: false,
            typed_in: None,
            typed_freely: false,
            known_field: false,
            into_field: false,
            sent_back: false,
            field_frame: None,
            clicked_window: None,
            field_reads: 0,
            editor: None,
            hover_attempts: 0,
            previous: None,
            last_change: None,
            before_change: None,
            checking: false,
            before_input: None,
            tried_alternative: false,
            cookie: None,
            managed: false,
            newer: None,
            ink: vec![],
            pending: None,
            actions: VecDeque::new(),
            shapes: vec![],
            watching: false,
            preview: None,
            browser: None,
            answer: None,
        }
    }
}

impl Task {
    pub(super) fn id(&self) -> TaskId {
        self.record.task
    }
    pub(super) fn observe(&mut self, s: &str) {
        self.record_observation(Origin::Helper, s)
    }
    pub(super) fn record_observation(&mut self, source: Origin, s: &str) {
        append(
            &mut self.record.observations,
            Observation {
                source,
                text: short(s, 600),
            },
            8,
        )
    }
    pub(super) fn watch(&mut self, out: &mut Output, rate: u8) {
        self.watching = rate != 0;
        out.send(ToCore::Watch {
            task: self.id(),
            place: self.place.clone(),
            per_second: rate,
            longest_edge: if rate <= 2 { 2560 } else { 1280 },
        })
    }
    fn cancel_plan(&mut self, out: &mut Output) {
        out.queue.retain(|e| {
            !matches!(e,
                Effect::Core(ToCore::Act{task,..}|ToCore::Ask{task,..}) |
                Effect::Fast{task,..} if *task == self.id()
            )
        });
        match self.pending.take() {
            Some(Pending::Infer(id) | Pending::Review(id, _)) => out.cancel(id),
            Some(Pending::Fast) => out.queue.push(Effect::StopFast(self.id())),
            _ => {}
        }
        self.actions.clear();
        self.incoming = None;
        self.controls = None;
        self.fresh_controls = None;
        self.in_use = None;
        self.read = None;
        self.replans = 0;
        self.picture = None;
        self.words = Words::default();
        self.second_read = None;
        self.reference = None;
        self.said = None;
        self.reworded = false;
        self.resubmitted = false;
        self.look_at = None;
        self.blind = false;
        self.typed_in = None;
        self.sent_back = false;
        self.previous = None;
        self.last_change = None;
        self.before_change = None;
        self.checking = false;
        self.before_input = None;
        self.tried_alternative = false;
        self.cookie = None;
        self.managed = false;
        self.field_frame = None;
        self.clicked_window = None;
        self.editor = None;
        self.hover_attempts = 0;
        self.newer = None;
        self.ink.clear();
        self.shapes.clear();
        self.answer = None;
    }
    pub(super) fn revise(&mut self, out: &mut Output) {
        let current = self.interrupt(out);
        self.resume(out, current);
    }
    /// Drop the plan. The picture is still good for the next one.
    pub(super) fn interrupt(&mut self, out: &mut Output) -> Option<Picture> {
        // Keep the grant active. A Watch with rate zero would pause Core's
        // feed until the next trusted resume, even for an ordinary edit.
        let current = self.newer.take().or_else(|| {
            if matches!(self.pending, Some(Pending::Sent(..) | Pending::Fast)) {
                None
            } else {
                self.picture.take()
            }
        });
        let field = self.field_frame;
        self.cancel_plan(out);
        self.record.state = TaskState::Thinking;
        self.field_frame = field.filter(|_| current.is_some());
        current
    }
    pub(super) fn resume(&mut self, out: &mut Output, current: Option<Picture>) {
        if let Some(p) = current {
            self.receive(out, p);
        } else {
            self.watch(out, 2);
        }
    }
    pub(super) fn stop(&mut self, out: &mut Output, state: TaskState) {
        self.cancel_plan(out);
        if self.watching && state == TaskState::Paused {
            self.paused_for = Some(self.until.saturating_duration_since(Instant::now()));
        } else if state != TaskState::Paused {
            self.paused_for = None;
        }
        if self.watching {
            self.watch(out, 0);
        }
        self.record.state = state;
    }
    pub(super) fn start(&mut self, out: &mut Output, grant: Grant) {
        if self.place != grant.place {
            self.last_frame = None
        }
        self.paused_for = None;
        self.place = grant.place;
        self.browser = grant
            .blank_browser
            .filter(|s| valid(s, voice_protocol::MAX_NAME_BYTES));
        self.remaining = grant.max_steps.min(64);
        self.until = Instant::now() + grant.duration.min(Duration::from_secs(600));
        self.record.state = TaskState::Thinking;
        self.watch(out, 2);
    }
    pub(super) fn read_below(&self, out: &Output) -> bool {
        !out.answers_only
            && self.read_only
            && !self.tried_alternative
            && matches!(self.last_change, Some(Step::Scroll { .. }))
            && self
                .record
                .words
                .back()
                .is_some_and(|s| navigation::scroll_then_read(&host::normalized(s)))
    }

    pub(super) fn consider(&mut self, out: &mut Output, crop: Option<Area>) {
        if self.preview == Some(Intent::Interact) && self.record.words.is_empty() {
            self.needs_input = true;
        }
        if self.remaining == 0 || Instant::now() >= self.until {
            return self.fail(out, "The task reached its limit.");
        }
        let Some(p) = &self.picture else { return };
        let marked = ink_area(p, &self.ink);
        let crop = crop.or(marked);
        // A control number can cover a word or look like part of a price.
        let marks = self.record.words.back().is_some_and(|s| marking(s));
        let image = if self.read_only && (marked.is_some() || !marks) {
            p.encode(crop, &self.ink, false)
        } else {
            p.png(crop, &self.ink)
        };
        let Some(bytes) = image else {
            return self.fail(out, "I couldn't read the picture.");
        };
        self.remaining -= 1;
        let windows: Vec<_> = p
            .windows
            .iter()
            .take(24)
            .map(|w| {
                let mut info = json!({
                    "window":w.window,"app":short(&w.app,80),"focused":w.focused
                });
                if matches!(p.place, Place::Hidden { .. }) {
                    info["title"] = json!(short(&w.title, 160));
                }
                info
            })
            .collect();
        let mut text = json!({"spoken":self.record.words,"observations":self.record.observations,
            "can_type":self.field_frame==Some(p.frame),"crop":crop.is_some(),"windows":windows});
        self.blind = true;
        if let Some(c) = self.controls.as_ref().filter(|_| out.local_labels) {
            let names = c.list(p.frame);
            if !names.is_empty() {
                self.blind = false;
                text["controls"] = json!(names)
            }
        }
        if self.preview == Some(Intent::Interact) {
            text["spoken"] = json!([self.record.title]);
        }
        if !self.ink.is_empty() {
            text["user_mark"] = json!("Answer about the circled item in one short sentence. Explain its meaning if asked. Do not add a numbered list or a code.");
        }
        if self.read_only || out.answers_only {
            text["read_only"] = json!(true);
            if self.read_below(out) {
                text["read_below"] = json!(true);
            }
            if let Some(hint) = self
                .record
                .words
                .back()
                .and_then(|s| navigation::reading_hint(&host::normalized(s), p))
            {
                text["hearing_hint"] = json!(hint);
            }
            if marks {
                text["mark"] = json!(true);
                if let Some(said) = &self.said {
                    text["last_answer"] = json!(said);
                    text["several"] =
                        json!("If several things match, mark only the one in last_answer.")
                }
            }
        }
        if self.restoring {
            text["observations"] = json!([]);
            // Start the original request in the new browser, then restore
            // the corrections and prior findings when checking the results.
            text["spoken"] = json!([self.record.words.front()]);
            text["restore_goal"] = json!(true);
        }
        if self.needs_input
            && matches!(p.place, Place::Screen { .. })
            && self.record.words.front().is_some_and(|s| host::search(s))
            && !p.windows.iter().any(|w| {
                w.app.to_ascii_lowercase().contains("firefox")
                    || w.app.to_ascii_lowercase().contains("chrom")
            })
        {
            text["may_open_browser"] = json!(true);
        }
        if !self.read_only && self.preview.is_none() && fast::game(p).is_some() {
            text["game"] = json!(fast::guide(self))
        } else if self.needs_input && (!p.boxes.is_empty() || self.controls.is_some()) {
            text["needs_input"] = json!(true)
        }
        if self.awaiting_search() {
            text["submit_search"] = json!(true);
            text["can_type"] = json!(false);
        } else if self.field_frame == Some(p.frame) && self.needs_input {
            text["enter_text"] = json!(true);
        }
        if self.checking {
            text["check_result_only"] = json!(true)
        }
        // A new browser shows the start page, which cannot have the answer.
        let lowest = |w: &str| {
            matches!(
                w,
                "cheaper" | "cheapest" | "quicker" | "quickest" | "shorter" | "shortest"
            )
        };
        if !marks
            && self
                .record
                .words
                .back()
                .is_some_and(|s| host::normalized(s).split(' ').any(lowest))
        {
            text["compare"] = json!("Compare every item and name the lowest.")
        }
        if self.unsearched(p) {
            text["search_first"] = json!(true)
        }
        if !self.read_only {
            self.keep(out);
        }
        self.pending = Some(Pending::Infer(out.infer(
            text,
            Some(bytes),
            self.preview.is_some(),
        )));
        self.record.state = TaskState::Thinking;
    }
    fn draw(&mut self, out: &mut Output, shape: Shape, done: bool) {
        let mut shape = shape;
        if let Shape::Note { text, .. } = &mut shape {
            if !short_note(text) {
                if done
                    && out.card == Some(self.id())
                    && valid(text, voice_protocol::MAX_TEXT_BYTES)
                {
                    out.long_reply = Some(std::mem::take(text));
                    return self.stop(out, TaskState::Done);
                }
                if out.display_notes {
                    *text = card_text(text);
                }
            }
        }
        if !shape.valid() {
            return self.stop(out, TaskState::Failed);
        }
        let Some(p) = &self.picture else {
            return self.stop(out, TaskState::Failed);
        };
        // Core only draws on real outputs. A private result is already
        // recorded for follow-up questions, even without a visible viewer.
        if out.display_notes && matches!(p.place, Place::Hidden { .. }) {
            if done {
                return self.stop(out, TaskState::Done);
            }
            return self.next(out, &Numbered);
        }
        self.shapes.push(shape);
        let id = out.id();
        out.send(ToCore::Draw {
            id,
            task: self.id(),
            frame: p.frame,
            shapes: self.shapes.clone(),
        });
        self.pending = Some(Pending::Draw(id, done))
    }
    fn note(&mut self, out: &mut Output, text: String) {
        self.observe(&text);
        self.draw(
            out,
            Shape::Note {
                beside: Area {
                    x: 0.,
                    y: 0.,
                    w: 1.,
                    h: 1.,
                },
                text,
            },
            true,
        )
    }
    pub(super) fn fail(&mut self, out: &mut Output, msg: &str) {
        // A guess while the user still speaks was never their task.
        if self.record.words.is_empty() {
            return self.stop(out, TaskState::Done);
        }
        self.observe(msg);
        if let Some(p) = &self.picture {
            if out.display_notes && matches!(p.place, Place::Hidden { .. }) {
                return self.stop(out, TaskState::Failed);
            }
            let id = out.id();
            out.send(ToCore::Draw {
                id,
                task: self.id(),
                frame: p.frame,
                shapes: vec![Shape::Note {
                    beside: Area {
                        x: 0.,
                        y: 0.,
                        w: 1.,
                        h: 1.,
                    },
                    text: msg.into(),
                }],
            });
            if out.display_notes && self.until > Instant::now() {
                self.cancel_plan(out);
                self.pending = Some(Pending::Showing(
                    self.until.min(Instant::now() + Duration::from_millis(2400)),
                    TaskState::Failed,
                ));
                return;
            }
        }
        self.stop(out, TaskState::Failed)
    }
    /// A private browser that has not been asked anything yet.
    fn unsearched(&self, p: &Picture) -> bool {
        (matches!(p.place, Place::Hidden { .. }) || self.sent_back) && self.nothing_searched()
    }
    pub(super) fn nothing_searched(&self) -> bool {
        let request = if self.restoring {
            self.record.words.front()
        } else {
            self.record.words.back()
        };
        let untouched = match self.last_change {
            None | Some(Step::OpenApp { .. }) => true,
            Some(Step::Click { .. }) => self.into_field,
            _ => false,
        };
        untouched && request.is_some_and(|s| host::search(s))
    }
    fn awaiting_search(&self) -> bool {
        matches!(self.last_change, Some(Step::Type { .. }))
            && self.record.words.front().is_some_and(|s| host::search(s))
    }
    fn secret(&self, p: &Picture, step: &Step) -> bool {
        let at = match step {
            Step::Click { at, .. } => Some(*at),
            Step::Type { .. } | Step::Press { .. } => None,
            _ => return false,
        };
        self.controls.as_ref().is_some_and(|c| {
            c.warnings(p.frame, at)
                .any(|n| n.secret || judge::secret_label(&n.name))
        })
    }

    /// The user lets Voice look at this screen and nothing else.
    fn only_looks(&self, out: &Output) -> bool {
        out.look_only && !matches!(self.place, Place::Hidden { .. })
    }

    /// Say so instead of a step. `name` is what the step was for.
    fn cannot(&mut self, out: &mut Output, step: &str, name: Option<String>) {
        self.actions.clear();
        // A long name is a guess of the planner, not words on the screen.
        out.offer = name.filter(|n| valid(n, 80) && n != "control" && n != "page");
        let mut text = format!("I can look here, but I can't {step}.");
        if out.offer.is_some() {
            text += " Should I point at it?";
        }
        self.note(out, text)
    }

    pub(super) fn act(&mut self, out: &mut Output, step: Step) {
        self.take(out, step, None)
    }

    /// `words` is why the user should decide. Core then asks about this step
    /// itself and shows them beside its own question.
    fn take(&mut self, out: &mut Output, step: Step, words: Option<String>) {
        let asks = words.is_some();
        if out.answers_only {
            return self.stop(out, TaskState::Failed);
        }
        if self.only_looks(out) {
            return self.cannot(out, does(&step), None);
        }
        // A picture from before this input cannot show its result.
        self.incoming = None;
        self.newer = None;
        self.fresh_controls = None;
        self.replans = 0;
        let read = self.read.take();
        let known = std::mem::take(&mut self.known_field);
        let Some(p) = &self.picture else { return };
        let id = out.id();
        if self.secret(p, &step) {
            return self.fail(out, "I can't use a password, payment or code field.");
        }
        let summary = short(&json!(&step).to_string(), 300);
        if matches!(step, Step::Move { .. }) && navigation::browser(p) {
            // A hover may change the control or its label. Permit one
            // alternative, then stop before the pointer bounces between them.
            if self.hover_attempts >= 2 {
                return self.fail(out, "I couldn't verify which control to use.");
            }
            self.hover_attempts += 1;
        }
        if self.awaiting_search() && matches!(step, Step::Click { .. }) {
            self.editor = None;
        }
        if !matches!(step, Step::Move { .. }) {
            self.hover_attempts = 0;
            if !matches!(step, Step::Click { .. } | Step::Type { .. }) {
                self.editor = None;
            }
            if navigation::browser(p)
                && matches!(
                    step,
                    Step::Click { .. } | Step::Scroll { .. } | Step::Press { .. }
                )
            {
                self.before_input = Some(navigation::sample(p));
            }
            self.field_reads = 0;
            self.clicked_window = match (&step, p.windows.as_slice()) {
                (Step::Click { .. }, [w]) if w.focused => Some(w.window),
                _ => None,
            };
            if matches!(step, Step::Type { .. }) {
                self.typed_in = self.editor.or(p.caret);
                self.typed_freely = !asks;
            }
            // A first click into an empty field searches nothing yet.
            self.into_field = matches!(&step, Step::Click { at, .. } if self.nothing_searched()
                && p.control_at(*at).is_some_and(|b| b.w >= 200. && b.h <= 80.));
            self.before_change = self.last_change.replace(step.clone())
        }
        // Without this a second search types "Paris" behind "London".
        let step = match step {
            Step::Type { text, .. } if known => Step::Type {
                text,
                replace: true,
            },
            step => step,
        };
        out.send(ToCore::Act {
            id,
            task: self.id(),
            frame: p.frame,
            step,
            read,
            words,
        });
        self.pending = Some(Pending::Sent(id, summary));
        self.record.state = if asks {
            TaskState::Asking
        } else {
            TaskState::Working
        };
    }
    /// Core keeps these pixels until the step they belong to is done.
    fn keep(&mut self, out: &mut Output) {
        let frame = self.picture.as_ref().map(|p| p.frame);
        if let Some(frame) = frame.filter(|_| self.in_use != frame) {
            self.in_use = Some(frame);
            out.send(ToCore::Use {
                task: self.id(),
                frame,
            });
        }
    }

    /// The newest picture already shows something else at this step's place.
    pub(super) fn moved(&self, step: &Step) -> bool {
        let (Some(p), Some(now)) = (&self.picture, &self.newer) else {
            return false;
        };
        let here = match step {
            Step::Click { at, .. } => vec![*at],
            Step::Drag { from, to } => vec![*from, *to],
            Step::Type { .. } | Step::Press { .. } => {
                self.editor.or(p.caret).map(center).into_iter().collect()
            }
            _ => vec![],
        };
        let field = |at| match step {
            Step::Type { .. } | Step::Press { .. } => true,
            Step::Click { .. } => self.controls.as_ref().is_some_and(|c| {
                c.warnings(p.frame, Some(at))
                    .any(|n| n.role == live_tree::Role::Field)
            }),
            _ => false,
        };
        !p.same_windows(now) || here.iter().any(|at| !p.same_at(now, *at, field(*at)))
    }

    /// Something can always move on a page. A plan stays good if the place of
    /// its first step still looks the same.
    pub(super) fn still_fits(
        &mut self,
        plan: &Result<String, Failure>,
        pointer: &dyn Pointer,
    ) -> bool {
        use Action::*;
        let (Some(p), Some(now)) = (&self.picture, &self.newer) else {
            return true;
        };
        let Some(action) = plan
            .as_ref()
            .ok()
            .and_then(|s| serde_json::from_str::<Plan>(s).ok())
            .and_then(|p| p.actions.into_iter().next())
        else {
            return false;
        };
        let targets = picture::Targets {
            primary: pointer,
            controls: self.controls.as_ref(),
            words: &self.words,
        };
        let fits = match action {
            // An answer about a page that is still loading can be wrong. A
            // page that never rests gets it on the third picture.
            Done { .. } | Note { .. } | Ask { .. } | Remember { .. } => {
                self.replans >= 2 && p.same_windows(now)
            }
            Click { .. }
            | Move { .. }
            | Scroll { .. }
            | Drag { .. }
            | Type { .. }
            | Press { .. } => action
                .step(p, &targets)
                .is_some_and(|step| !self.moved(&step)),
            _ => false,
        };
        if !fits {
            self.replans = self.replans.saturating_add(1);
        }
        fits
    }

    pub(super) fn reopen(&mut self, out: &mut Output, url: String) {
        let question = format!("Open {url} in a private window? Your sign-in stays here.");
        self.ask(out, question, Some(Step::OpenLink { url }));
    }
    pub(super) fn ask(&mut self, out: &mut Output, text: String, step: Option<Step>) {
        if self.only_looks(out) {
            return match step {
                Some(step) => self.cannot(out, does(&step), None),
                None => self.note(out, text),
            };
        }
        if let Some(step) = step {
            if text.len() > MAX_NOTE_BYTES {
                return self.fail(out, "I couldn't show the whole action for review.");
            }
            self.keep(out);
            // The yes covers only this click. Keep its place as a candidate
            // for a separate check before typing on a new frame.
            if out.judge {
                self.editor = match (&step, &self.picture) {
                    (Step::Click { at, .. }, Some(p)) => p.control_at(*at),
                    _ => None,
                }
            }
            return self.take(out, step, Some(text));
        }
        let id = out.id();
        let ask = ToCore::Ask {
            id,
            task: self.id(),
            text,
        };
        if !ask.valid() {
            return self.fail(out, "I couldn't show the whole action for review.");
        }
        out.send(ask);
        self.pending = Some(Pending::Ask(id));
        self.record.state = TaskState::Asking;
    }

    pub(super) fn next(&mut self, out: &mut Output, pointer: &dyn Pointer) {
        use Action::*;
        while let Some(mut action) = self.actions.pop_front() {
            if self.remaining == 0 || Instant::now() >= self.until {
                return self.fail(out, "The task reached its limit.");
            }
            self.remaining -= 1;
            let Some(p) = &self.picture else { return };
            let targets = picture::Targets {
                primary: pointer,
                controls: self.controls.as_ref(),
                words: &self.words,
            };
            let locate = |name: &str, n| p.locate(&targets, name, n);
            let invalid = "I couldn't match that step to this picture.";
            let done = matches!(action, Done { .. })
                || (self.actions.is_empty() && matches!(action, Note { .. }));
            let circle = matches!(action, Circle { .. });
            if self.awaiting_search() && matches!(action, Done { .. } | Note { .. }) {
                return self.fail(out, "I couldn't verify the search results.");
            }
            if let Done { text, .. } | Note { text, .. } = &action {
                // "No roses on this page" is no answer to a search.
                if (self.restoring || gives_up(text))
                    && !self.read_only
                    && !self.sent_back
                    && self.nothing_searched()
                    && !p.boxes.is_empty()
                {
                    self.sent_back = true;
                    self.actions.clear();
                    self.observe("Nothing has been searched yet. Click the search field and type the words first.");
                    return self.consider(out, None);
                }
                if self.restoring {
                    return self.fail(out, "I couldn't continue on the private screen.");
                }
            }
            let ask = matches!(action, Ask { .. });
            if let Done { text, .. } | Note { text, .. } = &action {
                // Without its price nobody can check which one is cheapest.
                let request = self.record.words.back().map_or("", String::as_str);
                let free = host::normalized(text)
                    .split(' ')
                    .any(|w| matches!(w, "free" | "gratis" | "kostenlos"));
                let answers = matches!(action, Done { .. }) && !gives_up(text) && !free;
                if host::cheapest(&host::normalized(request))
                    && !text::amount(text)
                    && (text::lowest(text) || answers)
                    && !marking(request)
                {
                    if self.reworded {
                        return self.fail(out, "I couldn't read the prices here.");
                    }
                    self.reworded = true;
                    self.actions.clear();
                    self.observe("Say the price with the name, like: NAME is PRICE. If a price is cut off, say that you cannot read it.");
                    return self.consider(out, None);
                }
            }
            if let Remember { text } | Note { text, .. } | Done { text, .. } | Ask { text } =
                &mut action
            {
                let said = self
                    .record
                    .words
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
                if !text::supported(&text::said_names_out(text, &said), "") {
                    let first = self.words.verified(text);
                    let second = self.second_read.as_ref().and_then(|w| w.verified(text));
                    let once = self.second_read.is_some() && (first.is_none() || second.is_none());
                    let Some(shown) = first.or(second) else {
                        let price = text::values(text).iter().any(|v| text::amount(v));
                        let count = text::values(text)
                            .iter()
                            .all(|v| v.len() <= 2 && v.chars().all(|c| c.is_ascii_digit()));
                        if (price || count) && !ask && !self.reworded && !self.words.0.is_empty() {
                            // The next answer goes through the same check.
                            self.reworded = true;
                            self.actions.clear();
                            if !price {
                                // "Found 3 campsites" counts what nobody printed.
                                self.observe("A number in that answer is not in the picture. Do not count. Answer with words and numbers from the picture only.");
                                return self.consider(out, None);
                            }
                            let rows = self.words.price_rows();
                            self.observe("A price in that answer was not next to the same name in the picture. Answer with one name and its price only, like: NAME is PRICE.");
                            if !rows.is_empty() {
                                self.observe(&format!("The rows read: {rows}"));
                            }
                            return self.consider(out, None);
                        }
                        return self.fail(out, "I couldn't read that value in this picture.");
                    };
                    *text = if once {
                        format!("I read {shown}")
                    } else {
                        shown
                    };
                    if !ask {
                        append(&mut self.record.verified, short(text, 600), 4);
                    }
                }
            }
            match action {
                Scroll { .. } if self.read_below(out) => {
                    // Only the request to read further carries over. Calculate
                    // the scroll again on the current focused browser window.
                    if let Some(fresh) = self.newer.take() {
                        if fresh.windows != p.windows || fresh.place != p.place {
                            return self.fail(out, "The page changed while I was reading.");
                        }
                        self.picture = Some(fresh);
                        self.words = Words::default();
                        self.second_read = None;
                    }
                    let Some(current) = self
                        .picture
                        .as_ref()
                        .filter(|p| self.last_frame == Some(p.frame))
                    else {
                        return self.fail(out, "The page changed while I was reading.");
                    };
                    let Some(step) = navigation::Navigation::Scroll(5).step(current) else {
                        return self.fail(out, "Focus the browser first.");
                    };
                    self.actions.clear();
                    self.tried_alternative = true;
                    self.read_only = false;
                    return self.act(out, step);
                }
                Remember { text } if valid(&text, 600) => {
                    self.record_observation(Origin::Picture, &text)
                }
                Note {
                    text,
                    target,
                    number,
                }
                | Done {
                    text,
                    target,
                    number,
                } => {
                    let row = locate(target.as_deref().unwrap_or("result"), number);
                    let beside = if let Some(a) = self.words.locate(&text, row).or_else(|| {
                        target
                            .as_deref()
                            .and_then(|name| self.words.locate(name, row))
                    }) {
                        a
                    } else if target.is_none() && number.is_none() {
                        Area {
                            x: 0.,
                            y: 0.,
                            w: 1.,
                            h: 1.,
                        }
                    } else if let Some(a) = locate(target.as_deref().unwrap_or("result"), number) {
                        a
                    } else {
                        return self.fail(out, invalid);
                    };
                    if done {
                        self.record_observation(Origin::Picture, &text)
                    }
                    return self.draw(out, Shape::Note { beside, text }, done);
                }
                Circle { target, number } | Highlight { target, number } => {
                    let row = locate(&target, number);
                    if target.is_empty() {
                        return self.fail(out, "I can't see that here.");
                    }
                    // "Highlight it" needs something said or drawn before.
                    let vague = self.record.words.back().is_some_and(|s| {
                        let line = host::normalized(s);
                        let line = line.strip_suffix(" please").unwrap_or(&line);
                        line.ends_with(" it") && line.split(' ').count() <= 5
                    });
                    if vague
                        && self.said.is_none()
                        && self.reference.is_none()
                        && self.ink.is_empty()
                    {
                        self.actions.clear();
                        return self.note(out, "What should I mark?".into());
                    }
                    let price = self.record.words.back().is_some_and(|s| {
                        let s = s.to_lowercase();
                        s.contains("preis") || plan::PRICE.iter().any(|w| s.contains(w))
                    });
                    // The planner must choose a box even if no price is here.
                    let fits = !price || target.contains(|c: char| c.is_ascii_digit());
                    let price_box = price.then(|| self.words.locate("price", row)).flatten();
                    // Only the words "the price". With several of them on the
                    // screen the number of a box is a guess.
                    let bare = self
                        .record
                        .words
                        .back()
                        .is_some_and(|s| price_mark(s).is_some() && self.ink.is_empty());
                    // A follow-up like "circle the price" refers to the last
                    // verified answer only if it is visible and unique here.
                    let spoken = self
                        .record
                        .words
                        .back()
                        .map(|s| host::normalized(s))
                        .unwrap_or_default();
                    let word = spoken
                        .split_once(" the word ")
                        .and_then(|(_, tail)| tail.split_whitespace().next());
                    let named = self
                        .controls
                        .as_ref()
                        .and_then(|c| c.locate(p.frame, word.unwrap_or(&target), number))
                        .or_else(|| p.locate(pointer, word.unwrap_or(&target), None))
                        .filter(|_| fits);
                    let area = if let Some(a) = named {
                        Some(a)
                    } else if let Some(name) =
                        word.filter(|_| self.ink.is_empty() && !self.words.0.is_empty())
                    {
                        self.words
                            .prominent(name)
                            .or_else(|| self.words.locate(name, row))
                    } else if let Some(value) = self.reference.as_deref().filter(|v| {
                        self.ink.is_empty() && !(host::cheapest(&spoken) && self.words.beaten(v))
                    }) {
                        self.words
                            .locate(value, None)
                            .or_else(|| self.words.locate("price", None))
                    } else if bare {
                        self.words.locate("price", None)
                    } else {
                        price_box
                            .or_else(|| self.words.locate(&target, row).filter(|_| fits))
                            .or_else(|| self.words.locate(&target, None).filter(|_| fits))
                            .or(row.filter(|_| !price))
                    };
                    let Some(area) = area else {
                        if price && self.words.several_prices() {
                            self.actions.clear();
                            return self.note(out, "Which price?".into());
                        }
                        if price && !self.words.0.is_empty() {
                            return self.fail(out, "I can't see that price here.");
                        }
                        return self.fail(out, invalid);
                    };
                    return self.draw(
                        out,
                        if circle {
                            Shape::Circle { around: area }
                        } else {
                            Shape::Highlight { area }
                        },
                        self.read_only && self.actions.is_empty(),
                    );
                }
                Crop { target, number } => {
                    let Some(a) = locate(&target, number) else {
                        return self.fail(out, invalid);
                    };
                    self.actions.clear();
                    return self.consider(out, Some(a));
                }
                Ask { text } => {
                    self.actions.clear();
                    return self.ask(out, text, None);
                }
                Fast { text }
                    if !out.answers_only
                        && !self.read_only
                        && !self.only_looks(out)
                        && valid(&text, 2048) =>
                {
                    self.actions.clear();
                    out.queue.push(Effect::Fast {
                        task: self.id(),
                        frame: p.frame,
                        rules: text,
                        remaining: self.remaining,
                        until: self.until,
                    });
                    self.pending = Some(Pending::Fast);
                    self.record.state = TaskState::Working;
                    return;
                }
                other => {
                    if self.read_only || out.answers_only {
                        return self.fail(out, "I couldn't read that part of the picture.");
                    }
                    if self.only_looks(out) {
                        let (step, name) = match other {
                            Click { target, .. } | Move { target, .. } => ("click", Some(target)),
                            Drag { target, .. } => ("move things", Some(target)),
                            Type { .. } | Press { .. } => ("type", None),
                            Scroll { .. } => ("scroll", None),
                            Open { .. } | Link { .. } | Focus { .. } => ("open anything", None),
                            Fast { .. } => ("play", None),
                            _ => ("do that", None),
                        };
                        return self.cannot(out, step, name);
                    }
                    let hint = match &other {
                        Click { target, .. } => target.clone(),
                        Link { url } => url.clone(),
                        Press { key } => key.clone(),
                        _ => String::new(),
                    };
                    let click = matches!(other, Click { .. });
                    // Without the list of controls the planner can miss the
                    // field and press the button of an empty search.
                    let blind = click
                        && out.judge
                        && self.blind
                        && self.unsearched(p)
                        && navigation::browser(p)
                        && self.field_reads < 3;
                    if blind && self.actions.is_empty() {
                        return self.plan_again(out);
                    }
                    let Some(step) = other.step(p, &targets) else {
                        if blind {
                            return self.plan_again(out);
                        }
                        // The relay can expire before the planner answers.
                        // Ask once for a fresh view. Keep only the name.
                        if click
                            && self.controls.is_none()
                            && !self.tried_alternative
                            && matches!(p.place, Place::Window { .. } | Place::Hidden { .. })
                            && valid(&hint, 120)
                            && hint != "control"
                            && out.judge
                        {
                            self.tried_alternative = true;
                            self.actions.push_front(Click {
                                target: hint,
                                number: None,
                            });
                            return self.watch(out, 2);
                        }
                        // The list can be away a second time while the page
                        // changes. Then a new plan has to start from it.
                        if click
                            && self.controls.is_none()
                            && matches!(p.place, Place::Window { .. } | Place::Hidden { .. })
                            && self.field_reads < 3
                            && out.judge
                        {
                            return self.plan_again(out);
                        }
                        return self.fail(out, invalid);
                    };
                    // The search button before any text is in the field.
                    let empty = click
                        && out.judge
                        && self.nothing_searched()
                        && !matches!(self.actions.front(), Some(Type { .. }))
                        && matches!(
                            host::normalized(&hint).as_str(),
                            "search" | "go" | "find" | "suchen" | "suche" | "los" | "finden"
                        )
                        && matches!(step, Step::Click { at, .. }
                            if p.control_at(at).is_some_and(|b| b.w < 200.));
                    // Something wide enough to be that field is here.
                    let field = p.boxes.iter().any(|b| b.w >= 200. && b.h <= 80.)
                        || self
                            .controls
                            .as_ref()
                            .is_some_and(|c| !c.page_fields(p.frame).is_empty());
                    if empty && field {
                        let c = self.controls.as_ref();
                        let fields = c.map(|c| c.page_fields(p.frame)).unwrap_or_default();
                        if let ([number], Some(false)) = (fields.as_slice(), c.map(|c| c.partial()))
                        {
                            self.actions.clear();
                            self.actions.push_front(Click {
                                target: "control".into(),
                                number: Some(*number),
                            });
                            continue;
                        }
                        // The second time the button may be what opens it.
                        if !self.tried_alternative {
                            self.tried_alternative = true;
                            self.actions.clear();
                            self.observe("Nothing is typed yet. Click the empty field next to that button, then type.");
                            // Firefox first lists the button without its field.
                            // A moment later the field is there too.
                            if fields.is_empty() && self.controls.is_some() {
                                self.previous = None;
                                self.controls = None;
                                return self.look_again();
                            }
                            return self.consider(out, None);
                        }
                    }
                    // The model pointed at the field again instead of its button.
                    let same = match (&step, self.typed_in) {
                        (Step::Click { at, .. }, Some(field)) => p
                            .control_at(*at)
                            .is_some_and(|b| Some(b) == p.control_at(center(field))),
                        _ => false,
                    };
                    if same && self.awaiting_search() && !self.resubmitted {
                        self.resubmitted = true;
                        self.previous = None;
                        self.actions.clear();
                        self.observe("That is the field, and its text is already there. Click the button that starts the search.");
                        return self.consider(out, None);
                    }
                    // A name, a page label or the model's risk assessment cannot
                    // establish what a click or keystroke actually does.
                    let request = if self.restoring {
                        self.record.words.front()
                    } else {
                        self.record.words.back()
                    };
                    let words = request.map_or("", String::as_str);
                    if matches!(step, Step::Type { .. }) && self.field_frame != Some(p.frame) {
                        // Core took the list of controls back while the model
                        // was thinking. The next one shows the caret again.
                        if self.needs_input
                            && out.judge
                            && self.controls.is_none()
                            && matches!(p.place, Place::Hidden { .. })
                            && matches!(self.last_change, Some(Step::Click { .. }))
                            && self.field_reads < 6
                        {
                            let Step::Type { text, .. } = step else {
                                return;
                            };
                            self.actions.push_front(Type { text });
                            return self.look_again();
                        }
                        // The click gets the same review as any other click,
                        // and the text a new look at the focused field.
                        if self.needs_input
                            && out.judge
                            && !matches!(self.last_change, Some(Step::Click { .. }))
                        {
                            let Step::Type { text, .. } = step else {
                                return;
                            };
                            let c = self.controls.as_ref();
                            let fields = c.map(|c| c.page_fields(p.frame)).unwrap_or_default();
                            if let ([number], Some(false)) =
                                (fields.as_slice(), c.map(|c| c.partial()))
                            {
                                self.actions.push_front(Type { text });
                                self.actions.push_front(Click {
                                    target: "control".into(),
                                    number: Some(*number),
                                });
                                continue;
                            }
                            // The page can have finished loading meanwhile.
                            if let Some(fresh) = self.newer.take_if(|now| now.place == p.place) {
                                self.match_controls(fresh.frame);
                                self.focus(&fresh);
                                self.words = Words::default();
                                self.second_read = None;
                                self.picture = Some(fresh);
                                self.actions.push_front(Type { text });
                                continue;
                            }
                            // A browser lists the fields of a new page a
                            // little after it has drawn them.
                            if matches!(p.place, Place::Hidden { .. })
                                && fields.is_empty()
                                && self.field_reads < if self.controls.is_some() { 6 } else { 3 }
                            {
                                self.actions.push_front(Type { text });
                                return self.look_again();
                            }
                        }
                        if self.needs_input && !self.tried_alternative {
                            self.tried_alternative = true;
                            self.actions.clear();
                            self.observe("No text field has the focus. Click the field for this text first, then type.");
                            return self.consider(out, None);
                        }
                        return self.fail(out, "I need a text field that is safe to use.");
                    }
                    if matches!(step, Step::Move { .. }) {
                        return self.act(out, step);
                    }
                    // Only a search can carry input across pictures. Each
                    // step gets a new focus check and a separate review.
                    let chain = match (&step, self.actions.front()) {
                        (Step::Click { .. }, Some(Type { text })) => {
                            judge::from_request(text, words)
                        }
                        (Step::Type { text, .. }, Some(Press { key })) => {
                            key.eq_ignore_ascii_case("enter") && judge::from_request(text, words)
                        }
                        _ => false,
                    };
                    if !out.judge || !chain {
                        self.actions.clear()
                    }
                    if self.checking {
                        return self.fail(out, "I couldn't verify the result.");
                    }
                    if self.last_change.as_ref() == Some(&step)
                        && !matches!(step, Step::Scroll { .. })
                    {
                        self.checking = true;
                        self.observe("Core already performed this action. Do not repeat it. Read the result in this picture or ask for help.");
                        return self.consider(out, None);
                    }
                    if out.judge {
                        if matches!(step, Step::Scroll { .. } | Step::Focus { .. }) {
                            return self.act(out, step);
                        }
                        if self.secret(p, &step) {
                            return self
                                .fail(out, "I can't use a password, payment or code field.");
                        }
                        let area = match &step {
                            Step::Click { at, .. } => self
                                .controls
                                .as_ref()
                                .and_then(|c| {
                                    c.warnings(p.frame, Some(*at))
                                        .filter(|n| !n.name.is_empty())
                                        .min_by(|a, b| {
                                            (a.area.w * a.area.h).total_cmp(&(b.area.w * b.area.h))
                                        })
                                        .map(|n| n.area)
                                })
                                .or_else(|| p.control_at(*at))
                                .or_else(|| {
                                    // A field has no name. Its place is known.
                                    let c = self.controls.as_ref()?;
                                    c.warnings(p.frame, Some(*at))
                                        .find(|n| n.role == live_tree::Role::Field)
                                        .map(|n| n.area)
                                })
                                .or_else(|| locate(&hint, None)),
                            // Often only the text cursor is known. Check the
                            // whole field around it, not a strip of a letter.
                            Step::Type { .. } | Step::Press { .. } => self.editor.map(|a| {
                                p.control_at(center(a))
                                    .filter(|b| {
                                        b.x <= a.x
                                            && b.y <= a.y
                                            && b.x + b.w >= a.x + a.w
                                            && b.y + b.h >= a.y + a.h
                                    })
                                    .filter(|b| b.w <= 860. && b.h <= 160.)
                                    .unwrap_or(a)
                            }),
                            Step::OpenLink { .. } => Some(Area {
                                x: 0.,
                                y: 0.,
                                w: (p.width as f32).min(860.),
                                h: (p.height as f32).min(88.),
                            }),
                            _ => None,
                        };
                        if matches!(step, Step::Type { .. } | Step::Press { .. })
                            && !p.windows.is_empty()
                            && !p.windows.iter().any(|w| {
                                w.focused
                                    && area.is_some_and(|a| {
                                        let point = center(a);
                                        point.x >= w.area.x
                                            && point.x < w.area.x + w.area.w
                                            && point.y >= w.area.y
                                            && point.y < w.area.y + w.area.h
                                    })
                            })
                        {
                            return self.fail(out, "The text field lost focus.");
                        }
                        if let Some(mut review) = area
                            .and_then(|a| Review::from_picture(p, a, step.clone(), &hint, words))
                        {
                            // Next to a chat "Go" sends. Only a field that
                            // passed as a search field makes it a search.
                            review.submits = self.awaiting_search()
                                && self.typed_freely
                                && area.zip(self.typed_in).is_some_and(|(button, caret)| {
                                    let field = p.control_at(center(caret)).unwrap_or(caret);
                                    let right = button.x - field.x - field.w;
                                    let below = button.y - field.y - field.h;
                                    (center(button).y - center(field).y).abs() < field.h / 2.
                                        && (-4. ..=48.).contains(&right)
                                        || (-4. ..=48.).contains(&below)
                                            && contains(
                                                Area {
                                                    y: button.y,
                                                    ..field
                                                },
                                                Point {
                                                    x: center(button).x,
                                                    y: button.y,
                                                },
                                            )
                                });
                            let frame = p.frame;
                            self.keep(out);
                            let id = out.id();
                            out.queue.push(Effect::Judge(
                                id,
                                Box::new(review.inspect(self.controls.as_ref(), frame)),
                            ));
                            self.pending = Some(Pending::Review(id, step));
                            return;
                        }
                        return self.ask(out, question(&step), Some(step));
                    }
                    return match consent::check(p, pointer, &step, words) {
                        consent::Decision::Allow => self.act(out, step),
                        consent::Decision::Ask(text) => self.ask(out, text, Some(step)),
                        consent::Decision::Refuse => {
                            self.fail(out, "I can't use a password field.")
                        }
                    };
                }
            }
        }
        self.consider(out, None)
    }

    /// The runner asks this before it looks for a cookie notice, because it has no
    /// plan from the model then. Looking and questions click nothing in a window
    /// of the user's own.
    pub(super) fn can_dismiss(&self, out: &Output) -> bool {
        let looks = out.look_only || self.read_only;
        if looks && !matches!(self.place, Place::Hidden { .. }) {
            return false;
        }
        self.record.words.back().is_some_and(|s| {
            !marking(s)
                && !host::normalized(s).split_whitespace().any(|w| {
                    matches!(
                        w,
                        "accept" | "allow" | "agree" | "never" | "don" | "not" | "keep"
                    )
                })
        })
    }

    pub(super) fn dismiss_cookies(&mut self, out: &mut Output, choice: text::Cookie) -> bool {
        let Some(p) = &self.picture else {
            return false;
        };
        if !out.judge
            || out.answers_only
            || self.cookie.is_some()
            || self.remaining == 0
            || self.preview.is_some()
            || !self.ink.is_empty()
            || self.newer.is_some()
            || self.last_frame != Some(p.frame)
            || !navigation::browser(p)
            || !self.can_dismiss(out)
        {
            return false;
        }
        let (area, hint) = match choice {
            text::Cookie::Reject(a) => (a, "reject all cookies"),
            text::Cookie::Manage(a) if !self.managed => (a, "manage cookies"),
            _ => {
                self.actions.clear();
                self.ask(
                    out,
                    "I can't find a way to reject these cookies. Can you close the notice?".into(),
                    None,
                );
                return true;
            }
        };
        if !p.boxes.contains(&area)
            && !self
                .controls
                .as_ref()
                .is_some_and(|c| c.nodes(p.frame).iter().any(|n| n.area == area))
        {
            return false;
        }
        let step = Step::Click {
            at: center(area),
            button: Button::Left,
        };
        let Some(mut check) = Review::from_picture(p, area, step.clone(), hint, "") else {
            return false;
        };
        check.notice = true;
        self.remaining -= 1;
        self.cookie = Some(area);
        self.managed = judge::manage(hint);
        self.actions.clear();
        let id = out.id();
        out.queue.push(Effect::Judge(
            id,
            Box::new(check.inspect(self.controls.as_ref(), p.frame)),
        ));
        self.pending = Some(Pending::Review(id, step));
        true
    }

    pub(super) fn reviewed(&mut self, out: &mut Output, step: Step, verdict: Verdict) {
        if !matches!(step, Step::Type { .. }) {
            self.editor = None;
        }
        match verdict {
            Verdict::Secret => self.fail(out, "I can't use a password, payment or code field."),
            Verdict::Unavailable => {
                let mut text = question(&step);
                if !out.warned {
                    out.warned = true;
                    text=format!("I couldn't check this control on your computer. I'll ask you instead. {text}");
                }
                self.ask(out, text, Some(step))
            }
            // Enter can send any form. A button says what it does, so look for
            // the search button first. Its click gets its own check.
            Verdict::Ask(_)
                if self.awaiting_search()
                    && !self.resubmitted
                    && matches!(&step, Step::Press { key } if key.eq_ignore_ascii_case("enter")) =>
            {
                self.resubmitted = true;
                self.observe("Enter is not clearly a search in this field. Click the search button of this page.");
                self.consider(out, None)
            }
            Verdict::Ask(text) => self.ask(out, text, Some(step)),
            Verdict::Editor(area) => {
                self.editor = Some(area);
                self.act(out, step)
            }
            Verdict::Around(area) => {
                self.read = Some(area);
                self.act(out, step)
            }
            Verdict::Allow => {
                self.known_field = matches!(step, Step::Type { .. });
                self.act(out, step)
            }
        }
    }

    /// The list of controls can arrive after the planner got its picture.
    fn plan_again(&mut self, out: &mut Output) {
        self.actions.clear();
        self.previous = None;
        if self.controls.is_none() {
            return self.look_again();
        }
        self.field_reads += 1;
        self.consider(out, None)
    }

    fn look_again(&mut self) {
        let wait = 100 << self.field_reads.min(2);
        self.field_reads += 1;
        self.look_at = Some(Instant::now() + Duration::from_millis(wait));
    }

    fn focus(&mut self, p: &Picture) {
        self.editor = self
            .controls
            .as_ref()
            .and_then(|c| c.editor(p.frame))
            .or_else(|| p.caret.filter(|_| p.focused_app().is_some()));
        if self.editor.is_some() {
            self.field_frame = Some(p.frame)
        }
    }

    /// A private desktop shows one flat colour until its browser has drawn.
    pub(super) fn opening(&self, p: &Picture) -> bool {
        matches!(p.place, Place::Hidden { .. })
            && (self.browser.is_none() || matches!(self.last_change, Some(Step::OpenApp { .. })))
            && p.boxes.is_empty()
            && p.unpainted()
    }
    pub(super) fn receive(&mut self, out: &mut Output, p: Picture) {
        self.look_at = None;
        if self.pending.is_none() && self.opening(&p) {
            self.picture = Some(p);
            return;
        }
        if !self.watching
            || self
                .picture
                .as_ref()
                .is_some_and(|old| old.frame == p.frame)
        {
            return;
        }
        // A read answers about the picture at the time of the question.
        // Freeze both the evidence and its frame id through the response.
        if self.read_only && matches!(self.pending, Some(Pending::Infer(_))) {
            if self.read_below(out) {
                self.newer = Some(p);
            }
            return;
        }
        if matches!(self.pending, Some(Pending::Infer(_)))
            && self.newer.is_none()
            && self.controls.is_none()
            && self.picture.as_ref().is_some_and(|old| old.same_layout(&p))
        {
            self.match_controls(p.frame);
            self.focus(&p);
            self.picture = Some(p);
            return;
        }
        if self.pending.is_some() {
            self.newer = Some(p);
            return;
        }
        let before = self.before_input.take();
        let page_changed = before.as_ref().map(|old| navigation::changed(old, &p));
        if matches!((&self.last_change,self.cookie),(Some(Step::Click{at,..}), Some(area)) if *at==center(area))
        {
            self.last_change = None;
            if page_changed != Some(true) {
                self.picture = Some(p);
                return self.fail(out, "The cookie notice still seems to be in the way.");
            }
            if self.managed {
                self.cookie = None;
            } else if self.record.words.back().is_some_and(|s| {
                matches!(
                    host::normalized(s).as_str(),
                    "reject the cookies on this site"
                        | "reject cookies"
                        | "reject all cookies"
                        | "dismiss the cookie banner"
                        | "close the cookie banner"
                )
            }) {
                return self.stop(out, TaskState::Done);
            }
        }
        self.match_controls(p.frame);
        let retry_name = matches!(
            self.actions.front(),
            Some(Action::Click { number: None, .. })
        ) && self.tried_alternative
            && self
                .picture
                .as_ref()
                .is_some_and(|old| old.same_windows(&p));
        let same_browser = matches!(p.windows.as_slice(), [w] if Some(w.window) == self.clicked_window)
            && navigation::browser(&p);
        let previous_field = self.editor;
        self.focus(&p);
        // Firefox can leave the cursor rectangle unset until the first key.
        // Even a complete scan can omit the field while Firefox updates its
        // controls. Look again for up to two seconds, without repeating the
        // click. The first looks come quickly, the page is usually ready.
        if self.field_reads < 6
            && same_browser
            && matches!(p.place, Place::Hidden { .. })
            && out.judge
            && !out.answers_only
            && !self.read_only
            && self.editor.is_none()
            && matches!(self.last_change, Some(Step::Click { .. }))
            && matches!(self.actions.front(), Some(Action::Type { .. }))
            && self
                .controls
                .as_ref()
                .is_none_or(|c| !c.nodes(p.frame).iter().any(|n| n.focused))
        {
            self.picture = Some(p);
            return self.look_again();
        }
        self.words = Words::default();
        self.second_read = None;
        self.picture = Some(p);
        self.shapes.clear();
        self.ink.clear();
        if let Some(text) = self.answer.take() {
            return self.note(out, text);
        }
        if self.preview == Some(Intent::Interact) {
            self.consider(out, None);
            return;
        }
        if self.preview == Some(Intent::Prepare) {
            return;
        }
        if let Some(intent) = self.preview.take() {
            if intent == Intent::Point {
                if let Some(w) = self
                    .picture
                    .as_ref()
                    .and_then(|p| p.windows.iter().find(|w| w.focused))
                {
                    return self.draw(out, Shape::Highlight { area: w.area }, true);
                }
            }
            return self.stop(out, TaskState::Done);
        }
        if !self.read_only && !out.answers_only {
            let line = self
                .record
                .words
                .back()
                .map(|w| host::normalized(w))
                .unwrap_or_default();
            let read = navigation::scroll_then_read(&line);
            if let Some(nav) = navigation::parse(&line)
                .or_else(|| read.then_some(navigation::Navigation::Scroll(5)))
            {
                if self.last_change.is_some() {
                    if page_changed != Some(true) {
                        return self.fail(out, "I couldn't see the page change.");
                    }
                    if read {
                        self.needs_input = false;
                        self.read_only = true;
                        return self.consider(out, None);
                    }
                    return self.stop(out, TaskState::Done);
                }
                let Some(step) = self.picture.as_ref().and_then(|p| nav.step(p)) else {
                    return self.fail(out, "Focus the browser first.");
                };
                return self.act(out, step);
            }
            // The click set the caret into what it hit, so that is a field.
            let entered = match (&self.last_change, &self.picture, self.editor) {
                (Some(Step::Click { at, .. }), Some(p), Some(caret)) => p
                    .control_at(*at)
                    .is_some_and(|b| contains(b, center(caret))),
                _ => false,
            };
            if entered
                && self.typed_in.is_none()
                && self.record.words.back().is_some_and(|s| host::search(s))
            {
                self.checking = false;
                self.needs_input = true;
            }
            if !self.actions.is_empty() {
                let ready = match (&self.last_change, self.actions.front(), self.editor) {
                    (_, Some(Action::Click { number: None, .. }), _) => retry_name,
                    // Still the first text of this page. It gets the same
                    // look for a field as before.
                    (None | Some(Step::OpenApp { .. }), Some(Action::Type { .. }), _) => {
                        self.field_reads > 0
                    }
                    (Some(Step::Click { at, .. }), Some(Action::Type { .. }), Some(field)) => {
                        (!matches!(self.place, Place::Hidden { .. }) || same_browser)
                            && (contains(field, *at)
                                || previous_field.is_some_and(|old| {
                                    contains(old, *at) && contains(old, center(field))
                                }))
                    }
                    (Some(Step::Type { .. }), Some(Action::Press { key }), Some(field)) => {
                        key.eq_ignore_ascii_case("enter")
                            && previous_field.is_some_and(|old| {
                                contains(field, center(old)) || contains(old, center(field))
                            })
                    }
                    _ => false,
                };
                if ready {
                    self.checking = false;
                    return self.next(out, &Numbered);
                }
                self.actions.clear();
                self.observe("Focus did not match the planned field. Check the picture before entering text.");
            }
            if self.checking {
                match page_changed {
                    Some(true) => {
                        self.checking = false;
                        self.observe("The browser changed. Check the result against the request before continuing.");
                    }
                    // The first picture can be older than the page's answer.
                    Some(false) if self.field_reads < 4 => {
                        self.before_input = before;
                        return self.look_again();
                    }
                    Some(false) if !self.tried_alternative => {
                        self.tried_alternative = true;
                        self.checking = false;
                        self.observe("The page did not change. Try one different safe route or explain what blocked you.");
                    }
                    Some(false) => {
                        return self.fail(out, "I couldn't see the page change after a second try.")
                    }
                    None => {}
                }
            }
        }
        if self.needs_input && !out.answers_only && self.last_change.is_none() {
            if let Some(text) = self
                .record
                .words
                .back()
                .and_then(|s| navigation::maybe_dictation(s))
            {
                if self.picture.as_ref().is_some_and(|p| {
                    p.caret.is_some()
                        && matches!(
                            p.focused_app(),
                            Some("org.gnome.gedit" | "gedit" | "org.gnome.TextEditor")
                        )
                }) {
                    let step = Step::Type {
                        text: text.to_owned(),
                        replace: false,
                    };
                    return self.ask(
                        out,
                        format!("Did you mean to dictate? {}", question(&step)),
                        Some(step),
                    );
                }
                return self.fail(out, "Did you want to dictate into a document?");
            }
            if let Some(text) = self.record.words.back().and_then(|s| dictation(s)) {
                let Some(p) = self.picture.as_ref() else {
                    return;
                };
                // A caret is proof for this frame alone. Only literal single-line
                // dictation in a document can skip a click and the planner.
                if self.doubtful {
                    let step = Step::Type {
                        text: text.to_owned(),
                        replace: false,
                    };
                    if self.editor.is_none() || self.secret(p, &step) {
                        return self.fail(out, "I couldn't verify the text field.");
                    }
                    return self.ask(
                        out,
                        format!("I'm unsure of the words. {}", question(&step)),
                        Some(step),
                    );
                }
                if p.caret.is_some()
                    && matches!(
                        p.focused_app(),
                        Some("org.gnome.gedit" | "gedit" | "org.gnome.TextEditor")
                    )
                    && !text.contains(['\n', '\r', '\t'])
                {
                    return self.act(
                        out,
                        Step::Type {
                            text: text.to_owned(),
                            replace: false,
                        },
                    );
                }
                if p.caret.is_none() && self.editor.is_none() {
                    return self.fail(out, "Put the text cursor where you want me to type.");
                }
            }
        }
        if self.needs_input && self.editor.is_some() && self.field_frame.is_some() {
            if let Some(text) = self.record.words.back().and_then(|s| dictation(s)) {
                // In a dictation the transcript is the text. Do not let a
                // planner add line breaks or rewrite the user's words.
                self.actions.push_back(Action::Type {
                    text: text.to_owned(),
                });
                return self.next(out, &Numbered);
            }
        }
        self.consider(out, None)
    }

    pub(super) fn outcome(&mut self, out: &mut Output, result: Outcome, pointer: &dyn Pointer) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        if Instant::now() >= self.until {
            return self.stop(out, TaskState::Failed);
        }
        match (&pending, result) {
            (_, Outcome::Paused) => return self.stop(out, TaskState::Paused),
            (Pending::Draw(_, true), Outcome::Stale)
                if self.read_only && matches!(self.shapes.last(), Some(Shape::Note { .. })) =>
            {
                self.answer = self.record.observations.back().map(|o| o.text.clone());
                self.picture = None;
                self.shapes.clear();
            }
            // The user already answered. Asking the same thing again would
            // only repeat the question, so say what happened and stop.
            (Pending::Sent(..), Outcome::Changed) => {
                return self.fail(out, "That changed before I could act, so I did nothing.");
            }
            (_, Outcome::Stale | Outcome::Changed) => {
                self.actions.clear();
                self.picture = None;
                // That click never happened. The text typed before it did. A
                // note that came too late changes neither.
                if matches!(pending, Pending::Sent(..)) {
                    self.last_change = self
                        .before_change
                        .take()
                        .filter(|step| matches!(step, Step::Type { .. }));
                }
                self.before_input = None;
                self.editor = None;
                self.observe("Picture changed. Check again.")
            }
            (Pending::Sent(_, summary), Outcome::Done) => {
                self.before_change = None;
                if matches!((&self.last_change,self.cookie),(Some(Step::Click{at,..}), Some(area)) if *at==center(area))
                {
                    self.picture = None;
                    self.observe(if self.managed {
                        "Opened the cookie settings. Find the reject choice."
                    } else {
                        "Verify the cookie notice closed and continue the original request."
                    });
                    if let Some(p) = self.newer.take() {
                        return self.receive(out, p);
                    }
                    return self.watch(out, 2);
                }
                if out.judge
                    && matches!(self.last_change, Some(Step::Click { .. }))
                    && self.editor.is_none()
                {
                    self.checking = true;
                }
                if let Some(Step::OpenLink { url }) = &self.last_change {
                    self.record.page = portable(url).then(|| url.clone());
                }
                if !matches!(
                    self.last_change,
                    Some(Step::OpenApp { .. } | Step::OpenLink { .. } | Step::Focus { .. })
                ) {
                    self.needs_input = self.needs_input
                        && matches!(self.last_change, Some(Step::Click { .. }))
                        && self.editor.is_some();
                    if !matches!(self.last_change, Some(Step::Click { .. }))
                        || self.editor.is_none()
                    {
                        self.restoring = false;
                    }
                }
                if matches!(self.last_change, Some(Step::Type { .. }))
                    && self
                        .record
                        .words
                        .back()
                        .and_then(|s| dictation(s).or_else(|| navigation::maybe_dictation(s)))
                        .is_some()
                {
                    self.observe("Typed the dictated text.");
                    return self.stop(out, TaskState::Done);
                }
                self.observe(&format!("Core performed {summary}. Check the result."));
                // Core may have asked the user first. A picture that came
                // before this message cannot show what the step did.
                self.newer = None;
                self.picture = None;
                return self.watch(out, 2);
            }
            (Pending::Draw(id, true), Outcome::Done) => {
                // A background search can finish between "the cheaper one"
                // and "circle the price". Only a visible answer can be "the price".
                if let Some(Shape::Note { text, .. }) = self.shapes.last() {
                    let answer = self.record.observations.back();
                    if answer.is_some_and(|o| o.source == Origin::Picture) {
                        self.record.shown = Some((*id, text.clone()));
                    }
                    if self.words.checked(text) {
                        if let Some(price) = text::single_price(text) {
                            self.record.shown_price = Some((*id, price));
                        }
                    }
                }
                if out.display_notes && !matches!(self.place, Place::Hidden { .. }) {
                    // Core removes the note with its grant. Retain the grant
                    // for reading, without keeping any pixels or acting on it.
                    self.picture = None;
                    self.newer = None;
                    let letters = match self.shapes.last() {
                        Some(Shape::Note { text, .. }) => text.chars().count() as u64,
                        _ => 0,
                    };
                    let shown = Duration::from_millis((1200 + 60 * letters).max(2400));
                    self.pending = Some(Pending::Showing(
                        self.until.min(Instant::now() + shown),
                        TaskState::Done,
                    ));
                    return;
                }
                return self.stop(out, TaskState::Done);
            }
            (Pending::Draw(_, false), Outcome::Done) => {}
            (Pending::Ask(_), Outcome::Approved) => {
                self.observe("The user agreed to the question. No action has run.")
            }
            // The user said no. Only a new request may begin this again.
            (_, Outcome::Declined) => {
                self.observe("The user declined.");
                return self.stop(out, TaskState::Stopped);
            }
            _ => {
                self.observe("Core refused the request.");
                return self.stop(out, TaskState::Failed);
            }
        }
        if let Some(p) = self.newer.take() {
            self.actions.clear();
            self.receive(out, p)
        } else if self.picture.is_some() {
            self.next(out, pointer)
        } else {
            self.watch(out, 2)
        }
    }
}
