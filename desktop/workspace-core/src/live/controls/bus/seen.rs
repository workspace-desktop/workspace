//! What an app told the helper about its controls. A label can change while
//! the pixels stay the same, so Core asks the app again right before input.
use super::*;
use std::sync::Mutex;

type Rect = (i32, i32, i32, i32);
type Place = (i32, i32);

#[derive(Default, Clone)]
struct Told {
    role: Option<u32>,
    bits: Option<u32>,
    area: Option<Rect>,
    name: Option<String>,
    link: Option<String>,
}

#[derive(Default)]
struct App {
    socket: PathBuf,
    peer: String,
    pid: u32,
    root: String,
    viewport: Option<Area>,
    nodes: HashMap<String, Told>,
}

#[derive(Clone, Default)]
pub(crate) struct Seen(Arc<Mutex<App>>);

impl PartialEq for Seen {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub(super) const FOCUSED: u32 = 1 << 12;
pub(super) const MULTILINE: u32 = 1 << 17;
const CHECKED: u32 = 1 << 4;
const WATCHED: u32 = Node::VISIBLE
    | Node::SHOWING
    | Node::DEAD
    | Node::SELECTED
    | Node::EDITABLE
    | MULTILINE
    | CHECKED;

// The roles live-tree reports as something to press, pick or fill in.
pub(super) fn active(role: u32) -> bool {
    matches!(
        role,
        7 | 8 | 32 | 35 | 37 | 40 | 43 | 44 | 45 | 56 | 61 | 62 | 79 | 88 | 90 | 91 | 129 | 130
    )
}

impl Told {
    fn contains(&self, (x, y): Place) -> bool {
        let inside = |at: i32, start: i32, size: i32| {
            at >= start && i64::from(at) < i64::from(start) + i64::from(size)
        };
        self.area
            .is_some_and(|(l, t, w, h)| inside(x, l, w) && inside(y, t, h))
    }

    // A field never gives its name. Its role and state can still change.
    fn reported(&self) -> bool {
        self.name.is_some() || self.role.is_some_and(|r| matches!(r, 40 | 61 | 79)) || self.field()
    }

    fn field(&self) -> bool {
        self.bits.is_some_and(|b| b & Node::EDITABLE != 0)
    }
}

/// The controls that took part in one decision.
pub(crate) struct Question {
    app: Seen,
    at: Vec<Place>,
    nodes: Vec<(String, Told)>,
    typing: bool,
}

impl Seen {
    pub(super) fn begin(&self, socket: &Path, grant: &ControlGrant, root: &str) {
        let mut app = self.0.lock().unwrap();
        app.socket = socket.into();
        app.peer.clone_from(&grant.peer);
        app.pid = grant.pid;
        app.root = root.into();
        app.viewport = Some(grant.viewport);
    }

    /// Called before the helper gets the same reply.
    pub(super) fn note(&self, path: &str, member: &str, m: &Message) {
        let body = m.body();
        let mut app = self.0.lock().unwrap();
        let told = app.nodes.entry(path.to_owned()).or_default();
        match member {
            "GetRole" => told.role = body.deserialize().ok(),
            "GetState" => {
                let bits = body.deserialize::<Vec<u32>>().ok();
                told.bits = bits.and_then(|b| b.first().copied());
            }
            "GetExtents" => told.area = body.deserialize().ok(),
            "Get" => {
                let name = body.deserialize::<zbus::OwnedVariant>().ok();
                let name = name.and_then(|v| String::try_from(v).ok());
                // The main thread reads it, so it may not be long.
                told.name = name.map(|n| page::cut(n, page::LABEL).0);
            }
            "GetURI" => told.link = body.deserialize().ok(),
            _ => {}
        }
    }

    /// Every button the app told the helper about.
    pub(in crate::live) fn buttons(&self) -> Vec<String> {
        let app = self.0.lock().unwrap();
        let buttons = app.nodes.values().filter(|n| n.role == Some(43));
        buttons.filter_map(|n| n.name.clone()).collect()
    }

    /// The fields that had the focus when the app told the helper about them.
    pub(in crate::live) fn focused(&self) -> Vec<String> {
        let app = self.0.lock().unwrap();
        let has = |n: &Told| n.field() && n.bits.is_some_and(|b| b & FOCUSED != 0);
        let fields = app.nodes.iter().filter(|(_, n)| has(n)).take(4);
        fields.map(|(path, _)| path.clone()).collect()
    }

    pub(in crate::live) fn field_at(&self, w: &WindowInfo, at: Point) -> bool {
        self.at(w, &[at], false)
            .is_some_and(|q| q.nodes.first().is_some_and(|(_, n)| n.field()))
    }

    /// None means that no control the app reported is at this place.
    pub(in crate::live) fn at(
        &self,
        w: &WindowInfo,
        points: &[Point],
        typing: bool,
    ) -> Option<Question> {
        let app = self.0.lock().unwrap();
        let v = app.viewport?;
        let at: Vec<Place> = points
            .iter()
            .map(|p| {
                (
                    (v.x + (p.x - w.area.x) * v.w / w.area.w).floor() as i32,
                    (v.y + (p.y - w.area.y) * v.h / w.area.h).floor() as i32,
                )
            })
            .collect();
        let mut nodes: Vec<_> = app
            .nodes
            .iter()
            .filter(|(path, n)| {
                **path != app.root
                    && n.reported()
                    && (at.iter().any(|&p| n.contains(p))
                        || typing && n.field() && n.bits.is_some_and(|b| b & FOCUSED != 0))
            })
            .map(|(path, n)| (path.clone(), n.clone()))
            .collect();
        nodes.sort_by_key(|(_, n)| n.area.map_or(0, |(_, _, w, h)| i64::from(w) * i64::from(h)));
        nodes.truncate(8);
        drop(app);
        (!nodes.is_empty()).then(|| Question {
            app: self.clone(),
            at,
            nodes,
            typing,
        })
    }
}

impl Question {
    /// Runs on its own thread. An app that does not answer in time counts as
    /// changed.
    pub(in crate::live) fn unchanged(self, ms: u64) -> bool {
        timed(ms, self.ask()).unwrap_or(false)
    }

    async fn ask(self) -> Result<bool> {
        let (socket, peer, pid, root) = {
            let app = self.app.0.lock().unwrap();
            (
                app.socket.clone(),
                app.peer.clone(),
                app.pid,
                app.root.clone(),
            )
        };
        let bus = Bus::connect(&socket).await?;
        if bus
            .daemon::<u32>("GetConnectionUnixProcessID", &peer)
            .await?
            != pid
        {
            return Ok(false);
        }
        let mask = WATCHED | if self.typing { FOCUSED } else { 0 };
        for (path, old) in &self.nodes {
            let role: u32 = bus.call(&peer, path, ACCESS, "GetRole", &()).await?;
            let bits: Vec<u32> = bus.call(&peer, path, ACCESS, "GetState", &()).await?;
            let area: Rect = bus
                .call(&peer, path, COMPONENT, "GetExtents", &1u32)
                .await?;
            let bits = bits.first().copied().unwrap_or_default();
            if Some(role) != old.role
                || old.bits.is_none_or(|b| (b ^ bits) & mask != 0)
                || self.at.iter().any(|&p| {
                    old.contains(p)
                        && !(Told {
                            area: Some(area),
                            ..Told::default()
                        })
                        .contains(p)
                })
            {
                return Ok(false);
            }
            if let Some(name) = &old.name {
                let now: zbus::OwnedVariant = bus
                    .call(&peer, path, PROPS, "Get", &(ACCESS, "Name"))
                    .await?;
                if page::cut(String::try_from(now)?, page::LABEL).0 != *name {
                    return Ok(false);
                }
            }
            if let Some(link) = &old.link {
                let now: String = bus
                    .call(&peer, path, "org.a11y.atspi.Hyperlink", "GetURI", &0i32)
                    .await?;
                if now != *link {
                    return Ok(false);
                }
            }
        }
        for &at in self.at.iter().filter(|_| !self.typing) {
            if self.covered(&bus, &peer, &root, at).await {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // Something else to press can lie on top and look like nothing at all.
    // A control inside one the app reported is part of it, such as a link in
    // a heading. Not every toolkit can answer this.
    async fn covered(&self, bus: &Bus, peer: &str, root: &str, at: Place) -> bool {
        let known = |path: &str| self.nodes.iter().any(|(p, n)| p == path && n.contains(at));
        let hit: Result<(String, OwnedObjectPath)> = bus
            .call(
                peer,
                root,
                COMPONENT,
                "GetAccessibleAtPoint",
                &(at.0, at.1, 1u32),
            )
            .await;
        let Ok((_, hit)) = hit else {
            return false;
        };
        let mut path = hit.to_string();
        let mut pressable = false;
        for _ in 0..12 {
            if known(&path) {
                return false;
            }
            if path == root {
                break;
            }
            let Ok(role) = bus.call::<u32>(peer, &path, ACCESS, "GetRole", &()).await else {
                break;
            };
            pressable |= active(role);
            let parent: Result<zbus::OwnedVariant> = bus
                .call(peer, &path, PROPS, "Get", &(ACCESS, "Parent"))
                .await;
            let Some((_, next)) = parent
                .ok()
                .and_then(|v| <(String, OwnedObjectPath)>::try_from(v).ok())
            else {
                break;
            };
            path = next.to_string();
        }
        pressable
    }
}

/// A fake app on a bus of its own. Its controls go through the real relay.
#[cfg(test)]
pub(in crate::live) mod fake {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    #[derive(Clone)]
    pub struct Control {
        pub path: &'static str,
        pub role: u32,
        pub bits: u32,
        pub name: &'static str,
        pub area: Rect,
        pub link: &'static str,
        /// What a field holds.
        pub value: &'static str,
    }

    /// Places "/f0" to "/f119" for fields, "/b0" to "/b69" in the button, and
    /// "/c0" to "/c3" in "/b0".
    fn places() -> &'static [&'static str] {
        static ALL: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
        ALL.get_or_init(|| {
            let all = [("f", 120), ("b", 70), ("c", 4)];
            let all = all.into_iter().flat_map(|(kind, n)| {
                (0..n).map(move |i| &*Box::leak(format!("/{kind}{i}").into_boxed_str()))
            });
            all.collect()
        })
    }
    pub fn more(i: usize) -> &'static str {
        places()[i]
    }
    /// The parts of a button, and the parts of its first part.
    pub fn parts(texts: &[&'static str], inner: &[&'static str]) -> Vec<Control> {
        let part = |path, name| Control {
            path,
            ..text(name, (0, 0, 1, 1))
        };
        let own = texts.iter().zip(&places()[120..190]);
        let inner = inner.iter().zip(&places()[190..]);
        own.chain(inner)
            .map(|(name, path)| part(path, name))
            .collect()
    }

    /// How long the app takes for each answer about a role, in milliseconds.
    /// So many questions about a place find nothing.
    pub static COLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    pub static SLOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    type Page = Arc<Mutex<Vec<Control>>>;
    /// Where a control is, if it is not in the window itself.
    fn parent(path: &str) -> &'static str {
        match path {
            "/text" | "/text2" => "/button",
            "/frame" | "/entry" => "/page",
            "/doc" => "/frame",
            "/frame2" => "/doc",
            "/doc2" => "/frame2",
            "/bubble" => ROOT,
            "/bubbledoc" => "/bubble",
            // Only the listener reads it, never a look.
            "/late" => "/nowhere",
            _ if places()[120..190].contains(&path) => "/button",
            _ if places()[190..].contains(&path) => "/b0",
            _ => "/window",
        }
    }
    const SHOWN: u32 = Node::VISIBLE | Node::SHOWING;

    pub fn button(name: &'static str, area: Rect) -> Control {
        Control {
            path: "/button",
            role: 43,
            bits: SHOWN,
            name,
            area,
            link: "",
            value: "",
        }
    }

    pub fn link(name: &'static str, area: Rect, link: &'static str) -> Control {
        Control {
            role: 88,
            link,
            ..button(name, area)
        }
    }

    /// A text inside the button.
    pub fn text(name: &'static str, area: Rect) -> Control {
        Control {
            path: "/text",
            role: 116,
            ..button(name, area)
        }
    }

    pub fn field(role: u32, area: Rect) -> Control {
        Control {
            path: "/field",
            role,
            bits: SHOWN | Node::EDITABLE | FOCUSED,
            name: "never read",
            area,
            link: "",
            value: "",
        }
    }

    struct Access(Page, &'static str);
    impl Access {
        fn get<T>(&self, f: impl Fn(&Control) -> T) -> Option<T> {
            self.0
                .lock()
                .unwrap()
                .iter()
                .find(|c| c.path == self.1)
                .map(f)
        }
    }
    fn gone() -> zbus::fdo::Error {
        zbus::fdo::Error::UnknownObject(String::new())
    }
    fn reference(path: &str) -> (String, OwnedObjectPath) {
        (String::new(), OwnedObjectPath::try_from(path).unwrap())
    }

    #[zbus::interface(name = "org.a11y.atspi.Accessible")]
    impl Access {
        fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
            if self.1 == ROOT {
                let page = self.0.lock().unwrap();
                let bubble = page.iter().any(|c| c.path == "/bubble");
                let all = std::iter::once("/window").chain(bubble.then_some("/bubble"));
                return all.map(reference).collect();
            }
            let page = self.0.lock().unwrap();
            page.iter()
                .filter(|c| c.path != "/window" && parent(c.path) == self.1)
                .map(|c| reference(c.path))
                .collect()
        }
        async fn get_role(&self) -> zbus::fdo::Result<u32> {
            let wait = SLOW.load(std::sync::atomic::Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(wait));
            // A control that holds "wait 300" takes that long, and the app
            // answers other questions meanwhile.
            let own = self.get(|c| c.value.strip_prefix("wait ").map(str::parse::<u64>));
            let own = own.flatten().and_then(|w| w.ok()).unwrap_or(0);
            if own > 0 {
                async_io::Timer::after(Duration::from_millis(own)).await;
            }
            self.get(|c| c.role).ok_or_else(gone)
        }
        fn get_state(&self) -> zbus::fdo::Result<Vec<u32>> {
            self.get(|c| vec![c.bits, 0]).ok_or_else(gone)
        }
        #[zbus(property)]
        fn name(&self) -> String {
            self.get(|c| c.name).unwrap_or_default().into()
        }
        #[zbus(property)]
        fn parent(&self) -> (String, OwnedObjectPath) {
            reference(parent(self.1))
        }
        fn get_attributes(&self) -> HashMap<String, String> {
            // A field whose link says "tel" is one for a phone number, as
            // Chromium tells it.
            let name = |c: &Control| match c.link {
                "tel" => ("text-input-type".into(), "tel".to_owned()),
                link => ("html-input-name".into(), link.to_owned()),
            };
            self.get(name).into_iter().collect()
        }
        fn get_relation_set(&self) -> Vec<(u32, Vec<(String, OwnedObjectPath)>)> {
            let page = self.0.lock().unwrap();
            let lists = page.iter().any(|c| c.path == "/page" && c.link == LISTS);
            if lists && self.1 == "/window" {
                vec![(13, vec![reference("/page")])]
            } else {
                vec![]
            }
        }
    }

    type Rule = (
        Vec<i32>,
        i32,
        HashMap<String, String>,
        i32,
        Vec<i32>,
        i32,
        Vec<String>,
        i32,
        bool,
    );
    struct Collection(Access);
    #[zbus::interface(name = "org.a11y.atspi.Collection")]
    impl Collection {
        fn get_matches(
            &self,
            rule: Rule,
            _order: u32,
            most: i32,
            _all: bool,
        ) -> zbus::fdo::Result<Vec<(String, OwnedObjectPath)>> {
            let page = self.0 .0.lock().unwrap();
            if !page.iter().any(|c| c.path == "/page" && c.link == LISTS) {
                return Err(gone());
            }
            let below = |path: &str| {
                let own = self.0 .1;
                let mut at = path;
                while at != "/window" && at != own {
                    at = parent(at);
                }
                path != own && (at == own || own == "/page" && path != "/window")
            };
            let has = |c: &Control| {
                rule.4[c.role as usize / 32] as u32 & 1 << (c.role % 32) != 0
                    && c.bits & rule.0[0] as u32 == rule.0[0] as u32
            };
            let found = page.iter().filter(|c| has(c) && below(c.path));
            Ok(found
                .map(|c| reference(c.path))
                .take(most as usize)
                .collect())
        }
    }

    struct Text(Access);
    #[zbus::interface(name = "org.a11y.atspi.Text")]
    impl Text {
        fn get_text(&self, start: i32, end: i32) -> zbus::fdo::Result<String> {
            // Firefox gives nothing for an end past the text. -1 is the end.
            let take = if end < 0 {
                usize::MAX
            } else {
                (end - start.max(0)).max(0) as usize
            };
            let value = |c: &Control| {
                c.value
                    .chars()
                    .skip(start.max(0) as usize)
                    .take(take)
                    .collect()
            };
            self.0.get(value).ok_or_else(gone)
        }
    }

    struct Hyperlink(Access);
    #[zbus::interface(name = "org.a11y.atspi.Hyperlink")]
    impl Hyperlink {
        #[zbus(name = "GetURI")]
        fn get_uri(&self, _index: i32) -> zbus::fdo::Result<String> {
            self.0.get(|c| c.link.to_owned()).ok_or_else(gone)
        }
    }

    /// The link of a page that says it has lists, as Firefox does.
    const LISTS: &str = "lists";
    /// The address of each page. Empty means that the app does not say.
    type Address = Arc<Mutex<HashMap<&'static str, String>>>;

    struct Document(Address, &'static str);
    #[zbus::interface(name = "org.a11y.atspi.Document")]
    impl Document {
        fn get_attribute_value(&self, name: &str) -> zbus::fdo::Result<String> {
            let url = self.0.lock().unwrap().get(self.1).cloned();
            url.filter(|u| name == "DocURL" && !u.is_empty())
                .ok_or_else(gone)
        }
    }

    /// Who asked for events, and whether they still want them. Like
    /// Firefox, the app sends them only while the connection that asked is
    /// there.
    type Listeners = Arc<Mutex<Vec<(String, bool)>>>;
    struct Registry(Listeners);
    #[zbus::interface(name = "org.a11y.atspi.Registry")]
    impl Registry {
        fn register_event(
            &self,
            _event: String,
            _properties: Vec<String>,
            _app: String,
            #[zbus(header)] h: zbus::message::Header<'_>,
        ) {
            if let Some(sender) = h.sender() {
                self.0.lock().unwrap().push((sender.to_string(), true));
            }
        }
        fn deregister_event(&self, _event: String, #[zbus(header)] h: zbus::message::Header<'_>) {
            let sender = h.sender().map(|s| s.to_string());
            for (l, wants) in self.0.lock().unwrap().iter_mut() {
                if Some(&*l) == sender.as_ref() {
                    *wants = false;
                }
            }
        }
    }

    struct Component(Access);
    #[zbus::interface(name = "org.a11y.atspi.Component")]
    impl Component {
        fn get_extents(&self, _coord: u32) -> zbus::fdo::Result<Rect> {
            self.0.get(|c| c.area).ok_or_else(gone)
        }
        // The last control lies on top.
        fn get_accessible_at_point(
            &self,
            x: i32,
            y: i32,
            _coord: u32,
        ) -> (String, OwnedObjectPath) {
            use std::sync::atomic::Ordering::Relaxed;
            let cold = COLD.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1));
            let page = self.0 .0.lock().unwrap();
            let hit = page.iter().rev().filter(|_| cold.is_err()).find(|c| {
                let area = Some(c.area);
                (Told {
                    area,
                    ..Told::default()
                })
                .contains((x, y))
            });
            reference(hit.map_or("/org/a11y/atspi/null", |c| c.path))
        }
    }

    pub struct App {
        daemon: Child,
        pub socket: PathBuf,
        address: Address,
        _app: Option<zbus::Connection>,
        listeners: Listeners,
        pub peer: String,
        page: Page,
        pub title: &'static str,
        size: (i32, i32),
        dir: PathBuf,
    }
    impl Drop for App {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl App {
        pub fn start(size: (i32, i32)) -> Self {
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("live-seen-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let mut daemon = Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .arg(format!("--address=unix:path={}/bus", dir.display()))
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut lines = BufReader::new(daemon.stdout.take().unwrap()).lines();
            let address = lines.next().unwrap().unwrap();
            let page = Page::default();
            let url = Address::default();
            let mut app = zbus::connection::Builder::address(address.as_str());
            let paths = [
                "/window",
                "/button",
                "/field",
                "/entry",
                "/cover",
                "/inner",
                ROOT,
                "/page",
                "/text",
                "/text2",
                "/frame",
                "/doc",
                "/frame2",
                "/doc2",
                "/bubble",
                "/bubbledoc",
                "/late",
            ];
            for path in paths.iter().chain(places()).copied() {
                app = app
                    .serve_at(path, Access(page.clone(), path))
                    .serve_at(path, Component(Access(page.clone(), path)))
                    .serve_at(path, Collection(Access(page.clone(), path)));
            }
            for path in ["/page", "/doc", "/doc2", "/bubbledoc"] {
                app = app.serve_at(path, Document(url.clone(), path));
            }
            let texts = ["/field", "/entry", "/button", "/text", "/text2"];
            for path in texts.iter().chain(places()).copied() {
                app = app.serve_at(path, Text(Access(page.clone(), path)));
            }
            let link = Hyperlink(Access(page.clone(), "/button"));
            let app = app.serve_at("/button", link);
            let listeners = Listeners::default();
            let registry = Registry(listeners.clone());
            let app = app
                .serve_at("/org/a11y/atspi/registry", registry)
                .name("org.a11y.atspi.Registry");
            let app = zbus::block_on(app.build()).unwrap();
            Self {
                socket: dir.join("bus"),
                address: url,
                peer: app.unique_name().unwrap().to_string(),
                daemon,
                _app: Some(app),
                listeners,
                page,
                title: "Page",
                size,
                dir,
            }
        }

        /// Nobody takes the wish for events.
        pub fn drop_registry(&self) {
            let app = self._app.as_ref().unwrap();
            let released = app.release_name("org.a11y.atspi.Registry");
            assert!(zbus::block_on(released).unwrap());
        }

        /// A browser with a page at this address, and controls on the page.
        pub fn browse(&self, url: &str, controls: &[Control]) {
            *self.address.lock().unwrap() = HashMap::from([("/page", url.into())]);
            let page = Control {
                path: "/page",
                role: 95,
                bits: SHOWN,
                name: "Page",
                area: (0, 0, self.size.0, self.size.1),
                link: "",
                value: "",
            };
            let all: Vec<_> = std::iter::once(page)
                .chain(controls.iter().cloned())
                .collect();
            self.show(&all);
        }

        /// The page gets a frame, and one inside that. None is a frame that
        /// still loads. `lists` is for an app that can list its frames.
        pub fn frames(&self, urls: &[Option<&str>], lists: bool) {
            let mut page = self.page.lock().unwrap();
            let mut address = self.address.lock().unwrap();
            let docs = ["/frame", "/doc", "/frame2", "/doc2"];
            page.retain(|c| !docs.contains(&c.path));
            address.retain(|path, _| *path == "/page");
            if let Some(page) = page.iter_mut().find(|c| c.path == "/page") {
                page.link = if lists { LISTS } else { "" };
            }
            let area = (0, 0, 60, 60);
            for (url, pair) in urls.iter().zip(docs.chunks(2)) {
                let part = |path, role| Control {
                    path,
                    role,
                    ..button("", area)
                };
                page.insert(1, part(pair[0], 28));
                if let Some(url) = url {
                    page.insert(1, part(pair[1], 95));
                    address.insert(pair[1], url.to_string());
                }
            }
        }

        /// The frame does not show, as that of a tab in the background.
        pub fn hide_frame(&self) {
            let mut page = self.page.lock().unwrap();
            let frame = page.iter_mut().find(|c| c.path == "/frame");
            frame.unwrap().bits = 0;
        }

        /// A popup that the browser draws into its window, as a dialog of
        /// its own beside the window. None is one without a page.
        pub fn bubble(&self, url: Option<&'static str>) {
            let mut page = self.page.lock().unwrap();
            page.retain(|c| !matches!(c.path, "/bubble" | "/bubbledoc"));
            let part = |path, role| Control {
                path,
                role,
                ..button("", (0, 0, 80, 80))
            };
            page.push(part("/bubble", 16));
            if let Some(url) = url {
                page.push(part("/bubbledoc", 95));
                let mut address = self.address.lock().unwrap();
                address.insert("/bubbledoc", url.into());
            }
        }

        /// The preview of another tab, as Chromium draws it: a tool tip
        /// without a page that calls itself hidden. None takes it away.
        pub fn hover(&self, on: bool) {
            let mut page = self.page.lock().unwrap();
            page.retain(|c| !matches!(c.path, "/bubble" | "/bubbledoc"));
            if on {
                page.push(Control {
                    path: "/bubble",
                    role: 86,
                    bits: 0,
                    ..button("", (0, 0, 80, 80))
                });
            }
        }

        /// A frame that shows for a moment only, as a page can make Firefox
        /// do. The app tells about it, and it is gone before a look comes.
        pub fn flash(&self, url: &str) {
            self.flash_all(&[Some(url)], false, "");
        }

        /// The same with a frame in the frame, and a first frame that takes
        /// `wait` to tell its role. False if nobody listened. No look starts
        /// while it shows, because the test's thread sleeps. The listener
        /// needs 3 to 10 ms, and much longer on a busy computer.
        pub fn flash_all(&self, urls: &[Option<&str>], lists: bool, wait: &'static str) -> bool {
            self.listened();
            self.frames(urls, lists);
            if let Some(frame) = self
                .page
                .lock()
                .unwrap()
                .iter_mut()
                .find(|c| c.path == "/frame")
            {
                frame.value = wait;
            }
            let heard = self.added("/page", "/frame");
            std::thread::sleep(Duration::from_millis(150));
            self.frames(&[], lists);
            heard
        }

        /// The app tells that it added `child` to `parent`, if somebody
        /// listens.
        pub fn added(&self, parent: &str, child: &str) -> bool {
            let Some(app) = &self._app else {
                return false;
            };
            if !self.listened() {
                return false;
            }
            let child = zbus::ObjectPath::try_from(child).unwrap();
            let child = zbus::Variant::from((String::new(), child));
            let none: HashMap<&str, zbus::Variant> = HashMap::new();
            let event = ("add:system", 0i32, 0i32, child, none);
            let signal = "org.a11y.atspi.Event.Object";
            let sent = app.emit_signal(None::<&str>, parent, signal, "ChildrenChanged", &event);
            zbus::block_on(sent).is_ok()
        }

        /// The app adds `n` children at once, as a busy page makes Firefox
        /// tell.
        pub fn flood(&self, n: usize) -> bool {
            let Some(app) = self._app.as_ref().filter(|_| self.listened()) else {
                return false;
            };
            let child = zbus::ObjectPath::try_from("/button").unwrap();
            let child = zbus::Variant::from((String::new(), child));
            let none: HashMap<&str, zbus::Variant> = HashMap::new();
            let event = ("add:system", 0i32, 0i32, child, none);
            let signal = "org.a11y.atspi.Event.Object";
            zbus::block_on(async {
                for _ in 0..n {
                    app.emit_signal(None::<&str>, "/page", signal, "ChildrenChanged", &event)
                        .await?;
                }
                zbus::Result::Ok(())
            })
            .is_ok()
        }

        /// One event that is longer than Core reads.
        pub fn shout(&self) -> bool {
            let Some(app) = self._app.as_ref().filter(|_| self.listened()) else {
                return false;
            };
            let child = zbus::ObjectPath::try_from("/button").unwrap();
            let child = zbus::Variant::from((String::new(), child));
            let long = "x".repeat(40_000);
            let more = HashMap::from([("long", zbus::Variant::from(long))]);
            let event = ("add:system", 0i32, 0i32, child, more);
            let signal = "org.a11y.atspi.Event.Object";
            let sent = app.emit_signal(None::<&str>, "/page", signal, "ChildrenChanged", &event);
            zbus::block_on(sent).is_ok()
        }

        /// Wait until somebody listens. A busy computer takes a while.
        fn listened(&self) -> bool {
            (0..200).any(|_| {
                std::thread::sleep(Duration::from_millis(10));
                self.heard()
            })
        }

        /// Somebody asked for events and is still there.
        pub fn heard(&self) -> bool {
            self.there(true)
        }

        /// A connection that once asked for events is still there, even if
        /// it no longer wants them. The bus daemon keeps every event for it
        /// that it does not read.
        pub fn asked_and_there(&self) -> bool {
            self.there(false)
        }

        fn there(&self, only_wanting: bool) -> bool {
            let Some(app) = &self._app else {
                return false;
            };
            let Ok(daemon) = zbus::block_on(zbus::fdo::DBusProxy::new(app)) else {
                return false;
            };
            let listeners = self.listeners.lock().unwrap().clone();
            listeners.into_iter().any(|(l, wants)| {
                (wants || !only_wanting)
                    && zbus::names::BusName::try_from(l)
                        .is_ok_and(|n| zbus::block_on(daemon.name_has_owner(n)).unwrap_or(false))
            })
        }

        /// One more control, or another one in its place.
        pub fn put(&self, control: Control) {
            let mut page = self.page.lock().unwrap();
            page.retain(|c| c.path != control.path);
            page.push(control);
        }

        /// The window gets another title, as it does when a page loads.
        pub fn rename(&self, title: &'static str) {
            let mut page = self.page.lock().unwrap();
            let window = page.iter_mut().find(|c| c.path == "/window");
            window.unwrap().name = title;
        }

        /// The app quits, as a browser does when its last window closes.
        pub fn leave(&mut self) {
            // Dropped only, it could stay on the bus for a moment.
            if let Some(app) = self._app.take() {
                let _ = zbus::block_on(app.close());
            }
        }

        pub fn show(&self, controls: &[Control]) {
            let window = Control {
                path: "/window",
                role: 23,
                bits: SHOWN,
                name: self.title,
                area: (0, 0, self.size.0, self.size.1),
                link: "",
                value: "",
            };
            let mut page = self.page.lock().unwrap();
            *page = std::iter::once(window)
                .chain(controls.iter().cloned())
                .collect();
        }

        /// The helper's end of a new relay to this app.
        pub fn relay(&self, seen: &Seen) -> (UnixStream, std::thread::JoinHandle<()>) {
            let grant = ControlGrant {
                pid: std::process::id(),
                socket: PathBuf::new(),
                peer: self.peer.clone(),
                size: self.size,
                viewport: Area {
                    x: 0.,
                    y: 0.,
                    w: self.size.0 as f32,
                    h: self.size.1 as f32,
                },
            };
            let (helper, end) = UnixStream::pair().unwrap();
            let (notes, socket) = (seen.clone(), self.socket.clone());
            let relay = std::thread::spawn(move || {
                async_io::block_on(async {
                    let bus = Bus::connect(&socket).await.unwrap();
                    notes.begin(&socket, &grant, "/window");
                    let node = Node {
                        role: Some(23),
                        bits: Some(SHOWN),
                        leaf: false,
                        inside: false,
                    };
                    let end = Arc::new(Async::new(end).unwrap());
                    let _ = relay(end, bus, &grant, "/window".into(), node, &notes).await;
                });
            });
            (helper, relay)
        }

        /// Read the page as the helper does, through the relay.
        pub fn read(&self) -> Seen {
            let seen = Seen::default();
            let (helper, relay) = self.relay(&seen);
            let peer = self.peer.clone();
            let paths: Vec<_> = self.page.lock().unwrap().iter().map(|c| c.path).collect();
            async_io::block_on(async {
                let s: Socket = Arc::new(Async::new(helper).unwrap());
                let put = |bytes: Vec<u8>| {
                    let s = s.clone();
                    async move { (&*s).write_all(&bytes).await.unwrap() }
                };
                put(b"\0AUTH EXTERNAL 30\r\n".to_vec()).await;
                line(&s).await.unwrap();
                put(b"NEGOTIATE_UNIX_FD\r\n".to_vec()).await;
                line(&s).await.unwrap();
                put(b"BEGIN\r\n".to_vec()).await;
                let mut me = String::new();
                let call = |dest: String,
                            path: String,
                            interface: &'static str,
                            member: &'static str,
                            me: String| {
                    let m = Message::method_call(path, member)
                        .destination(dest)
                        .interface(interface);
                    if me.is_empty() {
                        m
                    } else {
                        m.sender(me)
                    }
                };
                let at_bus =
                    |member, me: &str| call(DBUS.into(), PATH.into(), DBUS, member, me.into());
                put(at_bus("Hello", &me).build(&()).unwrap().data().to_vec()).await;
                let hello = message(&s).await.unwrap();
                me.push_str(&hello.body().deserialize::<String>().unwrap());
                let pid = at_bus("GetConnectionUnixProcessID", &me);
                put(pid.build(&peer).unwrap().data().to_vec()).await;
                message(&s).await.unwrap();
                let to = |path: &str, interface, member| {
                    call(peer.clone(), path.into(), interface, member, me.clone())
                };
                put(to(ROOT, ACCESS, "GetChildren")
                    .build(&())
                    .unwrap()
                    .data()
                    .to_vec())
                .await;
                message(&s).await.unwrap();
                for path in paths {
                    for (interface, member) in [
                        (ACCESS, "GetRole"),
                        (ACCESS, "GetState"),
                        (ACCESS, "GetChildren"),
                        (COMPONENT, "GetExtents"),
                        (PROPS, "Get"),
                    ] {
                        // The relay refuses a child, and the name, of a field.
                        let field = path == "/field";
                        if field && matches!(member, "GetChildren" | "Get") {
                            continue;
                        }
                        let m = to(path, interface, member);
                        let m = match member {
                            "GetExtents" => m.build(&1u32),
                            "Get" => m.build(&(ACCESS, "Name")),
                            _ => m.build(&()),
                        };
                        put(m.unwrap().data().to_vec()).await;
                        let answer = message(&s).await.unwrap();
                        assert_eq!(answer.message_type(), Type::MethodReturn);
                    }
                }
            });
            relay.join().unwrap();
            seen
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{button, field, App, Control};
    use super::*;

    #[test]
    fn an_app_can_name_any_size() {
        let told = |area| Told {
            area: Some(area),
            ..Told::default()
        };
        assert!(told((5, 5, i32::MAX, i32::MAX)).contains((9, 9)));
        assert!(!told((i32::MIN, 5, i32::MIN, 9)).contains((9, 9)));
    }

    // live-tree connects with zbus, which sends its whole handshake at once.
    #[test]
    fn a_zbus_client_can_use_the_relay() {
        let app = App::start((500, 400));
        app.show(&[button("Send", (200, 180, 100, 40))]);
        let (helper, relay) = app.relay(&Seen::default());
        zbus::block_on(async {
            let helper = zbus::connection::Builder::unix_stream(helper);
            let helper = helper.build().await.unwrap();
            let call = helper.call_method(
                Some(DBUS),
                PATH,
                Some(DBUS),
                "GetConnectionUnixProcessID",
                &app.peer,
            );
            let pid: u32 = call.await.unwrap().body().deserialize().unwrap();
            assert_eq!(pid, std::process::id());
            let peer = Some(app.peer.as_str());
            for (path, child) in [(ROOT, "/window"), ("/window", "/button")] {
                for member in ["GetRole", "GetState"] {
                    if path != ROOT {
                        let answer = helper.call_method(peer, path, Some(ACCESS), member, &());
                        answer.await.unwrap();
                    }
                }
                let answer = helper.call_method(peer, path, Some(ACCESS), "GetChildren", &());
                let children: Vec<(String, OwnedObjectPath)> =
                    answer.await.unwrap().body().deserialize().unwrap();
                assert_eq!(children[0].1.as_str(), child);
            }
            // The relay ends at a question about anything else on the bus.
            let other = helper.call_method(Some(DBUS), PATH, Some(DBUS), "ListNames", &());
            assert!(other.await.is_err());
        });
        relay.join().unwrap();
    }

    fn window() -> WindowInfo {
        WindowInfo {
            window: 1,
            app: "firefox".into(),
            title: "Page".into(),
            focused: true,
            // Half size, with a border around it.
            area: Area {
                x: 10.,
                y: 20.,
                w: 250.,
                h: 200.,
            },
        }
    }

    // Core keeps the start of a long title, the app has all of it.
    #[test]
    fn a_window_with_a_long_title_is_found() {
        const LONG: &str = concat!(
            "A page with a very long title that goes on and on, about cats, ",
            "dogs, birds, fish, horses, cows, sheep, goats and pigs, and who ",
            "feeds them - Mozilla Firefox"
        );
        let mut app = App::start((500, 400));
        app.title = LONG;
        app.show(&[]);
        let size = (500, 400);
        let g = Geometry {
            pid: std::process::id(),
            serial: 0,
            xdg: size,
            surface: size,
            inset: (0, 0),
        };
        let find = |title: &str| {
            async_io::block_on(async {
                let bus = Bus::connect(&app.socket).await.unwrap();
                bus.root(&app.peer, &g, title).await.is_ok()
            })
        };
        assert!(LONG.len() > 128 && find(&LONG[..128]));
        assert!(!find(&LONG[..100]));
    }

    #[test]
    fn a_control_is_the_same_only_if_the_app_says_so() {
        let app = App::start((500, 400));
        let area = (200, 180, 100, 40);
        let inside = Point { x: 135., y: 120. };
        let cover = Control {
            path: "/cover",
            ..button("Delete", area)
        };
        let before = [button("Photos", area)];
        app.show(&before);
        let seen = app.read();
        let ask = |at: Point| seen.at(&window(), &[at], false);
        assert!(ask(Point { x: 30., y: 30. }).is_none(), "nothing is there");
        for (now, same) in [
            (vec![button("Photos", area)], true),
            (vec![button("Photos", (190, 180, 120, 40))], true),
            (vec![button("Delete", area)], false),
            (
                vec![Control {
                    role: 40,
                    ..button("Photos", area)
                }],
                false,
            ),
            (
                vec![Control {
                    bits: 0,
                    ..button("Photos", area)
                }],
                false,
            ),
            (vec![button("Photos", (200, 280, 100, 40))], false),
            (vec![], false),
            (vec![before[0].clone(), cover.clone()], false),
            (
                vec![
                    before[0].clone(),
                    Control {
                        role: 27,
                        ..cover.clone()
                    },
                ],
                true,
            ),
        ] {
            app.show(&now);
            let names: Vec<_> = now.iter().map(|c| (c.name, c.role, c.area)).collect();
            assert_eq!(ask(inside).unwrap().unchanged(2000), same, "{names:?}");
        }
        drop(app);
        assert!(!ask(inside).unwrap().unchanged(2000), "no answer");
    }

    #[test]
    fn text_needs_the_same_field_with_the_focus() {
        let app = App::start((500, 400));
        let area = (200, 180, 100, 40);
        app.show(&[field(79, area)]);
        let seen = app.read();
        // The text cursor can lie outside the area the app reports.
        let ask = || {
            seen.at(&window(), &[Point { x: 12., y: 22. }], true)
                .unwrap()
        };
        assert!(ask().unchanged(2000));
        let mut other = field(79, area);
        other.bits &= !FOCUSED;
        for now in [other, field(40, area)] {
            app.show(&[now]);
            assert!(!ask().unchanged(2000));
        }
    }
}
