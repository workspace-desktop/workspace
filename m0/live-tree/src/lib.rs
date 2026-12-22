//! One read on the helper's Tokio runtime. No desktop enumeration, events,
//! actions, editable values or cache. Labels and destinations are untrusted
//! observations. Keep them out of instructions and authorization decisions.
mod bus;
use std::path::Path;
use std::time::Duration;
use voice_protocol::live::{Area, Place, Point, TaskId, ToHelper, WindowInfo};

/// Supplied by trusted session code, never by a model or the target app.
/// Pin the live Wayland client and the unique name on this run's AT-SPI bus.
/// A title or app id alone does not identify a window.
pub struct Grant<'a> {
    pub task: TaskId,
    pub frame: u64,
    pub window: u64,
    pub place: &'a Place,
    pub pid: u32,
    pub socket: &'a Path,
    pub peer: &'a str,
    /// Expected AT-SPI window size in logical units.
    pub size: (i32, i32),
    /// The full, unclipped xdg window in AT-SPI coordinates. Some toolkits
    /// include shadows in their coordinates. Reject unknown insets upstream.
    pub viewport: Area,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Button,
    Link,
    Check,
    Field,
    Item,
    Heading,
    Text,
}

pub struct Node {
    pub role: Role,
    pub name: String,
    pub area: Area,
    pub focused: bool,
    pub editable: bool,
    /// Part of a web page, not of the browser around it.
    pub page: bool,
    /// Includes fields whose toolkit cannot distinguish a masked entry.
    pub secret: bool,
    /// Only the origin. Paths, user info, queries and fragments can hold secrets.
    pub origin: Option<String>,
}

pub enum Target<'a> {
    Named(&'a str, Option<Role>),
    FocusedEditor,
}

pub struct Snapshot {
    frame: u64,
    task: TaskId,
    nodes: Vec<Node>,
    pub partial: bool,
}

impl Snapshot {
    pub fn new(task: TaskId, frame: u64, nodes: Vec<Node>, partial: bool) -> Self {
        Self {
            frame,
            task,
            nodes,
            partial,
        }
    }

    pub fn nodes(&self, task: TaskId, frame: u64) -> &[Node] {
        if (self.task, self.frame) == (task, frame) {
            &self.nodes
        } else {
            &[]
        }
    }

    /// Returns a candidate rectangle only. Core still validates every action.
    pub fn find(&self, task: TaskId, frame: u64, target: Target<'_>) -> Option<Area> {
        let mut found = self.nodes(task, frame).iter().filter(|v| {
            !v.secret
                && match target {
                    Target::Named(name, role) => {
                        !name.is_empty()
                            && name.len() <= 256
                            && role.is_none_or(|r| r == v.role)
                            && (v.name.eq_ignore_ascii_case(name)
                                || (v.role == Role::Item
                                    && v.name
                                        .strip_suffix(". Folder")
                                        .is_some_and(|s| s.eq_ignore_ascii_case(name))))
                    }
                    Target::FocusedEditor => v.role == Role::Field && v.editable && v.focused,
                }
        });
        let first = found.next()?;
        // The list item and its link can describe the same rectangle.
        found.all(|n| n.area == first.area).then_some(first.area)
    }

    /// Check every overlapping label, including a secret field underneath a
    /// label. None or an innocuous name gives no evidence that input is safe.
    pub fn warnings(
        &self,
        task: TaskId,
        frame: u64,
        at: Option<Point>,
    ) -> impl Iterator<Item = &Node> {
        self.nodes(task, frame).iter().filter(move |n| match at {
            Some(p) => {
                p.x >= n.area.x
                    && p.y >= n.area.y
                    && p.x < n.area.x + n.area.w
                    && p.y < n.area.y + n.area.h
            }
            None => n.focused,
        })
    }
}

/// Call only for a granted frame. The cheap, synchronous predicate must
/// invalidate on takeover, revocation, movement, occlusion or a new commit
/// (including scroll). Drop this future on cancellation. If the caller cannot
/// attest freshness or bind a unique peer, use pixels instead.
pub async fn scan(
    grant: &Grant<'_>,
    message: &ToHelper,
    current: impl Fn() -> bool,
) -> Option<Snapshot> {
    let win = grant.validate(message)?;
    if !current() {
        return None;
    }
    let mut result = Snapshot {
        frame: grant.frame,
        task: grant.task,
        nodes: Vec::new(),
        partial: true,
    };
    let read = bus::walk(grant, win, &mut result, &current);
    if let Ok(done) = tokio::time::timeout(Duration::from_millis(45), read).await {
        result.partial = !done?;
    } else if result.nodes.is_empty() {
        return None;
    }
    if !current() {
        return None;
    }
    result.nodes.sort_by(|a, b| {
        a.area
            .y
            .total_cmp(&b.area.y)
            .then(a.area.x.total_cmp(&b.area.x))
    });
    Some(result)
}

fn contains(outer: Area, a: Area) -> bool {
    a.w > 0.
        && a.h > 0.
        && a.x >= outer.x
        && a.y >= outer.y
        && a.x + a.w <= outer.x + outer.w
        && a.y + a.h <= outer.y + outer.h
}
impl Grant<'_> {
    fn validate<'a>(&self, message: &'a ToHelper) -> Option<&'a WindowInfo> {
        let ToHelper::Frame {
            frame,
            task,
            place,
            width,
            height,
            windows,
            ..
        } = message
        else {
            return None;
        };
        let [w] = windows.as_slice() else { return None };
        let allowed = match place {
            Place::Window { window } => *window == self.window,
            Place::Hidden { run } => !run.is_empty(),
            Place::Screen { .. } => false,
        };
        let v = self.viewport;
        let (sx, sy) = (w.area.w / v.w, w.area.h / v.h);
        (allowed
            && self.place == place
            && w.focused
            && w.window == self.window
            && self.task == *task
            && self.frame == *frame
            && self.pid > 0
            && self.peer.starts_with(':')
            && self.socket.is_absolute()
            && zbus::names::UniqueName::try_from(self.peer).is_ok()
            && !w.title.is_empty()
            && w.title.len() <= 512
            && (1..=32768).contains(&self.size.0)
            && (1..=32768).contains(&self.size.1)
            && v.x.abs() <= 256.
            && v.y.abs() <= 256.
            && (1.0..=32768.).contains(&v.w)
            && (1.0..=32768.).contains(&v.h)
            && (sx - sy).abs() * v.w.min(v.h) <= 2.
            && contains(
                Area {
                    x: 0.,
                    y: 0.,
                    w: *width as f32,
                    h: *height as f32,
                },
                w.area,
            ))
        .then_some(w)
    }

    fn map(&self, w: &WindowInfo, a: Area) -> Option<Area> {
        let v = self.viewport;
        if !contains(v, a) {
            return None;
        }
        let (sx, sy) = (w.area.w / v.w, w.area.h / v.h);
        let area = Area {
            x: w.area.x + (a.x - v.x) * sx,
            y: w.area.y + (a.y - v.y) * sy,
            w: a.w * sx,
            h: a.h * sy,
        };
        (area.w >= 1. && area.h >= 1.).then_some(area)
    }
}

#[cfg(test)]
mod tests;
