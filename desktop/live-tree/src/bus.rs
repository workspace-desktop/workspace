use super::*;
use futures_util::{stream, StreamExt};
use std::collections::HashSet;
use tokio::net::UnixStream;
use zbus::{
    zvariant::{OwnedObjectPath, OwnedValue, Type},
    Connection,
};

const ACCESS: &str = "org.a11y.atspi.Accessible";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const BUS: &str = "org.freedesktop.DBus";
const LIMIT: usize = 384;
const MAX_NODES: usize = 128;
const EDITABLE: u32 = 1 << 7;
const MULTILINE: u32 = 1 << 17;
const FOCUSED: u32 = 1 << 12;
const SHOWING: u32 = 1 << 25;
const VISIBLE: u32 = 1 << 30;
const DEAD: u32 = (1 << 6) | (1 << 27); // Defunct or stale.

struct Peer<'a> {
    connection: Connection,
    grant: &'a Grant<'a>,
    window: &'a WindowInfo,
}

type Rect = (i32, i32, i32, i32);
fn rect((x, y, w, h): Rect) -> Area {
    Area {
        x: x as f32,
        y: y as f32,
        w: w as f32,
        h: h as f32,
    }
}

impl Peer<'_> {
    async fn call<T: serde::de::DeserializeOwned + Type>(
        &self,
        path: &str,
        interface: &str,
        method: &str,
        body: &(impl serde::Serialize + Type),
    ) -> Option<T> {
        let id = self.grant.peer;
        let reply = self
            .connection
            .call_method(Some(id), path, Some(interface), method, body)
            .await
            .ok()?;
        if reply.header().sender()?.as_str() != id || reply.body().len() > 32768 {
            return None;
        }
        reply.body().deserialize().ok()
    }
    async fn children(&self, path: &str) -> Option<Vec<String>> {
        let refs: Vec<(String, OwnedObjectPath)> =
            self.call(path, ACCESS, "GetChildren", &()).await?;
        if refs.len() > LIMIT {
            return None;
        }
        refs.into_iter()
            .map(|(owner, path)| {
                ((owner.is_empty() || owner == self.grant.peer) && path.len() <= 256)
                    .then(|| path.to_string())
            })
            .collect()
    }
    async fn name(&self, path: &str) -> Option<String> {
        let v: OwnedValue = self
            .call(
                path,
                "org.freedesktop.DBus.Properties",
                "Get",
                &(ACCESS, "Name"),
            )
            .await?;
        let name = String::try_from(v).ok()?;
        (name.len() <= 512
            && !name.chars().any(|c| {
                c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            }))
        .then_some(name)
    }
    async fn bounds(&self, path: &str) -> Option<Area> {
        self.call(path, "org.a11y.atspi.Component", "GetExtents", &1u32)
            .await
            .map(rect)
    }
    async fn state(&self, path: &str) -> Option<u32> {
        let bits: Vec<u32> = self.call(path, ACCESS, "GetState", &()).await?;
        bits.first().copied()
    }
    async fn root(&self) -> Option<String> {
        let roots = self.children(ROOT).await?;
        if roots.len() > 8 {
            return None;
        }
        let expected = root_bounds(self.grant.size, self.grant.viewport);
        // Chromium also registers small auxiliary frames. Never read a
        // sibling title or subtree to disambiguate windows of equal size.
        let mut selected = None;
        for path in roots {
            if self.bounds(&path).await? == expected {
                if selected.is_some() {
                    return None;
                }
                selected = Some(path);
            }
        }
        let path = selected?;
        let (name, state) = tokio::join!(self.name(&path), self.state(&path));
        (name? == self.window.title && visible(state?)).then_some(path)
    }

    // A cookie panel or a sticky header can cover a visible web control.
    // Chromium sometimes reports the text child rather than its parent.
    async fn hit(&self, root: &str, path: &str, bounds: Area, allow_child: bool) -> bool {
        let point = (
            (bounds.x + bounds.w / 2.) as i32,
            (bounds.y + bounds.h / 2.) as i32,
            1u32,
        );
        let ask = || {
            self.call::<(String, OwnedObjectPath)>(
                root,
                "org.a11y.atspi.Component",
                "GetAccessibleAtPoint",
                &point,
            )
        };
        let mut found = ask().await;
        // Firefox finds nothing there until the first request has laid it out.
        for wait in [2, 4, 8] {
            if !found.as_ref().is_some_and(|f| f.1.ends_with("/null")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(wait)).await;
            found = ask().await;
        }
        let Some((owner, hit)) = found else {
            return false;
        };
        (owner.is_empty() || owner == self.grant.peer)
            && (hit.as_str() == path
                || allow_child
                    && self
                        .children(path)
                        .await
                        .is_some_and(|children| children.iter().any(|c| c == hit.as_str())))
    }

    async fn visit(&self, root: &str, job: &Job) -> Option<Batch> {
        let path = job.path.as_str();
        let (role, bits) = tokio::join!(
            self.call::<u32>(path, ACCESS, "GetRole", &()),
            self.state(path)
        );
        let (role, mut bits) = (role?, bits?);
        // Firefox populates the document lazily on the first geometry
        // request. Give it one retry within this scan's deadline.
        if role == 95 && bits & (VISIBLE | FOCUSED | DEAD) == VISIBLE | FOCUSED && !visible(bits) {
            self.bounds(path).await?;
            tokio::time::sleep(Duration::from_millis(3)).await;
            bits = self.state(path).await?;
        }
        let mut batch = Batch {
            children: vec![],
            nodes: vec![],
        };
        // GTK 3 hides the tab strip for a single document. Its selected
        // tab still owns the visible editor. Never emit the hidden tab.
        let selected_tab = role == 37 && bits & (VISIBLE | DEAD | (1 << 23)) == VISIBLE | (1 << 23);
        if (!visible(bits) && !selected_tab) || role == 60 {
            return Some(batch);
        }
        let editable = bits & EDITABLE != 0;
        let kind = classify(role, editable, bits & MULTILINE != 0);
        let mut clip = job.clip;
        let mut document = job.document;
        if matches!(role, 49 | 68 | 95) {
            let mut b = self.bounds(path).await?;
            if role == 95 {
                if b.w < 0. {
                    tokio::time::sleep(Duration::from_millis(3)).await;
                    b = self.bounds(path).await?;
                }
                document = Some(b);
            }
            clip = intersection(clip, b)?;
        }
        // Never descend into fields. A label can wrap a form control. Core's
        // relay keeps a frame in a page, and a page in that, closed.
        let framed = job.document.is_some() && matches!(role, 28 | 82 | 95);
        if !editable
            && !framed
            && (kind.is_none() || role == 29 || selected_tab || (document.is_some() && role == 32))
        {
            batch.children = self
                .children(path)
                .await?
                .into_iter()
                .map(|path| Job {
                    path,
                    clip,
                    document,
                })
                .collect();
        }
        // Firefox folds an input's current value into its wrapping label.
        // Keep the children, but never request an aggregate name.
        if !visible(bits) || !batch.children.is_empty() {
            return Some(batch);
        }
        let Some((kind, secret)) = kind else {
            return Some(batch);
        };
        let mut bounds = self.bounds(path).await?;
        // Firefox lays out a field only after the first request. A page under
        // load takes longer than one short wait.
        for wait in [2, 4, 8, 16, 32] {
            if document.is_none() || bounds.w >= 0. {
                break;
            }
            tokio::time::sleep(Duration::from_millis(wait)).await;
            bounds = self.bounds(path).await?;
        }
        if !contains(clip, bounds) {
            return Some(batch);
        }
        let Some(area) = self.grant.map(self.window, bounds) else {
            return Some(batch);
        };
        if document.is_some() && !self.hit(root, path, bounds, kind != Role::Field).await {
            return Some(batch);
        }
        let name = if kind == Role::Field {
            String::new()
        } else {
            let Some(name) = self
                .name(path)
                .await
                .filter(|n| !n.trim().is_empty() && n.len() <= 256)
            else {
                return Some(batch);
            };
            name
        };
        let origin = if kind == Role::Link {
            self.call::<String>(path, "org.a11y.atspi.Hyperlink", "GetURI", &0i32)
                .await
                .and_then(|uri| origin(&uri))
        } else {
            None
        };
        batch.nodes.push(Node {
            role: kind,
            name,
            area,
            focused: bits & FOCUSED != 0,
            editable,
            page: document.is_some(),
            secret,
            origin,
        });
        Some(batch)
    }
}

// Firefox reports the visible root at the xdg inset. A larger
// accessibility root includes the shadows and starts at the surface origin.
fn root_bounds((w, h): (i32, i32), viewport: Area) -> Area {
    if (viewport.w, viewport.h) == (w as f32, h as f32) {
        viewport
    } else {
        rect((0, 0, w, h))
    }
}

fn visible(bits: u32) -> bool {
    bits & (VISIBLE | SHOWING | DEAD) == VISIBLE | SHOWING
}

fn intersection(a: Area, b: Area) -> Option<Area> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (w, h) = (
        (a.x + a.w).min(b.x + b.w) - x,
        (a.y + a.h).min(b.y + b.h) - y,
    );
    (w > 0. && h > 0.).then_some(Area { x, y, w, h })
}

// AT-SPI role numbers are stable. Localized toolkit role names differ.
fn classify(role: u32, editable: bool, multiline: bool) -> Option<(Role, bool)> {
    if role == 40 || editable || matches!(role, 61 | 79) {
        return Some((Role::Field, role == 40 || (role == 61 && !multiline)));
    }
    Some((
        match role {
            // An entry of a menu does something, like a button.
            35 | 43 | 62 | 129 => Role::Button,
            7 | 8 | 44 | 45 | 130 => Role::Check,
            32 | 37 | 56 | 90 | 91 => Role::Item,
            29 | 116 => Role::Text,
            83 => Role::Heading,
            88 => Role::Link,
            _ => return None,
        },
        false,
    ))
}

fn origin(s: &str) -> Option<String> {
    if s.len() > 2048 || s.contains(['@', '\\']) {
        return None;
    }
    let uri = s.parse::<http::Uri>().ok()?;
    let scheme = uri.scheme_str()?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    Some(format!("{scheme}://{}", uri.authority()?))
}

struct Job {
    path: String,
    clip: Area,
    document: Option<Area>,
}
struct Batch {
    children: Vec<Job>,
    nodes: Vec<Node>,
}

pub(super) async fn walk(
    g: &Grant<'_>,
    win: &WindowInfo,
    result: &mut Snapshot,
    current: &impl Fn() -> bool,
) -> Option<bool> {
    let stream = UnixStream::connect(g.socket).await.ok()?;
    let connection = zbus::connection::Builder::unix_stream(stream)
        .build()
        .await
        .ok()?;
    let reply = connection
        .call_method(
            Some(BUS),
            "/org/freedesktop/DBus",
            Some(BUS),
            "GetConnectionUnixProcessID",
            &g.peer,
        )
        .await
        .ok()?;
    if reply.body().deserialize::<u32>().ok()? != g.pid || !current() {
        return None;
    }
    let peer = Peer {
        connection,
        grant: g,
        window: win,
    };
    let root = peer.root().await?;
    let mut seen = HashSet::from([root.clone()]);
    let mut level = vec![];
    for path in peer.children(&root).await? {
        if seen.len() >= LIMIT {
            return None;
        }
        if seen.insert(path.clone()) {
            level.push(Job {
                path,
                clip: g.viewport,
                document: None,
            })
        }
    }
    let mut complete = true;
    for _ in 0..40 {
        if level.is_empty() {
            return Some(complete);
        }
        if !current() {
            return None;
        }
        let jobs = std::mem::take(&mut level);
        let mut replies = stream::iter(&jobs)
            .map(|job| peer.visit(&root, job))
            .buffer_unordered(12);
        while let Some(batch) = replies.next().await {
            let Some(batch) = batch else {
                complete = false;
                continue;
            };
            for node in batch.nodes {
                if result.nodes.len() == MAX_NODES {
                    return Some(false);
                }
                result.nodes.push(node);
            }
            for child in batch.children {
                if seen.len() >= LIMIT {
                    complete = false;
                    break;
                }
                if seen.insert(child.path.clone()) {
                    level.push(child)
                }
            }
        }
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decorated_root_must_match_the_granted_origin() {
        let viewport = rect((26, 23, 1280, 972));
        assert_eq!(root_bounds((1280, 972), viewport), viewport);
        assert_eq!(
            root_bounds((1332, 1024), viewport),
            rect((0, 0, 1332, 1024))
        );
    }
    #[test]
    fn ambiguous_masked_entries_are_sensitive() {
        assert_eq!(classify(61, true, false), Some((Role::Field, true)));
        assert_eq!(classify(61, true, true), Some((Role::Field, false)));
        assert_eq!(classify(40, false, true), Some((Role::Field, true)));
    }
    #[test]
    fn only_origin_is_exposed() {
        assert_eq!(
            origin("https://example.org:8080/private?a=b#c").as_deref(),
            Some("https://example.org:8080")
        );
        for s in [
            "https://foo@example.org",
            "file:///tmp/test",
            "javascript:alert(1)",
            "https://example.org\\test",
        ] {
            assert!(origin(s).is_none());
        }
    }
    #[test]
    fn invisible_stale_and_scrolled_out_nodes_are_rejected() {
        assert!(!visible(VISIBLE));
        assert!(!visible(VISIBLE | SHOWING | (1 << 27)));
        assert!(!visible(VISIBLE | SHOWING | (1 << 6)));
        assert!(intersection(rect((10, 20, 90, 90)), rect((0, -10, 15, 20))).is_none());
    }
}
