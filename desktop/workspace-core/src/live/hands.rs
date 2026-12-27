use super::{
    eyes::Picture,
    keys::{self, Chord, MODIFIERS},
    *,
};
use crate::agent::input::{Button as HiddenButton, Gesture, Input};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState},
    desktop::{Window, WindowSurfaceType},
    input::{
        keyboard::{FilterResult, Keycode},
        pointer::{AxisFrame, ButtonEvent, MotionEvent, RelativeMotionEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point as Pos, SERIAL_COUNTER},
};
use voice_protocol::Tool;

type Checked<T> = Result<T, Outcome>;
type Position = Pos<f64, Logical>;

pub(super) struct Held {
    pub task: TaskId,
    surface: WlSurface,
    keys: Vec<u32>,
    buttons: Vec<u32>,
    start: Instant,
    end: Instant,
    look: Option<Point>,
    fraction: f64,
    pub next: Instant,
}

// Enter, as the keymap counts its keys.
const ENTER: u32 = 36;

pub(super) struct Typing {
    pub task: TaskId,
    pub id: u64,
    picture: Picture,
    chords: std::vec::IntoIter<Chord>,
    pub next: Instant,
    /// Where the app last showed its text cursor, and how much has been typed
    /// since: keys, and how many of them were Enter.
    caret: Option<Area>,
    since: (usize, usize),
    /// The app stopped showing its text cursor.
    lost: Option<Instant>,
}

impl Typing {
    // A cursor moves along with its text. A jump means that the rest would go
    // into another field.
    fn follows(&mut self, now: Option<Area>) -> Checked<bool> {
        let (old, now) = match (self.caret, now) {
            (None, _) => return Ok(true),
            (Some(_), None) => {
                let lost = *self.lost.get_or_insert_with(Instant::now);
                return if lost.elapsed() < Duration::from_millis(150) {
                    Ok(false)
                } else {
                    Err(Outcome::Stale)
                };
            }
            (Some(old), Some(now)) => (old, now),
        };
        self.lost = None;
        if (old.x, old.y) == (now.x, now.y) {
            return Ok(true);
        }
        let (keys, enters) = self.since;
        let height = old.h.max(now.h).clamp(8., 96.);
        // Twenty letters fill a line even in a narrow field.
        let lines = (1 + keys / 20 + enters) as f32;
        // A field beside this one looks the same as fast typing.
        if (now.y - old.y).abs() > lines * height * 1.75 {
            return Err(Outcome::Stale);
        }
        self.caret = Some(now);
        self.since = (0, 0);
        Ok(true)
    }
}

/// The app id or the program decides. A title can say anything.
pub(super) fn terminal(core: &WorkspaceCore, p: &Picture, w: &WindowInfo) -> bool {
    terminal_app(&w.app)
        || core
            .live
            .sites
            .runs_terminal(&look::key(&p.place, w.window))
}

/// A terminal by whole parts of its app id, so that an app that only has
/// "terminal" or "foot" somewhere in its name is none.
pub(super) fn terminal_id(app: &str) -> bool {
    const NAMES: &str = "terminal console cosmicterm warp sakura termite terminology xterm \
        alacritty konsole wezterm kitty ghostty tilix terminator foot footclient urxvt rxvt \
        blackbox kgx ptyxis guake yakuake contour";
    let app = app.to_ascii_lowercase();
    let mut parts = app.split(|c: char| !c.is_alphanumeric());
    parts.any(|p| NAMES.split_whitespace().any(|n| n == p))
        || matches!(app.as_str(), "st" | "rio" | "cosmic-term")
}

/// A terminal by the name of its process or program, for a window whose app
/// id was changed (`--class`, `--app-id`) or is not on the list.
pub(super) fn terminal_process(name: &str) -> bool {
    const NAMES: &str = "st st-256color qterminal lxterminal cool-retro-term tabby hyper mlterm \
        zutty tilda ddterm waveterm xfce4-terminal mate-terminal gnome-terminal-server";
    let name = name.trim().to_ascii_lowercase();
    terminal_id(&name) || NAMES.split_whitespace().any(|n| n == name)
}

pub(super) fn terminal_app(app: &str) -> bool {
    let app = app.to_ascii_lowercase();
    [
        "terminal",
        "org.gnome.console",
        "cosmicterm",
        "dev.warp.warp",
        "sakura",
        "termite",
        "terminology",
        "xterm",
        "alacritty",
        "konsole",
        "wezterm",
        "kitty",
        "ghostty",
        "tilix",
        "terminator",
        "foot",
        "urxvt",
        "blackbox",
        "kgx",
        "ptyxis",
        "guake",
        "yakuake",
        "rxvt",
        "contour",
    ]
    .iter()
    .any(|name| app.contains(name))
        || matches!(app.as_str(), "st" | "rio" | "warp" | "cosmic-term")
        || crate::appsearch::all_entries().iter().any(|(id, entry)| {
            entry.search.terminal_emulator
                && (app == *id
                    || app.eq_ignore_ascii_case(&entry.name_c)
                    || app.eq_ignore_ascii_case(&crate::appmatch::exec_name(&entry.exec)))
        })
}

// A terminal menu can paste with a left click. Resolve its parent window
// with the same hit test as the input path, even without keyboard focus.
fn terminal_target(core: &WorkspaceCore, p: &Picture, at: Option<Point>) -> bool {
    if matches!(p.place, Place::Hidden { .. }) {
        return p
            .windows
            .iter()
            .find(|w| {
                at.map_or(w.focused, |pt| {
                    let a = w.area;
                    pt.x >= a.x && pt.x < a.x + a.w && pt.y >= a.y && pt.y < a.y + a.h
                })
            })
            .is_some_and(|w| terminal(core, p, w));
    }
    let global = match at {
        Some(pt) => p.global(pt).ok(),
        None => core
            .seat
            .get_pointer()
            .map(|pointer| pointer.current_location()),
    };
    global
        .and_then(|pos| hit_at(core, p, pos).ok())
        .is_some_and(|hit| {
            p.windows
                .iter()
                .any(|w| w.window == u64::from(hit.id) && terminal(core, p, w))
        })
}

fn desktop_question(tool: &Tool) -> String {
    use voice_protocol::{Direction, Volume, WindowAction};
    match tool {
        Tool::SwitchWorkspace { number } => format!("Switch to workspace {number}?"),
        Tool::MoveFocused { number } => format!("Move the focused window to workspace {number}?"),
        Tool::SetLayout { mode } => {
            format!("Use the {} layout?", format!("{mode:?}").to_lowercase())
        }
        Tool::OpenApp { name } => format!("Open {name}?"),
        Tool::FocusWindow { name } => format!("Focus {name}?"),
        Tool::FocusedWindow { action } => match action {
            WindowAction::Close => "Close the focused window?",
            WindowAction::Minimize => "Minimize the focused window?",
            WindowAction::Maximize => "Maximize the focused window?",
            WindowAction::Unmaximize => "Restore the focused window?",
            WindowAction::Fullscreen => "Show the focused window full screen?",
            WindowAction::ExitFullscreen => "Leave full screen?",
            WindowAction::LeftHalf => "Move the focused window to the left half of the screen?",
            WindowAction::RightHalf => "Move the focused window to the right half of the screen?",
        }
        .into(),
        Tool::StepWorkspace {
            direction: Direction::Next,
        } => "Switch to the next workspace?".into(),
        Tool::StepWorkspace { .. } => "Switch to the previous workspace?".into(),
        Tool::DarkMode { enabled: true } => "Turn on dark mode?".into(),
        Tool::DarkMode { .. } => "Turn off dark mode?".into(),
        Tool::Volume { action } => match action {
            Volume::Up => "Raise the volume?",
            Volume::Down => "Lower the volume?",
            Volume::Mute => "Mute the sound?",
            Volume::Unmute => "Turn the sound back on?",
        }
        .into(),
        Tool::Screenshot {} => "Take a screenshot?".into(),
        Tool::NewWindow { name } => format!("Open a new {name} window?"),
        Tool::OpenWebsite { address } => format!("Open {address} in your browser?"),
        Tool::WebSearch { query } => format!("Search the web for {query}?"),
        Tool::OpenSettingsPage { name } => format!("Open the {name} page in Settings?"),
        Tool::NightLight { enabled } => {
            format!("Turn {} night light?", if *enabled { "on" } else { "off" })
        }
        Tool::DoNotDisturb { enabled } => {
            format!(
                "Turn {} do not disturb?",
                if *enabled { "on" } else { "off" }
            )
        }
        Tool::VolumeLevel { percent } => format!("Set the volume to {percent} percent?"),
        Tool::Brightness { percent } => format!("Set the brightness to {percent} percent?"),
        Tool::StepBrightness { up } => {
            format!(
                "Make the screen {}?",
                if *up { "brighter" } else { "dimmer" }
            )
        }
        Tool::Media { action } => match action {
            voice_protocol::Media::Play => "Play media?",
            voice_protocol::Media::Pause => "Pause media?",
            voice_protocol::Media::Next => "Skip to the next track?",
            voice_protocol::Media::Previous => "Go back to the previous track?",
        }
        .into(),
        Tool::MoveToScreen { .. } => "Move the focused window to another screen?".into(),
        Tool::LockScreen {} => "Lock the screen?".into(),
        Tool::EndSession { action } => match action {
            voice_protocol::Session::ShutDown => "Shut down the computer?",
            voice_protocol::Session::Restart => "Restart the computer?",
            voice_protocol::Session::LogOut => "Log out?",
        }
        .into(),
        Tool::WorkspaceInfo {} => "Check the current workspace?".into(),
        Tool::Help {} | Tool::Unavailable {} | Tool::Reply { .. } => {
            "Allow a reply from Voice?".into()
        }
    }
}

/// The question for a terminal, for a desktop control, and with `strict` for
/// every step that no control in an app explains.
pub(super) fn confirmation(
    core: &WorkspaceCore,
    picture: &Picture,
    step: &Step,
    strict: bool,
) -> Option<String> {
    let terminal = matches!(
        step,
        Step::Type { .. } | Step::Press { .. } | Step::Hold { .. }
    ) && picture
        .windows
        .iter()
        .any(|w| w.focused && terminal(core, picture, w));
    match step {
        Step::Click { at, button } if terminal_target(core, picture, Some(*at)) => {
            Some(match button {
                Button::Middle => "Paste the selection into the terminal?".into(),
                Button::Right => "Right-click in the terminal?".into(),
                Button::Double => "Double-click in the terminal?".into(),
                Button::Left => "Click in the terminal? This can paste text.".into(),
            })
        }
        Step::Hold { keys, buttons, ms, .. }
            if !buttons.is_empty() && (terminal || terminal_target(core, picture, None)) => {
            Some(format!(
                "Hold these buttons in the terminal for {ms} ms? This can paste text.\n{buttons:?} {}",
                keys.join(" + ")
            ))
        }
        Step::Drag { from, to } if terminal_target(core, picture, Some(*from))
            || terminal_target(core, picture, Some(*to)) => {
            Some("Drag in or out of the terminal? This can paste text.".into())
        }
        Step::Type { text, .. } if terminal => Some(format!("Type this in the terminal?\n\n{text:?}")),
        Step::Press { key } if terminal => Some(format!("Press {key} in the terminal?")),
        Step::Hold { keys, ms, .. } if terminal && !keys.is_empty() => Some(format!(
            "Hold {} in the terminal for {ms} ms?",
            keys.join(" + ")
        )),
        Step::Desktop { tool } if strict || !core.live_authorized_tool(tool) => {
            Some(desktop_question(tool))
        }
        _ if !strict => None,
        Step::OpenLink { url } => Some(format!("Open this link?\n{url}")),
        Step::OpenApp { name } => Some(format!("Open {name}?")),
        _ => None,
    }
}

fn button(b: Button) -> u32 {
    match b {
        Button::Left | Button::Double => 0x110,
        Button::Right => 0x111,
        Button::Middle => 0x112,
    }
}

fn code(core: &mut WorkspaceCore, key: u32, state: KeyState) {
    if let Some(kbd) = core.seat.get_keyboard() {
        let serial = SERIAL_COUNTER.next_serial();
        let focus = kbd.current_focus();
        kbd.input::<(), _>(
            core,
            Keycode::new(key),
            state,
            serial,
            core.start_time.elapsed().as_millis() as u32,
            |_, _, _| FilterResult::Forward,
        );
        core.recent_inputs.begin_event(state == KeyState::Pressed);
        core.note_input_delivered(serial, focus);
        core.recent_inputs.end_event();
    }
}

#[cfg(test)]
pub(super) fn tests_key(core: &mut WorkspaceCore, key: u32) {
    code(core, key, KeyState::Pressed);
    code(core, key, KeyState::Released);
}

fn press(core: &mut WorkspaceCore, button: u32, state: ButtonState) {
    if let Some(pointer) = core.seat.get_pointer() {
        let serial = SERIAL_COUNTER.next_serial();
        let grab = WorkspaceCore::button_grab(&pointer);
        pointer.button(
            core,
            &ButtonEvent {
                button,
                state,
                serial,
                time: core.start_time.elapsed().as_millis() as u32,
            },
        );
        pointer.frame(core);
        core.recent_inputs
            .begin_event(state == ButtonState::Pressed);
        core.note_button_delivered(serial, grab, pointer.current_focus());
        core.recent_inputs.end_event();
    }
}

// Allow only Smithay's live menu grab, and only inside the window
// that opened it. Compositor and drag grabs still own the seat.
pub(super) fn menu_root(core: &WorkspaceCore) -> Option<WlSurface> {
    let grab = core.popup_grab.as_ref().filter(|g| !g.has_ended())?;
    let k = core.seat.get_keyboard()?;
    let p = core.seat.get_pointer()?;
    if k.current_focus() != grab.current_grab()
        || !k
            .with_grab(|_, g| g.is::<smithay::desktop::PopupKeyboardGrab<WorkspaceCore>>())
            .unwrap_or(false)
        || !p
            .with_grab(|_, g| g.is::<smithay::desktop::PopupPointerGrab<WorkspaceCore>>())
            .unwrap_or(false)
    {
        return None;
    }
    grab.keyboard_grab_start_data().focus.clone()
}

fn keyboard(core: &mut WorkspaceCore, action: Gesture) -> Checked<Vec<Chord>> {
    let kbd = core.seat.get_keyboard().ok_or(Outcome::Failed)?;
    if kbd.modifier_state().caps_lock {
        return Err(Outcome::Paused);
    }
    kbd.with_xkb_state(core, |ctx| {
        let xkb = ctx.xkb().lock().map_err(|_| Outcome::Failed)?;
        // SAFETY: all temporary states die before the xkb lock is released.
        keys::keys(unsafe { xkb.keymap() }, xkb.active_layout().0, &action)
            .map_err(|_| Outcome::NotAllowed)
    })
}

fn focus(core: &WorkspaceCore, p: &Picture) -> Checked<WlSurface> {
    let keyboard = core.seat.get_keyboard().ok_or(Outcome::Failed)?;
    let target = p
        .windows
        .iter()
        .find(|w| w.focused)
        .ok_or(Outcome::NotAllowed)?;
    let (win, _) = core
        .window_by_id(target.window.try_into().map_err(|_| Outcome::Stale)?)
        .ok_or(Outcome::Stale)?;
    let root = win.toplevel().ok_or(Outcome::Stale)?.wl_surface();
    if menu_root(core).as_ref() == Some(root) {
        return keyboard.current_focus().ok_or(Outcome::Stale);
    }
    if keyboard.is_grabbed() || keyboard.current_focus().as_ref() != Some(root) {
        return Err(Outcome::Stale);
    }
    Ok(root.clone())
}

fn type_chunk(core: &mut WorkspaceCore, t: &mut Typing) -> Checked<bool> {
    let now = t.picture.now(core).ok_or(Outcome::Stale)?;
    focus(core, &t.picture)?;
    if !t.follows(now.caret)? {
        t.next = Instant::now() + Duration::from_millis(10);
        return Ok(false);
    }
    for chord in t.chords.by_ref().take(16) {
        t.since.0 += 1;
        t.since.1 += usize::from(chord.key == ENTER);
        for (flag, k) in MODIFIERS {
            if chord.modifiers & flag != 0 {
                code(core, k, KeyState::Pressed);
            }
        }
        code(core, chord.key, KeyState::Pressed);
        code(core, chord.key, KeyState::Released);
        for (flag, k) in MODIFIERS.into_iter().rev() {
            if chord.modifiers & flag != 0 {
                code(core, k, KeyState::Released);
            }
        }
    }
    t.next = Instant::now() + Duration::from_millis(3);
    Ok(t.chords.len() == 0)
}

struct Hit {
    at: Position,
    target: (WlSurface, Position),
    win: Window,
    id: u32,
}

fn hit(core: &WorkspaceCore, p: &Picture, point: Point) -> Checked<Hit> {
    hit_at(core, p, p.global(point)?)
}

/// The window that a click at this place would go to, and whether it would
/// land in a menu or another popup of it. No picture shows those.
pub(super) fn lands(core: &WorkspaceCore, p: &Picture, at: Point) -> Option<(u64, bool)> {
    let hit = hit(core, p, at).ok()?;
    let origin = core.space.element_location(&hit.win)? - hit.win.geometry().loc;
    let below = hit.win.surface_under(
        hit.at - origin.to_f64(),
        WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
    );
    let popup = below.is_none_or(|(surface, _)| surface != hit.target.0);
    Some((hit.id.into(), popup))
}

fn hit_at(core: &WorkspaceCore, p: &Picture, at: Position) -> Checked<Hit> {
    let target = core.pointer_target(at).ok_or(Outcome::Stale)?;
    let on = core.output_name_at(at);
    for win in core.space.elements().rev() {
        let Some(bounds) = core.space.element_bbox(win) else {
            continue;
        };
        if !bounds.to_f64().contains(at) || !core.shown_on(win, &on) {
            continue;
        }
        let id = crate::layout::window_state(win).ok_or(Outcome::Stale)?.id;
        if !p.windows.iter().any(|w| w.window == id) {
            return Err(Outcome::Stale);
        }
        let origin = core.space.element_location(win).ok_or(Outcome::Stale)? - win.geometry().loc;
        let actual = win
            .surface_under(at - origin.to_f64(), WindowSurfaceType::ALL)
            .ok_or(Outcome::Stale)?;
        if actual.0 != target.0 {
            return Err(Outcome::Stale);
        }
        return Ok(Hit {
            at,
            target,
            win: win.clone(),
            id: id.try_into().map_err(|_| Outcome::Stale)?,
        });
    }
    Err(Outcome::Stale)
}

/// The windows that Voice asks for and those it sees on a screen, and the one that a click
/// of it at this place goes to.
#[cfg(test)]
pub(crate) fn finds(core: &WorkspaceCore, output: &Output, at: Position) -> [Vec<u64>; 3] {
    let place = Place::Screen {
        output: output.name(),
    };
    let (p, _) = super::eyes::scene(core, &place, output, super::eyes::FAST_EDGE).unwrap();
    let ids = |windows: &[WindowInfo]| windows.iter().map(|w| w.window).collect();
    let hit = hit_at(core, &p, at).ok().map(|hit| hit.id.into());
    [
        ids(&super::eyes::candidates(core, &place, p.bounds)),
        ids(&p.windows),
        hit.into_iter().collect(),
    ]
}

fn pointer_step(core: &mut WorkspaceCore, p: &Picture, point: Point, step: &Step) -> Checked<()> {
    if core.constraints.active.is_some() {
        return Err(Outcome::Paused);
    }
    let pointer = core.seat.get_pointer().ok_or(Outcome::Failed)?;
    let first = hit(core, p, point)?;
    let mut path = vec![];
    if let Step::Drag { from, to } = step {
        for i in 1..=16 {
            let frac = i as f32 / 16.;
            let h = hit(
                core,
                p,
                Point {
                    x: from.x + (to.x - from.x) * frac,
                    y: from.y + (to.y - from.y) * frac,
                },
            )?;
            if h.win != first.win {
                return Err(Outcome::Stale);
            }
            path.push(h);
        }
    }
    let motion = |core: &mut WorkspaceCore, h: Hit| {
        pointer.motion(
            core,
            Some(h.target),
            &MotionEvent {
                location: h.at,
                serial: SERIAL_COUNTER.next_serial(),
                time: core.start_time.elapsed().as_millis() as u32,
            },
        );
        pointer.frame(core);
    };
    if let Some(root) = menu_root(core) {
        if first.win.toplevel().is_none_or(|t| t.wl_surface() != &root) {
            return Err(Outcome::Paused);
        }
    } else if matches!(step, Step::Click { .. } | Step::Drag { .. })
        && core.focused_window().as_ref() != Some(&first.win)
    {
        core.focus_window_by_id(first.id);
        if core.focused_window().as_ref() != Some(&first.win) {
            return Err(Outcome::Stale);
        }
    }
    motion(core, first);
    match step {
        Step::Click { button: b, .. } => {
            for _ in 0..if *b == Button::Double { 2 } else { 1 } {
                press(core, button(*b), ButtonState::Pressed);
                press(core, button(*b), ButtonState::Released);
            }
        }
        Step::Drag { .. } => {
            press(core, 0x110, ButtonState::Pressed);
            for h in path {
                motion(core, h);
            }
            press(core, 0x110, ButtonState::Released);
        }
        Step::Scroll { steps, .. } => {
            pointer.axis(
                core,
                AxisFrame::new(core.start_time.elapsed().as_millis() as u32)
                    .source(AxisSource::Wheel)
                    .v120(Axis::Vertical, i32::from(*steps) * 120)
                    .value(Axis::Vertical, f64::from(*steps) * 15.),
            );
            pointer.frame(core);
        }
        _ => {}
    }
    Ok(())
}

impl Session {
    pub fn release(&mut self, core: &mut WorkspaceCore) {
        if let Some(h) = self.held.take() {
            for b in h.buttons.into_iter().rev() {
                press(core, b, ButtonState::Released);
            }
            for k in h.keys.into_iter().rev() {
                code(core, k, KeyState::Released);
            }
        }
    }

    pub fn tick_hands(&mut self, core: &mut WorkspaceCore) -> Result<(), ()> {
        let now = Instant::now();
        if let Some(h) = &mut self.held {
            let pointer = core.seat.get_pointer().ok_or(())?;
            let at = pointer.current_location();
            let target = core.pointer_target(at);
            let safe = core.live_clear()
                && core.focused_window().is_some_and(|win| {
                    let (title, app) = crate::overview::window_metadata(&win);
                    !core.live.fields.sensitive(&win) && eyes::allowed(&title, &app)
                })
                && core.seat.get_keyboard().is_some_and(|k| {
                    !k.is_grabbed() && k.current_focus().as_ref() == Some(&h.surface)
                })
                && (h.buttons.is_empty() && h.look.is_none()
                    || target.as_ref().is_some_and(|t| t.0 == h.surface));
            if safe && now >= h.next {
                if let Some(look) = h.look {
                    let fraction = (now.duration_since(h.start).as_secs_f64()
                        / h.end.duration_since(h.start).as_secs_f64())
                    .min(1.);
                    let f = fraction - h.fraction;
                    let delta = (f64::from(look.x) * f, f64::from(look.y) * f).into();
                    pointer.relative_motion(
                        core,
                        target,
                        &RelativeMotionEvent {
                            delta,
                            delta_unaccel: delta,
                            utime: core.start_time.elapsed().as_micros() as u64,
                        },
                    );
                    pointer.frame(core);
                    h.fraction = fraction;
                    h.next = h.end.min(now + Duration::from_millis(8));
                }
            }
            if !safe || now >= h.end {
                self.release(core);
            }
        }
        if self.typing.as_ref().is_some_and(|t| t.next <= now) {
            let mut t = self.typing.take().ok_or(())?;
            let typed = if self.follows(core, t.task, &t.picture) {
                type_chunk(core, &mut t)
            } else {
                Err(Outcome::Stale)
            };
            match typed {
                Ok(true) => self.acted(t.id)?,
                Ok(false) => self.typing = Some(t),
                Err(e) => self.reply(t.id, e)?,
            }
        }
        if let Some(p) = &self.hidden_input {
            let result = match p.done.try_recv() {
                Ok(Ok(_)) => Outcome::Done,
                Ok(Err("StaleGeometry" | "InvalidWindow" | "Covered" | "NotFocused")) => {
                    Outcome::Stale
                }
                Ok(Err(_)) => Outcome::NotAllowed,
                Err(async_channel::TryRecvError::Empty) => return Ok(()),
                Err(_) => Outcome::Failed,
            };
            let id = p.id;
            self.hidden_input = None;
            if result == Outcome::Done {
                self.typed(id);
            }
            self.reply(id, result)?;
        }
        Ok(())
    }

    pub fn act(
        &mut self,
        core: &mut WorkspaceCore,
        id: u64,
        task: TaskId,
        frame: u64,
        step: &Step,
    ) -> Checked<()> {
        let p = self.picture(task, frame)?.clone();
        // Resolve names against this grant only. The ordinary voice tool can
        // also search other workspaces, which this task may not see.
        let resolved;
        let step = match step {
            Step::Desktop {
                tool: Tool::FocusWindow { name },
            } => {
                let mut matches = p.windows.iter().filter(|w| {
                    w.title.eq_ignore_ascii_case(name) || w.app.eq_ignore_ascii_case(name)
                });
                let window = matches.next().ok_or(Outcome::NotAllowed)?.window;
                if matches.next().is_some() {
                    return Err(Outcome::NotAllowed);
                }
                resolved = Step::Focus { window };
                &resolved
            }
            Step::Desktop {
                tool: Tool::OpenApp { name },
            } => {
                resolved = Step::OpenApp { name: name.clone() };
                &resolved
            }
            _ => step,
        };
        if let Place::Hidden { run } = &p.place {
            if matches!(
                step,
                Step::OpenApp { .. } | Step::OpenLink { .. } | Step::Desktop { .. }
            ) {
                if core.live_source(&p.place).is_none()
                    || self.grants[&task]
                        .pictures
                        .back()
                        .is_none_or(|last| last.revision != p.revision)
                {
                    return Err(Outcome::Stale);
                }
                return match step {
                    Step::Desktop {
                        tool: Tool::WorkspaceInfo {},
                    } => Ok(()),
                    _ => {
                        let alert = self.memory_alert(core)?;
                        let done = launch::hidden(core, run, step, alert)?;
                        self.hidden_input = Some(eyes::PendingInput {
                            task,
                            id,
                            done,
                            _cancel: None,
                        });
                        Ok(())
                    }
                };
            }
            let input = hidden(&p, run, step)?;
            let (done, cancel) = core
                .shared
                .agents
                .live_input(run, input)
                .map_err(|_| Outcome::Failed)?;
            self.hidden_input = Some(eyes::PendingInput {
                task,
                id,
                done,
                _cancel: Some(cancel),
            });
            return Ok(());
        }
        if core.live.settings.real != Real::Use {
            return Err(Outcome::NotAllowed);
        }
        if !p.current(core) {
            return Err(Outcome::Stale);
        }
        self.release(core);
        let kbd = core.seat.get_keyboard().ok_or(Outcome::Failed)?;
        let pointer = core.seat.get_pointer().ok_or(Outcome::Failed)?;
        if kbd
            .pressed_keys()
            .iter()
            .any(|k| !core.voice.live_key(k.raw()))
            || (kbd.is_grabbed() || pointer.is_grabbed())
                && !(matches!(
                    step,
                    Step::Click { .. }
                        | Step::Move { .. }
                        | Step::Scroll { .. }
                        | Step::Press { .. }
                ) && menu_root(core).is_some())
        {
            return Err(Outcome::Paused);
        }
        match step {
            Step::Move { to: at }
            | Step::Click { at, .. }
            | Step::Scroll { at, .. }
            | Step::Drag { from: at, .. } => {
                pointer_step(core, &p, *at, step)?;
                if matches!(step, Step::Move { .. } | Step::Click { .. }) {
                    self.point(core, &p, *at);
                }
                Ok(())
            }
            Step::Type { text, .. } | Step::Press { key: text } => {
                let action = match step {
                    // In a terminal Ctrl+A is a command of its own.
                    Step::Type { replace: true, .. }
                        if !p.windows.iter().any(|w| w.focused && terminal(core, &p, w)) =>
                    {
                        Gesture::Replace(text.clone())
                    }
                    Step::Type { .. } => Gesture::Type(text.clone()),
                    _ => Gesture::Key(text.clone()),
                };
                let mut t = Typing {
                    task,
                    id,
                    caret: p.caret,
                    since: (0, 0),
                    lost: None,
                    picture: p,
                    chords: keyboard(core, action)?.into_iter(),
                    next: Instant::now(),
                };
                if !type_chunk(core, &mut t)? {
                    self.typing = Some(t);
                }
                Ok(())
            }
            Step::Hold {
                keys,
                buttons,
                look,
                ms,
            } => {
                let surface = focus(core, &p)?;
                if (!buttons.is_empty() || look.is_some())
                    && (pointer.current_focus().as_ref() != Some(&surface)
                        || core
                            .pointer_target(pointer.current_location())
                            .is_none_or(|t| t.0 != surface))
                {
                    return Err(Outcome::Stale);
                }
                let mut down = vec![];
                for name in keys {
                    let plan = keyboard(core, Gesture::Key(name.clone()))?;
                    let c = plan.first().ok_or(Outcome::NotAllowed)?;
                    if c.modifiers != 0 || down.contains(&c.key) {
                        return Err(Outcome::NotAllowed);
                    }
                    down.push(c.key);
                }
                let mut codes = vec![];
                for b in buttons {
                    if codes.contains(&button(*b)) {
                        return Err(Outcome::NotAllowed);
                    }
                    codes.push(button(*b));
                }
                for &k in &down {
                    code(core, k, KeyState::Pressed);
                }
                for &b in &codes {
                    press(core, b, ButtonState::Pressed);
                }
                let start = Instant::now();
                let end = start + Duration::from_millis((*ms).into());
                self.held = Some(Held {
                    task,
                    surface,
                    keys: down,
                    buttons: codes,
                    start,
                    end,
                    look: *look,
                    fraction: 0.,
                    next: if look.is_some() { start } else { end },
                });
                Ok(())
            }
            Step::Focus { window } if p.windows.iter().any(|w| w.window == *window) => {
                core.focus_window_by_id((*window).try_into().map_err(|_| Outcome::Stale)?);
                Ok(())
            }
            _ if !matches!(p.place, Place::Screen { .. }) => Err(Outcome::NotAllowed),
            Step::OpenLink { url } => {
                if url.contains(char::is_whitespace) {
                    return Err(Outcome::NotAllowed);
                }
                launch::open_link(core, url)
            }
            Step::OpenApp { .. } | Step::Desktop { .. } => {
                let tool = match step {
                    Step::OpenApp { name } => {
                        let app = launch::app(name)?;
                        let launch = core.note_own_launch();
                        return crate::appsearch::launch(
                            &app,
                            core.socket_name.as_os_str(),
                            launch,
                        )
                        .then_some(())
                        .ok_or(Outcome::Failed);
                    }
                    Step::Desktop { tool } => tool.clone(),
                    _ => return Err(Outcome::NotAllowed),
                };
                if matches!(tool, Tool::FocusedWindow { .. } | Tool::MoveFocused { .. }) {
                    focus(core, &p)?;
                }
                crate::voice::tools::dispatch_snapshot(
                    core,
                    p.snapshot.as_ref().ok_or(Outcome::Stale)?,
                    tool,
                )
                .map(|_| ())
                .map_err(|_| Outcome::Failed)
            }
            _ => Err(Outcome::NotAllowed),
        }
    }
}

fn hidden(p: &Picture, run: &str, step: &Step) -> Checked<Input> {
    let point = match step {
        Step::Move { to }
        | Step::Click { at: to, .. }
        | Step::Scroll { at: to, .. }
        | Step::Drag { from: to, .. } => Some(*to),
        _ => None,
    };
    let win = p
        .windows
        .iter()
        .find(|w| {
            let a = w.area;
            match (point, step) {
                (Some(q), _) => (a.x..a.x + a.w).contains(&q.x) && (a.y..a.y + a.h).contains(&q.y),
                (_, Step::Focus { window }) => w.window == *window,
                _ => w.focused,
            }
        })
        .ok_or(Outcome::Stale)?;
    let local = |q| -> Checked<(i32, i32)> {
        let pos = p.global(q)?;
        let origin = p.global(Point {
            x: win.area.x,
            y: win.area.y,
        })?;
        Ok((
            (pos.x - origin.x).floor() as i32,
            (pos.y - origin.y).floor() as i32,
        ))
    };
    let (x, y) = point.map(local).transpose()?.unwrap_or_default();
    let action = match step {
        Step::Move { .. } => Gesture::Move { x, y },
        Step::Click { button, .. } => Gesture::Click {
            x,
            y,
            button: match button {
                Button::Left => HiddenButton::Left,
                Button::Right => HiddenButton::Right,
                Button::Middle => HiddenButton::Middle,
                Button::Double => HiddenButton::Double,
            },
        },
        Step::Scroll { steps, .. } => Gesture::Scroll {
            x,
            y,
            steps: (*steps).into(),
        },
        Step::Drag { to, .. } => {
            let (to_x, to_y) = local(*to)?;
            Gesture::Drag { x, y, to_x, to_y }
        }
        Step::Type {
            text,
            replace: true,
        } => Gesture::Replace(text.clone()),
        Step::Type { text, .. } => Gesture::Type(text.clone()),
        Step::Press { key } => Gesture::Key(key.clone()),
        Step::Focus { .. } | Step::Hold { .. } => Gesture::Live(step.clone()),
        _ => return Err(Outcome::NotAllowed),
    };
    Ok(Input {
        control_frame: if fresh::exact(p, step) {
            Some(p.geometry.as_ref().ok_or(Outcome::Stale)?.serial)
        } else {
            None
        },
        window: format!("{run}-{}", win.window),
        revision: p.revision,
        action,
        picture: false,
    })
}
