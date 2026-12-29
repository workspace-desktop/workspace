//! The overview's search results besides windows and apps: the calculator,
//! Settings rows and shell actions ([`crate::search`]), drawn as a list under
//! the app row.
//!
//! What a result does when chosen:
//! - a calculator answer is copied to the clipboard, which the Core then owns;
//! - a Settings row opens Settings at that row (`run-settings.sh <page> <row>`);
//! - tiling, layout modes, the screenshot tool, the app grid and log out run here;
//! - the other actions run in `desktop/workspace-search/run-action.js`, a short-lived
//!   helper (GSettings, the notification daemon, nmcli, bluetoothctl, logind).
//!   Log out, restart and power off ask on the system prompt first, and so does
//!   sleep while an app blocks it. The helper only gets `--confirmed` or `--anyway`
//!   after the user said yes.
//!
//! The Core makes no network requests. When currency conversion is on and the
//! rates are due, it starts `desktop/workspace-search/fetch-rates.js`, which downloads
//! them and writes the cache file [`crate::search::rates`] reads.

use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::reexports::calloop::channel::{channel, Event, Sender};
use smithay::utils::{Logical, Rectangle, Size};

use crate::layout::LayoutKind;
use crate::search::{self, ActionKind, Group, Item, Kind, Target};
use crate::state::WorkspaceCore;

/// The list's width, when the screen has room.
pub const PANEL_W: i32 = 520;
pub const ROW_H: i32 = 46;
pub const HEADER_H: i32 = 26;
/// Inside the card, around the lines.
pub const PAD: i32 = 8;
pub const ICON: i32 = 20;
/// Between the app row and the list.
pub const GAP: i32 = 14;
/// Narrowest list drawn: room for the icon and some text. A narrower screen
/// shows no list (a negative row width would make an invalid raster).
const MIN_W: i32 = 2 * PAD + 12 + ICON + 14 + 60;

/// Longest the toggle state helper may run before it is killed.
const STATE_TIMEOUT: Duration = Duration::from_secs(8);
/// Longest sleep, restart or power off may take. The system can ask for a password.
const POWER_TIMEOUT: Duration = Duration::from_secs(300);
/// Longest fetch-rates.js may run (its own timeout is 15 s).
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
/// The toggles run-action.js reads and flips. Tiling is the Core's own.
const HELPER_TOGGLES: [&str; 5] = ["dark-style", "night-light", "dnd", "wifi", "bluetooth"];
/// The actions of `workspace-search/power.js`.
const POWER_ACTIONS: [&str; 3] = ["suspend", "restart", "power-off"];

/// Replies from the helper threads, handled on the compositor thread.
pub enum PanelEvent {
    /// The toggles' states from `run-action.js --state`.
    States(HashMap<String, bool>),
    /// What to ask before a sleep, restart or power off. None when the helper failed.
    PowerQuestion {
        id: String,
        question: Option<PowerQuestion>,
    },
    /// The system prompt's answer for a confirm action.
    Answer {
        id: String,
        confirmed: bool,
        blocked: bool,
    },
    /// fetch-rates.js exited.
    RatesFetched,
}

/// What `run-action.js suspend|restart|power-off` prints.
#[derive(Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct PowerQuestion {
    /// Empty when nothing is left to do.
    body: String,
    /// The question names an app that blocks it, so a yes goes on in spite of that app.
    blocked: bool,
}

/// The selection card's raster key: size, dark, scale and accent.
pub type SelKey = (i32, i32, bool, i32, crate::accent::Key);

/// Rasters by what they were drawn for, the last used at the end. As many stay as
/// there are screens: screens of different scales or sizes would draw each other's
/// away in every frame.
pub struct Rasters<K>(Vec<(K, MemoryRenderBuffer)>);

impl<K> Default for Rasters<K> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<K: PartialEq> Rasters<K> {
    pub fn get(
        &mut self,
        key: K,
        screens: usize,
        draw: impl FnOnce() -> MemoryRenderBuffer,
    ) -> &MemoryRenderBuffer {
        let kept = match self.0.iter().position(|(k, _)| *k == key) {
            Some(at) => self.0.remove(at),
            None => (key, draw()),
        };
        let extra = (self.0.len() + 1).saturating_sub(screens.max(1));
        self.0.drain(..extra);
        self.0.push(kept);
        &self.0[self.0.len() - 1].1
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// The results list and what it needs between frames.
#[derive(Default)]
pub struct Panel {
    /// The non-app groups for the current query, in display order.
    pub groups: Vec<Group>,
    /// Whether the app row has the best match, so the selection starts there.
    pub apps_first: bool,
    toggles: HashMap<String, bool>,
    states_asked: bool,
    rates_asked: bool,
    tx: Option<Sender<PanelEvent>>,
    /// Text rasters by text, size, colour and width. Dropped with each search session.
    pub rasters: HashMap<String, MemoryRenderBuffer>,
    /// The card behind the list and the selected row's card, by (w, h, dark, buffer scale).
    pub card: Rasters<(i32, i32, bool, i32)>,
    pub sel: Rasters<SelKey>,
}

impl Panel {
    pub fn len(&self) -> usize {
        self.groups.iter().map(|g| g.items.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Row `i`, counting every group's rows top to bottom.
    pub fn item(&self, i: usize) -> Option<&Item> {
        self.groups.iter().flat_map(|g| &g.items).nth(i)
    }

    /// Forget the results and the toggle states: a new search session reads them again.
    pub fn reset(&mut self) {
        self.groups.clear();
        self.apps_first = true;
        self.toggles.clear();
        self.states_asked = false;
        self.rates_asked = false;
        self.rasters.clear();
    }
}

/// The card around the list and each line's rectangle.
pub type PanelGeometry = (
    Rectangle<i32, Logical>,
    Vec<(Line, Rectangle<i32, Logical>)>,
);

/// One line of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Header(Kind),
    /// Row `i`, as [`Panel::item`] counts.
    Row(usize),
}

/// The card around the list and each line's rectangle, top to bottom. `top`
/// is the card's top edge. Lines that would leave the screen are dropped.
/// Pure: the renderer and the pointer hit test share it.
pub fn panel_lines(full: Size<i32, Logical>, top: i32, groups: &[Group]) -> PanelGeometry {
    let w = PANEL_W.min(full.w - 48);
    if w < MIN_W {
        return (Rectangle::default(), Vec::new());
    }
    let x = (full.w - w) / 2;
    let bottom_limit = full.h - PAD;
    let mut y = top + PAD;
    let mut lines = Vec::new();
    let mut i = 0;
    'groups: for g in groups {
        if y + HEADER_H + ROW_H + PAD > bottom_limit {
            break;
        }
        lines.push((
            Line::Header(g.kind),
            Rectangle::new((x + PAD, y).into(), (w - 2 * PAD, HEADER_H).into()),
        ));
        y += HEADER_H;
        for _ in &g.items {
            if y + ROW_H + PAD > bottom_limit {
                break 'groups;
            }
            lines.push((
                Line::Row(i),
                Rectangle::new((x + PAD, y).into(), (w - 2 * PAD, ROW_H).into()),
            ));
            y += ROW_H;
            i += 1;
        }
    }
    if lines.is_empty() {
        return (Rectangle::default(), Vec::new());
    }
    (
        Rectangle::new((x, top).into(), (w, y + PAD - top).into()),
        lines,
    )
}

/// The mode "Tiling" turns on: `layout.tilingMode`, else `layout.newWorkspaces`
/// when it tiles, else Chill. The same rule as the quick settings
/// (`tilingModeFor` in desktop/workspace-search/actions.js).
pub fn tiling_mode_for(layout: Option<&serde_json::Value>) -> LayoutKind {
    const TILING: [&str; 17] = [
        "tiled",
        "bsp",
        "mixed",
        "mixed-bsp",
        "mixed-rows",
        "mixed-row",
        "rows",
        "row",
        "monocle",
        "stack",
        "spiral",
        "dwindle",
        "smeary",
        "smeary-horizontal",
        "smeary-vertical",
        "rio",
        "chill",
    ];
    let pick = |v: Option<&serde_json::Value>| {
        v.and_then(|x| x.as_str())
            .map(str::to_ascii_lowercase)
            .filter(|m| TILING.contains(&m.as_str()))
            .and_then(|m| LayoutKind::from_mode(&m))
            .unwrap_or(LayoutKind::Chill)
    };
    let l = layout.filter(|l| l.is_object());
    match l.and_then(|l| l.get("tilingMode")) {
        Some(v) if v.is_string() => pick(Some(v)),
        _ => pick(l.and_then(|l| l.get("newWorkspaces"))),
    }
}

fn tiling_mode() -> LayoutKind {
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<LayoutKind>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, |doc| {
        tiling_mode_for(doc.and_then(|d| d.get("layout")))
    })
}

/// Parse `run-action.js --state` output: a JSON object of booleans, only for
/// the helper's own toggles.
pub fn parse_states(out: &str) -> HashMap<String, bool> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(out.trim())
    else {
        return HashMap::new();
    };
    map.into_iter()
        .filter(|(k, _)| HELPER_TOGGLES.contains(&k.as_str()))
        .filter_map(|(k, v)| v.as_bool().map(|b| (k, b)))
        .collect()
}

pub struct Clipboard {
    pub text: String,
    pub png: Vec<u8>,
}

/// A slow reader must not block input or keep a thread forever.
pub fn write_selection(fd: std::os::fd::OwnedFd, content: Arc<Clipboard>, picture: bool) {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static WRITERS: AtomicUsize = AtomicUsize::new(0);
    if WRITERS.fetch_add(1, Ordering::Relaxed) >= 8 {
        WRITERS.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    let spawn = std::thread::Builder::new()
        .name("clipboard".into())
        .spawn(move || {
            let mut file = std::fs::File::from(fd);
            let mut bytes = if picture {
                content.png.as_slice()
            } else {
                content.text.as_bytes()
            };
            let mut pfd = libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            // SAFETY: the file owns the fd until this thread finishes.
            let nonblocking = unsafe {
                let flags = libc::fcntl(pfd.fd, libc::F_GETFL);
                flags >= 0 && libc::fcntl(pfd.fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
            };
            while nonblocking && !bytes.is_empty() {
                match file.write(bytes) {
                    Ok(0) => break,
                    Ok(n) => bytes = &bytes[n..],
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        let ms = deadline
                            .saturating_duration_since(Instant::now())
                            .as_millis() as i32;
                        // SAFETY: pfd is a single writable pollfd.
                        if ms == 0 || unsafe { libc::poll(&mut pfd, 1, ms) } <= 0 {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            WRITERS.fetch_sub(1, Ordering::Relaxed);
        });
    if spawn.is_err() {
        WRITERS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// `gjs -m <shell>/workspace-search/<script> args`, with no input, its output
/// dropped unless asked for, and without the compositor's preload.
pub(crate) fn gjs_helper(script: &str, args: &[&str]) -> Command {
    let dir = std::path::PathBuf::from(crate::state::component_script(
        "WORKSPACE_SEARCH",
        "workspace-search",
    ));
    let path = dir.join(script);
    let mut c = Command::new("gjs");
    c.arg("-m").arg(path).args(args);
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c.env_remove("LD_PRELOAD");
    crate::state::apply_gjs_glibc_tunables(&mut c);
    c
}

/// Run `cmd` on its own thread, kill it after `limit`, and hand whether it
/// exited successfully and its standard output to `done`.
pub(crate) fn run_off_thread(
    name: &str,
    cmd: Command,
    limit: Duration,
    capture: bool,
    done: impl FnOnce(bool, String) + Send + 'static,
) -> bool {
    run_after(name, None, cmd, limit, capture, done)
}

/// [`run_off_thread`], but `cmd` starts when `ready` hears something, or after
/// a fifth of a second.
pub(crate) fn run_after(
    name: &str,
    ready: Option<std::sync::mpsc::Receiver<()>>,
    mut cmd: Command,
    limit: Duration,
    capture: bool,
    done: impl FnOnce(bool, String) + Send + 'static,
) -> bool {
    if capture {
        cmd.stdout(Stdio::piped());
    }
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            if let Some(ready) = ready {
                let _ = ready.recv_timeout(Duration::from_millis(200));
            }
            let Ok(mut child) = cmd.spawn() else {
                done(false, String::new());
                return;
            };
            let start = Instant::now();
            let ok = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status.success(),
                    Ok(None) if start.elapsed() < limit => {
                        std::thread::sleep(Duration::from_millis(50))
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break false;
                    }
                }
            };
            let mut out = String::new();
            if let Some(mut s) = child.stdout.take() {
                let _ = s.by_ref().take(4096).read_to_string(&mut out);
            }
            done(ok, out);
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "search: could not start a helper thread");
        return false;
    }
    true
}

/// Write the style setting. `gsettings` is there in a tenth of the time the
/// helper takes to start, and the screens hold still for it.
fn dark_style(on: bool) -> Command {
    const GSETTINGS: &str = "/usr/bin/gsettings";
    if !std::path::Path::new(GSETTINGS).exists() {
        return gjs_helper(
            "run-action.js",
            &["dark-style", if on { "on" } else { "off" }],
        );
    }
    let mut c = Command::new(GSETTINGS);
    c.args(["set", "org.gnome.desktop.interface", "color-scheme"])
        .arg(if on { "prefer-dark" } else { "default" })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("LD_PRELOAD");
    c
}

impl WorkspaceCore {
    fn panel_sender(&mut self) -> Option<Sender<PanelEvent>> {
        if let Some(tx) = &self.overview.search_panel.tx {
            return Some(tx.clone());
        }
        let (tx, rx) = channel();
        let inserted = self.loop_handle.insert_source(rx, |ev, _, data| {
            if let Event::Msg(m) = ev {
                data.state.search_panel_event(m);
            }
        });
        if inserted.is_err() {
            return None;
        }
        self.overview.search_panel.tx = Some(tx.clone());
        Some(tx)
    }

    fn search_panel_event(&mut self, ev: PanelEvent) {
        match ev {
            PanelEvent::States(states) => {
                self.overview.search_panel.toggles.extend(states);
            }
            PanelEvent::PowerQuestion { id, question } => {
                match question {
                    Some(q) if q.body.is_empty() => {}
                    Some(q) => self.ask_search_action(&id, Some(q.body), q.blocked),
                    // A restart still asks its plain question. A sleep has none.
                    None if id != "suspend" => self.ask_search_action(&id, None, false),
                    None => tracing::warn!("search: the sleep helper failed"),
                }
                return;
            }
            PanelEvent::Answer {
                id,
                confirmed,
                blocked,
            } => {
                if confirmed {
                    self.run_confirmed_action(&id, blocked);
                }
                return;
            }
            PanelEvent::RatesFetched => search::rates::fetched(),
        }
        if self.overview_showing() && !self.overview.search.is_empty() {
            self.refresh_search_panel();
            self.queue_redraw();
        }
    }

    /// Whether the current workspace tiles (anything but Floating).
    fn workspace_tiles(&self) -> Option<bool> {
        self.workspaces
            .get(self.active_workspace)
            .map(|w| !matches!(w.kind, LayoutKind::Floating))
    }

    /// Ask the providers again for the current query, after the query or the
    /// app results changed. The selection is the caller's.
    pub(crate) fn refresh_search_panel(&mut self) {
        let q = self.overview.search.trim().to_string();
        if q.is_empty() {
            self.overview.search_panel.groups.clear();
            self.overview.search_panel.apps_first = true;
            return;
        }
        let providers = search::Providers::current();
        let rates = if providers.currency {
            self.maybe_fetch_rates();
            search::rates::current()
        } else {
            None
        };
        let src = search::Sources {
            providers,
            dec: search::calc::decimal_separator(),
            rates: rates.as_ref(),
            settings: search::builtin_settings(),
            actions: search::builtin_actions(),
        };
        let tiles = self.workspace_tiles();
        let groups = {
            let apps: Vec<(&str, &crate::appmatch::SearchFields)> = self
                .overview
                .search_apps
                .iter()
                .map(|a| (a.name.as_str(), &a.search))
                .collect();
            let toggles = &self.overview.search_panel.toggles;
            search::search_all(&q, &apps, &src, |id| {
                if id == "tiling" {
                    tiles
                } else {
                    toggles.get(id).copied()
                }
            })
        };
        let apps_first = groups.first().is_none_or(|g| g.kind == Kind::Apps);
        // search_all drops typo-only app matches when another group matches;
        // the app tiles above the list follow it.
        if !groups.iter().any(|g| g.kind == Kind::Apps) {
            self.overview.search_apps.clear();
        }
        let groups: Vec<Group> = groups
            .into_iter()
            .filter(|g| g.kind != Kind::Apps)
            .collect();
        let wants_states = groups.iter().flat_map(|g| &g.items).any(
            |i| matches!(&i.target, Target::Action(id) if HELPER_TOGGLES.contains(&id.as_str())),
        );
        let panel = &mut self.overview.search_panel;
        panel.groups = groups;
        panel.apps_first = apps_first;
        if wants_states && !panel.states_asked {
            panel.states_asked = true;
            self.ask_toggle_states();
        }
    }

    /// Where the selection starts for the current results: the best group's first row.
    pub(crate) fn search_first_selection(&self) -> usize {
        let p = &self.overview.search_panel;
        if p.apps_first || p.is_empty() {
            0
        } else {
            self.overview.search_apps.len()
        }
    }

    /// Read the toggles' states once per search session, off this thread.
    fn ask_toggle_states(&mut self) {
        let Some(tx) = self.panel_sender() else {
            return;
        };
        run_off_thread(
            "search-state",
            gjs_helper("run-action.js", &["--state"]),
            STATE_TIMEOUT,
            true,
            move |_, out| {
                let _ = tx.send(PanelEvent::States(parse_states(&out)));
            },
        );
    }

    /// Start fetch-rates.js when currency conversion is on and the rates are
    /// due. At most once per search session; the helper's lock file keeps two
    /// downloads from overlapping.
    fn maybe_fetch_rates(&mut self) {
        if self.overview.search_panel.rates_asked {
            return;
        }
        self.overview.search_panel.rates_asked = true;
        if !search::rates::fetch_due(SystemTime::now()) {
            return;
        }
        let Some(tx) = self.panel_sender() else {
            return;
        };
        run_off_thread(
            "search-rates",
            gjs_helper("fetch-rates.js", &[]),
            FETCH_TIMEOUT,
            false,
            move |_, _| {
                let _ = tx.send(PanelEvent::RatesFetched);
            },
        );
    }

    /// Run a helper action off this thread and forget it.
    fn run_helper(&self, args: &[&str], limit: Duration) {
        run_off_thread(
            "search-action",
            gjs_helper("run-action.js", args),
            limit,
            false,
            |_, _| {},
        );
    }

    /// Change to the dark or the light style, with a fade
    /// ([`crate::stylefade`]). Every way inside the Core goes through here.
    /// `done` hears on another thread whether the setting was written.
    pub(crate) fn set_dark_style(
        &mut self,
        name: &str,
        on: bool,
        limit: Duration,
        done: impl FnOnce(bool, String) + Send + 'static,
    ) -> bool {
        let before = self.overview.dark;
        let ready = self.switch_style(on);
        let tx = self.dbus_cmd_tx.clone();
        run_after(
            name,
            Some(ready),
            dark_style(on),
            limit,
            false,
            move |ok, out| {
                if let (false, Some(tx)) = (ok, &tx) {
                    // Nothing changed after all: draw the old style again.
                    let _ = tx.send(crate::bus::DbusCmd::ThemeDetected(before));
                }
                done(ok, out)
            },
        )
    }

    /// Flip helper toggle `id` to `on`. The row shows the new state at once
    /// and goes back if the helper fails.
    fn flip_helper_toggle(&mut self, id: &str, on: bool) {
        self.overview
            .search_panel
            .toggles
            .insert(id.to_string(), on);
        let Some(tx) = self.panel_sender() else {
            return;
        };
        let owned = id.to_string();
        let done = move |ok: bool, _: String| {
            if !ok {
                let _ = tx.send(PanelEvent::States(HashMap::from([(owned, !on)])));
            }
        };
        if id == "dark-style" {
            self.set_dark_style("search-toggle", on, STATE_TIMEOUT, done);
            return;
        }
        let cmd = gjs_helper("run-action.js", &[id, if on { "on" } else { "off" }]);
        run_off_thread("search-toggle", cmd, STATE_TIMEOUT, false, done);
    }

    /// Put `text` on the clipboard. The Core owns the selection until a client sets another.
    pub(crate) fn copy_to_clipboard(&mut self, text: String) {
        self.set_clipboard(Clipboard {
            text,
            png: Vec::new(),
        });
    }

    pub(crate) fn set_clipboard(&mut self, content: Clipboard) {
        let mut types = vec![
            "text/plain;charset=utf-8".into(),
            "text/plain".into(),
            "UTF8_STRING".into(),
            "STRING".into(),
            "TEXT".into(),
        ];
        if content.text.is_empty() && !content.png.is_empty() {
            types.clear();
        }
        if !content.png.is_empty() {
            types.push("image/png".into());
        }
        self.clipboard_id = self.clipboard_id.wrapping_add(1);
        self.clipboard = Some(Arc::new(content));
        smithay::wayland::selection::data_device::set_data_device_selection(
            &self.display_handle,
            &self.seat,
            types,
            self.clipboard_id,
        );
    }

    pub(crate) fn open_settings_at(&self, page: &str, row: Option<&str>) {
        let script = crate::state::component_script(
            "WORKSPACE_SETTINGS",
            "workspace-settings/run-settings.sh",
        );
        let mut argv = vec![script.to_string_lossy().into_owned(), page.to_string()];
        if let Some(r) = row {
            argv.push(r.to_string());
        }
        let socket = self.socket_name.clone();
        let spawned = std::thread::Builder::new()
            .name("search-settings".into())
            .spawn(move || {
                crate::appsearch::spawn_app("Settings", &argv, None, &socket, &[], &mut |_| {});
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "search: could not open Settings");
        }
    }

    /// Run list row `i`: copy, open Settings, or run the action. Toggles flip
    /// in place and keep the overview open; everything else leaves it.
    pub(crate) fn run_search_result(&mut self, i: usize) {
        let Some(item) = self.overview.search_panel.item(i).cloned() else {
            return;
        };
        if self.shutdown_fade_started.is_some() {
            return;
        }
        match item.target {
            Target::Copy(text) => {
                self.copy_to_clipboard(text);
                self.set_overview(false, true);
            }
            Target::Settings { page, row } => {
                self.open_settings_at(&page, row.as_deref());
                self.set_overview(false, true);
            }
            Target::Action(id) => self.run_search_action(&id),
            Target::App(_) => {}
        }
    }

    pub(crate) fn run_shortcut_action(&mut self, id: &str) {
        if id == "overview" {
            self.set_overview(true, true);
        } else if id == "dark-style" && self.style_fade.known {
            let on = !self.overview.dark;
            self.set_dark_style("shortcut-style", on, STATE_TIMEOUT, |_, _| {});
        } else if HELPER_TOGGLES.contains(&id) {
            // Outside search there is no cached toggle state.
            self.run_helper(&[id, "toggle"], STATE_TIMEOUT);
        } else {
            self.run_search_action(id);
        }
    }

    pub(crate) fn run_search_action(&mut self, id: &str) {
        let Some(def) = search::action(id) else {
            return;
        };
        if POWER_ACTIONS.contains(&id) {
            self.set_overview(false, true);
            self.start_power_action(id);
            return;
        }
        match def.kind {
            ActionKind::Toggle => {
                if id == "tiling" {
                    let kind = if self.workspace_tiles() == Some(true) {
                        LayoutKind::Floating
                    } else {
                        tiling_mode()
                    };
                    self.set_workspace_layout_by_user(self.active_workspace, kind);
                } else {
                    // An unknown state is not flipped: on or off would be a guess.
                    let Some(on) = self.overview.search_panel.toggles.get(id).copied() else {
                        return;
                    };
                    self.flip_helper_toggle(id, !on);
                }
                self.refresh_search_panel();
                self.queue_redraw();
            }
            ActionKind::Confirm => {
                self.set_overview(false, true);
                self.ask_search_action(id, None, false);
            }
            ActionKind::Action => {
                if let Some(kind) = def.layout.as_deref().and_then(LayoutKind::from_mode) {
                    self.set_workspace_layout_by_user(self.active_workspace, kind);
                    self.set_overview(false, true);
                    return;
                }
                match id {
                    "app-grid" => self.set_overview_stage(crate::overview::APP_GRID as u32, true),
                    "screenshot" | "screen-recording" => {
                        self.set_overview(false, true);
                        self.spawn_shot_ui();
                    }
                    "lock" => self.request_lock(),
                    _ => self.set_overview(false, true),
                }
            }
        }
    }

    /// Let the helper ask logind which app blocks `id`. It answers with the question for
    /// the system prompt, or sleeps when nothing blocks that.
    fn start_power_action(&mut self, id: &str) {
        let Some(tx) = self.panel_sender() else {
            return;
        };
        let owned = id.to_string();
        run_off_thread(
            "search-power",
            gjs_helper("run-action.js", &[id]),
            POWER_TIMEOUT,
            true,
            move |ok, out| {
                let _ = tx.send(PanelEvent::PowerQuestion {
                    id: owned,
                    question: serde_json::from_str(&out).ok().filter(|_| ok),
                });
            },
        );
    }

    /// Ask on the system prompt before `id` runs, with the action's own words unless
    /// there is a `body`.
    fn ask_search_action(&mut self, id: &str, body: Option<String>, blocked: bool) {
        let (Some(tx), Some(def)) = (self.panel_sender(), search::action(id)) else {
            return;
        };
        let (title, plain) = def
            .confirm
            .clone()
            .unwrap_or_else(|| (def.title.clone(), String::new()));
        let (reply, answer) = async_channel::bounded::<String>(1);
        self.spawn_prompt_ui(
            &title,
            &body.unwrap_or(plain),
            reply,
            crate::bus::PromptMode::Confirm,
        );
        let id = id.to_string();
        let spawned = std::thread::Builder::new()
            .name("search-confirm".into())
            .spawn(move || {
                let confirmed = answer.recv_blocking().is_ok_and(|a| a == "confirm");
                let _ = tx.send(PanelEvent::Answer {
                    id,
                    confirmed,
                    blocked,
                });
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "search: could not wait for the prompt");
        }
    }

    /// The user said yes on the system prompt for `id`. `blocked` when the prompt named
    /// an app that blocks it.
    fn run_confirmed_action(&mut self, id: &str, blocked: bool) {
        if id == "logout" {
            self.start_shutdown_fade();
        } else if POWER_ACTIONS.contains(&id) {
            let yes = if blocked { "--anyway" } else { "--confirmed" };
            self.run_helper(&[id, yes], POWER_TIMEOUT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screens_do_not_draw_each_others_card_away() {
        let mut cards = Rasters::default();
        let mut drawn = Vec::new();
        let mut frame = |key: i32, screens: usize| {
            cards.get(key, screens, || {
                drawn.push(key);
                MemoryRenderBuffer::default()
            });
        };
        for _ in 0..3 {
            frame(1, 2);
            frame(2, 2);
        }
        // Another result list: the oldest goes. Then one screen is unplugged.
        frame(3, 2);
        frame(2, 1);
        frame(2, 1);
        frame(3, 1);
        assert_eq!(drawn, [1, 2, 3, 3]);
        assert_eq!(cards.0.len(), 1);
    }

    #[test]
    fn large_paste_finishes_after_the_reader_starts() {
        let content = Arc::new(Clipboard {
            text: "中".repeat(65536),
            png: vec![42; 256 * 1024],
        });
        for picture in [false, true] {
            let (mut reader, writer) = std::io::pipe().unwrap();
            write_selection(writer.into(), content.clone(), picture);
            let mut received = Vec::new();
            reader.read_to_end(&mut received).unwrap();
            assert_eq!(
                received.len(),
                if picture {
                    content.png.len()
                } else {
                    content.text.len()
                }
            );
            assert!(
                received
                    == if picture {
                        content.png.as_slice()
                    } else {
                        content.text.as_bytes()
                    }
            );
        }
    }

    use serde_json::json;

    #[test]
    fn tiling_mode_matches_the_quick_settings() {
        // The cases of actions.test.js "tiling mode for".
        assert_eq!(tiling_mode_for(None), LayoutKind::Chill);
        assert_eq!(tiling_mode_for(Some(&json!({}))), LayoutKind::Chill);
        assert_eq!(
            tiling_mode_for(Some(&json!({"tilingMode": "rio"}))),
            LayoutKind::Rio
        );
        assert_eq!(
            tiling_mode_for(Some(&json!({"tilingMode": "bogus"}))),
            LayoutKind::Chill
        );
        assert_eq!(
            tiling_mode_for(Some(&json!({"newWorkspaces": "mixed"}))),
            LayoutKind::from_mode("mixed").unwrap()
        );
        assert_eq!(
            tiling_mode_for(Some(&json!({"newWorkspaces": "floating"}))),
            LayoutKind::Chill
        );
        assert_eq!(
            tiling_mode_for(Some(&json!({"tilingMode": "Smeary"}))),
            LayoutKind::from_mode("smeary").unwrap()
        );
    }

    #[test]
    fn power_question_comes_from_the_helper() {
        let read = |s| serde_json::from_str::<PowerQuestion>(s).ok();
        assert_eq!(
            read(r#"{"body":"T3 Code blocks sleep.","blocked":true}"#),
            Some(PowerQuestion {
                body: "T3 Code blocks sleep.".into(),
                blocked: true
            })
        );
        assert_eq!(read("{}\n"), Some(PowerQuestion::default()));
        assert_eq!(read(""), None);
        assert!(POWER_ACTIONS.iter().all(|id| search::action(id).is_some()));
    }

    #[test]
    fn states_keep_only_helper_toggles() {
        let s =
            parse_states(r#"{"dark-style":true,"wifi":false,"tiling":true,"x":true,"dnd":"yes"}"#);
        assert_eq!(s.len(), 2);
        assert_eq!(s.get("dark-style"), Some(&true));
        assert_eq!(s.get("wifi"), Some(&false));
        assert!(parse_states("not json").is_empty());
        assert!(parse_states("[true]").is_empty());
    }

    fn group(kind: Kind, n: usize) -> Group {
        let item = Item {
            kind,
            title: "t".into(),
            subtitle: String::new(),
            icon: String::new(),
            score: 0,
            target: Target::Copy(String::new()),
        };
        Group {
            kind,
            items: vec![item; n],
        }
    }

    #[test]
    fn lines_follow_the_groups() {
        let full = Size::from((1600, 1000));
        let (card, lines) = panel_lines(
            full,
            300,
            &[group(Kind::Calculator, 1), group(Kind::Settings, 2)],
        );
        let kinds: Vec<Line> = lines.iter().map(|(l, _)| *l).collect();
        assert_eq!(
            kinds,
            vec![
                Line::Header(Kind::Calculator),
                Line::Row(0),
                Line::Header(Kind::Settings),
                Line::Row(1),
                Line::Row(2)
            ]
        );
        assert_eq!(card.size.w, PANEL_W);
        assert_eq!(card.size.h, 2 * PAD + 2 * HEADER_H + 3 * ROW_H);
        assert_eq!(card.loc.x, (1600 - PANEL_W) / 2);
        assert!(panel_lines(full, 300, &[]).1.is_empty());
    }

    #[test]
    fn a_narrow_screen_gets_no_list() {
        for w in [0, 40, 60, 100, 160] {
            let (card, lines) = panel_lines(Size::from((w, 800)), 100, &[group(Kind::Settings, 2)]);
            assert!(lines.is_empty() && card.size.w == 0, "width {w}");
        }
        let (_, lines) = panel_lines(Size::from((300, 800)), 100, &[group(Kind::Settings, 2)]);
        assert!(lines.iter().all(|(_, r)| r.size.w > 0));
    }

    #[test]
    fn lines_stop_at_the_screen_edge() {
        let full = Size::from((800, 400));
        let (card, lines) = panel_lines(
            full,
            250,
            &[group(Kind::Settings, 3), group(Kind::Actions, 3)],
        );
        assert!(card.loc.y + card.size.h <= 400);
        assert_eq!(lines.len(), 3, "one header and two rows fit: {lines:?}");
    }
}
