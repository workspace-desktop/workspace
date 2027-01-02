//! A program that waits for its dialog takes no clicks in the window behind it. So whoever
//! chooses that window gets the dialog instead: in front, with the keyboard, and with an
//! outline that comes and goes twice.
//!
//! Which window a dialog belongs to and whether the program waits for it are kept where
//! Smithay keeps them, in the role of its toplevel. Most programs say both themselves
//! (`xdg_toplevel.set_parent`, `xdg_wm_dialog_v1`). The window of a file portal belongs to
//! another process, and many programs do not tell the portal which window asked. For those
//! workspace-portal names the process that did ([`Call`]), and [`WorkspaceCore::tie_dialog`]
//! looks for its window. Without one the dialog stays a window like any other: nothing here
//! ties it to the window of another program.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::backend::renderer::gles::GlesRenderer;
use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{IsAlive, Logical, Rectangle};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::is_valid_parent;
use smithay::wayland::shell::xdg::dialog::XdgDialogHandler;
use smithay::wayland::shell::xdg::{
    ToplevelSurface, XdgToplevelSurfaceData, XdgToplevelSurfaceRoleAttributes,
};

use crate::bus::{BusSignal, DbusCmd};
use crate::easing::EASE_IN_OUT;
use crate::layout::{window_state, WinId, RESTACK_CAP};
use crate::snap::{bordered_round, Slot, SnapElement};
use crate::state::{ClientState, WorkspaceCore};
use crate::switcher::window_has_buffer;
use crate::windows::proc_start_time;

/// How much of a title a portal tells.
const TITLE: usize = 200;
/// How long the window of a portal may take to open. A slow drive can hold it up.
const CALL_WAITS: Duration = Duration::from_secs(30);
/// Calls that wait for their window. The portal has at most 12 open.
const CALLS: usize = 16;

/// How long the outline comes and goes, and how often.
const FLASH: Duration = Duration::from_millis(600);
const PULSES: f64 = 2.0;
/// The part of a pulse in which the outline comes, and the one after which it goes.
const COMES: f64 = 0.25;
const GOES: f64 = 0.5;
/// The one outline without animations.
const CALM: Duration = Duration::from_millis(900);
/// From one flash to the next. With two pulses each that is never more than three in a
/// second, the limit for people whom flashing light makes ill (WCAG 2.3.1).
const REST: Duration = Duration::from_millis(1100);
/// A flash waits for the overview or a slide to end, but not longer than this.
const FLASH_WAITS: Duration = Duration::from_secs(2);
/// The outline and the thin line around it, which is light or dark so that one of the two
/// shows on any background.
const LINE: i32 = 4;
const EDGE: i32 = 2;

/// A process, told apart from a later one with the same number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Process {
    pub pid: u32,
    start: u64,
}

impl Process {
    pub(crate) fn of(pid: u32) -> Option<Self> {
        let start = proc_start_time(pid)?;
        Some(Self { pid, start })
    }

    fn is(&self, pid: u32) -> bool {
        self.pid == pid && Self::of(pid) == Some(*self)
    }
}

/// A portal opens a window for a program.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    /// What the portal calls it, to take it back when it is over.
    pub id: u64,
    /// The process whose window it will be.
    pub dialog: Process,
    /// What the window will be called, up to [`TITLE`] characters. Told for a process that has
    /// windows of other calls too.
    pub title: Option<String>,
    /// Whether the program waits for it.
    pub modal: bool,
    /// The process that asked. For a Flatpak app that can be its bus proxy.
    pub asker: Option<Process>,
    /// The Flatpak app that process belongs to.
    pub scope: Option<Arc<str>>,
}

/// A [`Call`] whose window has not opened yet, or waits for `classes`.
struct Waiting {
    call: Call,
    /// What the X11 windows of the program are called. The bridge has one connection for all
    /// X11 programs, so the process does not tell them apart. None while they are looked up.
    classes: Option<HashSet<String>>,
    /// The X11 windows at the time, with their class. One that opens later can be of another
    /// program with the same class.
    x11: Vec<(WinId, String)>,
    /// Its window, which opened before `classes` were known.
    opened: Option<Window>,
    /// The window that had the keyboard at the time.
    front: Option<WinId>,
    since: Instant,
}

struct Flash {
    window: Window,
    asked: Instant,
    /// When its first frame was drawn.
    started: Option<Instant>,
}

/// What a press on a window is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Press {
    /// Super and a button: the user moves or resizes the window.
    Move,
    /// A tab of a stack: the user picks the window, as in the dock.
    Tab,
    /// A click on the window itself.
    Click,
}

#[derive(Default)]
pub(crate) struct Dialogs {
    calls: Vec<Waiting>,
    flash: Option<Flash>,
    last_flash: Option<Instant>,
    /// The window that the user holds with a button, whose dialog is out of sight.
    held: Option<(WinId, bool)>,
    slots: [Slot; 2],
}

/// Nothing happens when a program changes its mind, however often: what it said last is read
/// when somebody chooses a window.
impl XdgDialogHandler for WorkspaceCore {}
smithay::delegate_xdg_dialog!(WorkspaceCore);

fn role<T>(
    surface: &WlSurface,
    f: impl FnOnce(&mut XdgToplevelSurfaceRoleAttributes) -> T,
) -> Option<T> {
    with_states(surface, |states| {
        let data = states.data_map.get::<XdgToplevelSurfaceData>()?;
        Some(f(&mut data.lock().unwrap_or_else(|e| e.into_inner())))
    })
}

/// The parent of `window` and whether the program waits for it.
fn said(window: &Window) -> Option<(ObjectId, bool)> {
    role(window.toplevel()?.wl_surface(), |role| {
        Some((role.parent.as_ref()?.id(), role.modal))
    })?
}

fn surface(window: &Window) -> Option<&WlSurface> {
    window.toplevel().map(|t| t.wl_surface())
}

fn win_id(window: &Window) -> Option<WinId> {
    window_state(window).map(|s| s.id)
}

fn client_is(window: &Window, f: impl FnOnce(&ClientState) -> bool) -> bool {
    let client = surface(window).and_then(|s| s.client());
    client.is_some_and(|c| c.get_data::<ClientState>().is_some_and(f))
}

/// Is it a window of an X11 app?
fn is_x11(window: &Window) -> bool {
    client_is(window, |client| client.x11_bridge)
}

/// The dialogs that a program waits for before it takes clicks in `window`, each one the
/// newest of the one before it. Looks at every window once. A dialog that shows nothing yet
/// does not count: nobody could find it. Of more than [`RESTACK_CAP`] only the last ones,
/// because each one is raised.
fn chain<'a>(windows: impl Iterator<Item = &'a Window>, window: &Window) -> Vec<Window> {
    let mut over: HashMap<ObjectId, (WinId, &Window)> = HashMap::new();
    for dialog in windows {
        let Some((parent, true)) = said(dialog) else {
            continue;
        };
        let Some(id) = win_id(dialog).filter(|_| dialog.alive() && window_has_buffer(dialog))
        else {
            continue;
        };
        let newest = over.entry(parent).or_insert((id, dialog));
        if newest.0 < id {
            *newest = (id, dialog);
        }
    }
    let mut found = VecDeque::new();
    let mut at = surface(window).map(|s| s.id());
    // Taking each one out ends the walk, also in a circle of parents.
    while let Some((_, dialog)) = at.take().and_then(|id| over.remove(&id)) {
        at = surface(dialog).map(|s| s.id());
        if dialog == window {
            break;
        }
        found.push_back(dialog.clone());
        if found.len() > RESTACK_CAP {
            found.pop_front();
        }
    }
    found.into()
}

impl WorkspaceCore {
    /// The windows of every workspace, minimised ones included.
    fn every_window(&self) -> impl Iterator<Item = &Window> {
        let stashed = self.workspaces.iter().flat_map(|ws| &ws.stashed);
        let minimized = self.minimized.iter().map(|m| &m.window);
        let hidden = stashed.map(|(w, _)| w).chain(minimized);
        self.space.elements().chain(hidden)
    }

    /// The window that gets the keyboard when `window` would: itself, or the dialog on the
    /// open workspace that its program waits for.
    pub(crate) fn answering(&self, window: &Window) -> Window {
        let mut chain = chain(self.space.elements(), window);
        chain.pop().unwrap_or_else(|| window.clone())
    }

    /// Is `window` the active one when it is chosen? Not while its program waits for a dialog.
    pub(crate) fn leads(&self, window: &Window) -> bool {
        self.answering(window) == *window
    }

    /// [`Self::answering`] for a surface. One that is no window on the open workspace stays.
    pub(crate) fn answering_surface(&self, chosen: WlSurface) -> WlSurface {
        let Some(window) = self.window_for_surface(&chosen) else {
            return chosen;
        };
        surface(&self.answering(&window)).cloned().unwrap_or(chosen)
    }

    /// Does window `id`, or the dialog its program waits for, have the keyboard?
    pub(crate) fn answers_for(&self, id: u32) -> bool {
        let Some(front) = self.focused_window_id() else {
            return false;
        };
        front as u32 == id
            || self
                .window_by_id(id)
                .is_some_and(|(w, _)| win_id(&self.answering(&w)) == Some(front))
    }

    /// The user chose window `id`. If its program waits for a dialog, that comes to the front
    /// together with the window, gets the keyboard and flashes. Returns whether it did.
    pub(crate) fn choose_dialog_of(&mut self, id: u32) -> bool {
        self.bring_dialog_of(id, false)
    }

    /// `choose_dialog_of`. `clicked` says that the user clicked the window itself, so the flash
    /// has a sound.
    fn bring_dialog_of(&mut self, id: u32, clicked: bool) -> bool {
        let Some((window, ws)) = self.window_by_id(id) else {
            return false;
        };
        let chain = chain(self.every_window(), &window);
        let Some(last) = chain.last().cloned() else {
            return false;
        };
        if self.locked() || self.modal.as_ref().is_some_and(|s| s.alive()) {
            return true;
        }
        // The switch to its workspace can remove an empty one, which moves the numbers.
        let Some(home) = self.workspaces.get(ws).map(|w| w.stable_id) else {
            return false;
        };
        for dialog in &chain {
            let on = win_id(dialog).and_then(|id| self.window_by_id(id as u32));
            let to = self.workspaces.iter().position(|w| w.stable_id == home);
            if let Some(((_, on), to)) = on.zip(to).filter(|((_, on), to)| on != to) {
                tracing::debug!(on, to, "a dialog comes to the workspace of its window");
                self.send_to_workspace(dialog, to);
            }
        }
        // A window that opened behind the overview must not take the keyboard back below.
        self.pending_map_focus = None;
        if self.overview_showing() {
            self.set_overview(false, true);
        }
        if let Some(to) = self.workspaces.iter().position(|w| w.stable_id == home) {
            if to != self.active_workspace {
                self.activate_workspace(to as u32);
            }
        }
        let all = || std::iter::once(&window).chain(&chain);
        let ids: Vec<u32> = all().filter_map(win_id).map(|id| id as u32).collect();
        self.unminimize(&ids);
        for window in all() {
            if self.space.elements().any(|w| w == window) {
                self.space.raise_element(window, false);
            }
        }
        if let Some(id) = win_id(&last) {
            self.focus_window_itself(id as u32);
        }
        if self.flash(&last) && clicked {
            self.sound_for_dialog();
        }
        true
    }

    /// A press on `window` in the open workspace: raise it and give it the keyboard, or the
    /// dialog that its program waits for. The press itself still goes to `window`, so its
    /// title bar and its close button work.
    pub(crate) fn press_chooses(
        &mut self,
        window: &Window,
        serial: smithay::utils::Serial,
        press: Press,
    ) {
        self.space.raise_element(window, true);
        let chain = chain(self.every_window(), window);
        let shown = |w: &&Window| self.space.elements().any(|other| other == *w);
        let here: Vec<Window> = chain.iter().filter(shown).cloned().collect();
        for dialog in &here {
            self.space.raise_element(dialog, true);
        }
        let to = here.last().unwrap_or(window).clone();
        for w in self.space.elements() {
            w.set_activated(*w == to);
            if let Some(t) = w.toplevel() {
                t.send_pending_configure();
            }
        }
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, surface(&to).cloned(), serial);
        }
        if chain.is_empty() {
            return;
        }
        // The dialog is under a pointer that has not moved, once the button is up.
        self.needs_pointer_refresh = true;
        if here.len() < chain.len() {
            // It is minimised or on another workspace. Bringing it here moves windows and
            // ends whatever the user does with this press.
            self.dialogs.held = win_id(window).map(|id| (id, press == Press::Click));
        } else if press != Press::Move && self.flash(&to) && press == Press::Click {
            self.sound_for_dialog();
        }
    }

    /// The notification daemon plays it: it knows Do not disturb and whether sounds are off.
    fn sound_for_dialog(&self) {
        if let Some(tx) = &self.bus_signal_tx {
            // Without the bus thread there is no daemon to hear it either.
            let _ = tx.send(BusSignal::DialogWaits);
        }
    }

    /// The user let go of the window that they pressed. If its dialog was out of sight, it comes
    /// now, unless they went to another window meanwhile.
    pub(crate) fn dialog_after_press(&mut self) {
        if self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            return;
        }
        let Some((id, clicked)) = self.dialogs.held.take() else {
            return;
        };
        if self.answers_for(id as u32) {
            self.bring_dialog_of(id as u32, clicked);
        }
    }

    /// A portal is about to open a window for a program.
    pub(crate) fn dialog_called(&mut self, call: Call) {
        let now = Instant::now();
        self.dialogs.calls.retain(|w| {
            now.saturating_duration_since(w.since) < CALL_WAITS && w.call.id != call.id
        });
        if self.dialogs.calls.len() >= CALLS {
            return;
        }
        // A program with Wayland windows is known by its process. For any other, ask the X
        // server which windows are its own. Never without an X11 window: that would start
        // the X server.
        let wayland = self.every_window().any(|w| self.is_of(&call, w));
        let x11 = !wayland && self.every_window().any(is_x11);
        let looks = call.asker.filter(|_| x11).is_some_and(|asker| {
            let Some(tx) = self.dbus_cmd_tx.clone() else {
                return false;
            };
            let (id, scope) = (call.id, call.scope.clone());
            let look = std::thread::Builder::new().name("dialog-x11".into());
            look.spawn(move || {
                let classes = crate::memory::x11_classes(|pid| {
                    asker.is(pid)
                        || scope.is_some() && crate::authz::process_flatpak_scope(pid) == scope
                });
                let _ = tx.send(DbusCmd::DialogClasses(id, classes));
            })
            .is_ok()
        });
        self.await_dialog(call, looks);
    }

    /// Remember `call` until its window opens. `looks`: its X11 windows are looked up.
    pub(crate) fn await_dialog(&mut self, call: Call, looks: bool) {
        let named = |w: &Window| Some((win_id(w)?, crate::layout::app_id_of(w)?));
        let x11 = self.every_window().filter(|w| looks && is_x11(w));
        let x11 = x11.filter_map(named).collect();
        self.dialogs.calls.push(Waiting {
            call,
            classes: (!looks).then(HashSet::new),
            x11,
            opened: None,
            front: self.focused_window_id(),
            since: Instant::now(),
        });
    }

    /// The portal has its answer, so no window of call `id` opens any more.
    pub(crate) fn dialog_gone(&mut self, id: u64) {
        self.dialogs.calls.retain(|w| w.call.id != id);
    }

    /// What the X11 windows of the program behind call `id` are called. Its dialog can be open
    /// already.
    pub(crate) fn dialog_classes(&mut self, id: u64, classes: HashSet<String>) {
        let looked = |w: &Waiting| w.call.id == id && w.classes.is_none();
        let Some(at) = self.dialogs.calls.iter().position(looked) else {
            return;
        };
        let waiting = &mut self.dialogs.calls[at];
        waiting.classes = Some(classes);
        let Some(window) = waiting.opened.take() else {
            return;
        };
        let waiting = self.dialogs.calls.remove(at);
        let Some(toplevel) = window.toplevel().filter(|t| t.alive()).cloned() else {
            return;
        };
        let modal = waiting.call.modal;
        if toplevel.parent().is_none() {
            let Some(parent) = self.window_that_asked(&waiting, &window) else {
                return;
            };
            self.belongs_to(&window, Some(parent), modal);
            // The move would end what the user drags.
            if !self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
                self.join_parent_screen(&window);
            }
            self.maybe_autofloat(toplevel.wl_surface());
        } else {
            self.belongs_to(&window, None, modal);
        }
        self.note_windows_change(crate::windows::WindowsChange::Metadata);
        self.dialog_joins_parent(&window);
    }

    /// Is `window` a Wayland window of the program that made `call`?
    fn is_of(&self, call: &Call, window: &Window) -> bool {
        let pid = self.client_pid_of(window);
        if call.asker.is_some_and(|asker| asker.is(pid)) {
            return true;
        }
        let scope = call.scope.as_ref();
        // The windows of an AI workspace share the connection of its screen.
        scope.is_some()
            && crate::agent_desk::origin(window).is_none()
            && client_is(window, |client| client.flatpak_scope.as_ref() == scope)
    }

    fn asked(&self, waiting: &Waiting, window: &Window) -> bool {
        self.is_of(&waiting.call, window)
            || waiting.classes.as_ref().is_some_and(|classes| {
                let was = waiting
                    .x11
                    .iter()
                    .find(|(id, _)| win_id(window) == Some(*id));
                was.is_some_and(|(_, class)| {
                    classes.contains(class)
                        && crate::layout::app_id_of(window).as_ref() == Some(class)
                })
            })
    }

    /// `window` is about to show its first picture. If a portal opened it, it gets the window
    /// of the program that asked as its parent, unless it has one, and the mark that the
    /// program waits for it. Before the layout looks at it, so that it floats and is placed
    /// like any other dialog.
    ///
    /// One process can open windows for several programs. If more than one call fits and they
    /// do not say the same, nobody knows whose window this is, and it stays one like any other.
    /// If they know no window at all, they stay: which of them is done is not known.
    pub(crate) fn tie_dialog(&mut self, window: &Window) {
        let Some(toplevel) = window.toplevel().cloned() else {
            return;
        };
        let own = toplevel.wl_surface();
        let parent = toplevel.parent();
        // A dialog of the portal's own dialog.
        if parent
            .as_ref()
            .is_some_and(|p| p.id().same_client_as(&own.id()))
        {
            return;
        }
        let now = Instant::now();
        let pid = self.client_pid_of(window);
        let title = role(own, |role| {
            let title = role.title.as_deref().unwrap_or_default();
            title.chars().take(TITLE).collect::<String>()
        });
        let calls = &self.dialogs.calls;
        let mut fits: Vec<usize> = (0..calls.len())
            .filter(|at| {
                let Waiting { call, since, .. } = &calls[*at];
                calls[*at].opened.is_none()
                    && now.saturating_duration_since(*since) < CALL_WAITS
                    && (call.title.is_none() || call.title == title)
                    && call.dialog.is(pid)
            })
            .collect();
        if let Some(parent) = &parent {
            // The program named its window, so only the calls of that program count. A window
            // can be of another process than the call, then the title has to do.
            let named = self.every_window().find(|w| surface(w) == Some(parent));
            let of_app = |at: &usize| named.is_some_and(|w| self.asked(&calls[*at], w));
            if fits.iter().any(of_app) {
                fits.retain(of_app);
            }
        }
        let Some(&first) = fits.first() else {
            return;
        };
        let modal = calls[first].call.modal;
        let mut same = fits.iter().all(|at| calls[*at].call.modal == modal);
        let mut found = None;
        if parent.is_none() {
            if fits.len() == 1 && calls[first].classes.is_none() {
                self.dialogs.calls[first].opened = Some(window.clone());
                return;
            }
            let whose = |at: &usize| self.window_that_asked(&calls[*at], window);
            found = whose(&first);
            same &= fits
                .iter()
                .all(|at| calls[*at].classes.is_some() && whose(at) == found);
        }
        if !same {
            tracing::debug!("a portal's dialog could be for more than one program");
            for at in fits.into_iter().rev() {
                self.dialogs.calls.remove(at);
            }
            return;
        }
        if fits.len() > 1 && parent.is_none() && found.is_none() {
            return;
        }
        self.dialogs.calls.remove(first);
        if parent.is_some() {
            self.belongs_to(window, None, modal);
        } else if found.is_some() {
            self.belongs_to(window, found, modal);
            self.join_parent_screen(window);
        }
    }

    /// The window that `dialog` is for: the one that had the keyboard when the program asked,
    /// else the one of its windows that was used last.
    fn window_that_asked(&self, waiting: &Waiting, dialog: &Window) -> Option<WlSurface> {
        let own = surface(dialog)?;
        let of_app: Vec<&Window> = self
            .every_window()
            // One without a picture has nothing to show that waits.
            .filter(|w| *w != dialog && w.alive() && window_has_buffer(w))
            .filter(|w| self.asked(waiting, w))
            .collect();
        let find = |id: WinId| of_app.iter().find(|w| win_id(w) == Some(id));
        waiting
            .front
            .and_then(find)
            .or_else(|| self.mru_windows.iter().copied().find_map(find))
            .or_else(|| of_app.last())
            .and_then(|w| surface(w).cloned())
            .filter(|parent| is_valid_parent(own, parent))
    }

    /// Give `dialog` this `parent`, or leave it the one it has.
    fn belongs_to(&self, dialog: &Window, parent: Option<WlSurface>, modal: bool) {
        let Some(own) = surface(dialog) else {
            return;
        };
        role(own, |role| {
            role.parent = parent.or(role.parent.take());
            role.modal |= modal;
        });
    }

    /// `window` has shown its first picture. If its program waits for it, it belongs on the
    /// workspace of its parent, also when the user has gone to another one since. That
    /// does not take them back there.
    pub(crate) fn dialog_joins_parent(&mut self, window: &Window) {
        let Some((parent, true)) = said(window) else {
            return;
        };
        // The move would end what the user drags. A click on the parent still gets it.
        if self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            return;
        }
        let find = |w: &&Window| surface(w).is_some_and(|s| s.id() == parent);
        let place = |core: &Self, w: &Window| core.window_by_id(win_id(w)? as u32).map(|f| f.1);
        let on = place(self, window);
        let to = self
            .every_window()
            .find(find)
            .and_then(|parent| place(self, parent));
        let Some((on, to)) = on.zip(to).filter(|(on, to)| on != to) else {
            return;
        };
        tracing::debug!(on, to, "new dialog: moved to the workspace of its parent");
        self.send_to_workspace(window, to);
        self.comes_first(window);
    }

    /// The window of `gone` closes. Its dialogs belong to the window it was a dialog of, as
    /// xdg-shell wants it, or to none.
    pub(crate) fn dialogs_lose_parent(&mut self, gone: &ToplevelSurface) {
        let own = gone.wl_surface();
        let above = gone.parent().filter(|p| p.alive());
        for window in self.every_window() {
            let Some(child) = surface(window).filter(|s| *s != own) else {
                continue;
            };
            role(child, |role| {
                if role.parent.as_ref() == Some(own) {
                    role.parent = above.clone().filter(|p| p != child);
                }
            });
        }
        let flashes = |f: &mut Flash| surface(&f.window) == Some(own);
        if self.dialogs.flash.take_if(flashes).is_some() {
            self.queue_redraw();
        }
    }

    /// Outline `window` so that the eye finds it. Returns whether a new flash began.
    pub(crate) fn flash(&mut self, window: &Window) -> bool {
        let now = Instant::now();
        let recent = |at: Instant| now.saturating_duration_since(at) < REST;
        if self.dialogs.flash.is_some() || self.dialogs.last_flash.is_some_and(recent) {
            return false;
        }
        self.dialogs.flash = Some(Flash {
            window: window.clone(),
            asked: now,
            started: None,
        });
        self.queue_redraw();
        true
    }

    /// Whether another frame has to follow for the flash.
    pub(crate) fn flash_running(&mut self) -> bool {
        self.flash_running_at(Instant::now())
    }

    /// A flash ends by its time alone: the window can go out of sight while it runs, and one
    /// that waits for the overview to close draws nothing.
    pub(crate) fn flash_running_at(&mut self, now: Instant) -> bool {
        let Some(flash) = &self.dialogs.flash else {
            return false;
        };
        if !self.flash_over(flash, now) {
            return true;
        }
        // The last frame can show the outline, so one more draws without it.
        let drawn = flash.started.is_some();
        self.dialogs.flash = None;
        drawn
    }

    fn flash_over(&self, flash: &Flash, now: Instant) -> bool {
        let ran = |since| now.saturating_duration_since(since);
        match flash.started {
            Some(started) if self.window_animations() => ran(started) >= FLASH,
            Some(started) => ran(started) >= CALM,
            None => ran(flash.asked) > FLASH_WAITS,
        }
    }
}

/// How strong the outline is `t` of the way through a flash.
fn strength(t: f64) -> f64 {
    let pulse = (t.clamp(0.0, 1.0) * PULSES).fract();
    if pulse < COMES {
        EASE_IN_OUT.sample(pulse / COMES)
    } else {
        1.0 - EASE_IN_OUT.sample((pulse - GOES).max(0.0) / (1.0 - GOES))
    }
}

/// `rect` with `by` more on each side, but not over an edge of `screen` that it touches: an
/// outline around a window that fills the screen would lie outside of it.
fn around(
    rect: Rectangle<i32, Logical>,
    screen: Rectangle<i32, Logical>,
    by: i32,
    room: i32,
) -> Rectangle<i32, Logical> {
    let low = |at: i32, edge: i32| {
        if (at - edge).abs() < room {
            edge + (room - by)
        } else {
            at - by
        }
    };
    let high = |at: i32, edge: i32| {
        if (at - edge).abs() < room {
            edge - (room - by)
        } else {
            at + by
        }
    };
    let (a, b) = (rect.loc, rect.loc + rect.size);
    let (c, d) = (screen.loc, screen.loc + screen.size);
    let a = (low(a.x, c.x), low(a.y, c.y));
    let b = (high(b.x, d.x), high(b.y, d.y));
    Rectangle::new(a.into(), (b.0 - a.0, b.1 - a.1).into())
}

/// The outline of the flash, front to back, in global coordinates at the scale of `output`.
pub(crate) fn elements(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    oscale: f64,
) -> Vec<SnapElement> {
    elements_at(state, renderer, output, oscale, Instant::now())
}

pub(crate) fn elements_at(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    oscale: f64,
    now: Instant,
) -> Vec<SnapElement> {
    let Some(flash) = &state.dialogs.flash else {
        return Vec::new();
    };
    let window = flash.window.clone();
    if !window.alive() || state.flash_over(flash, now) {
        state.dialogs.flash = None;
        return Vec::new();
    }
    let shown = state.shown_rect(&window, output);
    let Some((rect, screen)) = shown.zip(state.space.output_geometry(output)) else {
        return Vec::new();
    };
    let started = flash.started.unwrap_or(now);
    if let Some(flash) = &mut state.dialogs.flash {
        flash.started = Some(started);
    }
    state.dialogs.last_flash = Some(started);
    let alpha = if state.window_animations() {
        let ran = now.saturating_duration_since(started);
        strength(ran.as_secs_f64() / FLASH.as_secs_f64()) as f32
    } else {
        1.0
    };
    let accent = crate::accent::rgb();
    let line = if crate::accent::wants_dark_text(accent) {
        [0.0, 0.0, 0.0, 0.75 * alpha]
    } else {
        [1.0, 1.0, 1.0, 0.85 * alpha]
    };
    let [r, g, b] = accent;
    let round = crate::scene::window_radius(&window, 1.0);
    let radius = |by: i32| if round > 0.0 { round + by as f32 } else { 0.0 };
    let room = LINE + EDGE;
    let mut out = Vec::new();
    for (slot, by, color, width) in [(0, LINE, [r, g, b, alpha], LINE), (1, room, line, EDGE)] {
        let rect = around(rect, screen, by, room);
        let slot = &mut state.dialogs.slots[slot];
        let clear = [0.0; 4];
        let (width, radius) = (width as f32, radius(by));
        let drawn = bordered_round(slot, renderer, rect, oscale, clear, color, width, radius);
        out.extend(drawn.map(SnapElement::Round));
    }
    out
}

#[cfg(test)]
impl WorkspaceCore {
    /// The window that flashes. The flash ends, as if it had run.
    pub(crate) fn flash_ends(&mut self) -> Option<Window> {
        let flash = self.dialogs.flash.take()?;
        self.dialogs.last_flash = Some(flash.asked);
        Some(flash.window)
    }

    pub(crate) fn flash_rested(&mut self) {
        self.dialogs.last_flash = None;
    }

    pub(crate) fn dialog_calls(&self) -> usize {
        self.dialogs.calls.len()
    }

    pub(crate) fn age_dialog_calls(&mut self, by: Duration) {
        for waiting in &mut self.dialogs.calls {
            waiting.since -= by;
        }
    }
}

#[cfg(test)]
pub(crate) fn force_parent(window: &Window, parent: Option<WlSurface>) {
    role(window.toplevel().unwrap().wl_surface(), |role| {
        role.parent = parent
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_outline_comes_and_goes_twice() {
        let at = |t: f64| strength(t);
        assert!(at(0.0) < 0.01 && at(1.0) < 0.01);
        let mut peaks = 0;
        for i in 1..1000 {
            let [before, now] = [i - 1, i].map(|i| at(i as f64 / 1000.0));
            assert!((0.0..=1.0).contains(&now));
            peaks += usize::from(before < 0.5 && now >= 0.5);
        }
        assert_eq!(peaks, 2);
        // Never more than three in a second, however often somebody clicks.
        assert!(REST.as_secs_f64() + FLASH.as_secs_f64() / PULSES > 1.0);
    }

    #[test]
    fn the_outline_stays_on_the_screen() {
        let screen = Rectangle::new((1000, 0).into(), (800, 600).into());
        let rect = |x, y, w, h| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        let room = LINE + EDGE;
        assert_eq!(
            around(rect(1100, 100, 300, 200), screen, LINE, room),
            rect(1096, 96, 308, 208)
        );
        // A window that fills the screen has it inside, the thin line at the edge.
        assert_eq!(around(screen, screen, room, room), screen);
        assert_eq!(around(screen, screen, LINE, room), rect(1002, 2, 796, 596));
        // The left half of the screen.
        let half = around(rect(1000, 0, 400, 600), screen, room, room);
        assert_eq!(half, rect(1000, 0, 406, 600));
    }
}
