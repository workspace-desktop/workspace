//! Output-local shell chrome that shows what an agent does. The desktop and the
//! worker never share a seat, a surface or a renderer. When the user takes
//! control, their input goes to the worker as messages.
use crate::{
    agent::{
        user::{Act, Keys, Wheel},
        Frame,
    },
    overlay::OverlayElement as Element,
    state::WorkspaceCore,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                solid::{SolidColorBuffer, SolidColorRenderElement},
                texture::{TextureRenderBuffer, TextureRenderElement},
                Kind, RenderElement,
            },
            gles::{GlesRenderer, GlesTexture},
            ContextId, Renderer, Texture as _,
        },
    },
    input::keyboard::keysyms,
    output::Output,
    reexports::calloop::timer::{TimeoutAction, Timer},
    utils::{Logical, Point, Rectangle, Size, Transform},
};
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

const CLOSE_TIME: Duration = Duration::from_millis(180);

type Rect = Rectangle<i32, Logical>;
type Texture = TextureRenderBuffer<GlesTexture>;
type Uploaded = (Weak<Frame>, (u32, u32), Fourcc, Texture);
pub(crate) type Picture = TextureRenderElement<GlesTexture>;

/// The last picture of each run as a texture on one renderer.
#[derive(Default)]
pub(crate) struct Pictures {
    context: Option<ContextId<GlesTexture>>,
    frames: HashMap<String, Uploaded>,
}

pub(crate) struct Watch {
    output: Output,
    selected: String,
    origin: Point<i32, Logical>,
    since: Instant,
    from: f64,
    closing: bool,
    confirm: bool,
    control: Option<Control>,
    bring: Bring,
    layout: Layout,
    cache: Option<Cache>,
}

/// The user works in the run.
#[derive(Default)]
struct Control {
    keys: Vec<u32>,
    buttons: Vec<u32>,
}

/// Moving the run's window to the desktop.
#[derive(Clone, Copy, PartialEq)]
enum Bring {
    No,
    /// Asked the worker which windows there are.
    Asked(Instant),
    Nothing,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Style {
    Text,
    Button,
    /// The button that ends something.
    Danger,
}

struct Cache {
    context: ContextId<GlesTexture>,
    screen: Size<i32, Logical>,
    scale: f64,
    blur: Option<(Texture, (u32, u32))>,
    shade: SolidColorBuffer,
    labels: HashMap<String, Texture>,
    frames: Pictures,
}

#[derive(Default)]
struct Layout {
    picture: Rect,
    stop: Rect,
    bring: Rect,
    control: Rect,
    tiles: Vec<(String, Rect)>,
}

fn watch_area(screen: Size<i32, Logical>, others: bool) -> (Rect, i32) {
    let bottom = if others { 120.min(screen.h / 4) } else { 32 };
    let area = Rect::new(
        (32, 68).into(),
        ((screen.w - 64).max(1), (screen.h - 68 - bottom).max(1)).into(),
    );
    (area, bottom)
}

fn watch_bounds(
    screen: Size<i32, Logical>,
    scale: f64,
    others: bool,
    size: (u32, u32),
) -> (u32, u32) {
    let target = fit(watch_area(screen, others).0, size);
    (
        ((target.size.w as f64 * scale).round() as u32)
            .max(1)
            .min(size.0),
        ((target.size.h as f64 * scale).round() as u32)
            .max(1)
            .min(size.1),
    )
}

/// The top row: the title in the middle, the buttons at the right.
struct Buttons {
    title: i32,
    control: Rect,
    bring: Rect,
    stop: Rect,
}

impl Buttons {
    const TITLE: i32 = 280;

    fn place(width: i32) -> Self {
        let mut right = width - 32;
        let mut next = |w: i32| {
            // A screen too narrow for a button does without it.
            if right - w < 32 {
                return Rect::default();
            }
            right -= w;
            let r = Rect::new((right, 16).into(), (w, 36).into());
            right -= 10;
            r
        };
        let stop = next(114);
        let control = next(124);
        let bring = next(124);
        let first = [stop, control, bring]
            .iter()
            .filter(|r| r.size.w > 0)
            .map(|r| r.loc.x)
            .min()
            .unwrap_or(width);
        Self {
            title: ((width - Self::TITLE) / 2).min(first - 10 - Self::TITLE),
            control,
            bring,
            stop,
        }
    }
}

#[cfg(test)]
#[test]
fn the_top_row_never_overlaps() {
    for width in [360, 640, 800, 1024, 1280, 1920, 3840] {
        let b = Buttons::place(width);
        assert!(b.stop.size.w > 0);
        let title = Rect::new((b.title, 16).into(), (Buttons::TITLE, 36).into());
        let all = [title, b.control, b.bring, b.stop];
        for (i, a) in all.iter().enumerate() {
            for c in &all[i + 1..] {
                assert!(!a.overlaps(*c), "{width}: {a:?} {c:?}");
            }
        }
    }
    assert_eq!(Buttons::place(1920).title, 820);
}

fn fit(area: Rect, (w, h): (u32, u32)) -> Rect {
    let s = (area.size.w as f64 / w as f64).min(area.size.h as f64 / h as f64);
    let width = ((w as f64 * s).round() as i32).max(1);
    let height = ((h as f64 * s).round() as i32).max(1);
    Rect::new(
        (
            area.loc.x + (area.size.w - width) / 2,
            area.loc.y + (area.size.h - height) / 2,
        )
            .into(),
        (width, height).into(),
    )
}

fn picture(area: Rect, origin: Point<i32, Logical>, t: f64) -> Rect {
    let width = (36.0 + (area.size.w as f64 - 36.0) * t).round() as i32;
    let height = (width as f64 * area.size.h as f64 / area.size.w as f64).round() as i32;
    let x = origin.x as f64 * (1.0 - t) + (area.loc.x + area.size.w / 2) as f64 * t;
    let y = origin.y as f64 * (1.0 - t) + (area.loc.y + area.size.h / 2) as f64 * t;
    Rect::new(
        (x.round() as i32 - width / 2, y.round() as i32 - height / 2).into(),
        (width, height.max(1)).into(),
    )
}

impl Watch {
    fn progress(&self, reduced: bool) -> f64 {
        let t = if reduced {
            1.0
        } else {
            let duration = if self.closing {
                CLOSE_TIME
            } else {
                Duration::from_millis(250)
            };
            crate::scene::curve().ease_unit(self.since.elapsed().div_duration_f64(duration))
        };
        if self.closing {
            self.from * (1.0 - t)
        } else {
            self.from + (1.0 - self.from) * t
        }
    }
}

impl WorkspaceCore {
    pub(crate) fn agent_open(&mut self, id: &str, connector: &str) -> Result<(), &'static str> {
        if self.locked()
            || self.idle.blanked()
            || self.shutdown_fade_started.is_some()
            || self.memory_shows()
            || self.modal.is_some()
            || self.intro.covers()
            || self.rio.phase.is_some()
            || self.magic.sheet_open()
            || self.voice.held()
            // An agent can ask for this too, while the user types in a run.
            || self.agent_controlled()
            || self.seat.get_pointer().is_some_and(|p| p.is_grabbed())
            || (self.agent_watch.is_none()
                && self.seat.get_keyboard().is_some_and(|k| k.is_grabbed()))
        {
            return Err("Busy");
        }
        let screens = self.shared.agents.screens();
        let Some((_, _, run_size, _)) = screens.iter().find(|r| r.0 == id) else {
            return Err("UnknownRun");
        };
        let run_size = *run_size;
        let others = screens.len() > 1;
        let pos = self
            .seat
            .get_pointer()
            .map(|p| p.current_location())
            .unwrap_or_default();
        let output = if connector.is_empty() {
            self.overview_output_at(pos)
                .or_else(|| self.primary_output())
        } else {
            self.space
                .outputs()
                .find(|o| o.name() == connector)
                .cloned()
        }
        .ok_or("UnknownOutput")?;
        let output = if let Some(source) = self.displays.mirror_source(&output.name()) {
            self.space
                .outputs()
                .find(|o| o.name() == *source)
                .cloned()
                .ok_or("UnknownOutput")?
        } else {
            output
        };
        let geo = self.space.output_geometry(&output).ok_or("UnknownOutput")?;
        let origin = if geo.to_f64().contains(pos) {
            pos.to_i32_round() - geo.loc
        } else {
            (geo.size.w / 2, 16).into()
        };
        if self.overview_render_active() {
            self.set_overview(false, false);
        }
        // Defer focus changes too. A new keyboard focus would otherwise
        // receive the keys held down inside Watch in its enter event.
        if self.agent_watch.is_none() {
            self.start_input_freeze();
        }
        self.pending_super_overview = false;
        self.snap_assist_dismiss();
        let bounds = watch_bounds(
            geo.size,
            output.current_scale().fractional_scale(),
            others,
            run_size,
        );
        self.agent_watch = Some(Watch {
            output,
            origin,
            selected: id.to_owned(),
            since: Instant::now(),
            from: 0.0,
            closing: false,
            confirm: false,
            control: None,
            bring: Bring::No,
            layout: Layout::default(),
            cache: None,
        });
        self.shared.agents.watch_sized(Some(id), Some(bounds));
        self.refresh_pointer_focus();
        self.queue_redraw();
        Ok(())
    }

    pub(crate) fn viewed_run(&self) -> Option<&str> {
        self.agent_watch.as_ref().map(|view| view.selected.as_str())
    }

    pub(crate) fn agent_cancel(&mut self) {
        if let Some(run) = self.viewed_run().map(str::to_owned) {
            self.live_watch_closed(&run);
        }
        self.hide_agent_view();
    }

    pub(crate) fn hide_agent_view(&mut self) {
        if self.agent_watch.take().is_some() {
            self.shared.agents.give();
            self.shared.agents.watch(None);
            crate::blur::clean_renderers(self, None);
            if !self.locked() {
                self.end_input_freeze();
            }
            self.refresh_pointer_focus();
            self.queue_redraw();
        }
    }

    /// A run started, ended or drew a new picture.
    pub(crate) fn agent_refresh(&mut self) {
        if self.overview_render_active() {
            let rows: Vec<Output> = self
                .space
                .outputs()
                .filter(|o| self.workspaces_for_output(o) > 0)
                .cloned()
                .collect();
            for output in rows {
                self.queue_redraw_output(&output);
            }
        }
        let Some(view) = &self.agent_watch else {
            return;
        };
        if self.space.output_geometry(&view.output).is_none()
            || self.displays.mirror_source(&view.output.name()).is_some()
            || !self
                .shared
                .agents
                .screens()
                .iter()
                .any(|r| r.0 == view.selected)
        {
            self.agent_cancel();
        } else {
            let output = view.output.clone();
            // The lock or a game may have ended it.
            if self.shared.agents.taken().is_none() {
                if let Some(view) = &mut self.agent_watch {
                    view.control = None;
                }
            }
            self.queue_redraw_output(&output);
        }
    }

    pub(crate) fn agent_controlled(&self) -> bool {
        self.agent_watch
            .as_ref()
            .is_some_and(|v| v.control.is_some() && !v.closing)
    }

    /// The user's mouse and keyboard work in the run until [`Self::agent_give`].
    pub(crate) fn agent_take(&mut self) {
        use smithay::input::keyboard::xkb;
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let (keymap, layout) = keyboard.with_xkb_state(self, |ctx| {
            let Ok(xkb) = ctx.xkb().lock() else {
                return Default::default();
            };
            // SAFETY: the keymap is only read while this lock is held.
            let map = unsafe { xkb.keymap() }.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
            (map, xkb.active_layout().0)
        });
        let mods = keyboard.modifier_state();
        let repeat = self.input_cfg.keyboard;
        let keys = Keys {
            keymap,
            layout,
            caps: mods.caps_lock,
            num: mods.num_lock,
            repeat: (repeat.repeat_rate, repeat.repeat_delay),
        };
        let Some(view) = &mut self.agent_watch else {
            return;
        };
        match self.shared.agents.take(&view.selected, keys) {
            Ok(()) => {
                view.control = Some(Control::default());
                view.confirm = false;
            }
            Err(error) => tracing::debug!(error, "could not take control of an agent run"),
        }
        self.queue_redraw();
    }

    fn agent_give(&mut self) {
        if let Some(view) = &mut self.agent_watch {
            view.control = None;
        }
        self.shared.agents.give();
        self.queue_redraw();
    }

    /// A key while the user is in control. The worker sees a release only
    /// after its press.
    pub(crate) fn agent_control_key(&mut self, code: u32, down: bool) {
        let control = self.agent_watch.as_mut().and_then(|v| v.control.as_mut());
        let Some(control) = control else { return };
        if down {
            control.keys.push(code);
        } else if let Some(i) = control.keys.iter().position(|k| *k == code) {
            control.keys.remove(i);
        } else {
            return;
        }
        self.shared.agents.user_act(&Act::Key { code, down });
    }

    /// A point of the desktop on the run's own screen, if its picture is there.
    fn agent_point(&self, pos: Point<f64, Logical>) -> Option<(f64, f64)> {
        let view = self.agent_watch.as_ref()?;
        let origin = self.space.output_geometry(&view.output)?.loc;
        let size = self
            .shared
            .agents
            .screens()
            .into_iter()
            .find(|r| r.0 == view.selected)?
            .2;
        let picture = view.layout.picture.to_f64();
        let p = pos - origin.to_f64() - picture.loc;
        let held = view.control.as_ref().is_some_and(|c| !c.buttons.is_empty());
        if !held && !Rectangle::from_size(picture.size).contains(p) {
            return None;
        }
        let of = |v: f64, length: f64, full: u32| {
            (v / length.max(1.0)).clamp(0.0, 1.0) * f64::from(full)
        };
        Some((
            of(p.x, picture.size.w, size.0),
            of(p.y, picture.size.h, size.1),
        ))
    }

    /// Passes motion on. Returns where the desktop's pointer goes: nowhere when
    /// an app in the run holds it in place.
    pub(crate) fn agent_motion(
        &mut self,
        from: Point<f64, Logical>,
        to: Point<f64, Logical>,
    ) -> Point<f64, Logical> {
        if !self.agent_controlled() {
            return to;
        }
        let run = self.viewed_run().unwrap_or_default();
        let held = self.agent_point(from).is_some() && self.shared.agents.caught(run);
        let at = if held { from } else { to };
        if let Some((x, y)) = self.agent_point(at) {
            let d = to - from;
            let act = Act::Move {
                x,
                y,
                dx: d.x,
                dy: d.y,
            };
            self.shared.agents.user_act(&act);
        }
        at
    }

    /// True when the press or release belongs to the run.
    pub(crate) fn agent_button(
        &mut self,
        pos: Point<f64, Logical>,
        button: u32,
        down: bool,
    ) -> bool {
        let inside = self.agent_controlled() && self.agent_point(pos).is_some();
        let control = self.agent_watch.as_mut().and_then(|v| v.control.as_mut());
        let Some(control) = control else { return false };
        if down {
            if !inside {
                return false;
            }
            control.buttons.push(button);
        } else if let Some(i) = control.buttons.iter().position(|b| *b == button) {
            control.buttons.remove(i);
        } else {
            return false;
        }
        self.shared.agents.user_act(&Act::Press { button, down });
        true
    }

    pub(crate) fn agent_wheel(&mut self, pos: Point<f64, Logical>, wheel: Wheel) {
        if self.agent_controlled() && self.agent_point(pos).is_some() {
            self.shared.agents.user_act(&Act::Wheel(wheel));
        }
    }

    /// Brings the run's top window to the screen that shows Watch.
    pub(crate) fn agent_bring(&mut self) {
        let Some(view) = &mut self.agent_watch else {
            return;
        };
        self.shared.agents.look(&view.selected);
        view.bring = Bring::Asked(Instant::now());
        view.confirm = false;
        let timer = Timer::from_duration(Duration::from_millis(8));
        let _ = self.loop_handle.insert_source(timer, |_, _, data| {
            if data.state.agent_brought() {
                TimeoutAction::Drop
            } else {
                TimeoutAction::ToDuration(Duration::from_millis(8))
            }
        });
        self.queue_redraw();
    }

    /// True once there is nothing left to wait for.
    fn agent_brought(&mut self) -> bool {
        let Some(view) = &mut self.agent_watch else {
            return true;
        };
        let Bring::Asked(since) = view.bring else {
            return true;
        };
        let found = match self.shared.agents.seen(&view.selected) {
            Some(windows) => !windows.is_empty(),
            None if since.elapsed() < Duration::from_secs(1) => return false,
            None => false,
        };
        let (run, output) = (view.selected.clone(), view.output.name());
        if found && self.take_agent_window(&run, None, output, self.active_workspace) {
            self.agent_close();
        } else if let Some(view) = &mut self.agent_watch {
            view.bring = Bring::Nothing;
        }
        self.queue_redraw();
        true
    }

    pub(crate) fn agent_key(&mut self, sym: u32) {
        let Some(view) = &mut self.agent_watch else {
            return;
        };
        if view.closing {
            return;
        }
        match sym {
            keysyms::KEY_Super_L | keysyms::KEY_Super_R if view.control.is_some() => {
                self.agent_give();
            }
            keysyms::KEY_Escape | keysyms::KEY_Super_L | keysyms::KEY_Super_R => {
                self.agent_close();
            }
            keysyms::KEY_Tab | keysyms::KEY_Left | keysyms::KEY_Right => {
                let mut screens = self.shared.agents.screens();
                screens.sort_by_key(|s| s.1);
                if let Some(i) = screens.iter().position(|r| r.0 == view.selected) {
                    let step = if sym == keysyms::KEY_Left {
                        screens.len() - 1
                    } else {
                        1
                    };
                    let target = &screens[(i + step) % screens.len()];
                    view.selected = target.0.clone();
                    view.confirm = false;
                    view.bring = Bring::No;
                    let bounds = self.space.output_geometry(&view.output).map(|geo| {
                        watch_bounds(
                            geo.size,
                            view.output.current_scale().fractional_scale(),
                            screens.len() > 1,
                            target.2,
                        )
                    });
                    self.shared.agents.watch_sized(Some(&view.selected), bounds);
                }
            }
            keysyms::KEY_Delete => self.agent_stop(),
            _ => return,
        }
        self.queue_redraw();
    }

    fn agent_close(&mut self) {
        if self.reduced_animations {
            self.agent_cancel();
            return;
        }
        self.shared.agents.give();
        let Some(view) = &mut self.agent_watch else {
            return;
        };
        view.control = None;
        view.from = view.progress(false);
        view.since = Instant::now();
        view.closing = true;
        // A suspended output may never draw the last frame.
        let since = view.since;
        let timer = Timer::from_deadline(since + CLOSE_TIME);
        let close = self.loop_handle.insert_source(timer, move |_, _, data| {
            let current = data.state.agent_watch.as_ref();
            if current.is_some_and(|v| v.closing && v.since == since) {
                data.state.agent_cancel();
            }
            TimeoutAction::Drop
        });
        if close.is_err() {
            self.agent_cancel();
        }
        self.queue_redraw();
    }

    fn agent_stop(&mut self) {
        let Some(view) = &mut self.agent_watch else {
            return;
        };
        if view.confirm {
            self.shared.agents.stop_watched(&view.selected);
            self.agent_cancel();
        } else {
            view.confirm = true;
            self.queue_redraw();
        }
    }

    pub(crate) fn agent_click(&mut self, pos: Point<f64, Logical>) {
        let Some(view) = &mut self.agent_watch else {
            return;
        };
        if view.closing {
            return;
        }
        let Some(geo) = self.space.output_geometry(&view.output) else {
            self.agent_cancel();
            return;
        };
        let p = pos.to_i32_floor() - geo.loc;
        if view.layout.stop.contains(p) {
            self.agent_stop();
        } else if view.layout.control.contains(p) {
            if view.control.is_some() {
                self.agent_give();
            } else {
                self.agent_take();
            }
        } else if view.layout.bring.contains(p) {
            self.agent_bring();
        } else if let Some((id, _)) = view.layout.tiles.iter().find(|(_, r)| r.contains(p)) {
            if view.control.take().is_some() {
                self.shared.agents.give();
            }
            view.selected = id.clone();
            view.confirm = false;
            view.bring = Bring::No;
            let screens = self.shared.agents.screens();
            let bounds = screens.iter().find(|r| r.0 == *id).map(|r| {
                watch_bounds(
                    geo.size,
                    view.output.current_scale().fractional_scale(),
                    screens.len() > 1,
                    r.2,
                )
            });
            self.shared.agents.watch_sized(Some(id), bounds);
            self.queue_redraw();
        } else if !view.layout.picture.contains(p) {
            self.agent_key(keysyms::KEY_Escape);
        } else if view.confirm {
            view.confirm = false;
            self.queue_redraw();
        }
    }
}

// Smithay otherwise uses the destination size as the source crop.
fn texture(tex: &Texture, source: (u32, u32), r: Rect, scale: f64, alpha: f32) -> Picture {
    TextureRenderElement::from_texture_render_buffer(
        r.loc.to_f64().to_physical(scale),
        tex,
        Some(alpha),
        Some(Rectangle::from_size(
            (source.0 as f64, source.1 as f64).into(),
        )),
        Some(r.size),
        Kind::Unspecified,
    )
}

fn element(tex: &Texture, source: (u32, u32), r: Rect, scale: f64, alpha: f32) -> Element {
    Element::Watch(texture(tex, source, r, scale, alpha).into())
}

impl Pictures {
    /// Drops the pictures of runs that are gone.
    pub(crate) fn keep(&mut self, renderer: &mut GlesRenderer, live: impl Fn(&str) -> bool) {
        let before = self.frames.len();
        self.frames.retain(|id, _| live(id));
        if self.frames.len() != before {
            let _ = renderer.cleanup_texture_cache();
        }
    }

    /// The run's picture at `r`, uploaded when it is new. Without a `frame`
    /// the last one stays.
    pub(crate) fn draw(
        &mut self,
        renderer: &mut GlesRenderer,
        id: &str,
        frame: Option<&Arc<Frame>>,
        r: Rect,
        scale: f64,
        alpha: f32,
    ) -> Option<Picture> {
        let context = renderer.context_id();
        if self.context.as_ref() != Some(&context) {
            self.frames.clear();
            self.context = Some(context);
        }
        let last = self.frames.get(id);
        let Some(frame) = frame else {
            return last.map(|(_, size, _, tex)| texture(tex, *size, r, scale, alpha));
        };
        if let Some((last, _, _, tex)) = last {
            if last.ptr_eq(&Arc::downgrade(frame)) {
                return Some(texture(tex, frame.size, r, scale, alpha));
            }
        }
        let (w, h) = frame.size;
        let size = (w as i32, h as i32);
        let format = frame.format();
        frame.pixels(|bytes| {
            if let Some((last, old, old_format, tex)) = self.frames.get_mut(id) {
                if *old == frame.size && *old_format == format {
                    tex.update_from_memory(
                        renderer,
                        bytes,
                        Rectangle::from_size(size.into()),
                        Some(vec![Rectangle::from_size(size.into())]),
                    )
                    .ok()?;
                    *last = Arc::downgrade(frame);
                    return Some(texture(tex, frame.size, r, scale, alpha));
                }
            }
            // Worker targets clear with opaque black, so Watch frames have no
            // transparency. Marking them opaque lets Smithay skip blending and
            // cull the backdrop behind the live frame.
            let tex = Texture::from_memory(
                renderer,
                bytes,
                format,
                size,
                false,
                1,
                Transform::Normal,
                Some(vec![Rectangle::from_size(size.into())]),
            )
            .ok()?;
            let result = texture(&tex, frame.size, r, scale, alpha);
            if self
                .frames
                .insert(
                    id.to_owned(),
                    (Arc::downgrade(frame), frame.size, format, tex),
                )
                .is_some()
            {
                let _ = renderer.cleanup_texture_cache();
            }
            Some(result)
        })?
    }
}

impl Pictures {
    /// A part of the run's picture, given in fractions of it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_part(
        &mut self,
        renderer: &mut GlesRenderer,
        id: &str,
        frame: Option<&Arc<Frame>>,
        part: Rectangle<f64, Logical>,
        r: Rect,
        scale: f64,
        alpha: f32,
    ) -> Option<Picture> {
        self.draw(renderer, id, frame, r, scale, alpha)?;
        let (_, (w, h), _, tex) = self.frames.get(id)?;
        let (w, h) = (f64::from(*w), f64::from(*h));
        Some(TextureRenderElement::from_texture_render_buffer(
            r.loc.to_f64().to_physical(scale),
            tex,
            Some(alpha),
            Some(Rectangle::new(
                (part.loc.x * w, part.loc.y * h).into(),
                (part.size.w * w, part.size.h * h).into(),
            )),
            Some(r.size),
            Kind::Unspecified,
        ))
    }
}

impl Cache {
    fn frame(
        &mut self,
        renderer: &mut GlesRenderer,
        id: &str,
        frame: &Arc<Frame>,
        r: Rect,
        alpha: f32,
    ) -> Option<Element> {
        self.frames
            .draw(renderer, id, Some(frame), r, self.scale, alpha)
            .map(|e| Element::Watch(e.into()))
    }

    fn label(
        &mut self,
        renderer: &mut GlesRenderer,
        text: &mut crate::text::TextRenderer,
        label: &str,
        r: Rect,
        style: Style,
        alpha: f32,
    ) -> Option<Element> {
        if !self.labels.contains_key(label) {
            let s = self.scale.ceil().clamp(2.0, 4.0) as i32;
            let (w, h) = (r.size.w * s, r.size.h * s);
            let mut pixels = text.rasterize(label, w, h, 15. * s as f32, [255; 3], true);
            if style != Style::Text {
                let fill = if style == Style::Danger {
                    [185u16, 49, 60, 255]
                } else {
                    // White at a fifth, over the dark backdrop.
                    [51, 51, 51, 51]
                };
                let rad = 10 * s;
                for (i, p) in pixels.chunks_exact_mut(4).enumerate() {
                    let (x, y) = (i as i32 % w, i as i32 / w);
                    let dx = (rad - x.min(w - 1 - x)).max(0);
                    let dy = (rad - y.min(h - 1 - y)).max(0);
                    if dx * dx + dy * dy <= rad * rad {
                        let a = 255 - u16::from(p[3]);
                        for (v, c) in p.iter_mut().zip(fill) {
                            *v = v.saturating_add((a * c / 255) as u8);
                        }
                    }
                }
            }
            let texture = Texture::from_memory(
                renderer,
                &pixels,
                Fourcc::Abgr8888,
                (w, h),
                false,
                s,
                Transform::Normal,
                None,
            )
            .ok()?;
            self.labels.insert(label.into(), texture);
        }
        Some(element(
            self.labels.get(label)?,
            (r.size.w as u32, r.size.h as u32),
            r,
            self.scale,
            alpha,
        ))
    }
}

/// Returns Watch elements directly when Watch covers the entire output with a
/// cached opaque backdrop, so callers can skip building the hidden desktop.
pub(crate) fn full_elements(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
) -> Option<Vec<Element>> {
    if state.modal.is_some() || state.voice.held() || state.live_memory_notice() {
        return None;
    }
    let view = state.agent_watch.as_ref().filter(|v| v.output == *output)?;
    if view.closing || view.progress(state.reduced_animations) < 1.0 {
        return None;
    }
    let screen = state.space.output_geometry(output).unwrap_or_default().size;
    let scale = output.current_scale().fractional_scale();
    let context = renderer.context_id();
    let cache = view.cache.as_ref()?;
    if cache.context != context
        || cache.scale != scale
        || cache.screen != screen
        || cache.blur.is_none()
    {
        return None;
    }
    let watch = elements::<Element>(state, renderer, output, &[]);
    (!watch.is_empty()).then_some(watch)
}

pub(crate) fn elements<E: RenderElement<GlesRenderer>>(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    below: &[E],
) -> Vec<Element> {
    let Some(view) = state.agent_watch.as_mut().filter(|v| v.output == *output) else {
        return vec![];
    };
    let t = view.progress(state.reduced_animations);
    if view.closing && t <= 0.0 {
        state.agent_cancel();
        let _ = renderer.cleanup_texture_cache();
        return vec![];
    }
    let mut screens = state.shared.agents.screens();
    screens.sort_by_key(|s| s.1);
    let Some(i) = screens.iter().position(|r| r.0 == view.selected) else {
        state.agent_cancel();
        let _ = renderer.cleanup_texture_cache();
        return vec![];
    };
    let (id, number, size, frame) = screens.remove(i);
    let screen = state.space.output_geometry(output).unwrap_or_default().size;
    let scale = output.current_scale().fractional_scale();
    state.shared.agents.watch_sized(
        Some(&id),
        Some(watch_bounds(screen, scale, !screens.is_empty(), size)),
    );
    let (w, h) = (screen.w, screen.h);
    let context = renderer.context_id();
    if view
        .cache
        .as_ref()
        .is_none_or(|c| c.context != context || c.scale != scale || c.screen != screen)
    {
        let full = (
            (w as f64 * scale).round() as i32,
            (h as f64 * scale).round() as i32,
        );
        let blur = crate::blur::blur_once(renderer, below, scale, full, 4)
            .ok()
            .map(|(tex, ..)| {
                let size = tex.size();
                (
                    Texture::from_texture(
                        renderer,
                        tex,
                        1,
                        Transform::Normal,
                        Some(vec![Rectangle::from_size(size)]),
                    ),
                    (size.w as u32, size.h as u32),
                )
            });
        view.cache = Some(Cache {
            context,
            screen,
            scale,
            blur,
            shade: SolidColorBuffer::new(screen, [0.015, 0.02, 0.04, 0.65]),
            frames: Pictures::default(),
            labels: HashMap::new(),
        });
    }
    let cache = view.cache.as_mut().unwrap();
    cache.frames.keep(renderer, |key| {
        key == id || screens.iter().any(|r| r.0 == key)
    });
    let alpha = t as f32;
    let mut out = vec![];
    let (area, bottom) = watch_area(screen, !screens.is_empty());
    let target = fit(area, size);
    let rect = picture(target, view.origin, t);
    view.layout.picture = rect;
    if let Some(frame) = frame {
        out.extend(cache.frame(renderer, &id, &frame, rect, alpha));
    }
    let control = view.control.is_some();
    let title = if control {
        format!("Agent {number}   ·   You have control")
    } else {
        format!("Agent {number}   ·   View only")
    };
    let buttons = Buttons::place(w);
    let label = Rect::new((buttons.title, 16).into(), (Buttons::TITLE, 36).into());
    out.extend(cache.label(
        renderer,
        &mut state.text_renderer,
        &title,
        label,
        Style::Text,
        alpha,
    ));
    view.layout.stop = buttons.stop;
    view.layout.bring = buttons.bring;
    view.layout.control = buttons.control;
    let bring = match view.bring {
        Bring::Nothing => "No window yet",
        _ => "Bring here",
    };
    let take = if control { "Give back" } else { "Take control" };
    let stop = if view.confirm { "Stop agent?" } else { "Stop" };
    for (text, r, style) in [
        (take, buttons.control, Style::Button),
        (bring, buttons.bring, Style::Button),
        (stop, buttons.stop, Style::Danger),
    ] {
        if r.size.w > 0 {
            out.extend(cache.label(renderer, &mut state.text_renderer, text, r, style, alpha));
        }
    }
    view.layout.tiles.clear();
    let count = screens.len() as i32;
    let pitch = ((w - 32) / count.max(1)).clamp(1, 144);
    for (i, (id, number, size, frame)) in screens.into_iter().enumerate() {
        let tile = fit(
            Rect::new(
                (
                    (w - pitch * count) / 2 + i as i32 * pitch + 6,
                    h - bottom + 14,
                )
                    .into(),
                ((pitch - 12).max(1), (bottom - 46).max(1)).into(),
            ),
            size,
        );
        if let Some(frame) = frame {
            out.extend(cache.frame(renderer, &id, &frame, tile, alpha));
        }
        let caption = if pitch >= 76 {
            format!("Agent {number}")
        } else {
            number.to_string()
        };
        let center = tile.loc.x + tile.size.w / 2;
        let label = Rect::new((center - 36, h - 30).into(), (72, 22).into());
        out.extend(cache.label(
            renderer,
            &mut state.text_renderer,
            &caption,
            label,
            Style::Text,
            alpha,
        ));
        let hit = Rect::new(
            (center - pitch / 2, h - bottom + 8).into(),
            (pitch, (bottom - 8).max(1)).into(),
        );
        view.layout.tiles.push((id, hit));
    }
    out.push(Element::Solid(SolidColorRenderElement::from_buffer(
        &cache.shade,
        (0, 0),
        scale,
        alpha,
        Kind::Unspecified,
    )));
    if let Some((blur, size)) = &cache.blur {
        out.push(element(blur, *size, Rect::from_size(screen), scale, alpha));
    }
    if view.closing || t < 1.0 {
        state.queue_redraw_output(output)
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_preserves_the_run_on_landscape_and_rotated_outputs() {
        for (w, h) in [(1600, 900), (900, 1600), (1111, 727)] {
            let area = Rect::new((32, 68).into(), (w - 64, h - 174).into());
            for size in [(1920, 1080), (640, 2160), (3840, 360)] {
                let r = fit(area, size);
                assert!(area.contains_rect(r));
                let error = (r.size.w * size.1 as i32 - r.size.h * size.0 as i32).abs();
                assert!(error <= size.0.max(size.1) as i32);
                let origin = (81, 16).into();
                let start = picture(r, origin, 0.0);
                assert!(start.contains(origin));
                assert_eq!(picture(r, origin, 1.0), r);
            }
        }
    }
}
