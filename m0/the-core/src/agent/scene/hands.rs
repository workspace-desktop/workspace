use super::{Scene, TargetBuffer};
use crate::agent::input::{Button, Gesture, Input};
use smithay::{
    backend::{
        input::{Axis, AxisSource, ButtonState, KeyState},
        renderer::utils::{CommitCounter, RendererSurfaceStateUserData},
    },
    desktop::{Window, WindowSurfaceType},
    input::{
        keyboard::{FilterResult, Keycode},
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    reexports::wayland_server::{backend::ObjectId, protocol::wl_surface::WlSurface, Resource},
    utils::{Logical, Physical, Point, Rectangle, SERIAL_COUNTER},
};

type Checked<T> = Result<T, &'static str>;
type Position = Point<i32, Logical>;

use crate::live::keys::{keys, Chord, MODIFIERS};

struct Hit {
    at: Position,
    surface: WlSurface,
    origin: Position,
}

impl Scene {
    pub(in crate::agent) fn prepare(&mut self, input: &Input) -> Checked<(u64, Vec<Chord>)> {
        let handle = input.validate(&self.id)?;
        if self.user_busy() {
            return Err("UserInControl");
        }
        self.agent_keymap();
        let chords = if matches!(
            input.action,
            Gesture::Type(_) | Gesture::Replace(_) | Gesture::Key(_)
        ) {
            let keyboard = self.seat.get_keyboard().ok_or("NotFocused")?;
            keyboard.with_xkb_state(self, |ctx| {
                let xkb = ctx.xkb().lock().map_err(|_| "InvalidKey")?;
                // SAFETY: the temporary state and all keymap references die inside this lock.
                keys(
                    unsafe { xkb.keymap() },
                    xkb.active_layout().0,
                    &input.action,
                )
            })?
        } else {
            vec![]
        };
        Ok((handle, chords))
    }

    fn window(&self, handle: u64) -> Checked<&Window> {
        self.entries
            .iter()
            .find(|e| e.handle == Some(handle) && !e.out)
            .map(|e| &e.window)
            .ok_or("InvalidWindow")
    }

    // Only commits in the target tree can satisfy a request for its next picture.
    pub(in crate::agent) fn stamp(&self, handle: u64) -> Option<Vec<(ObjectId, CommitCounter)>> {
        let mut stamp = vec![];
        self.window(handle).ok()?.with_surfaces(|surface, states| {
            if let Some(renderer) = states.data_map.get::<RendererSurfaceStateUserData>() {
                if let Ok(state) = renderer.lock() {
                    stamp.push((surface.id(), state.current_commit()));
                }
            }
        });
        Some(stamp)
    }

    fn hit(&self, target: &Window, local: Position) -> Checked<Hit> {
        let geo = self.space.element_geometry(target).ok_or("InvalidWindow")?;
        if !Rectangle::from_size(geo.size).contains(local) {
            return Err("OutsideWindow");
        }
        let at = geo.loc + local;
        if !Rectangle::from_size(self.size.into()).contains(at) {
            return Err("OutsideWindow");
        }
        for window in self.space.elements().rev() {
            let origin =
                self.space.element_location(window).ok_or("InvalidWindow")? - window.geometry().loc;
            let hit = window.surface_under((at - origin).to_f64(), WindowSurfaceType::ALL);
            if window == target {
                let (surface, offset) = hit.ok_or("OutsideWindow")?;
                return Ok(Hit {
                    at,
                    surface,
                    origin: origin + offset,
                });
            }
            // An input-transparent overlay can still hide the pixels underneath.
            if hit.is_some()
                || self
                    .space
                    .element_bbox(window)
                    .is_some_and(|g| g.contains(at))
            {
                return Err("Covered");
            }
        }
        Err("InvalidWindow")
    }

    pub(super) fn time(&self) -> u32 {
        self.start.elapsed().as_millis() as u32
    }

    // Each batch ends with no pressed keys or buttons. Never yield to the
    // display or return an error between pressing and releasing a button.
    pub(in crate::agent) fn deliver(
        &mut self,
        handle: u64,
        input: &Input,
        chords: &[Chord],
        first: bool,
    ) -> Checked<()> {
        if self.user_busy() {
            return Err("UserInControl");
        }
        let target = self.window(handle)?.clone();
        if first {
            self.release_live();
        }
        let (title, app) = crate::overview::window_metadata(&target);
        if self.fields.sensitive(&target) || !crate::live::eyes::allowed(&title, &app) {
            return Err("InvalidWindow");
        }
        // Only text takes several batches, and typing can open suggestions.
        // Focus decides where the rest goes.
        if first
            && (self.revision != input.revision
                || input.control_frame.is_some_and(|id| {
                    self.dirty
                        || self.read_serial != id
                        || self
                            .read_watch
                            .as_ref()
                            .is_none_or(|(_, pid)| !crate::live::controls::alive(pid))
                }))
        {
            return Err("StaleGeometry");
        }
        let keyboard = self.seat.get_keyboard().ok_or("NotFocused")?;
        let pointer = self.seat.get_pointer().ok_or("OutsideWindow")?;
        if keyboard.is_grabbed() || pointer.is_grabbed() {
            return Err("GrabActive");
        }
        self.user.acted = Some(std::time::Instant::now());
        let (x, y) = match input.action {
            Gesture::Live(ref step) => return self.live_step(handle, target, step),
            Gesture::Type(_) | Gesture::Replace(_) | Gesture::Key(_) => {
                if !self.has_keyboard(&target) {
                    return Err("NotFocused");
                }
                let mut send = |key, state| {
                    let time = self.time();
                    keyboard.input::<(), _>(
                        self,
                        Keycode::new(key),
                        state,
                        SERIAL_COUNTER.next_serial(),
                        time,
                        |_, _, _| FilterResult::Forward,
                    );
                };
                for chord in chords {
                    for (flag, key) in MODIFIERS {
                        if chord.modifiers & flag != 0 {
                            send(key, KeyState::Pressed);
                        }
                    }
                    send(chord.key, KeyState::Pressed);
                    send(chord.key, KeyState::Released);
                    for (flag, key) in MODIFIERS.into_iter().rev() {
                        if chord.modifiers & flag != 0 {
                            send(key, KeyState::Released);
                        }
                    }
                }
                return Ok(());
            }
            Gesture::Move { x, y }
            | Gesture::Click { x, y, .. }
            | Gesture::Drag { x, y, .. }
            | Gesture::Scroll { x, y, .. } => (x, y),
        };
        let hit = self.hit(&target, (x, y).into())?;
        let mut path = vec![];
        if let Gesture::Drag { to_x, to_y, .. } = input.action {
            let end = self.hit(&target, (to_x, to_y).into())?;
            let interpolate = |a: i32, b: i32, i: i64| {
                (i64::from(a) + (i64::from(b) - i64::from(a)) * i / 16) as i32
            };
            for i in 1..16 {
                let local = (interpolate(x, to_x, i), interpolate(y, to_y, i));
                path.push(self.hit(&target, local.into())?);
            }
            path.push(end);
        }
        if matches!(input.action, Gesture::Click { .. } | Gesture::Drag { .. })
            && self.space.elements().next_back() != Some(&target)
        {
            self.space.raise_element(&target, false);
            self.refresh();
        }
        if matches!(input.action, Gesture::Click { .. } | Gesture::Drag { .. }) {
            self.leave_menus(Some(&hit.surface));
        }
        let motion = |scene: &mut Self, hit: Hit| {
            scene.cursor = Some(hit.at);
            scene.dirty = true;
            pointer.motion(
                scene,
                Some((hit.surface, hit.origin.to_f64())),
                &MotionEvent {
                    location: hit.at.to_f64(),
                    serial: SERIAL_COUNTER.next_serial(),
                    time: scene.time(),
                },
            );
            pointer.frame(scene);
        };
        motion(self, hit);
        match input.action {
            Gesture::Scroll { steps, .. } => {
                let axis = AxisFrame::new(self.time())
                    .source(AxisSource::Wheel)
                    .v120(Axis::Vertical, steps * 120)
                    .value(Axis::Vertical, f64::from(steps) * 15.0);
                pointer.axis(self, axis);
                pointer.frame(self);
            }
            Gesture::Click { .. } | Gesture::Drag { .. } => {
                let (button, count) = match input.action {
                    Gesture::Click {
                        button: Button::Right,
                        ..
                    } => (0x111, 1),
                    Gesture::Click {
                        button: Button::Middle,
                        ..
                    } => (0x112, 1),
                    Gesture::Click {
                        button: Button::Double,
                        ..
                    } => (0x110, 2),
                    _ => (0x110, 1),
                };
                let send = |scene: &mut Self, state| {
                    pointer.button(
                        scene,
                        &ButtonEvent {
                            button,
                            state,
                            serial: SERIAL_COUNTER.next_serial(),
                            time: scene.time(),
                        },
                    );
                    pointer.frame(scene);
                };
                for _ in 0..count {
                    send(self, ButtonState::Pressed);
                    for hit in path.drain(..) {
                        motion(self, hit);
                    }
                    send(self, ButtonState::Released);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl TargetBuffer {
    // Draw only into Watch's private XRGB frame, after Pixman has finished.
    pub(super) fn draw_cursor(&mut self, at: Point<i32, Physical>) {
        let (width, height) = (self.width, self.height);
        let pixels = self.mapping_mut();
        for (dy, row) in [
            "#",
            "##",
            "#o#",
            "#oo#",
            "#ooo#",
            "#oooo#",
            "#ooooo#",
            "#oooooo#",
            "#ooooooo#",
            "#oooooooo#",
            "#ooooooooo#",
            "#oooooo#####",
            "#ooo#oo#",
            "#oo##oo#",
            "#o#  #oo#",
            "##   #oo#",
            "      #oo#",
            "      #oo#",
            "       ##",
        ]
        .iter()
        .enumerate()
        {
            for (dx, c) in row.bytes().enumerate() {
                let (x, y) = (at.x as usize + dx, at.y as usize + dy);
                if x < width && y < height && c != b' ' {
                    let i = 4 * (y * width + x);
                    let color = if c == b'#' { 0xff121622u32 } else { 0xfffafaff };
                    pixels[i..i + 4].copy_from_slice(&color.to_ne_bytes());
                }
            }
        }
    }
}

use std::time::{Duration, Instant};
use voice_protocol::live::{Button as LiveButton, Point as Look, Step};

pub(super) struct Held {
    surface: WlSurface,
    handle: u64,
    keys: Vec<u32>,
    buttons: Vec<u32>,
    look: Option<Look>,
    start: Instant,
    end: Instant,
    next: Instant,
    fraction: f64,
}

impl Scene {
    pub(in crate::agent) fn hold_deadline(&self) -> Option<Instant> {
        self.held.as_ref().map(|h| h.next)
    }

    fn send_live(&mut self, keys: &[u32], buttons: &[u32], down: bool) {
        if let Some(keyboard) = self.seat.get_keyboard() {
            for &k in keys {
                keyboard.input::<(), _>(
                    self,
                    Keycode::new(k),
                    if down {
                        KeyState::Pressed
                    } else {
                        KeyState::Released
                    },
                    SERIAL_COUNTER.next_serial(),
                    self.time(),
                    |_, _, _| FilterResult::Forward,
                );
            }
        }
        if let Some(pointer) = self.seat.get_pointer() {
            for &button in buttons {
                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state: if down {
                            ButtonState::Pressed
                        } else {
                            ButtonState::Released
                        },
                        serial: SERIAL_COUNTER.next_serial(),
                        time: self.time(),
                    },
                );
                pointer.frame(self);
            }
        }
    }

    pub(in crate::agent) fn release_live(&mut self) {
        if let Some(h) = self.held.take() {
            self.send_live(&h.keys, &h.buttons, false);
        }
    }

    pub(in crate::agent) fn tick_live(&mut self) {
        let Some(mut h) = self.held.take() else {
            return;
        };
        let now = Instant::now();
        let pointer = self.seat.get_pointer();
        let safe = self
            .seat
            .get_keyboard()
            .is_some_and(|k| k.current_focus() == Some(h.surface.clone()))
            && !self.user_busy()
            && self.window(h.handle).is_ok_and(|win| {
                let (title, app) = crate::overview::window_metadata(win);
                !self.fields.sensitive(win) && crate::live::eyes::allowed(&title, &app)
            });
        if safe && now >= h.next {
            if let (Some(look), Some(pointer)) = (h.look, pointer) {
                let fraction = (now.duration_since(h.start).as_secs_f64()
                    / h.end.duration_since(h.start).as_secs_f64())
                .min(1.);
                let f = fraction - h.fraction;
                let delta = (f64::from(look.x) * f, f64::from(look.y) * f).into();
                let origin = self
                    .space
                    .element_under(pointer.current_location())
                    .map(|(_, pos)| pos.to_f64())
                    .unwrap_or_default();
                pointer.relative_motion(
                    self,
                    Some((h.surface.clone(), origin)),
                    &smithay::input::pointer::RelativeMotionEvent {
                        delta,
                        delta_unaccel: delta,
                        utime: self.start.elapsed().as_micros() as u64,
                    },
                );
                pointer.frame(self);
                h.fraction = fraction;
                h.next = (now + Duration::from_millis(8)).min(h.end);
            }
        }
        if !safe || now >= h.end {
            self.send_live(&h.keys, &h.buttons, false);
        } else {
            self.held = Some(h);
        }
    }

    fn live_step(&mut self, handle: u64, target: Window, step: &Step) -> Checked<()> {
        if !step.valid() {
            return Err("InvalidKey");
        }
        if let Step::Focus { window } = step {
            if *window != handle {
                return Err("InvalidWindow");
            }
            self.space.raise_element(&target, false);
            self.refresh();
            return Ok(());
        }
        let Step::Hold {
            keys: names,
            buttons,
            look,
            ms,
        } = step
        else {
            return Err("InvalidKey");
        };
        let keyboard = self.seat.get_keyboard().ok_or("NotFocused")?;
        let surface = target
            .toplevel()
            .ok_or("InvalidWindow")?
            .wl_surface()
            .clone();
        if keyboard.current_focus().as_ref() != Some(&surface) {
            return Err("NotFocused");
        }
        if (!buttons.is_empty() || look.is_some())
            && self
                .seat
                .get_pointer()
                .and_then(|p| p.current_focus())
                .as_ref()
                != Some(&surface)
        {
            return Err("NotFocused");
        }
        let mut down = vec![];
        for name in names {
            let chord = keyboard.with_xkb_state(self, |ctx| {
                let xkb = ctx.xkb().lock().map_err(|_| "InvalidKey")?;
                // SAFETY: the temporary state dies inside the lock.
                keys(
                    unsafe { xkb.keymap() },
                    xkb.active_layout().0,
                    &Gesture::Key(name.clone()),
                )
            })?;
            let c = chord.first().ok_or("InvalidKey")?;
            if c.modifiers != 0 || down.contains(&c.key) {
                return Err("InvalidKey");
            }
            down.push(c.key);
        }
        let mut pressed = vec![];
        for button in buttons {
            let code = match button {
                LiveButton::Left => 0x110,
                LiveButton::Right => 0x111,
                LiveButton::Middle => 0x112,
                _ => return Err("InvalidKey"),
            };
            if pressed.contains(&code) {
                return Err("InvalidKey");
            }
            pressed.push(code);
        }
        if look.is_some() {
            self.hold_pointer(true);
        }
        self.send_live(&down, &pressed, true);
        let start = Instant::now();
        let end = start + Duration::from_millis((*ms).into());
        self.held = Some(Held {
            surface,
            handle,
            keys: down,
            buttons: pressed,
            look: *look,
            start,
            end,
            next: if look.is_some() { start } else { end },
            fraction: 0.,
        });
        Ok(())
    }
}
