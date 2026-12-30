//! Every frame of a window's way onto the screen, as both backends compose it:
//! a window that has been seen never goes away again and never jumps back.
//! Skipped on a machine without a render node.
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
use smithay::output::{Output, Scale};
use smithay::reexports::rustix::fs::{memfd_create, MemfdFlags};
use smithay::reexports::wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::XdgWmBase,
};
use smithay::reexports::wayland_server::Display;
use smithay::utils::{Rectangle, Transform};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_registry, wl_shm, wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

use crate::layout::LayoutKind;
use crate::screenfit::desk::{plug, DP1_ID, DP2_ID, DP3_ID};
use crate::screenshot::CaptureElements;
use crate::state::{ClientState, WorkspaceCore};
use crate::CalloopData;

#[derive(Default)]
struct App {
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shell: Option<XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    /// The last size each toplevel was told, by its slot in `Desk::windows`.
    sizes: std::collections::HashMap<usize, (i32, i32)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(
        app: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => app.compositor = Some(reg.bind(name, 4, q, ())),
                "wl_subcompositor" => app.subcompositor = Some(reg.bind(name, 1, q, ())),
                "xdg_wm_base" => app.shell = Some(reg.bind(name, 2, q, ())),
                "wl_shm" => app.shm = Some(reg.bind(name, 1, q, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<XdgSurface, ()> for App {
    fn event(
        _: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, usize> for App {
    fn event(
        app: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            if width > 0 && height > 0 {
                app.sizes.insert(*slot, (width, height));
            }
        }
    }
}

wayland_client::delegate_noop!(App: ignore WlCompositor);
wayland_client::delegate_noop!(App: ignore WlSurface);
wayland_client::delegate_noop!(App: ignore WlSubcompositor);
wayland_client::delegate_noop!(App: ignore WlSubsurface);
wayland_client::delegate_noop!(App: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(App: ignore WlShmPool);
wayland_client::delegate_noop!(App: ignore WlBuffer);
wayland_client::delegate_noop!(App: ignore XdgWmBase);

const GREEN: u32 = 0x0000_ff00;
const BLUE: u32 = 0x0000_00ff;
const MAX: (i32, i32) = (1200, 800);

struct Screen {
    output: Output,
    texture: GlesTexture,
    tracker: OutputDamageTracker,
}

/// Three screens of different scale, one client, and a software renderer.
struct Desk {
    events: calloop::EventLoop<'static, CalloopData>,
    data: CalloopData,
    conn: Connection,
    queue: EventQueue<App>,
    app: App,
    renderer: GlesRenderer,
    screens: Vec<Screen>,
    windows: Vec<(WlSurface, XdgSurface, XdgToplevel, WlShmPool)>,
}

/// What one frame shows of the green window, summed over the screens.
#[derive(Debug, Clone, Copy)]
struct Seen {
    at: Instant,
    ms: u128,
    /// Its strongest pixel, 0 to 255.
    peak: u8,
    /// How many pixels show it at half strength or more.
    area: usize,
    /// Whether the plain desktop was drawn.
    desktop: bool,
    /// How many screens had something new to draw.
    redrawn: usize,
}

impl Desk {
    /// None where the machine has no render node.
    fn new(mode: &str) -> Option<Self> {
        Self::sized(mode, [(640, 400), (800, 500), (960, 600)])
    }

    /// The same desk with screens of these sizes, left to right.
    fn sized(mode: &str, sizes: [(i32, i32); 3]) -> Option<Self> {
        let mut renderer = crate::switcher::tests::headless_renderer()?;
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let mut display_handle = display.handle();
        let mut state = WorkspaceCore::new(&mut events, display);
        state.reduced_animations = false;
        state.intro.lift(Instant::now() - Duration::from_secs(60));
        let mut screens = Vec::new();
        let mut x = 0;
        for ((name, id, scale), size) in [
            ("DP-1", DP1_ID, 1.),
            ("DP-2", DP2_ID, 1.25),
            ("DP-3", DP3_ID, 1.5),
        ]
        .into_iter()
        .zip(sizes)
        {
            let at = (x, 0);
            x += (f64::from(size.0) / scale) as i32;
            let scale = if scale == 1. {
                Scale::Integer(1)
            } else {
                Scale::Fractional(scale)
            };
            let output = plug(&mut state, name, id, size, Transform::Normal, scale, at);
            screens.push(Screen {
                texture: renderer
                    .create_buffer(Fourcc::Abgr8888, size.into())
                    .unwrap(),
                tracker: OutputDamageTracker::from_output(&output),
                output,
            });
        }
        state.set_workspace_layout(0, LayoutKind::from_mode(mode).unwrap());
        let (server, client) = UnixStream::pair().unwrap();
        // Force close only marks a window whose program it can name.
        let peer = crate::live::controls::PeerSocket::new(&server);
        let client_state = ClientState {
            wayland_peer: Some(peer),
            ..ClientState::default()
        };
        display_handle
            .insert_client(server, Arc::new(client_state))
            .unwrap();
        let conn = Connection::from_socket(client).unwrap();
        let queue = conn.new_event_queue();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        let mut desk = Self {
            events,
            data: CalloopData {
                state,
                display_handle,
            },
            conn,
            queue,
            app: App::default(),
            renderer,
            screens,
            windows: Vec::new(),
        };
        desk.pump();
        Some(desk)
    }

    fn pump(&mut self) {
        for _ in 0..2 {
            self.conn.flush().unwrap();
            self.events
                .dispatch(Duration::ZERO, &mut self.data)
                .unwrap();
            self.data.display_handle.flush_clients().unwrap();
            if let Some(read) = self.conn.prepare_read() {
                let _ = read.read();
            }
            self.queue.dispatch_pending(&mut self.app).unwrap();
        }
    }

    /// A toplevel without a buffer yet: an app that is still starting.
    fn open(&mut self, color: u32) -> usize {
        let q = self.queue.handle();
        let slot = self.windows.len();
        let surface = self.app.compositor.as_ref().unwrap().create_surface(&q, ());
        let shell = self.app.shell.as_ref().unwrap();
        let xdg = shell.get_xdg_surface(&surface, &q, ());
        let top = xdg.get_toplevel(&q, slot);
        let bytes = MAX.0 * MAX.1 * 4;
        let file = std::fs::File::from(memfd_create("pixels", MemfdFlags::CLOEXEC).unwrap());
        let pixels = color.to_ne_bytes().repeat((MAX.0 * MAX.1) as usize);
        std::io::Write::write_all(&mut &file, &pixels).unwrap();
        let shm = self.app.shm.as_ref().unwrap();
        let pool = shm.create_pool(file.as_fd(), bytes, &q, ());
        surface.commit();
        self.windows.push((surface, xdg, top, pool));
        self.pump();
        slot
    }

    /// The app draws itself at the size it was told, or at `own`.
    fn draw(&mut self, slot: usize, own: (i32, i32)) {
        let (w, h) = self.app.sizes.get(&slot).copied().unwrap_or(own);
        let (w, h) = (w.min(MAX.0), h.min(MAX.1));
        let (surface, _, _, pool) = &self.windows[slot];
        let q = self.queue.handle();
        let buffer = pool.create_buffer(0, w, h, 4 * w, wl_shm::Format::Xrgb8888, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, w, h);
        surface.commit();
        self.pump();
    }

    /// One live frame of every screen, composed as both backends do it.
    fn frame(&mut self, start: Instant) -> Seen {
        self.pump();
        let mut seen = Seen {
            at: Instant::now(),
            ms: 0,
            peak: 0,
            area: 0,
            desktop: false,
            redrawn: 0,
        };
        self.data.state.ws_slide_tick();
        for s in &mut self.screens {
            let state = &mut self.data.state;
            let r = &mut self.renderer;
            let elements: Vec<CaptureElements> = if state.scene_recomposed(&s.output) {
                state.polish.release_pictures(&s.output.name());
                if state.overview_render_active() {
                    crate::overview::overview_elements(state, r, &s.output, false)
                } else {
                    crate::overview::slide_elements(state, r, &s.output, false)
                }
                .into_iter()
                .map(Into::into)
                .collect()
            } else {
                seen.desktop = true;
                crate::scene::scene_elements(state, r, &s.output, crate::scene::ScenePass::Primary)
                    .into_iter()
                    .map(Into::into)
                    .collect()
            };
            let size = s.output.current_mode().unwrap().size;
            let mut target = r.bind(&mut s.texture).unwrap();
            let drawn = s
                .tracker
                .render_output(r, &mut target, 1, &elements, [0.1, 0.1, 0.1, 1.0])
                .unwrap();
            seen.redrawn += usize::from(drawn.damage.is_some());
            let all = Rectangle::from_size((size.w, size.h).into());
            let map = r.copy_framebuffer(&target, all, Fourcc::Abgr8888).unwrap();
            for px in r.map_texture(&map).unwrap().chunks_exact(4) {
                let green = px[1].saturating_sub(px[0].max(px[2]));
                seen.peak = seen.peak.max(green);
                seen.area += usize::from(green >= 128);
            }
        }
        seen.ms = start.elapsed().as_millis();
        seen
    }

    /// Frames until `ms` after `start`.
    fn film(&mut self, start: Instant, ms: u64, film: &mut Vec<Seen>) {
        while start.elapsed() < Duration::from_millis(ms) {
            let next = Instant::now() + Duration::from_millis(8);
            let seen = self.frame(start);
            film.push(seen);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    }

    /// Frames until `ms` after `start`, and on until the window stands on the
    /// plain desktop: a busy computer gets there later.
    fn film_out(&mut self, start: Instant, ms: u64, film: &mut Vec<Seen>) {
        self.film(start, ms, film);
        for later in (ms..ms + 5000).step_by(50) {
            if film.last().is_some_and(Seen::stands) {
                break;
            }
            self.film(start, later, film);
        }
    }
}

impl Seen {
    fn stands(&self) -> bool {
        self.desktop && self.peak > 240
    }
}

/// The window comes once: its strongest pixel only gets stronger and, once it
/// stands, its picture never gets smaller by more than the edge of a rounding.
fn once(film: &[Seen]) -> Result<(), String> {
    if !film.last().is_some_and(Seen::stands) {
        return Err("never shown".into());
    }
    let (mut peak, mut area) = (0u8, 0usize);
    for s in film {
        if s.peak.saturating_add(8) < peak {
            let (now, ms) = (s.peak, s.ms);
            return Err(format!("the window went from {peak} to {now} at {ms} ms"));
        }
        if s.area * 100 < area * 93 {
            let (now, ms) = (s.area, s.ms);
            return Err(format!("the window shrank from {area} to {now} at {ms} ms"));
        }
        peak = peak.max(s.peak);
        area = area.max(s.area);
    }
    Ok(())
}

/// A film that fails counts, unless the computer was too busy to draw a frame
/// in time. Then it gets another try.
fn assert_comes_once(name: &str, film: impl Fn() -> Option<Vec<Seen>>) {
    for left in (0..5).rev() {
        let Some(film) = film() else {
            return;
        };
        let Err(why) = once(&film) else {
            return;
        };
        let late = Duration::from_millis(100);
        let stalled = film.windows(2).any(|w| w[1].at - w[0].at > late);
        let dump = || {
            film.iter()
                .map(|s| format!("{:4} ms {:3} {:6} {}", s.ms, s.peak, s.area, s.desktop))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(stalled && left > 0, "{name}: {why}\n{}", dump());
        eprintln!("{name}: {why}, but the computer stalled");
    }
}

/// The three screens differ in size and scale. While nothing changes, none of them
/// is drawn again, not even a part of it.
#[test]
fn a_still_overview_draws_nothing_again() {
    let Some(mut desk) = Desk::sized("tiled", [(640, 400), (1000, 600), (1200, 800)]) else {
        return;
    };
    let w = desk.open(BLUE);
    desk.draw(w, (220, 160));
    desk.data.state.set_overview(true, false);
    for search in ["", "2+2"] {
        desk.data.state.overview.search = search.into();
        desk.data.state.overview_search_changed();
        let start = Instant::now();
        desk.film(start, 800, &mut Vec::new());
        let again: Vec<usize> = (0..4).map(|_| desk.frame(start).redrawn).collect();
        assert!(again.ends_with(&[0, 0]), "search {search:?}: {again:?}");
    }
}

#[test]
fn a_window_that_opens_around_the_overview_is_never_drawn_twice() {
    // The app's first frame lands this long after the overview began to close;
    // negative: while the overview was still open.
    for (mode, others) in [("chill", 0), ("chill", 2), ("tiled", 1)] {
        for first in [-300i64, 0, 120, 240, 270] {
            let name = format!("{mode} first {first} others {others}");
            assert_comes_once(&name, || {
                let mut desk = Desk::new(mode)?;
                for _ in 0..others {
                    let w = desk.open(BLUE);
                    desk.draw(w, (220, 160));
                }
                desk.data.state.set_overview(true, false);
                let mut film = Vec::new();
                let start = Instant::now();
                let green = desk.open(GREEN);
                let lead = (-first).max(0) as u64;
                if first < 0 {
                    desk.draw(green, (320, 240));
                }
                desk.film(start, lead, &mut film);
                desk.data.state.set_overview(false, true);
                let close = Instant::now();
                if first >= 0 {
                    desk.film(close, first as u64, &mut film);
                    desk.draw(green, (320, 240));
                }
                desk.film_out(close, first.max(0) as u64 + 650, &mut film);
                Some(film)
            });
        }
    }
}

/// The window's first frame arrives and it goes to a workspace of its own at
/// once, as an app does that reopens maximised.
#[test]
fn a_window_that_maximises_right_after_its_first_frame_is_never_drawn_twice() {
    for (gap, in_overview) in [(0, false), (30, false), (100, false), (0, true), (30, true)] {
        let name = format!("maximise after {gap} overview {in_overview}");
        assert_comes_once(&name, || {
            let mut desk = Desk::new("tiled")?;
            let w = desk.open(BLUE);
            desk.draw(w, (220, 160));
            if in_overview {
                desk.data.state.set_overview(true, false);
            }
            let mut film = Vec::new();
            let start = Instant::now();
            let green = desk.open(GREEN);
            desk.film(start, 20, &mut film);
            if in_overview {
                desk.data.state.set_overview(false, true);
            }
            desk.draw(green, (320, 240));
            desk.film(start, 20 + gap, &mut film);
            desk.windows[green].2.set_maximized();
            desk.pump();
            desk.film(start, 80 + gap, &mut film);
            desk.draw(green, (320, 240));
            desk.film_out(start, 1100, &mut film);
            Some(film)
        });
    }
}

/// The app draws a first size of its own and follows the configure a few
/// frames later, on a workspace the desktop has just slid to.
#[test]
fn a_window_that_opens_during_a_workspace_slide_is_never_drawn_twice() {
    for first in [0, 60, 200, 450] {
        assert_comes_once(&format!("slide, first frame at {first}"), || {
            let mut desk = Desk::new("chill")?;
            let w = desk.open(BLUE);
            desk.draw(w, (220, 160));
            desk.frame(Instant::now());
            desk.data.state.activate_workspace(1);
            let mut film = Vec::new();
            let start = Instant::now();
            let green = desk.open(GREEN);
            desk.film(start, first, &mut film);
            desk.draw(green, (200, 150));
            desk.film(start, first + 60, &mut film);
            desk.app.sizes.insert(green, (260, 190));
            desk.draw(green, (260, 190));
            desk.film_out(start, first + 900, &mut film);
            Some(film)
        });
    }
}

/// What an app and the wallpaper look like in each style.
const PAPER: u32 = 0x00f0_f0f0;
const INK: u32 = 0x0018_1818;

impl Desk {
    /// New pixels for a window, as an app draws them after a change of style.
    fn recolor(&mut self, slot: usize, color: u32) {
        let q = self.queue.handle();
        let bytes = MAX.0 * MAX.1 * 4;
        let file = std::fs::File::from(memfd_create("pixels", MemfdFlags::CLOEXEC).unwrap());
        let pixels = color.to_ne_bytes().repeat((MAX.0 * MAX.1) as usize);
        std::io::Write::write_all(&mut &file, &pixels).unwrap();
        let shm = self.app.shm.as_ref().unwrap();
        self.windows[slot].3 = shm.create_pool(file.as_fd(), bytes, &q, ());
        self.draw(slot, (300, 200));
    }

    /// One frame of every screen as the backends show it, the style's copies
    /// included: the brightness of each pixel.
    fn styled(&mut self) -> Vec<Vec<u8>> {
        self.pump();
        let mut shown = Vec::new();
        for s in &mut self.screens {
            let state = &mut self.data.state;
            let r = &mut self.renderer;
            let mut elements: Vec<crate::winit::WinitSceneElements> =
                crate::scene::scene_elements(state, r, &s.output, crate::scene::ScenePass::Primary)
                    .into_iter()
                    .map(Into::into)
                    .collect();
            state.paint_style_fade(r, &s.output, &mut elements, 0, false);
            let size = s.output.current_mode().unwrap().size;
            let mut target = r.bind(&mut s.texture).unwrap();
            s.tracker
                .render_output(r, &mut target, 1, &elements, [0.1, 0.1, 0.1, 1.0])
                .unwrap();
            let all = Rectangle::from_size((size.w, size.h).into());
            let map = r.copy_framebuffer(&target, all, Fourcc::Abgr8888).unwrap();
            shown.push(
                r.map_texture(&map)
                    .unwrap()
                    .chunks_exact(4)
                    .map(|px| px[1])
                    .collect(),
            );
        }
        shown
    }

    /// Frames until the windows have finished opening.
    fn settle(&mut self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(500) {
            self.styled();
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}

/// How far each screen is from `from` to `to`, 0 to 1. Every pixel that
/// changes must be equally far: a window that shows through early, or a screen
/// that lags within itself, fails here.
fn progress(from: &[Vec<u8>], to: &[Vec<u8>], at: &[Vec<u8>]) -> Vec<f32> {
    let parts = spread(from, to, at);
    for (low, high) in &parts {
        assert!(
            high - low < 0.03,
            "parts of a screen apart: {low} to {high}"
        );
    }
    parts.into_iter().map(|(_, high)| high).collect()
}

/// The least and the most changed pixel of each screen.
fn spread(from: &[Vec<u8>], to: &[Vec<u8>], at: &[Vec<u8>]) -> Vec<(f32, f32)> {
    let mut all = Vec::new();
    for ((from, to), at) in from.iter().zip(to).zip(at) {
        let (mut low, mut high) = (f32::MAX, f32::MIN);
        for ((&a, &b), &x) in from.iter().zip(to).zip(at) {
            if a.abs_diff(b) > 120 {
                let t = (f32::from(x) - f32::from(a)) / (f32::from(b) - f32::from(a));
                low = low.min(t);
                high = high.max(t);
            }
        }
        assert!(high >= low, "nothing changes on this screen");
        all.push((low, high));
    }
    all
}

fn apart(a: &[Vec<u8>], b: &[Vec<u8>]) -> u8 {
    a.iter()
        .zip(b)
        .flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)))
        .max()
        .unwrap_or(0)
}

fn lit(desk: &mut Desk) -> Vec<usize> {
    [(20, 20), (700, 40), (1340, 40)]
        .into_iter()
        .map(|at| {
            let w = desk.open(PAPER);
            desk.draw(w, (300, 200));
            let window = desk
                .data
                .state
                .space
                .elements()
                .last()
                .cloned()
                .expect("a window");
            desk.data.state.space.map_element(window, at, true);
            w
        })
        .collect()
}

/// Film a change of style until `stop`, or until the new picture stands without
/// the copies. Each window repaints `late` ms after it was told. `None` when the machine stood still for longer
/// than the windows have, so that the film says nothing about the Core.
fn change(
    desk: &mut Desk,
    windows: &[usize],
    late: &[u64],
    dark: bool,
    stop: impl Fn(&[Vec<u8>]) -> bool,
) -> Option<Vec<Vec<Vec<u8>>>> {
    let ready = desk.data.state.switch_style(dark);
    let start = Instant::now();
    let mut told = None;
    let mut painted = vec![false; windows.len()];
    let mut film = Vec::new();
    let mut last = start;
    let mut plain = 0;
    while plain < 5 {
        assert!(start.elapsed().as_secs() < 10, "the change never ends");
        let now = Instant::now();
        // The fade begins after 70 ms without a new picture. A stall while it
        // runs would skip its frames.
        let stalled = now.duration_since(last) > Duration::from_millis(65);
        if stalled && (painted.contains(&false) || desk.data.state.style_fade.covered() > 0) {
            eprintln!("stalled");
            return None;
        }
        last = now;
        let next = now + Duration::from_millis(8);
        if told.is_none() && ready.try_recv().is_ok() {
            told = Some(Instant::now());
        }
        for (i, w) in windows.iter().enumerate() {
            if !painted[i] && told.is_some_and(|t| t.elapsed().as_millis() as u64 >= late[i]) {
                painted[i] = true;
                desk.recolor(*w, if dark { INK } else { PAPER });
            }
        }
        film.push(desk.styled());
        let copies = desk.data.state.style_fade.covered() > 0;
        plain = if painted.contains(&false) || copies {
            0
        } else {
            plain + 1
        };
        if film.last().is_some_and(|f| stop(f)) {
            break;
        }
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    assert!(told.is_some(), "nobody was told to change");
    Some(film)
}

/// Run `film` until it gets through without a stall.
fn steady(film: impl Fn() -> Option<()>) {
    for _ in 0..10 {
        if film().is_some() {
            return;
        }
    }
    eprintln!("not checked: this machine is too busy to film a fade");
}

/// The apps repaint one after the other. On the screens everything changes
/// together and no pixel jumps, on every screen and in every frame.
#[test]
fn a_change_of_style_fades_every_screen_at_once() {
    steady(film_one_change);
}

fn film_one_change() -> Option<()> {
    let Some(mut desk) = Desk::new("chill") else {
        return Some(());
    };
    let windows = lit(&mut desk);
    desk.settle();
    desk.data.state.overview.dark = false;
    let light = desk.styled();
    let film = change(&mut desk, &windows, &[15, 60, 100], true, |_| false)?;
    let dark = film.last().unwrap();
    let mut last = vec![0.; 3];
    let mut between = 0;
    for frame in &film {
        let now = progress(&light, dark, frame);
        for (now, last) in now.iter().zip(&last) {
            assert!(now + 0.03 >= *last, "back from {last} to {now}");
        }
        between += usize::from(now.iter().all(|t| (0.04..0.96).contains(t)));
        last = now;
    }
    assert!(between >= 2, "no fade between the styles: {between}");
    assert!(desk.data.state.overview.dark);
    assert_eq!(
        desk.data.state.style_fade.covered(),
        0,
        "the copies are gone"
    );
    Some(())
}

/// Back again in the middle of the fade: it goes on from what is shown.
#[test]
fn a_second_change_of_style_goes_on_from_the_shown_picture() {
    steady(film_two_changes);
}

fn film_two_changes() -> Option<()> {
    let Some(mut desk) = Desk::new("chill") else {
        return Some(());
    };
    let windows = lit(&mut desk);
    desk.settle();
    desk.data.state.overview.dark = false;
    let light = desk.styled();
    let full = change(&mut desk, &windows, &[10, 20, 30], true, |_| false)?;
    let dark = full.last().unwrap().clone();
    change(&mut desk, &windows, &[10, 20, 30], false, |_| false)?;
    let begun = |f: &[Vec<u8>]| spread(&light, &dark, f).iter().all(|t| t.1 > 0.05);
    let there = change(&mut desk, &windows, &[10, 20, 30], true, begun)?;
    let turn = progress(&light, &dark, there.last().unwrap());
    let back = change(&mut desk, &windows, &[10, 20, 30], false, |_| false)?;
    let first = progress(&light, &dark, &back[0]);
    for (turn, first) in turn.iter().zip(&first) {
        assert!((0.02..0.98).contains(turn), "not in mid fade: {turn}");
        // The old fade runs on until the copy is taken.
        assert!(first + 0.03 >= *turn, "jumped back from {turn} to {first}");
        assert!(*first < 1.0, "jumped to the end");
    }
    let mut last = vec![1.1; 3];
    for frame in &back[1..] {
        let now = progress(&light, &dark, frame);
        for (now, last) in now.iter().zip(&last) {
            assert!(now - 0.03 <= *last, "forward again from {last} to {now}");
        }
        last = now;
    }
    assert!(apart(&light, back.last().unwrap()) <= 2, "light again");
    assert_eq!(desk.data.state.style_fade.covered(), 0);
    Some(())
}

/// No copy, and no waiting, where one would be wrong.
#[test]
fn a_change_of_style_is_plain_without_motion_and_behind_the_lock() {
    let Some(mut desk) = Desk::new("chill") else {
        return;
    };
    desk.data.state.overview.dark = false;
    desk.data.state.reduced_animations = true;
    assert!(desk.data.state.switch_style(true).try_recv().is_ok());
    assert!(desk.data.state.overview.dark);
    desk.data.state.reduced_animations = false;
    // The lock comes while the copies are taken: gone at once, nobody waits.
    let ready = desk.data.state.switch_style(false);
    desk.styled();
    assert!(ready.try_recv().is_err());
    assert_eq!(desk.data.state.style_fade.covered(), 3);
    desk.data.state.end_style_fade();
    assert!(ready.try_recv().is_ok());
    assert_eq!(desk.data.state.style_fade.covered(), 0);
    assert!(!desk.data.state.overview.dark);
    // The lock comes while the copies cover the screens.
    let ready = desk.data.state.switch_style(true);
    desk.styled();
    let start = Instant::now();
    while ready.try_recv().is_err() {
        assert!(start.elapsed() < Duration::from_millis(300));
        desk.pump();
    }
    assert!(desk.data.state.style_fade.holds());
    desk.data.state.end_style_fade();
    assert!(!desk.data.state.style_fade.holds());
    assert_eq!(desk.data.state.style_fade.covered(), 0);
    desk.data.state.overview.dark = false;
    // A change that can't fade takes the copies of the one before away, also
    // when the style stays. The screens are drawn again.
    let ready = desk.data.state.switch_style(true);
    desk.styled();
    while ready.try_recv().is_err() {
        desk.pump();
    }
    assert_eq!(desk.data.state.style_fade.covered(), 3);
    desk.data.state.reduced_animations = true;
    desk.data.state.dirty_all = false;
    let (reply, ready) = async_channel::bounded(1);
    desk.data.state.fade_look_for(reply);
    assert!(ready.try_recv().is_ok());
    assert_eq!(desk.data.state.style_fade.covered(), 0);
    assert!(desk.data.state.dirty_all);
    assert!(!desk.data.state.style_fade.waits_for_a_timer());
    desk.data.state.reduced_animations = false;
    desk.data.state.overview.dark = false;
    // Screens that paint nothing do not hold the change up for long.
    let ready = desk.data.state.switch_style(true);
    let start = Instant::now();
    while ready.try_recv().is_err() {
        assert!(start.elapsed() < Duration::from_millis(300));
        desk.pump();
        std::thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(desk.data.state.style_fade.covered(), 0);
}

/// The new style is there and its wallpaper comes late: it fades in too.
#[test]
fn a_late_wallpaper_gets_a_fade_of_its_own() {
    let Some(mut desk) = Desk::new("chill") else {
        return;
    };
    desk.data.state.overview.dark = false;
    let ready = desk.data.state.switch_style(true);
    let start = Instant::now();
    while ready.try_recv().is_err() {
        assert!(start.elapsed() < Duration::from_millis(900));
        desk.styled();
    }
    while desk.data.state.style_fade.holds() {
        assert!(start.elapsed() < Duration::from_millis(900));
        desk.styled();
    }
    let (reply, ready) = async_channel::bounded(1);
    desk.data.state.fade_wallpaper_for(reply);
    assert!(ready.try_recv().is_err(), "the copies come first");
    let start = Instant::now();
    while ready.is_empty() {
        assert!(start.elapsed() < Duration::from_millis(900));
        desk.styled();
    }
    assert_eq!(desk.data.state.style_fade.covered(), 3);
    assert_eq!(
        desk.data.state.style_fade.hold_limits(),
        Some((Duration::from_millis(110), Duration::from_millis(250)))
    );
    assert!(desk.data.state.overview.dark, "the style stays");
}

/// A new accent color: the style stays, and the copies stay until the shell has
/// read config.json again.
#[test]
fn a_new_accent_color_fades_without_a_change_of_style() {
    let Some(mut desk) = Desk::new("chill") else {
        return;
    };
    desk.data.state.overview.dark = true;
    // The first picture also starts the graphics code, which takes long on a busy
    // computer.
    desk.styled();
    let (reply, ready) = async_channel::bounded(4);
    desk.data.state.fade_look_for(reply.clone());
    // A second color while the copies are taken waits for the same ones.
    desk.data.state.fade_look_for(reply);
    assert!(ready.try_recv().is_err(), "the copies come first");
    let start = Instant::now();
    // The answer comes somewhere in the last of these pictures.
    let mut held = start;
    while ready.len() < 2 {
        assert!(start.elapsed() < Duration::from_millis(900));
        held = Instant::now();
        desk.styled();
    }
    assert!(desk.data.state.overview.dark);
    assert_eq!(desk.data.state.style_fade.covered(), 3);
    while desk.data.state.style_fade.holds() {
        assert!(held.elapsed() < Duration::from_millis(900));
        desk.styled();
        std::thread::sleep(Duration::from_millis(4));
    }
    assert!(held.elapsed() >= Duration::from_millis(200), "too early");
    while desk.data.state.style_fade.covered() > 0 {
        assert!(held.elapsed() < Duration::from_millis(3000));
        desk.styled();
        std::thread::sleep(Duration::from_millis(4));
    }
    // The next change of style waits no longer than usual.
    let told = desk.data.state.switch_style(false);
    while told.try_recv().is_err() {
        desk.styled();
    }
    let hold = desk.data.state.style_fade.hold_limits().unwrap();
    assert_eq!(hold.0, Duration::from_millis(110));
}

/// A game or a film keeps its screen to itself, and the microphone's sign is
/// never behind a copy that does not show it.
#[test]
fn a_fullscreen_window_and_the_microphone_sign_stay_uncovered() {
    let Some(mut desk) = Desk::new("chill") else {
        return;
    };
    let w = desk.open(PAPER);
    desk.draw(w, (300, 200));
    desk.windows[w].2.set_fullscreen(None);
    desk.pump();
    desk.draw(w, (640, 400));
    desk.pump();
    let full: Vec<_> = desk
        .screens
        .iter()
        .filter(|s| crate::barhide::hidden(&desk.data.state, &s.output) > 0.)
        .map(|s| s.output.clone())
        .collect();
    assert_eq!(full.len(), 1, "one screen is fullscreen");
    desk.data.state.overview.dark = false;
    let _ready = desk.data.state.switch_style(true);
    desk.styled();
    assert_eq!(desk.data.state.style_fade.covered(), 2);
    let s = desk.screens.iter().find(|s| s.output != full[0]).unwrap();
    let mut elements: Vec<crate::winit::WinitSceneElements> = Vec::new();
    desk.data
        .state
        .paint_style_fade(&mut desk.renderer, &s.output, &mut elements, 0, true);
    assert!(elements.is_empty(), "the copy gives way to the sign");
    assert_eq!(desk.data.state.style_fade.covered(), 1);
}

/// Graphics memory of this process in MiB, from the driver's own count.
fn graphics_memory() -> f64 {
    let mut clients = std::collections::HashMap::new();
    for f in std::fs::read_dir("/proc/self/fdinfo").unwrap().flatten() {
        let text = std::fs::read_to_string(f.path()).unwrap_or_default();
        let value = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(key))
                .map(|v| v.trim().to_owned())
        };
        let Some(id) = value("drm-client-id:") else {
            continue;
        };
        let kib: f64 = ["drm-memory-vram:", "drm-memory-gtt:"]
            .iter()
            .filter_map(|k| value(k)?.split_whitespace().next()?.parse::<f64>().ok())
            .sum();
        clients.insert(id, kib);
    }
    clients.values().sum::<f64>() / 1024.
}

/// Frame times and graphics memory around a change of style on three screens of
/// 2560 x 1440, 3840 x 2160 and 1920 x 1080. Run it on the GPU:
/// `gpu-lock cargo test --release --lib what_a_change_of_style_costs -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn what_a_change_of_style_costs() {
    use smithay::backend::renderer::Renderer;
    let Some(mut desk) = Desk::sized("chill", [(2560, 1440), (3840, 2160), (1920, 1080)]) else {
        return;
    };
    let windows = lit(&mut desk);
    desk.data.state.overview.dark = false;
    let mut rows: Vec<(&str, [f64; 3], f64, usize)> = Vec::new();
    let start = Instant::now();
    let mut ready = None;
    let mut told = None;
    while start.elapsed() < Duration::from_millis(2600) {
        let next = Instant::now() + Duration::from_millis(16);
        if start.elapsed() > Duration::from_millis(1000) && ready.is_none() {
            ready = Some(desk.data.state.switch_style(true));
        }
        desk.pump();
        if told.is_none() && ready.as_ref().is_some_and(|r| r.try_recv().is_ok()) {
            told = Some(start.elapsed());
            for w in &windows {
                desk.recolor(*w, INK);
            }
        }
        let fade = &desk.data.state.style_fade;
        let phase = match (ready.is_some(), fade.covered(), fade.holds()) {
            (false, ..) => "before",
            (true, 0, _) if told.is_none() => "copy",
            (true, 0, _) => "after",
            (true, _, true) => "hold",
            _ => "fade",
        };
        let mut times = [0.; 3];
        for (s, time) in desk.screens.iter_mut().zip(&mut times) {
            let state = &mut desk.data.state;
            let r = &mut desk.renderer;
            let began = Instant::now();
            let mut elements: Vec<crate::winit::WinitSceneElements> =
                crate::scene::scene_elements(state, r, &s.output, crate::scene::ScenePass::Primary)
                    .into_iter()
                    .map(Into::into)
                    .collect();
            state.paint_style_fade(r, &s.output, &mut elements, 0, false);
            // As the blur pass does in every frame of a backend.
            crate::blur::clean_dropped(state, Some(&mut *r));
            let mut target = r.bind(&mut s.texture).unwrap();
            let done = s
                .tracker
                .render_output(r, &mut target, 1, &elements, [0.1, 0.1, 0.1, 1.0])
                .unwrap();
            r.wait(&done.sync).unwrap();
            done.sync.wait().unwrap();
            *time = began.elapsed().as_secs_f64() * 1000.;
        }
        rows.push((
            phase,
            times,
            graphics_memory(),
            desk.data.state.style_fade.covered(),
        ));
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    println!("phase   frames  median ms per screen   worst ms per screen    graphics memory");
    for phase in ["before", "copy", "hold", "fade", "after"] {
        let of: Vec<_> = rows.iter().filter(|r| r.0 == phase).collect();
        let column = |i: usize| {
            let mut v: Vec<f64> = of.iter().map(|r| r.1[i]).collect();
            v.sort_by(f64::total_cmp);
            (
                v.get(v.len() / 2).copied().unwrap_or_default(),
                v.last().copied().unwrap_or_default(),
            )
        };
        let [a, b, c] = [column(0), column(1), column(2)];
        println!(
            "{phase:7} {:5}  {:5.2} {:5.2} {:5.2}     {:5.2} {:5.2} {:5.2}     {:.1} MiB",
            of.len(),
            a.0,
            b.0,
            c.0,
            a.1,
            b.1,
            c.1,
            of.last().map_or(0., |r| r.2)
        );
    }
    assert_eq!(rows.last().unwrap().3, 0);
}

/// Another program writes the setting over and over. The copies must not stand
/// in front of the live windows for as long as that lasts.
#[test]
fn a_style_that_keeps_changing_does_not_hold_an_old_picture() {
    let Some(mut desk) = Desk::new("chill") else {
        return;
    };
    lit(&mut desk);
    desk.settle();
    desk.data.state.overview.dark = false;
    desk.data.state.style_fade.known = true;
    let start = Instant::now();
    let (mut dark, mut last) = (false, None::<Instant>);
    let (mut covered, mut live) = (0, 0);
    while start.elapsed() < Duration::from_secs(4) {
        if last.is_none_or(|l| l.elapsed() >= Duration::from_millis(180)) {
            last = Some(Instant::now());
            dark = !dark;
            desk.data.state.style_changed(dark);
        }
        desk.styled();
        if desk.data.state.style_fade.covered() > 0 {
            covered += 1;
        } else {
            live += 1;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    assert!(covered > 0, "the first changes fade");
    assert!(live * 5 > covered, "{live} live frames, {covered} covered");
}

/// The outline of a dialog that somebody waits for shows on a light and on a dark window, and
/// is gone after its time. Without animations it stands still.
#[test]
fn a_dialog_is_outlined_and_then_not() {
    let Some(mut desk) = Desk::new("floating") else {
        return;
    };
    let w = desk.open(INK);
    desk.draw(w, (300, 200));
    desk.pump();
    let window = desk.data.state.space.elements().next().unwrap().clone();
    // The largest difference to `ground`, `ran` ms into the flash.
    let began = std::time::Instant::now();
    let contrast = |desk: &mut Desk, ground: f32, ran: u64| {
        let at = began + Duration::from_millis(ran);
        let mut most = 0;
        for s in &mut desk.screens {
            let state = &mut desk.data.state;
            let r = &mut desk.renderer;
            let scale = s.output.current_scale().fractional_scale();
            let elements: Vec<crate::winit::WinitSceneElements> =
                crate::dialogs::elements_at(state, r, &s.output, scale, at)
                    .into_iter()
                    .map(crate::winit::WinitSceneElements::Snap)
                    .collect();
            let size = s.output.current_mode().unwrap().size;
            let mut target = r.bind(&mut s.texture).unwrap();
            let clear = [ground, ground, ground, 1.0];
            let mut tracker =
                smithay::backend::renderer::damage::OutputDamageTracker::from_output(&s.output);
            tracker
                .render_output(r, &mut target, 0, &elements, clear)
                .unwrap();
            let all = Rectangle::from_size((size.w, size.h).into());
            let map = r.copy_framebuffer(&target, all, Fourcc::Abgr8888).unwrap();
            let bright = (ground * 255.0).round() as u8;
            for px in r.map_texture(&map).unwrap().chunks_exact(4) {
                most = most.max(px[..3].iter().map(|c| c.abs_diff(bright)).max().unwrap());
            }
        }
        most
    };
    for calm in [false, true] {
        desk.data.state.reduced_animations = calm;
        for ground in [0.0, 1.0, 0.5] {
            let case = format!("calm {calm}, on {ground}");
            assert_eq!(contrast(&mut desk, ground, 0), 0, "{case}");
            desk.data.state.flash(&window);
            assert!(contrast(&mut desk, ground, 0) < 90 || calm, "{case}");
            for ran in [90, 390] {
                let shown = contrast(&mut desk, ground, ran);
                assert!(shown > 90, "{case}, {ran}: {shown}");
            }
            let between = contrast(&mut desk, ground, 290);
            assert_eq!(calm, between > 90, "{case}: {between}");
            let half = began + Duration::from_millis(290);
            assert!(desk.data.state.flash_running_at(half));
            let over = if calm { 910 } else { 610 };
            assert_eq!(contrast(&mut desk, ground, over), 0, "{case}");
            assert!(!desk.data.state.flash_running(), "{case}");
            desk.data.state.flash_rested();
        }
    }
    // One that is not to be seen waits, but not for ever.
    desk.data.state.flash(&window);
    let now = std::time::Instant::now();
    assert!(desk.data.state.flash_running_at(now));
    let late = now + Duration::from_millis(2100);
    assert!(!desk.data.state.flash_running_at(late));
    // Its window goes out of sight while it runs. It ends all the same, with one more picture
    // that has no outline, and the next one can come.
    for calm in [false, true] {
        desk.data.state.reduced_animations = calm;
        desk.data.state.flash_rested();
        desk.data.state.flash(&window);
        contrast(&mut desk, 0.0, 100);
        assert!(desk.data.state.minimize_window(&window));
        let after = |ran| began + Duration::from_millis(ran);
        assert_eq!(contrast(&mut desk, 0.0, 300), 0);
        assert!(desk.data.state.flash_running_at(after(300)));
        assert!(desk.data.state.flash_running_at(after(1010)));
        assert!(!desk.data.state.flash_running_at(after(1010)));
        let id = crate::layout::window_state(&window).unwrap().id;
        assert!(desk.data.state.restore_window_by_id(id as u32));
        assert_eq!(contrast(&mut desk, 0.0, 1020), 0);
    }
}

/// Force close marks the window under the pointer, takes the click away from it
/// and lets go after one choice. The windows here belong to the test itself, so
/// nothing can be ended.
#[test]
fn force_close_marks_one_window_and_keeps_the_click() {
    use smithay::backend::input::ButtonState;
    use smithay::input::pointer::{ButtonEvent, MotionEvent};
    use smithay::utils::SERIAL_COUNTER;
    let Some(mut desk) = Desk::new("floating") else {
        return;
    };
    desk.data.state.overview.dark = true;
    let w = desk.open(INK);
    desk.draw(w, (300, 200));
    desk.pump();
    let state = &mut desk.data.state;
    let window = state.space.elements().next().unwrap().clone();
    let rect = state.space.element_geometry(&window).unwrap();
    let inside = (rect.loc + rect.size.downscale(2).to_point()).to_f64();
    let outside = (rect.loc - smithay::utils::Point::from((10, 10))).to_f64();
    let go = |state: &mut WorkspaceCore, location| {
        let pointer = state.seat.get_pointer().unwrap();
        let under = state.pointer_surface_under(location);
        let serial = SERIAL_COUNTER.next_serial();
        let time = 1;
        pointer.motion(
            state,
            under,
            &MotionEvent {
                location,
                serial,
                time,
            },
        );
        pointer.frame(state);
    };
    let press = |state: &mut WorkspaceCore, button| {
        let pointer = state.seat.get_pointer().unwrap();
        state.rio.held.push(("mouse".into(), button));
        let event = ButtonEvent {
            button,
            state: ButtonState::Pressed,
            serial: SERIAL_COUNTER.next_serial(),
            time: 1,
        };
        pointer.button(state, &event);
        pointer.frame(state);
    };
    // The brightest red on any screen.
    let red = |desk: &mut Desk| {
        desk.pump();
        let mut most = 0;
        for s in &mut desk.screens {
            let state = &mut desk.data.state;
            let r = &mut desk.renderer;
            let scale = s.output.current_scale().fractional_scale();
            let mut elements: Vec<crate::winit::WinitSceneElements> =
                crate::forceclose::elements(state, r, &s.output, scale)
                    .into_iter()
                    .map(crate::winit::WinitSceneElements::Snap)
                    .collect();
            elements.extend(
                crate::scene::scene_elements(state, r, &s.output, crate::scene::ScenePass::Primary)
                    .into_iter()
                    .map(Into::into),
            );
            let size = s.output.current_mode().unwrap().size;
            let mut target = r.bind(&mut s.texture).unwrap();
            s.tracker
                .render_output(r, &mut target, 0, &elements, [0.1, 0.1, 0.1, 1.0])
                .unwrap();
            let all = Rectangle::from_size((size.w, size.h).into());
            let map = r.copy_framebuffer(&target, all, Fourcc::Abgr8888).unwrap();
            for px in r.map_texture(&map).unwrap().chunks_exact(4) {
                most = most.max(px[0].saturating_sub(px[1].max(px[2])));
            }
        }
        most
    };
    go(&mut desk.data.state, outside);
    assert_eq!(red(&mut desk), 0);
    let (reply, name) = async_channel::bounded(1);
    desk.data.state.force_close_start(Some(reply));
    let state = &mut desk.data.state;
    assert!(state.force_close.active());
    assert_eq!(red(&mut desk), 0, "nothing under the pointer");
    go(&mut desk.data.state, inside);
    assert!(red(&mut desk) > 120, "the window is marked");
    let pointer = desk.data.state.seat.get_pointer().unwrap();
    assert!(pointer.current_focus().is_none(), "the app sees no pointer");
    // The second press of a double click on the bar does not count.
    // Drawing above can take longer than a double click.
    desk.data.state.force_close.since = Some(Instant::now());
    press(&mut desk.data.state, 0x110);
    assert!(desk.data.state.force_close.active());
    std::thread::sleep(Duration::from_millis(260));
    press(&mut desk.data.state, 0x110);
    let state = &mut desk.data.state;
    assert!(!state.force_close.active() && !state.rio_interaction_active());
    assert!(state.swallowed_buttons.contains(&("mouse".into(), 0x110)));
    assert!(!pointer.is_grabbed());
    let told = Instant::now();
    while name.is_empty() && told.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(name.try_recv().as_deref(), Ok(""), "the test is not an app");
    assert_eq!(red(&mut desk), 0);

    // Escape, another button and the desktop cancel.
    for way in 0..3 {
        let (reply, name) = async_channel::bounded(1);
        let state = &mut desk.data.state;
        go(state, inside);
        state.force_close_start(Some(reply));
        std::thread::sleep(Duration::from_millis(260));
        match way {
            0 => state.rio_cancel(),
            1 => press(state, 0x111),
            _ => {
                go(state, outside);
                press(state, 0x110);
            }
        }
        assert!(!state.force_close.active() && !pointer.is_grabbed());
        assert!(name.is_closed() && name.is_empty());
        assert!(smithay::utils::IsAlive::alive(&window));
    }
}

/// A missing wallpaper has the same colour on the desktop and in the overview,
/// and a change of style repaints all of it.
#[test]
fn a_bare_desktop_keeps_its_color_in_the_overview() {
    let Some(mut desk) = Desk::new("floating") else {
        return;
    };
    for (dark, color) in [(true, [27, 29, 34]), (false, [215, 218, 222])] {
        desk.data.state.overview.dark = dark;
        for overview in [false, true, false] {
            desk.data.state.set_overview(overview, false);
            desk.frame(Instant::now());
            for s in &mut desk.screens {
                let size = s.output.current_mode().unwrap().size;
                let target = desk.renderer.bind(&mut s.texture).unwrap();
                // The middle of the overview's card, and a corner of the desktop.
                let mut spots = vec![(size.w / 2, size.h * 2 / 3)];
                if !overview {
                    spots.extend([(0, 0), (size.w - 1, size.h - 1)]);
                }
                for at in spots {
                    let at = Rectangle::new(at.into(), (1, 1).into());
                    let map = desk
                        .renderer
                        .copy_framebuffer(&target, at, Fourcc::Abgr8888)
                        .unwrap();
                    let px = desk.renderer.map_texture(&map).unwrap()[..3].to_vec();
                    for (got, want) in px.iter().zip(color) {
                        assert!(
                            got.abs_diff(want) <= 1,
                            "{px:?} instead of {color:?}, overview {overview}"
                        );
                    }
                }
            }
        }
    }
}

/// The width, the height and the pixels of what an app draws.
type Picture = (i32, i32, Vec<u8>);

/// A dark app of `size` with corners of `radius` and its own shadow around it, `margin` wide.
/// The shadow gets weaker with the distance from the app's edge.
fn app_with_shadow(size: (i32, i32), margin: i32, radius: f32) -> Picture {
    let (w, h) = (size.0 + 2 * margin, size.1 + 2 * margin);
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
        // How far outside of the round rectangle this pixel is.
        let side = |at: i32, len: i32| {
            (at as f32 + 0.5 - margin as f32 - len as f32 / 2.0).abs() - len as f32 / 2.0 + radius
        };
        let (dx, dy) = (side(x, size.0), side(y, size.1));
        let out = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
        let body = (0.5 - out).clamp(0.0, 1.0);
        let shadow = 0.5 * (-out.max(0.0) / 6.0).exp();
        let ink = (body * 60.0).round() as u8;
        let alpha = ((body + shadow * (1.0 - body)) * 255.0).round() as u8;
        pixels.extend([ink, ink, ink, alpha]);
    }
    (w, h, pixels)
}

/// A see-through app of 300 by 200 without a shadow. Around these points, counted from each
/// corner, it has a letter.
fn glass_app(letters: &[(i32, i32)]) -> Picture {
    let mut pixels = Vec::new();
    for (y, x) in (0..200).flat_map(|y| (0..300).map(move |x| (y, x))) {
        let (x, y) = (x.min(299 - x), y.min(199 - y));
        let letter = |(a, b): &(i32, i32)| (x - a).abs() < 3 && (y - b).abs() < 3;
        pixels.extend(if letters.iter().any(letter) {
            [60, 60, 60, 255]
        } else {
            [42, 42, 42, 180]
        });
    }
    (300, 200, pixels)
}

impl Desk {
    /// A desktop in the light style without motion.
    fn light() -> Option<Self> {
        let mut desk = Self::new("floating")?;
        desk.data.state.reduced_animations = true;
        desk.data.state.overview.dark = false;
        Some(desk)
    }

    /// Give a surface this picture, and say that these parts of it are new.
    fn paint(&self, surface: &WlSurface, picture: &Picture, new: &[(i32, i32, i32, i32)]) {
        let (w, h, pixels) = picture;
        let q = self.queue.handle();
        let file = std::fs::File::from(memfd_create("pixels", MemfdFlags::CLOEXEC).unwrap());
        std::io::Write::write_all(&mut &file, pixels).unwrap();
        let shm = self.app.shm.as_ref().unwrap();
        let pool = shm.create_pool(file.as_fd(), pixels.len() as i32, &q, ());
        let buffer = pool.create_buffer(0, *w, *h, 4 * w, wl_shm::Format::Argb8888, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        for (x, y, w, h) in new {
            surface.damage(*x, *y, *w, *h);
        }
        surface.commit();
    }

    /// A window with this picture at `at`. `margin` of it on every side is shadow.
    fn place(&mut self, at: (i32, i32), margin: i32, picture: &Picture) -> usize {
        let slot = self.open(PAPER);
        let (surface, xdg, ..) = &self.windows[slot];
        let (w, h, _) = *picture;
        xdg.set_window_geometry(margin, margin, w - 2 * margin, h - 2 * margin);
        self.paint(surface, picture, &[(0, 0, w, h)]);
        self.pump();
        let space = &mut self.data.state.space;
        let window = space.elements().last().cloned().unwrap();
        space.map_element(window, at, true);
        slot
    }

    /// One more surface of this window, at `at` from its corner, above or below its own.
    fn part(&mut self, slot: usize, at: (i32, i32), below: bool, picture: &Picture) {
        let q = self.queue.handle();
        let window = self.windows[slot].0.clone();
        let surface = self.app.compositor.as_ref().unwrap().create_surface(&q, ());
        let parts = self.app.subcompositor.as_ref().unwrap();
        let part = parts.get_subsurface(&surface, &window, &q, ());
        part.set_position(at.0, at.1);
        if below {
            part.place_below(&window);
        }
        self.paint(&surface, picture, &[(0, 0, picture.0, picture.1)]);
        window.commit();
        self.pump();
    }

    /// Each screen with an app at 60, 60 on it.
    fn with(app: impl Fn(&mut Self, (i32, i32))) -> Option<Vec<Vec<u8>>> {
        let mut desk = Self::light()?;
        for screen in 0..3 {
            app(&mut desk, (640 * screen + 60, 60));
        }
        desk.styled();
        Some(desk.styled())
    }

    /// The same with this app of 300 by 200.
    fn with_app(margin: i32, radius: f32) -> Option<Vec<Vec<u8>>> {
        let app = app_with_shadow((300, 200), margin, radius);
        Self::with(|desk, at| {
            desk.place(at, margin, &app);
        })
    }
}

/// The pixels beside the rounded corners of the app in [`Desk::with`] on the screen with
/// this scale, and how far outside of the arc each one is.
fn beside_the_corners(scale: f32) -> Vec<(usize, f32)> {
    let [x0, y0, x1, y1, r] = [60., 60., 360., 260., 12.].map(|v| v * scale);
    let (w, h) = ((640. * scale) as usize, (400. * scale) as usize);
    let mut all = Vec::new();
    for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let (cx, cy) = (px.clamp(x0 + r, x1 - r), py.clamp(y0 + r, y1 - r));
        if px != cx && py != cy {
            all.push((y * w + x, (px - cx).hypot(py - cy) - r));
        }
    }
    all
}

/// The shadow an app drew for its square corners goes around the rounded ones, just as if the
/// app had rounded them itself.
#[test]
fn an_apps_shadow_goes_around_the_rounded_corners() {
    let Some(round) = Desk::with_app(30, 12.) else {
        return;
    };
    // Some apps have the shadow in a surface of its own below the window.
    let body = app_with_shadow((300, 200), 0, 0.);
    let mut below = app_with_shadow((300, 200), 30, 0.);
    for px in below.2.chunks_exact_mut(4).filter(|px| px[3] == 255) {
        px.copy_from_slice(&[0, 0, 0, 128]);
    }
    let apart = Desk::with(|desk, at| {
        let slot = desk.place(at, 0, &body);
        desk.part(slot, (-30, -30), true, &below);
    });
    let square = Desk::with_app(30, 0.);
    let nearly = Desk::with_app(30, 8.);
    for (app, shown) in [("square", square), ("nearly", nearly), ("apart", apart)] {
        for ((shown, round), scale) in shown.unwrap().iter().zip(&round).zip([1., 1.25, 1.5]) {
            // Closer to the arc they may differ: at 125 % the app's edge is between two pixels.
            let most = beside_the_corners(scale)
                .into_iter()
                .filter(|(_, out)| *out > 2.5)
                .map(|(at, _)| shown[at].abs_diff(round[at]))
                .max();
            assert!(most <= Some(8), "{app} at {scale}: {most:?}");
        }
    }
}

#[test]
fn an_app_with_rounder_corners_is_shown_as_it_drew_itself() {
    for radius in [20., 34.] {
        let Some(shown) = Desk::with_app(30, radius) else {
            return;
        };
        let (w, _, app) = app_with_shadow((300, 200), 30, radius);
        for (i, px) in app.chunks_exact(4).enumerate() {
            let (x, y) = (30 + i % w as usize, 30 + i / w as usize);
            let own = f32::from(px[1]) + 218. * (1. - f32::from(px[3]) / 255.);
            let got = shown[0][y * 640 + x];
            assert!(
                got.abs_diff(own.round() as u8) <= 1,
                "{got} for {own} at {x}, {y} with {radius}"
            );
        }
    }
}

/// Also when the window is see-through and there are letters where the shader looks.
#[test]
fn a_rounded_corner_without_a_shadow_shows_the_desktop() {
    let (inside, top, left) = ((12, 12), (36, 1), (1, 36));
    let mut apps = vec![app_with_shadow((300, 200), 0, 0.)];
    for letters in [[inside, top], [inside, left], [top, left]] {
        apps.push(glass_app(&letters));
    }
    for (i, app) in apps.iter().enumerate() {
        let Some(shown) = Desk::with(|desk, at| {
            desk.place(at, 0, app);
        }) else {
            return;
        };
        for (shown, scale) in shown.iter().zip([1., 1.25, 1.5]) {
            for (at, out) in beside_the_corners(scale) {
                assert!(
                    out < 1. || shown[at].abs_diff(218) <= 1,
                    "{} at {scale}, app {i}",
                    shown[at]
                );
            }
        }
    }
}

/// A menu that hangs over the corner of its window, or a strip of the shadow, is not smeared
/// around the arc.
#[test]
fn a_part_of_a_window_keeps_its_pixels_beside_the_window() {
    let shade = |x: i32, y: i32| (40 + 3 * (x % 16) + 5 * (y % 16)) as u8;
    let pixels = (0..80 * 80).flat_map(|i| {
        let shade = shade(i % 80, i / 80);
        [shade, shade, shade, 255]
    });
    let menu = (80, 80, pixels.collect());
    let body = app_with_shadow((300, 200), 0, 0.);
    let Some(shown) = Desk::with(|desk, at| {
        let slot = desk.place(at, 0, &body);
        desk.part(slot, (260, 160), false, &menu);
    }) else {
        return;
    };
    for (y, x) in (0..80).flat_map(|y| (0..80).map(move |x| (y, x))) {
        let got = shown[0][((220 + y) * 640 + 320 + x) as usize];
        if x >= 40 || y >= 40 {
            assert_eq!(got, shade(x, y), "at {x}, {y}");
        } else if x == 39 && y == 39 {
            assert_eq!(got, 218, "the corner of the window");
        }
    }
}

/// A commit that says it changed only pixels beside a corner changes the corner too.
#[test]
fn a_corner_follows_the_pixels_beside_it() {
    let active = app_with_shadow((300, 200), 30, 0.);
    let mut idle = active.clone();
    for px in idle.2.chunks_exact_mut(4).filter(|px| px[3] < 255) {
        px[3] /= 3;
    }
    let shadow = [
        (0, 0, 360, 30),
        (0, 230, 360, 30),
        (0, 30, 30, 200),
        (330, 30, 30, 200),
    ];
    // The last letter that keeps the shader from taking the corner for one the app rounded.
    let (inside, top, left) = ((12, 12), (36, 1), (1, 36));
    let two = glass_app(&[inside, left]);
    let three = glass_app(&[inside, left, top]);
    let letter = [
        (33, 0, 6, 4),
        (261, 0, 6, 4),
        (33, 196, 6, 4),
        (261, 196, 6, 4),
    ];
    for (name, margin, before, after, new) in [
        ("shadow", 30, &active, &idle, &shadow),
        ("letter", 0, &two, &three, &letter),
    ] {
        let Some(mut desk) = Desk::light() else {
            return;
        };
        let slots = [0, 1, 2].map(|screen| desk.place((640 * screen + 60, 60), margin, before));
        desk.styled();
        let old = desk.styled();
        for slot in slots {
            desk.paint(&desk.windows[slot].0, after, new);
        }
        let shown = desk.styled();
        let fresh = Desk::with(|desk, at| {
            desk.place(at, margin, after);
        });
        let fresh = fresh.unwrap();
        for (i, scale) in [1., 1.25, 1.5].into_iter().enumerate() {
            let most = |shown: &[Vec<u8>]| {
                let corners = beside_the_corners(scale).into_iter();
                corners
                    .map(|(at, _)| shown[i][at].abs_diff(fresh[i][at]))
                    .max()
            };
            assert!(most(&old) > Some(20), "{name} at {scale}: nothing to see");
            assert!(most(&shown) <= Some(1), "{name} at {scale}");
        }
    }
}

/// The far corners of a wide window are as round as those of a narrow one.
#[test]
fn a_wide_window_has_the_same_corners() {
    let right_edge_at_360 = |width: i32| {
        let mut desk = Desk::light()?;
        let app = app_with_shadow((width, 200), 0, 0.);
        desk.place((360 - width, 60), 0, &app);
        desk.styled();
        Some(desk.styled().swap_remove(0))
    };
    let Some(narrow) = right_edge_at_360(300) else {
        return;
    };
    let wide = right_edge_at_360(2400).unwrap();
    for (at, _) in beside_the_corners(1.) {
        let (a, b) = (narrow[at], wide[at]);
        assert!(
            at % 640 < 200 || a.abs_diff(b) <= 4,
            "{b}, not {a} at {}, {}",
            at % 640,
            at / 640
        );
    }
}
