//! One short-lived pair of local inference workers per active game.
//! Frames arrive from the host. A busy worker skips them all.
use crate::{
    model,
    play::{track, Palette, Play, Sight},
    Frame, Proposal, MS,
};
use std::{
    sync::mpsc::{self, Receiver, SyncSender},
    time::Duration,
};
use voice_protocol::live::{Point, Step};

struct Worker<T> {
    send: SyncSender<Frame>,
    replies: Receiver<(Frame, T)>,
    busy: bool,
}
impl<T: Send + 'static> Worker<T> {
    fn new(run: impl Fn(&Frame) -> T + Send + 'static) -> Result<Self, &'static str> {
        let (send, input) = mpsc::sync_channel(1);
        let (output, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("live-sight".into())
            .spawn(move || {
                while let Ok(f) = input.recv() {
                    let answer = run(&f);
                    if output.send((f, answer)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| "Cannot start sight worker")?;
        Ok(Self {
            send,
            replies,
            busy: false,
        })
    }
    fn poll(&mut self, f: &Frame, ask: bool) -> Option<(Frame, T)> {
        let result = self.replies.try_recv().ok();
        if result.is_some() {
            self.busy = false
        }
        if ask && !self.busy {
            self.busy = self.send.try_send(f.clone()).is_ok()
        }
        result
    }
}

impl Frame {
    fn small(&self) -> Self {
        let w = self.width.min(320);
        let h = (self.height * w / self.width).max(1);
        let mut bytes = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * self.height / h) * self.width + x * self.width / w) * 4;
                bytes.extend_from_slice(&self.bgra[i..i + 4]);
            }
        }
        Self {
            width: w,
            height: h,
            bgra: bytes.into(),
            ..self.clone()
        }
    }
    fn change(&self, other: &Self, top: usize, bottom: usize) -> u64 {
        if (self.width, self.height) != (other.width, other.height) {
            return 255;
        }
        let mut delta = 0;
        for y in top..bottom {
            for x in 0..80 {
                let i = 4 * ((self.height * y / 100) * self.width + self.width * x / 80);
                delta += self.bgra[i + 1].abs_diff(other.bgra[i + 1]) as u64;
            }
        }
        delta / ((bottom - top) * 80) as u64
    }
}

fn sample(f: &Frame, wood: bool) -> Option<(Point, Palette)> {
    let name = if wood {
        "nearest tree trunk at eye level"
    } else {
        "surface of a lava pool on the ground"
    };
    let point = model::point(f, name, Duration::from_secs(2)).ok()?;
    let x = (point.x * 1000. / f.width as f32) as u16;
    let y = (point.y * 1000. / f.height as f32) as u16;
    if !(100..800).contains(&y) || !(50..950).contains(&x) {
        return None;
    }
    let mut pixels = Vec::new();
    let w = f.width / 10;
    let h = f.height / 5;
    for row in point.y as usize - h / 2..point.y as usize - h / 2 + h {
        let start = 4 * (row * f.width + point.x as usize - w / 2);
        pixels.extend_from_slice(f.bgra.get(start..start + 4 * w)?);
    }
    let cut = Frame::new(f.id, f.at_ns, w as u32, h as u32, pixels.into()).ok()?;
    let q = if wood {
        "Is there tree bark or a tree trunk in the middle?"
    } else {
        "Is there glowing molten lava in the middle?"
    };
    if model::ask(model::Local::D1, &cut, &[q], Duration::from_secs(1))
        .ok()?
        .first()?
        < &0.65
    {
        return None;
    }
    let (a, b) = if wood { (12, 50) } else { (35, 12) };
    Some((point, Palette::learn(f, [x - a, y - b, x + a, y + b])?))
}

pub struct Pilot {
    plan: Play,
    paused: bool,
    eyes: Worker<Option<Vec<f32>>>,
    pointer: Worker<Option<(Point, Palette)>>,
    wood: bool,
    lava: Option<Palette>,
    next_point: u64,
    next_look: u64,
    confirmed: Option<Frame>,
    unknown: Option<u64>,
    previous: Option<Frame>,
    anchor: Option<Frame>,
    target: Option<Point>,
    trunk: Option<Palette>,
    near: bool,
    seen: u64,
    blocked: bool,
    moving: bool,
    digging: Option<u64>,
    pickup: Option<u64>,
    item_frames: u8,
}

impl Pilot {
    /// Each question has a fixed meaning. The planner cannot supply raw keys.
    pub fn new(rules: &str) -> Result<Self, &'static str> {
        let mut parts = rules.split('|').map(str::trim);
        let wood = match parts.next() {
            Some("wood") => true,
            Some("travel") => false,
            _ => return Err("Unknown goal"),
        };
        let mut sheet = serde_json::json!({});
        for (name, action) in [
            ("burning", "pour"),
            ("lava", "stop"),
            ("falling", "jump"),
            ("water", "swim"),
            ("monster", "flee"),
            ("cave", "search"),
            ("tree", "harvest"),
            ("walking", "advance"),
        ] {
            let question = parts
                .next()
                .filter(|s| s.ends_with('?'))
                .ok_or("Missing question")?;
            sheet[name] = serde_json::json!({"question":question,"action":action});
        }
        if parts.next().is_some() {
            return Err("Too many questions");
        }
        let plan = Play::parse(&sheet.to_string(), wood)?;
        let questions = plan.questions().map(str::to_owned);
        let eyes = Worker::new(move |f| {
            model::ask(
                model::Local::D1,
                &f.small(),
                &questions.each_ref().map(String::as_str),
                Duration::from_secs(2),
            )
            .ok()
        })?;
        let pointer = Worker::new(move |f| sample(f, wood))?;
        Ok(Self {
            plan,
            paused: false,
            eyes,
            pointer,
            wood,
            lava: None,
            next_point: 0,
            next_look: 0,
            confirmed: None,
            unknown: None,
            previous: None,
            anchor: None,
            target: None,
            trunk: None,
            near: false,
            seen: 0,
            blocked: false,
            moving: false,
            digging: None,
            pickup: None,
            item_frames: 0,
        })
    }

    /// One image keeps the planner's normal single-picture request format.
    pub fn comparison(&self, failed: &Frame) -> Option<Vec<u8>> {
        let old = self.confirmed.as_ref()?.small();
        let new = failed.small();
        if (old.width, old.height) != (new.width, new.height) {
            return None;
        }
        let mut rgb = Vec::with_capacity(old.width * old.height * 6);
        for (a, b) in old
            .bgra
            .chunks_exact(4 * old.width)
            .zip(new.bgra.chunks_exact(4 * new.width))
        {
            for px in a.chunks_exact(4).chain(b.chunks_exact(4)) {
                rgb.extend([px[2], px[1], px[0]])
            }
        }
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, (old.width * 2) as u32, old.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_compression(png::Compression::Fastest);
        encoder.write_header().ok()?.write_image_data(&rgb).ok()?;
        Some(png)
    }

    pub fn tried(&self) -> &'static str {
        if self.pickup.is_some() {
            "I chopped and stepped forward but saw no pickup."
        } else {
            "I looked a little to the right but still can't identify the scene."
        }
    }

    pub fn decide(&mut self, f: &Frame, now: u64) -> Proposal {
        // Respawn can restore the HUD. Only a fresh task may resume control.
        self.paused |= !f.playing();
        if self.paused || now.wrapping_sub(f.at_ns) >= 120 * MS {
            self.target = None;
            return Proposal {
                frame: f.id,
                age_ns: now.saturating_sub(f.at_ns),
                step: None,
                stopped: false,
                refresh: false,
            };
        }
        if let Some((source, Some(scores))) = self.eyes.poll(f, true) {
            let _ = self.plan.answer(source.at_ns, &scores);
            if self.plan.situation().is_some() && now.saturating_sub(source.at_ns) < 350 * MS {
                self.confirmed = Some(source);
                self.unknown = None;
            }
        }
        if let Some(prev) = &self.previous {
            if let Some(p) = self.target {
                self.target = track(prev, f, p, p).or_else(|| self.trunk.as_ref().map(|_| p));
            }
        }
        let ask = now >= self.next_point && !self.pointer.busy && !self.near && self.lava.is_none();
        if ask {
            self.next_point = now + if self.wood { 850 * MS } else { 2500 * MS }
        }
        if let Some((source, Some((point, palette)))) = self.pointer.poll(f, ask) {
            if now.saturating_sub(source.at_ns) < 1300 * MS
                && (!self.wood || source.change(f, 10, 75) < 25)
            {
                if !self.wood {
                    self.lava = Some(palette)
                } else if !self.near
                    && matches!(self.plan.situation(), Some("tree" | "walking"))
                    && palette
                        .trunk(&source, point.x)
                        .is_some_and(|(_, w)| w < 0.25)
                {
                    self.trunk = Some(palette);
                    self.target = Some(point);
                    self.seen = source.at_ns;
                }
            }
        }
        self.near = false;
        if let (Some(palette), Some(p)) = (&self.trunk, self.target) {
            if let Some((x, width)) = palette
                .trunk(f, p.x)
                .filter(|(_, w)| *w < 0.4 || self.digging.is_some())
            {
                self.near = width > 0.18;
                self.seen = f.at_ns;
                self.target = Some(Point {
                    x,
                    y: f.height as f32 / 2.,
                });
            } else {
                self.target = None;
            }
        }
        if now.saturating_sub(self.seen) > 650 * MS {
            self.target = None;
            self.trunk = None
        }
        let anchor = self.anchor.get_or_insert_with(|| f.clone());
        if now.saturating_sub(anchor.at_ns) > 250 * MS {
            self.blocked = self.moving && f.change(anchor, 10, 75) < 3;
            self.anchor = Some(f.clone());
        }
        let sight = Sight {
            blocked: self.blocked,
            target: self.target,
            in_reach: self.near,
            hazard: self.plan.situation() != Some("burning")
                && self
                    .lava
                    .as_ref()
                    .and_then(|p| p.coverage(f, [360, 510, 640, 730]))
                    .is_some_and(|c| c > 35),
        };
        let mut action = self.plan.decide(f, now, sight);
        if action.refresh {
            self.unknown = Some(now);
            action.refresh = false;
            action.step = Some(Step::Hold {
                keys: vec![],
                buttons: vec![],
                look: Some(Point { x: 24., y: 0. }),
                ms: 80,
            });
        } else if self
            .unknown
            .is_some_and(|t| now.saturating_sub(t) > 700 * MS)
        {
            action.refresh = true;
            action.step = None;
        }
        // Wait for the turn to show up in the game before correcting again.
        if self.wood && self.target.is_some() {
            if let Some(Step::Hold { look: Some(_), .. }) = &action.step {
                if now < self.next_look {
                    action.step = None
                } else {
                    self.next_look = now + 120 * MS;
                }
            }
        }
        self.previous = Some(f.clone());
        if let Some(Step::Hold { keys, buttons, .. }) = &action.step {
            self.moving = keys.iter().any(|k| k == "w" || k == "s");
            if buttons.contains(&voice_protocol::live::Button::Left) && !f.item() {
                self.digging.get_or_insert(now);
            }
        }
        if let Some(start) = self.digging {
            self.item_frames = if f.item() {
                self.item_frames.saturating_add(1)
            } else {
                0
            };
            if self.item_frames >= 3 {
                action.stopped = true;
                action.step = None;
            } else if now.saturating_sub(start) > 4200 * MS
                || (now.saturating_sub(start) > 1800 * MS && self.target.is_none())
            {
                // Try to collect the drop just beyond the broken block. Stop
                // after one short step even if the slot stays empty.
                let pick = *self.pickup.get_or_insert(now);
                if matches!(self.plan.situation(), Some("tree" | "walking"))
                    && !sight.hazard
                    && action
                        .step
                        .as_ref()
                        .is_some_and(|s| matches!(s,Step::Hold{ms,..} if *ms>1))
                {
                    action.step = Some(if now - pick < 550 * MS {
                        Step::Hold {
                            keys: vec!["w".into()],
                            buttons: vec![],
                            look: None,
                            ms: 90,
                        }
                    } else {
                        crate::hold()
                    });
                }
                if now - pick > 950 * MS {
                    action.refresh = true;
                    action.step = None
                }
            }
        }
        action
    }
}
