//! Force close: click a window to end its app, for one that no longer answers.
//!
//! The bar's "Force close" item (or Super+Ctrl+Escape) starts it. The pointer
//! becomes a crosshair, the window under it is marked red with the app's name,
//! and a click ends the whole app. Escape, another button or a click on
//! anything but a window cancels. [`crate::grabs::RioGrab`] holds the pointer
//! meanwhile, as for Rio's own "click a window" actions, so no app sees the
//! click. [`crate::memory::Target`] decides which processes belong to the app.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::desktop::Window;
use smithay::input::pointer::{Focus, GrabStartData};
use smithay::reexports::calloop;
use smithay::reexports::rustix::process::{pidfd_open, Pid, PidfdFlags};
use smithay::reexports::wayland_server::backend::DisconnectReason;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Scale, SERIAL_COUNTER};
use smithay::wayland::shell::xdg::ToplevelSurface;

use crate::authz::pidfd_alive;
use crate::bus::{DbusCmd, WinRecord};
use crate::memory::Target;
use crate::rio::{RioAction, RioPhase};
use crate::snap::{filled_round, fit_label, label_buffer, Slot, SnapElement};
use crate::state::TheCore;

const RED: [f32; 3] = [0.88, 0.14, 0.18];
const GREY: [f32; 3] = [0.45, 0.47, 0.50];
const PANEL: [f32; 4] = [0.09, 0.10, 0.12, 0.96];
const TITLE: [u8; 3] = [255, 255, 255];
const DETAIL: [u8; 3] = [196, 200, 207];
const BORDER: f32 = 3.0;
const WINDOW_RADIUS: f32 = 12.0;
const MAX_TEXT_W: i32 = 440;
const PAD: i32 = 18;
/// A second press of a double click on the bar item is not a choice.
const SETTLE: Duration = Duration::from_millis(250);

/// What a click on a window would do.
#[derive(Clone, Debug)]
pub struct Found {
    title: String,
    detail: String,
    allowed: bool,
}

/// The window under the pointer, as `TheCore::force_close_record` found it.
struct Picked {
    win: WinRecord,
    open: Vec<WinRecord>,
    /// How many windows of the same connection have its app id, this one included.
    same: usize,
    /// The process the window belongs to, if that still runs.
    owner: Option<OwnedFd>,
    toplevel: ToplevelSurface,
    /// The user took it out of an AI workspace.
    agent: bool,
}

impl Picked {
    /// The app behind it. Reads every process, so not for the main thread.
    fn target(&self) -> Option<Target> {
        // An AI workspace has an X server of its own, which the lookup does not ask.
        let bridge = || std::fs::read_to_string(format!("/proc/{}/comm", self.win.pid));
        if self.agent && bridge().is_ok_and(|name| name.starts_with("xwayland")) {
            return None;
        }
        Target::of(&self.win, &self.open, self.same, self.owner.as_ref()?)
    }

    /// End the app, if the window is still sure to be its.
    fn kill(&self, target: &Target) -> Option<Vec<(u32, Arc<OwnedFd>)>> {
        // An X11 app was found by its app id, which another one can have by now.
        let marked = target.x11.filter(|_| target.reason.is_empty());
        let marked = marked.map(crate::memory::Marked::new);
        let title = || crate::overview::surface_metadata(self.toplevel.wl_surface()).0;
        if marked.is_some_and(|m| !m.reaches(title)) {
            return None;
        }
        target.kill()
    }
}

#[derive(Default)]
pub(crate) struct ForceClose {
    /// Told when the mode ends: the app's name, or nothing after a cancel.
    reply: Option<async_channel::Sender<String>>,
    pub(crate) since: Option<Instant>,
    hover: Option<u32>,
    /// By window id. None while its app is being looked up.
    found: HashMap<u32, Option<Found>>,
    slots: [Slot; 2],
    /// Drawn lines: the text, its font size and the buffer scale.
    #[allow(clippy::type_complexity)]
    texts: HashMap<(String, i32, i32), (i32, MemoryRenderBuffer)>,
}

impl ForceClose {
    pub fn active(&self) -> bool {
        self.since.is_some()
    }
}

impl TheCore {
    /// `reply` is dropped unanswered if the mode cannot start now.
    pub(crate) fn force_close_start(&mut self, reply: Option<async_channel::Sender<String>>) {
        if self.locked()
            || self.modal.as_ref().is_some_and(|s| s.alive())
            || self.agent_watch.is_some()
            || self.shutdown_fade_started.is_some()
        {
            return;
        }
        // The shortcut a second time.
        if self.force_close.active() {
            self.rio_cancel();
            return;
        }
        if self.overview_showing() {
            self.set_overview(false, true);
        }
        self.rio_cancel();
        self.cancel_pointer_grab();
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        self.force_close.reply = reply;
        self.force_close.since = Some(Instant::now());
        self.rio.phase = Some(RioPhase::Pick(RioAction::ForceClose));
        let location = pointer.current_location();
        let start_data = GrabStartData {
            focus: None,
            button: 0,
            location,
        };
        pointer.set_grab(
            self,
            crate::grabs::RioGrab::new(start_data),
            SERIAL_COUNTER.next_serial(),
            Focus::Clear,
        );
        self.rio_cursor();
        self.force_close_hover(location);
        self.queue_redraw();
    }

    /// The window a click at `pos` would hit. Bars, menus and the overview are
    /// above the windows and never a target.
    fn force_close_window_at(&self, pos: Point<f64, Logical>) -> Option<u32> {
        if self.locked()
            || self.modal.as_ref().is_some_and(|s| s.alive())
            || self.overview_render_active()
            || self.chrome_surface_under(pos).is_some()
        {
            return None;
        }
        let (window, _) = self.space.element_under(pos)?;
        crate::layout::window_state(window).map(|s| s.id as u32)
    }

    pub(crate) fn force_close_hover(&mut self, pos: Point<f64, Logical>) {
        let hover = self.force_close_window_at(pos);
        if hover == self.force_close.hover {
            return;
        }
        self.force_close.hover = hover;
        self.queue_redraw();
        let Some(id) = hover else { return };
        if self.force_close.found.contains_key(&id) {
            return;
        }
        let Some(picked) = self.force_close_record(id) else {
            return;
        };
        let Some(tx) = self.dbus_cmd_tx.clone() else {
            return;
        };
        self.force_close.found.insert(id, None);
        let _ = std::thread::Builder::new()
            .name("force-close".into())
            .spawn(move || {
                let found = describe(picked.target());
                let _ = tx.send(DbusCmd::ForceCloseFound(id, found));
            });
    }

    fn force_close_record(&self, id: u32) -> Option<Picked> {
        let (window, _) = self.window_by_id(id)?;
        let open = self.shared.windows_snapshot();
        let mut win = open.iter().find(|w| w.id == id)?.clone();
        win.pid = self.client_pid_of(&window);
        win.app_id = crate::overview::window_metadata(&window).1;
        let same = self
            .force_close_windows()
            .filter(|w| {
                self.client_pid_of(w) == win.pid
                    && crate::overview::window_metadata(w).1 == win.app_id
            })
            .count();
        (win.pid != 0).then_some(Picked {
            owner: owner(&window, win.pid),
            toplevel: window.toplevel()?.clone(),
            agent: crate::agent_desk::origin(&window).is_some(),
            win,
            open,
            same,
        })
    }

    /// The windows of every workspace, minimised ones included.
    fn force_close_windows(&self) -> impl Iterator<Item = &Window> {
        let stashed = self.workspaces.iter().flat_map(|ws| &ws.stashed);
        let minimized = self.minimized.iter().map(|m| &m.window);
        let hidden = stashed.map(|(w, _)| w).chain(minimized);
        self.space.elements().chain(hidden)
    }

    pub(crate) fn force_close_found(&mut self, id: u32, found: Found) {
        if self.force_close.active() {
            self.force_close.found.insert(id, Some(found));
            self.queue_redraw();
        }
    }

    /// A press while the mode is on. True keeps it on.
    pub(crate) fn force_close_press(&mut self, left: bool, pos: Point<f64, Logical>) -> bool {
        let since = self.force_close.since;
        if left && since.is_some_and(|at| at.elapsed() < SETTLE) {
            return true;
        }
        let target = self
            .force_close_window_at(pos)
            .filter(|_| left)
            .and_then(|id| self.force_close_record(id));
        let Some((picked, tx)) = target.zip(self.dbus_cmd_tx.clone()) else {
            return false;
        };
        let reply = self.force_close.reply.take();
        let win = &picked.win;
        tracing::info!(window = win.id, pid = win.pid, app_id = %win.app_id, "force close");
        let _ = std::thread::Builder::new()
            .name("force-close".into())
            .spawn(move || {
                // Looked up again: the app may have changed since the pointer came.
                let target = picked.target();
                let sent = target.as_ref().and_then(|t| picked.kill(t));
                if let Some(reply) = reply {
                    let name = target.as_ref().filter(|_| sent.is_some());
                    let _ = reply.try_send(name.map(|t| t.name.clone()).unwrap_or_default());
                }
                let Some((target, sent)) = target.as_ref().zip(sent) else {
                    let found = describe(target.filter(|t| !t.reason.is_empty()));
                    notice(&found.title, &found.detail);
                    return;
                };
                follow(target, sent, &tx);
            });
        false
    }

    /// Take the windows of `pids` away from a process that has been killed but
    /// cannot end yet, because the kernel waits for a drive or a driver.
    pub(crate) fn force_close_drop(&mut self, pids: Vec<(u32, Arc<OwnedFd>)>) {
        let clients: Vec<_> = self
            .force_close_windows()
            .filter(|w| {
                let pid = self.client_pid_of(w);
                pids.iter().any(|(p, fd)| *p == pid && pidfd_alive(fd))
                    // The windows of an AI workspace share the connection of its screen.
                    && crate::agent_desk::origin(w).is_none()
                    // A later process can have the number of the one that connected.
                    && owner(w, pid).is_some_and(|fd| pidfd_alive(&fd))
            })
            .filter_map(|w| w.toplevel()?.wl_surface().client().map(|c| c.id()))
            .collect();
        for client in clients {
            self.display_handle
                .backend_handle()
                .kill_client(client, DisconnectReason::ConnectionClosed);
        }
    }

    /// The mode ended, however it did. Dropping `reply` is a cancel.
    pub(crate) fn force_close_end(&mut self) {
        if self.force_close.active() {
            self.force_close = ForceClose::default();
            self.queue_redraw();
        }
    }
}

/// A hold on process `pid`, which opened the connection of `window`. It never
/// changes over to a later process that gets the same number.
fn owner(window: &Window, pid: u32) -> Option<OwnedFd> {
    // The window of an agent's app comes over the connection of its screen.
    if let Some(origin) = crate::agent_desk::origin(window) {
        return origin.process.as_ref()?.try_clone().ok();
    }
    let client = window.toplevel()?.wl_surface().client()?;
    let peer = client.get_data::<crate::state::ClientState>();
    if let Some(peer) = peer.and_then(|c| c.wayland_peer.as_ref()) {
        let held = peer.pin();
        // Only Linux before 6.5 does not know who connected.
        let old = std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOPROTOOPT);
        if held.is_some() || !old {
            return held;
        }
    }
    pidfd_open(Pid::from_raw(pid.try_into().ok()?)?, PidfdFlags::empty()).ok()
}

fn describe(target: Option<Target>) -> Found {
    let Some(t) = target else {
        return Found {
            title: "This window can't be force closed".into(),
            detail: "Workspace doesn't know which app it belongs to".into(),
            allowed: false,
        };
    };
    if !t.reason.is_empty() {
        return Found {
            title: format!("{} can't be force closed", t.name),
            detail: t.reason.into(),
            allowed: false,
        };
    }
    Found {
        title: format!("Force close {}", t.name),
        detail: if t.note.is_empty() {
            "You will lose unsaved changes"
        } else {
            t.note
        }
        .into(),
        allowed: true,
    }
}

fn notice(summary: &str, body: &str) {
    if let Err(e) = crate::gpureset::notify(summary, &crate::gpureset::escape_markup(body)) {
        tracing::warn!(error = %e, "force close: no notification");
    }
}

/// See to it that the windows go even if the processes cannot yet.
fn follow(target: &Target, sent: Vec<(u32, Arc<OwnedFd>)>, tx: &calloop::channel::Sender<DbusCmd>) {
    let alive = || sent.iter().any(|(_, fd)| pidfd_alive(fd));
    std::thread::sleep(Duration::from_millis(400));
    if !alive() {
        return;
    }
    let x11 = |(pid, _): &&(u32, _)| Some(*pid) == target.x11;
    if let Some((pid, app)) = sent.iter().find(x11) {
        crate::memory::disconnect_x11(*pid, app);
    }
    let _ = tx.send(DbusCmd::ForceCloseDrop(sent.clone()));
    std::thread::sleep(Duration::from_secs(5));
    if alive() {
        tracing::warn!(app = %target.name, "force close: still waiting for the kernel");
        notice(
            &format!("{} has not ended yet", target.name),
            "It waits for a drive or a device that does not answer. It ends as soon as that does.",
        );
    }
}

/// The mark on the window and what a click does, front to back, in global
/// coordinates at the scale of `output`.
pub(crate) fn elements(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    output: &smithay::output::Output,
    oscale: f64,
) -> Vec<SnapElement> {
    let mut out = Vec::new();
    if !state.force_close.active() {
        return out;
    }
    let Some(geo) = state.space.output_geometry(output) else {
        return out;
    };
    let pos = state
        .seat
        .get_pointer()
        .map(|p| p.current_location())
        .unwrap_or_default();
    let window = state
        .force_close
        .hover
        .and_then(|id| state.window_by_id(id))
        .map(|(w, _)| w)
        .filter(|w| w.alive() && !state.overview_render_active());
    let rect = window
        .as_ref()
        .and_then(|w| state.space.element_geometry(w));
    let found = match state.force_close.hover.filter(|_| rect.is_some()) {
        // Nothing to say until the app's name is known, a moment later.
        Some(id) => state.force_close.found.get(&id).cloned().flatten(),
        None => Some(Found {
            title: "Click a window to force close its app".into(),
            detail: "Press Escape to cancel".into(),
            allowed: true,
        }),
    };
    if geo.to_f64().contains(pos) {
        if let Some(found) = &found {
            // In the middle of what this screen shows of the window.
            let room = rect.and_then(|r| r.intersection(geo));
            card(state, renderer, found, room, geo, oscale, &mut out);
        }
    }
    if let Some((rect, window)) = rect.zip(window).filter(|(r, _)| r.overlaps(geo)) {
        let allowed = found.as_ref().is_none_or(|f| f.allowed);
        let [r, g, b] = if allowed { RED } else { GREY };
        let square = crate::snap::full_or_max(&window);
        out.extend(
            crate::snap::bordered_round(
                &mut state.force_close.slots[0],
                renderer,
                rect,
                oscale,
                [r, g, b, 0.26],
                [r, g, b, 0.95],
                BORDER,
                if square { 0.0 } else { WINDOW_RADIUS },
            )
            .map(SnapElement::Round),
        );
    }
    out
}

/// Two centred lines on a dark panel.
fn card(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    found: &Found,
    room: Option<Rectangle<i32, Logical>>,
    screen: Rectangle<i32, Logical>,
    oscale: f64,
    out: &mut Vec<SnapElement>,
) {
    let TheCore {
        force_close,
        text_renderer,
        ..
    } = state;
    let bs = (oscale.ceil() as i32).clamp(1, 4);
    let mut line = |text: &str, font: i32, h: i32, rgb| {
        let key = (text.to_owned(), font, bs);
        force_close
            .texts
            .entry(key)
            .or_insert_with(|| {
                let text = fit_label(text, MAX_TEXT_W, font as f32);
                let w = (text_renderer.measure(&text, font as f32).ceil() as i32 + 4)
                    .clamp(1, MAX_TEXT_W);
                let font = font as f32;
                (
                    w,
                    label_buffer(text_renderer, &text, w, h, font, rgb, true, oscale),
                )
            })
            .clone()
    };
    let lines = [
        (line(&found.title, 17, 24, TITLE), 24, 0),
        (line(&found.detail, 14, 20, DETAIL), 20, 28),
    ];
    let w = lines.iter().map(|l| l.0 .0).max().unwrap_or(0) + 2 * PAD;
    let h = 48 + 2 * (PAD - 4);
    let at = room.unwrap_or(Rectangle::new(
        (screen.loc.x, screen.loc.y + 56).into(),
        (screen.size.w, h).into(),
    ));
    let x = (at.loc.x + (at.size.w - w) / 2)
        .min(screen.loc.x + screen.size.w - w)
        .max(screen.loc.x);
    let y = (at.loc.y + (at.size.h - h) / 2)
        .min(screen.loc.y + screen.size.h - h)
        .max(screen.loc.y);
    let ss = Scale::from(oscale);
    for ((lw, buffer), _, dy) in &lines {
        let loc: Point<i32, Logical> = (x + (w - lw) / 2, y + PAD - 4 + dy).into();
        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            loc.to_physical_precise_round(ss),
            buffer,
            None,
            None,
            None,
            Kind::Unspecified,
        ) {
            out.push(SnapElement::Text(e));
        }
    }
    out.extend(
        filled_round(
            &mut force_close.slots[1],
            renderer,
            Rectangle::new((x, y).into(), (w, h).into()),
            oscale,
            PANEL,
            16.0,
            1.0,
        )
        .map(SnapElement::Round),
    );
}
