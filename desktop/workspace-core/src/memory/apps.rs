use super::panel::{Act, Line, View, ROWS};
use super::{notify, Kind, News, Warning};
use crate::bus::{DbusCmd, SharedState};
use crate::gpureset::{kfd_vram, read_small, vram_users, Card};
use calloop::channel::Sender;
use smithay::reexports::rustix::process::{
    geteuid, pidfd_open, pidfd_send_signal, Pid, PidfdFlags, Signal,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
struct Identity {
    pid: u32,
    start: u64,
    parent: u32,
    uid: u32,
    unit: String,
    exe: String,
    shell: bool,
    /// An app that another app asked for, see [`mark_opened`].
    opened: bool,
    /// Such an app that has a window of its own, or had one.
    had_window: bool,
}

/// The same process with the same rights. What [`mark_opened`] found out about it since
/// then makes it no other one.
impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        let key = |p: &Self| (p.pid, p.start, p.parent, p.uid, p.shell);
        key(self) == key(other) && self.unit == other.unit && self.exe == other.exe
    }
}

fn field<'a>(status: &'a str, name: &str) -> Option<&'a str> {
    status
        .lines()
        .find_map(|s| s.strip_prefix(name))?
        .split_whitespace()
        .next()
}

fn is_gjs(exe: &str) -> bool {
    matches!(exe, "/usr/bin/gjs" | "/usr/bin/gjs-console")
}

/// Whether the systemd unit is a service of the desktop. The bars and the wallpaper run
/// in the slice of the apps.
fn own_service(unit: &str) -> bool {
    ["/session.slice/", "/app.slice/"].iter().any(|slice| {
        unit.split_once(slice)
            .is_some_and(|(_, unit)| unit.starts_with("workspace-") && unit.ends_with(".service"))
    })
}

/// Whether a gjs runs a part of the desktop. Only its command line tells, and while
/// memory is full Linux can take seconds to fetch that from the swap. So this looks only
/// if the unit does not say it, and once for each process. A window of Settings has a
/// group of its own like every app, and can be stopped like one.
fn script_of_the_desktop(pid: u32, start: u64, unit: &str) -> bool {
    static KNOWN: Mutex<BTreeMap<(u32, u64), bool>> = Mutex::new(BTreeMap::new());
    if own_service(unit) {
        return true;
    }
    if app_scope(unit).is_some() {
        return false;
    }
    let known = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(is) = known().get(&(pid, start)) {
        return *is;
    }
    let is = crate::authz::pid_allowed(pid);
    let mut known = known();
    if known.len() >= 256 {
        known.clear();
    }
    known.insert((pid, start), is);
    is
}

/// Whether this is the unit of the message bus or of the portal. They start what another
/// app asks for, such as the browser for a link or the file manager for a folder. It then
/// stays in their unit, unless systemd starts it for them.
fn starter(unit: &str) -> bool {
    ["/dbus.service", "/xdg-desktop-portal.service"]
        .iter()
        .any(|name| unit.ends_with(name))
}

/// The apps that [`mark_opened`] found, as the number and the start of each process, and
/// whether it had a window of its own.
fn opened() -> MutexGuard<'static, BTreeMap<(u32, u64), bool>> {
    static KNOWN: Mutex<BTreeMap<(u32, u64), bool>> = Mutex::new(BTreeMap::new());
    KNOWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tell the apps in the unit of the message bus or the portal from the services there. An
/// app has a window, or was started by one that has. This is remembered, because an app
/// can close its window and go on running.
fn mark_opened(all: &mut Processes, windowed: impl Fn(u32) -> bool) {
    let app = |p: &Identity| {
        let p = Identity {
            opened: true,
            ..p.clone()
        };
        !p.foreign() && !p.desktop() && !p.protected() && p.container().is_none()
    };
    let from_app = |p: &Identity| {
        let mut p = p;
        for _ in 0..48 {
            if p.opened || windowed(p.pid) {
                return app(p);
            }
            match all.get(&p.parent) {
                Some((q, _)) if q.unit == p.unit && q.uid == p.uid && q.start <= p.start => p = q,
                _ => break,
            }
        }
        false
    };
    let found: Vec<_> = all
        .values()
        .map(|(p, _)| p)
        .filter(|p| starter(&p.unit) && app(p))
        .map(|p| (p, p.had_window || windowed(p.pid)))
        .filter(|(p, window)| p.had_window != *window || !p.opened && from_app(p))
        .map(|(p, window)| (p.pid, p.start, window))
        .collect();
    let mut known = opened();
    if known.len() > 1024 {
        known.retain(|(pid, start), _| all.get(pid).is_some_and(|(p, _)| p.start == *start));
    }
    for (pid, start, window) in found {
        *known.entry((pid, start)).or_default() |= window;
        if let Some((p, _)) = all.get_mut(&pid) {
            (p.opened, p.had_window) = (true, window);
        }
    }
}

/// The group that systemd made for one app.
fn app_scope(unit: &str) -> Option<&str> {
    let (_, tail) = unit.split_once("/app.slice/")?;
    let name = tail
        .split('/')
        .find(|s| s.ends_with(".scope") || s.starts_with("app-") && s.ends_with(".service"))?;
    let end = unit.find(name)? + name.len();
    unit.get(..end)
}

impl Identity {
    /// The process, and the bytes it has for itself in memory and in swap.
    fn read(pid: u32) -> Option<(Self, [u64; 2])> {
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
                || is_gjs(p) && script_of_the_desktop(pid, start, &unit)
        });
        // For a program of another user the kernel tells only this short name.
        let exe =
            binary.unwrap_or_else(|| comm.split_once('(').map_or("", |(_, s)| s).replace('/', ""));
        let bytes = ["RssAnon:", "VmSwap:"].map(|name| {
            let kb = field(&status, name).and_then(|s| s.parse::<u64>().ok());
            kb.unwrap_or(0).saturating_mul(1024)
        });
        let known = starter(&unit)
            .then(|| opened().get(&(pid, start)).copied())
            .flatten();
        Some((
            Self {
                pid,
                start,
                parent,
                uid,
                opened: known.is_some(),
                had_window: known == Some(true),
                unit,
                exe,
                shell,
            },
            bytes,
        ))
    }

    fn program(&self) -> &str {
        self.exe.rsplit('/').next().unwrap_or("")
    }

    /// The name without what NixOS adds. It puts a script with the name of the program in
    /// front of many of them, and calls the program ".kwalletd6-wrapped".
    fn plain_program(&self) -> &str {
        let name = self.program();
        name.strip_prefix('.')
            .and_then(|s| s.trim_end_matches('_').strip_suffix("-wrapped"))
            .unwrap_or(name)
    }

    fn desktop(&self) -> bool {
        self.shell || self.pid == std::process::id() || own_service(&self.unit)
    }

    /// The container of Docker, Podman or another tool that it runs in. One with a
    /// systemd of its own has more groups below that.
    fn container(&self) -> Option<&str> {
        let mut end = 0;
        for part in self.unit.split('/') {
            end += part.len();
            let tools = [
                "docker-",
                "libpod-",
                "cri-containerd-",
                "crio-",
                "lxc.payload",
            ];
            if tools.iter().any(|s| part.starts_with(s)) {
                return self.unit.get(..end);
            }
            end += 1;
        }
        None
    }

    /// The service of the system that it belongs to, such as a database.
    fn service(&self) -> Option<&str> {
        let at = self.unit.find("/system.slice/")?;
        let end = self.unit[at..].find(".service")? + ".service".len();
        self.unit.get(..at + end)
    }

    /// A program the user can end, but only with the password of an administrator.
    fn foreign(&self) -> bool {
        self.uid != geteuid().as_raw()
    }

    /// Without it the computer or the session stops working.
    fn needed(&self) -> bool {
        // The login session itself hangs on a shell script.
        let session = self.unit.contains("/session-")
            && matches!(self.program(), "sh" | "bash" | "dash" | "zsh" | "fish");
        self.pid <= 1
            || self.container().is_none()
                && (session
                    || self.vital()
                    || self.foreign()
                        && [
                            "NetworkManager",
                            "wpa_supplicant",
                            "dockerd",
                            "containerd",
                            "udisksd",
                        ]
                        .iter()
                        .any(|s| self.program().starts_with(s)))
    }

    fn protected(&self) -> bool {
        // What runs in a container belongs to no part of this system.
        let system = ["/session.slice/", "/init.scope"];
        !self.exe.starts_with('/')
            || self.needed()
            || !self.opened
                && self.container().is_none()
                && system.iter().any(|s| self.unit.contains(s))
    }

    fn vital(&self) -> bool {
        let name = self.plain_program();
        let unit = self.unit.rsplit('/').next().unwrap_or("");
        // Many apps start this way, such as "dbus-:1.2-org.gnome.Nautilus@0.service".
        let by_bus = unit.starts_with("dbus-:") || self.opened;
        // These are per-app wrappers, not the user's service manager or bus.
        let helper = (self.scope().is_some() || self.opened)
            && matches!(
                name,
                "xdg-dbus-proxy" | "systemd-inhibit" | "dbus-run-session"
            );
        matches!(name, "workspace-core" | "workspace-lock")
            // The build for NixOS has the wrapped name in this constant.
            || self.program() == crate::authz::BRIDGE_NAME
            || self.desktop()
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
                // These ask for passwords. The bus can start them in its own unit.
                "pinentry",
                "gcr-prompter",
                "gcr-ssh",
                "gcr4-ssh",
                "ksecretd",
                "kiod",
            ]
            .iter()
            .any(|s| !helper && name.starts_with(s) || unit.starts_with(s) && !by_bus)
            // An app can have such a name too, but it runs in a scope.
            || !self.opened
                && unit.ends_with(".service")
                && ["portal", "keyring", "secrets"].iter().any(|s| unit.contains(s))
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
        app_scope(&self.unit)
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

    /// For a program of another user. A signal needs a password, looking does not.
    fn pin_foreign(&self) -> Option<OwnedFd> {
        if self.needed() || self.desktop() {
            return None;
        }
        let pid = Pid::from_raw(self.pid.try_into().ok()?)?;
        let fd = pidfd_open(pid, PidfdFlags::empty()).ok()?;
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
    // Newer Electron apps move into a slice of their own below the same parent.
    let near = owner_parent.strip_prefix(parent).is_some_and(|rest| {
        rest.is_empty() || rest.starts_with("/app-") && rest[1..].find('/').is_none()
    });
    (near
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
    if let Some(container) = p.container() {
        return format!("container:{container}");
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
        if p.foreign() {
            // Two commands with sudo in one terminal are two rows.
            let mut root = p;
            for _ in 0..48 {
                let Some((parent, _)) = all.get(&root.parent) else {
                    break;
                };
                if !parent.foreign() || parent.scope() != Some(scope) {
                    break;
                }
                root = parent;
            }
            return format!("{}:{}:{}", root.uid, root.pid, root.start);
        }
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
    if let Some(service) = p.service() {
        return format!("service:{service}");
    }
    let mut root = p;
    for _ in 0..48 {
        // An app that another one started stays a row of its own when its window closes.
        if windows.contains_key(&root.pid) || root.had_window {
            break;
        }
        let Some((parent, _)) = all.get(&root.parent) else {
            break;
        };
        let stays = if p.foreign() {
            parent.needed()
        } else {
            parent.protected()
        };
        if parent.uid != p.uid
            || parent.unit != p.unit
            || stays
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
    /// Why it cannot be stopped here. Empty if it can.
    reason: &'static str,
    note: String,
    windowed: bool,
    x11: bool,
    members: Vec<Identity>,
    unload: bool,
    /// Needs a password: another user runs it, or a part of it.
    ask: bool,
    /// The bytes, the number and the program of its largest process. That gives a
    /// container its name.
    largest: (u64, u32, String),
    /// What its name comes from: the app id of its window, if it has one, and its program.
    /// What is named after its largest process has that one here.
    from: (String, String),
}

impl App {
    /// Whether `old`, a row of the last list, is the same one. The key has the first
    /// process. The name itself can change: a new reading of the installed apps can have a
    /// better one. But if it comes from something else now, this can be another program.
    fn is(&self, old: &Self) -> bool {
        self.key == old.key && self.from == old.from
    }

    /// Whether "Stop" may end it without a word, because it has no window that could
    /// ask about unsaved work. `owners` are the processes with an X11 window now. The
    /// inner None means that the X11 server gave no answer in time. It can have opened a
    /// window since the list was made, so "Force stop" has to come first then.
    fn may_end(&self, owners: Option<Option<&std::collections::HashSet<u32>>>) -> bool {
        match owners {
            None => true,
            Some(None) => false,
            Some(Some(ids)) => !self.members.iter().any(|p| ids.contains(&p.pid)),
        }
    }
}

/// How much memory each byte of swap takes, from the list of swaps and what a
/// compressed one says about itself. A swap on a disk takes none.
fn swap_share(swaps: &str, held: impl Fn(&str) -> Option<u64>) -> f64 {
    let (mut used, mut memory) = (0, 0);
    for line in swaps.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let (name, kb) = (fields.next().unwrap_or(""), fields.nth(2));
        used += kb.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0) * 1024;
        memory += name.strip_prefix("/dev/").and_then(&held).unwrap_or(0);
    }
    (memory as f64 / used.max(1) as f64).min(1.)
}

fn processes() -> Processes {
    let zram = |name: &str| {
        let name = name.starts_with("zram").then_some(name)?;
        let stat = read_small(&format!("/sys/block/{name}/mm_stat"), 512)?;
        stat.split_whitespace().nth(2)?.parse().ok()
    };
    let share = swap_share(&read_small("/proc/swaps", 8192).unwrap_or_default(), zram);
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
        if let Some((id, [ram, swap])) = Identity::read(pid) {
            all.insert(pid, (id, ram + (swap as f64 * share) as u64));
        }
    }
    all
}

/// The largest programs with at least `floor` bytes.
fn scan(kind: Kind, card: Option<&Card>, windows: &HashMap<u32, String>, floor: u64) -> Vec<App> {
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
    mark_opened(&mut all, |pid| windows.contains_key(&pid));
    grouped(&all, &windows, x11.as_ref(), floor)
}

fn grouped(
    all: &Processes,
    windows: &HashMap<u32, String>,
    x11: Option<&std::collections::HashSet<u32>>,
    floor: u64,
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
        if *bytes >= app.largest.0 {
            app.largest = (*bytes, p.pid, p.program().to_owned());
        }
        app.members.push(p.clone());
    }
    let mut apps = groups
        .into_iter()
        .filter(|(_, a)| a.bytes >= floor.max(1))
        .collect::<Vec<_>>();
    apps.sort_by(|(ka, a), (kb, b)| b.bytes.cmp(&a.bytes).then(ka.cmp(kb)));
    apps.truncate(ROWS - 1);
    apps.into_iter()
        .map(|(key, mut app)| {
            app.members
                .sort_by_key(|p| (!windows.contains_key(&p.pid), p.start, p.pid));
            // The X11 server does not answer. Of what an app started in the unit of the
            // bus or the portal, some can be apps with a window there, so they stay.
            if x11.is_none() && app.members[0].opened {
                app.members.truncate(1);
            }
            let root = &app.members[0];
            app.windowed = windows.contains_key(&root.pid);
            app.x11 = app
                .members
                .iter()
                .any(|p| x11.is_some_and(|ids| ids.contains(&p.pid)));
            app.key = format!("{key}:{}:{}", root.pid, root.start);
            let from = |p: &Identity| -> (String, String) {
                let id = windows.get(&p.pid).map(String::as_str);
                (id.unwrap_or(p.program()).into(), p.program().into())
            };
            let named = |(id, program): (String, String)| app_name(&id, &program);
            let largest = (app.largest.2.clone(), app.largest.2.clone());
            app.ask = app.members.iter().any(Identity::foreign);
            // Whose window started it: "opencode" alone says little.
            let starter = (!app.windowed)
                .then(|| {
                    app.members
                        .iter()
                        .find_map(|p| ancestor_window(p, all, windows))
                })
                .flatten()
                .map(|p| named(from(p)));
            app.from = from(root);
            if key == "desktop" {
                app.name = "Workspace".into();
                app.reason = "Your desktop";
                app.ask = false;
            } else if root.unit == OLLAMA {
                app.name = "Ollama".into();
                app.unload = true;
                app.ask = false;
            } else if app.ask && app.members.iter().any(Identity::needed)
                || app.members.len() > 512
                || root.container().is_none() && !app.ask && root.protected()
            {
                app.reason = "Your computer needs this";
            } else if root.container().is_some() {
                app.from = largest;
                app.note = if app.ask {
                    "Stops the whole container, needs your password".into()
                } else {
                    "Stops the whole container".into()
                };
            } else if app.ask && root.service().is_some() {
                app.from = largest;
                app.note = "Stops the whole service, needs your password".into();
            } else if app.ask {
                // The first one is often "sudo".
                app.from = largest;
                app.note = if root.uid == 0 {
                    "Runs as administrator, needs your password".into()
                } else {
                    "Another user runs this, needs your password".into()
                };
            } else if app.members.iter().any(|p| {
                p.runs_others()
                    || (p.pid != root.pid && windows.contains_key(&p.pid) && p.exe != root.exe)
            }) {
                app.note = "This also closes everything started from it".into();
            } else if app.x11 {
                app.note = "This asks the window to close".into();
            } else if let Some(name) = starter {
                app.note = format!("Started by {name}");
            } else if !app.windowed && x11.is_none() {
                // Nobody could say whether it has a window of the X11 kind.
                app.note = "Unsaved changes may be lost".into();
            }
            if app.name.is_empty() {
                app.name = named(app.from.clone());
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
    for (name, size, reason) in [("Workspace", 17, "Your desktop"), ("Backup", 9, "")] {
        apps.push(App {
            key: name.into(),
            name: name.into(),
            bytes: size,
            reason,
            ask: reason.is_empty(),
            note: if reason.is_empty() {
                "Runs as administrator, needs your password".into()
            } else {
                String::new()
            },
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

/// What to call the app of a window. `program` is for one without an app id. This must not
/// wait for the disk: while memory is full, to read the folders with the apps took up to
/// ten seconds, and the warning had no buttons until then.
fn app_name(app_id: &str, program: &str) -> String {
    let plain = |s: &str| s.strip_suffix(".exe").unwrap_or(s).to_owned();
    let id = plain(app_id);
    let short = id.rsplit('.').next().unwrap_or("");
    label(
        &crate::appsearch::known_window_app(&id)
            .map(|a| a.name)
            .unwrap_or_else(|| {
                // The end of "python3.14" is no name.
                if short.chars().all(|c| c.is_ascii_digit()) {
                    plain(program)
                } else {
                    short.into()
                }
            }),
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
        let mut all = processes();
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
        let mut silent = false;
        let x11 = if open.iter().any(|v| bridged(v.pid)) {
            let shown = super::x11::shown();
            silent = shown.is_none();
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
        mark_opened(&mut all, |pid| owners.contains(&pid));
        let target = Self::find(x11.unwrap_or(win.pid), x11, &win.app_id, &all, &owners)?;
        Some(if silent { target.alone() } else { target })
    }

    /// For when the X11 server does not answer. What an app started in the unit of the bus
    /// or the portal can then be another app with a window there, so it stays.
    fn alone(mut self) -> Self {
        if self.members.first().is_some_and(|p| p.opened) {
            self.members.truncate(1);
            if !self.members[0].runs_others() {
                self.note = "";
            }
        }
        self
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
        if p.pid != std::process::id()
            && matches!(p.program(), "gjs" | "gjs-console")
            && !p.unit.contains("/session.slice/")
            && (p.shell || crate::authz::pid_allowed(p.pid))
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
        if q.had_window || owners.contains(&q.pid) && q.exe != owner.exe {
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
    fn now(members: &[&Identity]) -> Self {
        Self {
            at: Instant::now(),
            members: members.iter().map(|p| (p.pid, (*p).clone())).collect(),
        }
    }

    fn ready(&self) -> bool {
        self.at.elapsed() >= Duration::from_secs(3)
    }
}

/// How often the list is made again while the warning is up.
const LOOK: Duration = Duration::from_millis(1200);

#[derive(Debug)]
pub(super) enum Ask {
    /// The warning, and whether the user chose "None" as the alert sound.
    Open(Arc<Warning>, bool),
    /// The press with this number is done, so the list is old.
    Look(u64),
    Close,
    /// There is another graphics card now.
    Source(super::Source),
}

/// The user pressed a button in the list: the row, and what the button said.
#[derive(Clone, Debug)]
pub(super) struct Press {
    pub number: u64,
    pub warning: Arc<Warning>,
    pub row: u64,
    pub act: Act,
}

type Rows = Arc<Vec<(u64, App)>>;

/// The list that is on the screen, for the thread that ends programs.
#[derive(Clone, Default)]
pub(super) struct Board(Arc<Mutex<Option<(Session, Rows)>>>);

impl Board {
    fn put(&self, now: Option<(Session, Rows)>) {
        // The old one goes after the lock.
        let _old = std::mem::replace(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()), now);
    }

    fn get(&self) -> Option<(Session, Rows)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

enum Ended {
    Sent,
    /// The app got the same request as from the close button of its window. It
    /// may want to ask something, so the user has to see it.
    Window,
}

/// The thread that lists the programs. It exists from login on and sleeps until
/// a warning opens.
pub(super) fn serve(
    inbox: mpsc::Receiver<Ask>,
    shared: Arc<SharedState>,
    mut source: super::Source,
    board: Board,
    tx: Sender<DbusCmd>,
) {
    let mut session: Option<List> = None;
    loop {
        let ask = if session.is_some() {
            match inbox.recv_timeout(LOOK) {
                Ok(ask) => Some(ask),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match inbox.recv() {
                Ok(ask) => Some(ask),
                Err(_) => return,
            }
        };
        let mut done = None;
        match ask {
            Some(Ask::Open(warning, silent)) => {
                session = Some(List::new(Session {
                    silent,
                    warning,
                    shared: shared.clone(),
                    source: source.clone(),
                }));
            }
            Some(Ask::Close) => {
                session = None;
                board.put(None);
            }
            Some(Ask::Source(now)) => {
                source = now;
                if let Some(s) = &mut session {
                    s.session.source = source.clone();
                }
            }
            Some(Ask::Look(press)) => done = Some(press),
            None => {}
        }
        let Some(s) = &mut session else {
            continue;
        };
        let view = View {
            done,
            ..s.refresh()
        };
        let live = s.session.warning.live();
        // Before the user can press one of these rows.
        board.put(live.then(|| (s.session.clone(), s.rows.clone())));
        if s.session.tell(News::View(view), &tx).is_none() {
            return;
        }
        if !live {
            session = None;
        }
    }
}

/// The thread that ends what the user stops. To make the list can take seconds while
/// memory is full, and a press must not wait for that. There is another one for the
/// programs that need a password, since that can take minutes.
pub(super) fn end_pressed(
    inbox: mpsc::Receiver<Press>,
    board: Board,
    asks: mpsc::Sender<Ask>,
    tx: Sender<DbusCmd>,
) {
    for press in inbox {
        if let Some((session, rows)) = board.get() {
            if Arc::ptr_eq(&session.warning, &press.warning) {
                session.press(&rows, press.row, press.act, &tx);
            }
        }
        let _ = asks.send(Ask::Look(press.number));
    }
}

/// A warning that is up, and what it takes to end a program.
#[derive(Clone)]
struct Session {
    silent: bool,
    warning: Arc<Warning>,
    shared: Arc<SharedState>,
    source: super::Source,
}

struct List {
    session: Session,
    rows: Rows,
    /// How many programs Linux has closed since the computer started.
    kills: u64,
    closed: Option<String>,
}

/// The kernel counts every program it closes because memory ran out. Which one
/// it was stands only in its log, and that is closed to normal users.
pub(super) fn kernel_kills() -> u64 {
    read_small("/proc/vmstat", 65536)
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("oom_kill "))?
                .trim()
                .parse()
                .ok()
        })
        .unwrap_or(0)
}

/// Runs as administrator after the password, with `number:start` of each process.
/// The answer can take two minutes. A process that is gone by then can have left its
/// number to another program, and that one started later. The name of a process can have
/// a line break, and a `shift` by too much ends some shells.
const END: &str = r#"for i
do
    s=
    while read -r l || [ -n "$l" ]; do s="$s $l"; done < "/proc/${i%:*}/stat" || continue
    set -- ${s##*) }
    [ $# -ge 20 ] || continue
    shift 19
    [ "$1" = "${i#*:}" ] && kill -KILL "${i%:*}"
done"#;

impl Session {
    fn tell(&self, news: News, tx: &Sender<DbusCmd>) -> Option<()> {
        let w = self.warning.clone();
        tx.send(DbusCmd::MemoryNews(w, news)).ok()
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
}

impl List {
    fn new(session: Session) -> Self {
        Self {
            session,
            rows: Rows::default(),
            kills: kernel_kills(),
            closed: None,
        }
    }

    /// Name the program Linux closed since the last look. It takes the largest
    /// process it can find, so that is the largest one of the list that is gone,
    /// unless the user stopped it. If all of them are there, nobody knows.
    fn note_kills(&mut self, kills: u64) {
        if kills <= std::mem::replace(&mut self.kills, kills) {
            return;
        }
        // To read about processes can take long, and a press needs the lock meanwhile.
        let stopped: HashSet<String> = {
            let stopped = self.session.warning.stopped.lock();
            let stopped = stopped.unwrap_or_else(|e| e.into_inner());
            stopped.keys().cloned().collect()
        };
        let gone = self.rows.iter().map(|(_, app)| app).filter(|app| {
            !stopped.contains(&app.key)
                && app.members.iter().any(|p| {
                    p.pid == app.largest.1 && Identity::read(p.pid).is_none_or(|(now, _)| now != *p)
                })
        });
        let largest = gone.max_by_key(|app| app.largest.0);
        let largest = largest.map(|app| app.name.clone());
        if largest.is_some() || self.closed.is_none() {
            self.closed = Some(largest.unwrap_or_else(|| "a program".into()));
        }
    }

    fn refresh(&mut self) -> View {
        let w = self.session.warning.clone();
        if !self.session.nested() {
            self.note_kills(kernel_kills());
        }
        let used = w.used.load(Ordering::Acquire);
        let mut view = View {
            used,
            rows: Some(Vec::new()),
            closed: self.closed.clone(),
            done: None,
        };
        if !w.live() {
            return view;
        }
        let windows = self
            .session
            .shared
            .windows_snapshot()
            .into_iter()
            .map(|v| (v.pid, v.app_id))
            .collect();
        let apps = if self.session.nested() {
            fixture(w.kind, &windows)
        } else {
            let card = if w.kind == Kind::Gpu {
                self.session.card()
            } else {
                None
            };
            // To stop a smaller one does not help.
            scan(w.kind, card.as_ref(), &windows, w.total / 100)
        };
        // Linux can have closed one meanwhile, and the old list still has its name.
        if !self.session.nested() {
            self.note_kills(kernel_kills());
            view.closed.clone_from(&self.closed);
        }
        self.rows = Arc::new(self.place(apps));
        let stopped = w.stopped.lock().unwrap_or_else(|e| e.into_inner());
        let mut other = used;
        let rows = view.rows.get_or_insert_default();
        for (id, app) in self.rows.iter() {
            other = other.saturating_sub(app.bytes);
            let pending = stopped.get(&app.key);
            let (act, note) = if !app.reason.is_empty() {
                (Act::None, app.reason)
            } else if app.ask {
                (Act::Ask, app.note.as_str())
            } else {
                match pending {
                    None => (Act::Stop, app.note.as_str()),
                    Some(s) if s.ready() => (Act::Force, "You will lose unsaved changes"),
                    Some(_) => (Act::None, "Waiting for the app to close"),
                }
            };
            rows.push(Line {
                id: *id,
                name: app.name.clone(),
                note: note.to_owned(),
                bytes: app.bytes,
                act,
            });
        }
        if other > 0 {
            rows.push(Line {
                name: "Everything else".into(),
                bytes: other,
                ..Line::default()
            });
        }
        view
    }

    /// Every program keeps its row while it is in the list, so no button moves
    /// away under the pointer. New ones take the rows that are free.
    fn place(&mut self, apps: Vec<App>) -> Vec<(u64, App)> {
        // No number comes twice. A press can wait while the warning closes and opens
        // again, and must not find another program then.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut slots: Vec<Option<(u64, App)>> = Vec::new();
        slots.resize_with(apps.len().min(ROWS - 1), || None);
        let mut new = Vec::new();
        for app in apps.into_iter().take(ROWS - 1) {
            let old = self.rows.iter().position(|(_, a)| app.is(a));
            match old {
                Some(i) if i < slots.len() => slots[i] = Some((self.rows[i].0, app)),
                Some(i) => new.push((self.rows[i].0, app)),
                None => new.push((NEXT.fetch_add(1, Ordering::Relaxed), app)),
            }
        }
        let mut new = new.into_iter();
        slots
            .into_iter()
            .filter_map(|slot| slot.or_else(|| new.next()))
            .collect()
    }
}

impl Session {
    fn press(&self, rows: &[(u64, App)], id: u64, act: Act, tx: &Sender<DbusCmd>) {
        let Some((_, app)) = rows.iter().find(|(i, _)| *i == id) else {
            return;
        };
        if !app.reason.is_empty() || !self.warning.live() || app.ask != (act == Act::Ask) {
            return;
        }
        let news = if act == Act::Ask {
            let asker = Arc::new(super::Asker::default());
            let problem = self.end_foreign(app, &asker, tx).err().unwrap_or("");
            News::Asked { asker, problem }
        } else {
            match self.stop(app, act == Act::Force, tx) {
                Some(Ended::Sent) => News::Done(""),
                Some(Ended::Window) => News::Aside,
                None => News::Done("Could not stop it. Try again."),
            }
        };
        self.tell(news, tx);
    }

    /// End a program of another user. polkit asks for the password on the low
    /// memory screen. Then [`END`] runs as administrator.
    fn end_foreign(
        &self,
        app: &App,
        asker: &Arc<super::Asker>,
        tx: &Sender<DbusCmd>,
    ) -> Result<(), &'static str> {
        const FAILED: &str = "Could not stop it.";
        let asking = News::Asking {
            name: app.name.clone(),
            asker: asker.clone(),
        };
        self.tell(asking, tx).ok_or(FAILED)?;
        if self.nested() {
            std::thread::sleep(Duration::from_secs(2));
            return Ok(());
        }
        // The first process of a container is one of them. Its end ends the rest,
        // also what started since the last look.
        let pinned: Vec<_> = app
            .members
            .iter()
            .filter_map(|p| Some((p, p.pin_foreign()?)))
            .collect();
        let running = || pinned.iter().any(|(_, fd)| crate::authz::pidfd_alive(fd));
        if !running() {
            return Ok(());
        }
        let mut started = asker.pid.lock().unwrap_or_else(|e| e.into_inner());
        let mut child = std::process::Command::new("/usr/bin/pkexec")
            .args(["/bin/sh", "-c", END, "sh"])
            .args(pinned.iter().map(|(p, _)| format!("{}:{}", p.pid, p.start)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|_| FAILED)?;
        *started = child.id();
        drop(started);
        let since = Instant::now();
        // The user kept everything running, or there is enough room again.
        let over = || asker.off.load(Ordering::Acquire) || !self.warning.live();
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) => {}
                Err(_) => return Err(FAILED),
            }
            if over() || !running() || since.elapsed() > Duration::from_secs(120) {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        // From here on another question is from another program.
        *asker.pid.lock().unwrap_or_else(|e| e.into_inner()) = 0;
        if code == Some(0) || code == Some(1) {
            let mut stopped = self.warning.stopped.lock();
            let stopped = stopped.as_deref_mut().ok();
            stopped.map(|s| s.insert(app.key.clone(), Stopped::now(&[])));
        }
        // The kernel needs a moment to give the memory of a large program back.
        for _ in 0..20 {
            if !running() {
                return Ok(());
            }
            // It never ran. Otherwise it ended all that it could, and says 1 when
            // the last one was gone already.
            if matches!(code, None | Some(126 | 127)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        match code {
            // The user closed the dialog.
            Some(126) => Err(""),
            None if over() => Err(""),
            Some(127) if asker.answered.load(Ordering::Acquire) => {
                Err("The password was not accepted.")
            }
            Some(127) => Err("Could not ask for the password. Try again."),
            _ => Err(FAILED),
        }
    }

    fn stop(&self, app: &App, force: bool, tx: &Sender<DbusCmd>) -> Option<Ended> {
        let w = &self.warning;
        let stopped = w.stopped.lock().ok()?;
        let prior = stopped.get(&app.key);
        if force != prior.is_some() || prior.is_some_and(|s| !s.ready()) {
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
        let (reply, rx) = mpsc::channel();
        tx.send(DbusCmd::MemoryClose(
            w.clone(),
            pinned.iter().map(|(p, fd)| (p.pid, fd.clone())).collect(),
            force,
            reply,
        ))
        .ok()?;
        // Without the answer nobody knows if a window got the request. A slow desktop still
        // answers, and one that drops the request ends this wait.
        let mut windows = rx.recv().ok()?;
        if !w.live() || self.shared.session_locked.load(Ordering::Acquire) {
            return None;
        }
        if app.unload && !self.nested() {
            let kfd = if w.kind == Kind::Gpu {
                kfd_vram(Some(&self.card()?))
            } else {
                Vec::new()
            };
            let loaded = app.members.iter().any(|p| {
                p.unit == OLLAMA
                    && Identity::read(p.pid).is_some_and(|(current, [ram, swap])| {
                        current == *p
                            && match w.kind {
                                Kind::Ram => ram + swap > 0,
                                Kind::Gpu => kfd.iter().any(|(pid, b)| *pid == p.pid && *b > 0),
                            }
                    })
            });
            return (loaded && unload_models().is_some()).then_some(Ended::Sent);
        }
        let mut signal = !self.nested();
        if !force && !self.nested() {
            if app.x11 {
                // A display server that does not answer closes nothing. "Force
                // stop" comes next.
                windows |= super::x11::close(|pid| {
                    pinned.iter().any(|(p, fd)| p.pid == pid && p.valid(fd))
                })
                .unwrap_or(false);
            }
            // A window that disappeared must never turn a close request into a
            // signal, and neither must one that opened since the last look.
            signal = !app.windowed && !app.x11 && {
                let bridged = self.shared.windows_snapshot().iter().any(|v| {
                    Identity::read(v.pid)
                        .is_none_or(|(p, _)| p.program() == crate::authz::BRIDGE_NAME)
                });
                let owners = bridged.then(super::x11::owners);
                app.may_end(owners.as_ref().map(Option::as_ref))
            };
        }
        if !windows && signal {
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
                Stopped::now(&pinned.iter().map(|(p, _)| *p).collect::<Vec<_>>()),
            );
            if windows {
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
        Some(if windows { Ended::Window } else { Ended::Sent })
    }
}

/// Ask Ollama to let go of every model it holds. It goes on running.
fn unload_models() -> Option<()> {
    let list = ollama("GET", "/api/ps", "")?;
    let models = list.get("models")?.as_array()?;
    for model in models.iter().take(32) {
        let name = model.get("name").or_else(|| model.get("model"))?.as_str()?;
        let body = serde_json::json!({ "model": name, "keep_alive": 0, "stream": false });
        ollama("POST", "/api/generate", &body.to_string())?;
    }
    Some(())
}

fn ollama(method: &str, path: &str, body: &str) -> Option<serde_json::Value> {
    use std::io::{Read, Write};
    let limit = Duration::from_secs(5);
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], 11434));
    let mut stream = std::net::TcpStream::connect_timeout(&address, limit).ok()?;
    stream.set_read_timeout(Some(limit)).ok()?;
    stream.set_write_timeout(Some(limit)).ok()?;
    // Version 1.0, so the answer comes in one piece and ends with the connection.
    let head = format!(
        "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(body.as_bytes()).ok()?;
    let mut answer = String::new();
    stream.take(1 << 20).read_to_string(&mut answer).ok()?;
    let (head, body) = answer.split_once("\r\n\r\n")?;
    let ok = head.split_whitespace().nth(1) == Some("200");
    ok.then(|| serde_json::from_str(body).ok()).flatten()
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

    /// A program of the administrator. The kernel tells only its short name.
    fn root(pid: u32, parent: u32, exe: &str, unit: &str) -> Identity {
        Identity {
            pid,
            parent,
            exe: exe.into(),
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
        let apps = grouped(&all, &windows, Some(&Default::default()), 0);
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
        let apps = grouped(&all, &windows, Some(&Default::default()), 0);
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].bytes, 5);
        assert_eq!(apps[0].members[0].pid, 914183);
        assert!(apps[0].reason.is_empty() && apps[0].windowed);
        assert!(!apps[0].note.is_empty());
        assert_eq!(apps[1].bytes, 2);
        // The agent can be stopped by itself.
        assert!(apps[1].reason.is_empty());
        assert_eq!(apps[1].note, "Started by T3 Code");
        all.get_mut(&799379).unwrap().0.parent = 2233;
        assert_eq!(
            grouped(&all, &windows, Some(&Default::default()), 0)[1].note,
            ""
        );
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
        let apps = grouped(&all, &windows, Some(&Default::default()), 0);
        let row = |pid| apps.iter().find(|a| a.members[0].pid == pid).unwrap();
        let mut pids: Vec<_> = row(799500).members.iter().map(|p| p.pid).collect();
        pids.sort();
        assert_eq!(pids, [799500, 799501]);
        assert!(row(799500).reason.is_empty() && row(799500).windowed);
        let rest = apps
            .iter()
            .find(|a| a.members.iter().any(|p| p.pid == 799379))
            .unwrap();
        assert_eq!(rest.note, "Started by T3 Code");
        assert!(rest.reason.is_empty() && rest.members.len() == 2);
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
        let apps = grouped(&all, &windows, Some(&Default::default()), 0);
        let job = apps.iter().find(|a| a.members[0].pid == 990001).unwrap();
        assert!(job.members.len() == 1 && job.reason.is_empty());
        assert_eq!(job.note, "Started by T3 Code");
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
        let apps = grouped(&all, &windows, Some(&Default::default()), 0);
        assert!(apps[0].reason.is_empty() && apps[0].note.contains("everything started"));
        let unresolved = grouped(&all, &HashMap::new(), None, 0);
        assert!(unresolved[0].reason.is_empty() && !unresolved[0].note.is_empty());
        let clients = grouped(&all, &windows, Some(&[921162].into()), 0);
        assert!(clients[0].windowed && clients[0].x11);
    }

    #[test]
    fn a_container_is_one_row_that_a_password_can_stop() {
        let unit = "/system.slice/docker-744f20edbdcc.scope";
        let mut all = Processes::new();
        for (pid, parent, exe, inside, bytes) in [
            (7001, 7000, "systemd", "", 1),
            (7002, 7001, "yes", "/system.slice/yes.service", 1),
            (7003, 7001, "script", "/user.slice/user-0.slice", 900),
        ] {
            let p = root(pid, parent, exe, &format!("{unit}{inside}"));
            all.insert(pid, (p, bytes));
        }
        // The tool that made the container is a part of the system.
        let docker = root(700, 1, "dockerd", "/system.slice/docker.service");
        all.insert(700, (docker, 5));
        let apps = grouped(&all, &HashMap::new(), Some(&Default::default()), 0);
        assert_eq!(apps.len(), 2);
        assert_eq!((&*apps[0].name, apps[0].bytes), ("script", 902));
        assert!(apps[0].ask && apps[0].reason.is_empty());
        assert!(apps[0].note.contains("container"));
        assert!(apps[0].members.iter().all(|p| !p.needed()));
        assert!(!apps[1].reason.is_empty());
    }

    #[test]
    fn a_program_of_another_user_needs_a_password_and_the_system_stays() {
        let network = "/system.slice/NetworkManager.service";
        let all = Processes::from([
            (8001, (root(8001, 1, "updatedb", "/user.slice/x.scope"), 9)),
            (8002, (root(8002, 1, "NetworkManager", network), 8)),
            (1, (root(1, 0, "systemd", "/init.scope"), 7)),
        ]);
        let apps = grouped(&all, &HashMap::new(), Some(&Default::default()), 0);
        assert!(apps[0].ask && apps[0].reason.is_empty());
        assert!(apps[0].note.contains("administrator"));
        for app in &apps[1..] {
            assert!(!app.reason.is_empty(), "{}", app.name);
        }
        for (floor, rows) in [(8, 2), (9, 1), (20, 0)] {
            assert_eq!(grouped(&all, &HashMap::new(), None, floor).len(), rows);
        }
    }

    #[test]
    fn all_of_a_service_or_of_a_job_with_workers_is_one_row() {
        let service = "/system.slice/postgresql.service";
        let job = "/user.slice/user-1000.slice/session-4.scope";
        let mut all = Processes::from([(9000, (root(9000, 1, "postgres", service), 1))]);
        for pid in 9001..9011 {
            // The workers of some services have a user of their own.
            let mut p = root(pid, 9000, "postgres", service);
            p.uid = 26;
            all.insert(pid, (p, 10));
        }
        all.insert(9100, (root(9100, 50, "make", job), 1));
        for pid in 9101..9111 {
            all.insert(pid, (root(pid, 9100, "cc1plus", job), 5));
        }
        let apps = grouped(&all, &HashMap::new(), Some(&Default::default()), 0);
        assert_eq!(apps.len(), 2);
        assert_eq!((apps[0].bytes, apps[0].members.len()), (101, 11));
        assert_eq!((apps[1].bytes, apps[1].members.len()), (51, 11));
        assert!(apps[0].note.contains("whole service"));
        assert!(apps.iter().all(|a| a.ask && a.reason.is_empty()));
    }

    #[test]
    fn only_parts_of_the_system_have_no_button() {
        for (exe, unit) in [
            (
                "syncthing",
                "/system.slice/system-syncthing.slice/s@me.service",
            ),
            (
                "localsearch-3",
                "/user.slice/background.slice/localsearch-3.service",
            ),
            ("portal2_linux", "/app.slice/app-steam-portal2-77.scope"),
        ] {
            assert!(!app(8100, exe, unit).protected(), "{exe}");
        }
        for (exe, unit) in [
            ("kde", "/app.slice/plasma-xdg-desktop-portal-kde.service"),
            ("secrets", "/session.slice/any.service"),
        ] {
            assert!(app(8100, exe, unit).protected(), "{exe}");
        }
    }

    #[test]
    fn every_own_program_can_be_stopped_and_says_who_started_it() {
        let main = "app-com.t3tools.T3Code.slice/app-com.t3tools.T3Code-914183.scope";
        let run = "run-p914183-i931766.scope";
        let agents = "app-t3code.slice/t3code-opencode-2daad771.scope";
        let exe = "/tmp/.mount_T3-CodaDDLci/t3code";
        let all = HashMap::from([
            process(914183, 913547, exe, main),
            process(914188, 2233, "T3-Code-x86_64.AppImage", run),
            process(799379, 914183, "opencode.exe", agents),
        ]);
        let windows = HashMap::from([(914183, "T3 Code".into())]);
        let apps = grouped(&all, &windows, Some(&Default::default()), 0);
        // The program that unpacked the app belongs to its row.
        assert_eq!(apps.len(), 2);
        assert_eq!((&*apps[0].name, apps[0].bytes), ("T3 Code", 2));
        assert_eq!(apps[1].name, "opencode");
        assert_eq!(apps[1].note, "Started by T3 Code");
        assert!(apps.iter().all(|a| a.reason.is_empty() && !a.ask));
    }

    fn session(kind: Kind) -> List {
        let w = Arc::new(Warning::new(super::super::watch::Reading {
            kind,
            total: 100,
            used: 98,
        }));
        List::new(Session {
            silent: false,
            warning: w,
            shared: SharedState::new(0, 1),
            source: super::super::Source::Primary(None),
        })
    }

    #[test]
    fn a_program_keeps_its_row_while_others_grow() {
        let apps = |keys: &[&str]| {
            let app = |key: &&str| App {
                key: (*key).into(),
                ..App::default()
            };
            keys.iter().map(app).collect::<Vec<_>>()
        };
        let mut s = session(Kind::Ram);
        let mut look = |keys: &[&str]| {
            s.rows = Arc::new(s.place(apps(keys)));
            let keys = s.rows.iter().map(|(_, a)| a.key.clone());
            (keys.collect::<Vec<_>>(), s.rows[0].0)
        };
        let (first, id) = look(&["a", "b", "c"]);
        assert_eq!(first, ["a", "b", "c"]);
        assert_eq!(look(&["c", "a", "b"]), (first, id));
        // "b" ended, and the new one takes its place.
        assert_eq!(look(&["d", "c", "a"]).0, ["a", "d", "c"]);
        assert_eq!(look(&["c"]).0, ["c"]);
        // The warning closed and opened again. A press from before finds nothing.
        let other = session(Kind::Ram).place(apps(&["x"]));
        assert_ne!(other[0].0, id);
        assert_eq!(look(&["1", "2", "3", "4", "5", "6"]).0.len(), ROWS - 1);
    }

    #[test]
    fn a_better_name_does_not_lose_a_press() {
        let mut s = session(Kind::Ram);
        let mut row = |name: &str, all: &[(u32, &str, u64)], window: Option<&str>, scope: &str| {
            let all = all.iter().map(|&(pid, exe, bytes)| {
                let (pid, (p, _)) = process(pid, 820_000, exe, scope);
                (pid, (p, bytes))
            });
            let windows = window.map(|id| (820_070, id.into())).into_iter().collect();
            let mut apps = grouped(&all.collect(), &windows, Some(&Default::default()), 0);
            assert_eq!(apps.len(), 1);
            apps[0].name = name.into();
            s.rows = Arc::new(s.place(apps));
            s.rows[0].0
        };
        let scope = "app-org.example.Notes-820070.scope";
        let python = [(820_070, "python3.14", 1)];
        let id = row("Notes", &python, Some("org.example.Notes"), scope);
        let better = row("My notes", &python, Some("org.example.Notes"), scope);
        assert_eq!(better, id);
        // The same process without its window could not ask about unsaved work.
        let hidden = row("python", &python, None, scope);
        assert_ne!(hidden, id);
        // A start script became another program, or runs another app.
        let backup = row("Backup", &[(820_070, "backup", 1)], None, scope);
        assert_ne!(backup, hidden);
        let shown = row("Paint", &python, Some("org.example.Paint"), scope);
        assert_ne!(shown, id);
        // A container is named after its largest process.
        let pod = "libpod-820070.scope";
        let two = |a, b| [(820_070, "python3.14", a), (820_071, "postgres", b)];
        let id = row("python", &two(2, 1), None, pod);
        assert_eq!(row("Python", &two(2, 1), None, pod), id);
        assert_ne!(row("postgres", &two(1, 2), None, pod), id);
    }

    #[test]
    fn the_screen_names_what_linux_closed_but_not_what_the_user_stopped() {
        let mut s = session(Kind::Ram);
        let row = |name: &str, bytes| {
            let mut p = app(u32::MAX - 1, name, "");
            p.start = 1;
            let gone = App {
                key: name.into(),
                name: name.into(),
                bytes,
                largest: (bytes, u32::MAX - 1, name.into()),
                members: vec![p],
                ..App::default()
            };
            (bytes, gone)
        };
        s.rows = Arc::new(vec![row("small", 1), row("large", 9), row("stopped", 99)]);
        s.session.warning.stopped.lock().unwrap().insert(
            "stopped".into(),
            Stopped {
                at: Instant::now(),
                members: HashMap::new(),
            },
        );
        s.kills = 3;
        s.note_kills(3);
        assert_eq!(s.closed, None);
        s.note_kills(4);
        assert_eq!(s.closed.as_deref(), Some("large"));
        // A smaller process of the browser ended by itself at that moment. Nobody
        // knows which program it was.
        s.closed = None;
        let mut browser = row("browser", 9);
        browser.1.largest.1 = 1;
        s.rows = Arc::new(vec![browser]);
        s.note_kills(5);
        assert_eq!(s.closed.as_deref(), Some("a program"));
    }

    #[test]
    fn a_program_whose_windows_nobody_knows_is_not_ended_at_once() {
        let a = App {
            members: vec![app(11, "editor", ""), app(12, "helper", "")],
            ..App::default()
        };
        let list = |ids: &[u32]| {
            ids.iter()
                .copied()
                .collect::<std::collections::HashSet<_>>()
        };
        assert!(a.may_end(None), "there are no X11 windows at all");
        assert!(a.may_end(Some(Some(&list(&[13])))));
        assert!(!a.may_end(Some(Some(&list(&[13, 12])))));
        assert!(!a.may_end(Some(None)), "the server does not answer");
    }

    #[test]
    fn a_number_that_another_program_has_now_is_left_alone() {
        use std::os::unix::process::ExitStatusExt;
        let start = |sleeper: &std::process::Child| Identity::read(sleeper.id()).unwrap().0.start;
        // The first one has a bracket and a line break in its name.
        let dir = std::env::temp_dir().join(format!("memory-end-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let odd = dir.join("a)\nb");
        std::os::unix::fs::symlink("/bin/sh", &odd).unwrap();
        let mut sleepers: Vec<_> = [odd.as_path(), "/bin/sh".as_ref(), "/bin/sh".as_ref()]
            .into_iter()
            .map(|name| {
                std::process::Command::new(name)
                    .args(["-c", "read answer"])
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        let number =
            |i: usize, later| format!("{}:{}", sleepers[i].id(), start(&sleepers[i]) + later);
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", END, "sh"])
            .arg(format!("{}:1", u32::MAX))
            .args([number(0, 0), number(1, 0), number(2, 1)])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.code().is_some_and(|c| c < 126));
        for ended in &mut sleepers[..2] {
            assert_eq!(ended.wait().unwrap().signal(), Some(libc::SIGKILL));
        }
        assert!(sleepers[2].try_wait().unwrap().is_none());
        sleepers[2].kill().unwrap();
        sleepers[2].wait().unwrap();
    }

    #[test]
    fn service_worker_can_own_all_the_memory() {
        let mut server = app(1651, "ollama", OLLAMA);
        server.uid = 948;
        let mut child = app(1652, "llama-server", OLLAMA);
        child.uid = 948;
        let all = HashMap::from([(1651, (server, 0)), (1652, (child, 1024))]);
        let apps = grouped(&all, &HashMap::new(), None, 0);
        assert!(apps[0].unload && apps[0].name == "Ollama");
        // They get no signal: `pin` refuses programs of other users.
        assert!(apps[0]
            .members
            .iter()
            .all(|p| p.foreign() && p.pin().is_none()));
    }

    #[test]
    fn two_commands_with_sudo_in_one_terminal_are_two_rows() {
        let term = "/user.slice/user@1000.service/app.slice/app-kitty-1.scope";
        let all = Processes::from([
            (8100, (app(8100, "kitty", term), 1)),
            (8101, (root(8101, 8100, "sudo", term), 1)),
            (8102, (root(8102, 8101, "pacman", term), 5)),
            (8111, (root(8111, 8100, "sudo", term), 1)),
            (8112, (root(8112, 8111, "bash", term), 1)),
            (8113, (root(8113, 8112, "script", term), 400)),
            (8114, (root(8114, 8112, "script", term), 300)),
        ]);
        let apps = grouped(&all, &HashMap::new(), Some(&Default::default()), 0);
        let row = |a: &App| (a.name.clone(), a.ask, a.members.len());
        let rows: Vec<_> = apps.iter().map(row).collect();
        let want = [
            ("script", true, 4),
            ("pacman", true, 2),
            ("kitty", false, 1),
        ];
        assert_eq!(rows, want.map(|(name, ask, n)| (name.to_owned(), ask, n)));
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
            ".xdg-desktop-portal-gtk-wrapped",
            "gcr-prompter",
            "gcr4-ssh-askpass",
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
        let wallpaper = app(
            810000,
            "gjs",
            "/user.slice/app.slice/workspace-wallpaper.service",
        );
        assert!(wallpaper.desktop() && wallpaper.protected());
        assert!(app(810001, "helper", "/session.slice/other.service").protected());
        let bus = "/user.slice/app.slice/app-dbus.slice/dbus-:1.2-org";
        for (program, name, vital) in [
            ("nautilus", "gnome.Nautilus", false),
            ("at-spi2-registryd", "a11y.atspi.Registry", true),
            ("ksecretd", "freedesktop.secrets", true),
            ("document", "freedesktop.portal.Documents", true),
        ] {
            let unit = format!("{bus}.{name}@0.service");
            assert_eq!(app(810002, program, &unit).protected(), vital, "{name}");
        }
        let mut other = app(810001, "browser", "/app.slice/run-1.scope");
        other.uid += 1;
        assert!(other.pin().is_none());
    }

    /// Taken from a click on a link in Fedora, and from "Show in Files" in Ubuntu.
    #[test]
    fn an_app_that_another_app_asked_for_can_be_stopped() {
        let slice = "/user.slice/user-1000.slice/user@1000.service/session.slice";
        let run = |pid, parent, exe: &str, unit: &str| {
            let mut p = app(pid, exe, &format!("{slice}/{unit}"));
            p.parent = parent;
            p.start = u64::from(pid);
            (pid, (p, 1))
        };
        let (portal, bus) = ("xdg-desktop-portal.service", "dbus.service");
        let mut all = HashMap::from([
            run(820001, 1, "xdg-desktop-portal", portal),
            // GLib starts it so that the portal is not its parent.
            run(820010, 1, "firefox", portal),
            run(820011, 820010, "firefox-content", portal),
            run(820020, 1, "dbus-daemon", bus),
            run(820030, 820020, "nautilus", bus),
            run(820040, 820020, "kgx", bus),
            run(820041, 820040, "bash", bus),
            run(820042, 820041, "cargo", bus),
            run(820050, 820020, "goa-daemon", bus),
            run(820051, 820020, "gnome-keyring-daemon", bus),
            // It has a window too, but the session needs it.
            run(820052, 820020, "xdg-desktop-portal-gtk", bus),
            run(820053, 820020, "gcr-prompter", bus),
            run(820054, 820020, "ksecretd", bus),
            run(820060, 1, "helper", "other.service"),
            // A document that was opened in the file manager.
            run(820070, 820030, "soffice.bin", bus),
            // One app starts another, and both are the same program.
            run(820080, 820020, "python3", bus),
            run(820081, 820080, "python3", bus),
            run(820082, 820080, "python3", bus),
        ]);
        let needed = [820052, 820053, 820054, 820060];
        let windows: HashMap<u32, String> = [820010, 820030, 820040, 820070, 820080, 820081]
            .into_iter()
            .chain(needed)
            .map(|pid| (pid, String::new()))
            .collect();
        let free = |all: &Processes| {
            let mut free: Vec<_> = all
                .values()
                .filter(|(p, _)| !p.protected())
                .map(|(p, _)| p.pid)
                .collect();
            free.sort();
            free
        };
        assert!(free(&all).is_empty());
        let fresh = all.clone();
        mark_opened(&mut all, |pid| windows.contains_key(&pid));
        let apps = [
            820010, 820011, 820030, 820040, 820041, 820042, 820070, 820080, 820081, 820082,
        ];
        assert_eq!(free(&all), apps);

        let rows = |all: &Processes, windows: &HashMap<u32, String>| {
            let mut rows = BTreeMap::<String, Vec<u32>>::new();
            for (p, _) in all.values().filter(|(p, _)| !p.protected()) {
                rows.entry(group(p, all, windows)).or_default().push(p.pid);
            }
            let mut rows: Vec<_> = rows.into_values().collect();
            rows.iter_mut().for_each(|r| r.sort());
            rows.sort();
            rows
        };
        let want = [
            vec![820010, 820011],
            vec![820030],
            vec![820040, 820041],
            vec![820042],
            vec![820070],
            vec![820080, 820082],
            vec![820081],
        ];
        assert_eq!(rows(&all, &windows), want);

        let close = |all: &Processes, pid| {
            let owners = windows.keys().copied().collect();
            Target::find(pid, None, "", all, &owners).unwrap()
        };
        let ends = |t: Target| t.members.iter().map(|p| p.pid).collect::<Vec<_>>();
        assert_eq!(close(&all, 820010).reason, "");
        assert_eq!(ends(close(&all, 820010)), [820010, 820011]);
        assert_eq!(ends(close(&all, 820010).alone()), [820010]);
        assert_eq!(ends(close(&all, 820030)), [820030]);
        assert_eq!(ends(close(&all, 820080)), [820080, 820082]);
        for pid in needed {
            assert_eq!(close(&all, pid).reason, "Your computer needs this");
        }

        // The windows are gone, the apps are not, and one starts another process. Every
        // app keeps its row, so "Force stop" still finds what "Stop" asked to close.
        all.extend([run(820012, 820010, "firefox-content", portal)]);
        mark_opened(&mut all, |_| false);
        assert_eq!(free(&all).len(), apps.len() + 1);
        let mut want = want.to_vec();
        want[0].push(820012);
        assert_eq!(rows(&all, &HashMap::new()), want);
        // Force close does not take an app along that was started here and has no window now.
        for (pid, want) in [(820030, vec![820030]), (820080, vec![820080, 820082])] {
            let target = Target::find(pid, None, "", &all, &HashSet::from([pid]));
            assert_eq!(ends(target.unwrap()), want);
        }
        let known = |pid: u32| opened().get(&(pid, pid.into())).copied();
        assert_eq!(known(820070), Some(true));
        assert_eq!(known(820012), Some(false));
        assert!(needed.iter().all(|pid| known(*pid).is_none()));
        // The X11 server does not answer, and nobody saw the window of the document yet.
        let mut silent = fresh;
        silent.get_mut(&820030).unwrap().1 = 100;
        mark_opened(&mut silent, |pid| pid == 820030);
        let files = HashMap::from([(820030, String::new())]);
        let list = grouped(&silent, &files, None, 0);
        let pids: Vec<_> = list[0].members.iter().map(|p| p.pid).collect();
        assert_eq!((pids, list[0].bytes), (vec![820030], 101));
        // What is known about a process by now does not make it another one.
        assert!(all[&820012].0 == run(820012, 820010, "firefox-content", portal).1 .0);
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
    fn compressed_swap_counts_as_the_memory_it_takes() {
        let head = "Filename Type Size Used Priority\n";
        let zram = "/dev/zram0 partition 65731580 4000 100\n";
        let disk = "/dev/nvme0n1p3 partition 65731580 4000 -2\n";
        let held = |name: &str| (name == "zram0").then_some(1000 * 1024);
        let share = |lines: &str| swap_share(&format!("{head}{lines}"), held);
        assert_eq!(share(zram), 0.25);
        assert_eq!(share(disk), 0.);
        assert_eq!(share(&format!("{zram}{disk}")), 0.125);
        assert_eq!(share(""), 0.);
    }

    #[test]
    fn a_version_is_no_name() {
        assert_eq!(app_name("python3.14", "python3.14"), "python3.14");
        assert_eq!(app_name("org.example.Paint", "paint"), "Paint");
        assert_eq!(app_name("opencode.exe", "opencode.exe"), "opencode");
    }

    #[test]
    fn a_name_in_the_warning_never_waits_for_files() {
        // In a process of its own: it has one index, and one set of folders.
        const CHILD: &str = "WORKSPACE_WARNING_NAMES_TEST";
        if std::env::var_os(CHILD).is_none() {
            let dir = std::env::temp_dir().join(format!("warning-names-{}", std::process::id()));
            std::fs::create_dir_all(dir.join("applications")).unwrap();
            std::fs::write(
                dir.join("applications/org.example.Notes.desktop"),
                "[Desktop Entry]\nType=Application\nName=My notes\nExec=true\n",
            )
            .unwrap();
            let name = concat!(
                module_path!(),
                "::a_name_in_the_warning_never_waits_for_files"
            );
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.split_once("::").unwrap().1])
                .env(CHILD, "1")
                .env("XDG_DATA_HOME", &dir)
                .env("XDG_DATA_DIRS", dir.join("none"))
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            assert!(status.success());
            return;
        }
        let name = || app_name("org.example.Notes", "notes");
        assert_eq!(name(), "Notes", "the first question read the folders");
        let start = Instant::now();
        while name() != "My notes" {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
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
        let session = session(Kind::Ram).session;
        let w = session.warning.clone();
        let mut rows = vec![(
            1,
            App {
                key: "test".into(),
                members: vec![p],
                ..App::default()
            },
        )];
        let (tx, rx) = calloop::channel::channel();
        let warning = w.clone();
        let core = std::thread::spawn(move || {
            let mut answers = Vec::new();
            let mut forced = Vec::new();
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    DbusCmd::MemoryClose(w, handles, force, reply) => {
                        assert!(Arc::ptr_eq(&w, &warning));
                        assert_eq!(handles.len(), 1);
                        forced.push(force);
                        reply.send(false).unwrap();
                    }
                    DbusCmd::MemoryNews(_, News::Done(problem)) => answers.push(problem),
                    other => panic!("wrong command {other:?}"),
                }
            }
            (answers, forced)
        });
        const NO: &str = "Could not stop it. Try again.";
        let mut expected = Vec::new();
        let mut press = |rows: &[(u64, App)], id, act, answer: Option<&'static str>| {
            session.press(rows, id, act, &tx);
            expected.extend(answer);
        };
        // Not before the polite request, and never another row.
        press(&rows, 1, Act::Force, Some(NO));
        press(&rows, 2, Act::Stop, None);
        // It is an own program, so no password is asked for.
        press(&rows, 1, Act::Ask, None);
        press(&rows, 1, Act::Stop, Some(""));
        press(&rows, 1, Act::Force, Some(NO));
        assert!(child.try_wait().unwrap().is_none());
        w.stopped.lock().unwrap().get_mut("test").unwrap().at -= Duration::from_secs(6);
        rows[0].1.members[0].start += 1;
        press(&rows, 1, Act::Force, Some(NO));
        rows[0].1.members[0].start -= 1;
        press(&rows, 1, Act::Force, Some(""));
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
        drop(tx);
        assert_eq!(core.join().unwrap(), (expected, vec![false, true]));
    }

    #[test]
    fn a_press_does_not_wait_for_the_list() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let p = started(&child);
        if p.protected() {
            child.kill().unwrap();
            child.wait().unwrap();
            return;
        }
        let list = session(Kind::Ram);
        let app = App {
            key: "test".into(),
            members: vec![p],
            ..App::default()
        };
        let board = Board::default();
        board.put(Some((list.session.clone(), Arc::new(vec![(1, app)]))));
        let (presses, inbox) = mpsc::channel();
        // Nobody makes a list now, and nobody reads these.
        let (asks, looks) = mpsc::channel();
        let (tx, rx) = calloop::channel::channel();
        let thread = std::thread::spawn(move || end_pressed(inbox, board, asks, tx));
        let w = list.session.warning.clone();
        let press = |number, warning: &Arc<Warning>| {
            let press = Press {
                number,
                warning: warning.clone(),
                row: 1,
                act: Act::Stop,
            };
            presses.send(press).unwrap();
        };
        // The row is from another warning, so it can be another program.
        let other = session(Kind::Ram).session.warning;
        press(1, &other);
        press(2, &w);
        match rx.recv().unwrap() {
            DbusCmd::MemoryClose(from, _, false, reply) => {
                assert!(Arc::ptr_eq(&from, &w));
                reply.send(false).unwrap();
            }
            wrong => panic!("wrong command {wrong:?}"),
        }
        assert!(matches!(
            rx.recv().unwrap(),
            DbusCmd::MemoryNews(_, News::Done(""))
        ));
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
        drop(presses);
        thread.join().unwrap();
        assert!(matches!(looks.recv(), Ok(Ask::Look(1))));
        assert!(matches!(looks.recv(), Ok(Ask::Look(2))));
    }

    #[test]
    fn the_unit_says_what_is_part_of_the_desktop() {
        let user = "/user.slice/user-1000.slice/user@1000.service";
        // This process is no part of the desktop, so only the unit can say yes.
        let own = |unit: &str| script_of_the_desktop(std::process::id(), 1, unit);
        assert!(own(&format!(
            "{user}/session.slice/workspace-portal.service"
        )));
        assert!(own(&format!("{user}/app.slice/workspace-bar.service")));
        assert!(!own(&format!(
            "{user}/app.slice/app-org.gnome.Weather-7.scope"
        )));
        assert!(!own(&format!("{user}/app.slice/other.service")));
    }

    #[test]
    fn a_name_is_short_plain_text_without_direction_overrides() {
        assert_eq!(label("a\n\u{202e}<b>"), "a<b>");
        assert_eq!(label(&"β".repeat(90)).chars().count(), 48);
    }
}
