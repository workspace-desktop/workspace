//! Where Voice may not go. Core reads the address of a page from the app
//! itself and decides alone. It trusts no title, no page and no model here.
use super::{controls::bus::page::Page, *};
use serde::Deserialize;
use std::{collections::HashSet, sync::OnceLock};

const LIST: &str = include_str!("../../../workspace-settings/lib/voice-limits.json");

#[derive(Deserialize)]
struct Group {
    name: String,
    /// Stays on the list, whatever the owner wants.
    #[serde(default)]
    fixed: bool,
    apps: Vec<String>,
    sites: Vec<String>,
}

#[derive(Deserialize)]
struct Limits {
    never: Vec<Group>,
    ask: Vec<Group>,
}

fn limits() -> &'static Limits {
    static LIMITS: OnceLock<Limits> = OnceLock::new();
    // A test reads this file, so a broken one never ships.
    LIMITS.get_or_init(|| serde_json::from_str(LIST).expect("voice-limits.json"))
}

/// The group of an entry that the owner may take off the list.
pub(crate) fn removable(entry: &str) -> Option<&'static str> {
    let has = |g: &&Group| !g.fixed && g.apps.iter().chain(&g.sites).any(|e| e == entry);
    limits().never.iter().find(has).map(|g| g.name.as_str())
}

fn store() -> Option<std::path::PathBuf> {
    super::state_file("voice-allowed.json")
}

/// The shipped entries that the owner took off the list. A damaged file
/// takes off nothing.
pub(crate) fn taken_off() -> Vec<String> {
    let read = || {
        let file = std::fs::File::open(store()?).ok()?;
        let list = serde_json::from_reader(std::io::Read::take(file, 65536));
        list.ok()
    };
    let list: Vec<String> = read().unwrap_or_default();
    list.into_iter()
        .filter(|e| removable(e).is_some())
        .collect()
}

/// Only Core writes this file, after its own question. Never call this on the
/// compositor thread.
pub(crate) fn take_off(entry: &str, off: bool) -> std::io::Result<Vec<String>> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = taken_off();
    list.retain(|e| e != entry);
    if off {
        list.push(entry.into());
    }
    let file = store().ok_or(std::io::ErrorKind::NotFound)?;
    let dir = file.parent().ok_or(std::io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(dir)?;
    let new = file.with_extension("new");
    std::fs::write(&new, serde_json::to_vec(&list)?)?;
    std::fs::rename(new, file)?;
    Ok(list)
}

/// What the owner changed: entries of their own from `agent.live.never`, and
/// shipped ones they took off the list. Core keeps the second list itself,
/// because only its own question may add to it.
#[derive(Clone, Default, PartialEq)]
pub(super) struct Own {
    never: Vec<String>,
    allowed: Vec<String>,
}

impl Own {
    pub(super) fn new(live: &serde_json::Value, allowed: Vec<String>) -> Self {
        let items = live["never"].as_array().into_iter().flatten();
        Self {
            never: items
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_lowercase())
                .filter(|s| s.chars().count() > 1 && s.len() <= 128)
                .take(200)
                .collect(),
            allowed,
        }
    }

    pub fn set_allowed(&mut self, allowed: Vec<String>) {
        self.allowed = allowed;
    }

    /// The entry that keeps Voice out, unless the owner took it off the list.
    fn rule<'a>(
        &'a self,
        groups: &'a [Group],
        entries: impl Fn(&'a Group) -> &'a [String],
        fits: impl Fn(&str) -> bool,
    ) -> Option<&'a str> {
        let all = groups
            .iter()
            .flat_map(|g| entries(g).iter().map(|e| (g.fixed, e)));
        all.filter(|(fixed, e)| fits(e) && (*fixed || !self.allowed.contains(e)))
            .map(|(_, e)| e.as_str())
            .next()
    }

    pub fn bans_app(&self, app: &str) -> bool {
        let fits = |e: &str| app_fits(app, e);
        self.never.iter().any(|e| fits(e))
            || self.rule(&limits().never, |g| &g.apps, fits).is_some()
    }

    /// For a browser that does not give its address.
    fn bans_title(&self, title: &str) -> bool {
        let title = title.to_lowercase();
        title
            .split(|c: char| !c.is_alphanumeric() && c != '-')
            .filter(|w| w.len() > 3)
            .any(|w| self.bans_site(w) || self.bans_site(&format!("{w}.com")))
    }

    pub fn bans_link(&self, url: &str) -> bool {
        matches!(site(url), Site::Host(h) if self.bans_site(&h))
    }

    fn bans_site(&self, host: &str) -> bool {
        let fits = |e: &str| site_fits(host, e);
        self.never.iter().any(|e| fits(e))
            || self.rule(&limits().never, |g| &g.sites, fits).is_some()
    }
}

fn letters(s: &str) -> String {
    let s = s.chars().filter(|c| c.is_alphanumeric());
    s.flat_map(char::to_lowercase).collect()
}

/// A title without its numbers, because those only count something.
fn words(title: &str) -> String {
    title.chars().filter(|c| c.is_alphabetic()).collect()
}

/// "keepass" fits "org.keepassxc.KeePassXC". A short name has to be a whole
/// part, so "element" does not fit an app called "Elementary".
fn app_fits(app: &str, entry: &str) -> bool {
    let wanted = letters(entry);
    let parts = || app.split(|c: char| !c.is_alphanumeric()).map(letters);
    !wanted.is_empty()
        && if wanted.len() >= 8 || entry.contains(['.', '-']) {
            letters(app).contains(&wanted)
        } else {
            parts().any(|p| p == wanted || wanted.len() > 5 && p.starts_with(&wanted))
                || parts().any(|p| p.strip_suffix("desktop") == Some(&wanted))
        }
}

/// "paypal.com" is this site and all below it. "paypal" is a name anywhere in
/// the address, and "*bank" also the end of one.
fn site_fits(host: &str, entry: &str) -> bool {
    let host = name_only(host);
    if let Some(end) = entry.strip_prefix('*') {
        return host
            .split('.')
            .any(|l| l.ends_with(end) || l.starts_with(&format!("{end}-")));
    }
    if entry.contains('.') {
        let below = host.strip_suffix(entry);
        return below.is_some_and(|b| b.is_empty() || b.ends_with('.'))
            || host.starts_with(&format!("{entry}."));
    }
    host.split(['.', '-']).any(|l| l == entry)
}

/// Apps that show no web page: Workspace's own, terminals, and a few file
/// managers, editors and viewers. Every other app can have a web view whose
/// page Core can't read.
pub(super) fn plain(app: &str) -> bool {
    const APPS: &str = "org.gnome.nautilus nautilus nemo thunar org.kde.dolphin pcmanfm \
        pcmanfm-qt caja com.system76.cosmicfiles org.gnome.texteditor org.gnome.gedit gedit \
        org.xfce.mousepad mousepad org.kde.kwrite com.system76.cosmicedit \
        org.gnome.calculator gnome-calculator org.kde.kcalc org.gnome.loupe org.gnome.eog eog \
        org.gnome.systemmonitor gnome-system-monitor";
    let lower = app.to_ascii_lowercase();
    lower.starts_with("org.workspacedesktop.")
        || APPS.split_whitespace().any(|a| a == lower)
        || super::hands::terminal_id(app)
}

/// A terminal title that names a program for passwords, mail or web pages.
/// Terminals put the command that runs into their title. tmux adds marks
/// such as "pass*", so anything but letters, digits, '-' and '_' splits.
/// Plain text editors. They show whatever file is open, and their title
/// names it.
fn editor(app: &str) -> bool {
    const NAMES: &str = "gedit texteditor mousepad kwrite kate xed pluma featherpad";
    let lower = app.to_ascii_lowercase();
    matches!(lower.as_str(), "gnome-text-editor" | "org.x.editor")
        || lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|p| NAMES.split_whitespace().any(|n| n == p))
}

/// A title that names a file that usually holds secrets.
fn secret_file(title: &str) -> bool {
    let lower = title.to_lowercase();
    if lower.contains(".docker/config.json")
        || lower.contains("config.json") && lower.contains(".docker")
    {
        return true;
    }
    let words = lower.split(|c: char| c.is_whitespace() || "/\\()[]\"',:;".contains(c));
    words.map(|w| w.trim_start_matches(['*', '•'])).any(|w| {
        w.starts_with(".env")
            || w.ends_with(".pem")
            || w.ends_with(".key")
            || w.ends_with(".kdbx")
            || w.starts_with("id_rsa")
            || w.starts_with("id_ed25519")
            || w.starts_with("credentials")
            || w.starts_with("secrets")
            || matches!(w, ".netrc" | ".pgpass" | ".npmrc" | ".pypirc" | "auth.json")
    })
}

fn runs_secret(title: &str) -> bool {
    const PROGRAMS: &str = "pass gopass passage op bw rbw lpass keepassxc-cli kpcli ssh-add gpg \
        gpg2 pinentry 1password bitwarden vault secret-tool sops age password-store mutt \
        neomutt aerc alpine pine mailx himalaya lynx w3m links elinks browsh";
    let lower = title.to_lowercase();
    let mut words = lower.split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_')));
    words.any(|w| PROGRAMS.split_whitespace().any(|p| p == w))
}

/// Mail and messengers: Voice reads there after a question and sends nothing.
pub(super) fn reads_only(app: &str, host: Option<&str>) -> bool {
    limits().ask.iter().any(|g| {
        g.apps.iter().any(|e| app_fits(app, e))
            || host.is_some_and(|h| g.sites.iter().any(|e| site_fits(h, e)))
    })
}

pub(crate) fn browser(app: &str) -> bool {
    const NAMES: &str = "librewolf zen waterfox floorp chromium chrome brave vivaldi opera \
        edge epiphany falkon konqueror mullvad helium thorium navigator seamonkey icecat \
        ladybird dia comet min nyxt angelfish midori palemoon basilisk surf luakit \
        electron steam crx webapp";
    let lower = app.to_lowercase();
    // The store of Steam is a browser. A game that it starts is none.
    let mut names = lower.split(|c: char| !c.is_alphanumeric());
    !lower.starts_with("steam_app_")
        && names.any(|p| {
            NAMES.split_whitespace().any(|n| n == p)
                || p.starts_with("firefox")
                || p.ends_with("browser") && p != "filebrowser"
                || p.starts_with("torbrowser")
        })
        || listed(app, |e| e.search.web_browser)
}

/// An app whose steps get one question for all of them.
pub(super) fn game(app: &str) -> bool {
    let lower = app.to_lowercase();
    !browser(app)
        && (lower.starts_with("steam_app_")
            || lower.starts_with("minecraft")
            || listed(app, |e| e.search.game))
}

fn listed(app: &str, fits: impl Fn(&crate::appsearch::AppEntry) -> bool) -> bool {
    crate::appsearch::all_entries().iter().any(|(id, entry)| {
        let id = id.strip_suffix(".desktop").unwrap_or(id);
        app.eq_ignore_ascii_case(id) && fits(entry)
    })
}

/// Pages that only list links to other sites.
fn finds(host: &str) -> bool {
    let name = host.strip_prefix("www.").unwrap_or(host);
    matches!(
        name,
        "google.com"
            | "google.de"
            | "google.co.uk"
            | "duckduckgo.com"
            | "html.duckduckgo.com"
            | "bing.com"
            | "ecosia.org"
            | "startpage.com"
            | "search.brave.com"
            | "qwant.com"
    )
}

/// The address of a page, as the app gave it to Core.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Site {
    Host(String),
    /// An empty tab or an error page.
    Empty,
    /// Settings, saved passwords and other pages of the browser itself.
    Inside,
    File,
    Unknown,
    /// A frame inside the page from a site that is closed, or that has mail.
    /// Other frames need no note, because the page itself asked already.
    Frame(String),
    /// The page asks for a bank card or a one-time code.
    Card,
    /// The browser draws something into the window that has no page, such as
    /// the preview of another tab. Pictures wait until it is gone.
    Held,
}

/// The longest address that Core looks at.
pub(super) const ADDRESS: usize = 8192;

pub(crate) fn site(url: &str) -> Site {
    if url.len() > ADDRESS {
        return Site::Unknown;
    }
    let lower = url.trim().to_lowercase();
    const EMPTY: &str = "about:blank about:home about:newtab about:privatebrowsing about:welcome \
        about:neterror about:certerror about:sessionrestore chrome://newtab chrome://new-tab-page \
        chrome-error://chromewebdata";
    let page = lower.split(['?', '#']).next().unwrap_or_default();
    if EMPTY
        .split_whitespace()
        .any(|e| page.trim_end_matches('/') == e)
    {
        return Site::Empty;
    }
    let scheme = lower.split(':').next().unwrap_or_default();
    if matches!(
        scheme,
        "about"
            | "chrome"
            | "resource"
            | "moz-extension"
            | "chrome-extension"
            | "devtools"
            | "edge"
            | "brave"
            | "vivaldi"
            | "opera"
            | "view-source"
    ) {
        return Site::Inside;
    }
    if lower.starts_with("file:///") {
        return Site::File;
    }
    let Some(rest) = ["https://", "http://"]
        .iter()
        .find_map(|p| lower.strip_prefix(p))
    else {
        return Site::Unknown;
    };
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    // Whatever stands before "@" is no address, however it looks.
    let host = rest[..end].rsplit('@').next().unwrap_or_default();
    let host = host.trim_end_matches('.');
    let ok = !host.is_empty()
        && host.len() <= 260
        && host
            .chars()
            .all(|c| c.is_alphanumeric() || ".-:[]_".contains(c));
    let path = &rest[end..];
    if ok
        && owner(host) == "reddit.com"
        && (path.starts_with("/chat") || path.starts_with("/message"))
    {
        Site::Host("chat.reddit.com".into())
    } else if ok {
        Site::Host(host.into())
    } else {
        Site::Unknown
    }
}

/// Without the port, which changes nothing about whose site it is.
fn name_only(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) && !name.ends_with(':') => {
            name
        }
        _ => host,
    }
}

/// The part of an address that somebody owns. Everything before it is free
/// to choose, as in "booking.com.evil.example".
fn owner(host: &str) -> &str {
    const SHARED: &str =
        "github.io gitlab.io pages.dev workers.dev vercel.app netlify.app web.app \
        firebaseapp.com herokuapp.com blogspot.com myshopify.com azurewebsites.net cloudfront.net \
        amazonaws.com wordpress.com wixsite.com onrender.com fly.dev codeberg.page surge.sh";
    let numbers = host.chars().all(|c| c.is_ascii_digit() || ".:".contains(c));
    let labels: Vec<_> = name_only(host).split('.').collect();
    if numbers || host.starts_with('[') || labels.len() < 3 {
        return host;
    }
    let n = labels.len();
    let country = labels[n - 1].len() == 2 && labels[n - 2].len() <= 3
        || matches!(labels[n - 1], "uk" | "jp" | "nz") && labels[n - 2].len() <= 4;
    let last = format!("{}.{}", labels[n - 2], labels[n - 1]);
    let keep = 2 + usize::from(country || SHARED.split_whitespace().any(|s| s == last));
    let skip: usize = labels[..n - keep].iter().map(|l| l.len() + 1).sum();
    &host[skip..]
}

/// What Core knows about the pages on the screen, for this login. All times
/// are on CLOCK_MONOTONIC, like those of the pictures.
#[derive(Default)]
pub(crate) struct Sites {
    pub(super) own: Own,
    /// What the owner agreed to, and what they turned down.
    agreed: HashSet<String>,
    refused: HashSet<String>,
    known: HashMap<String, Known>,
    /// Apps with another name that showed a web page.
    web: HashSet<String>,
    /// Windows of other apps.
    looked: HashMap<String, Looked>,
    /// Hidden screens that Core made for Voice. The browser there is new and
    /// signed in nowhere.
    private: HashSet<String>,
    /// Windows that showed a closed site while a task ran. They stay closed
    /// until no task is left, because a page can show it for a moment only.
    closed: HashSet<String>,
    /// Windows of a browser that added more than Core could read while a
    /// task ran. Their pages count as unsure until no task is left.
    unsure: HashSet<String>,
    /// Whether the process of a window looked like a terminal. None if Core
    /// could not tell.
    shells: HashMap<String, Option<bool>>,
    /// Most tests are not about apps that Core cannot read.
    #[cfg(test)]
    pub(super) trusting: bool,
}

struct Looked {
    title: String,
    /// The app said what it shows.
    answered: bool,
    /// A picture from this time on needs another look.
    next: u64,
}

struct Known {
    title: String,
    /// More than one if the browser shows a second page beside the first.
    sites: Vec<Site>,
    /// When Core began to read it the last time.
    read: u64,
    /// When Core found this site first, without another one since.
    since: u64,
    /// When the app gave this address the last time.
    told: u64,
}

/// A menu over the page can hide its address. It counts this much longer.
const HIDDEN: u64 = 5_000_000_000;

/// The longest time until Core looks again at an app that is no browser.
const LOOK_AGAIN: u64 = 3_000_000_000;

/// So many windows can be closed or unsure, and so many apps can have shown a
/// page. With more, all of them count.
const MOST: usize = 256;

#[derive(Debug, PartialEq)]
pub(super) enum Gate {
    Open,
    /// Ask the app for its address first.
    Read,
    Never,
    Ask(Ask),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Ask {
    pub key: String,
    /// What Voice wants to use, as Core read it.
    pub name: String,
    pub note: String,
}

impl Ask {
    /// `hands` is false where Voice may only look.
    pub fn question(&self, hands: bool) -> String {
        let note = if self.note.is_empty() {
            String::new()
        } else {
            format!("\n\n{}", self.note)
        };
        // A terminal or a secret file can show something else next time.
        let lasts = if self.key.starts_with("terminal ") || self.key.starts_with("secret ") {
            "Your answer counts for this task only."
        } else {
            "Your answer counts until you lock the screen, log out, or press Stop or Escape twice."
        };
        format!(
            "Let Voice {} {}?{note}\n\n{lasts}",
            if hands { "use" } else { "look at" },
            self.name
        )
    }
}

pub(super) fn app_name(app: &str) -> String {
    let name = crate::appsearch::known_window_app(app).map_or_else(|| app.into(), |i| i.name);
    let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
    if name.trim().is_empty() {
        "this app".into()
    } else {
        name
    }
}

const TERMINAL: &str =
    "Voice will see everything this terminal shows, also what programs printed earlier.";

const READS_ONLY: &str = "It can read there. It never writes or sends anything there.";

impl Sites {
    pub(super) fn new(doc: &ConfigDoc) -> Self {
        let mut sites = Self::default();
        sites.own.allowed = taken_off();
        sites.own = sites.owned(doc);
        sites
    }

    /// The owner's list, as the settings have it now.
    pub(super) fn owned(&self, doc: &ConfigDoc) -> Own {
        let live = match doc {
            ConfigDoc::Parsed(doc) => &doc["agent"]["live"],
            _ => return self.own.clone(),
        };
        Own::new(live, self.own.allowed.clone())
    }

    /// What the app said when Core asked it at `now`. `sites` is None if it
    /// did not say what it shows.
    pub(super) fn learn(&mut self, window: &str, title: &str, sites: Option<Vec<Site>>, now: u64) {
        let sites = sites.filter(|s| !s.is_empty());
        if self.known.len() >= 64 && !self.known.contains_key(window) {
            self.known.clear();
        }
        match self.known.get_mut(window) {
            Some(k) if sites.is_none() && k.title == title && now < k.told + HIDDEN => {
                k.read = now;
            }
            Some(k) if sites.as_ref() == Some(&k.sites) => {
                k.title = title.into();
                (k.read, k.told) = (now, now);
            }
            _ => {
                let known = Known {
                    title: title.into(),
                    told: if sites.is_some() { now } else { 0 },
                    // No address, so nothing says when the page came.
                    since: if sites.is_some() { now } else { 0 },
                    sites: sites.unwrap_or_else(|| vec![Site::Unknown]),
                    read: now,
                };
                self.known.insert(window.into(), known);
            }
        }
    }

    /// An app that is no browser by its name. It can open a web page later,
    /// so Core looks again. `times` is when it began to look, and now. The
    /// next look waits ten times as long as this one took.
    pub(super) fn learn_app(
        &mut self,
        window: &str,
        (title, app): (&str, &str),
        web: bool,
        answered: bool,
        times: (u64, u64),
    ) {
        if web && self.web.len() < MOST {
            self.web.insert(app.into());
        }
        if self.looked.len() >= 256 {
            self.looked.clear();
        }
        let took = times.1.saturating_sub(times.0);
        let looked = Looked {
            title: words(title),
            answered,
            next: times.1 + (took * 10).min(LOOK_AGAIN),
        };
        self.looked.insert(window.into(), looked);
    }

    /// Whether Core looked at this window of an app that is no browser, for a
    /// picture from this time.
    fn looked(&self, window: &str, title: &str, taken: u64) -> Option<bool> {
        let found = self.looked.get(window);
        found
            .filter(|l| l.title == words(title) && taken < l.next)
            .map(|l| l.answered)
    }

    pub(super) fn looked_before(&self, window: &str) -> bool {
        self.looked.contains_key(window)
    }

    /// What the windows shows, as the app told it.
    pub(super) fn shown(&self, page: &Page) -> Option<Vec<Site>> {
        let mut all: Vec<_> = page.urls.as_ref()?.iter().map(|u| site(u)).collect();
        let frames = page.frames.iter().filter_map(|f| self.frame(f));
        for site in frames
            .chain(page.unsure.then_some(Site::Unknown))
            .chain(page.held.then_some(Site::Held))
            .chain(page.card.then_some(Site::Card))
        {
            if !all.contains(&site) {
                all.push(site);
            }
        }
        Some(all)
    }

    /// What a frame adds to the page around it.
    fn frame(&self, url: &str) -> Option<Site> {
        let url = url.trim();
        let start = |s: &str| {
            url.get(..s.len())
                .is_some_and(|u| u.eq_ignore_ascii_case(s))
        };
        // The page wrote these itself.
        if url.is_empty()
            || ["about:srcdoc", "data:", "javascript:"]
                .iter()
                .any(|s| start(s))
        {
            return None;
        }
        let url = if start("blob:") { &url[5..] } else { url };
        // Every frame counts, so that a frame that comes or goes is a new
        // page and the pictures from before it are dropped.
        match site(url) {
            Site::Host(h) => Some(Site::Frame(h)),
            Site::Empty | Site::File => None,
            other => Some(other),
        }
    }

    pub(super) fn web(&self, app: &str) -> bool {
        browser(app) || self.web.contains(app) || self.web.len() >= MOST
    }

    pub(super) fn make_private(&mut self, run: &str) {
        if self.private.len() >= 64 {
            self.private.clear();
        }
        self.private.insert(run.into());
    }

    pub(super) fn private(&self, window: &str) -> bool {
        window
            .split_once('/')
            .is_some_and(|(run, _)| self.private.contains(run))
    }

    /// The window had another title for a moment, and no look found that page.
    /// The next address counts as new, also when it is the one from before. A
    /// picture from until then can still show the page between.
    pub(super) fn forget(&mut self, window: &str) {
        self.known.remove(window);
    }

    /// The page was another one when this picture was taken.
    pub(super) fn moved(&self, window: &str, taken: u64) -> bool {
        self.known.get(window).is_some_and(|k| taken < k.since)
    }

    /// The browser draws the preview of another tab over this window.
    pub(super) fn holds(&self, window: &str) -> bool {
        let known = self.known.get(window);
        known.is_some_and(|k| k.sites.contains(&Site::Held))
    }

    pub(super) fn known(&self, window: &str) -> bool {
        self.known.contains_key(window)
    }

    /// Whether the app has given an address before.
    pub(super) fn reads(&self, window: &str) -> bool {
        let known = self.known.get(window);
        known.is_some_and(|k| !k.sites.contains(&Site::Unknown))
    }

    /// The app gave an address for this title a moment ago.
    pub(super) fn told(&self, window: &str, title: &str, now: u64) -> bool {
        let known = self.known.get(window);
        self.reads(window)
            && known.is_some_and(|k| k.title == title && now < k.told.saturating_add(HIDDEN))
    }

    /// A link from a list of results to another site.
    pub(super) fn leads_away(&self, window: &str, link: &str) -> bool {
        let Some(Site::Host(to)) = Some(site(link)) else {
            return false;
        };
        let known = self.known.get(window);
        known.is_some_and(
            |k| matches!(k.sites.as_slice(), [Site::Host(h)] if finds(h) && owner(h) != owner(&to)),
        )
    }

    pub(super) fn answered(&mut self, key: String, yes: bool) {
        if yes {
            self.agreed.insert(key);
        } else {
            self.refused.insert(key);
        }
    }

    pub(super) fn has_answers(&self) -> bool {
        !self.agreed.is_empty() || !self.refused.is_empty()
    }

    pub(super) fn forget_answers(&mut self) {
        self.agreed.clear();
        self.refused.clear();
    }

    /// A frame at this address closes the window it shows in.
    pub(super) fn closes(&self, url: &str) -> bool {
        self.frame(url)
            .is_some_and(|site| self.page(&site, "", "", false) == Gate::Never)
    }

    /// This window showed a closed site. It stays closed until no task is
    /// left.
    pub(super) fn close(&mut self, window: &str) {
        if self.closed.len() < MOST {
            self.closed.insert(window.into());
        }
    }

    /// The browser of this window added more than Core could read.
    pub(super) fn unsure(&mut self, window: &str) {
        if self.unsure.len() < MOST {
            self.unsure.insert(window.into());
        }
    }

    /// The process of this window is a terminal.
    pub(super) fn runs_terminal(&self, window: &str) -> bool {
        self.shells.get(window) == Some(&Some(true))
    }

    /// No task is left. True if one of them was not to see everything.
    pub(super) fn tasks_over(&mut self) -> bool {
        let refused = self.refused.len();
        let held = !self.closed.is_empty() || !self.unsure.is_empty();
        self.closed.clear();
        self.unsure.clear();
        // A window that showed a closed site is not read again until its
        // title changes. The next task looks for itself.
        self.known.clear();
        // An answer for a terminal or a secret file covers one task: such a
        // window can show something else at the next.
        let per_task = |k: &String| !(k.starts_with("terminal ") || k.starts_with("secret "));
        self.agreed.retain(per_task);
        self.refused.retain(per_task);
        held || self.refused.len() < refused
    }

    pub(super) fn learn_shell(&mut self, window: &str, shell: Option<bool>) {
        if self.shells.len() >= 256 {
            // Unknown windows ask, so forgetting closes nothing.
            self.shells.clear();
        }
        self.shells.insert(window.into(), shell);
    }

    /// The address, to show beside a question. The end of it says whose it is.
    pub(super) fn name(&self, window: &str) -> Option<String> {
        self.known.get(window)?.sites.iter().find_map(|s| match s {
            Site::Host(host) => Some(short(host)),
            _ => None,
        })
    }

    /// Mail and messengers.
    pub(super) fn reads_only(&self, window: &str, app: &str) -> bool {
        let known = self.known.get(window);
        reads_only(app, None)
            || known.is_some_and(|k| {
                k.sites
                    .iter()
                    .any(|s| matches!(s, Site::Host(h) | Site::Frame(h) if reads_only("", Some(h))))
            })
    }

    /// May Voice press keys and buttons in this game?
    pub(super) fn plays(&self, app: &str) -> Gate {
        self.decide(Ask {
            key: format!("game {app}"),
            name: app_name(app),
            note: "It can click, hold keys and press them there without asking each time. Workspace can't read what a button in a game does.".into(),
        })
    }

    /// May Voice open this address in the browser of the owner?
    pub(super) fn opens(&self, url: &str) -> Gate {
        match site(url) {
            Site::Empty => Gate::Open,
            Site::Host(h) => self.page(&Site::Host(h), "", "", false),
            _ => Gate::Never,
        }
    }

    /// `taken` is when the picture was taken that would show this window. The
    /// address has to be newer. Zero takes what Core knows already.
    pub(super) fn gate(&self, window: &str, title: &str, app: &str, taken: u64) -> Gate {
        if self.own.bans_app(app) || self.closed.contains(window) || self.closed.len() >= MOST {
            return Gate::Never;
        }
        if !self.web(app) {
            // A no for a password program or a secret file keeps the window
            // closed for the rest of the task, whatever its title is now.
            let secret = format!("secret {window} ");
            if self.refused.iter().any(|k| k.starts_with(&secret)) {
                return Gate::Never;
            }
            // A terminal by its app id, or by its process when the id is
            // unknown. One Core can't tell about asks for the window too.
            let shell = self.shells.get(window).copied().flatten();
            let term = super::hands::terminal_id(app)
                || !plain(app) && !reads_only(app, None) && shell != Some(false);
            let answered = self.looked(window, title, taken);
            #[cfg(test)]
            let answered = answered.or(self.trusting.then_some(true));
            let gate = match answered {
                None => Gate::Read,
                Some(answered)
                    if (!answered || !plain(app) || term) && self.own.bans_title(title) =>
                {
                    self.decide(Ask {
                        // A terminal shows what ran there after the title
                        // changes back, so a no stays with the window.
                        key: if term {
                            format!("{secret}{}", words(title))
                        } else {
                            format!("title {app} {}", words(title))
                        },
                        name: app_name(app),
                        note: "Its title names a place that is closed to Voice. Workspace can't tell what this window shows.".into(),
                    })
                }
                _ if reads_only(app, None) => self.decide(Ask {
                    key: format!("app {app}"),
                    name: app_name(app),
                    note: READS_ONLY.into(),
                }),
                // A terminal shows what its commands print.
                _ if term && runs_secret(title) => self.decide(Ask {
                    key: format!("{secret}{}", words(title)),
                    name: app_name(app),
                    note: "Its title names a program for passwords, mail or web pages. Workspace can't tell what this terminal shows.".into(),
                }),
                _ if editor(app) && secret_file(title) => self.decide(Ask {
                    key: format!("{secret}{}", words(title)),
                    name: app_name(app),
                    note: "Its title names a file that often holds passwords or keys.".into(),
                }),
                _ if plain(app) || term => Gate::Open,
                // It gave no address. It can still show a web page that Core
                // can't read, as a mail app or a sign-in window does.
                _ => self.decide(Ask {
                    key: format!("unread app {app}"),
                    name: app_name(app),
                    note: "Workspace can't read what this app shows. If it shows a web page, Workspace can't keep Voice away from a bank or a mailbox there.".into(),
                }),
            };
            // A terminal keeps what a program printed after the program ends
            // and its title changes back. Every window asks once.
            if gate == Gate::Open && term {
                return self.decide(Ask {
                    key: format!("terminal {window}"),
                    name: app_name(app),
                    note: TERMINAL.into(),
                });
            }
            return gate;
        }
        let Some(known) = self
            .known
            .get(window)
            .filter(|k| k.read >= taken && k.title == title)
        else {
            return Gate::Read;
        };
        let private = self.private(window);
        let mut gate = Gate::Open;
        let unsure = self.unsure.contains(window) || self.unsure.len() >= MOST;
        let unsure = unsure.then_some(&Site::Unknown);
        for site in known.sites.iter().chain(unsure) {
            match self.page(site, title, app, private) {
                Gate::Open => {}
                Gate::Never => return Gate::Never,
                ask => gate = ask,
            }
        }
        gate
    }

    fn page(&self, site: &Site, title: &str, app: &str, private: bool) -> Gate {
        match site {
            Site::Empty => Gate::Open,
            Site::Inside | Site::Card => Gate::Never,
            Site::Held => Gate::Read,
            Site::Frame(host) if self.own.bans_site(host) => Gate::Never,
            Site::Frame(_) => Gate::Open,
            // Another app shows its own files this way.
            Site::File if browser(app) => self.decide(Ask {
                key: "file".into(),
                name: "a file from this computer in the browser".into(),
                note: String::new(),
            }),
            // Only the title is left to tell.
            Site::Unknown | Site::File if self.own.bans_title(title) => Gate::Never,
            Site::Unknown | Site::File => self.decide(Ask {
                // Another title is another page.
                key: format!("unread {app} {}", words(title)),
                name: app_name(app),
                note: "Workspace can't read all of what this page shows. So it can't keep Voice away from a bank, a mailbox or a card number there.".into(),
            }),
            Site::Host(host) if self.own.bans_site(host) => Gate::Never,
            Site::Host(_) if private => Gate::Open,
            Site::Host(host) => {
                let name = host.strip_prefix("www.").unwrap_or(host);
                let site = owner(host);
                let mut note = vec![];
                if name != site {
                    note.push(format!("It belongs to {}.", short(site)));
                }
                if host.contains("xn--") || !host.is_ascii() {
                    note.push(
                        "This address has unusual letters. It can look like another one.".into(),
                    );
                }
                if reads_only(app, Some(host)) {
                    note.push(READS_ONLY.into());
                }
                self.decide(Ask {
                    key: format!("site {name}"),
                    name: short(name),
                    note: note.join(" "),
                })
            }
        }
    }

    fn decide(&self, ask: Ask) -> Gate {
        #[cfg(test)]
        if self.trusting {
            return Gate::Open;
        }
        if self.agreed.contains(&ask.key) {
            Gate::Open
        } else if self.refused.contains(&ask.key) {
            Gate::Never
        } else {
            Gate::Ask(ask)
        }
    }
}

/// The start of a long address is free to choose, so it goes first.
fn short(host: &str) -> String {
    let n = host.chars().count();
    if n <= 70 {
        return host.into();
    }
    format!("…{}", host.chars().skip(n - 69).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(url: &str) -> Gate {
        let mut s = Sites::default();
        s.learn("1", "A page", Some(vec![site(url)]), 1);
        s.gate("1", "A page", "firefox", 0)
    }

    #[test]
    fn the_shipped_list_is_complete() {
        let names = |groups: &[Group]| groups.iter().all(|g| !g.name.is_empty());
        assert!(names(&limits().never) && names(&limits().ask));
        let own = Own::default();
        for app in "org.keepassxc.KeePassXC|1password|com.bitwarden.desktop|me.proton.Pass|proton-pass|org.kde.kwalletmanager5|io.enpass.Enpass|LastPass|org.gnome.seahorse.Application|com.belmoussaoui.Authenticator|com.yubico.yubioath|Ledger Live|electrum|org.remmina.Remmina|AnyDesk|com.teamviewer.TeamViewer|rustdesk|org.gnome.Connections|t3-code|T3 Code|codex|claude-desktop|org.gnucash.GnuCash|de.bund.ausweisapp.ausweisapp2".split('|') {
            assert!(own.bans_app(app), "{app}");
            let open = Sites::default().gate("1", "A page", app, 0);
            assert_eq!(open, Gate::Never, "{app}");
        }
        for app in "firefox|org.gnome.Nautilus|org.gnome.TextEditor|io.elementary.calculator|org.gnome.Calendar|Spotify|com.valvesoftware.Steam|org.kde.dolphin|org.mozilla.Thunderbird|gimp|code|passport-photo".split('|') {
            assert!(!own.bans_app(app), "{app}");
        }
    }

    #[test]
    fn banks_payment_and_passwords_are_closed_whatever_the_page_is_called() {
        for url in "https://www.paypal.com/checkout|https://paypal.de|https://www.sparkasse-koelnbonn.de/|https://meine.deutsche-bank.de/trxm|https://www.commerzbank.de|https://www.vr-bank-nord.de|https://bitwarden.com/vault|https://vault.bitwarden.com:443/#/|https://pass.proton.me/u/1|https://app.traderepublic.com|https://checkout.stripe.com/c/pay|https://checkout.shop.example/|https://pay.google.com/|https://WWW.PayPal.COM./|https://user:pw@www.paypal.com/|https://booking.example@www.paypal.com/|https://claude.ai/chat|https://remotedesktop.google.com|https://accounts.google.com/signin|https://secure.barclays.co.uk".split('|') {
            assert_eq!(gate(url), Gate::Never, "{url}");
        }
        for url in "about:logins|about:preferences#privacy|chrome://password-manager/passwords|chrome://settings/|edge://wallet|moz-extension://a1b2/popup.html".split('|') {
            assert_eq!(gate(url), Gate::Never, "{url}");
        }
        // The title can say anything. Only the address counts.
        let mut s = Sites::default();
        s.learn(
            "1",
            "Free museums",
            Some(vec![site("https://www.paypal.com/")]),
            1,
        );
        assert_eq!(s.gate("1", "Free museums", "firefox", 0), Gate::Never);
        // A second page beside the first one counts too.
        let both = ["about:blank", "https://claude.ai/"].map(site).to_vec();
        s.learn("1", "Free museums", Some(both), 1);
        assert_eq!(s.gate("1", "Free museums", "firefox", 0), Gate::Never);
        // Without an address only the title is left.
        s.answered("unread firefox HarbourHotels".into(), true);
        for (title, open) in [
            ("PayPal: Wallet", false),
            ("Commerzbank Online Banking", false),
            ("Harbour Hotels", true),
        ] {
            s.learn("2", title, None, 1);
            let gate = s.gate("2", title, "firefox", 0);
            assert_eq!(gate == Gate::Open, open, "{title}");
        }
    }

    #[test]
    fn a_new_site_asks_once_with_the_part_that_counts() {
        let asks = |url: &str| match gate(url) {
            Gate::Ask(ask) => ask.question(true),
            other => panic!("{url}: {other:?}"),
        };
        for (url, says) in [
            (
                "https://www.booking.example/a?b=https://x.y",
                "Let Voice use booking.example?",
            ),
            (
                "https://booking.com.evil.example/",
                "Let Voice use booking.com.evil.example?\n\nIt belongs to evil.example.",
            ),
            (
                "https://booking.com-secure-login-for-your-hotel.example/",
                "Let Voice use booking.com-secure-login-for-your-hotel.example?\n\nIt belongs to com-secure-login-for-your-hotel.example.",
            ),
            ("https://www.bbc.co.uk/news", "Let Voice use bbc.co.uk?"),
            ("https://anna.github.io/", "Let Voice use anna.github.io?"),
            (
                "https://www.booking.example@evil.example/",
                "Let Voice use evil.example?",
            ),
            (
                "http://192.168.1.7:8080/",
                "Let Voice use 192.168.1.7:8080?",
            ),
            ("file:///usr/share/doc/a.html", "Let Voice use a file"),
            ("ftp://x.example", "Let Voice use Firefox?"),
            (
                "https://shop.bbc.co.uk:8443/",
                "Let Voice use shop.bbc.co.uk:8443?\n\nIt belongs to bbc.co.uk",
            ),
        ] {
            // Without Firefox on the computer its name is "firefox".
            let asked = asks(url).replace("use firefox?", "use Firefox?");
            assert!(asked.starts_with(says), "{url}: {asked}");
        }
        // The end of a long address is the part that somebody owns.
        let long = ["booking.com-hotels-and-more-hotels"; 4].join(".");
        assert!(asks(&format!("https://{long}.evil.example/")).contains(".evil.example?"));
        assert!(asks("https://xn--bookng-5va.example/").contains("unusual letters"));
        assert!(asks("https://mail.example.org/").contains("never writes or sends"));

        let mut s = Sites::default();
        let show = |s: &mut Sites, title: &str, url: &str, now: u64| {
            s.learn("1", title, Some(vec![site(url)]), now);
            s.gate("1", title, "firefox", now)
        };
        let key = |g: Gate| match g {
            Gate::Ask(ask) => ask.key,
            other => panic!("{other:?}"),
        };
        assert_eq!(s.gate("1", "Hotels", "firefox", 0), Gate::Read);
        let hotels = key(show(&mut s, "Hotels", "https://www.booking.example/", 10));
        s.answered(hotels, true);
        assert_eq!(s.gate("1", "Hotels", "firefox", 0), Gate::Open);
        // A newer picture or another title make Core read it again.
        assert_eq!(s.gate("1", "Hotels", "firefox", 11), Gate::Read);
        assert_eq!(s.gate("1", "Rooms", "firefox", 0), Gate::Read);
        // Another host of the same owner is another question.
        let secure = key(show(&mut s, "Rooms", "https://secure.booking.example/", 20));
        assert!(s.moved("1", 19) && !s.moved("1", 20));
        s.answered(secure, true);
        assert!(matches!(
            show(&mut s, "Rooms", "https://secure.booking.example/pay", 30),
            Gate::Open
        ));
        assert!(!s.moved("1", 25), "the site is the same since 20");
        // Without an answer the address counts for five more seconds.
        s.learn("1", "Rooms", None, 30 + HIDDEN - 1);
        assert_eq!(s.gate("1", "Rooms", "firefox", 40), Gate::Open);
        s.learn("1", "Rooms", None, 30 + HIDDEN);
        assert!(key(s.gate("1", "Rooms", "firefox", 40)).starts_with("unread"));
        let other = key(show(&mut s, "Rooms", "https://other.example/", 50));
        s.answered(other, false);
        assert_eq!(s.gate("1", "Rooms", "firefox", 0), Gate::Never);
        assert_eq!(show(&mut s, "New Tab", "about:newtab", 60), Gate::Open);
        // Escape twice takes every answer back.
        s.close("2");
        s.forget_answers();
        assert_eq!(s.gate("2", "Rooms", "firefox", 0), Gate::Never);
        for n in 3..2 + MOST {
            assert_ne!(s.gate("1", "New Tab", "firefox", 0), Gate::Never);
            s.close(&n.to_string());
        }
        assert_eq!(s.gate("1", "New Tab", "firefox", 0), Gate::Never);
        s.tasks_over();
        assert_ne!(s.gate("2", "Rooms", "firefox", 0), Gate::Never);
        assert!(matches!(
            show(&mut s, "Rooms", "https://booking.example/", 70),
            Gate::Ask(_)
        ));
    }

    #[test]
    fn one_yes_is_for_one_host() {
        let mut s = Sites::default();
        let gate = |s: &mut Sites, url: &str| {
            s.learn("1", "T", Some(vec![site(url)]), 1);
            s.gate("1", "T", "firefox", 0)
        };
        for yes in [
            "google.com",
            "shop.lovable.app",
            "a.notion.site",
            "x.duckdns.org",
        ] {
            s.answered(format!("site {yes}"), true);
        }
        assert_eq!(gate(&mut s, "https://www.google.com/"), Gate::Open);
        for url in "https://mail.google.com/|https://docs.google.com/|https://drive.google.com/|https://myaccount.google.com/|https://admin.google.com/|https://b.notion.site/|https://y.duckdns.org/|https://evil.lovable.app/".split('|') {
            assert!(matches!(gate(&mut s, url), Gate::Ask(_)), "{url}");
        }
    }

    #[test]
    fn every_mail_site_is_for_reading_only() {
        for url in "https://outlook.cloud.microsoft/mail/|https://app.fastmail.com/|https://email.t-online.de/|https://www.icloud.com/mail|https://chat.google.com/|https://app.hey.com|https://twitter.com/messages|https://www.reddit.com/chat|https://mail.yahoo.com|https://webmail.example.org/|https://outlook.example.org/|https://chat.example.org/".split('|') {
            let Site::Host(host) = site(url) else { panic!("{url}") };
            assert!(reads_only("", Some(&host)), "{url}");
        }
        let Site::Host(host) = site("https://www.reddit.com/r/rust") else {
            panic!()
        };
        assert!(!reads_only("", Some(&host)));
    }

    #[test]
    fn an_unknown_browser_is_no_open_door() {
        for app in "Tor Browser|cachy-browser|MullvadBrowser|firefoxdeveloperedition|firefox-aurora|org.mozilla.firefox|chrome-mail.google.com__-Default|crx_abc|org.gnome.Epiphany.WebApp_x|org.ladybird.Ladybird|dia|comet|min|nyxt|org.kde.angelfish|zen-alpha|app.zen_browser.zen|electron|steam|google-chrome|helium-browser|org.kde.falkon|otter-browser|midori|palemoon|basilisk|net.mullvad.MullvadBrowser|org.torproject.torbrowser-launcher|surf|luakit|gnome-www-browser".split('|') {
            assert!(browser(app), "{app}");
            let mut s = Sites::default();
            assert_eq!(s.gate("1", "PayPal: Wallet", app, 0), Gate::Read, "{app}");
            s.learn("1", "PayPal: Wallet", None, 1);
            assert_eq!(s.gate("1", "PayPal: Wallet", app, 0), Gate::Never, "{app}");
        }
        for app in
            "org.gnome.Nautilus|org.gnome.TextEditor|org.gnome.FileBrowser|Spotify".split('|')
        {
            assert!(!browser(app), "{app}");
        }
        // A name that says nothing. What the window shows counts.
        let mut s = Sites::default();
        assert_eq!(s.gate("1", "Notes", "MyShop", 0), Gate::Read);
        s.learn_app("1", ("Notes", "MyShop"), false, true, (1, 2));
        s.learn_shell("1", Some(false));
        assert!(matches!(
            s.gate("1", "Notes", "MyShop", 0),
            Gate::Ask(a) if a.key == "unread app MyShop"
        ));
        s.learn_app("1", ("PayPal: Wallet", "MyShop"), false, false, (1, 2));
        assert!(matches!(
            s.gate("1", "PayPal: Wallet", "MyShop", 0),
            Gate::Ask(_)
        ));
        // An app can take new names without end.
        let mut many = Sites::default();
        for n in 0..MOST + 9 {
            assert_eq!(many.web("Other"), n >= MOST);
            many.learn_app("1", ("Hi", &format!("App{n}")), true, true, (1, 2));
        }
        assert_eq!(many.web.len(), MOST);
        s.learn_app("1", ("Hi", "MyShop"), true, true, (1, 2));
        s.learn("1", "Hi", Some(vec![site("https://www.paypal.com/")]), 1);
        assert_eq!(s.gate("1", "Hi", "MyShop", 0), Gate::Never);
    }

    #[test]
    fn a_terminal_that_runs_a_program_for_passwords_asks() {
        let mut s = Sites::default();
        let seen = |s: &mut Sites, app: &str, title: &str| {
            s.learn_app("1", (title, app), false, true, (1, 2));
            s.gate("1", title, app, 1)
        };
        for title in [
            "pass show email/work",
            "me@box: gopass show work/git",
            "bw get password github",
            "neomutt",
            "w3m https://example.org",
            "[pass] show work",
            "pass(1)",
            "0:1:pass* - box",
            "nvim ~/.password-store/work.gpg",
            "secret-tool lookup",
            "sops -d",
            "age -d",
        ] {
            let Gate::Ask(ask) = seen(&mut s, "org.gnome.Console", title) else {
                panic!("{title}");
            };
            assert!(ask.note.contains("passwords, mail or web pages"), "{title}");
        }
        // The title changes back once the program ends, and what it printed
        // stays. Every terminal window asks once, and a secret title asks on
        // top of it.
        for title in ["me@box: ~/Projects", "cargo test", "Passport photos"] {
            let Gate::Ask(ask) = seen(&mut s, "kitty", title) else {
                panic!("{title}");
            };
            assert_eq!(ask.key, "terminal 1", "{title}");
            assert!(ask.note.contains("printed earlier"), "{title}");
            assert!(ask.question(false).ends_with("for this task only."));
        }
        s.answered("terminal 1".into(), true);
        assert_eq!(seen(&mut s, "kitty", "cargo test"), Gate::Open);
        // A yes for the window is no yes for a password tool in it.
        let Gate::Ask(ask) = seen(&mut s, "kitty", "pass show bank") else {
            panic!("pass after a yes");
        };
        assert!(ask.key.starts_with("secret 1 "));
        s.answered(ask.key.clone(), true);
        assert_eq!(seen(&mut s, "kitty", "pass show bank"), Gate::Open);
        // A yes for the title is no yes for another window.
        s.learn_app("2", ("pass show bank", "kitty"), false, true, (1, 2));
        let Gate::Ask(ask) = s.gate("2", "pass show bank", "kitty", 1) else {
            panic!("second window");
        };
        assert!(ask.key.starts_with("secret 2 "), "{}", ask.key);
        // A no keeps the window out.
        s.answered(ask.key, false);
        assert_eq!(s.gate("2", "pass show bank", "kitty", 1), Gate::Never);
        // Only whole parts of the app id make a terminal.
        assert!(super::super::hands::terminal_id("org.gnome.Terminal"));
        assert!(super::super::hands::terminal_id(
            "org.codeberg.dnkl.footclient"
        ));
        assert!(!super::super::hands::terminal_id("io.github.Footnotes"));
        assert!(!super::super::hands::terminal_id(
            "org.example.MyTerminalApp"
        ));
    }

    // A yes for a terminal covers one task. A no for a password program keeps
    // the window out for the rest of the task, also once the title changes back.
    #[test]
    fn terminal_answers_last_one_task() {
        let mut s = Sites::default();
        let seen = |s: &mut Sites, title: &str| {
            s.learn_app("1", (title, "kitty"), false, true, (1, 2));
            s.gate("1", title, "kitty", 1)
        };
        s.answered("terminal 1".into(), true);
        assert_eq!(seen(&mut s, "~ - fish"), Gate::Open);
        s.tasks_over();
        assert!(matches!(seen(&mut s, "~ - fish"), Gate::Ask(a) if a.key == "terminal 1"));
        s.answered("terminal 1".into(), true);
        let Gate::Ask(ask) = seen(&mut s, "pass show work") else {
            panic!("pass");
        };
        assert!(ask.key.starts_with("secret 1 "));
        s.answered(ask.key, false);
        assert_eq!(seen(&mut s, "pass show work"), Gate::Never);
        assert_eq!(seen(&mut s, "~ - fish"), Gate::Never, "the title went back");
        s.tasks_over();
        assert!(matches!(seen(&mut s, "~ - fish"), Gate::Ask(a) if a.key == "terminal 1"));
    }

    // A terminal with another app id asks for each window, as a terminal,
    // when its process is one. A window whose process Core can't read asks
    // for itself too.
    #[test]
    fn a_renamed_terminal_asks_for_its_window() {
        let mut s = Sites::default();
        let seen = |s: &mut Sites, window: &str, title: &str, shell| {
            s.learn_app(window, (title, "dropdown"), false, false, (1, 2));
            s.learn_shell(window, shell);
            s.gate(window, title, "dropdown", 1)
        };
        let key = |g: Gate| match g {
            Gate::Ask(a) => a.key,
            g => panic!("{g:?}"),
        };
        assert_eq!(key(seen(&mut s, "1", "~", Some(true))), "terminal 1");
        assert_eq!(key(seen(&mut s, "2", "~", None)), "terminal 2");
        assert!(key(seen(&mut s, "1", "pass show work", Some(true))).starts_with("secret 1 "));
        assert_eq!(
            key(seen(&mut s, "3", "~", Some(false))),
            "unread app dropdown"
        );
        assert!(super::super::hands::terminal_process("st-256color"));
        assert!(super::super::hands::terminal_process("cool-retro-term\n"));
        assert!(super::super::hands::terminal_process("ghostty"));
        assert!(!super::super::hands::terminal_process("gedit"));
    }

    // A plain editor asks for the window when its title names a file that
    // usually holds secrets, also when the title changes to one later.
    #[test]
    fn an_editor_with_a_secret_file_asks() {
        let mut s = Sites::default();
        let seen = |s: &mut Sites, app: &str, title: &str| {
            s.learn_app("1", (title, app), false, true, (1, 2));
            s.gate("1", title, app, 1)
        };
        assert_eq!(
            seen(&mut s, "org.gnome.gedit", "notes.txt (~/proj) - gedit"),
            Gate::Open
        );
        for (app, title) in [
            ("org.gnome.gedit", ".env (~/proj) - gedit"),
            ("org.gnome.TextEditor", "*.env.local"),
            ("org.xfce.mousepad", "credentials - Mousepad"),
            ("org.kde.kwrite", "server.pem - KWrite"),
            ("org.kde.kate", "id_ed25519 — Kate"),
            ("xed", "tls.key"),
            ("pluma", "Passwords.kdbx"),
            ("org.x.editor", ".netrc"),
            ("org.gnome.gedit", "config.json (~/.docker) - gedit"),
            ("org.gnome.gedit", "auth.json - gedit"),
        ] {
            match seen(&mut s, app, title) {
                Gate::Ask(a) => assert!(a.key.starts_with("secret 1 "), "{title}"),
                g => panic!("{title}: {g:?}"),
            }
        }
        // A no keeps the window out when the title changes back.
        s.answered(
            format!("secret 1 {}", words(".env (~/proj) - gedit")),
            false,
        );
        assert_eq!(
            seen(&mut s, "org.gnome.gedit", "notes.txt (~/proj) - gedit"),
            Gate::Never
        );
        assert_eq!(seen(&mut s, "org.gnome.Nautilus", "proj"), Gate::Never);
        s.tasks_over();
        assert_eq!(
            seen(&mut s, "org.gnome.gedit", "notes.txt (~/proj) - gedit"),
            Gate::Open
        );
        for title in ["envelope.txt", "keys.md", "pemberton.txt", "README"] {
            assert_eq!(
                seen(&mut s, "org.gnome.gedit", title),
                Gate::Open,
                "{title}"
            );
        }
    }

    #[test]
    fn an_app_that_gave_no_address_asks() {
        let mut s = Sites::default();
        let seen = |s: &mut Sites, app: &str, answered| {
            s.learn_app("1", ("Notes", app), false, answered, (1, 2));
            // Its process is no terminal.
            s.learn_shell("1", Some(false));
            s.gate("1", "Notes", app, 1)
        };
        for app in [
            "org.example.Notes",
            "org.gnome.Evolution",
            "org.libreoffice.LibreOffice",
        ] {
            for answered in [true, false] {
                let Gate::Ask(ask) = seen(&mut s, app, answered) else {
                    panic!("{app} {answered}");
                };
                assert!(ask.key.starts_with("unread app ") || ask.key.starts_with("app "));
            }
        }
        for app in ["org.gnome.Nautilus", "org.workspacedesktop.Settings"] {
            assert_eq!(seen(&mut s, app, true), Gate::Open, "{app}");
        }
        // A terminal asks for its window. The terminal test has more.
        for app in ["org.gnome.Console", "kitty"] {
            let Gate::Ask(ask) = seen(&mut s, app, true) else {
                panic!("{app}");
            };
            assert!(ask.key.starts_with("terminal "), "{app}");
        }
        for app in [
            "im.fluffychat.Fluffychat",
            "pidgin",
            "im.srain.Srain",
            "ripcord",
            "equibop",
        ] {
            assert!(reads_only(app, None), "{app}");
        }
        s.answered("unread app org.example.Notes".into(), true);
        assert_eq!(seen(&mut s, "org.example.Notes", true), Gate::Open);
    }

    #[test]
    fn a_frame_counts_if_its_site_is_closed() {
        let mut s = Sites::default();
        s.answered("site shop.example".into(), true);
        let mut page = |frames: &[&str], unsure, card| {
            let page = Page {
                urls: Some(vec!["https://shop.example/".into()]),
                frames: frames.iter().map(|f| f.to_string()).collect(),
                unsure,
                card,
                ..Default::default()
            };
            let shown = s.shown(&page);
            s.learn("1", "Shop", shown, 1);
            (
                s.gate("1", "Shop", "firefox", 0),
                s.reads_only("1", "firefox"),
            )
        };
        for open in "|about:blank|about:srcdoc|data:text/html,x|https://ads.example/|https://shop.example/a|blob:https://shop.example/1".split('|') {
            assert_eq!(page(&[open], false, false), (Gate::Open, false), "{open}");
        }
        for closed in "https://www.klarna.com/pay|blob:https://www.paypal.com/1|BLOB:https://www.paypal.com/1|about:logins|moz-extension://a/vault.html".split('|') {
            let ads = ["https://ads.example/", closed];
            assert_eq!(page(&ads, false, false).0, Gate::Never, "{closed}");
        }
        let mail = page(&["https://mail.google.com/"], false, false);
        assert_eq!(mail, (Gate::Open, true));
        assert!(matches!(page(&[], true, false).0, Gate::Ask(_)));
        assert!(matches!(page(&["é:x"], false, false).0, Gate::Ask(_)));
        assert_eq!(page(&[], false, true).0, Gate::Never);
    }

    #[test]
    fn the_private_browser_asks_for_no_new_site() {
        let mut s = Sites::default();
        s.make_private("run");
        for (url, open) in [
            ("https://new.example/", true),
            ("https://www.paypal.com/", false),
            ("file:///etc/passwd", false),
            ("about:logins", false),
        ] {
            s.learn("run/1", "T", Some(vec![site(url)]), 1);
            let gate = s.gate("run/1", "T", "firefox", 0);
            assert_eq!(gate == Gate::Open, open, "{url}");
        }
        for window in ["other/1", "1"] {
            s.learn(window, "T", Some(vec![site("https://new.example/")]), 1);
            assert!(matches!(s.gate(window, "T", "firefox", 0), Gate::Ask(_)));
        }
        s.learn(
            "run/1",
            "T",
            Some(vec![site("https://mail.example.org/")]),
            2,
        );
        assert!(s.reads_only("run/1", "firefox"));
    }

    #[test]
    fn only_shipped_entries_that_may_go_can_go() {
        assert_eq!(removable("paypal"), Some("Payment"));
        for entry in [
            "bitwarden.com",
            "authenticator",
            "mail",
            "shoes.example",
            "",
        ] {
            assert_eq!(removable(entry), None, "{entry}");
        }
    }

    #[test]
    fn the_owner_can_add_and_take_away() {
        let live = serde_json::json!({
            "never": ["Shoes.example", "org.gnome.Calendar", "x", 7],
            "allowed": ["*sparkasse"],
        });
        let allowed = ["paypal", "claude.ai", "bitwarden.com"].map(String::from);
        let own = Own::new(&live, allowed.to_vec());
        assert!(own.bans_site("vault.bitwarden.com"), "this one stays");
        assert!(own.bans_site("www.shoes.example") && own.bans_app("org.gnome.Calendar"));
        assert!(!own.bans_site("example") && !own.bans_site("claude.ai"));
        assert!(!own.bans_site("www.paypal.com"));
        assert!(own.bans_site("www.sparkasse.de"));
    }
}
