use super::*;
use crate::{layout, overlay::OverlayElement};
use smithay::backend::renderer::gles::GlesRenderer;

fn windows(core: &WorkspaceCore, picture: Option<&eyes::Picture>) -> Vec<(u64, draw::Rect)> {
    core.space
        .elements()
        .rev()
        .filter_map(|win| {
            if layout::is_covered(win) {
                return None;
            }
            let id = layout::window_state(win)?.id;
            if picture.is_some_and(|p| !p.windows.iter().any(|w| w.window == id)) {
                return None;
            }
            Some((id, core.space.element_geometry(win)?))
        })
        .collect()
}

impl eyes::Picture {
    fn drawing(&self) -> draw::Picture {
        draw::Picture {
            frame: self.frame,
            rect: self.bounds,
            width: self.size.0,
            height: self.size.1,
        }
    }
}

impl Session {
    pub(super) fn draw(
        &mut self,
        core: &mut WorkspaceCore,
        task: TaskId,
        frame: u64,
        shapes: &[Shape],
    ) -> Result<(), Outcome> {
        let p = self.picture(task, frame)?;
        if p.snapshot.is_none() {
            return Err(Outcome::NotAllowed);
        }
        if !p.current(core) {
            return Err(Outcome::Stale);
        }
        let windows = windows(core, Some(p));
        let pic = p.drawing();
        if !self.ui.replace(task, pic, shapes, &windows, Instant::now()) {
            return Err(Outcome::NotAllowed);
        }
        if !shapes.is_empty() {
            self.show_place(self.ui.drawn());
        }
        self.touch(task);
        core.queue_redraw();
        Ok(())
    }

    pub(super) fn point(&mut self, core: &mut WorkspaceCore, picture: &eyes::Picture, to: Point) {
        self.ui.point(
            picture.drawing(),
            to,
            &windows(core, Some(picture)),
            Instant::now(),
        );
        self.show_place(self.ui.pointed());
        core.queue_redraw();
    }

    pub(super) fn abandon(&mut self, core: &mut WorkspaceCore, task: TaskId) {
        self.ui.clear(task, Instant::now());
        if self.pin.as_ref().is_some_and(|(owner, _)| *owner == task) {
            self.pin = None;
            self.ui.ink = Default::default();
        }
        core.queue_redraw();
    }

    pub(super) fn status(&mut self, core: &mut WorkspaceCore, mut status: Status) {
        for t in &mut status.tasks {
            if let Some(g) = self.grants.get(&t.task) {
                t.place = Some(g.place.clone());
                if g.done {
                    t.state = TaskState::Done;
                } else if g.paused {
                    t.state = TaskState::Paused;
                }
            }
        }
        if let Some(words) = core.voice.hears() {
            // In a conversation the planner gets a sentence when it is over.
            status.heard = words.into();
            status.read = status.heard.len();
        }
        for pill in self.pills.values_mut() {
            pill.status(status.clone());
        }
        self.status = Some(status);
        core.queue_redraw();
    }

    pub(super) fn show(&mut self, core: &mut WorkspaceCore, task: TaskId) {
        let Some(g) = self.grants.get(&task) else {
            return;
        };
        self.can_show = false;
        match &g.place {
            Place::Hidden { run } => {
                let _ = core.agent_open(run, "");
            }
            Place::Window { window } if core.live_source(&g.place).is_some() => {
                if let Ok(id) = (*window).try_into() {
                    core.focus_window_by_id(id);
                }
            }
            _ => {}
        }
    }
}

impl WorkspaceCore {
    pub(crate) fn live_watch_closed(&mut self, run: &str) {
        let task = self.live.session.as_ref().and_then(|s| {
            s.grants.iter().find_map(|(&id, g)| {
                (g.done && matches!(&g.place,Place::Hidden{run:r} if r==run)).then_some(id)
            })
        });
        if let Some(id) = task {
            self.live_control(id, Control::Stop);
        }
    }

    /// Show the words that the user is saying in a conversation.
    pub(crate) fn live_hears(&mut self) {
        if let Some(mut s) = self.live.session.take() {
            let status = s.status.take().unwrap_or_else(|| Status {
                heard: String::new(),
                read: 0,
                tasks: vec![],
            });
            s.status(self, status);
            self.live.session = Some(s);
        }
    }

    pub(crate) fn live_memory_notice(&self) -> bool {
        self.live
            .session
            .as_ref()
            .is_some_and(|s| s.memory_until.is_some())
    }

    pub(crate) fn live_viewer(&self) -> bool {
        self.viewed_run().is_some_and(|id| {
            self.live.session.as_ref().is_some_and(|s| {
                s.grants
                    .values()
                    .any(|g| matches!(&g.place,Place::Hidden{run} if run==id))
            })
        })
    }

    pub(super) fn live_visible(&self) -> bool {
        self.live_unobstructed() && self.agent_watch.is_none()
    }

    pub(super) fn live_unobstructed(&self) -> bool {
        !self.locked()
            && self.modal.is_none()
            && self.pending_modal.is_none()
            && self.modal_ns.is_none()
            && self.prompt_child.is_none()
            && self.dying_prompts.is_empty()
            && self.pending_confirm.is_none()
            && !self.intro.covers()
            && !self.magic.sheet_open()
    }

    pub(crate) fn live_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
    ) -> (Vec<OverlayElement>, bool) {
        self.live_publish_looking();
        let mut out = vec![];
        let viewer = (self.voice.held() || self.live_memory_notice()) && self.live_viewer();
        if !self.live.connected()
            || !self.live_unobstructed()
            || self.agent_watch.is_some() && !viewer
        {
            if let Some(s) = &mut self.live.session {
                s.drop_face();
            }
            return (out, false);
        }
        let Some(rect) = self.space.output_geometry(output) else {
            return (out, false);
        };
        let all = windows(self, None);
        // The label of a conversation carries the task state. Keep it current.
        self.stay_label_follows_task();
        let quiet = self.voice_label_shown();
        let stay = quiet && self.voice.staying();
        let work = self.work_area_for(&output.name()).rect;
        let company = self.live_company();
        let leaves = self.live_leaves();
        let answer = self.pill_answer();
        let answer = answer.map(|(text, words)| (text.to_owned(), words));
        let Some(s) = self.live.session.as_mut() else {
            return (out, false);
        };
        let answer = answer.filter(|_| s.memory_until.is_none());
        let sharing = s.grants.values().any(|g| !g.paused);
        // Keep separate layout and hit rectangles for outputs with different scales.
        s.pills
            .retain(|o, _| self.space.output_geometry(o).is_some());
        let pill = s.pills.entry(output.clone()).or_insert_with(|| {
            let mut pill = pill::Pill::default();
            if let Some(status) = &s.status {
                pill.status(status.clone());
            }
            pill
        });
        pill.face = !pill.flat && crate::assistant::Options::read().show;
        pill.result(if s.memory_until.is_some() {
            Some("Hidden app ran out of memory")
        } else if s.preview {
            Some("Waiting for the tab preview to close")
        } else {
            answer.as_ref().map(|(text, _)| text.as_str())
        });
        let view = draw::View {
            output: rect,
            work,
            scale: output.current_scale().fractional_scale(),
            dark: self.overview.dark,
            accent: crate::accent::rgb(),
            reduced: self.reduced_animations,
            windows: &all,
            primary: true,
            listening: (self.voice.held() || self.voice.hearing()) && !quiet,
            quiet: quiet || leaves,
            stay: stay || leaves,
            sharing,
            company,
            words: answer.map(|(_, words)| words),
        };
        std::mem::swap(pill, &mut s.ui.pill);
        let more = if viewer {
            s.ui.pill
                .elements(&mut s.ui.painter, renderer, &view, Instant::now(), &mut out)
        } else {
            s.ui.elements(renderer, view, Instant::now(), &mut out)
        };
        let recording = s.ui.pill.recording;
        std::mem::swap(pill, &mut s.ui.pill);
        if more {
            self.queue_redraw_output(output);
        }
        if self.voice.staying() {
            // The label has the W, and one of them is enough.
            if let Some(s) = &mut self.live.session {
                s.fold_faces();
            }
        } else {
            self.live_faces(renderer, output, viewer, leaves, &mut out);
        }
        (out, recording)
    }

    pub(crate) fn live_button(&mut self, device: &str, pressed: bool) -> bool {
        if !pressed && self.live.swallowed.as_deref() == Some(device) {
            self.live.swallowed = None;
            if self.release_face() {
                return true;
            }
            if let Some(s) = &mut self.live.session {
                s.drawing = false;
                s.ui.ink.end();
            }
            return true;
        }
        if !pressed
            || !(self.live_visible()
                || self.voice.held() && self.live_viewer() && self.live_unobstructed())
        {
            return false;
        }
        let Some(pos) = self.seat.get_pointer().map(|p| p.current_location()) else {
            return false;
        };
        let Some(mut s) = self.live.session.take() else {
            return false;
        };
        if self.agent_watch.is_none() && s.press_face(pos) {
            self.live.session = Some(s);
            self.live.swallowed = Some(device.to_owned());
            self.queue_redraw();
            return true;
        }
        let action = s.pills.iter_mut().find_map(|(o, pill)| {
            self.space
                .output_geometry(o)?
                .to_f64()
                .contains(pos)
                .then(|| pill.hit(pos))
                .flatten()
        });
        if self.agent_watch.is_some() {
            self.live.session = Some(s);
            if matches!(action, Some(pill::Action::Stop)) {
                self.live.swallowed = Some(device.to_owned());
                self.stop_live();
                return true;
            }
            return false;
        }
        let mut used = action.is_some();
        if let Some(pill::Action::Show(task)) = action {
            s.show(self, task);
        }
        if !used && self.voice.held() {
            if s.pin.is_none() {
                s.pin = s
                    .grants
                    .iter()
                    .filter_map(|(&task, g)| {
                        let p = g.pictures.back()?;
                        (p.bounds.to_f64().contains(pos) && p.current(self)).then_some((task, p))
                    })
                    .max_by_key(|(_, p)| p.frame)
                    .map(|(task, p)| (task, p.clone()));
            }
            if let Some((_, p)) = &s.pin {
                s.ui.ink.start(p.drawing(), pos);
                s.drawing = true;
                s.release(self);
                used = true;
            }
        }
        self.live.session = Some(s);
        if used {
            self.live.swallowed = Some(device.to_owned());
            match action {
                Some(pill::Action::Stop) => self.stop_live(),
                Some(pill::Action::StopTask(id)) => self.live_control(id, Control::Stop),
                Some(pill::Action::Pause(id)) => self.live_control(id, Control::Pause),
                Some(pill::Action::Resume(id)) => self.live_control(id, Control::Resume),
                _ => {}
            }
        }
        self.queue_redraw();
        used
    }

    pub(crate) fn live_motion(&mut self, pos: draw::Pos) -> bool {
        let Some(s) = self.live.session.as_mut() else {
            return false;
        };
        if s.drag_face(pos) {
            self.queue_redraw();
            return true;
        }
        if !s.drawing {
            return false;
        }
        s.ui.ink.motion(pos);
        self.queue_redraw();
        true
    }

    pub(crate) fn finish_live_ink(&mut self) {
        if let Some(s) = self.live.session.as_mut() {
            s.drawing = false;
            if let Some(ToHelper::Ink { frame, strokes }) = s.ui.ink.take() {
                self.live_ink(frame, strokes);
            }
        }
        if let Some(s) = &mut self.live.session {
            if let Some((task, _)) = s.pin.take() {
                if let Some(g) = s.grants.get_mut(&task) {
                    g.dirty = !g.paused;
                }
            }
        }
        self.queue_redraw();
    }

    /// The user deleted the whole memory, so the tasks go as well, also those
    /// of a voice process that is gone.
    pub(crate) fn live_forget(&mut self) {
        self.live.kept = None;
        if let Some(s) = &self.live.session {
            let _ = s.send(ToHelper::Forget {});
        }
    }

    pub(crate) fn live_remembers(&self) -> bool {
        self.live.connected() || self.live.kept.is_some()
    }
}
