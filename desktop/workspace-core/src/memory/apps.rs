use super::{notify, Kind, Warning};
use crate::bus::{DbusCmd, SharedState};
use crate::gpureset::{kfd_vram, read_small, vram_users, Card};
use calloop::channel::Sender;
use serde_json::json;
use smithay::reexports::rustix::process::{
    geteuid, pidfd_open, pidfd_send_signal, Pid, PidfdFlags, Signal,
};
use std::collections::{HashMap, HashSet};
use std::os::fd::OwnedFd;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Identity {
    pid: u32,
    start: u64,
    parent: u32,
    uid: u32,
    unit: String,
    exe: String,
    shell: bool,
}

fn field<'a>(status: &'a str, name: &str) -> Option<&'a str> {
    status
        .lines()
        .find_map(|s| s.strip_prefix(name))?
        .split_whitespace()
        .next()
}

impl Identity {
    fn read(pid: u32) -> Option<(Self, u64)> {
        let path = format!("/proc/{pid}");
        let stat = read_small(&format!("{path}/stat"), 4096)?;
        let (comm, rest) = stat.rsplit_once(") ")?;
        let mut fields = rest.split_whitespace();
        let parent = fields.nth(1)?.parse().ok()?;
        let start = fields.nth(17)?.parse().ok()?;
        let status = read_small(&format!("{path}/status"), 16384)?;
        let uid = field(&status, "Uid:")?.parse::<u32>().ok()?;
        // Never offer a process whose real and effective users differ.
        if status
            .lines()
            .find_map(|s| s.strip_prefix("Uid:"))?
            .split_whitespace()
            .any(|id| id.parse::<u32>() != Ok(uid))
        {
            return None;
        }
        let unit = read_small(&format!("{path}/cgroup"), 4096)?
            .lines()
            .find_map(|s| s.strip_prefix("0::"))?
            .to_owned();
        let binary = std::fs::read_link(format!("{path}/exe")).ok().map(|p| {
            let p = p.to_string_lossy();
            // The kernel adds this once an update has replaced the file.
            p.strip_suffix(" (deleted)").unwrap_or(&p).to_owned()
        });
        static INSTALL: std::sync::OnceLock<Option<std::path::PathBuf>> =
            std::sync::OnceLock::new();
        let install = INSTALL.get_or_init(|| {
            let path = std::env::current_exe().ok()?.parent()?.to_owned();
            path.ends_with("lib/workspace").then_some(path)
        });
        let shell = binary.as_deref().is_some_and(|p| {
            install
                .as_ref()
                .is_some_and(|dir| std::path::Path::new(p).parent() == Some(dir))
                || ((matches!(p, "/usr/bin/gjs" | "/usr/bin/gjs-console")
                    // The package for Ubuntu 24.04 brings its own.
                    || install.as_ref().is_some_and(|dir| std::path::Path::new(p).starts_with(dir.join("gjs"))))
                    && crate::authz::pid_allowed(pid))
        });
        let exe =
            binary.unwrap_or_else(|| comm.split_once('(').map_or("", |(_, s)| s).replace('/', ""));
        let rss = field(&status, "RssAnon:")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_mul(1024);
        Some((
            Self {
                pid,
                start,
                parent,
                uid,
                unit,
                exe,
                shell,
            },
            rss,
        ))
    }

    fn program(&self) -> &str {
        self.exe.rsplit('/').next().unwrap_or("")
    }

    fn desktop(&self) -> bool {
        self.shell
            || self.pid == std::process::id()
            || self
                .unit
                .split_once("/session.slice/")
                .is_some_and(|(_, unit)| {
                    unit.starts_with("workspace-") && unit.ends_with(".service")
                })
    }

    fn protected(&self) -> bool {
        let name = self.program();
        // These are per-app wrappers, not the user's service manager or bus.
        let helper = self.scope().is_some()
            && matches!(
                name,
                "xdg-dbus-proxy" | "systemd-inhibit" | "dbus-run-session"
            );
        self.pid <= 1
            || matches!(
                name,
                "workspace-core" | "workspace-lock" | crate::authz::BRIDGE_NAME
            )
            || self.desktop()
            || !self.exe.starts_with('/')
            || [
                "/session.slice/",
                "/init.scope",
                "/system.slice/",
                "/background.slice/",
            ]
            .iter()
            .any(|s| self.unit.contains(s))
            || [
                "systemd",
                "dbus-",
                "pipewire",
                "wireplumber",
                "pulseaudio",
                "xdg-",
                "gnome-keyring",
                "kwallet",
                "gpg-agent",
                "ssh-agent",
                "polkit",
                "login",
                "gdm",
                "sddm",
                "lightdm",
                "Xwayland",
                "Xorg",
                "seatd",
                "gnome-session",
                "at-spi",
                "gvfs",
                "pinentry",
            ]
            .iter()
            .any(|s| {
                (!helper && name.starts_with(s))
                    || self
                        .unit
                        .rsplit('/')
                        .next()
                        .is_some_and(|u| u.starts_with(s))
            })
            || self.unit.contains("portal")
            || self.unit.contains("keyring")
    }

    /// A shell, a terminal or an editor with one: much may hang on it.
    fn runs_others(&self) -> bool {
        matches!(
            self.program(),
            "sh" | "bash"
                | "fish"
                | "zsh"
                | "nu"
                | "t3code"
                | "blackbox"
                | "kitty"
                | "konsole"
                | "alacritty"
                | "wezterm-gui"
                | "foot"
                | "gnome-terminal-server"
        )
    }

    fn scope(&self) -> Option<&str> {
        let (_, tail) = self.unit.split_once("/app.slice/")?;
        let unit = tail
            .split('/')
            .find(|s| s.ends_with(".scope") || s.starts_with("app-") && s.ends_with(".service"))?;
        let end = self.unit.find(unit)? + unit.len();
        self.unit.get(..end)
    }

    fn pin(&self) -> Option<OwnedFd> {
        if self.protected() {
            return None;
        }
        self.pin_own()
    }

    /// For a window of the desktop itself, which `pin` would refuse.
    fn pin_own(&self) -> Option<OwnedFd> {
        if self.uid != geteuid().as_raw() || self.pid <= 1 || self.pid == std::process::id() {
            return None;
        }
        let fd = pidfd_open(
            Pid::from_raw(self.pid.try_into().ok()?)?,
            PidfdFlags::empty(),
        )
        .ok()?;
        self.valid(&fd).then_some(fd)
    }

    fn valid(&self, fd: &OwnedFd) -> bool {
        Self::read(self.pid).is_some_and(|(current, _)| current == *self)
            && crate::authz::pidfd_alive(fd)
    }
}

fn label(name: &str) -> String {
    name.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c, '\u{061c}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}')
        })
        .take(48)
        .collect()
}

type Processes = HashMap<u32, (Identity, u64)>;

const OLLAMA: &str = "/system.slice/ollama.service";

fn ancestor_window<'a>(
    p: &Identity,
    all: &'a Processes,
    windows: &HashMap<u32, String>,
) -> Option<&'a Identity> {
    let mut parent = p.parent;
    for _ in 0..48 {
        let (q, _) = all.get(&parent)?;
        if q.uid != p.uid || q.start > p.start || q.desktop() {
            break;
        }
        if windows.contains_key(&q.pid) {
            return Some(q);
        }
        parent = q.parent;
    }
    None
}

// AppImage launchers leave the mount and renderers in a transient run
// scope. Never merge independently scoped jobs just because an editor
// started them. Only a sibling run scope can belong to the window owner.
fn appimage_owner<'a>(
    p: &Identity,
    all: &'a Processes,
    windows: &HashMap<u32, String>,
) -> Option<&'a Identity> {
    let (parent, name) = p.scope()?.rsplit_once('/')?;
    let run = name.strip_prefix("run-p")?;
    let pid = run.split_once('-')?.0.parse::<u32>().ok()?;
    let ancestor = ancestor_window(p, all, windows);
    // The scope's name says who made it. Another maker means a separate job.
    if ancestor.is_some_and(|q| q.pid != pid) {
        return None;
    }
    let q = ancestor.or_else(|| all.get(&pid).map(|a| &a.0))?;
    if ancestor.is_none() && p.exe != q.exe && !p.exe.ends_with(".AppImage") {
        return None;
    }
    let (owner_parent, unit) = q.scope()?.rsplit_once('/')?;
    (owner_parent == parent
        && unit.starts_with("app-")
        && unit.ends_with(&format!("-{}.scope", q.pid))
        && q.uid == p.uid
        && q.start <= p.start
        && windows.contains_key(&q.pid)
        && q.exe.starts_with("/tmp/.mount_")
        && !q.protected())
    .then_some(q)
}

fn group(p: &Identity, all: &Processes, windows: &HashMap<u32, String>) -> String {
    if p.desktop() && p.uid == geteuid().as_raw() {
        return "desktop".into();
    }
    // An agent can open a window inside its own scope. That window is the
    // app here, and the agent that opened it must outlive it.
    let window = if windows.contains_key(&p.pid) {
        Some(p)
    } else {
        ancestor_window(p, all, windows)
    };
    if let Some(w) = window {
        if w.scope() == p.scope()
            && ancestor_window(w, all, windows).is_some_and(|o| o.scope() != w.scope())
        {
            return format!("{}:{}:{}", p.uid, w.pid, w.start);
        }
    }
    if let Some(scope) = p.scope() {
        let flatpak = scope
            .rsplit('/')
            .next()
            .and_then(|s| s.strip_prefix("app-flatpak-"))
            .and_then(|s| s.rsplit_once('-'))
            .map(|(app, _)| app);
        return format!("{}:{}", p.uid, flatpak.unwrap_or(scope));
    }
    if p.unit == OLLAMA {
        return format!("ollama:{}", p.uid);
    }
    let mut root = p;
    for _ in 0..48 {
        if windows.contains_key(&root.pid) {
            break;
        }
        let Some((parent, _)) = all.get(&root.parent) else {
            break;
        };
        if parent.uid != p.uid
            || parent.unit != p.unit
            || parent.protected()
            || matches!(parent.program(), "sh" | "bash" | "zsh" | "fish")
        {
            break;
        }
        root = parent;
    }
    format!("{}:{}:{}", p.uid, root.pid, root.start)
}

#[derive(Default)]
struct App {
    key: String,
    name: String,
    bytes: u64,
    reason: &'static str,
    note: &'static str,
    windowed: bool,
    x11: bool,
    members: Vec<Identity>,
    unload: bool,
}

fn processes() -> Processes {
    let mut all = Processes::new();
    for entry in std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .take(16384)
    {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        if let Some((id, rss)) = Identity::read(pid) {
            all.insert(pid, (id, rss));
        }
    }
    all
}

fn scan(kind: Kind, card: Option<&Card>, windows: &HashMap<u32, String>) -> Vec<App> {
    let mut all = processes();
    // Record process identities before attributing the card's counters.
    if kind == Kind::Gpu {
        let vram = card.map(|gpu| vram_users(Some(gpu))).unwrap_or_default();
        for (pid, (_, bytes)) in &mut all {
            *bytes = vram.get(pid).copied().unwrap_or(0);
        }
    }
    let mut windows = windows.clone();
    let x11 = if windows.keys().any(|id| {
        all.get(id)
            .is_none_or(|(p, _)| p.program() == crate::authz::BRIDGE_NAME)
    }) {
        super::x11::owners().filter(|owners| !owners.is_empty())
    } else {
        Some(Default::default())
    };
    if let Some(owners) = &x11 {
        for pid in owners {
            if let Some((p, _)) = all.get(pid) {
                windows.entry(*pid).or_insert_with(|| p.program().into());
            }
        }
    }
    grouped(&all, &windows, x11.as_ref())
}

fn grouped(
    all: &Processes,
    windows: &HashMap<u32, String>,
    x11: Option<&std::collections::HashSet<u32>>,
) -> Vec<App> {
    let mut aliases = HashMap::new();
    for (p, _) in all.values() {
        if let Some(owner) = appimage_owner(p, all, windows) {
            aliases.insert((p.uid, p.scope()), owner);
        }
    }
    let mut groups = HashMap::<String, App>::new();
    for (p, bytes) in all.values() {
        let owner = aliases.get(&(p.uid, p.scope())).copied().unwrap_or(p);
        let app = groups.entry(group(owner, all, windows)).or_default();
        app.bytes = app.bytes.saturating_add(*bytes);
        app.members.push(p.clone());
    }
    let mut apps = groups
        .into_iter()
        .filter(|(_, a)| a.bytes > 0)
        .collect::<Vec<_>>();
    apps.sort_by(|(ka, a), (kb, b)| b.bytes.cmp(&a.bytes).then(ka.cmp(kb)));
    apps.truncate(5);
    apps.into_iter()
        .map(|(key, mut app)| {
            app.members
                .sort_by_key(|p| (!windows.contains_key(&p.pid), p.start, p.pid));
            let root = &app.members[0];
            app.windowed = windows.contains_key(&root.pid);
            app.x11 = app
                .members
                .iter()
                .any(|p| x11.is_some_and(|ids| ids.contains(&p.pid)));
            app.key = format!("{key}:{}:{}", root.pid, root.start);
            let id = windows
                .get(&root.pid)
                .map(String::as_str)
                .unwrap_or(root.program());
            app.name = label(
                &crate::appsearch::lookup_window_app(id)
                    .map(|a| a.name)
                    .unwrap_or_else(|| root.program().to_owned()),
            );
            if key == "desktop" {
                app.name = "Workspace".into();
                app.reason = "Your desktop";
            } else if root.unit == OLLAMA {
                app.name = "Ollama".into();
                app.unload = true;
            } else if root.uid != geteuid().as_raw() {
                app.reason = "Another user runs this app";
            } else if root.protected()
                || app.members.len() > 512
                || (root.scope().is_none() && !app.windowed)
            {
                app.reason = "Your computer needs this";
            } else if !app.windowed
                && app
                    .members
                    .iter()
                    .any(|p| ancestor_window(p, all, windows).is_some())
            {
                app.reason = "Close it in the app that started it";
            } else if !app.windowed && x11.is_none() {
                app.reason = "Close the app in its own window";
            } else if app.members.iter().any(|p| {
                p.runs_others()
                    || (p.pid != root.pid && windows.contains_key(&p.pid) && p.exe != root.exe)
            }) {
                app.note = "This also closes everything started from it.";
            } else if app.x11 {
                app.note = "This asks the X11 window to close.";
            }
            app
        })
        .collect()
}

// The nested fixture only addresses its own Wayland windows. It can never
// signal a process or reach a service, even with arbitrary fixture input.
fn fixture(kind: Kind, windows: &HashMap<u32, String>) -> Vec<App> {
    let mut clients: Vec<_> = windows.iter().collect();
    clients.sort_by_key(|(pid, _)| **pid);
    let mut apps = Vec::new();
    for ((pid, id), size) in clients.into_iter().zip([885, 38, 20]) {
        if let Some((p, _)) = Identity::read(*pid) {
            let name = id.rsplit('.').next().unwrap_or(id);
            apps.push(App {
                key: format!("{}:{}", pid, p.start),
                name: label(name),
                bytes: size,
                members: vec![p],
                ..App::default()
            });
        }
    }
    if apps.is_empty() {
        for (name, size) in [("Blender", 832), ("Zen", 65), ("T3 Code", 31)] {
            apps.push(App {
                key: name.into(),
                name: name.into(),
                bytes: size,
                ..App::default()
            });
        }
    }
    for (name, size, reason) in [
        ("Workspace", 17, "Your desktop"),
        ("Backup", 9, "Another user runs this app"),
    ] {
        apps.push(App {
            key: name.into(),
            name: name.into(),
            bytes: size,
            reason,
            ..App::default()
        });
    }
    for a in &mut apps {
        a.bytes = a.bytes
            * if kind == Kind::Gpu {
                24 << 30
            } else {
                64 << 30
            }
            / 1000;
    }
    apps
}

/// What to call the app of a window. `program` is for one without an app id.
fn app_name(app_id: &str, program: &str) -> String {
    let short = app_id.rsplit('.').next().unwrap_or("");
    label(
        &crate::appsearch::lookup_window_app(app_id)
            .map(|a| a.name)
            .unwrap_or_else(|| if short.is_empty() { program } else { short }.into()),
    )
}

/// The app one window belongs to, for the force close mode.
///
/// [`grouped`] counts what uses memory together, such as a terminal and all that
/// runs in it. Here a wrong guess ends work, so only what surely belongs to the
/// window is in: its process and that one's children, and the rest of its scope
/// if the scope was made for this app. A game started from a terminal or from
/// Steam goes alone.
#[derive(Debug)]
pub(crate) struct Target {
    pub name: String,
    /// Why this app cannot be force closed. Empty if it can.
    pub reason: &'static str,
    /// What else goes with it. Empty if nothing unusual does.
    pub note: &'static str,
    /// The processes to end, the window's owner first.
    members: Vec<Identity>,
    /// The X11 client behind the window, if the X11 bridge shows it.
    pub x11: Option<u32>,
}

impl Target {
    /// Find the app of `win`. Reads every process once, so not for the main
    /// thread. `owner` holds the process that opened the window's connection, and
    /// `same` counts the windows of that connection with the app id of `win`, itself
    /// included.
    pub fn of(
        win: &crate::bus::WinRecord,
        open: &[crate::bus::WinRecord],
        same: usize,
        owner: &OwnedFd,
    ) -> Option<Self> {
        let all = processes();
        // While it runs nothing else gets its number, so `all` has the owner
        // under it and not a later process.
        if !crate::authz::pidfd_alive(owner) {
            return None;
        }
        let bridged = |pid: u32| {
            all.get(&pid)
                .is_some_and(|(p, _)| p.program() == crate::authz::BRIDGE_NAME)
        };
        let mut owners: HashSet<u32> = open.iter().map(|v| v.pid).collect();
        let x11 = if open.iter().any(|v| bridged(v.pid)) {
            let shown = super::x11::shown();
            owners.extend(shown.iter().flatten().map(|w| w.pid));
            owners.retain(|pid| !bridged(*pid));
            if bridged(win.pid) {
                match super::x11::owner_of(&shown?, &win.app_id, same)? {
                    super::x11::Owner::One(pid) => Some(pid),
                    super::x11::Owner::Several => {
                        return Some(Self {
                            name: app_name(&win.app_id, ""),
                            reason: "It is open more than once. Close the others first",
                            note: "",
                            members: Vec::new(),
                            x11: None,
                        })
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        Self::find(x11.unwrap_or(win.pid), x11, &win.app_id, &all, &owners)
    }

    /// `owners` are the processes that own a window.
    fn find(
        owner: u32,
        x11: Option<u32>,
        app_id: &str,
        all: &Processes,
        owners: &HashSet<u32>,
    ) -> Option<Self> {
        let (p, _) = all.get(&owner)?;
        let mut target = Self {
            name: app_name(app_id, p.program()),
            reason: "",
            note: "",
            members: vec![p.clone()],
            x11,
        };
        if p.uid != geteuid().as_raw() {
            target.reason = "Another user runs this app";
            return Some(target);
        }
        // Settings and the like are programs of the desktop. Only the one that
        // owns the window may go, and never a service the desktop runs on.
        if p.shell
            && p.pid != std::process::id()
            && matches!(p.program(), "gjs" | "gjs-console")
            && !p.unit.contains("/session.slice/")
        {
            return Some(target);
        }
        if p.desktop() {
            target.reason = "Your desktop";
            return Some(target);
        }
        if p.protected() {
            target.reason = "Your computer needs this";
            return Some(target);
        }
        let windows: HashMap<u32, String> = owners.iter().map(|w| (*w, String::new())).collect();
        let own_scope = p.scope().filter(|scope| {
            let unit = scope.rsplit('/').next().unwrap_or("");
            let mut inside = all.values().filter(|(q, _)| q.scope() == p.scope());
            unit.starts_with("app-flatpak-")
                || unit.starts_with("app-")
                    && (scope_is_of(unit, app_id)
                        || inside.all(|(q, _)| (p.start, p.pid) <= (q.start, q.pid)))
        });
        target.members.extend(
            all.values()
                .map(|(q, _)| q)
                .filter(|q| {
                    q.pid != p.pid
                        && q.uid == p.uid
                        && match lineage(q, p, all, owners) {
                            Lineage::Other => false,
                            Lineage::Child if q.scope() == p.scope() => true,
                            _ => {
                                own_scope.is_some() && q.scope() == own_scope
                                    || appimage_owner(q, all, &windows) == Some(p)
                            }
                        }
                })
                .cloned(),
        );
        target.members[1..].sort_by_key(|q| (q.start, q.pid));
        if target.members.len() > 512 {
            target.reason = "Too much runs in it";
        }
        if target.members.iter().any(Identity::runs_others) {
            target.note = "This also closes everything started from it";
        }
        Some(target)
    }

    /// End every process of the app. Returns those that got the signal, with a
    /// handle that tells when they are gone. None if the window's owner did not.
    pub fn kill(&self) -> Option<Vec<(u32, Arc<OwnedFd>)>> {
        if !self.reason.is_empty() {
            return None;
        }
        // Take hold of all of them first. Once the owner is gone its children have
        // another parent, and `pin` would no longer know them.
        let pinned: Vec<_> = self
            .members
            .iter()
            .enumerate()
            // Only the window's owner may be a program of the desktop, see `find`.
            .map(|(i, p)| {
                let own = i == 0 && p.shell;
                (p.pid, if own { p.pin_own() } else { p.pin() })
            })
            .collect();
        let mut sent = Vec::new();
        for (pid, fd) in pinned {
            match fd {
                Some(fd) if pidfd_send_signal(&fd, Signal::KILL).is_ok() => {
                    sent.push((pid, Arc::new(fd)));
                }
                _ if sent.is_empty() => return None,
                _ => {}
            }
        }
        (!sent.is_empty()).then_some(sent)
    }
}

/// Whether the launcher made scope `unit` for the app with this id:
/// `app-steam-1234.scope` and "steam", or `app-org.gnome.Maps@1.service`.
fn scope_is_of(unit: &str, app_id: &str) -> bool {
    let unit = unit.replace("\\x2d", "-").to_lowercase();
    let id = app_id.to_lowercase();
    let Some(mut name) = unit.strip_prefix("app-").filter(|_| !id.is_empty()) else {
        return false;
    };
    if let Some(rest) = name.strip_suffix(".scope") {
        name = rest.rsplit_once('-').map_or(rest, |(name, _)| name);
    } else if let Some(rest) = name.strip_suffix(".service") {
        name = rest.split('@').next().unwrap_or(rest);
    }
    let last = |s: &str| s.rsplit('.').next().unwrap_or("").to_owned();
    name == id || last(name) == last(&id)
}

enum Lineage {
    /// The window's process started it.
    Child,
    /// It belongs to another window, or to a tmux or screen server. Those
    /// outlive the terminal that happened to start them.
    Other,
    Unknown,
}

fn lineage(q: &Identity, owner: &Identity, all: &Processes, owners: &HashSet<u32>) -> Lineage {
    let mut q = q;
    for _ in 0..48 {
        if q.pid == owner.pid {
            return Lineage::Child;
        }
        if owners.contains(&q.pid) && q.exe != owner.exe {
            return Lineage::Other;
        }
        let parent = all.get(&q.parent).map(|(p, _)| p);
        if matches!(q.program(), "tmux" | "screen" | "zellij")
            && parent.is_none_or(|p| matches!(p.program(), "systemd" | "init"))
        {
            return Lineage::Other;
        }
        match parent {
            Some(p) if p.start <= q.start => q = p,
            _ => break,
        }
    }
    Lineage::Unknown
}

#[derive(Debug)]
pub(super) struct Stopped {
    at: Instant,
    members: HashMap<u32, Identity>,
}

impl Stopped {
    fn ready(&self) -> bool {
        self.at.elapsed() >= Duration::from_secs(5)
    }
}

pub(crate) struct Session {
    silent: bool,
    pub warning: Arc<Warning>,
    shared: Arc<SharedState>,
    source: super::Source,
    rows: Vec<(u64, App)>,
    next: u64,
    opened: Option<Instant>,
}

impl Session {
    /// `silent`: the user chose "None" as the alert sound.
    pub fn new(
        warning: Arc<Warning>,
        shared: Arc<SharedState>,
        source: super::Source,
        silent: bool,
    ) -> Self {
        Self {
            silent,
            warning,
            shared,
            source,
            rows: Vec::new(),
            next: 0,
            opened: None,
        }
    }

    fn card(&self) -> Option<Card> {
        let super::Source::Primary(Some((device, _))) = &self.source else {
            return None;
        };
        Card::from_device(device)
    }

    fn nested(&self) -> bool {
        matches!(self.source, super::Source::Nested(_))
    }

    fn refresh(&mut self) -> String {
        let w = &self.warning;
        let used = w.used.load(Ordering::Acquire);
        let mut rows = Vec::new();
        if w.live() {
            let windows = self
                .shared
                .windows_snapshot()
                .into_iter()
                .map(|v| (v.pid, v.app_id))
                .collect();
            let apps = if self.nested() {
                fixture(w.kind, &windows)
            } else {
                let card = if w.kind == Kind::Gpu {
                    self.card()
                } else {
                    None
                };
                scan(w.kind, card.as_ref(), &windows)
            };
            let mut other = used;
            let stopped = w.stopped.lock().unwrap_or_else(|e| e.into_inner());
            self.rows = apps
                .into_iter()
                .map(|app| {
                    let previous = self
                        .rows
                        .iter()
                        .find(|(_, a)| a.key == app.key && a.name == app.name);
                    let id = match previous {
                        Some((id, _)) => *id,
                        None => {
                            self.next += 1;
                            self.next
                        }
                    };
                    let pending = stopped.get(&app.key);
                    let force = pending.is_some_and(|s| s.ready()) && app.reason.is_empty();
                    let reason = if force {
                        "You will lose unsaved changes."
                    } else if pending.is_some() && app.reason.is_empty() {
                        "Waiting for the app to close"
                    } else if app.reason.is_empty() {
                        app.note
                    } else {
                        app.reason
                    };
                    let stop = app.reason.is_empty() && (pending.is_none() || force);
                    rows.push(json!({
                        "id": id, "name": app.name, "bytes": app.bytes,
                        "reason": reason, "stop": stop, "force": force
                    }));
                    other = other.saturating_sub(app.bytes);
                    (id, app)
                })
                .collect();
            if other > 0 {
                rows.push(json!({"id":0,"name":"Other apps","bytes":other}));
            }
        }
        self.opened.get_or_insert_with(Instant::now);
        json!({"gpu":w.kind==Kind::Gpu,"total":w.total,"used":used,"rows":rows,"enough":!w.live()})
            .to_string()
    }

    pub fn request(&mut self, line: &str, token: &str, tx: &Sender<DbusCmd>) -> String {
        self.warning.touch();
        if let Some(rgb) = line.strip_prefix("MEMORY ") {
            let Ok(colour) = u32::from_str_radix(rgb, 16) else {
                return "ERR".into();
            };
            self.warning.background.store(colour, Ordering::Release);
            return self.refresh();
        }
        self.stop(line, token, tx).unwrap_or("ERR").into()
    }

    fn stop(&self, line: &str, token: &str, tx: &Sender<DbusCmd>) -> Option<&'static str> {
        let (verb, id) = line.split_once(' ')?;
        let id = id.parse::<u64>().ok()?;
        let (_, app) = self.rows.iter().find(|(i, _)| *i == id)?;
        let w = &self.warning;
        if !app.reason.is_empty()
            || !w.live()
            || self.opened?.elapsed() < Duration::from_millis(650)
        {
            return None;
        }
        let force = verb == "FORCE";
        let stopped = w.stopped.lock().ok()?;
        let prior = stopped.get(&app.key);
        if !matches!(verb, "STOP" | "FORCE")
            || force != prior.is_some()
            || prior.is_some_and(|s| !s.ready())
        {
            return None;
        }
        let mut pinned = Vec::new();
        if !app.unload {
            for member in &app.members {
                // A new child or a new instance joining the group after
                // the polite request does not inherit permission to kill.
                if prior.is_some_and(|s| s.members.get(&member.pid) != Some(member)) {
                    continue;
                }
                if let Some(fd) = member.pin() {
                    pinned.push((member, Arc::new(fd)));
                }
            }
            // Do not turn a vanished window owner into a signal to its helpers.
            if pinned.first().map(|(p, _)| *p) != app.members.first() || pinned.is_empty() {
                return None;
            }
        }
        drop(stopped);
        let (reply, rx) = std::sync::mpsc::channel();
        tx.send(DbusCmd::MemoryClose(
            token.into(),
            pinned.iter().map(|(p, fd)| (p.pid, fd.clone())).collect(),
            force,
            reply,
        ))
        .ok()?;
        let mut windows = rx.recv_timeout(Duration::from_secs(1)).ok()?;
        if !w.live() || self.shared.session_locked.load(Ordering::Acquire) {
            return None;
        }
        if app.unload && !self.nested() {
            let kfd = if w.kind == Kind::Gpu {
                kfd_vram(Some(&self.card()?))
            } else {
                Vec::new()
            };
            return app
                .members
                .iter()
                .any(|p| {
                    p.unit == OLLAMA
                        && Identity::read(p.pid).is_some_and(|(current, ram)| {
                            current == *p
                                && match w.kind {
                                    Kind::Ram => ram > 0,
                                    Kind::Gpu => kfd.iter().any(|(pid, b)| *pid == p.pid && *b > 0),
                                }
                        })
                })
                .then_some("UNLOAD");
        }
        if !force && !self.nested() {
            if app.x11 {
                windows |= super::x11::close(|pid| {
                    pinned.iter().any(|(p, fd)| p.pid == pid && p.valid(fd))
                })?;
            }
            // A window that disappeared, or an ownership lookup that failed,
            // must never turn a close request into a signal.
            if !windows {
                if app.windowed {
                    return None;
                }
                // A new bridge window can appear between refresh and click.
                let current = self.shared.windows_snapshot();
                if current.iter().any(|v| {
                    Identity::read(v.pid)
                        .is_none_or(|(p, _)| p.program() == crate::authz::BRIDGE_NAME)
                }) {
                    let owners = super::x11::owners().filter(|owners| !owners.is_empty())?;
                    if pinned.iter().any(|(p, _)| owners.contains(&p.pid)) {
                        return None;
                    }
                }
            }
        }
        if !windows && !self.nested() {
            let signal = if force { Signal::KILL } else { Signal::TERM };
            // Check all of them first: the end of one gives its children another
            // parent, and they would no longer pass.
            let valid: Vec<_> = pinned.iter().filter(|(p, fd)| p.valid(fd)).collect();
            let mut sent = false;
            for (_, fd) in valid {
                sent |= pidfd_send_signal(fd, signal).is_ok();
            }
            if !sent {
                return None;
            }
        }
        if !force {
            w.stopped.lock().ok()?.insert(
                app.key.clone(),
                Stopped {
                    at: Instant::now(),
                    members: pinned.iter().map(|(p, _)| (p.pid, (*p).clone())).collect(),
                },
            );
            if windows {
                // This notice is the only one, the prompt adds none when it ends.
                w.fallback.store(true, Ordering::Release);
                notify(
                    w.clone(),
                    tx.clone(),
                    self.shared.session_locked.clone(),
                    Some(pinned.into_iter().map(|(_, fd)| fd).collect()),
                    false,
                    self.silent,
                );
            }
        }
        Some(if windows { "CLOSE" } else { "SENT" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn app(pid: u32, exe: &str, unit: &str) -> Identity {
        Identity {
            pid,
            uid: geteuid().as_raw(),
            exe: format!("/usr/bin/{exe}"),
            unit: unit.into(),
            ..Identity::default()
        }
    }

    #[test]
    fn scopes_flatpak_and_process_trees_do_not_depend_on_window_names() {
        let p = app(810001, "browser", "/user.slice/app.slice/run-1.scope");
        let mut child = app(810002, "renderer", "/user.slice/app.slice/run-1.scope/sub");
        let mut all = HashMap::from([(p.pid, (p.clone(), 0))]);
        let windows = HashMap::from([(p.pid, "Editor".into())]);
        assert_eq!(group(&p, &all, &windows), group(&child, &all, &windows));
        child.unit = "/user.slice/app.slice/run-2.scope".into();
        assert_ne!(group(&p, &all, &windows), group(&child, &all, &windows));
        let flat = app(
            810003,
            "browser",
            "/app.slice/app-flatpak-org.example.App-7.scope",
        );
        child.unit = "/app.slice/app-flatpak-org.example.App-99.scope".into();
        assert_eq!(group(&flat, &all, &windows), group(&child, &all, &windows));
        let mut parent = p;
        parent.unit.clear();
        all.insert(parent.pid, (parent.clone(), 0));
        child.unit.clear();
        child.parent = parent.pid;
        assert_eq!(
            group(&parent, &all, &windows),
            group(&child, &all, &windows)
        );
        child.uid += 1;
        assert_ne!(
            group(&parent, &all, &windows),
            group(&child, &all, &windows)
        );
    }

    // Selected PID, PPID, program and cgroup fields from the desktop.
    fn process(pid: u32, parent: u32, exe: &str, scope: &str) -> (u32, (Identity, u64)) {
        let mut p = app(
            pid,
            exe,
            &format!("/user.slice/user-1000.slice/user@1000.service/app.slice/{scope}"),
        );
        p.parent = parent;
        if exe.starts_with('/') {
            p.exe = exe.into();
        }
        (pid, (p, 1))
    }

    #[test]
    fn sandbox_helpers_and_protected_siblings_do_not_hide_stop() {
        let scope = "app-flatpak-app.zen_browser.zen-1555462174.scope";
        let all = HashMap::from([
            process(130330, 2233, "bwrap", scope),
            process(130338, 130337, "xdg-dbus-proxy", scope),
            process(130342, 130341, "/app/zen/zen", scope),
            process(130519, 130342, "pipewire", scope),
        ]);
        let windows = HashMap::from([(130342, "Zen".into())]);
        let apps = grouped(&all, &windows, Some(&Default::default()));
        assert_eq!(apps.len(), 1);
        assert!(apps[0].reason.is_empty());
        assert_eq!(apps[0].members[0].pid, 130342);
        assert!(!all[&130338].0.protected());
        assert!(all[&130519].0.protected());
        assert!(!app(13, "the-editor", scope).desktop());
        assert!(!app(14, "workspace-copy", scope).desktop());
    }

    #[test]
    fn appimage_mount_and_renderers_join_the_owner_but_agent_jobs_stay_separate() {
        let main = "app-com.t3tools.T3Code-914183.scope";
        let run = "run-p914183-i931766.scope";
        let agent="app-t3code.slice/app-t3code-agents.slice/app-t3code-agents-744f20edbdcc.slice/t3code-claude-2daad771.scope";
        let exe = "/tmp/.mount_T3-CodaDDLci/t3code";
        let mut all = HashMap::from([
            process(914183, 913547, exe, main),
            process(914188, 2233, "T3-Code.AppImage", run),
            process(914199, 914183, exe, run),
            process(914242, 914199, exe, run),
            process(914592, 914183, exe, main),
            process(135306, 914592, "systemd-inhibit", main),
            process(799379, 914592, "agent", agent),
            process(821855, 799379, "dbus-run-session", agent),
        ]);
        all.get_mut(&914183).unwrap().1 = 0;
        let windows = HashMap::from([(914183, "T3 Code".into())]);
        let apps = grouped(&all, &windows, Some(&Default::default()));
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].bytes, 5);
        assert_eq!(apps[0].members[0].pid, 914183);
        assert!(apps[0].reason.is_empty() && apps[0].windowed);
        assert!(!apps[0].note.is_empty());
        assert_eq!(apps[1].bytes, 2);
        assert!(!apps[1].reason.is_empty());
        all.get_mut(&799379).unwrap().0.parent = 2233;
        assert!(grouped(&all, &windows, Some(&Default::default()))[1]
            .reason
            .is_empty());
    }

    #[test]
    fn stopping_a_window_an_agent_opened_spares_the_agent() {
        let main = "app-com.t3tools.T3Code-914183.scope";
        let agent = "app-t3code.slice/t3code-claude-2daad771.scope";
        let all = HashMap::from([
            process(914183, 913547, "/tmp/.mount_T3-CodaDDLci/t3code", main),
            process(799379, 914183, "claude", agent),
            process(799400, 799379, "cargo", agent),
            process(799500, 799379, "blender", agent),
            process(799501, 799500, "blender-helper", agent),
        ]);
        let windows = HashMap::from([(914183, "T3 Code".into()), (799500, "Blender".into())]);
        let apps = grouped(&all, &windows, Some(&Default::default()));
        let row = |pid| apps.iter().find(|a| a.members[0].pid == pid).unwrap();
        let mut pids: Vec<_> = row(799500).members.iter().map(|p| p.pid).collect();
        pids.sort();
        assert_eq!(pids, [799500, 799501]);
        assert!(row(799500).reason.is_empty() && row(799500).windowed);
        let rest = apps
            .iter()
            .find(|a| a.members.iter().any(|p| p.pid == 799379))
            .unwrap();
        assert!(!rest.reason.is_empty() && rest.members.len() == 2);
        assert_eq!(row(914183).members.len(), 1);
    }

    #[test]
    fn a_job_in_its_own_run_scope_never_joins_the_app_that_started_it() {
        let main = "app-com.t3tools.T3Code-914183.scope";
        let all = HashMap::from([
            process(914183, 913547, "/tmp/.mount_T3-CodaDDLci/t3code", main),
            process(914592, 914183, "agent", main),
            process(990001, 914592, "render", "run-p990001-i990002.scope"),
        ]);
        let windows = HashMap::from([(914183, "T3 Code".into())]);
        let apps = grouped(&all, &windows, Some(&Default::default()));
        let job = apps.iter().find(|a| a.members[0].pid == 990001).unwrap();
        assert!(job.members.len() == 1 && !job.reason.is_empty());
        assert_eq!(apps.len(), 2);
    }

    #[test]
    fn terminal_warns_about_children_and_x11_never_falls_back_to_term() {
        let unit = "app-flatpak-com.raggesilver.BlackBox-1119574615.scope";
        let all = HashMap::from([
            process(921162, 921158, "/app/bin/blackbox", unit),
            process(921163, 921162, "bash", unit),
            process(921164, 921163, "editor", unit),
        ]);
        let windows = HashMap::from([(921162, "BlackBox".into())]);
        let apps = grouped(&all, &windows, Some(&Default::default()));
        assert!(apps[0].reason.is_empty() && apps[0].note.contains("everything started"));
        let unresolved = grouped(&all, &HashMap::new(), None);
        assert!(!unresolved[0].reason.is_empty());
        let clients = grouped(&all, &windows, Some(&[921162].into()));
        assert!(clients[0].windowed && clients[0].x11);
    }

    #[test]
    fn service_worker_can_own_all_the_memory() {
        let mut server = app(1651, "ollama", OLLAMA);
        server.uid = 948;
        let mut child = app(1652, "llama-server", OLLAMA);
        child.uid = 948;
        let all = HashMap::from([(1651, (server, 0)), (1652, (child, 1024))]);
        let apps = grouped(&all, &HashMap::new(), None);
        assert!(apps[0].unload && apps[0].name == "Ollama");
        assert!(apps[0].members.iter().all(Identity::protected));
    }

    #[test]
    fn session_services_and_other_users_never_get_a_signal() {
        for program in [
            "workspace-core",
            "workspace-lock",
            "systemd",
            "pipewire",
            "wireplumber",
            "xdg-desktop-portal",
            "sddm",
            "gnome-keyring-daemon",
            "dbus-broker",
            "Xwayland",
        ] {
            assert!(
                app(810000, program, "/app.slice/run-1.scope").protected(),
                "{program}"
            );
        }
        let desktop = app(810000, "gjs", "/session.slice/workspace-bar.service");
        assert!(desktop.desktop() && desktop.protected());
        assert!(app(810001, "helper", "/session.slice/other.service").protected());
        let mut other = app(810001, "browser", "/app.slice/run-1.scope");
        other.uid += 1;
        assert!(other.pin().is_none());
    }

    #[test]
    fn force_close_takes_the_app_of_the_window_and_nothing_else() {
        let term = "app-com.example.Terminal-914183.scope";
        let steam = "app-steam-915000.scope";
        let agent = "app-t3code.slice/t3code-claude-2daad771.scope";
        let mut all = HashMap::from([
            process(2233, 1, "systemd", "init.scope"),
            process(914183, 2233, "kitty", term),
            process(914200, 914183, "fish", term),
            process(914300, 914200, "tmux", term),
            process(914400, 2233, "tmux", term),
            process(914401, 914400, "claude", term),
            // Started from the terminal, one of them cut loose from it.
            process(914500, 914200, "blender", term),
            process(914501, 914500, "blender-helper", term),
            process(914600, 2233, "godot", term),
            // Steam's window belongs to a child of it, and so does a game.
            process(915000, 2233, "steam", steam),
            process(915001, 915000, "steamwebhelper", steam),
            process(915002, 915001, "steamwebhelper", steam),
            process(915100, 915000, "game", steam),
            process(916000, 2233, "claude", agent),
            process(916001, 916000, "cargo", agent),
            process(916100, 2233, "editor", agent),
        ]);
        let owners = HashSet::from([914183, 914500, 914600, 915001, 915100, 916100]);
        let ends = |pid, id: &str| {
            let t = Target::find(pid, None, id, &all, &owners).unwrap();
            assert!(t.reason.is_empty());
            assert_eq!(t.members[0].pid, pid, "the window's owner first");
            t.members.iter().map(|p| p.pid).collect::<Vec<_>>()
        };
        // The tmux client goes with the terminal, the tmux server stays, and so
        // do the apps that have a window of their own.
        assert_eq!(ends(914183, "kitty"), [914183, 914200, 914300]);
        assert_eq!(ends(914500, "blender"), [914500, 914501]);
        assert_eq!(ends(914600, "org.godotengine.Editor"), [914600]);
        assert_eq!(ends(915001, "steam"), [915001, 915000, 915002]);
        assert_eq!(ends(915100, "steam_app_7"), [915100]);
        // An app an agent started and cut loose never takes the agent along.
        assert_eq!(ends(916100, "editor"), [916100]);

        // A window of the desktop's own programs goes alone.
        let p = &mut all.get_mut(&914500).unwrap().0;
        p.shell = true;
        p.exe = "/usr/bin/gjs-console".into();
        let t = Target::find(914500, None, "x", &all, &owners).unwrap();
        assert!(t.reason.is_empty() && t.members.len() == 1);
        // The bars and the wallpaper are services of the session.
        all.get_mut(&914500).unwrap().0.unit =
            "/user.slice/session.slice/workspace-bar.service".into();
        let t = Target::find(914500, None, "x", &all, &owners).unwrap();
        assert!(!t.reason.is_empty());
        assert!(t.kill().is_none());
        all.get_mut(&914600).unwrap().0.uid += 1;
        let t = Target::find(914600, None, "x", &all, &owners).unwrap();
        assert!(!t.reason.is_empty());
        assert!(Target::find(4242, None, "x", &all, &owners).is_none());
    }

    #[test]
    fn a_scope_names_the_app_it_was_made_for() {
        for (unit, id) in [
            ("app-steam-1234.scope", "steam"),
            (
                "app-com.mitchellh.ghostty-12.scope",
                "com.mitchellh.ghostty",
            ),
            ("app-org.gnome.Maps@1.service", "org.gnome.Maps"),
            ("app-org.gnome.Nautilus.service", "org.gnome.Nautilus"),
            ("app-my\\x2dapp-9.scope", "My-App"),
        ] {
            assert!(scope_is_of(unit, id), "{unit}");
        }
        for (unit, id) in [
            ("app-steam-1234.scope", "steam_app_7"),
            ("app-kitty-1.scope", "blender"),
            ("app-kitty-1.scope", ""),
            ("t3code-claude-1.scope", "claude"),
        ] {
            assert!(!scope_is_of(unit, id), "{unit}");
        }
    }

    /// `spawn` returns a moment before the kernel shows the new program.
    fn started(child: &std::process::Child) -> Identity {
        let own = Identity::read(std::process::id()).unwrap().0.exe;
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let (p, _) = Identity::read(child.id()).unwrap();
            // While it starts, the kernel has no file for it for a moment.
            if p.exe != own && p.exe.starts_with('/') {
                return p;
            }
            assert!(std::time::Instant::now() < end, "it never started");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn a_program_keeps_its_name_when_an_update_replaces_it() {
        let file = std::env::temp_dir().join(format!("workspace-lock-{}", std::process::id()));
        // Copied by a program of its own: a file that this process still has open for
        // writing cannot be run, and another test may start a program just then.
        let copy = std::process::Command::new("cp")
            .arg("/usr/bin/sleep")
            .arg(&file)
            .status()
            .unwrap();
        assert!(copy.success());
        let mut child = std::process::Command::new(&file).arg("20").spawn().unwrap();
        std::fs::remove_file(&file).unwrap();
        let exe = started(&child).exe;
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(Some(&*exe), file.to_str());
    }

    #[test]
    fn force_close_needs_the_owner_to_be_still_there() {
        let mut child = std::process::Command::new("/usr/bin/sleep")
            .arg("20")
            .spawn()
            .unwrap();
        let owner = pidfd_open(Pid::from_child(&child), PidfdFlags::empty()).unwrap();
        // This process stands in for one that got the number of the owner.
        let win = crate::bus::WinRecord {
            id: 1,
            title: "Sleep".into(),
            app_id: "sleep".into(),
            workspace: 1,
            focused: true,
            geometry: (0, 0, 100, 100),
            pid: std::process::id(),
            output: String::new(),
            states: vec![],
        };
        assert!(Target::of(&win, &[], 1, &owner).is_some());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(Target::of(&win, &[], 1, &owner).is_none());
    }

    #[test]
    fn force_close_ends_the_process_it_pinned() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = std::process::Command::new("/usr/bin/sleep")
            .arg("20")
            .spawn()
            .unwrap();
        let p = started(&child);
        let spared = p.protected();
        let mut t = Target {
            name: "Sleep".into(),
            reason: "",
            note: "",
            members: vec![p],
            x11: None,
        };
        // Another program took the process id meanwhile.
        t.members[0].start += 1;
        assert!(t.kill().is_none());
        t.members[0].start -= 1;
        let sent = t.kill();
        assert_eq!(sent.is_none(), spared);
        if spared {
            child.kill().unwrap();
        }
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
    }

    #[test]
    fn force_close_also_ends_the_children_of_the_window() {
        use std::io::BufRead;
        let mut owner = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 21 & echo $!; wait; :"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(owner.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let first = line.trim().parse().unwrap();
        // Until then it is still a copy of the shell.
        while std::fs::read_to_string(format!("/proc/{first}/comm")).unwrap() != "sleep\n" {
            std::thread::yield_now();
        }
        let exists = |pid: u32| Identity::read(pid).map(|(p, _)| p);
        let members = vec![exists(owner.id()).unwrap(), exists(first).unwrap()];
        let spared = members[0].protected();
        let t = Target {
            name: "Shell".into(),
            reason: "",
            note: "",
            members,
            x11: None,
        };
        let sent = t.kill();
        if spared {
            owner.kill().unwrap();
            owner.wait().unwrap();
            // SAFETY: plain system call on the process this test started.
            unsafe { libc::kill(first as i32, libc::SIGKILL) };
            return;
        }
        assert_eq!(sent.unwrap().len(), 2);
        owner.wait().unwrap();
    }

    #[test]
    fn pidfd_and_original_identity_must_both_match() {
        let mut child = std::process::Command::new("/usr/bin/sleep")
            .arg("3")
            .spawn()
            .unwrap();
        let fd = pidfd_open(Pid::from_child(&child), PidfdFlags::empty()).unwrap();
        let p = started(&child);
        assert!(p.valid(&fd));
        let mut changed = p.clone();
        changed.start += 1;
        assert!(!changed.valid(&fd));
        changed = p.clone();
        changed.unit.push_str("/another.scope");
        assert!(!changed.valid(&fd));
        changed = p.clone();
        changed.exe.push_str("-new");
        assert!(!changed.valid(&fd));
        pidfd_send_signal(&fd, Signal::TERM).unwrap();
        child.wait().unwrap();
        assert!(!p.valid(&fd));
    }

    #[test]
    fn only_a_later_force_request_can_kill_the_original_windowless_child() {
        use std::io::BufRead;
        use std::os::unix::process::ExitStatusExt;
        // The pipe keeps this child alive until force stop or test teardown.
        let mut child = std::process::Command::new("/usr/bin/sh")
            .args(["-c", "trap '' TERM; echo ready; read answer"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        let p = started(&child);
        if p.protected() {
            child.kill().unwrap();
            child.wait().unwrap();
            return;
        }
        let w = Arc::new(Warning::new(super::super::watch::Reading {
            kind: Kind::Ram,
            total: 100,
            used: 98,
        }));
        let mut session = Session::new(
            w.clone(),
            SharedState::new(0, 1),
            super::super::Source::Primary(None),
            false,
        );
        session.rows.push((
            1,
            App {
                key: "test".into(),
                members: vec![p],
                ..App::default()
            },
        ));
        let (tx, rx) = calloop::channel::channel();
        session.opened = Some(Instant::now());
        assert_eq!(session.request("STOP 1", "token", &tx), "ERR");
        session.opened = Some(Instant::now() - Duration::from_secs(1));
        assert_eq!(session.request("FORCE 1", "token", &tx), "ERR");
        assert_eq!(session.request("STOP 2", "token", &tx), "ERR");
        let worker = std::thread::spawn(move || {
            for expected in [false, true] {
                let DbusCmd::MemoryClose(ns, handles, force, reply) = rx.recv().unwrap() else {
                    panic!("wrong command")
                };
                assert_eq!(ns, "token");
                assert_eq!(handles.len(), 1);
                assert_eq!(force, expected);
                reply.send(false).unwrap();
            }
        });
        assert_eq!(session.request("STOP 1", "token", &tx), "SENT");
        assert_eq!(session.request("FORCE 1", "token", &tx), "ERR");
        assert!(child.try_wait().unwrap().is_none());
        w.stopped.lock().unwrap().get_mut("test").unwrap().at -= Duration::from_secs(6);
        session.rows[0].1.members[0].start += 1;
        assert_eq!(session.request("FORCE 1", "token", &tx), "ERR");
        session.rows[0].1.members[0].start -= 1;
        assert_eq!(session.request("FORCE 1", "token", &tx), "SENT");
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
        worker.join().unwrap();
    }

    #[test]
    fn a_name_is_short_plain_text_without_direction_overrides() {
        assert_eq!(label("a\n\u{202e}<b>"), "a<b>");
        assert_eq!(label(&"β".repeat(90)).chars().count(), 48);
    }
}
