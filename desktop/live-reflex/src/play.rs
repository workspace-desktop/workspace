//! Prepare a set of visual questions before starting a game. The worker asks
//! them together. Between replies, replay short holds on fresh pictures and
//! correct the aim with tracked points. Never keep moving on old evidence.
pub use crate::aim::{aim, track, Aim};
pub use crate::sight::Palette;
use crate::{hold, label, Frame, Proposal, MS};
use serde::Deserialize;
use voice_protocol::live::{Button, Point, Step};

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
enum Action {
    Advance,
    Jump,
    Swim,
    Flee,
    Stop,
    Pour,
    Search,
    Harvest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    question: String,
    action: Action,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sheets {
    burning: Entry,
    lava: Entry,
    falling: Entry,
    water: Entry,
    monster: Entry,
    cave: Entry,
    tree: Entry,
    walking: Entry,
}

/// Only visual evidence goes into this structure. The task owner chooses
/// whether to harvest wood and checks the target before allowing interaction.
#[derive(Default, Clone, Copy)]
pub struct Sight {
    /// Centre of a tracked target in the current picture.
    pub target: Option<Point>,
    /// Little motion while walking.
    pub blocked: bool,
    /// An observed hazard has entered the path between model replies.
    pub hazard: bool,
    /// The tracked target now fills enough of the picture to reach.
    pub in_reach: bool,
}

pub struct Play {
    sheets: [Entry; 8],
    harvest: bool,
    observed: Option<u64>,
    last_frame: Option<u64>,
    active: Option<usize>,
    since: u64,
    asked: bool,
    retreat: Option<u64>,
    turns: u8,
}

impl Play {
    pub fn parse(json: &str, harvest: bool) -> Result<Self, &'static str> {
        if json.len() > 8192 {
            return Err("Game plan too large");
        }
        let s: Sheets = serde_json::from_str(json).map_err(|_| "Invalid game plan")?;
        let sheets = [
            s.burning, s.lava, s.falling, s.water, s.monster, s.cave, s.tree, s.walking,
        ];
        if sheets.iter().any(|e| !label(&e.question)) {
            return Err("Invalid question");
        }
        Ok(Self {
            sheets,
            harvest,
            observed: None,
            last_frame: None,
            active: None,
            since: 0,
            asked: false,
            retreat: None,
            turns: 0,
        })
    }

    pub fn questions(&self) -> [&str; 8] {
        self.sheets.each_ref().map(|e| e.question.as_str())
    }

    /// Use the original capture timestamp, even if a newer frame exists.
    pub fn answer(&mut self, at_ns: u64, scores: &[f32]) -> Result<(), &'static str> {
        if self.observed.is_some_and(|old| at_ns <= old) {
            return Err("Superseded answer");
        }
        if scores.len() != 8 || scores.iter().any(|p| !(0.0..=1.0).contains(p)) {
            self.observed = Some(at_ns);
            self.active = None;
            self.retreat = None;
            return Err("Invalid evidence");
        }
        // Urgent hazards take precedence over a clear path or a visible tree.
        let selected = [0, 4, 1, 2, 3, 5, 6, 7].into_iter().find(|&i| {
            let p = scores[i];
            let threshold = if self.active == Some(i) {
                0.48
            } else if i == 4 {
                0.62
            } else if i == 7 {
                0.55
            } else {
                0.75
            };
            p >= threshold
        });
        if selected != self.active {
            self.since = at_ns;
        }
        if selected.is_some() {
            self.asked = false
        }
        self.active = selected;
        self.observed = Some(at_ns);
        Ok(())
    }

    pub fn situation(&self) -> Option<&'static str> {
        self.active.map(|i| {
            [
                "burning", "lava", "falling", "water", "monster", "cave", "tree", "walking",
            ][i]
        })
    }

    /// Call on the input worker for each fresh picture. Check takeover and
    /// task expiry before dispatch. Replace the whole plan on refresh.
    pub fn decide(&mut self, frame: &Frame, now: u64, sight: Sight) -> Proposal {
        let age_ns = now.saturating_sub(frame.at_ns);
        let mut out = Proposal {
            frame: frame.id,
            age_ns,
            step: Some(hold()),
            refresh: false,
            stopped: false,
        };
        if frame.at_ns > now || self.last_frame.is_some_and(|t| t >= frame.at_ns) {
            return out;
        }
        self.last_frame = Some(frame.at_ns);
        if sight.hazard {
            return out;
        }
        let Some(stamp) = self.observed else {
            return out;
        };
        let remaining = 350u64.saturating_sub(now.saturating_sub(stamp).div_ceil(MS));
        if remaining == 0 || stamp > frame.at_ns || age_ns >= 120 * MS {
            return out;
        }
        // The monster can leave the view as we move. Back away in a
        // straight line, then turn until there is an open route ahead.
        if self.active == Some(4) && self.retreat.is_none() {
            self.retreat = Some(now);
            self.turns = 0;
        }
        if let Some(start) = self.retreat {
            let elapsed = now.saturating_sub(start) / MS;
            if elapsed > 6000
                || matches!(self.active, Some(0..=3))
                || (self.turns >= 5 && self.active == Some(7))
            {
                self.retreat = None;
            } else if elapsed < 2400 || self.turns < 9 {
                let back = elapsed < 2400;
                if !back {
                    self.turns += 1
                }
                out.step = Some(Step::Hold {
                    keys: if back { vec!["s".into()] } else { vec![] },
                    buttons: vec![],
                    look: (!back).then_some(Point { x: 80., y: 0. }),
                    ms: remaining.min(if back { 180 } else { 45 }) as u16,
                });
                return out;
            }
        }
        let close =
            self.harvest && sight.target.is_some() && (sight.in_reach || self.active == Some(7));
        let Some(i) = (if close && !matches!(self.active, Some(0..=4)) {
            Some(6)
        } else {
            self.active
        }) else {
            out.refresh = !self.asked;
            self.asked = true;
            return out;
        };
        let mut keys = vec![];
        let mut buttons = vec![];
        let mut look = None;
        let elapsed = now.saturating_sub(self.since) / MS;
        match self.sheets[i].action {
            Action::Stop => return out,
            Action::Pour => {
                keys.push("1".into());
                if elapsed < 350 {
                    look = Some(Point { x: 0., y: 100. });
                } else if elapsed < 550 {
                    buttons.push(Button::Right);
                }
            }
            Action::Harvest if self.harvest => {
                if let Some(target) = sight.target.and_then(|p| aim(frame, p)) {
                    look = target.look;
                    if !sight.in_reach && target.ahead {
                        keys.push("w".into());
                    }
                    if target.centered && sight.in_reach {
                        buttons.push(Button::Left);
                    }
                }
            }
            Action::Search => look = Some(Point { x: 9., y: 0. }),
            Action::Flee => {
                keys.push("s".into());
                if sight.blocked {
                    keys.push("space".into());
                }
            }
            action => {
                keys.push("w".into());
                if sight.blocked || matches!(action, Action::Swim | Action::Jump) {
                    keys.push("space".into());
                }
            }
        }
        out.step = Some(Step::Hold {
            keys,
            buttons,
            look,
            ms: remaining.min(100) as u16,
        });
        out
    }
}
