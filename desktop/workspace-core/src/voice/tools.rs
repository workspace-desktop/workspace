//! Resolve spoken numbers locally. Never send desktop identifiers to the peer.
use super::apps::{self, Found};
use crate::{
    appmatch, appsearch,
    layout::{self, LayoutKind},
    snap::SnapZone,
    WorkspaceCore,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::IsAlive;
use smithay::wayland::shell::xdg::XdgShellHandler;
use std::process::{Command, Stdio};
use voice_protocol::{
    web, Direction, Layout, Mark, Media, Screen, Session, Tool, Volume, WindowAction,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub active: usize,
    pub ids: Vec<u64>,
    pub focus: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Info,
    Switch(usize, u64),
    Move(u32, usize, u64),
    Layout(Layout),
    Reply(String, Option<u32>),
    Open(String, bool),
    Focus(String),
    Web(String),
    Page(String),
    ToScreen(u32, Screen),
    Night(bool),
    Quiet(bool),
    Level(u32),
    Bright(String),
    Media(Media),
    Lock,
    Session(Session),
    Window(u32, WindowAction),
    Dark(bool),
    Volume(Volume),
    Screenshot,
}

const CHANGED: &str = "The window or workspace changed. Try again.";
const MISSING: &str = "No window has focus.";
const INVALID: &str = "That workspace is unavailable.";

impl Snapshot {
    pub fn capture(core: &WorkspaceCore) -> Self {
        Self {
            active: core.active_workspace,
            ids: core.workspaces.iter().map(|w| w.stable_id).collect(),
            focus: core
                .focused_window()
                .filter(|w| w.alive())
                .and_then(|w| layout::window_state(&w))
                .and_then(|s| u32::try_from(s.id).ok()),
        }
    }

    pub(super) fn resolve(&self, now: &Self, tool: Tool) -> Result<Action, &'static str> {
        tool.validate(self.ids.len() as u32).map_err(|_| INVALID)?;
        if let Tool::WorkspaceInfo {} = tool {
            return Ok(Action::Info);
        }
        if let Tool::Reply { text, mark } = tool {
            let focus = (mark == Some(Mark::Focused) && self == now)
                .then_some(self.focus)
                .flatten();
            return Ok(Action::Reply(text, focus));
        }
        if self != now || self.ids.get(self.active).is_none() {
            return Err(CHANGED);
        }
        let target = |n: u32| -> Result<(usize, u64), &'static str> {
            let i = n.checked_sub(1).ok_or(INVALID)? as usize;
            Ok((i, *self.ids.get(i).ok_or(INVALID)?))
        };
        match tool {
            Tool::SwitchWorkspace { number } => {
                let (i, id) = target(number)?;
                Ok(Action::Switch(i, id))
            }
            Tool::MoveFocused { number } => {
                let (i, id) = target(number)?;
                Ok(Action::Move(self.focus.ok_or(MISSING)?, i, id))
            }
            Tool::SetLayout { mode } => Ok(Action::Layout(mode)),
            Tool::StepWorkspace { direction } => {
                let i = match direction {
                    Direction::Previous => self
                        .active
                        .checked_sub(1)
                        .ok_or("Already on the first workspace.")?,
                    Direction::Next => self.active + 1,
                };
                Ok(Action::Switch(
                    i,
                    *self.ids.get(i).ok_or("Already on the last workspace.")?,
                ))
            }
            Tool::OpenApp { name } => Ok(Action::Open(name, false)),
            Tool::NewWindow { name } => Ok(Action::Open(name, true)),
            Tool::OpenWebsite { address } => Ok(Action::Web(format!("https://{address}"))),
            Tool::WebSearch { query } => Ok(Action::Web(web::search_url(&query))),
            Tool::OpenSettingsPage { name } => Ok(Action::Page(name)),
            Tool::MoveToScreen { target } => {
                Ok(Action::ToScreen(self.focus.ok_or(MISSING)?, target))
            }
            Tool::NightLight { enabled } => Ok(Action::Night(enabled)),
            Tool::DoNotDisturb { enabled } => Ok(Action::Quiet(enabled)),
            Tool::VolumeLevel { percent } => Ok(Action::Level(percent)),
            Tool::Brightness { percent } => Ok(Action::Bright(percent.to_string())),
            Tool::StepBrightness { up } => {
                Ok(Action::Bright(if up { "up" } else { "down" }.into()))
            }
            Tool::Media { action } => Ok(Action::Media(action)),
            Tool::LockScreen {} => Ok(Action::Lock),
            Tool::EndSession { action } => Ok(Action::Session(action)),
            Tool::FocusWindow { name } => Ok(Action::Focus(name)),
            Tool::FocusedWindow { action } => {
                Ok(Action::Window(self.focus.ok_or(MISSING)?, action))
            }
            Tool::DarkMode { enabled } => Ok(Action::Dark(enabled)),
            Tool::Volume { action } => Ok(Action::Volume(action)),
            Tool::Screenshot {} => Ok(Action::Screenshot),
            Tool::Unavailable {} => {
                Err("Nothing changed. Try a single action like opening Calculator.")
            }
            Tool::Help {} | Tool::WorkspaceInfo {} | Tool::Reply { .. } => Err(INVALID),
        }
    }
}

pub(crate) fn dispatch(
    core: &mut WorkspaceCore,
    saved: &Snapshot,
    tool: Tool,
) -> Result<(String, Option<u32>), &'static str> {
    if core
        .voice
        .card
        .as_ref()
        .is_some_and(|c| c.stale || c.windows_changed && matches!(tool, Tool::FocusWindow { .. }))
    {
        return Err(CHANGED);
    }
    dispatch_snapshot(core, saved, tool)
}

// A live task has its own checked picture. The ordinary voice card can
// already be stale, including after the user answered Core's prompt.
pub(crate) fn dispatch_snapshot(
    core: &mut WorkspaceCore,
    saved: &Snapshot,
    tool: Tool,
) -> Result<(String, Option<u32>), &'static str> {
    let now = Snapshot::capture(core);
    let kind = core.workspaces.get(now.active).ok_or(INVALID)?.kind;
    let old = kind.mode_str();
    let message =
        match saved.resolve(&now, tool)? {
            Action::Info => format!(
                "Workspace {} of {}. The layout is {old}.",
                now.active + 1,
                now.ids.len()
            ),
            Action::Reply(text, mark) => return Ok((format!("The model said \"{text}\""), mark)),
            Action::Open(name, new) => open(core, &name, new)?,
            Action::Web(url) => browse(core, url)?,
            Action::Page(name) => settings_page(core, &name)?,
            Action::ToScreen(id, target) => to_screen(core, id, target)?,
            Action::Night(on) => setting(
                core,
                crate::search_panel::gjs_helper("run-action.js", &["night-light", on_off(on)]),
                if on {
                    "Night light is on."
                } else {
                    "Night light is off."
                },
            )?,
            Action::Quiet(on) => setting(
                core,
                crate::search_panel::gjs_helper("run-action.js", &["dnd", on_off(on)]),
                if on {
                    "Do not disturb is on."
                } else {
                    "Do not disturb is off."
                },
            )?,
            Action::Level(percent) => {
                let mut cmd = Command::new("/usr/bin/wpctl");
                let level = format!("{}.{:02}", percent / 100, percent % 100);
                cmd.args(["set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", &level]);
                setting(core, cmd, &format!("The volume is at {percent} percent."))?
            }
            Action::Bright(to) => setting(
                core,
                crate::search_panel::gjs_helper("run-action.js", &["brightness", &to]),
                &match to.as_str() {
                    "up" => "The screen is brighter.".into(),
                    "down" => "The screen is dimmer.".into(),
                    percent => format!("The brightness is at {percent} percent."),
                },
            )?,
            Action::Media(action) => {
                let (id, done) = match action {
                    Media::Play => ("play", "Playing."),
                    Media::Pause => ("pause", "Paused."),
                    Media::Next => ("next", "Skipped to the next one."),
                    Media::Previous => ("previous", "Went back to the previous one."),
                };
                setting(
                    core,
                    crate::search_panel::gjs_helper("run-action.js", &["media", id]),
                    done,
                )?
            }
            Action::Lock => {
                // The lock clears the card. Let this turn end first.
                core.loop_handle
                    .insert_idle(|data| data.state.request_lock());
                "Locking the screen.".into()
            }
            Action::Session(action) => {
                // The same question as from the search and the power menu.
                let id = match action {
                    Session::ShutDown => "power-off",
                    Session::Restart => "restart",
                    Session::LogOut => "logout",
                };
                core.loop_handle
                    .insert_idle(move |data| data.state.run_search_action(id));
                "Confirm it in the dialog.".into()
            }
            Action::Focus(name) => focus(core, &name)?,
            Action::Window(id, action) => window(core, id, action)?.into(),
            Action::Screenshot => {
                // Print stops a recording. Voice may only ask for the picker.
                if core.recording.is_some() {
                    return Err("Finish recording before taking a screenshot.");
                }
                let before = core.shot_children.len();
                core.spawn_shot_ui();
                if core.shot_children.len() == before {
                    return Err("Could not start the screenshot tool.");
                }
                "Choose what to capture in the screenshot tool.".into()
            }
            Action::Dark(enabled) => setting(
                core,
                Change::Dark(enabled),
                if enabled {
                    "Dark mode is on."
                } else {
                    "Dark mode is off."
                },
            )?,
            Action::Volume(action) => {
                let mut cmd = Command::new("/usr/bin/wpctl");
                let sink = "@DEFAULT_AUDIO_SINK@";
                let message = match action {
                    Volume::Mute | Volume::Unmute => {
                        let mute = action == Volume::Mute;
                        cmd.args(["set-mute", sink, if mute { "1" } else { "0" }]);
                        if mute {
                            "Sound is muted."
                        } else {
                            "Sound is unmuted."
                        }
                    }
                    Volume::Up | Volume::Down => {
                        let up = action == Volume::Up;
                        cmd.args([
                            "set-volume",
                            "-l",
                            "1.0",
                            sink,
                            if up { "5%+" } else { "5%-" },
                        ]);
                        if up {
                            "Asked for higher volume."
                        } else {
                            "Asked for lower volume."
                        }
                    }
                };
                setting(core, cmd, message)?
            }
            Action::Switch(index, id) => {
                if index == now.active {
                    format!("Already on workspace {}.", index + 1)
                } else {
                    core.activate_workspace(index as u32);
                    if core.workspace_index_by_id(id) != Some(core.active_workspace) {
                        return Err("Workspace did not switch.");
                    }
                    format!("Switched to workspace {}.", core.active_workspace + 1)
                }
            }
            Action::Move(window, index, id) => {
                let name = core
                    .shared
                    .windows_snapshot()
                    .into_iter()
                    .find(|r| r.id == window)
                    .and_then(|r| r.app_id.rsplit('.').next().map(str::to_owned))
                    .map(|s| {
                        s.chars()
                            .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
                            .take(40)
                            .collect::<String>()
                    })
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "the window".into());
                if now.active == index {
                    format!("The window is already on workspace {}.", index + 1)
                } else {
                    core.move_window_by_id(window, index);
                    let (_, actual) = core.window_by_id(window).ok_or(CHANGED)?;
                    if core.workspace_index_by_id(id) != Some(actual) {
                        return Err("The window did not move.");
                    }
                    format!("Moved {name} to workspace {}.", actual + 1)
                }
            }
            Action::Layout(mode) => {
                let new = match mode {
                    Layout::Tiled => LayoutKind::Tiled,
                    Layout::Floating => LayoutKind::Floating,
                    Layout::Mixed => LayoutKind::Mixed(layout::tiled::TilingStrategy::Bsp),
                };
                if kind == new {
                    format!("The layout is already {old}.")
                } else {
                    core.set_workspace_layout_by_user(now.active, new);
                    if core.workspaces.get(now.active).is_none_or(|w| {
                        w.kind != new || Some(&w.stable_id) != now.ids.get(now.active)
                    }) {
                        return Err("The layout did not change.");
                    }
                    format!("Changed the layout from {old} to {}.", new.mode_str())
                }
            }
        };
    Ok((message, None))
}

fn window(
    core: &mut WorkspaceCore,
    id: u32,
    action: WindowAction,
) -> Result<&'static str, &'static str> {
    let (window, _) = core.window_by_id(id).ok_or(CHANGED)?;
    let top = window.toplevel().filter(|t| t.alive()).ok_or(CHANGED)?;
    match action {
        WindowAction::Minimize => {
            if !core.minimize_window(&window) {
                return Err("Could not minimize this window.");
            }
            Ok("Minimized the window.")
        }
        WindowAction::Close => {
            core.close_window_by_id(id);
            Ok("Asked the app to close this window.")
        }
        WindowAction::Maximize => {
            if layout::is_fullscreen(&window) {
                return Err("Leave full screen first.");
            }
            core.maximize_request(top.clone());
            Ok("Requested a maximized window.")
        }
        WindowAction::Unmaximize => {
            if layout::is_fullscreen(&window) {
                return Err("Leave full screen first.");
            }
            core.unmaximize_request(top.clone());
            Ok("Asked the app to restore the window size.")
        }
        WindowAction::ExitFullscreen => {
            if !layout::is_fullscreen(&window) {
                return Ok("The window isn't full screen.");
            }
            if crate::compositor_fullscreen::is_on(&window) {
                core.set_compositor_fullscreen(&window, false);
            } else {
                core.unfullscreen_request(top.clone());
            }
            if layout::is_fullscreen(&window) {
                return Err("Could not leave full screen.");
            }
            Ok("Left full screen.")
        }
        WindowAction::Fullscreen => {
            core.set_compositor_fullscreen(&window, true);
            if !layout::is_fullscreen(&window) {
                return Err("Could not enter full screen.");
            }
            Ok("The window is full screen.")
        }
        WindowAction::LeftHalf | WindowAction::RightHalf => {
            let left = action == WindowAction::LeftHalf;
            if !core.snap_focused(if left {
                SnapZone::Left
            } else {
                SnapZone::Right
            }) {
                return Err("Could not tile this window.");
            }
            Ok(if left {
                "Placed the window on the left."
            } else {
                "Placed the window on the right."
            })
        }
    }
}

pub(super) fn label(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric() || " .-_+".contains(*c))
        .take(36)
        .collect()
}

/// The one app a spoken name means, or what to say when there is none. The
/// name only picks an entry. It never becomes a path or an argument.
pub(crate) fn resolve_app<'a>(
    entries: &'a [(String, appsearch::AppEntry)],
    name: &str,
) -> Result<&'a appsearch::AppEntry, String> {
    match apps::find(entries, &appsearch::defaults(), name, |_| false) {
        Found::One(app) => Ok(app),
        Found::Several(apps) => Err(format!(
            "Did you mean {}?",
            apps::labels(&apps).join(" or ")
        )),
        Found::None => Err(not_found(name)),
    }
}

pub(super) fn not_found(name: &str) -> String {
    format!("I couldn't find an app called {}.", label(name))
}

/// A window of `app`, the last used one first.
pub(super) fn window_of(core: &WorkspaceCore, app: &appsearch::AppEntry) -> Option<u32> {
    let windows = core.shared.windows_snapshot();
    let owned = windows.iter().filter(|w| owns_window(core, app, w));
    owned
        .min_by_key(|w| {
            core.mru_windows
                .iter()
                .position(|id| *id == u64::from(w.id))
                .unwrap_or(usize::MAX)
        })
        .map(|w| w.id)
}

pub(super) fn owns_window(
    core: &WorkspaceCore,
    app: &appsearch::AppEntry,
    w: &crate::bus::WinRecord,
) -> bool {
    let image = apps::image_of(w.pid);
    let shown = core.icons.app_name_for(&w.app_id);
    (image.is_some() || !apps::another(app, &w.app_id, &appsearch::all_entries()))
        && apps::owns(app, &w.app_id, shown, image.as_deref())
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

/// Open an https address in the default browser.
fn browse(core: &mut WorkspaceCore, url: String) -> Result<String, &'static str> {
    const FAILED: &str = "Could not start the browser.";
    if !url.starts_with("https://") {
        return Err(FAILED);
    }
    let message = match url.strip_prefix("https://duckduckgo.com/?q=") {
        Some(_) => "Asked your browser to search the web.".into(),
        None => format!("Asked your browser to open {}.", &url["https://".len()..]),
    };
    let launched = core.note_own_launch();
    let socket = core.socket_name.clone();
    let argv = ["/usr/bin/xdg-open".into(), url];
    std::thread::Builder::new()
        .name("voice-browser".into())
        .spawn(move || {
            appsearch::spawn_app("Browser", &argv, None, &socket, &[], &mut |pid| {
                appsearch::note_launched(&launched, pid);
            });
        })
        .map(|_| message)
        .map_err(|_| FAILED)
}

/// The page of Settings a spoken name means, and its title.
pub(super) fn find_page(name: &str) -> Option<(&'static str, &'static str)> {
    use crate::search::builtin_settings;
    let query = appmatch::Query::parse(name);
    let pages = || builtin_settings().iter().filter(|e| e.row.is_none());
    let said = apps::compact(name);
    // "Sound" is often heard as "zone", which would find the time zone.
    if said == "zone" {
        return None;
    }
    let page = pages()
        .find(|e| apps::compact(&e.title) == said)
        .or_else(|| {
            appmatch::rank(pages(), |e| &e.fields, &query, 1)
                .into_iter()
                .next()
        })
        .or_else(|| {
            // "Wallpaper" is a row. Open the page it is on.
            let row = appmatch::rank(builtin_settings().iter(), |e| &e.fields, &query, 1)
                .into_iter()
                .next()?;
            pages().find(|e| e.page == row.page)
        })?;
    Some((&page.page, &page.title))
}

fn settings_page(core: &mut WorkspaceCore, name: &str) -> Result<String, &'static str> {
    let Some((page, title)) = find_page(name) else {
        return Ok(format!(
            "I couldn't find a Settings page called {}.",
            label(name)
        ));
    };
    core.open_settings_at(page, None);
    Ok(format!("Asked Settings to open {title}."))
}

/// The neighbour of `from` in one direction, or the only other screen.
pub(super) fn neighbour(
    screens: &[(
        String,
        smithay::utils::Rectangle<i32, smithay::utils::Logical>,
    )],
    from: &str,
    target: Screen,
) -> Result<usize, &'static str> {
    let at = screens
        .iter()
        .position(|(name, _)| name == from)
        .ok_or(CHANGED)?;
    if screens.len() < 2 {
        return Err("There is only one screen.");
    }
    if target == Screen::Other {
        return Ok((at + 1) % screens.len());
    }
    let centre = |i: usize| {
        let r = screens[i].1;
        (r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2)
    };
    let here = centre(at);
    let beside = |i: &usize| {
        let (x, y) = (centre(*i).0 - here.0, centre(*i).1 - here.1);
        match target {
            Screen::Left => x < 0 && x.abs() >= y.abs(),
            Screen::Right => x > 0 && x.abs() >= y.abs(),
            Screen::Up => y < 0 && y.abs() > x.abs(),
            Screen::Down => y > 0 && y.abs() > x.abs(),
            Screen::Other => false,
        }
    };
    (0..screens.len())
        .filter(beside)
        .min_by_key(|i| (centre(*i).0 - here.0).abs() + (centre(*i).1 - here.1).abs())
        .ok_or("There is no screen on that side.")
}

fn to_screen(core: &mut WorkspaceCore, id: u32, target: Screen) -> Result<String, &'static str> {
    let (window, workspace) = core.window_by_id(id).ok_or(CHANGED)?;
    let top = window
        .toplevel()
        .filter(|t| t.alive())
        .cloned()
        .ok_or(CHANGED)?;
    if workspace != core.active_workspace {
        return Err(CHANGED);
    }
    if layout::is_fullscreen(&window) {
        return Err("Leave full screen first.");
    }
    let mut screens: Vec<_> = core
        .layout_outputs()
        .iter()
        .filter_map(|o| Some((o.name(), core.space.output_geometry(o)?)))
        .collect();
    screens.sort_by_key(|(_, r)| (r.loc.x, r.loc.y));
    let from = core.output_name_for_window(&window);
    let to = neighbour(&screens, &from, target)?;
    let (name, _) = screens[to].clone();
    let maximized = window.toplevel().is_some_and(|t| {
        t.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Maximized))
    });
    core.cancel_pointer_grab();
    if maximized {
        core.unmaximize_request(top.clone());
    }
    core.snap_forget(&window);
    // The user chose its screen, so it stays there.
    core.forget_away(&window);
    let area = core.work_area_for(&name).rect;
    let size = layout::fit_within(window.geometry().size, area.size);
    let at = area.loc
        + smithay::utils::Point::from(((area.size.w - size.w) / 2, (area.size.h - size.h) / 2));
    core.space.map_element(window.clone(), at, true);
    core.end_floating_move(&window, Some(&from), false);
    if maximized {
        core.maximize_request(top);
    }
    core.focus_window_by_id(id);
    core.refresh_windows_snapshot();
    if core.output_name_for_window(&window) != name {
        return Err("Could not move the window to that screen.");
    }
    Ok("Moved the window to the other screen.".into())
}

fn open(core: &mut WorkspaceCore, name: &str, new: bool) -> Result<String, &'static str> {
    let entries = appsearch::all_entries();
    if entries.is_empty() {
        return Err("The app list isn't ready. Try again.");
    }
    if let Some(Tool::OpenWebsite { address }) = super::plan::site(&entries, name).filter(|_| !new)
    {
        return browse(core, format!("https://{address}"));
    }
    let found = apps::find(&entries, &appsearch::defaults(), name, |app| {
        window_of(core, app).is_some()
    });
    match found {
        Found::One(app) => start(core, &app.clone(), new),
        Found::Several(apps) => Ok(format!(
            "Did you mean {}?",
            apps::labels(&apps).join(" or ")
        )),
        Found::None => Ok(not_found(name)),
    }
}

/// Bring the app's window forward, or start the app as the launcher does.
pub(super) fn start(
    core: &mut WorkspaceCore,
    app: &appsearch::AppEntry,
    new: bool,
) -> Result<String, &'static str> {
    let name = label(&app.name);
    if !new {
        if let Some(id) = window_of(core, app) {
            core.focus_window_by_id(id);
            if Snapshot::capture(core).focus != Some(id) {
                return Err("Could not focus that window.");
            }
            return Ok(format!("{name} is in front."));
        }
    }
    let before = core
        .shared
        .windows_snapshot()
        .iter()
        .map(|w| w.id)
        .collect();
    let launch = core.note_own_launch();
    if !appsearch::launch(app, core.socket_name.as_os_str(), launch) {
        return Err("Could not start the app.");
    }
    if let Some(card) = core.voice.card.as_mut() {
        card.launch = Some((Box::new(app.clone()), before));
    }
    Ok(format!("Asked {name} to open."))
}

pub(super) const NO_WINDOW: &str = "I couldn't find an open window with that name.";

fn matches_window(core: &WorkspaceCore, w: &crate::bus::WinRecord, name: &str) -> bool {
    appmatch::id_word(&w.app_id) == name
        || core
            .icons
            .app_name_for(&w.app_id)
            .is_some_and(|n| appmatch::normalize(n) == name)
        || appmatch::normalize(&w.title) == name
}

pub(super) fn has_window(core: &WorkspaceCore, name: &str) -> bool {
    let name = appmatch::normalize(name);
    core.shared
        .windows_snapshot()
        .iter()
        .any(|w| matches_window(core, w, &name))
}

fn focus(core: &mut WorkspaceCore, name: &str) -> Result<String, &'static str> {
    let name = appmatch::normalize(name);
    let windows = core.shared.windows_snapshot();
    let mut matches = windows.iter().filter(|w| matches_window(core, w, &name));
    let Some(target) = matches.next() else {
        // "Go to T3 Code" also starts it.
        let entries = appsearch::all_entries();
        let found = apps::find(&entries, &appsearch::defaults(), &name, |app| {
            window_of(core, app).is_some()
        });
        let Found::One(app) = found else {
            return Err(NO_WINDOW);
        };
        return start(core, &app.clone(), false);
    };
    if matches.next().is_some() {
        return Err("Several windows match. Say the window title.");
    }
    core.focus_window_by_id(target.id);
    if Snapshot::capture(core).focus != Some(target.id) {
        return Err("Could not focus that window.");
    }
    Ok("The window is in front.".into())
}

/// What [`setting`] does.
pub(super) enum Change {
    Run(Command),
    Dark(bool),
}

impl From<Command> for Change {
    fn from(cmd: Command) -> Self {
        Self::Run(cmd)
    }
}

/// The card says this until it is known how [`setting`] went.
pub(super) const WAITING: &str = "Waiting for the setting to change.";
/// Asking a monitor over its cable takes seconds.
const SETTING_LIMIT: std::time::Duration = std::time::Duration::from_secs(15);
/// How long the card waits for that.
pub(super) const WAITING_TIME: std::time::Duration = std::time::Duration::from_secs(17);

pub(super) fn setting(
    core: &mut WorkspaceCore,
    change: impl Into<Change>,
    success: &str,
) -> Result<String, &'static str> {
    const FAILED: &str = "Could not change the setting. Check Settings.";
    const NOTHING: &str =
        "There is nothing to control. Open a player, or use the screen's own buttons.";
    let card = core.voice.card.as_ref().map(|c| c.id);
    let success = success.to_owned();
    let (tx, rx) = calloop::channel::channel::<(bool, bool)>();
    core.loop_handle
        .insert_source(rx, move |event, _, data| {
            if let calloop::channel::Event::Msg((ok, none)) = event {
                let result = match (ok, none) {
                    (true, _) => Ok(success.clone()),
                    (_, true) => Err(NOTHING),
                    _ => Err(FAILED),
                };
                data.state.setting_changed(card, result);
            }
        })
        .map_err(|_| FAILED)?;
    const NAME: &str = "voice-setting";
    let done = move |ok, out: String| {
        let _ = tx.send((ok, out.trim() == "none"));
    };
    let started = match change.into() {
        Change::Dark(on) => core.set_dark_style(NAME, on, SETTING_LIMIT, done),
        Change::Run(mut cmd) => {
            cmd.stdin(Stdio::null()).stderr(Stdio::null());
            crate::search_panel::run_off_thread(NAME, cmd, SETTING_LIMIT, true, done)
        }
    };
    if !started {
        return Err(FAILED);
    }
    Ok(WAITING.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoken_settings_pages_exist() {
        for (name, page) in [
            ("sound", "sound"),
            ("audio", "sound"),
            ("display", "displays"),
            ("displays", "displays"),
            ("network", "network"),
            ("bluetooth", "bluetooth"),
            ("appearance", "appearance"),
        ] {
            assert_eq!(find_page(name).map(|p| p.0), Some(page), "{name}");
        }
        assert!(find_page("flux capacitor").is_none());
        assert!(find_page("zone").is_none());
        assert_eq!(find_page("time zone").map(|p| p.0), Some("datetime"));
    }

    #[test]
    fn a_screen_is_picked_by_where_it_stands() {
        let rect = |x, y, w, h| smithay::utils::Rectangle::new((x, y).into(), (w, h).into());
        let screens = [
            ("L".to_string(), rect(0, 0, 1080, 1920)),
            ("M".to_string(), rect(1080, 0, 2560, 1440)),
            ("R".to_string(), rect(3640, 0, 1920, 1080)),
        ];
        assert_eq!(neighbour(&screens, "M", Screen::Left), Ok(0));
        assert_eq!(neighbour(&screens, "M", Screen::Right), Ok(2));
        assert_eq!(neighbour(&screens, "L", Screen::Right), Ok(1));
        assert_eq!(neighbour(&screens, "R", Screen::Other), Ok(0));
        assert!(neighbour(&screens, "L", Screen::Left).is_err());
        assert!(neighbour(&screens, "M", Screen::Up).is_err());
        assert!(neighbour(&screens[..1], "L", Screen::Other).is_err());
    }

    #[test]
    fn only_one_clear_app_resolves() {
        let apps = apps::tests::installed();
        assert_eq!(
            resolve_app(&apps, "Firefox").unwrap().name,
            "Firefox Web Browser"
        );
        assert_eq!(resolve_app(&apps, "T3 Code").unwrap().name, "T3-Code");
        assert!(resolve_app(&apps, "studio")
            .unwrap_err()
            .contains("Studio One or Studio Two"));
        for name in ["/bin/sh", "firefox --new-window", "photoshop"] {
            assert!(resolve_app(&apps, name).is_err(), "{name}");
        }
    }
}
