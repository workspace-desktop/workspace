//! Fast tasks use the same grant, step budget and cancellation path as plans.
//! A model answer can choose a situation. Only a new frame can propose input.
use super::*;
use crate::audio::now_ns;
use live_reflex::{pilot::Pilot, Frame};
use std::collections::HashMap;

// Keep the planner's example consistent with the spoken request. Never let a
// copied example turn a walk into a request to break blocks.
fn goal(t: &Task) -> Option<&'static str> {
    for line in t.record.words.iter().rev() {
        let line = line.trim_end_matches(['.', '!']).to_ascii_lowercase();
        let line = line.strip_prefix("please ").unwrap_or(&line);
        if matches!(line, "resume" | "continue") {
            continue;
        }
        let mut words = line.split_whitespace();
        let verb = words.next()?;
        if words
            .clone()
            .any(|w| matches!(w, "not" | "never" | "don't" | "without" | "avoid" | "stop"))
        {
            return None;
        }
        return match verb {
            "walk" | "run" | "move" | "travel" => Some("travel"),
            "get" | "bring" | "gather" | "collect" | "chop" | "harvest" | "cut"
                if words.any(|w| matches!(w, "wood" | "logs" | "tree" | "trees" | "log")) =>
            {
                Some("wood")
            }
            _ => None,
        };
    }
    None
}

pub(super) fn guide(t: &Task) -> String {
    let Some(mode) = goal(t) else {
        return "Ask what to do. I can walk forward or get wood in Luanti.".into();
    };
    r#"The focused game is Luanti. Write a single fast action for the spoken request. Use the MODE plan. Follow it with eight short visual questions, one per situation, ending in question marks. Use this format and order. Adapt the questions to the goal.
{"actions":[{"action":"fast","text":"MODE|Are flames covering the view with water in slot one?|Is lava blocking the way?|Am I falling?|Am I swimming?|Is a monster close?|Is this a dark cave?|Is a tree trunk visible?|Is the path clear?"}]}"#.replace("MODE",mode)
}

pub(super) fn game(p: &Picture) -> Option<&WindowInfo> {
    let w = p.windows.iter().find(|w| w.focused)?;
    (matches!(
        w.app.as_str(),
        "luanti" | "Luanti" | "org.luanti.luanti" | "net.minetest.minetest"
    ) && picture::inside(w.area, p.width, p.height)
        && w.area.w >= 240.
        && w.area.h >= 135.)
        .then_some(w)
}

pub(super) fn portable(t: &Task, result: &Result<String, Failure>) -> bool {
    let Some(w) = t.picture.as_ref().and_then(game) else {
        return false;
    };
    !t.read_only
        && t.preview.is_none()
        && t.newer
            .as_ref()
            .and_then(game)
            .is_some_and(|new| new.window == w.window && new.app == w.app)
        && result
            .as_ref()
            .ok()
            .and_then(|s| serde_json::from_str::<Plan>(s).ok())
            .is_some_and(|plan| {
                matches!(
                    plan.actions.as_slice(),
                    [Action::Fast { .. } | Action::Ask { .. }]
                )
            })
}

fn crop(p: &Picture, area: Area, at_ns: u64) -> Option<Frame> {
    let (x, y, w, h) = (
        area.x as usize,
        area.y as usize,
        area.w as usize,
        area.h as usize,
    );
    let mut bytes = Vec::with_capacity(w * h * 4);
    for row in y..y + h {
        let i = 4 * (row * p.width as usize + x);
        bytes.extend_from_slice(p.bgra.get(i..i + w * 4)?)
    }
    Frame::new(p.frame, at_ns, w as u32, h as u32, bytes.into()).ok()
}

struct Run {
    pilot: Pilot,
    original: u64,
    pending: Option<u64>,
    last: Option<(Step, u64)>,
}

#[derive(Default)]
pub(super) struct Games {
    local: bool,
    runs: HashMap<TaskId, Run>,
}

impl Games {
    pub fn configure(
        &mut self,
        config: &voice_protocol::VoiceConfig,
        running: Option<&mut Runner>,
    ) {
        let allowed = config.enabled
            && matches!(config.source, voice_protocol::Source::Local)
            && config.base_url == "http://127.0.0.1:11434/v1"
            && config.format != voice_protocol::Format::Text;
        // A running connection retains its original planner.
        self.local = allowed && (running.is_none() || self.local);
        if let Some(r) = running.filter(|_| !self.local) {
            for t in &mut r.session.tasks {
                if self.runs.remove(&t.id()).is_some() {
                    t.stop(&mut r.session.out, TaskState::Paused);
                }
            }
        }
    }

    pub fn effect(&mut self, s: &mut Session, effect: Effect) {
        if let Effect::StopFast(task) = effect {
            self.runs.remove(&task);
            return;
        }
        let Effect::Fast {
            task,
            frame,
            rules,
            remaining,
            until,
            ..
        } = effect
        else {
            return;
        };
        let Some(t) = s
            .tasks
            .iter_mut()
            .find(|t| t.id() == task && matches!(t.pending, Some(Pending::Fast)))
        else {
            return;
        };
        if !self.local
            || goal(t).is_none_or(|mode| rules.split('|').next() != Some(mode))
            || !t.watching
            || t.read_only
            || t.preview.is_some()
            || remaining == 0
            || Instant::now() >= until
            || !t
                .picture
                .as_ref()
                .is_some_and(|p| p.frame == frame && game(p).is_some())
        {
            return s.fast_unavailable(task, frame);
        }
        let Ok(pilot) = Pilot::new(&rules) else {
            return t.fail(&mut s.out, "I couldn't read the game plan.");
        };
        self.runs.insert(
            task,
            Run {
                pilot,
                original: frame,
                pending: None,
                last: None,
            },
        );
        s.out.send(ToCore::Watch {
            task,
            place: t.place.clone(),
            per_second: 25,
            longest_edge: 800,
        });
    }

    pub fn outcome(&mut self, s: &mut Session, msg: &ToHelper) {
        let ToHelper::Outcome { id, result } = msg else {
            return;
        };
        let Some((&task, run)) = self.runs.iter_mut().find(|(_, r)| r.pending == Some(*id)) else {
            return;
        };
        run.pending = None;
        if *result == Outcome::Done {
            return;
        }
        run.last = None;
        if matches!(result, Outcome::Stale | Outcome::Changed) {
            return;
        }
        if let Some(t) = s.tasks.iter_mut().find(|t| t.id() == task) {
            t.stop(
                &mut s.out,
                if *result == Outcome::Paused {
                    TaskState::Paused
                } else {
                    TaskState::Failed
                },
            )
        }
    }

    pub fn frame(&mut self, s: &mut Session, task: TaskId, picture: Picture, at: u64) {
        let frame = picture.frame;
        let duplicate = self.runs.contains_key(&task)
            && s.tasks
                .iter()
                .any(|t| t.id() == task && t.last_frame == Some(frame));
        s.frame_for(task, picture, false);
        // A rejected picture cannot lend its timestamp to older pixels.
        if duplicate {
            return;
        }
        let Some(run) = self.runs.get_mut(&task) else {
            return;
        };
        let Some(t) = s
            .tasks
            .iter_mut()
            .find(|t| t.id() == task && t.watching && matches!(t.pending, Some(Pending::Fast)))
        else {
            return;
        };
        let Some(p) = t.newer.as_ref().filter(|p| p.frame == frame) else {
            return;
        };
        let Some(w) = game(p).filter(|w| {
            t.picture
                .as_ref()
                .and_then(game)
                .is_some_and(|old| old.window == w.window && old.app == w.app)
        }) else {
            return t.stop(&mut s.out, TaskState::Paused);
        };
        if t.remaining == 0 || Instant::now() >= t.until {
            return t.fail(&mut s.out, "The task reached its limit.");
        }
        if run.pending.is_some()
            || t.last_frame != Some(p.frame)
            || !(0..120_000_000).contains(&now_ns().wrapping_sub(at))
        {
            return;
        }
        let Some(f) = crop(p, w.area, at) else {
            return t.stop(&mut s.out, TaskState::Paused);
        };
        if !f.playing() {
            return t.stop(&mut s.out, TaskState::Paused);
        }
        let action = run.pilot.decide(&f, now_ns());
        if action.stopped || action.refresh {
            if action.stopped {
                t.observe("An item appeared in the first slot after chopping.");
                t.stop(&mut s.out, TaskState::Done)
            } else {
                t.watch(&mut s.out, 2);
                let pair = run.pilot.comparison(&f);
                let layout = if pair.is_some() {
                    "Left is the last known view. Right is the failed view."
                } else {
                    "Only the failed view is available."
                };
                let reason = format!("{} {layout} Try different questions.", run.pilot.tried());
                s.request_sheets(task, run.original, 0, &reason);
                if let Some(png) = pair {
                    if let Some(Pending::Infer(id)) = s
                        .tasks
                        .iter()
                        .find(|t| t.id() == task)
                        .and_then(|t| t.pending.as_ref())
                    {
                        if let Some(Effect::Infer(job)) = s
                            .out
                            .queue
                            .iter_mut()
                            .find(|e| matches!(e,Effect::Infer(job) if job.id==*id))
                        {
                            job.png = Some(png)
                        }
                    }
                }
            }
            return;
        }
        let Some(mut step @ Step::Hold { .. }) = action.step else {
            return;
        };
        let now = now_ns();
        let Step::Hold {
            keys,
            buttons,
            look,
            ms,
        } = &mut step
        else {
            return;
        };
        let idle = keys.is_empty() && buttons.is_empty() && look.is_none();
        if idle && run.last.as_ref().is_none_or(|(_, end)| *end <= now) {
            return;
        }
        *ms = (*ms).min(
            t.until
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(2000) as u16,
        );
        let end = if idle {
            now
        } else {
            now + u64::from(*ms) * 1_000_000
        };
        if look.is_none()
            && run
                .last
                .as_ref()
                .is_some_and(|(prev, end)| prev == &step && *end > now + 40_000_000)
        {
            return;
        }
        if now.wrapping_sub(at) >= 120_000_000 || !step.valid() {
            return;
        }
        let id = s.out.id();
        run.last = Some((step.clone(), end));
        run.pending = Some(id);
        t.remaining -= 1;
        s.out.send(ToCore::Act {
            words: None,
            id,
            task,
            frame: f.id,
            step,
            read: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn picture(frame: u64, window: u64) -> Picture {
        use rustix::fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags};
        let file = std::fs::File::from(
            memfd_create(
                c"game-frame",
                MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
            )
            .unwrap(),
        );
        file.set_len(320 * 180 * 4).unwrap();
        fcntl_add_seals(
            &file,
            SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW,
        )
        .unwrap();
        let msg = serde_json::from_value(json!({
            "kind":"frame", "frame":frame, "task":1, "at_ns":1,
            "place":{"kind":"screen","output":"test"}, "width":320,"height":180,
            "windows":[{"window":window,"app":"luanti","title":"","focused":true,
                "area":{"x":0,"y":0,"w":320,"h":180}}]
        }))
        .unwrap();
        Picture::read(msg, file, vec![]).unwrap()
    }
    #[test]
    fn fast_requires_enabled_local_tools() {
        use voice_protocol::{Format, VoiceConfig};
        let mut games = Games::default();
        let mut config = VoiceConfig {
            enabled: true,
            format: Format::Tools,
            base_url: "http://127.0.0.1:11434/v1".into(),
            ..VoiceConfig::default()
        };
        games.configure(&config, None);
        assert!(games.local);
        config.format = Format::Text;
        games.configure(&config, None);
        assert!(!games.local);
        config.format = Format::Tools;
        config.base_url = "http://127.0.0.1:9999/v1".into();
        games.configure(&config, None);
        assert!(!games.local);
    }

    #[test]
    fn only_a_game_plan_can_outlive_its_picture() {
        let mut session = Session::default();
        let t = session
            .add(
                Grant {
                    place: picture(1, 1).place,
                    max_steps: 5,
                    duration: Duration::from_secs(5),
                    blank_browser: None,
                },
                "play",
                VecDeque::new(),
            )
            .unwrap();
        t.record.words.push_back("Get me some wood.".into());
        assert_eq!(goal(t), Some("wood"));
        t.record
            .words
            .push_back("Walk forward in this game.".into());
        t.record.words.push_back("Resume.".into());
        assert_eq!(goal(t), Some("travel"));
        assert!(!guide(t).contains("wood|"));
        t.record.words.push_back("Don't walk forward.".into());
        assert_eq!(goal(t), None);
        t.picture = Some(picture(1, 1));
        t.newer = Some(picture(2, 1));
        let rules = Ok(r#"{"actions":[{"action":"fast","text":"wood"}]}"#.into());
        assert!(portable(t, &rules));
        assert!(!portable(
            t,
            &Ok(r#"{"actions":[{"action":"press","key":"w"}]}"#.into())
        ));
        t.newer = Some(picture(3, 2));
        assert!(!portable(t, &rules));
        t.newer = Some(picture(4, 1));
        t.read_only = true;
        assert!(!portable(t, &rules));
    }
}
