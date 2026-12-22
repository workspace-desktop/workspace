//! One short-lived read of the focused app. Only Core supplies the peer.
//! If the relay refuses or times out the same picture still works.
use super::*;
use live_tree::{Role, Snapshot, Target};
use std::collections::HashMap;
use tokio::{
    sync::oneshot,
    task::{AbortHandle, JoinSet},
};

const ON_PAGE: &str = "Field on the page";

pub(super) struct Controls {
    frame: u64,
    window: u64,
    tree: Snapshot,
    task: TaskId,
}

impl Controls {
    pub fn nodes(&self, frame: u64) -> &[live_tree::Node] {
        self.tree.nodes(self.task, frame)
    }
    pub fn editor(&self, frame: u64) -> Option<Area> {
        self.tree.find(self.task, frame, Target::FocusedEditor)
    }
    pub fn warnings(
        &self,
        frame: u64,
        point: Option<Point>,
    ) -> impl Iterator<Item = &live_tree::Node> {
        self.tree.warnings(self.task, frame, point)
    }
    fn named(&self, frame: u64) -> impl Iterator<Item = (usize, &live_tree::Node)> {
        self.nodes(frame)
            .iter()
            .filter(|n| {
                !n.secret && (n.role == Role::Field || valid(&n.name, 120)) && n.role != Role::Text
            })
            .take(72)
            .enumerate()
    }
    /// The name of a control in the list. A field has none here, because apps
    /// put what is typed into it. Say at least whether it belongs to the page or
    /// to the browser.
    fn shown<'a>(&self, frame: u64, n: &'a live_tree::Node) -> &'a str {
        match n.role {
            Role::Field if n.page => ON_PAGE,
            Role::Field if self.nodes(frame).iter().any(|n| n.page) => "Address bar",
            _ => &n.name,
        }
    }
    pub fn list(&self, frame: u64) -> Vec<Value> {
        self.named(frame)
            .map(|(i, n)| json!([1001 + i, format!("{:?}", n.role), self.shown(frame, n)]))
            .collect()
    }
    /// The numbers of the text fields on the page.
    pub fn page_fields(&self, frame: u64) -> Vec<u16> {
        self.named(frame)
            .filter(|(_, n)| n.role == Role::Field && n.page && n.editable)
            .map(|(i, _)| 1001 + i as u16)
            .collect()
    }
    pub fn partial(&self) -> bool {
        self.tree.partial
    }
    pub fn locate(&self, frame: u64, name: &str, index: Option<u16>) -> Option<Area> {
        if let Some(i) = index.and_then(|n| n.checked_sub(1001)) {
            let node = self.named(frame).nth(i.into()).map(|(_, n)| n);
            if let Some(n) = node.filter(|n| {
                n.name.eq_ignore_ascii_case(name)
                    || name == "control"
                    || name == self.shown(frame, n)
                    || n.role == Role::Field && n.name.is_empty() && (name != ON_PAGE || n.page)
            }) {
                return Some(n.area);
            }
        }
        // The numbers move when the rest of a page loads.
        if name == ON_PAGE {
            let [field] = *self.page_fields(frame).as_slice() else {
                return None;
            };
            return self
                .named(frame)
                .nth((field - 1001).into())
                .map(|(_, n)| n.area);
        }
        for role in [
            Role::Field,
            Role::Button,
            Role::Link,
            Role::Check,
            Role::Item,
            Role::Heading,
        ] {
            if let Some(area) = self
                .tree
                .find(self.task, frame, Target::Named(name, Some(role)))
            {
                return Some(area);
            }
        }
        self.tree.find(self.task, frame, Target::Named(name, None))
    }
}

struct PendingRead {
    frame: u64,
    window: u64,
    picture: Option<Picture>,
    ink: Option<ToHelper>,
    grant: Option<oneshot::Sender<ControlGrant>>,
    current: Arc<std::sync::atomic::AtomicBool>,
    job: AbortHandle,
}
impl Drop for PendingRead {
    fn drop(&mut self) {
        self.current
            .store(false, std::sync::atomic::Ordering::Release);
        self.job.abort()
    }
}
#[derive(Default)]
pub(super) struct Reads {
    pending: HashMap<TaskId, PendingRead>,
    jobs: JoinSet<(TaskId, u64, Option<Snapshot>)>,
}

impl Reads {
    pub fn retain(&mut self, s: &Session) {
        self.pending.retain(|id, r| {
            s.tasks
                .iter()
                .any(|t| t.id() == *id && t.watching && t.incoming == Some(r.frame))
        });
    }

    pub fn start(
        &mut self,
        s: &mut Session,
        header: ToHelper,
        p: Picture,
        games: &mut fast::Games,
    ) {
        let ToHelper::Frame {
            task, frame, at_ns, ..
        } = header
        else {
            return;
        };
        let Some(t) = s.tasks.iter_mut().find(|t| t.accepts_frame(task, &p.place)) else {
            return;
        };
        if t.last_frame == Some(frame) || t.incoming == Some(frame) {
            return;
        }
        self.pending.remove(&task);
        t.incoming = None;
        let window = match p.windows.as_slice() {
            [w] if w.focused
                && !matches!(p.place, Place::Screen { .. })
                && !matches!(t.pending, Some(Pending::Showing(..) | Pending::Fast))
                && self.pending.len() < 4
                && t.last_read
                    .is_none_or(|i| i.elapsed() >= Duration::from_millis(10)) =>
            {
                w.window
            }
            _ => return games.frame(s, task, p, at_ns),
        };
        t.incoming = Some(frame);
        t.last_read = Some(Instant::now());
        let (tx, rx) = oneshot::channel::<ControlGrant>();
        let current = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let active = current.clone();
        let job = self.jobs.spawn(async move {
            let read = async {
                let g = rx.await.ok()?;
                // live-tree borrows jobs across awaits. Poll its non-Send
                // future on one worker, never on the speech or socket loop.
                tokio::task::spawn_blocking(move || {
                    let ToHelper::Frame { place, .. } = &header else {
                        return None;
                    };
                    let grant = live_tree::Grant {
                        task,
                        frame,
                        window,
                        place,
                        pid: g.pid,
                        socket: &g.socket,
                        peer: &g.peer,
                        size: g.size,
                        viewport: g.viewport,
                    };
                    tokio::runtime::Handle::current().block_on(live_tree::scan(
                        &grant,
                        &header,
                        || active.load(std::sync::atomic::Ordering::Acquire),
                    ))
                })
                .await
                .ok()
                .flatten()
            };
            (
                task,
                frame,
                tokio::time::timeout(Duration::from_millis(350), read)
                    .await
                    .ok()
                    .flatten(),
            )
        });
        self.pending.insert(
            task,
            PendingRead {
                current,
                frame,
                window,
                picture: Some(p),
                ink: None,
                grant: Some(tx),
                job,
            },
        );
        s.out.send(ToCore::ReadControls {
            task,
            frame,
            window,
        })
    }

    // Core can send a drawing immediately after the associated picture,
    // before the app has answered. Keep only the latest replacement.
    pub fn ink(&mut self, frame: u64, event: &ToHelper) -> bool {
        if let Some(read) = self.pending.values_mut().find(|r| r.frame == frame) {
            read.ink = Some(event.clone());
            return true;
        }
        false
    }

    pub fn reply(
        &mut self,
        s: &mut Session,
        task: TaskId,
        frame: u64,
        window: u64,
        grant: Option<ControlGrant>,
    ) {
        if let Some(r) = self
            .pending
            .get_mut(&task)
            .filter(|r| r.frame == frame && r.window == window)
        {
            if let Some(g) = grant {
                if let Some(tx) = r.grant.take() {
                    let _ = tx.send(g);
                }
            } else {
                self.finish(s, task, frame, None);
            }
        } else if grant.is_none() {
            if let Some(t) = s.tasks.iter_mut().find(|t| {
                t.id() == task
                    && t.controls
                        .as_ref()
                        .is_some_and(|c| c.frame == frame && c.window == window)
            }) {
                t.withdraw_controls(&mut s.out, frame);
            }
        }
    }

    pub fn finish(&mut self, s: &mut Session, task: TaskId, frame: u64, tree: Option<Snapshot>) {
        if self.pending.get(&task).is_none_or(|r| r.frame != frame) {
            return;
        }
        let Some(mut r) = self.pending.remove(&task) else {
            return;
        };
        let Some(t) = s
            .tasks
            .iter_mut()
            .find(|t| t.id() == task && t.watching && t.incoming == Some(frame))
        else {
            return;
        };
        t.incoming = None;
        // The controls of the picture in use stay until its step is done.
        t.fresh_controls = tree.map(|tree| Controls {
            task,
            frame,
            window: r.window,
            tree,
        });
        if let Some(p) = r.picture.take() {
            s.frame_for(task, p, false);
            if let Some(ink) = r.ink.take() {
                s.event(ink, &Numbered)
            }
        }
    }

    pub async fn advance(&mut self) -> Option<(TaskId, u64, Option<Snapshot>)> {
        if self.jobs.is_empty() {
            std::future::pending().await
        } else {
            self.jobs.join_next().await?.ok()
        }
    }
}

impl Task {
    /// Names only count on the picture they were read from.
    pub(super) fn match_controls(&mut self, frame: u64) {
        self.controls = [self.fresh_controls.take(), self.controls.take()]
            .into_iter()
            .flatten()
            .find(|c| c.frame == frame);
    }

    pub(super) fn withdraw_controls(&mut self, out: &mut Output, frame: u64) {
        self.controls = None;
        let Some(p) = self.picture.as_ref().filter(|p| p.frame == frame) else {
            return;
        };
        // Core takes the read back when an input starts. The place of that
        // input is still needed to recognize its result.
        if matches!(self.pending, Some(Pending::Sent(..))) {
            return;
        }
        // A modal can itself withdraw the app read. Drop the app evidence
        // but keep the exact proposal until Core returns the user's answer.
        self.editor = p.caret.filter(|_| p.focused_app().is_some());
        self.field_frame = self.editor.map(|_| frame);
        if matches!(self.pending, Some(Pending::Review(..))) {
            // Only the click in review is void. A search typed before it is
            // still in its field and needs its button.
            let typed = matches!(self.last_change, Some(Step::Type { .. }));
            let done = (self.last_change.take(), self.typed_in.take());
            let current = self.interrupt(out);
            if typed {
                (self.last_change, self.typed_in) = done;
            }
            self.resume(out, current);
        }
    }
}

#[cfg(test)]
impl Controls {
    pub fn of(task: TaskId, frame: u64, nodes: Vec<live_tree::Node>, partial: bool) -> Self {
        Self {
            frame,
            window: 1,
            tree: Snapshot::new(task, frame, nodes, partial),
            task,
        }
    }
}
