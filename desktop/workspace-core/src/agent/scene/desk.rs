//! Windows the user pulled out of the hidden screen.
//!
//! An app cannot move to another display server. So the worker opens a window of
//! its own on the desktop, draws the app into it and passes input, sizes, menus,
//! the cursor and the clipboard through. To the desktop it is a window like any
//! other, and only the desktop decides when it has the mouse or the keyboard.
use super::{
    card::{Canvas, Card},
    host::{Event, Key, Link},
    user::{Hand, User},
    Scene, TargetBuffer,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::{
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                Kind,
            },
            utils::RendererSurfaceStateUserData,
            Bind, Color32F,
        },
    },
    desktop::{
        utils::{bbox_from_surface_tree, send_frames_surface_tree, under_from_surface_tree},
        PopupKind, PopupManager, Window, WindowSurfaceType,
    },
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    reexports::{
        rustix::fs::{memfd_create, MemfdFlags},
        wayland_protocols::xdg::shell::server::xdg_toplevel::{ResizeEdge, State},
        wayland_server::{protocol::wl_surface::WlSurface, Resource},
    },
    utils::{IsAlive, Logical, Physical, Point, Rectangle, Serial, Size, Transform},
    wayland::{
        compositor::{
            send_surface_state, with_states, with_surface_tree_downward, RectangleKind,
            RegionAttributes, SurfaceAttributes, TraversalAction,
        },
        fractional_scale::with_fractional_scale,
        selection::data_device::{
            clear_data_device_selection, current_data_device_selection_userdata,
            request_data_device_client_selection, set_data_device_selection,
        },
        shell::xdg::{PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface},
    },
};
use smithay_client_toolkit::reexports::{
    client::{
        protocol::{
            wl_buffer::WlBuffer, wl_data_source::WlDataSource, wl_surface::WlSurface as Outer,
        },
        Proxy,
    },
    protocols::{
        wp::{
            fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1,
            pointer_constraints::zv1::client::zwp_locked_pointer_v1::ZwpLockedPointerV1,
            viewporter::client::wp_viewport::WpViewport,
        },
        xdg::shell::client::{
            xdg_popup::XdgPopup,
            xdg_positioner,
            xdg_surface::XdgSurface,
            xdg_toplevel::{self, XdgToplevel},
        },
    },
};
use std::{
    collections::VecDeque,
    fs::File,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const MAX_EDGE: i32 = 8192;
/// Buffers per window. The desktop holds one or two of them.
const MAX_SLOTS: usize = 4;
/// Core reads the window handle and the app's process from this app ID. The
/// real one follows at once.
pub(crate) const TAG: &str = "org.workspacedesktop.agent-window";
/// How long the run stays after the user closed the last window.
const LINGER: Duration = Duration::from_secs(3);
/// A window that opens this soon after the user did something in a pulled-out
/// window is taken as the answer to it.
const ANSWER: Duration = Duration::from_secs(10);
/// The same for a program that the app started, which may be a big one.
const START: Duration = Duration::from_secs(60);

/// One picture that the desktop can show.
struct Slot {
    buffer: WlBuffer,
    busy: Arc<AtomicBool>,
    canvas: Canvas,
    drawn: Option<u64>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

enum Role {
    Window {
        window: Window,
        handle: u64,
        top: XdgToplevel,
        size: (i32, i32),
        states: Vec<u32>,
        /// Sizes the app was told about and has not confirmed, with ours.
        asked: VecDeque<(Serial, u32)>,
        title: String,
        app: String,
        limits: (Size<i32, Logical>, Size<i32, Logical>),
    },
    Menu {
        menu: PopupSurface,
        popup: XdgPopup,
        place: Option<Rectangle<i32, Logical>>,
        token: Option<u32>,
        /// The window or menu it belongs to.
        parent: Key,
    },
}

/// A surface of the app, shown on the desktop.
struct Pane {
    key: Key,
    inner: WlSurface,
    outer: Outer,
    xdg: XdgSurface,
    viewport: WpViewport,
    fractional: Option<WpFractionalScaleV1>,
    scale: f64,
    role: Role,
    slots: Vec<Slot>,
    frame: u64,
    tracker: Option<(OutputDamageTracker, Size<i32, Physical>)>,
    /// Where our surface starts, counted from the app's.
    origin: Point<i32, Logical>,
    bounds: Size<i32, Logical>,
    geometry: Option<Rectangle<i32, Logical>>,
    regions: (Option<Vec<Rect>>, Option<Vec<Rect>>),
    configured: bool,
    ack: Option<u32>,
    /// The app has something new.
    stale: bool,
    /// Waiting until the desktop drew the last picture.
    waiting: bool,
}

type Rect = (bool, Rectangle<i32, Logical>);

impl Pane {
    fn geometry_of(surface: &WlSurface) -> Rectangle<i32, Logical> {
        let bounds = bbox_from_surface_tree(surface, (0, 0));
        with_states(surface, |states| {
            states
                .cached_state
                .get::<SurfaceCachedState>()
                .current()
                .geometry
        })
        .and_then(|g| g.intersection(bounds))
        .unwrap_or(bounds)
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        if let Some(fractional) = &self.fractional {
            fractional.destroy();
        }
        self.viewport.destroy();
        match &self.role {
            Role::Window { top, .. } => top.destroy(),
            Role::Menu { popup, .. } => popup.destroy(),
        }
        self.xdg.destroy();
        self.outer.destroy();
    }
}

struct Cursor {
    outer: Outer,
    viewport: WpViewport,
    status: CursorImageStatus,
    slots: Vec<Slot>,
}

pub(super) struct Desk {
    link: Link,
    panes: Vec<Pane>,
    next: Key,
    /// Graphics buffers work. Otherwise the pictures go through memory.
    direct: bool,
    pub focus: Option<Key>,
    pub over: Option<Key>,
    cursor: Option<Cursor>,
    lock: Option<(WlSurface, ZwpLockedPointerV1)>,
    /// The run's clipboard, offered to the desktop.
    source: Option<WlDataSource>,
}

impl Desk {
    fn pane(&mut self, key: Key) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|p| p.key == key)
    }

    fn of(&self, surface: &WlSurface) -> Option<&Pane> {
        self.panes.iter().find(|p| p.inner == *surface)
    }

    /// Where a pane's app surface is, counted from its window's.
    fn offset(&self, key: Key) -> Point<i32, Logical> {
        let mut at = Point::default();
        let mut key = key;
        for _ in 0..16 {
            let Some(pane) = self.panes.iter().find(|p| p.key == key) else {
                break;
            };
            let Role::Menu { place, parent, .. } = &pane.role else {
                break;
            };
            let own = Pane::geometry_of(&pane.inner);
            at += place.unwrap_or_default().loc - own.loc;
            if let Some(parent) = self.panes.iter().find(|p| p.key == *parent) {
                at += Pane::geometry_of(&parent.inner).loc;
            }
            key = *parent;
        }
        at
    }

    /// Removes a pane and the menus that hang on it, the newest first.
    fn remove(&mut self, key: Key) {
        while let Some(child) = self.panes.iter().rev().find_map(|p| match p.role {
            Role::Menu { parent, .. } if parent == key => Some(p.key),
            _ => None,
        }) {
            self.remove(child);
        }
        self.panes.retain(|p| p.key != key);
        if self.focus == Some(key) {
            self.focus = None;
        }
        if self.over == Some(key) {
            self.over = None;
        }
    }
}

impl User {
    /// The user did something here lately, and the agent did nothing since. A
    /// window on the desktop takes the keyboard, so an agent must not open one.
    fn asked(&self, within: Duration) -> bool {
        let recent = |t: Option<Instant>, within| t.is_some_and(|t| t.elapsed() < within);
        recent(self.last, within)
            && !recent(self.launched, ANSWER)
            && self.acted.max(self.launched) < self.last
    }
}

#[test]
fn only_the_user_opens_windows_on_the_desktop() {
    let asked = |last, acted, launched| {
        let ago = |secs| Some(Instant::now() - Duration::from_secs(secs?));
        let mut user = User::default();
        (user.last, user.acted, user.launched) = (ago(last), ago(acted), ago(launched));
        [user.asked(ANSWER), user.asked(START)]
    };
    assert_eq!(asked(None, None, None), [false, false]);
    assert_eq!(asked(Some(5), None, None), [true, true]);
    assert_eq!(asked(Some(20), None, None), [false, true]);
    assert_eq!(asked(Some(70), None, None), [false, false]);
    // The agent typed after the user, or before.
    assert_eq!(asked(Some(5), Some(2), None), [false, false]);
    assert_eq!(asked(Some(5), Some(8), None), [true, true]);
    // The agent started a program after the user did something. Its window can
    // take a while.
    assert_eq!(asked(Some(20), None, Some(15)), [false, false]);
    assert_eq!(asked(Some(5), None, Some(8)), [false, false]);
    assert_eq!(asked(Some(5), None, Some(15)), [true, true]);
}

impl Scene {
    pub(in crate::agent) fn desk_fd(&self) -> Option<BorrowedFd<'_>> {
        self.desk.as_ref().map(|d| d.link.fd())
    }

    pub(super) fn is_out(&self, surface: &WlSurface) -> bool {
        self.desk.as_ref().is_some_and(|d| d.of(surface).is_some())
    }

    pub(super) fn scale_of(&self, surface: &WlSurface) -> f64 {
        self.desk
            .as_ref()
            .and_then(|d| d.of(surface))
            .map_or(1.0, |p| p.scale)
    }

    /// Any window of this run that the user has on the desktop.
    pub(in crate::agent) fn any_out(&self) -> bool {
        self.desk.as_ref().is_some_and(|d| {
            d.panes
                .iter()
                .any(|p| matches!(p.role, Role::Window { .. }))
        })
    }

    /// The app surface that has the user's keyboard.
    pub(super) fn desk_focus(&self) -> Option<WlSurface> {
        if self.user.hand != Some(Hand::Window) {
            return None;
        }
        let desk = self.desk.as_ref()?;
        let key = desk.focus?;
        Some(desk.panes.iter().find(|p| p.key == key)?.inner.clone())
    }

    pub(super) fn pull_out(&mut self, at: Option<(f64, f64)>) {
        let Some(window) = self.window_at(at) else {
            return;
        };
        if let Err(error) = self.open_window(&window) {
            eprintln!("agent: could not move a window to the desktop: {error}");
            self.close_desk();
        }
    }

    fn connect(&mut self) -> Result<()> {
        if self.desk.is_some() {
            return Ok(());
        }
        let path = std::env::var_os("WORKSPACE_AGENT_DESKTOP")
            .map(PathBuf::from)
            .ok_or("No desktop")?;
        let mut link = Link::open(&path)?;
        let direct = match &mut self.card {
            Some(card) => card
                .prepare(&mut link)
                .inspect_err(|e| eprintln!("agent: copying pictures to the desktop: {e}"))
                .is_ok(),
            None => false,
        };
        self.desk = Some(Desk {
            link,
            panes: vec![],
            next: 1,
            direct,
            focus: None,
            over: None,
            cursor: None,
            lock: None,
            source: None,
        });
        Ok(())
    }

    fn open_window(&mut self, window: &Window) -> Result<()> {
        let Some(handle) = self
            .entries
            .iter()
            .find(|e| e.window == *window)
            .and_then(|e| e.handle)
        else {
            return Ok(());
        };
        let top = window.toplevel().ok_or("Not a window")?.clone();
        self.connect()?;
        let inner = top.wl_surface().clone();
        let client = inner.client();
        let pid = client
            .as_ref()
            .and_then(|c| c.get_credentials(&self.display).ok())
            .map_or(0, |c| c.pid);
        // Zero if the process that connected has ended: another can have its number.
        let start = client
            .and_then(|c| {
                let peer = c.get_data::<crate::agent::worker::Peer>()?.socket.pin()?;
                let start = crate::windows::proc_start_time(pid.try_into().ok()?)?;
                crate::authz::pidfd_alive(&peer).then_some(start)
            })
            .unwrap_or(0);
        for (menu, _) in PopupManager::popups_for_surface(&inner).collect::<Vec<_>>() {
            if let PopupKind::Xdg(menu) = menu {
                menu.send_popup_done();
            }
        }
        self.space.unmap_elem(window);
        if let Some(entry) = self.entries.iter_mut().find(|e| e.window == *window) {
            entry.out = true;
        }
        self.dirty = true;
        self.revision += 1;
        let Some(desk) = &mut self.desk else {
            return Ok(());
        };
        let key = desk.next;
        desk.next += 1;
        let outer = desk.link.surface(key);
        let xdg = desk.link.shell.get_xdg_surface(&outer, &desk.link.qh, key);
        let role = xdg.get_toplevel(&desk.link.qh, key);
        role.set_app_id(format!("{TAG}:{handle}:{pid}:{start}"));
        if let Some(parent) = top.parent().and_then(|p| desk.of(&p)) {
            if let Role::Window { top: parent, .. } = &parent.role {
                role.set_parent(Some(parent));
            }
        }
        let viewport = desk.link.viewporter.get_viewport(&outer, &desk.link.qh, ());
        let fractional = desk.link.fractional(&outer, key);
        desk.panes.push(Pane {
            key,
            inner,
            outer,
            xdg,
            viewport,
            fractional,
            scale: 1.0,
            role: Role::Window {
                window: window.clone(),
                handle,
                top: role,
                size: (0, 0),
                states: vec![],
                asked: VecDeque::new(),
                title: String::new(),
                app: String::new(),
                limits: Default::default(),
            },
            slots: vec![],
            frame: 0,
            tracker: None,
            origin: Point::default(),
            bounds: Size::default(),
            geometry: None,
            regions: (None, None),
            configured: false,
            ack: None,
            stale: true,
            waiting: false,
        });
        self.describe(key);
        if let Some(pane) = self.desk.as_mut().and_then(|d| d.pane(key)) {
            pane.outer.commit();
        }
        self.refresh();
        Ok(())
    }

    /// Name, app and size limits follow the app's.
    fn describe(&mut self, key: Key) {
        let Some(pane) = self.desk.as_mut().and_then(|d| d.pane(key)) else {
            return;
        };
        let Role::Window {
            window,
            top,
            title,
            app,
            limits,
            ..
        } = &mut pane.role
        else {
            return;
        };
        let (new_title, new_app) = crate::overview::window_metadata(window);
        // A Wayland message holds 4096 bytes.
        let cut = |s: String| s.chars().take(512).collect::<String>();
        let (new_title, new_app) = (cut(new_title), cut(new_app));
        if *app != new_app || app.is_empty() {
            top.set_app_id(new_app.clone());
            *app = new_app;
        }
        if *title != new_title {
            top.set_title(new_title.clone());
            *title = new_title;
        }
        let new = with_states(&pane.inner, |states| {
            let mut state = states.cached_state.get::<SurfaceCachedState>();
            let state = state.current();
            (state.min_size, state.max_size)
        });
        if *limits != new {
            *limits = new;
            let (min, max) = new;
            top.set_min_size(min.w.max(0), min.h.max(0));
            top.set_max_size(max.w.max(0), max.h.max(0));
        }
    }

    pub(super) fn renamed(&mut self, top: &ToplevelSurface) {
        let key = self
            .desk
            .as_ref()
            .and_then(|d| d.of(top.wl_surface()))
            .map(|p| p.key);
        match key {
            Some(key) => self.describe(key),
            None => self.dirty = true,
        }
    }

    /// Whether a window that just opened belongs on the desktop as well: the
    /// dialogs of a pulled-out window, and what the user opens from it.
    pub(super) fn follows(&self, window: &Window) -> bool {
        let (Some(desk), Some(top)) = (&self.desk, window.toplevel()) else {
            return false;
        };
        if let Some(parent) = top.parent() {
            return desk.of(&parent).is_some();
        }
        let Some(client) = top.wl_surface().client() else {
            return false;
        };
        let pid = |client: &smithay::reexports::wayland_server::Client| {
            client
                .get_credentials(&self.display)
                .map_or(0, |c| c.pid.max(0) as u32)
        };
        let own = pid(&client);
        desk.panes.iter().any(|pane| {
            let Role::Window { .. } = pane.role else {
                return false;
            };
            let Some(other) = pane.inner.client() else {
                return false;
            };
            if other.id() == client.id() {
                if !self.user.asked(ANSWER) {
                    return false;
                }
                // X11 apps all come through one bridge, so others may be hidden.
                let bridge = std::fs::read_to_string(format!("/proc/{own}/comm"))
                    .is_ok_and(|name| name.starts_with("xwayland"));
                return bridge
                    || !self
                        .space
                        .elements()
                        .filter_map(|w| w.toplevel()?.wl_surface().client())
                        .any(|c| c.id() == client.id());
            }
            let other = pid(&other);
            self.user.asked(START)
                && crate::windows::proc_start_time(other)
                    .is_some_and(|start| crate::windows::pid_descends_from(own, other, start))
        })
    }

    pub(super) fn show_outside(&mut self, window: &Window) {
        if let Err(error) = self.open_window(window) {
            eprintln!("agent: could not open a window on the desktop: {error}");
            self.close_desk();
        }
    }

    pub(super) fn put_back(&mut self, handle: u64) {
        let Some(desk) = &mut self.desk else { return };
        let found = desk.panes.iter().find_map(|p| match &p.role {
            Role::Window {
                window, handle: h, ..
            } if *h == handle => Some((p.key, window.clone())),
            _ => None,
        });
        let Some((key, window)) = found else { return };
        self.dismiss_menus(&window);
        if let Some(desk) = &mut self.desk {
            desk.remove(key);
        }
        self.check_focus();
        self.take_home(&window);
        self.refresh();
    }

    fn dismiss_menus(&mut self, window: &Window) {
        let Some(top) = window.toplevel() else { return };
        for (menu, _) in PopupManager::popups_for_surface(top.wl_surface()).collect::<Vec<_>>() {
            if let PopupKind::Xdg(menu) = menu {
                menu.send_popup_done();
            }
        }
    }

    /// Back onto the hidden screen.
    fn take_home(&mut self, window: &Window) {
        let Some(entry) = self.entries.iter_mut().find(|e| e.window == *window) else {
            return;
        };
        entry.out = false;
        let mapped = entry.handle.is_some();
        let Some(top) = window.toplevel() else { return };
        set_scale(top.wl_surface(), 1.0);
        top.with_pending_state(|state| {
            for s in [State::Maximized, State::Fullscreen, State::Resizing] {
                state.states.unset(s);
            }
            for s in TILED {
                state.states.unset(s);
            }
            state.size = None;
        });
        top.send_pending_configure();
        if mapped {
            let size = window.geometry().size;
            let at = ((self.size.0 - size.w) / 2, (self.size.1 - size.h) / 2);
            self.space.map_element(window.clone(), at, false);
        }
        self.dirty = true;
        self.pending = true;
    }

    /// The desktop went away or refused something. The apps keep running.
    fn close_desk(&mut self) {
        self.desk = None;
        // Nobody tells us about the release of a button now.
        self.away();
        self.check_focus();
        let homeless: Vec<Window> = self
            .entries
            .iter()
            .filter(|e| e.out)
            .map(|e| e.window.clone())
            .collect();
        for window in homeless {
            self.take_home(&window);
        }
        self.refresh();
    }

    /// The agent is done. Its other windows close, the user's stay.
    pub(super) fn keep(&mut self) {
        self.kept = Some(Instant::now());
        for entry in &self.entries {
            if !entry.out {
                if let Some(top) = entry.window.toplevel() {
                    top.send_close();
                }
            }
        }
    }

    /// The moment a kept run ends, unless a window comes back.
    pub(in crate::agent) fn kept_until(&mut self) -> Option<Instant> {
        self.kept?;
        if self.any_out() {
            self.kept = Some(Instant::now());
            return None;
        }
        self.kept.map(|t| t + LINGER)
    }

    /// Drops what the apps closed.
    pub(super) fn sweep(&mut self) {
        let Some(desk) = &mut self.desk else { return };
        let gone: Vec<Key> = desk
            .panes
            .iter()
            .filter(|p| match &p.role {
                Role::Window { window, handle, .. } => {
                    !window.alive()
                        || !self
                            .entries
                            .iter()
                            .any(|e| e.window == *window && e.handle == Some(*handle))
                }
                Role::Menu { menu, .. } => !menu.alive() || !p.inner.alive(),
            })
            .map(|p| p.key)
            .collect();
        for key in gone {
            desk.remove(key);
        }
        self.check_focus();
    }

    /// The user leaves with the window that had the keyboard.
    fn check_focus(&mut self) {
        let focus = self.desk.as_ref().and_then(|d| d.focus);
        if focus.is_none() && self.user.hand == Some(Hand::Window) {
            self.release();
        }
    }

    pub(super) fn open_menu(&mut self, menu: &PopupSurface, positioner: &PositionerState) -> bool {
        let Some(parent) = menu.get_parent_surface() else {
            return false;
        };
        let Some(desk) = &mut self.desk else {
            return false;
        };
        let Some(parent) = desk.of(&parent) else {
            return false;
        };
        let (parent_key, parent_xdg, scale) = (parent.key, parent.xdg.clone(), parent.scale);
        let key = desk.next;
        desk.next += 1;
        let link = &desk.link;
        let outer = link.surface(key);
        let xdg = link.shell.get_xdg_surface(&outer, &link.qh, key);
        let place = positioner_for(link, positioner);
        let popup = xdg.get_popup(Some(&parent_xdg), &place, &link.qh, key);
        place.destroy();
        let viewport = link.viewporter.get_viewport(&outer, &link.qh, ());
        let fractional = link.fractional(&outer, key);
        set_scale(menu.wl_surface(), scale);
        desk.panes.push(Pane {
            key,
            inner: menu.wl_surface().clone(),
            outer,
            xdg,
            viewport,
            fractional,
            scale,
            role: Role::Menu {
                menu: menu.clone(),
                popup,
                place: None,
                token: None,
                parent: parent_key,
            },
            slots: vec![],
            frame: 0,
            tracker: None,
            origin: Point::default(),
            bounds: Size::default(),
            geometry: None,
            regions: (None, None),
            configured: false,
            ack: None,
            stale: true,
            waiting: false,
        });
        true
    }

    /// The first commit of a menu. The desktop answers with its place.
    pub(super) fn menu_ready(&mut self, surface: &WlSurface) {
        if let Some(pane) = self.desk.as_ref().and_then(|d| d.of(surface)) {
            if !pane.configured {
                pane.outer.commit();
            }
        }
    }

    pub(super) fn grab_menu(&mut self, menu: &PopupSurface) -> bool {
        let Some(desk) = &self.desk else { return false };
        let Some(pane) = desk.of(menu.wl_surface()) else {
            return false;
        };
        if let Role::Menu { popup, .. } = &pane.role {
            popup.grab(&desk.link.seat, desk.link.host.press);
        }
        true
    }

    pub(super) fn move_menu(
        &mut self,
        menu: &PopupSurface,
        positioner: &PositionerState,
        token: u32,
    ) -> bool {
        let Some(desk) = &self.desk else { return false };
        let Some(pane) = desk.of(menu.wl_surface()) else {
            return false;
        };
        if let Role::Menu { popup, .. } = &pane.role {
            if popup.version() >= 3 {
                let place = positioner_for(&desk.link, positioner);
                popup.reposition(&place, token);
                place.destroy();
            }
        }
        true
    }

    /// What an app asks of its own window goes to the desktop.
    pub(super) fn ask(&mut self, top: &ToplevelSurface, wish: Wish) -> bool {
        let Some(desk) = &self.desk else { return false };
        let Some(Pane {
            role: Role::Window { top, .. },
            ..
        }) = desk.of(top.wl_surface())
        else {
            return false;
        };
        let (seat, press) = (&desk.link.seat, desk.link.host.press);
        match wish {
            Wish::Move => top._move(seat, press),
            Wish::Resize(edges) => {
                let edges = xdg_toplevel::ResizeEdge::try_from(edges as u32)
                    .unwrap_or(xdg_toplevel::ResizeEdge::None);
                top.resize(seat, press, edges);
            }
            Wish::Menu(at) => top.show_window_menu(seat, press, at.x, at.y),
            Wish::Maximize(true) => top.set_maximized(),
            Wish::Maximize(false) => top.unset_maximized(),
            Wish::Fullscreen(true) => top.set_fullscreen(None),
            Wish::Fullscreen(false) => top.unset_fullscreen(),
            Wish::Minimize => top.set_minimized(),
        }
        true
    }

    /// The app confirmed a size.
    pub(super) fn confirmed(&mut self, surface: &WlSurface, serial: Serial) {
        let Some(pane) = self
            .desk
            .as_mut()
            .and_then(|d| d.panes.iter_mut().find(|p| p.inner == *surface))
        else {
            return;
        };
        if let Role::Window { asked, .. } = &mut pane.role {
            while asked.front().is_some_and(|(s, _)| *s <= serial) {
                pane.ack = asked.pop_front().map(|(_, ours)| ours);
            }
        }
        pane.stale = true;
    }

    /// An app surface changed. The desktop shows it soon if it is out there.
    pub(super) fn desk_commit(&mut self, root: &WlSurface) {
        let Some(desk) = &mut self.desk else { return };
        if let Some(cursor) = &desk.cursor {
            if matches!(&cursor.status, CursorImageStatus::Surface(s) if s == root) {
                self.draw_cursor();
                return;
            }
        }
        let Some(pane) = desk.panes.iter_mut().find(|p| p.inner == *root) else {
            return;
        };
        pane.stale = true;
        let key = pane.key;
        if matches!(pane.role, Role::Window { .. }) {
            self.describe(key);
        }
    }

    /// One turn of the desktop connection.
    pub(in crate::agent) fn desk_turn(&mut self) {
        let Some(desk) = &mut self.desk else { return };
        if let Err(error) = desk.link.read() {
            eprintln!("agent: lost the desktop: {error}");
            self.close_desk();
            return;
        }
        let events = std::mem::take(&mut desk.link.host.events);
        let mut left = false;
        for event in events {
            match event {
                // The keyboard often only moves between a window and its menu.
                Event::Blur(key) => {
                    if self.desk.as_ref().is_some_and(|d| d.focus == Some(key)) {
                        left = true;
                    }
                }
                Event::Focus(key) => {
                    left = false;
                    self.focus_pane(key);
                }
                event => {
                    // A raw motion belongs to the place before it.
                    if !matches!(event, Event::Nudge { .. }) {
                        self.settle();
                    }
                    self.desk_event(event);
                }
            }
        }
        self.settle();
        if left {
            if let Some(desk) = &mut self.desk {
                desk.focus = None;
            }
            self.check_focus();
        }
        self.hold_on_desk();
        self.sweep();
        let keys: Vec<Key> = self
            .desk
            .iter()
            .flat_map(|d| &d.panes)
            // A new size must not wait until somebody looks.
            .filter(|p| p.stale && p.configured && (!p.waiting || p.ack.is_some()))
            .map(|p| p.key)
            .collect();
        for key in keys {
            if let Err(error) = self.draw_pane(key) {
                eprintln!("agent: could not draw on the desktop: {error}");
                // A lost graphics card ends the run elsewhere. Try again later.
                if let Some(pane) = self.desk.as_mut().and_then(|d| d.pane(key)) {
                    pane.stale = false;
                }
            }
        }
        if let Some(desk) = &self.desk {
            if let Err(error) = desk.link.flush() {
                eprintln!("agent: lost the desktop: {error}");
                self.close_desk();
            }
        }
    }

    pub(super) fn focus_pane(&mut self, key: Key) {
        let Some(desk) = &mut self.desk else { return };
        if desk.pane(key).is_none() {
            return;
        }
        desk.focus = Some(key);
        // The user went to Watch before this came. `Act::Give` brings the keyboard here.
        if self.user.hand == Some(Hand::Screen) {
            return;
        }
        let keys = desk.link.host.keys.clone();
        let came = self.user.hand != Some(Hand::Window);
        if came {
            self.take(Hand::Window, &keys);
        }
        let reader = |scene: &Self| {
            let focus = scene.seat.get_keyboard()?.current_focus()?;
            Some(focus.client()?.id())
        };
        let before = reader(self);
        // An offer goes to the app with the keyboard, so that moves first.
        self.refresh();
        if came || reader(self) != before {
            self.offer_clipboard();
        }
    }

    /// The agent's windows must not read what the user copied elsewhere.
    pub(super) fn forget_clipboard(&mut self) {
        if current_data_device_selection_userdata(&self.seat).is_some() {
            clear_data_device_selection(&self.display, &self.seat);
        }
    }

    fn offer_clipboard(&mut self) {
        let Some(desk) = &self.desk else { return };
        // Our own offer comes back to us as well.
        if desk.source.is_some() || self.user.hand != Some(Hand::Window) {
            return;
        }
        let offer = &desk.link.host.offer;
        if offer.offer.is_some() {
            self.user.offers += 1;
            let (mimes, number) = (offer.mimes.clone(), self.user.offers);
            set_data_device_selection(&self.display, &self.seat, mimes, number);
        } else {
            self.forget_clipboard();
        }
    }

    /// An app in a pulled-out window copied something.
    pub(super) fn copied(&mut self, mimes: Vec<String>) {
        if self.user.hand != Some(Hand::Window) {
            // What the user copied here is gone, and the desktop must not get
            // the agent's text in its place.
            if let Some(source) = self.desk.as_mut().and_then(|d| d.source.take()) {
                source.destroy();
            }
            return;
        }
        // As much as the other way takes.
        let mut mimes = mimes;
        mimes.retain(|m| m.len() <= 255);
        mimes.truncate(64);
        if let Some(desk) = &mut self.desk {
            let source = desk.link.copy(&mimes, desk.link.host.press);
            // The desktop cancels the one before.
            desk.source = source;
        }
    }

    pub(super) fn paste(&mut self, mime: String, fd: OwnedFd, offer: u64) {
        // An app may still hold an offer from before the user left it.
        let now = current_data_device_selection_userdata(&self.seat).map(|n| *n);
        if now != Some(offer) {
            return;
        }
        if let Some(desk) = &self.desk {
            if let Some(offer) = &desk.link.host.offer.offer {
                offer.receive(mime, fd.as_fd());
                let _ = desk.link.flush();
            }
        }
    }

    fn desk_event(&mut self, event: Event) {
        let Some(desk) = &mut self.desk else { return };
        match event {
            Event::Size { key, size, states } => {
                if let Some(pane) = desk.pane(key) {
                    if let Role::Window {
                        size: s,
                        states: st,
                        ..
                    } = &mut pane.role
                    {
                        *s = size;
                        *st = states;
                    }
                }
            }
            Event::Place { key, at, size } => {
                if let Some(pane) = desk.pane(key) {
                    if let Role::Menu { place, .. } = &mut pane.role {
                        *place = Some(Rectangle::new(at.into(), size.into()));
                    }
                }
            }
            Event::Moved { key, token } => {
                if let Some(pane) = desk.pane(key) {
                    if let Role::Menu { token: t, .. } = &mut pane.role {
                        *t = Some(token);
                    }
                }
            }
            Event::Configure { key, serial } => {
                if let Some(pane) = desk.pane(key) {
                    configure(pane, serial);
                }
            }
            Event::Close(key) => {
                if let Some(Role::Window { window, .. }) = desk.pane(key).map(|p| &p.role) {
                    if let Some(top) = window.toplevel() {
                        top.send_close();
                    }
                }
            }
            Event::Dismiss(key) => {
                if let Some(Role::Menu { menu, .. }) = desk.pane(key).map(|p| &p.role) {
                    menu.send_popup_done();
                }
            }
            Event::Drawn(key) => {
                let (output, time) = (self.output.clone(), self.start.elapsed());
                if let Some(pane) = desk.pane(key) {
                    pane.waiting = false;
                    send_frames_surface_tree(&pane.inner, &output, time, None, |_, _| {
                        Some(output.clone())
                    });
                }
            }
            Event::Freed => (),
            Event::Scale(key, scale) => {
                if let Some(pane) = desk.pane(key) {
                    pane.scale = scale;
                    pane.stale = true;
                    set_scale(&pane.inner, scale);
                }
            }
            Event::Hover { key, at } => {
                desk.over = Some(key);
                // The agent may hold something this moment.
                self.release_live();
                let Some(desk) = &self.desk else { return };
                let Some(origin) = desk.panes.iter().find(|p| p.key == key).map(|p| p.origin)
                else {
                    return;
                };
                let offset = desk.offset(key);
                let at = Point::<f64, Logical>::from(at) + (origin + offset).to_f64();
                let under = desk
                    .panes
                    .iter()
                    .find(|p| p.key == key)
                    .and_then(|p| {
                        under_from_surface_tree(&p.inner, at, offset, WindowSurfaceType::ALL)
                    })
                    .map(|(s, at)| (s, at.to_f64()));
                self.point(under, at);
            }
            Event::Away => {
                desk.over = None;
                self.away();
            }
            Event::Button { button, down } => self.press(button, down),
            Event::Wheel(wheel) => self.wheel(&wheel),
            Event::Nudge { delta, raw } => {
                if desk.over.is_some() {
                    self.nudge(delta, raw);
                }
            }
            Event::Locked(on) => {
                if on {
                    self.hold_pointer(true);
                }
            }
            Event::Key { code, down } => {
                if self.user.hand == Some(Hand::Window) {
                    self.user_key(code, down);
                }
            }
            Event::Locks => {
                if self.user.hand == Some(Hand::Window) {
                    let keys = desk.link.host.keys.clone();
                    self.take(Hand::Window, &keys);
                }
            }
            Event::Clipboard => self.offer_clipboard(),
            Event::Lost => {
                if desk.source.as_ref().is_some_and(|s| !s.is_alive()) {
                    desk.source = None;
                    self.offer_clipboard();
                }
            }
            Event::Wanted { source, mime, fd } => {
                // The desktop may have asked for a copy that is replaced by now.
                if desk.source == Some(source) {
                    let _ = request_data_device_client_selection(&self.seat, mime, fd);
                }
            }
            Event::Blur(_) | Event::Focus(_) => (),
        }
    }

    /// A game that holds the pointer in place gets the same from the desktop.
    fn hold_on_desk(&mut self) {
        use smithay::wayland::pointer_constraints::{with_pointer_constraint, PointerConstraint};
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let wanted = pointer.current_focus().filter(|focus| {
            self.user.hand == Some(Hand::Window)
                && with_pointer_constraint(focus, &pointer, |c| {
                    matches!(c.as_deref(), Some(PointerConstraint::Locked(_)))
                })
        });
        let Some(desk) = &mut self.desk else { return };
        if desk.lock.as_ref().map(|(s, _)| s) == wanted.as_ref() {
            return;
        }
        if let Some((_, lock)) = desk.lock.take() {
            lock.destroy();
        }
        let Some(surface) = wanted else { return };
        let outer = desk
            .over
            .and_then(|key| desk.panes.iter().find(|p| p.key == key))
            .map(|p| p.outer.clone());
        if let Some(lock) = outer.and_then(|outer| desk.link.lock(&outer)) {
            desk.lock = Some((surface, lock));
        }
    }

    /// An app set the cursor. On the desktop the desktop draws it.
    pub(super) fn set_cursor(&mut self, status: CursorImageStatus) {
        let Some(desk) = &mut self.desk else { return };
        if desk.over.is_none() {
            return;
        }
        if let CursorImageStatus::Named(icon) = &status {
            desk.link.shape(*icon);
        } else if matches!(status, CursorImageStatus::Hidden) {
            desk.link
                .pointer
                .set_cursor(desk.link.host.entered, None, 0, 0);
        }
        match &mut desk.cursor {
            Some(cursor) => cursor.status = status,
            None => {
                let outer = desk.link.surface(0);
                let viewport = desk.link.viewporter.get_viewport(&outer, &desk.link.qh, ());
                desk.cursor = Some(Cursor {
                    outer,
                    viewport,
                    status,
                    slots: vec![],
                });
            }
        }
        self.draw_cursor();
    }

    fn draw_cursor(&mut self) {
        let Some(desk) = &mut self.desk else { return };
        let Some(cursor) = &mut desk.cursor else {
            return;
        };
        let CursorImageStatus::Surface(surface) = cursor.status.clone() else {
            return;
        };
        if !surface.alive() || desk.over.is_none() {
            return;
        }
        let bounds = bbox_from_surface_tree(&surface, (0, 0));
        let hot = with_states(&surface, |states| {
            states
                .data_map
                .get::<CursorImageSurfaceData>()
                .and_then(|d| Some(d.lock().ok()?.hotspot))
        })
        .unwrap_or_default()
            - bounds.loc;
        if bounds.size.w <= 0 || bounds.size.h <= 0 || bounds.size.w.max(bounds.size.h) > 512 {
            desk.link
                .pointer
                .set_cursor(desk.link.host.entered, None, 0, 0);
            return;
        }
        let size: Size<i32, Physical> = (bounds.size.w, bounds.size.h).into();
        let drawn = (|| -> Result<()> {
            cursor
                .slots
                .retain(|s| matches!(&s.canvas, Canvas::Memory(m) if m.size() == size));
            let i = match cursor
                .slots
                .iter()
                .position(|s| !s.busy.load(Ordering::Relaxed))
            {
                Some(i) => i,
                None if cursor.slots.len() < MAX_SLOTS => {
                    cursor.slots.push(memory_slot(&desk.link, size)?);
                    cursor.slots.len() - 1
                }
                None => return Ok(()),
            };
            let slot = &mut cursor.slots[i];
            let mut tracker = OutputDamageTracker::new(size, 1.0, Transform::Normal);
            let at: Point<i32, Physical> = (-bounds.loc.x, -bounds.loc.y).into();
            match &mut self.card {
                Some(card) => {
                    let elements = tree(card.renderer(), &surface, at, 1.0);
                    card.paint(&mut slot.canvas, &mut tracker, 0, &elements)?;
                }
                None => {
                    let elements = tree(&mut self.renderer, &surface, at, 1.0);
                    paint(
                        &mut self.renderer,
                        &mut slot.canvas,
                        &mut tracker,
                        0,
                        &elements,
                    )?;
                }
            }
            slot.busy.store(true, Ordering::Relaxed);
            cursor.outer.attach(Some(&slot.buffer), 0, 0);
            cursor.outer.damage_buffer(0, 0, size.w, size.h);
            cursor.viewport.set_destination(size.w, size.h);
            cursor.outer.commit();
            desk.link
                .pointer
                .set_cursor(desk.link.host.entered, Some(&cursor.outer), hot.x, hot.y);
            Ok(())
        })();
        if let Err(error) = drawn {
            eprintln!("agent: could not draw the cursor: {error}");
        }
        // Animated cursors follow the hidden screen's frame rate.
        self.pending = true;
    }

    pub(super) fn cursor_frames(&self) {
        let Some(cursor) = self.desk.as_ref().and_then(|d| d.cursor.as_ref()) else {
            return;
        };
        if let CursorImageStatus::Surface(surface) = &cursor.status {
            if surface.alive() {
                send_frames_surface_tree(
                    surface,
                    &self.output,
                    self.start.elapsed(),
                    None,
                    |_, _| Some(self.output.clone()),
                );
            }
        }
    }

    fn draw_pane(&mut self, key: Key) -> Result<()> {
        let Some(desk) = &mut self.desk else {
            return Ok(());
        };
        let direct = desk.direct;
        let Some(i) = desk.panes.iter().position(|p| p.key == key) else {
            return Ok(());
        };
        let pane = &mut desk.panes[i];
        let bounds = bbox_from_surface_tree(&pane.inner, (0, 0));
        if bounds.size.w <= 0 || bounds.size.h <= 0 {
            return Ok(());
        }
        let size = bounds.size.to_f64().to_physical(pane.scale).to_i32_round();
        let size: Size<i32, Physical> = size;
        if size.w.max(size.h) > MAX_EDGE {
            return Err("The window is too large".into());
        }
        if pane.tracker.as_ref().is_none_or(|(_, s)| *s != size) {
            // The scale only matters together with the size.
            pane.tracker = Some((
                OutputDamageTracker::new(size, pane.scale, Transform::Normal),
                size,
            ));
            pane.slots.clear();
        }
        let free = pane
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.busy.load(Ordering::Relaxed))
            .max_by_key(|(_, s)| s.drawn)
            .map(|(i, _)| i);
        let free = match free {
            Some(i) => i,
            None if pane.slots.len() < MAX_SLOTS => {
                let slot = match (&mut self.card, direct) {
                    (Some(card), true) => card.slot(&desk.link, size)?,
                    _ => memory_slot(&desk.link, size)?,
                };
                pane.slots.push(slot);
                pane.slots.len() - 1
            }
            // The release of one wakes us.
            None => return Ok(()),
        };
        let slot = &mut pane.slots[free];
        let age = slot.drawn.map_or(0, |at| (pane.frame - at) as usize + 1);
        let (tracker, _) = pane.tracker.as_mut().ok_or("No tracker")?;
        let at: Point<i32, Physical> = (bounds.loc.to_f64().to_physical(pane.scale)).to_i32_round();
        let at = Point::default() - at;
        let damage = match &mut self.card {
            Some(card) => {
                let elements = tree(card.renderer(), &pane.inner, at, pane.scale);
                card.paint(&mut slot.canvas, tracker, age, &elements)?
            }
            None => {
                let elements = tree(&mut self.renderer, &pane.inner, at, pane.scale);
                paint(
                    &mut self.renderer,
                    &mut slot.canvas,
                    tracker,
                    age,
                    &elements,
                )?
            }
        };
        if !damage.is_empty() {
            pane.frame += 1;
            slot.drawn = Some(pane.frame);
            slot.busy.store(true, Ordering::Relaxed);
            pane.outer.attach(Some(&slot.buffer), 0, 0);
            for r in damage {
                pane.outer
                    .damage_buffer(r.loc.x, r.loc.y, r.size.w, r.size.h);
            }
        }
        if pane.bounds != bounds.size {
            pane.bounds = bounds.size;
            pane.viewport.set_destination(bounds.size.w, bounds.size.h);
        }
        pane.origin = bounds.loc;
        let geometry = Pane::geometry_of(&pane.inner);
        let geometry = Rectangle::new(geometry.loc - bounds.loc, geometry.size);
        if pane.geometry != Some(geometry) && geometry.size.w > 0 && geometry.size.h > 0 {
            pane.geometry = Some(geometry);
            pane.xdg.set_window_geometry(
                geometry.loc.x,
                geometry.loc.y,
                geometry.size.w,
                geometry.size.h,
            );
        }
        let regions = regions(&pane.inner, bounds.loc);
        if pane.regions != regions {
            let region = |rects: &Option<Vec<Rect>>| {
                rects.as_ref().map(|rects| {
                    let region = desk.link.compositor.create_region(&desk.link.qh, ());
                    for (add, r) in rects {
                        let (w, h) = (r.size.w.max(0), r.size.h.max(0));
                        if *add {
                            region.add(r.loc.x, r.loc.y, w, h);
                        } else {
                            region.subtract(r.loc.x, r.loc.y, w, h);
                        }
                    }
                    region
                })
            };
            let input = region(&regions.0);
            pane.outer.set_input_region(input.as_ref());
            let opaque = region(&regions.1);
            pane.outer.set_opaque_region(opaque.as_ref());
            for region in [input, opaque].into_iter().flatten() {
                region.destroy();
            }
            pane.regions = regions;
        }
        if let Some(serial) = pane.ack.take() {
            pane.xdg.ack_configure(serial);
        }
        pane.outer.frame(&desk.link.qh, key);
        pane.outer.commit();
        pane.stale = false;
        pane.waiting = true;
        Ok(())
    }
}

pub(super) enum Wish {
    Move,
    Resize(ResizeEdge),
    Menu(Point<i32, Logical>),
    Maximize(bool),
    Fullscreen(bool),
    Minimize,
}

const TILED: [State; 4] = [
    State::TiledLeft,
    State::TiledRight,
    State::TiledTop,
    State::TiledBottom,
];

/// The desktop wants a window to change, or placed a menu.
fn configure(pane: &mut Pane, serial: u32) {
    match &mut pane.role {
        Role::Window {
            window,
            size,
            states,
            asked,
            ..
        } => {
            let Some(top) = window.toplevel() else { return };
            top.with_pending_state(|state| {
                for s in [
                    State::Activated,
                    State::Maximized,
                    State::Fullscreen,
                    State::Resizing,
                ]
                .into_iter()
                .chain(TILED)
                {
                    if states.contains(&(s as u32)) {
                        state.states.set(s);
                    } else {
                        state.states.unset(s);
                    }
                }
                state.size = (size.0 > 0 && size.1 > 0).then(|| (*size).into());
                state.bounds = None;
            });
            match top.send_pending_configure() {
                // Show what there is at first, the app's answer comes after.
                Some(_) if !pane.configured => pane.ack = Some(serial),
                Some(inner) => {
                    asked.push_back((inner, serial));
                    if asked.len() > 64 {
                        asked.pop_front();
                    }
                }
                None => {
                    pane.ack = Some(serial);
                    pane.stale = true;
                }
            }
        }
        Role::Menu {
            menu, place, token, ..
        } => {
            menu.with_pending_state(|state| {
                if let Some(place) = place {
                    state.geometry = *place;
                }
            });
            match token.take() {
                Some(token) => {
                    menu.send_repositioned(token);
                }
                None => {
                    let _ = menu.send_configure();
                }
            }
            pane.ack = Some(serial);
        }
    }
    if !pane.configured {
        pane.configured = true;
        pane.stale = true;
    }
}

fn set_scale(surface: &WlSurface, scale: f64) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |surface, states, _| {
            with_fractional_scale(states, |f| f.set_preferred_scale(scale));
            send_surface_state(surface, states, scale.ceil() as i32, Transform::Normal);
        },
        |_, _, _| true,
    );
}

fn positioner_for(link: &Link, state: &PositionerState) -> xdg_positioner::XdgPositioner {
    use xdg_positioner::{Anchor, ConstraintAdjustment, Gravity};
    let place = link.shell.create_positioner(&link.qh, ());
    place.set_size(state.rect_size.w.max(1), state.rect_size.h.max(1));
    let r = state.anchor_rect;
    place.set_anchor_rect(r.loc.x, r.loc.y, r.size.w.max(0), r.size.h.max(0));
    place.set_anchor(Anchor::try_from(state.anchor_edges as u32).unwrap_or(Anchor::None));
    place.set_gravity(Gravity::try_from(state.gravity as u32).unwrap_or(Gravity::None));
    place.set_constraint_adjustment(ConstraintAdjustment::from_bits_truncate(
        state.constraint_adjustment.bits(),
    ));
    place.set_offset(state.offset.x, state.offset.y);
    if place.version() >= 3 && state.reactive {
        place.set_reactive();
    }
    place
}

fn memory_slot(link: &Link, size: Size<i32, Physical>) -> Result<Slot> {
    let file = File::from(memfd_create(c"agent-window", MemfdFlags::CLOEXEC)?);
    let target = TargetBuffer::allocate((size.w, size.h), Some((&file, 0)))?;
    let busy = Arc::new(AtomicBool::new(false));
    Ok(Slot {
        buffer: link.shm_buffer(&file, (size.w, size.h), busy.clone()),
        busy,
        canvas: Canvas::Memory(target),
        drawn: None,
    })
}

impl Card {
    fn slot(&mut self, link: &Link, size: Size<i32, Physical>) -> Result<Slot> {
        let canvas = self.canvas(size)?;
        let busy = Arc::new(AtomicBool::new(false));
        let params = canvas.params(link)?;
        let buffer = params.create_immed(
            size.w,
            size.h,
            Fourcc::Argb8888 as u32,
            smithay_client_toolkit::reexports::protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::Flags::empty(),
            &link.qh,
            busy.clone(),
        );
        params.destroy();
        Ok(Slot {
            buffer,
            busy,
            canvas,
            drawn: None,
        })
    }
}

/// Where the app takes clicks and where nothing shows through, counted from
/// `from`. The whole app is one surface on the desktop.
fn regions(root: &WlSurface, from: Point<i32, Logical>) -> (Option<Vec<Rect>>, Option<Vec<Rect>>) {
    let copy = |r: &RegionAttributes, by: Point<i32, Logical>| -> Vec<Rect> {
        r.rects
            .iter()
            .take(64)
            .map(|(kind, r)| {
                let r = Rectangle::new(r.loc + by, r.size);
                (matches!(kind, RectangleKind::Add), r)
            })
            .collect()
    };
    let by = Point::default() - from;
    let (input, opaque) = with_states(root, |states| {
        let mut state = states.cached_state.get::<SurfaceAttributes>();
        let state = state.current();
        (
            state.input_region.as_ref().map(|r| copy(r, by)),
            state.opaque_region.as_ref().map(|r| copy(r, by)),
        )
    });
    let Some(mut input) = input else {
        return (None, opaque);
    };
    // Title bars are often surfaces of their own, next to the main one.
    with_surface_tree_downward(
        root,
        by,
        |_, states, by| {
            let data = states.data_map.get::<RendererSurfaceStateUserData>();
            match data.and_then(|d| d.lock().ok()?.view()) {
                Some(view) => TraversalAction::DoChildren(*by + view.offset),
                None => TraversalAction::SkipChildren,
            }
        },
        |surface, states, by| {
            if surface == root || input.len() > 256 {
                return;
            }
            let data = states.data_map.get::<RendererSurfaceStateUserData>();
            let Some(view) = data.and_then(|d| d.lock().ok()?.view()) else {
                return;
            };
            let at = *by + view.offset;
            let mut state = states.cached_state.get::<SurfaceAttributes>();
            match &state.current().input_region {
                // A hole in this surface must not cut the ones below.
                Some(r) => input.extend(copy(r, at).into_iter().filter(|(add, _)| *add)),
                None => input.push((true, Rectangle::new(at, view.dst))),
            }
        },
        |_, _, _| true,
    );
    (Some(input), opaque)
}

fn tree<R>(
    renderer: &mut R,
    surface: &WlSurface,
    at: Point<i32, Physical>,
    scale: f64,
) -> Vec<WaylandSurfaceRenderElement<R>>
where
    R: smithay::backend::renderer::Renderer + smithay::backend::renderer::ImportAll,
    R::TextureId: Clone + 'static,
{
    render_elements_from_surface_tree(renderer, surface, at, scale, 1.0, Kind::Unspecified)
}

type Pixman = smithay::backend::renderer::pixman::PixmanRenderer;

/// Draws on the processor. Returns what changed.
fn paint(
    renderer: &mut Pixman,
    canvas: &mut Canvas,
    tracker: &mut OutputDamageTracker,
    age: usize,
    elements: &[WaylandSurfaceRenderElement<Pixman>],
) -> Result<Vec<Rectangle<i32, Physical>>> {
    let Canvas::Memory(target) = canvas else {
        return Err("Not a picture in memory".into());
    };
    target.with_image_format(Fourcc::Argb8888, |image| {
        let mut framebuffer = renderer.bind(image)?;
        let result = tracker.render_output(
            renderer,
            &mut framebuffer,
            age,
            elements,
            Color32F::TRANSPARENT,
        )?;
        Ok(result.damage.cloned().unwrap_or_default())
    })
}
