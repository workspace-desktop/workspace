//! What Core reads from an app by itself: the address of its page, and the
//! words under one place. Nothing here goes through the voice process.
use super::*;
use voice_protocol::harmless;

/// One window, and what Core wants to know about it.
#[derive(Default)]
pub(in crate::live) struct Wanted {
    pub pid: u32,
    pub title: String,
    pub size: Option<Geometry>,
    /// Places from the top left corner of the window, without its shadow.
    pub at: Vec<(f32, f32)>,
    /// Find the field that gets the keys. These may be it, and the text
    /// cursor is here.
    pub focus: bool,
    pub fields: Vec<String>,
    pub caret: Option<(f32, f32)>,
    pub address: bool,
    /// It has an address to wait for.
    pub browser: bool,
    /// How long the app may take for its address, in milliseconds.
    pub patience: u64,
}

/// What is under one place, or what has the focus.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::live) struct Spot {
    pub path: String,
    pub name: String,
    /// The words that show inside it. A page can give a button another name
    /// than the one that shows.
    pub shown: String,
    /// What these words do.
    pub inside: Option<harmless::Weight>,
    /// They are a word such as "Next".
    pub next: bool,
    pub role: u32,
    pub bits: u32,
    pub link: Option<String>,
    /// Its label was longer than Core reads.
    pub cut: bool,
}

impl Spot {
    pub fn pressable(&self) -> bool {
        seen::active(self.role)
    }
    /// A place to write, by its role.
    pub fn entry(&self) -> bool {
        matches!(self.role, 40 | 61 | 79)
    }
    /// A page can make a button editable. It stays a button.
    pub fn field(&self) -> bool {
        self.entry() || self.bits & Node::EDITABLE != 0 && (self.role == 56 || !self.pressable())
    }
    pub fn secret(&self) -> bool {
        self.role == 40
    }
    pub fn one_line(&self) -> bool {
        self.field() && self.bits & seen::MULTILINE == 0
    }
    /// A link, a row or something else that opens or selects.
    pub fn opens(&self) -> bool {
        matches!(self.role, 7 | 32 | 37 | 44 | 56 | 88 | 90 | 91)
    }
    /// What it says can be a headline or a whole text. A box to tick has a
    /// long label too, but every word of it counts.
    pub fn long(&self) -> bool {
        !self.pressable() || self.opens() && !matches!(self.role, 7 | 44)
    }
    /// What the question calls it.
    pub fn label(&self) -> String {
        match self.name.trim() {
            "" => self.shown.clone(),
            name => name.into(),
        }
    }
}

/// A part of a control that still has to be read, or what stands around one.
enum Part {
    Node(String),
    Words(String),
    /// The end of a part with others in it: its name, its own words, and how
    /// many words there were before it.
    End(String, String, usize),
}

/// The words inside a control.
#[derive(Default)]
struct Words {
    /// What shows, in the order of the page.
    shown: Vec<String>,
    /// Names that do not show.
    hidden: Vec<String>,
    size: usize,
    cut: bool,
}

impl Words {
    /// Core's main thread gets these words, so an app can't make them many.
    fn fits(&mut self, text: &str) -> Option<String> {
        let (text, long) = cut(text.trim().into(), LABEL);
        self.size += text.len();
        self.cut |= long || self.size > SHOWN;
        (!text.is_empty() && self.size <= SHOWN).then_some(text)
    }
    fn show(&mut self, text: &str) {
        let text = self.fits(text);
        self.shown.extend(text);
    }
    fn hide(&mut self, text: &str) {
        let text = self.fits(text);
        self.hidden.extend(text);
    }

    fn end(&mut self, name: &str, text: &str, start: usize) {
        let squeeze = |s: &str| s.split_whitespace().collect::<String>();
        let inside = squeeze(&self.shown[start..].concat());
        // Chromium tells the words of a part and then the parts with the same
        // words in them.
        if !inside.contains(&squeeze(text)) {
            self.show(text);
        }
        // Without a word in it, the name is that of a picture.
        if self.shown.len() == start {
            self.show(name);
        } else {
            self.hide(name);
        }
    }

    /// Every word that is in more than one part. A page can cut "Pay" in two.
    fn glued(&self) -> impl Iterator<Item = String> + '_ {
        (0..self.shown.len()).flat_map(|i| {
            let mut word = self.shown[i]
                .split_whitespace()
                .next_back()
                .map(str::to_owned);
            self.shown[i + 1..].iter().map_while(move |part| {
                let mut all = word.take()?;
                all += part.split_whitespace().next()?;
                if all.len() <= WORD && !part.contains(char::is_whitespace) {
                    word = Some(all.clone());
                }
                Some(all)
            })
        })
    }

    /// The reader's thread weighs the words, never the one that draws.
    fn tell(self, spot: &mut Spot) {
        let text = spot.long();
        spot.shown = self.shown.join(" ");
        let one = [spot.shown.clone(), self.shown.concat()];
        let all = || self.shown.iter().chain(&self.hidden).chain(&one);
        spot.next = all().any(|w| harmless::goes_on(w));
        spot.inside = all()
            .find_map(|w| harmless::weighs(w, text))
            .or_else(|| self.glued().find_map(|w| harmless::weighs(&w, false)));
        spot.cut |= self.cut;
    }
}

/// Nothing in here where the app gave no answer.
#[derive(Default, Clone, Debug, PartialEq)]
pub(in crate::live) struct Page {
    /// The app said what this window shows.
    pub answered: bool,
    pub urls: Option<Vec<String>>,
    /// The addresses of the frames in these pages, at every depth.
    pub frames: Vec<String>,
    /// A frame or a part of the page that Core could not read.
    pub unsure: bool,
    /// The browser draws something into the window that has no page, such as
    /// the preview of another tab. No picture leaves while it is there.
    pub held: bool,
    /// A field for a bank card or a one-time code.
    pub card: bool,
    /// The window shows a web page, whatever the app is called.
    pub web: bool,
    /// One for each place.
    pub spots: Vec<Option<Spot>>,
    pub focus: Option<Spot>,
    /// The window's process looks like a terminal. None if Core can't tell.
    pub shell: Option<bool>,
}

/// Whether the process of a window is a terminal, by its name and program.
fn shell(pid: u32) -> Option<bool> {
    if pid == 0 {
        return None;
    }
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let program = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    let program = program.as_ref().and_then(|p| p.file_name()?.to_str());
    Some(
        crate::live::hands::terminal_process(&name)
            || program.is_some_and(crate::live::hands::terminal_process),
    )
}

const NODES: usize = 500;
/// The most that one list may have. A longer answer would not fit.
const MANY: usize = 400;
/// The most fields of a page that Core reads the names of.
const FIELDS: usize = 100;
/// The windows of an app read for popups drawn into its window. Chromium
/// has three or four.
const BUBBLES: usize = 32;
/// The most parts of one control that Core reads, and the most bytes of the
/// words in them.
const INNER: usize = 64;
const SHOWN: usize = 1000;
/// No word that matters is longer.
const WORD: usize = 40;
/// Stands for each part in the text around it.
const PART: char = '\u{fffc}';
/// A label that says more than this is no label.
pub(super) const LABEL: usize = 400;

/// Firefox gives the second role to a page that calls itself an application.
const PAGES: &[u32] = &[82, 95, 78];
const FRAME: u32 = 28;
/// What a card number can be in.
const HOLDS: &[u32] = &[11, 40, 52, 61, 79];
const EMBEDS: u32 = 13;
const TEXT: &str = "org.a11y.atspi.Text";

/// The start of a text from the app, and whether there was more.
pub(super) fn cut(mut text: String, most: usize) -> (String, bool) {
    match text.char_indices().nth(most) {
        Some((end, _)) => {
            text.truncate(end);
            (text, true)
        }
        None => (text, false),
    }
}

/// Firefox finds no control at the first question about a place. It starts to
/// collect them only then.
const AGAIN: usize = 3;

pub(in crate::live) fn look(socket: &Path, w: &Wanted, gone: impl Fn() -> bool) -> Page {
    let mut page = Page::default();
    let wait = if w.address { w.patience.max(400) } else { 400 };
    let end = Instant::now() + Duration::from_millis(wait);
    let mut again = 0;
    while !gone() && Instant::now() < end {
        let left = end.saturating_duration_since(Instant::now()).as_millis() as u64;
        let mut found = Page::default();
        let read = timed(left, async {
            let bus = Bus::connect(socket).await?;
            let peer = bus.peer(w.pid).await?.ok_or("not there")?;
            let frames = bus.frames(&peer, w).await?;
            if let [frame] = frames.as_slice() {
                for &at in &w.at {
                    found.spots.push(bus.spot(&peer, frame, w, at).await.ok());
                }
                if w.focus {
                    found.focus = bus.focused(&peer, frame, w).await.ok();
                }
            }
            let mut urls = vec![];
            for frame in frames.iter().filter(|_| w.address) {
                bus.addresses(&peer, frame, &mut urls, &mut found).await?;
            }
            if w.address && found.web {
                bus.bubbles(&peer, &frames, &mut found).await?;
            }
            // A field, for example, had a name or a text that is too long.
            found.unsure |= bus.missed();
            Ok(urls)
        });
        if read.is_none() && page.answered {
            // The answer before this one still counts. A page that loads gives
            // its window another title, and has no address until then.
            if !(w.address && w.browser) || page.urls.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
            continue;
        }
        page = found;
        page.answered = read.is_some();
        page.urls = read.filter(|u| !u.is_empty());
        let found = |s: &Option<Spot>| {
            s.as_ref()
                .is_some_and(|s| s.field() || !s.label().is_empty())
        };
        if w.browser && page.answered && !page.spots.iter().all(found) && again < AGAIN {
            again += 1;
            std::thread::sleep(Duration::from_millis(80));
            continue;
        }
        // An app that is no browser has no address to wait for.
        let done = page.urls.is_some() || page.answered && !(w.address && w.browser);
        if done && !page.unsure && !page.held || w.address && w.patience == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    page.shell = shell(w.pid);
    page
}

/// What the listener of a browser tells Core.
#[derive(Debug, PartialEq)]
pub(in crate::live) enum Heard {
    /// The addresses of the pages in frames that the browser just added.
    Sites(Vec<String>),
    /// The browser added more than Core can read, or a read took too long.
    /// Its pages count as unsure until no task is left.
    Unsure,
    /// The listener has read everything that came in.
    Ready,
    /// The listener ended.
    Gone,
}

#[derive(Default)]
struct Shared {
    stopped: bool,
    /// Nobody has said yet that the events will come.
    starts: bool,
    socket: Option<Socket>,
    /// Since when events wait to be read.
    behind: Option<Instant>,
}

/// Lets a watch go when Core drops it.
pub(in crate::live) struct Stop(Arc<std::sync::Mutex<Shared>>);

impl Stop {
    /// How long events from the browser have waited to be read.
    pub(in crate::live) fn behind(&self) -> Duration {
        let Ok(held) = self.0.lock() else {
            return Duration::ZERO;
        };
        if held.starts {
            return Duration::MAX;
        }
        held.behind.map_or(Duration::ZERO, |t| t.elapsed())
    }

    #[cfg(test)]
    pub(in crate::live) fn late(&self, since: Option<Instant>) {
        self.0.lock().unwrap().behind = since;
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        if let Ok(mut held) = self.0.lock() {
            held.stopped = true;
            if let Some(socket) = held.socket.take() {
                let _ = socket.get_ref().shutdown(std::net::Shutdown::Both);
            }
        }
    }
}

const REGISTRY: &str = "org.a11y.atspi.Registry";
const REGISTRY_PATH: &str = "/org/a11y/atspi/registry";
const ADDED: &str = "object:children-changed:add";

/// More bytes than this waiting at once means the listener fell behind.
const BACKLOG: usize = 512 * 1024;
/// The most additions in one batch or in one second, and the most places
/// they go into in one batch. A page that adds more all the time keeps
/// Firefox so busy that it tells about a frame only after it showed it.
const ADDS: usize = 2000;
const PARENTS: usize = 64;
/// The most frames and pages that one addition may hold.
const INSIDE: usize = 32;
/// The longest time events may wait before the pages count as unsure.
const LATE: Duration = Duration::from_secs(1);
/// The longest time until the registry and the bus say that events will come.
const START: Duration = Duration::from_secs(3);
/// The longest time for one read.
const READ: Duration = Duration::from_millis(400);
/// How long a frame may show without a page before the pages count as
/// unsure. Firefox puts the page of another site in a frame a little later.
const EMPTY: Duration = Duration::from_millis(300);
/// The same for a frame that does not show, so that no picture has it. Firefox
/// loads the page for the next new tab in one.
const HIDDEN: Duration = Duration::from_secs(5);

/// A frame that has no page yet.
struct Pageless {
    frame: String,
    since: Instant,
    /// When it showed first.
    shown: Option<Instant>,
}

/// Firefox can show a frame for a moment, too short for any look to find it.
/// It still tells about every frame it adds. So while a task sees the
/// browser, Core listens and reads the address of each one at once.
/// `found` gets what the listener learns, and false from it ends the watch.
/// It always gets `Heard::Gone` last.
pub(in crate::live) fn watch(
    socket: Box<dyn FnOnce() -> Option<PathBuf> + Send>,
    pid: u32,
    found: impl Fn(Heard) -> bool + Send + 'static,
) -> Option<Stop> {
    let stop = Stop(Arc::default());
    let held = stop.0.clone();
    // Until it listens it hears nothing.
    held.lock().ok()?.starts = true;
    std::thread::Builder::new()
        .name("live-watch".into())
        .spawn(move || {
            let heard = socket().map(|path| async_io::block_on(listen(&path, pid, &held, &found)));
            // Neither the app nor Core ended it, so the app goes on and
            // nobody listens.
            let stopped = held.lock().is_ok_and(|held| held.stopped);
            if !stopped && !matches!(heard, Some(Ok(()))) {
                found(Heard::Unsure);
            }
            // Close the connection that listened. Open but unread, it
            // would make the bus daemon keep every event the page sends.
            if let Ok(mut held) = held.lock() {
                held.behind = None;
                held.starts = false;
                if let Some(socket) = held.socket.take() {
                    let _ = socket.get_ref().shutdown(std::net::Shutdown::Both);
                }
            }
            found(Heard::Gone);
        })
        .ok()?;
    Some(stop)
}

async fn listen(
    path: &Path,
    pid: u32,
    held: &std::sync::Mutex<Shared>,
    found: &impl Fn(Heard) -> bool,
) -> Result<()> {
    let ears = Bus::connect(path).await?;
    let mut bus = Bus::connect(path).await?;
    {
        let mut held = held.lock().map_err(|_| "lock")?;
        if held.stopped {
            return Ok(());
        }
        held.socket = Some(ears.socket.clone());
    }
    // An app can join the bus a moment after its window opened, and be there
    // twice for a moment.
    let begun = Instant::now();
    let peer = loop {
        let found = bus.peer(pid).await;
        if let Ok(Some(peer)) = found {
            break peer;
        }
        if begun.elapsed() > START || held.lock().map_err(|_| "lock")?.stopped {
            return Err(found.err().unwrap_or("not there".into()));
        }
        Timer::after(Duration::from_millis(80)).await;
    };
    // An app sends only the events that someone asked the registry for. The
    // registry forgets them when the connection that asked goes, so the one
    // that lives as long as the watch asks. The replies come between the
    // events.
    let event = (ADDED, Vec::<String>::new(), peer.as_str());
    let register = ears.send(REGISTRY, REGISTRY_PATH, REGISTRY, "RegisterEvent", &event);
    let register = register.await?;
    let rule = format!(
        "type='signal',sender='{peer}',interface='org.a11y.atspi.Event.Object',member='ChildrenChanged'"
    );
    let events = ears.send(DBUS, PATH, DBUS, "AddMatch", &rule).await?;
    let gone = format!(
        "type='signal',sender='{DBUS}',interface='{DBUS}',member='NameOwnerChanged',arg0='{peer}'"
    );
    let gone = ears.send(DBUS, PATH, DBUS, "AddMatch", &gone).await?;
    let (mut replies, begun) = (vec![register, events, gone], Instant::now());
    let mut inbox = Inbox::default();
    let mut read_at = Instant::now();
    // Frames without a page yet, and since when.
    let mut empty: Vec<Pageless> = vec![];
    // Additions in the second that began then.
    let (mut second, mut rate) = (Instant::now(), 0);
    loop {
        // An event that waits came after the last read began.
        let mut since = read_at;
        if inbox.fill(&ears.socket, false).await? == 0 && !inbox.whole() {
            // Everything that came in is read: Core may show pictures again.
            let late = held.lock().map_err(|_| "lock")?.behind.take();
            if late.is_some_and(|t| t.elapsed() >= Duration::from_millis(100))
                && !found(Heard::Ready)
            {
                return Ok(());
            }
            if empty.is_empty() && replies.is_empty() {
                inbox.fill(&ears.socket, true).await?;
            } else {
                // Look at the frames without a page again soon, and do not
                // wait for a reply without an end.
                let tick = async {
                    Timer::after(Duration::from_millis(50)).await;
                    Ok(0)
                };
                future::or(inbox.fill(&ears.socket, true), tick).await?;
            }
            since = Instant::now();
        }
        read_at = Instant::now();
        held.lock().map_err(|_| "lock")?.behind = Some(since);
        let mut added: Vec<(String, Vec<String>)> = vec![];
        let mut count = 0;
        let mut over = inbox.len() > BACKLOG || since.elapsed() > LATE;
        over |= !replies.is_empty() && begun.elapsed() > START;
        while let Some(m) = inbox.next(&ears.socket).await? {
            let h = m.header();
            if h.message_type() != Type::Signal {
                let waits = replies.len();
                replies.retain(|r| h.reply_serial() != Some(*r));
                // After a no it would never hear of a new page.
                over |= replies.len() < waits && h.message_type() == Type::Error;
                if waits > 0 && replies.is_empty() && !over {
                    held.lock().map_err(|_| "lock")?.starts = false;
                    if !found(Heard::Ready) {
                        return Ok(());
                    }
                }
                continue;
            }
            let member = h.member().map(|m| m.to_string()).unwrap_or_default();
            if h.sender().is_some_and(|s| s.as_str() == DBUS) && member == "NameOwnerChanged" {
                let Ok((name, _, owner)) = m.body().deserialize::<(String, String, String)>()
                else {
                    continue;
                };
                if name == peer && owner.is_empty() {
                    return Ok(());
                }
                continue;
            }
            if h.sender().is_none_or(|s| s.as_str() != peer) || member != "ChildrenChanged" {
                continue;
            }
            let Some(parent) = h.path().map(|p| p.to_string()) else {
                continue;
            };
            type Event = (
                String,
                i32,
                i32,
                zbus::zvariant::OwnedValue,
                HashMap<String, zbus::zvariant::OwnedValue>,
            );
            let Ok((kind, _, _, child, _)) = m.body().deserialize::<Event>() else {
                continue;
            };
            let Ok((owner, child)) = <(String, OwnedObjectPath)>::try_from(child) else {
                continue;
            };
            if !kind.starts_with("add") || !(owner.is_empty() || owner == peer) {
                continue;
            }
            count += 1;
            if second.elapsed() > Duration::from_secs(1) {
                (second, rate) = (Instant::now(), 0);
            }
            rate += 1;
            over |= count > ADDS || rate > ADDS;
            if over {
                continue;
            }
            let full = added.len() >= PARENTS;
            match added.iter_mut().find(|(p, _)| *p == parent) {
                Some((_, children)) if children.len() < 2 => children.push(child.to_string()),
                Some(_) => {}
                None if full => over = true,
                None => added.push((parent, vec![child.to_string()])),
            }
        }
        if over {
            // Core can't keep up with this page. Its pages count as unsure,
            // and the browser stops sending events.
            found(Heard::Unsure);
            let _ = ears
                .send(REGISTRY, REGISTRY_PATH, REGISTRY, "DeregisterEvent", &ADDED)
                .await;
            return Ok(());
        }
        let mut urls = vec![];
        let mut unsure = false;
        let again = std::mem::take(&mut empty);
        let mut reads: Vec<(&str, Option<&Pageless>)> =
            again.iter().map(|e| (e.frame.as_str(), Some(e))).collect();
        for (parent, children) in &added {
            // One addition is read by itself. Several are read from the
            // place they went into, which holds them all.
            let what = match children.as_slice() {
                [child] => child,
                _ => parent,
            };
            reads.push((what, None));
        }
        for (what, first) in reads {
            if since.elapsed() > LATE {
                unsure = true;
                break;
            }
            let read = future::or(async { Some(bus.added(&peer, what).await) }, async {
                Timer::after(READ).await;
                None
            })
            .await;
            let late = read.is_none();
            match read {
                Some(Ok((found, whole, pageless))) => {
                    urls.extend(found);
                    unsure |= !whole;
                    for (frame, shows) in pageless {
                        let same = first.filter(|_| frame == what);
                        let since = same.map_or_else(Instant::now, |e| e.since);
                        let shown = same.and_then(|e| e.shown);
                        let shown = shown.or_else(|| shows.then(Instant::now));
                        let long = since.elapsed() > HIDDEN
                            || shows && shown.is_some_and(|t| t.elapsed() > EMPTY);
                        if long || empty.len() >= INSIDE {
                            unsure = true;
                        } else if !empty.iter().any(|e| e.frame == frame) {
                            empty.push(Pageless {
                                frame,
                                since,
                                shown,
                            });
                        }
                    }
                }
                // A frame that went before it had a page showed something
                // that Core never read.
                Some(Err(_)) if first.is_some() => unsure = true,
                // Gone already.
                Some(Err(_)) | None => {}
            }
            unsure |= late || bus.missed();
            // A reply that comes late would confuse the next question, so the
            // next one gets a line of its own.
            if late || bus.broken() {
                match Bus::connect(path).await {
                    Ok(new) => bus = new,
                    Err(e) => {
                        found(Heard::Unsure);
                        return Err(e);
                    }
                }
            }
        }
        if unsure && !found(Heard::Unsure) || !urls.is_empty() && !found(Heard::Sites(urls)) {
            return Ok(());
        }
    }
}

/// Messages from a socket, cut into whole frames without waiting for more.
#[derive(Default)]
struct Inbox(Vec<u8>);

impl Inbox {
    fn len(&self) -> usize {
        self.0.len()
    }

    /// A whole message is there.
    fn whole(&self) -> bool {
        let head = self.0.get(..16).and_then(|h| <&[u8; 16]>::try_from(h).ok());
        head.and_then(length).is_some_and(|n| self.0.len() >= n)
    }

    /// Takes what came in, up to `BACKLOG` bytes and a little. `wait` waits
    /// for the first bytes.
    async fn fill(&mut self, s: &Socket, wait: bool) -> Result<usize> {
        use std::io::Read;
        let mut chunk = [0u8; 16384];
        let mut got = 0;
        if wait {
            let n = s.read_with(|mut io| io.read(&mut chunk)).await?;
            if n == 0 {
                return Err("closed".into());
            }
            self.0.extend_from_slice(&chunk[..n]);
            got += n;
        }
        while self.0.len() <= BACKLOG {
            match s.get_ref().read(&mut chunk) {
                Ok(0) => return Err("closed".into()),
                Ok(n) => {
                    self.0.extend_from_slice(&chunk[..n]);
                    got += n;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(got)
    }

    /// The next whole message, if one is there.
    async fn next(&mut self, s: &Socket) -> Result<Option<Message>> {
        let Some(head) = self.0.get(..16).and_then(|h| <&[u8; 16]>::try_from(h).ok()) else {
            return Ok(None);
        };
        let n = length(head).ok_or("size")?;
        if self.0.len() < n {
            return Ok(None);
        }
        // zbus takes this one message from the buffer and reads nothing.
        let m = s
            .clone()
            .receive_message(0, &mut self.0, &mut vec![])
            .await?;
        if m.header().unix_fds().unwrap_or(0) != 0 {
            return Err("fd".into());
        }
        Ok(Some(m))
    }
}

type Added = (Vec<String>, bool, Vec<(String, bool)>);

impl Bus {
    /// The addresses of the pages in something that the app just added, at
    /// every depth, and false if it holds more than Core reads. Then the
    /// frames without a page, and whether each of them shows.
    async fn added(&self, peer: &str, path: &str) -> Result<Added> {
        let role: u32 = self.call(peer, path, ACCESS, "GetRole", &()).await?;
        let (mut frames, mut pages) = (vec![], vec![]);
        if PAGES.contains(&role) {
            pages.push(path.to_string());
        } else {
            if role == FRAME {
                frames.push(path.to_string());
            }
            // It fails for something that is gone already.
            if let Ok(inside) = self.matches(peer, path, &[FRAME], false).await {
                frames.extend(inside);
            }
        }
        // Firefox's search stops at a page, so each page is searched for
        // the frames in it, down to a page in a frame in a frame.
        let (mut f, mut p, mut read) = (0, 0, 0);
        let (mut urls, mut pageless) = (vec![], vec![]);
        while f < frames.len() || p < pages.len() {
            read += 1;
            if read > INSIDE {
                return Ok((urls, false, pageless));
            }
            if f < frames.len() {
                if let Ok(children) = self.children(peer, &frames[f]).await {
                    if children.is_empty() {
                        let node = self.node(peer, &frames[f]).await;
                        let shows = !node.is_ok_and(|n| !n.visible());
                        pageless.push((frames[f].clone(), shows));
                    }
                    for child in children {
                        if !pages.contains(&child) {
                            pages.push(child);
                        }
                    }
                }
                f += 1;
                continue;
            }
            let page = &pages[p];
            if let Ok(url) = self.address(peer, page).await {
                urls.push(url);
            }
            if let Ok(inside) = self.matches(peer, page, &[FRAME], false).await {
                for frame in inside {
                    if !frames.contains(&frame) {
                        frames.push(frame);
                    }
                }
            }
            p += 1;
        }
        Ok((urls, true, pageless))
    }
}

impl Bus {
    async fn name(&self, peer: &str, path: &str) -> Result<String> {
        let name: zbus::zvariant::OwnedValue = self
            .call(peer, path, PROPS, "Get", &(ACCESS, "Name"))
            .await?;
        Ok(String::try_from(name)?)
    }

    async fn node(&self, peer: &str, path: &str) -> Result<Node> {
        let role = self.call(peer, path, ACCESS, "GetRole", &()).await?;
        let bits: Vec<u32> = self.call(peer, path, ACCESS, "GetState", &()).await?;
        Ok(Node {
            role: Some(role),
            bits: bits.first().copied(),
            ..Default::default()
        })
    }

    async fn children(&self, peer: &str, path: &str) -> Result<Vec<String>> {
        Ok(self.offspring(peer, path).await?.0)
    }

    /// The children, and whether another process shows something in here.
    async fn offspring(&self, peer: &str, path: &str) -> Result<(Vec<String>, bool)> {
        let list: Vec<(String, OwnedObjectPath)> =
            self.call(peer, path, ACCESS, "GetChildren", &()).await?;
        let own = |owner: &str| owner.is_empty() || owner == peer;
        let all = list.len();
        let mine: Vec<_> = list.into_iter().filter(|(owner, _)| own(owner)).collect();
        let others = mine.len() < all;
        let paths = mine.into_iter().map(|(_, path)| path.to_string());
        Ok((paths.filter(|p| p.len() <= 256).collect(), others))
    }

    /// Everything with one of these roles below this one, in one call.
    async fn matches(
        &self,
        peer: &str,
        path: &str,
        roles: &[u32],
        showing: bool,
    ) -> Result<Vec<String>> {
        let mut bits = [0u32; 4];
        for role in roles {
            bits[*role as usize / 32] |= 1 << (role % 32);
        }
        let bits: Vec<i32> = bits.iter().map(|b| *b as i32).collect();
        let state = if showing { Node::SHOWING as i32 } else { 0 };
        const ALL: i32 = 1;
        const ANY: i32 = 2;
        let none = HashMap::<&str, &str>::new();
        let no_interface: &[&str] = &[];
        let rule = (
            &[state, 0][..],
            ALL,
            none,
            ALL,
            bits,
            ANY,
            no_interface,
            ALL,
            false,
        );
        let in_order = 1u32;
        let body = (rule, in_order, MANY as i32, true);
        let found: Vec<(String, OwnedObjectPath)> = self
            .call(peer, path, "org.a11y.atspi.Collection", "GetMatches", &body)
            .await?;
        let own = |owner: &str| owner.is_empty() || owner == peer;
        let mine = found.into_iter().filter(|(owner, _)| own(owner));
        Ok(mine
            .map(|(_, path)| path.to_string())
            .filter(|p| p.len() <= 256)
            .collect())
    }

    /// Chromium draws some popups into its window, such as that of an
    /// extension or the preview of another tab. They show as windows of their
    /// own without a name, and Chromium often calls them hidden. Their pages
    /// count as frames of the window. A dialog without a page makes it
    /// unsure. Anything else without a page holds the picture until it goes.
    async fn bubbles(&self, peer: &str, windows: &[String], found: &mut Page) -> Result<()> {
        let roots = self.children(peer, ROOT).await?;
        found.unsure |= roots.len() > BUBBLES;
        for path in roots.into_iter().take(BUBBLES) {
            if windows.contains(&path) {
                continue;
            }
            let node = self.node(peer, &path).await?;
            // Another window of the browser has its title. Its own pictures
            // ask for it.
            if node.role == Some(23) && !self.name(peer, &path).await?.trim().is_empty() {
                continue;
            }
            let pages = self.matches(peer, &path, PAGES, false).await?;
            if pages.is_empty() {
                if matches!(node.role, Some(2 | 16)) {
                    found.unsure = true;
                } else {
                    found.held = true;
                }
            }
            found.unsure |= pages.len() > 4;
            for page in pages.iter().take(4) {
                let url = self.address(peer, page).await?;
                found.frames.push(url);
            }
        }
        Ok(())
    }

    /// The windows of the app that have this title.
    async fn frames(&self, peer: &str, w: &Wanted) -> Result<Vec<String>> {
        let mut found = vec![];
        for path in self.children(peer, ROOT).await?.into_iter().take(32) {
            let name = eyes::title_of(&self.name(peer, &path).await?);
            if name == w.title && self.node(peer, &path).await?.visible() {
                found.push(path);
            }
        }
        if found.is_empty() {
            return Err("title".into());
        }
        Ok(found)
    }

    /// The address of each page that shows in this window, and of the frames
    /// in it.
    async fn addresses(
        &self,
        peer: &str,
        window: &str,
        urls: &mut Vec<String>,
        found: &mut Page,
    ) -> Result<()> {
        // Firefox and Chromium name the page of the open tab.
        let mut pages = self.open_tab(peer, window).await.unwrap_or_default();
        if pages.is_empty() {
            return self.walk(peer, window, urls, found).await;
        }
        found.web = true;
        let shown = self.matches(peer, window, &[82, 95], true).await?;
        found.unsure |= shown.len() >= MANY;
        let mut frames = vec![];
        for page in &pages {
            frames.extend(self.frames_of(peer, page, found).await?);
        }
        let new = |p: &&String, pages: &[String], frames: &[String]| {
            !pages.contains(p) && !frames.contains(p)
        };
        if shown.iter().any(|p| new(&p, &pages, &frames)) {
            // A frame that came or went, or a page in the sidebar.
            for page in &pages {
                frames.extend(self.frames_of(peer, page, found).await?);
            }
            for page in &shown {
                if new(&page, &pages, &frames) {
                    frames.extend(self.frames_of(peer, page, found).await?);
                    pages.push(page.clone());
                }
            }
        }
        for page in &pages {
            urls.push(self.address(peer, page).await?);
            let card = self.card(peer, page, found).await?;
            found.card |= card;
        }
        for path in frames {
            let url = self.address(peer, &path).await?;
            if !found.frames.contains(&url) {
                found.frames.push(url);
            }
        }
        Ok(())
    }

    async fn open_tab(&self, peer: &str, window: &str) -> Result<Vec<String>> {
        type Related = Vec<(u32, Vec<(String, OwnedObjectPath)>)>;
        let all: Related = self
            .call(peer, window, ACCESS, "GetRelationSet", &())
            .await?;
        let embeds = all.into_iter().filter(|(kind, _)| *kind == EMBEDS);
        let pages = embeds.flat_map(|(_, to)| to);
        Ok(pages
            .filter(|(owner, _)| owner.is_empty() || owner == peer)
            .map(|(_, path)| path.to_string())
            .filter(|p| p.len() <= 256 && !p.ends_with("/null"))
            .take(4)
            .collect())
    }

    /// The documents in the frames of this page, at every depth. A frame that
    /// shows and has none yet is still loading.
    async fn frames_of(&self, peer: &str, page: &str, found: &mut Page) -> Result<Vec<String>> {
        let mut all = self.matches(peer, page, PAGES, false).await?;
        let frames = self.matches(peer, page, &[FRAME], false).await?;
        found.unsure |= all.len() >= MANY || frames.len() >= MANY;
        for frame in frames {
            let (inside, others) = self.offspring(peer, &frame).await?;
            found.unsure |= others || inside.is_empty() && self.node(peer, &frame).await?.visible();
            all.extend(inside);
        }
        all.sort();
        all.dedup();
        Ok(all)
    }

    async fn address(&self, peer: &str, page: &str) -> Result<String> {
        let document = "org.a11y.atspi.Document";
        let ask = |name: &'static str| async move {
            self.call::<String>(peer, page, document, "GetAttributeValue", &name)
                .await
        };
        // Firefox has the first name for it, Chromium the second.
        let url = match ask("DocURL").await {
            Ok(url) if !url.is_empty() => url,
            first => match ask("URI").await {
                Ok(url) => url,
                Err(_) => first?,
            },
        };
        Ok(cut(url, 8193).0)
    }

    /// Whether the page or a frame in it asks for a bank card or a code.
    /// More fields than Core reads make the page unsure.
    async fn card(&self, peer: &str, page: &str, found: &mut Page) -> Result<bool> {
        let fields = self.matches(peer, page, HOLDS, false).await?;
        self.holds_card(peer, fields, found).await
    }

    async fn holds_card(&self, peer: &str, fields: Vec<String>, found: &mut Page) -> Result<bool> {
        use harmless::{card, fields_hold_card, plain};
        found.unsure |= fields.len() > FIELDS;
        let mut held = vec![];
        for path in fields.into_iter().take(FIELDS) {
            let name = self.name(peer, &path).await.unwrap_or_default();
            let more: HashMap<String, String> = self
                .call(peer, &path, ACCESS, "GetAttributes", &())
                .await
                .unwrap_or_default();
            let own = ["id", "html-input-name"]
                .iter()
                .filter_map(|k| more.get(*k));
            let names: Vec<_> = own
                .chain([&name])
                .map(|n| plain(&cut(n.clone(), LABEL).0))
                .collect();
            if names.iter().any(|n| card(n)) {
                return Ok(true);
            }
            // What it holds, but never what a password field holds. A field
            // for a phone number can hold a card number too.
            let role: Result<u32> = self.call(peer, &path, ACCESS, "GetRole", &()).await;
            if role.unwrap_or(40) == 40 {
                continue;
            }
            let value: String = self
                .call(peer, &path, TEXT, "GetText", &(0i32, -1i32))
                .await
                .unwrap_or_default();
            let names = names.into_iter().filter(|n| !n.is_empty()).collect();
            held.push((names, cut(value, LABEL).0));
        }
        Ok(fields_hold_card(&held))
    }

    /// The same for an app that has no such lists.
    async fn walk(
        &self,
        peer: &str,
        window: &str,
        urls: &mut Vec<String>,
        found: &mut Page,
    ) -> Result<()> {
        let mut queue = VecDeque::from([(window.to_owned(), false)]);
        let mut fields = vec![];
        for _ in 0..NODES {
            let Some((path, inside)) = queue.pop_front() else {
                found.card |= self.holds_card(peer, fields, found).await?;
                return Ok(());
            };
            let node = self.node(peer, &path).await?;
            let page = node.role.is_some_and(|r| matches!(r, 82 | 95));
            if page && !node.visible() {
                continue;
            }
            if page {
                found.web |= node.role == Some(95);
                let url = self.address(peer, &path).await?;
                if inside {
                    found.frames.push(url);
                } else {
                    urls.push(url);
                    if let Ok(frames) = self.frames_of(peer, &path, found).await {
                        for path in frames {
                            let url = self.address(peer, &path).await?;
                            found.frames.push(url);
                        }
                        let card = self.card(peer, &path, found).await?;
                        found.card |= card;
                        continue;
                    }
                }
            }
            if inside && node.role.is_some_and(|r| HOLDS.contains(&r)) {
                fields.push(path.clone());
            }
            // No page is inside a menu, a button or a text.
            if matches!(node.role, Some(29 | 33..=35 | 41..=43 | 48 | 61..=64 | 79))
                || path != window && !page && !node.children()
            {
                continue;
            }
            let (children, others) = self.offspring(peer, &path).await?;
            if others {
                // An app shows a web page through a process of its own.
                found.web = true;
                urls.push(String::new());
            }
            queue.extend(children.into_iter().map(|c| (c, inside || page)));
        }
        if urls.is_empty() {
            return Err("too many controls".into());
        }
        found.card |= self.holds_card(peer, fields, found).await?;
        found.unsure = true;
        Ok(())
    }

    /// The control under a place, or the text there if nothing around it can
    /// be pressed.
    async fn spot(&self, peer: &str, frame: &str, w: &Wanted, at: (f32, f32)) -> Result<Spot> {
        let mut path = self.hit(peer, frame, w, at).await?;
        let mut inner: Option<Spot> = None;
        for _ in 0..12 {
            let role: u32 = self.call(peer, &path, ACCESS, "GetRole", &()).await?;
            let end = path == frame || matches!(role, 23 | 69 | 75 | 82 | 95);
            if inner.is_none() || !end && seen::active(role) {
                let mut spot = self.read(peer, &path).await?;
                if end {
                    // The title of the page says nothing about this place.
                    spot.name.clear();
                }
                if spot.pressable() {
                    if !spot.entry() {
                        self.words(peer, &path).await?.tell(&mut spot);
                    }
                    return Ok(spot);
                }
                inner = Some(spot);
            }
            if end {
                break;
            }
            path = self.parent(peer, &path).await?;
        }
        inner.ok_or_else(|| "nothing there".into())
    }

    async fn hit(&self, peer: &str, frame: &str, w: &Wanted, at: (f32, f32)) -> Result<String> {
        let (x, y, width, height): Rect = self
            .call(peer, frame, COMPONENT, "GetExtents", &1u32)
            .await?;
        let size = w.size.as_ref().ok_or("no size")?;
        let view = size
            .viewport((x, y), (width, height))
            .ok_or("not this window")?;
        let spot = ((view.x + at.0) as i32, (view.y + at.1) as i32, 1u32);
        let (_, hit): (String, OwnedObjectPath) = self
            .call(peer, frame, COMPONENT, "GetAccessibleAtPoint", &spot)
            .await?;
        let path = hit.to_string();
        if path.ends_with("/null") || path.len() > 256 {
            return Err("nothing there".into());
        }
        Ok(path)
    }

    async fn parent(&self, peer: &str, path: &str) -> Result<String> {
        let parent: zbus::zvariant::OwnedValue = self
            .call(peer, path, PROPS, "Get", &(ACCESS, "Parent"))
            .await?;
        Ok(<(String, OwnedObjectPath)>::try_from(parent)?.1.to_string())
    }

    async fn read(&self, peer: &str, path: &str) -> Result<Spot> {
        let node = self.node(peer, path).await?;
        let role = node.role.unwrap_or_default();
        let (name, mut long) = cut(self.name(peer, path).await?, LABEL);
        let mut link = None;
        if role == 88 {
            let uri: Option<String> = self
                .maybe(peer, path, "org.a11y.atspi.Hyperlink", "GetURI", &0i32)
                .await?;
            // Nobody knows where the rest of a long one leads.
            link = uri.map(|mut uri| {
                while uri.len() > crate::live::sites::ADDRESS {
                    long = true;
                    uri.pop();
                }
                uri
            });
        }
        Ok(Spot {
            path: path.into(),
            name,
            shown: String::new(),
            inside: None,
            next: false,
            role,
            bits: node.bits.unwrap_or_default(),
            link,
            cut: long,
        })
    }

    /// The words in a control, in the order in which they show.
    async fn words(&self, peer: &str, top: &str) -> Result<Words> {
        let mut words = Words::default();
        let mut open = vec![Part::Node(top.into())];
        let mut left = INNER;
        while let Some(part) = open.pop() {
            let path = match part {
                Part::Node(path) => path,
                Part::Words(text) => {
                    words.show(&text);
                    continue;
                }
                Part::End(name, text, start) => {
                    words.end(&name, &text, start);
                    continue;
                }
            };
            if left == 0 || words.size > SHOWN {
                words.cut = true;
                break;
            }
            left -= 1;
            let name = match path == top {
                true => String::new(),
                false => self.name(peer, &path).await?,
            };
            // Never what a password field holds.
            let role: u32 = self.call(peer, &path, ACCESS, "GetRole", &()).await?;
            if role == 40 {
                words.show(&name);
                continue;
            }
            // Words that Core could not read may say "Buy".
            let text: Option<String> = self
                .maybe(peer, &path, TEXT, "GetText", &(0i32, -1i32))
                .await?;
            let text = text.unwrap_or_default();
            let inside = self.children(peer, &path).await?;
            let own: Vec<_> = text.split(PART).map(String::from).collect();
            let start = words.shown.len();
            if own.len() == inside.len() + 1 {
                // Firefox tells the words between the parts only here.
                open.push(Part::End(name, String::new(), start));
                let mut own = own.into_iter().rev();
                open.extend(own.next().map(Part::Words));
                for (path, text) in inside.into_iter().rev().zip(own) {
                    open.extend([Part::Node(path), Part::Words(text)]);
                }
            } else {
                open.push(Part::End(name, text.replace(PART, " "), start));
                open.extend(inside.into_iter().rev().map(Part::Node));
            }
        }
        Ok(words)
    }

    /// The field that gets the keys.
    async fn focused(&self, peer: &str, frame: &str, w: &Wanted) -> Result<Spot> {
        for path in &w.fields {
            if let Ok(spot) = self.read(peer, path).await {
                if spot.bits & seen::FOCUSED != 0 {
                    return Ok(spot);
                }
            }
        }
        let mut path = self
            .hit(peer, frame, w, w.caret.ok_or("no text cursor")?)
            .await?;
        for _ in 0..6 {
            let spot = self.read(peer, &path).await?;
            if spot.field() {
                return (spot.bits & seen::FOCUSED != 0)
                    .then_some(spot)
                    .ok_or_else(|| "another field".into());
            }
            path = self.parent(peer, &path).await?;
        }
        Err("no field".into())
    }
}

type Rect = (i32, i32, i32, i32);
