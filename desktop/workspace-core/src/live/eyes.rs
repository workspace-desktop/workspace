//! Render just the granted application trees. No layer surfaces, shell
//! overlays, assistant ink, cursor or trusted UI enter this framebuffer.
use super::{sites::Gate, *};
use crate::{layout, voice::tools::Snapshot};
use smithay::{
    backend::{
        allocator::Fourcc,
        egl::fence::EGLFence,
        renderer::{
            element::{
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                Kind,
            },
            gles::{GlesMapping, GlesRenderer, GlesTexture},
            sync::Fence,
            utils::{draw_render_elements, CommitCounter, RendererSurfaceStateUserData},
            Bind, Color32F, ContextId, ExportMem, Frame, Offscreen, Renderer,
        },
    },
    desktop::Window,
    reexports::wayland_server::{backend::ObjectId, Resource},
    utils::{Logical, Rectangle, Transform},
};
use std::{fs::File, os::fd::OwnedFd};

pub(super) type Rect = Rectangle<i32, Logical>;
type Stamp = Vec<(ObjectId, CommitCounter)>;

#[derive(Clone, PartialEq)]
pub(super) struct Picture {
    pub frame: u64,
    /// Tasks can share a capture. Each gets its own frame number.
    pub capture: u64,
    /// What the app said about its controls in this picture.
    pub seen: Option<controls::bus::Seen>,
    /// When it was taken, on CLOCK_MONOTONIC.
    pub taken: u64,
    pub place: Place,
    pub bounds: Rect,
    pub size: (u32, u32),
    /// The limit that gave this size. A new look at the same place has to
    /// round the same way.
    edge: u32,
    pub windows: Vec<WindowInfo>,
    pub caret: Option<Area>,
    pub revision: u64,
    pub snapshot: Option<Snapshot>,
    pub(super) output: Option<(Output, Rect, Transform, f64)>,
    pub(super) stamp: Stamp,
    pub(super) geometry: Option<controls::Geometry>,
    pub(super) watch: Option<controls::Watch>,
    popup: Option<ObjectId>,
}

pub(super) struct PendingInput {
    pub task: TaskId,
    pub id: u64,
    pub done: async_channel::Receiver<crate::agent::Reply>,
    pub _cancel: Option<UnixStream>,
}

pub(super) const FAST_EDGE: u32 = 1280;
const STRIP: usize = 384 * 1024;

// Smithay keeps the PBO mapped until GlesMapping drops. Copy one bounded
// piece per dispatch, without zeroing or reallocating a full picture.
fn append_strip(staged: &mut Vec<u8>, bytes: &[u8]) -> Result<bool, ()> {
    if staged.is_empty() {
        staged.try_reserve_exact(bytes.len()).map_err(|_| ())?;
    }
    let start = staged.len();
    let end = (start + STRIP).min(bytes.len());
    staged.extend_from_slice(&bytes[start..end]);
    Ok(end == bytes.len())
}

pub(super) struct Readback {
    staged: Vec<u8>,
    pub tasks: Vec<TaskId>,
    picture: Picture,
    context: ContextId<GlesTexture>,
    pixels: GlesMapping,
    fence: EGLFence,
    at_ns: u64,
    started: Instant,
}

type Job = Box<dyn FnOnce() + Send>;
pub(super) type Worker = async_channel::Sender<Job>;

// One picture to seal and one comparison can wait at the same time.
fn worker() -> Option<Worker> {
    let (tx, rx) = async_channel::bounded::<Job>(2);
    std::thread::Builder::new()
        .name("live-frame".into())
        .spawn(move || {
            while let Ok(job) = rx.recv_blocking() {
                job();
            }
            // SAFETY: glibc can release free arenas after the final frame.
            // Keep the trim and its page scans off the compositor thread.
            #[cfg(target_env = "gnu")]
            unsafe {
                libc::malloc_trim(0);
            }
        })
        .ok()?;
    Some(tx)
}

/// A picture that stays in Core until the user agreed to what it shows.
pub(super) struct Waiting {
    pub tasks: Vec<TaskId>,
    pub picture: Picture,
    pub at_ns: u64,
    pub fd: OwnedFd,
}

pub(super) struct Copy {
    pub tasks: Vec<TaskId>,
    picture: Picture,
    at_ns: u64,
    result: async_channel::Receiver<Option<OwnedFd>>,
}

pub(crate) fn allowed(title: &str, app: &str) -> bool {
    let title = title.to_lowercase();
    let app = app.to_ascii_lowercase();
    !crate::magic::protected(&title, &app)
        && ![
            "passwort",
            "kennwort",
            "anmelden",
            "enter password",
            "authentication",
            "sign in",
            "unlock",
            "settings",
            "einstellungen",
        ]
        .iter()
        .any(|s| title.contains(s))
        && ![
            "settings",
            "workspace-lock",
            "workspace-bar",
            "workspace-panel",
            "workspace-notif",
            "keyring",
            "keepass",
            "1password",
            "bitwarden",
        ]
        .iter()
        .any(|s| app.contains(s))
}

impl WorkspaceCore {
    pub(super) fn live_clear(&self) -> bool {
        !self.locked()
            && self.live.settings.real != Real::Nothing
            && self.prompt_child.is_none()
            && self.modal.is_none()
            && self.modal_ns.is_none()
            && self.pending_modal.is_none()
            && self.pending_confirm.is_none()
            && self.dying_prompts.is_empty()
            && self.focused_layer.is_none()
            && self.on_demand_layer.is_none()
            && !self.freeze_grab
            && !self.overview_render_active()
            && !self.switcher.is_open()
            && !self.intro.covers()
            && self.ws_slide.is_none()
            && self.agent_watch.is_none()
            && !self.magic.sheet_open()
            && !self.polish.anim_active(Instant::now())
    }

    pub(super) fn live_source(&self, place: &Place) -> Option<(String, Option<Output>)> {
        match place {
            Place::Hidden { run } => {
                let number = self.shared.agents.live_number(run)?;
                Some((format!("hidden workspace {number}"), None))
            }
            Place::Screen { output } => {
                let o = self.space.outputs().find(|o| o.name() == *output)?;
                self.space.output_geometry(o)?;
                Some((format!("all apps on screen {}", o.name()), Some(o.clone())))
            }
            Place::Window { window } => {
                let (w, _) = self.window_by_id((*window).try_into().ok()?)?;
                let (title, app) = crate::overview::window_metadata(&w);
                if self.live.fields.sensitive(&w)
                    || !allowed(&title, &app)
                    || self.live_gate(place, &described(*window, &title, &app)) == Gate::Never
                    || self.space.element_geometry(&w).is_none()
                {
                    return None;
                }
                let output = self.output_under_window(&w)?;
                Some((
                    format!(
                        "window {window} of {}",
                        app.chars()
                            .filter(|c| !c.is_control())
                            .take(72)
                            .collect::<String>()
                    ),
                    Some(self.space.outputs().find(|o| o.name() == output)?.clone()),
                ))
            }
        }
    }

    pub(super) fn end_feed(&self, grant: &Grant) {
        if let Place::Hidden { run } = &grant.place {
            self.shared.agents.live_watch(run, None);
        }
    }

    pub(super) fn pump_live_eyes(&mut self) {
        let Some(mut s) = self.live.session.take() else {
            return;
        };
        let now = Instant::now();
        let mut next = s.idle;
        let mut ok = s.check_outputs(self).is_ok();
        let mut output = None;
        if ok && s.prompt.is_none() {
            ok = s.hidden_frames(self, &mut next).is_ok();
            if let Some(check) = &mut s.checking {
                next = next.min(now + Duration::from_millis(1));
                // The app can have drawn while it answered.
                check.confirmed();
                let blocked = check.output().is_some() && (!self.live_clear() || s.drawing);
                let answer = if blocked || now >= check.until {
                    Some(false)
                } else {
                    check.answer()
                };
                if std::mem::take(&mut check.again) {
                    if let (Some(g), Now::Hidden(..)) = (s.grants.get(&check.task), &check.now) {
                        if let Place::Hidden { run } = &g.place {
                            self.shared.agents.live_watch(run, Some((g.edge, g.rate)));
                        }
                    }
                }
                if let Some(same) = answer {
                    ok &= s.finish_check(self, same).is_ok();
                } else if check.ready() {
                    output = check.output().map(Output::name);
                }
            } else if self.live_clear() {
                if let Some(copy) = &s.copy {
                    if !copy.result.is_empty() || copy.result.is_closed() {
                        let copy = s.copy.take().unwrap();
                        if let Ok(Some(fd)) = copy.result.try_recv() {
                            ok &= s
                                .publish(self, &copy.tasks, copy.picture, copy.at_ns, fd)
                                .is_ok();
                        } else {
                            s.retry(&copy.tasks);
                        }
                    } else {
                        next = now + Duration::from_millis(2);
                    }
                }
                if let Some(r) = &s.readback {
                    if r.staged.is_empty() && r.started.elapsed() > Duration::from_millis(100) {
                        let expired = s.readback.take().unwrap();
                        s.retry(&expired.tasks);
                        next = next.min(now + Duration::from_millis(2));
                    } else if r.fence.is_signaled() {
                        output = r.picture.output.as_ref().map(|o| o.0.name());
                    } else {
                        next = now + Duration::from_millis(2);
                    }
                } else if s.copy.is_none() {
                    if let Some(g) = s.pending_capture() {
                        if g.next <= now {
                            let name = g.output.as_ref().map(Output::name);
                            match s.pictures.ready(&s.socket) {
                                Ok(true) => output = name,
                                Ok(false) => next = next.min(now + Duration::from_millis(40)),
                                Err(_) => ok = false,
                            }
                        } else {
                            next = next.min(g.next);
                        }
                    }
                }
            } else {
                if let Some(r) = s.readback.take() {
                    s.retry(&r.tasks);
                }
                if let Some(c) = s.copy.take() {
                    s.retry(&c.tasks);
                }
            }
        }
        ok &= s.check_waiting(self).is_ok();
        if let Some(name) = output.filter(|_| ok) {
            self.live.session = Some(s);
            let rendered = if let Some(render) = self.live.nested.clone() {
                render(self)
            } else {
                crate::udev::capture_with(self, None, Some(&name), |core, renderer, _, _| {
                    core.live_render(renderer)
                })
                .is_some()
            };
            let Some(session) = self.live.session.take() else {
                return;
            };
            s = session;
            if let Some(check) = &mut s.checking {
                // Deliver before the app can draw again.
                if let Some(same) = check.answer().or((!rendered).then_some(false)) {
                    ok &= s.finish_check(self, same).is_ok();
                }
            } else if !rendered {
                if let Some(r) = s.readback.take() {
                    s.retry(&r.tasks);
                }
                // The GPU may be unavailable even while its output is mapped.
                // Keep damage pending without spinning on the renderer.
                for g in s.grants.values_mut().filter(|g| {
                    g.dirty && g.next <= now && g.output.as_ref().is_some_and(|o| o.name() == name)
                }) {
                    g.next = now + g.interval;
                }
            }
            if s.checking.is_some() || s.readback.is_some() || s.copy.is_some() {
                next = next.min(now + Duration::from_millis(1));
            } else if let Some(g) = s.pending_capture() {
                next = next.min(g.next);
            }
        }
        ok &= s.schedule(self, next).is_ok();
        self.live.session = Some(s);
        if !ok {
            self.stop_live();
        }
    }

    pub(crate) fn live_render(&mut self, renderer: &mut GlesRenderer) {
        let Some(mut s) = self.live.session.take() else {
            return;
        };
        if let Some(mut check) = s.checking.take() {
            if check.render(self, renderer, &s).is_none() {
                check.refuse();
            }
            s.checking = Some(check);
        } else if let Some(mut r) = s.readback.take() {
            if r.context == renderer.context_id() && r.fence.is_signaled() {
                if let Ok(bytes) = renderer.map_texture(&r.pixels) {
                    match append_strip(&mut r.staged, bytes) {
                        Ok(false) => {
                            s.readback = Some(r);
                            self.live.session = Some(s);
                            return;
                        }
                        Ok(true) => {
                            let (tx, result) = async_channel::bounded(1);
                            let mut pixels = r.staged;
                            if s.background(move || {
                                if tx.is_closed() {
                                    return;
                                }
                                for [red, _, blue, _] in pixels.as_chunks_mut::<4>().0 {
                                    std::mem::swap(red, blue);
                                }
                                let _ = tx.try_send(crate::agent::seal_bytes(&pixels).ok());
                            }) {
                                s.copy = Some(Copy {
                                    tasks: std::mem::take(&mut r.tasks),
                                    picture: r.picture,
                                    at_ns: r.at_ns,
                                    result,
                                });
                            }
                        }
                        Err(()) => {}
                    }
                }
            }
            s.retry(&r.tasks);
        } else if let Some(g) = s.pending_capture() {
            let now = Instant::now();
            let place = g.place.clone();
            let output = g.output.clone();
            // Fast feeds can share the smaller size. Keep a slow reader's
            // high-resolution request separate from these previews.
            let mut tasks = Vec::new();
            let mut edge = g.edge;
            let pinned = s.pinned();
            for (&task, g) in &mut s.grants {
                if pinned == Some(task) || g.paused || g.place != place || g.output != output {
                    continue;
                }
                if edge != g.edge && edge.max(g.edge) > FAST_EDGE {
                    continue;
                }
                edge = edge.min(g.edge);
                if g.next <= now && g.dirty {
                    g.dirty = false;
                    g.next = now + g.interval;
                    tasks.push(task);
                }
            }
            tasks.sort_by_key(|t| s.grants[t].pictures.back().map(|p| p.frame));
            if let Some(o) = output {
                s.readback = capture(self, renderer, &s, &place, &o, edge, &mut tasks);
                s.retry(&tasks);
            }
        }
        self.live.session = Some(s);
    }
}

impl Picture {
    /// The same windows at the same place. What they show can differ.
    pub fn current(&self, core: &WorkspaceCore) -> bool {
        self.now(core).is_some()
    }

    pub(super) fn matches_scene(&self, core: &WorkspaceCore, commits: bool) -> bool {
        self.now(core)
            .is_some_and(|now| !commits || self.stamp == now.stamp)
    }

    /// The same place as it is now, if its windows are still the same.
    pub(super) fn now(&self, core: &WorkspaceCore) -> Option<Self> {
        let (o, ..) = self.output.as_ref()?;
        if !core.live_clear() {
            return None;
        }
        let (now, _) = scene(core, &self.place, o, self.edge)?;
        (self.output == now.output
            && self.bounds == now.bounds
            && self.popup == now.popup
            && self.windows == now.windows
            && self.snapshot == now.snapshot)
            .then_some(now)
    }

    pub fn global(&self, p: Point) -> Result<smithay::utils::Point<f64, Logical>, Outcome> {
        let (w, h) = self.size;
        if !(0.0..w as f32).contains(&p.x) || !(0.0..h as f32).contains(&p.y) {
            return Err(Outcome::NotAllowed);
        }
        Ok(self.bounds.loc.to_f64()
            + smithay::utils::Point::from((
                p.x as f64 * self.bounds.size.w as f64 / w as f64,
                p.y as f64 * self.bounds.size.h as f64 / h as f64,
            )))
    }
}

/// The start of a title, as every picture and every question to the app has it.
pub(super) fn title_of(title: &str) -> String {
    title.chars().take(128).collect()
}

// The same shortened words in every picture and in what Core knows about it.
pub(super) fn described(window: u64, title: &str, app: &str) -> WindowInfo {
    WindowInfo {
        window,
        app: app.chars().take(80).collect(),
        title: title_of(title),
        area: Area {
            x: 0.,
            y: 0.,
            w: 0.,
            h: 0.,
        },
        focused: false,
    }
}

/// Whether a picture of this place can show the window.
fn belongs(core: &WorkspaceCore, place: &Place, win: &Window, id: u64) -> bool {
    match place {
        Place::Screen { output } => core.shown_on(win, output),
        Place::Window { window } => *window == id,
        Place::Hidden { .. } => true,
    }
}

/// The windows that a picture of this place can show.
pub(super) fn candidates(
    core: &WorkspaceCore,
    place: &Place,
    bounds: Rectangle<i32, Logical>,
) -> Vec<WindowInfo> {
    let mut all = vec![];
    for win in core.space.elements().rev() {
        let Some(state) = layout::window_state(win).filter(|_| !layout::is_covered(win)) else {
            continue;
        };
        let here = core.space.element_geometry(win);
        if here.is_some_and(|g| g.overlaps(bounds)) && belongs(core, place, win, state.id) {
            let (title, app) = crate::overview::window_metadata(win);
            let mut w = described(state.id, &title, &app);
            w.focused = core.focused_window().as_ref() == Some(win);
            all.push(w);
        }
    }
    all
}

pub(super) fn scene(
    core: &WorkspaceCore,
    place: &Place,
    output: &Output,
    edge: u32,
) -> Option<(Picture, Vec<Window>)> {
    let screen = core.space.output_geometry(output)?;
    let bounds = match place {
        Place::Screen { .. } => screen,
        Place::Window { window } => {
            let (w, _) = core.window_by_id((*window).try_into().ok()?)?;
            let geo = core.space.element_geometry(&w)?;
            if !screen.contains_rect(geo) {
                return None;
            }
            geo
        }
        _ => return None,
    };
    let (w, h) = (bounds.size.w, bounds.size.h);
    if w <= 0 || h <= 0 {
        return None;
    }
    let native = output.current_scale().fractional_scale();
    let scale = native.min(edge as f64 / w.max(h) as f64);
    let size = (
        ((w as f64 * scale).round() as u32).max(1),
        ((h as f64 * scale).round() as u32).max(1),
    );
    // Of the sites and apps that need a question, only one is in the picture.
    let asks = candidates(core, place, bounds);
    let asked = core.live_asks(place, &asks).map(|(window, _)| window);
    let mut windows = vec![];
    let mut caret = None;
    let mut trees = vec![];
    let mut stamp = vec![];
    let focus = core.focused_window();
    let menu = hands::menu_root(core);
    for win in core.space.elements().rev() {
        if layout::is_covered(win) {
            continue;
        }
        let Some(geo) = core
            .space
            .element_geometry(win)
            .and_then(|g| g.intersection(bounds))
        else {
            continue;
        };
        let id = layout::window_state(win)?.id;
        if !belongs(core, place, win, id) {
            continue;
        }
        let (title, app) = crate::overview::window_metadata(win);
        if core.live.fields.sensitive(win) || !allowed(&title, &app) {
            continue;
        }
        match core.live_gate(place, &described(id, &title, &app)) {
            Gate::Never => continue,
            Gate::Ask(_) if asked != Some(id) => continue,
            _ => {}
        }
        if windows.len() >= 64 {
            return None;
        }
        let pos = geo.loc - bounds.loc;
        let sx = size.0 as f32 / w as f32;
        let sy = size.1 as f32 / h as f32;
        windows.push(WindowInfo {
            area: Area {
                x: pos.x as f32 * sx,
                y: pos.y as f32 * sy,
                w: geo.size.w as f32 * sx,
                h: geo.size.h as f32 * sy,
            },
            focused: focus.as_ref() == Some(win)
                || win
                    .toplevel()
                    .is_some_and(|t| Some(t.wl_surface()) == menu.as_ref()),
            ..described(id, &title, &app)
        });
        if menu.is_none() && windows.last()?.focused {
            let origin = core.space.element_location(win)? - win.geometry().loc - bounds.loc;
            caret = core
                .live
                .fields
                .caret(win, windows.last()?, origin, sx.min(sy) as f64, size);
        }
        win.with_surfaces(|surface, states| {
            if let Some(r) = states.data_map.get::<RendererSurfaceStateUserData>() {
                if let Ok(r) = r.lock() {
                    stamp.push((surface.id(), r.current_commit()));
                }
            }
        });
        trees.push(win.clone());
    }
    if matches!(place, Place::Window { .. }) && windows.len() != 1 {
        return None;
    }
    Some((
        Picture {
            seen: None,
            taken: 0,
            geometry: None,
            watch: None,
            caret,
            frame: 0,
            capture: 0,
            place: place.clone(),
            bounds,
            size,
            edge,
            windows,
            revision: 0,
            output: Some((
                output.clone(),
                screen,
                core.visible_transform(output),
                native,
            )),
            stamp,
            popup: menu.and_then(|_| core.popup_grab.as_ref()?.current_grab().map(|p| p.id())),
            snapshot: Some(Snapshot::capture(core)),
        },
        trees,
    ))
}

// Keep the watch on the owner. During a transient dialog, the frame
// and its controls refer to the dialog's own window id.
pub(super) fn feed_place(core: &WorkspaceCore, place: &Place, output: &Output) -> Place {
    fn dialog(core: &WorkspaceCore, owner: u64, output: &Output) -> Option<u64> {
        let focused = core.focused_window()?;
        let mut parent = focused.toplevel()?.parent()?;
        let (win, _) = core.window_by_id(owner.try_into().ok()?)?;
        let surface = win.toplevel()?.wl_surface();
        if !focused
            .toplevel()?
            .wl_surface()
            .id()
            .same_client_as(&surface.id())
            || !core
                .space
                .output_geometry(output)?
                .contains_rect(core.space.element_geometry(&win)?)
        {
            return None;
        }
        // A bad client can supply a long or cyclic chain of parents.
        for _ in 0..8 {
            if &parent == surface {
                return Some(layout::window_state(&focused)?.id);
            }
            parent = core.space.elements().find_map(|w| {
                let top = w.toplevel()?;
                (top.wl_surface() == &parent)
                    .then(|| top.parent())
                    .flatten()
            })?;
        }
        None
    }
    if let Place::Window { window } = place {
        if let Some(window) = dialog(core, *window, output) {
            return Place::Window { window };
        }
    }
    place.clone()
}

fn capture(
    core: &WorkspaceCore,
    renderer: &mut GlesRenderer,
    session: &Session,
    place: &Place,
    output: &Output,
    edge: u32,
    tasks: &mut Vec<TaskId>,
) -> Option<Readback> {
    let target = feed_place(core, place, output);
    let Some((picture, trees)) = scene(core, &target, output, edge) else {
        // Wait for damage instead of polling an unmapped or protected window.
        tasks.clear();
        return None;
    };
    tasks.retain(|task| {
        session.grants[task].refresh
            || !session.grants[task].pictures.back().is_some_and(|p| {
                p.size == picture.size
                    && p.stamp == picture.stamp
                    && p.popup == picture.popup
                    && p.caret == picture.caret
                    && p.windows == picture.windows
                    && p.bounds == picture.bounds
                    && p.output == picture.output
                    && p.snapshot == picture.snapshot
            })
    });
    if tasks.is_empty() {
        return None;
    }
    let at_ns = crate::voice::monotonic_ns().ok()?;
    let size = (picture.size.0 as i32, picture.size.1 as i32);
    let (pixels, fence) = draw(core, renderer, &picture, &trees, (0, 0), size)?;
    Some(Readback {
        staged: Vec::new(),
        tasks: std::mem::take(tasks),
        picture,
        context: renderer.context_id(),
        pixels,
        fence,
        at_ns,
        started: Instant::now(),
    })
}

// Draw one part of the picture and start its readback. The caller polls the
// fence before it maps the pixels.
fn draw(
    core: &WorkspaceCore,
    renderer: &mut GlesRenderer,
    picture: &Picture,
    trees: &[Window],
    offset: (i32, i32),
    size: (i32, i32),
) -> Option<(GlesMapping, EGLFence)> {
    let (w, h) = picture.size;
    let scale =
        (w as f64 / picture.bounds.size.w as f64).min(h as f64 / picture.bounds.size.h as f64);
    let mut elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = vec![];
    for win in trees {
        let origin = core.space.element_location(win)? - win.geometry().loc - picture.bounds.loc;
        // Only the window itself, without its menus and other popups. A
        // popup can show another page, such as that of a browser extension
        // with passwords, and Core reads none of them.
        elements.extend(render_elements_from_surface_tree(
            renderer,
            win.toplevel()?.wl_surface(),
            origin.to_physical_precise_round::<_, i32>(scale) - smithay::utils::Point::from(offset),
            scale,
            1.0,
            Kind::Unspecified,
        ));
    }
    let mut texture: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, size.into()).ok()?;
    let mut target = renderer.bind(&mut texture).ok()?;
    let mut frame = renderer
        .render(&mut target, size.into(), Transform::Normal)
        .ok()?;
    let damage = [Rectangle::from_size(size.into())];
    frame.clear(Color32F::BLACK, &damage).ok()?;
    draw_render_elements(&mut frame, scale, &elements, &damage).ok()?;
    let _ = frame.finish().ok()?;
    let pixels = renderer
        .copy_framebuffer(&target, Rectangle::from_size(size.into()), Fourcc::Abgr8888)
        .ok()?;
    let fence = EGLFence::create(renderer.egl_context().display()).ok()?;
    // SAFETY: with_context binds this renderer. Flush submits without waiting.
    renderer.with_context(|gl| unsafe { gl.Flush() }).ok()?;
    Some((pixels, fence))
}

impl Session {
    pub(super) fn check_outputs(&mut self, core: &mut WorkspaceCore) -> Result<(), ()> {
        let mut gone = Vec::new();
        for (&task, g) in &mut self.grants {
            let Some(output) = &g.output else { continue };
            let Some(bounds) = core.space.output_geometry(output) else {
                gone.push(task);
                continue;
            };
            if !g.paused
                && g.pictures
                    .back()
                    .and_then(|p| p.output.as_ref())
                    .is_some_and(|(_, old, transform, scale)| {
                        *old != bounds
                            || *transform != core.visible_transform(output)
                            || *scale != output.current_scale().fractional_scale()
                    })
            {
                g.pictures.clear();
                g.dirty = true;
            }
        }
        for task in gone {
            let place = self.grants[&task].place.clone();
            self.leave(core, task)?;
            self.send(ToHelper::Watching {
                task,
                place,
                result: Outcome::NotAllowed,
            })?;
        }
        Ok(())
    }

    pub(super) fn retry(&mut self, tasks: &[TaskId]) {
        for task in tasks {
            if let Some(g) = self
                .grants
                .get_mut(task)
                .filter(|g| !g.paused && g.output.is_some())
            {
                g.dirty = true;
            }
        }
    }

    // The helper matches Ink to its latest picture. Other tasks can keep
    // receiving frames while the user draws on this one.
    fn pinned(&self) -> Option<TaskId> {
        self.pin.as_ref().map(|(owner, _)| *owner)
    }

    fn pending_capture(&self) -> Option<&Grant> {
        self.grants
            .iter()
            .filter(|(id, g)| g.dirty && g.output.is_some() && self.pinned() != Some(**id))
            .map(|(_, g)| g)
            .min_by_key(|g| g.next)
    }

    pub(super) fn publish(
        &mut self,
        core: &WorkspaceCore,
        tasks: &[TaskId],
        mut p: Picture,
        at_ns: u64,
        fd: OwnedFd,
    ) -> Result<(), ()> {
        if p.output.is_some() && !p.current(core) {
            self.retry(tasks);
            return Ok(());
        }
        if p.output.is_some() && at_ns < self.acted {
            for task in tasks {
                if let Some(g) = self.grants.get_mut(task) {
                    g.next = g.next.min(Instant::now() + DRAWS);
                }
            }
            self.retry(tasks);
            return Ok(());
        }
        // Nothing leaves Core before it knows what the page is.
        if p.windows.iter().any(|w| {
            core.live_gate_since(&p.place, w, at_ns) != Gate::Open
                || core.live_moved(&p.place, w, at_ns)
        }) || self.behind(&p.place, &p.windows)
        {
            // Core reads the app for the first one now. A newer picture may
            // not take its place, or a slow app would never get one out.
            let mut read = matches!(&self.look, Some(l) if matches!(l.why, look::Why::Pictures));
            self.waiting
                .retain(|w| std::mem::take(&mut read) || w.tasks != tasks);
            self.waiting.push_back(Waiting {
                tasks: tasks.to_vec(),
                picture: p,
                at_ns,
                fd,
            });
            return Ok(());
        }
        p.taken = at_ns;
        p.capture = self.next_frame + 1;
        let mut sent = false;
        for &task in tasks {
            if self.pinned() == Some(task) {
                self.retry(&[task]);
                continue;
            }
            let Some(g) = self.grants.get_mut(&task) else {
                continue;
            };
            let target = g.output.as_ref().map(|o| feed_place(core, &g.place, o));
            if g.paused
                || p.place != *target.as_ref().unwrap_or(&g.place)
                || g.edge < p.size.0.max(p.size.1)
            {
                continue;
            }
            self.next_frame += 1;
            p.frame = self.next_frame;
            let msg = ToHelper::Frame {
                task,
                frame: p.frame,
                place: p.place.clone(),
                width: p.size.0,
                height: p.size.1,
                at_ns,
                caret: p.caret,
                windows: p.windows.clone(),
            };
            // An Act may be waiting behind another task's hold. Preserve
            // its geometry until it can be checked against the live scene.
            let discard = if g.pictures.len() >= 16 {
                let free = g.pictures.iter().position(|old| {
                    g.in_use != Some(old.frame)
                        && self
                            .checking
                            .as_ref()
                            .is_none_or(|c| c.picture.frame != old.frame)
                        && !self
                            .queue
                            .iter()
                            .any(|msg| matches!(msg,ToCore::Act{frame,..} if old.frame==*frame))
                });
                if free.is_none() {
                    g.dirty = true;
                    continue;
                }
                free
            } else {
                None
            };
            if self.pictures.send(&self.socket, msg, &fd).map_err(|_| ())? {
                if g.pictures.back().is_some_and(|old| old.place != p.place) {
                    g.pictures.clear();
                } else if let Some(index) = discard {
                    g.pictures.remove(index);
                }
                g.refresh = false;
                g.pictures.push_back(p.clone());
                sent = true;
                self.superseded(task)?;
            } else {
                g.dirty = true;
                if let Place::Hidden { run } = &g.place {
                    core.shared.agents.live_watch(run, Some((g.edge, g.rate)));
                }
            }
        }
        if sent {
            self.references.remember(p.capture, fd.into(), p.size);
            self.references.prune(&self.grants);
        }
        Ok(())
    }

    pub(super) fn hidden_frames(
        &mut self,
        core: &WorkspaceCore,
        next: &mut Instant,
    ) -> Result<(), ()> {
        let mut tasks = [TaskId(0); LIMIT];
        let mut count = 0;
        for (&task, g) in &self.grants {
            if !g.paused && g.output.is_none() {
                tasks[count] = task;
                count += 1;
            }
        }
        let tasks = &mut tasks[..count];
        tasks.sort_unstable_by_key(|t| self.grants[t].pictures.back().map(|p| p.frame));
        for &task in tasks.iter() {
            let g = &self.grants[&task];
            let Place::Hidden { run } = &g.place else {
                continue;
            };
            let ready = self.pictures.ready(&self.socket).map_err(|_| ())?;
            let (info, fd) = match core.shared.agents.live_frame(run, ready) {
                Ok(Some(picture)) => picture,
                Ok(None) => continue,
                Err(()) => {
                    *next = (*next).min(Instant::now() + Duration::from_millis(40));
                    continue;
                }
            };
            let p = Picture {
                taken: 0,
                frame: 0,
                capture: 0,
                place: g.place.clone(),
                bounds: Rect::from_size(info.bounds.into()),
                size: info.size,
                edge: 0,
                seen: None,
                geometry: info.geometry,
                watch: info.watch,
                caret: info.caret,
                windows: info.windows,
                revision: info.revision,
                output: None,
                stamp: vec![],
                popup: None,
                snapshot: None,
            };
            self.compare_hidden(task, &p, &fd);
            self.publish(core, &[task], p, info.at_ns, fd)?;
        }
        Ok(())
    }
}

/// One click, drag or text waits here for a look at its target. The
/// compositor never waits for the graphics card or reads a saved picture.
pub(super) struct Check {
    pub task: TaskId,
    id: u64,
    picture: Picture,
    step: Step,
    target: fresh::Target,
    approved: bool,
    menu: bool,
    until: Instant,
    /// Wait symbols around the target that have to keep turning.
    moving: fresh::Moving,
    /// A hidden screen has to draw once more.
    again: bool,
    /// The app's answer about the controls at the target. It comes before
    /// the last look at the pixels.
    labels: Option<async_channel::Receiver<bool>>,
    now: Now,
}

enum Now {
    Desktop(Box<Desktop>),
    Hidden(File, Option<async_channel::Receiver<Option<fresh::Moving>>>),
    Known(bool),
}

struct Desktop {
    output: Output,
    original: async_channel::Receiver<Option<Vec<fresh::Sample>>>,
    samples: Vec<fresh::Sample>,
    pending: Vec<(GlesMapping, EGLFence)>,
    context: Option<ContextId<GlesTexture>>,
    stamp: Stamp,
    drawn: bool,
    next: Option<Instant>,
}

impl Check {
    fn output(&self) -> Option<&Output> {
        self.picture.output.as_ref().map(|o| &o.0)
    }

    fn refuse(&mut self) {
        self.now = Now::Known(false);
        self.labels = None;
    }

    // True once, when the app has confirmed its labels.
    fn confirmed(&mut self) -> bool {
        let answer = match self.labels.as_ref().map(|rx| rx.try_recv()) {
            None | Some(Err(async_channel::TryRecvError::Empty)) => return false,
            Some(answer) => answer.unwrap_or(false),
        };
        self.labels = None;
        self.again = answer;
        if !answer {
            self.refuse();
        }
        answer
    }

    fn answer(&mut self) -> Option<bool> {
        match &mut self.now {
            Now::Known(same) => Some(*same),
            Now::Hidden(_, result @ Some(_)) => match result.as_ref()?.try_recv() {
                Err(async_channel::TryRecvError::Empty) => None,
                Ok(Some(moving)) if !fresh::settled(&moving) => {
                    self.moving = moving;
                    *result = None;
                    self.again = true;
                    None
                }
                result => Some(result.is_ok_and(|same| same.is_some())),
            },
            _ => None,
        }
    }

    fn ready(&self) -> bool {
        let Now::Desktop(d) = &self.now else {
            return false;
        };
        if self.labels.is_some() || d.next.is_some_and(|at| Instant::now() < at) {
            return false;
        }
        if d.samples.is_empty() {
            return !d.original.is_empty() || d.original.is_closed();
        }
        d.pending.iter().all(|(_, fence)| fence.is_signaled())
    }

    // None means that the app, its window or its dialog has changed.
    fn render(
        &mut self,
        core: &WorkspaceCore,
        renderer: &mut GlesRenderer,
        s: &Session,
    ) -> Option<()> {
        let p = &self.picture;
        let Now::Desktop(d) = &mut self.now else {
            return None;
        };
        if !s.follows(core, self.task, p) || !p.current(core) {
            return None;
        }
        let (now, trees) = scene(core, &p.place, &d.output, p.edge)?;
        if matches!(self.step, Step::Type { .. } | Step::Press { .. }) && now.caret != p.caret
            || self.target.unlocated && now.stamp != p.stamp
        {
            return None;
        }
        if d.samples.is_empty() {
            d.samples = d.original.try_recv().ok()??;
        }
        // Another commit makes these pixels old. Draw the same part again.
        let context = Some(renderer.context_id());
        if d.pending.is_empty() || d.stamp != now.stamp || d.context != context {
            d.pending.clear();
            for s in &d.samples {
                d.pending
                    .push(draw(core, renderer, p, &trees, s.at, s.size)?);
            }
            d.stamp = now.stamp;
            d.context = context;
            // An app that draws all the time would start this over until the
            // limit. These few pixels take the card well under a millisecond,
            // so from the second time on wait for them.
            if std::mem::replace(&mut d.drawn, true) {
                for (_, fence) in &d.pending {
                    let _ = fence.client_wait(Some(Duration::from_millis(4)), false);
                }
            }
        }
        if d.pending.iter().all(|(_, fence)| fence.is_signaled()) {
            let looks = d.samples.iter().zip(&d.pending).enumerate();
            let moving: Option<fresh::Moving> = looks
                .map(|(n, (old, (pixels, _)))| {
                    let now = renderer.map_texture(pixels).ok()?;
                    old.matches(now, self.moving.get(n).map_or(&[], |m| &m[..]))
                })
                .collect();
            match moving {
                Some(moving) if !fresh::settled(&moving) => {
                    self.moving = moving;
                    d.pending.clear();
                    d.next = Some(Instant::now() + fresh::NEXT_LOOK);
                }
                same => self.now = Now::Known(same.is_some()),
            }
        }
        Some(())
    }
}

impl Session {
    fn background(&mut self, job: impl FnOnce() + Send + 'static) -> bool {
        if self.worker.is_none() {
            self.worker = worker();
        }
        self.worker
            .as_ref()
            .is_some_and(|w| w.try_send(Box::new(job)).is_ok())
    }

    /// A dialog can borrow the feed of the window that opened it. Input needs
    /// that relationship to still hold.
    pub(super) fn follows(&self, core: &WorkspaceCore, task: TaskId, p: &Picture) -> bool {
        self.grants.get(&task).is_some_and(|g| {
            !g.paused
                && p.place
                    == g.output
                        .as_ref()
                        .map_or_else(|| g.place.clone(), |o| feed_place(core, &g.place, o))
        })
    }

    /// None means that there is nothing to compare with. The caller answers
    /// Stale and the helper plans again.
    pub(super) fn start_check(
        &mut self,
        core: &WorkspaceCore,
        id: u64,
        task: TaskId,
        frame: u64,
        step: &Step,
        mut around: fresh::Around,
    ) -> Option<()> {
        let approved = around.approved;
        let picture = self.picture(task, frame).ok()?.clone();
        around.field = match (step, picture.seen.as_ref(), picture.windows.as_slice()) {
            (Step::Click { at, .. }, Some(seen), [w]) => seen.field_at(w, *at),
            _ => false,
        };
        let target = fresh::Target::for_step(&picture, step, around)?;
        let original = self.references.get(picture.capture)?;
        let typing = matches!(step, Step::Type { .. } | Step::Press { .. });
        let question = picture.seen.as_ref().and_then(|seen| {
            let [w] = picture.windows.as_slice() else {
                return None;
            };
            let points: Vec<_> = target.points().collect();
            seen.at(w, &points, typing)
        });
        let (now, mut limit) = if let Some((output, ..)) = &picture.output {
            let (tx, rx) = async_channel::bounded(1);
            let size = picture.size;
            if !self.background(move || {
                let _ = tx.try_send(target.samples(&original, size));
            }) {
                return None;
            }
            let desktop = Desktop {
                output: output.clone(),
                original: rx,
                samples: vec![],
                pending: vec![],
                context: None,
                stamp: vec![],
                drawn: false,
                next: None,
            };
            (Now::Desktop(Box::new(desktop)), 180)
        } else {
            let g = self.grants.get(&task)?;
            let Place::Hidden { run } = &g.place else {
                return None;
            };
            // A repeated watch makes the hidden screen draw right away.
            if target.unlocated
                || question.is_none() && !core.shared.agents.live_watch(run, Some((g.edge, g.rate)))
            {
                return None;
            }
            (Now::Hidden(original, None), 500)
        };
        let labels = if let Some(question) = question {
            let ms = if approved { 800 } else { 300 };
            limit += ms;
            let (tx, rx) = async_channel::bounded(1);
            std::thread::Builder::new()
                .name("live-labels".into())
                .spawn(move || {
                    let _ = tx.try_send(question.unchanged(ms));
                })
                .ok()?;
            Some(rx)
        } else {
            None
        };
        if around.approved || around.read.is_some() {
            limit += 700;
        }
        self.checking = Some(Check {
            moving: vec![],
            again: false,
            task,
            id,
            picture,
            step: step.clone(),
            target,
            approved,
            menu: around.menu,
            labels,
            until: Instant::now() + Duration::from_millis(limit),
            now,
        });
        Some(())
    }

    fn compare_hidden(&mut self, task: TaskId, now: &Picture, fd: &OwnedFd) {
        let Some(mut check) = self.checking.take_if(|c| c.task == task) else {
            return;
        };
        if check.labels.is_some() {
            // This picture can be older than the app's answer.
        } else if let Now::Hidden(original, result @ None) = &mut check.now {
            let p = &check.picture;
            let same = p.revision == now.revision
                && p.size == now.size
                && p.windows == now.windows
                && (p.caret == now.caret
                    || !matches!(check.step, Step::Type { .. } | Step::Press { .. }));
            let (tx, rx) = async_channel::bounded(1);
            let (target, size) = (check.target, p.size);
            let before = std::mem::take(&mut check.moving);
            let files = original.try_clone().ok().zip(fd.try_clone().ok());
            let sent = same
                && files.is_some_and(|(old, now)| {
                    self.background(move || {
                        let old = target.samples(&old, size);
                        let now = target.samples(&now.into(), size);
                        let same = old.zip(now).and_then(|(old, now)| {
                            let looks = old.iter().zip(&now).enumerate();
                            looks
                                .map(|(n, (old, now))| {
                                    old.same(now, before.get(n).map_or(&[], |m| &m[..]))
                                })
                                .collect()
                        });
                        let _ = tx.try_send(same);
                    })
                });
            if sent {
                *result = Some(rx);
            } else {
                check.refuse();
            }
        }
        self.checking = Some(check);
    }

    pub(super) fn cancel_check(&mut self, task: TaskId) -> Result<(), ()> {
        match self.checking.take_if(|c| c.task == task) {
            Some(check) => self.reply(check.id, Outcome::Paused),
            None => Ok(()),
        }
    }

    fn finish_check(&mut self, core: &mut WorkspaceCore, same: bool) -> Result<(), ()> {
        let check = self.checking.take().ok_or(())?;
        if !same {
            self.retry(&[check.task]);
            return self.reply(check.id, changed(check.approved));
        }
        self.deliver(
            core,
            check.id,
            check.task,
            check.picture.frame,
            &check.step,
            (check.approved, check.menu),
        )
    }
}

#[cfg(test)]
impl Copy {
    pub(super) fn failed(task: TaskId, picture: Picture) -> Self {
        let (tx, result) = async_channel::bounded(1);
        tx.try_send(None).unwrap();
        Self {
            tasks: vec![task],
            picture,
            at_ns: 1,
            result,
        }
    }
}

#[test]
fn strips_preserve_every_byte_without_reallocating_or_finishing_early() {
    let source: Vec<u8> = (0..=255).cycle().take(STRIP * 3 + 12).collect();
    let mut staged = Vec::new();
    let mut address = None;
    for i in 1..=4 {
        assert_eq!(append_strip(&mut staged, &source), Ok(i == 4));
        assert_eq!(staged.len(), (STRIP * i).min(source.len()));
        assert_eq!(staged.as_ptr(), *address.get_or_insert(staged.as_ptr()));
    }
    assert_eq!(staged, source);
}
