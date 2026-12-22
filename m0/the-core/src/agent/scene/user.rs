//! The user's own mouse and keyboard in a run. The seat is the one the agent
//! uses, so the agent waits while the user has it.
use super::Scene;
use crate::agent::user::{Act, Keys, Note, Shown, Wheel};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState},
    desktop::{find_popup_root_surface, PopupKind, Window, WindowSurfaceType},
    input::{
        keyboard::{FilterResult, Keycode, Layout, XkbConfig},
        pointer::{AxisFrame, ButtonEvent, MotionEvent, RelativeMotionEvent},
    },
    reexports::wayland_server::{protocol::wl_surface::WlSurface, Resource},
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::pointer_constraints::{
        with_pointer_constraint, PointerConstraint, PointerConstraintsHandler,
    },
};

/// Where the user works.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Hand {
    /// On the hidden screen, from Watch.
    Screen,
    /// In a window on the desktop.
    Window,
}

#[derive(Default)]
pub(super) struct User {
    pub hand: Option<Hand>,
    keys: Vec<u32>,
    buttons: Vec<u32>,
    /// Installed on the seat now, if it is not the agent's.
    keymap: Option<String>,
    /// The last time the user did something in a window on the desktop.
    pub last: Option<std::time::Instant>,
    /// The last time the agent started an app.
    pub launched: Option<std::time::Instant>,
    /// The last time somebody did something in the hidden screen: the agent, or
    /// the user in Watch.
    pub acted: Option<std::time::Instant>,
    /// The desktop's clipboard was offered this many times.
    pub offers: u64,
    notes: Vec<Note>,
    caught: bool,
    /// A motion waits for the end of its frame.
    moved: bool,
    /// The frame has its raw motion already.
    raw: bool,
}

/// What agents type on.
pub(super) fn agent_keys() -> XkbConfig<'static> {
    XkbConfig {
        layout: "us",
        variant: "altgr-intl",
        options: Some(String::new()),
        ..Default::default()
    }
}

/// The surface and its place, for pointer events.
pub(super) type Under = (WlSurface, Point<f64, Logical>);

impl Scene {
    /// An agent must not press anything now. The pointer is one for both, so
    /// it stays where the user points.
    pub(super) fn user_busy(&self) -> bool {
        self.user.hand.is_some()
            || !self.user.buttons.is_empty()
            || self.desk.as_ref().is_some_and(|d| d.over.is_some())
    }

    pub(in crate::agent) fn user_note(&mut self) -> Option<Note> {
        (!self.user.notes.is_empty()).then(|| self.user.notes.remove(0))
    }

    pub(in crate::agent) fn act(&mut self, act: Act) {
        let on_screen = self.user.hand == Some(Hand::Screen);
        match act {
            Act::Take(keys) => {
                self.take(Hand::Screen, &keys);
                self.user.caught = false;
                self.cursor = None;
                self.dirty = true;
            }
            Act::Give if on_screen => {
                self.release();
                // A window on the desktop can have kept the keyboard meanwhile.
                if let Some(key) = self.desk.as_ref().and_then(|d| d.focus) {
                    self.focus_pane(key);
                    // What the user just opened here stays here.
                    self.user.acted = self.user.last;
                }
                self.dirty = true;
            }
            Act::Move { x, y, dx, dy } if on_screen => self.move_on_screen((x, y), (dx, dy)),
            Act::Press { button, down } if on_screen => {
                if down {
                    self.raise_under_pointer();
                }
                self.press(button, down);
            }
            Act::Wheel(wheel) if on_screen => self.wheel(&wheel),
            Act::Key { code, down } if on_screen => self.user_key(code, down),
            Act::Locks { layout, caps, num } if on_screen => self.locks(layout, caps, num),
            Act::Look => {
                let windows = self.shown();
                self.user.notes.push(Note::Windows(windows));
            }
            Act::Out { at } => self.pull_out(at),
            Act::Back { window } => self.put_back(window),
            Act::Launch => self.user.launched = Some(std::time::Instant::now()),
            Act::Keep => self.keep(),
            _ => (),
        }
    }

    /// The windows on the hidden screen, the top one first.
    fn shown(&self) -> Vec<Shown> {
        self.space
            .elements()
            .rev()
            .filter_map(|window| {
                let entry = self.entries.iter().find(|e| e.window == *window)?;
                let geo = self.space.element_geometry(window)?;
                Some(Shown {
                    window: entry.handle?,
                    x: geo.loc.x,
                    y: geo.loc.y,
                    w: geo.size.w,
                    h: geo.size.h,
                })
            })
            .take(64)
            .collect()
    }

    /// The window at a point of the hidden screen, or the top one.
    pub(super) fn window_at(&self, at: Option<(f64, f64)>) -> Option<Window> {
        at.and_then(|(x, y)| {
            self.space
                .elements()
                .rev()
                .find(|w| {
                    self.space
                        .element_geometry(w)
                        .is_some_and(|g| g.to_f64().contains((x, y)))
                })
                .cloned()
        })
        .or_else(|| self.space.elements().next_back().cloned())
    }

    pub(super) fn take(&mut self, hand: Hand, keys: &Keys) {
        self.release_live();
        if self.user.hand.is_some_and(|h| h != hand) {
            // Keys and the clipboard stay with the window they were meant for.
            self.release();
        }
        self.user.hand = Some(hand);
        self.user_acted();
        self.user_keymap(&keys.keymap);
        if let Some(keyboard) = self.seat.get_keyboard() {
            if keys.repeat.0 >= 0 && keys.repeat.1 > 0 {
                keyboard.change_repeat_info(keys.repeat.0, keys.repeat.1);
            }
        }
        self.locks(keys.layout, keys.caps, keys.num);
    }

    fn user_acted(&mut self) {
        let now = Some(std::time::Instant::now());
        match self.user.hand {
            Some(Hand::Screen) => self.user.acted = now,
            _ => self.user.last = now,
        }
    }

    /// Lets go of everything the user holds down. The agent may go on.
    pub(super) fn release(&mut self) {
        for key in std::mem::take(&mut self.user.keys) {
            self.send_key(key, false);
        }
        for button in std::mem::take(&mut self.user.buttons) {
            self.send_button(button, false);
        }
        self.forget_clipboard();
        self.user.hand = None;
        self.refresh();
    }

    fn user_keymap(&mut self, keymap: &str) {
        if keymap.is_empty() || self.user.keymap.as_deref() == Some(keymap) {
            return;
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if keyboard
            .set_keymap_from_string(self, keymap.to_owned())
            .is_ok()
        {
            self.user.keymap = Some(keymap.to_owned());
        }
    }

    /// Agents type on a US keyboard, whatever the user has.
    pub(super) fn agent_keymap(&mut self) {
        if self.user.keymap.take().is_some() {
            if let Some(keyboard) = self.seat.get_keyboard() {
                let _ = keyboard.set_xkb_config(self, agent_keys());
                keyboard.change_repeat_info(200, 25);
            }
        }
    }

    pub(super) fn locks(&mut self, layout: u32, caps: bool, num: bool) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let mut mods = keyboard.modifier_state();
        if (mods.caps_lock, mods.num_lock) != (caps, num) {
            mods.caps_lock = caps;
            mods.num_lock = num;
            keyboard.set_modifier_state(mods);
        }
        keyboard.with_xkb_state(self, |mut xkb| {
            let count = xkb.xkb().lock().map_or(0, |x| x.layouts().count());
            if (layout as usize) < count {
                // Also tells the app about the locks above.
                xkb.set_layout(Layout(layout));
            }
        });
    }

    pub(super) fn user_key(&mut self, code: u32, down: bool) {
        if down {
            if self.user.keys.contains(&code) {
                return;
            }
            self.user.keys.push(code);
            self.user_acted();
        } else {
            // Held from before the user came here, so the app never saw it.
            let Some(i) = self.user.keys.iter().position(|k| *k == code) else {
                return;
            };
            self.user.keys.remove(i);
        }
        self.send_key(code, down);
    }

    fn send_key(&mut self, code: u32, down: bool) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let time = self.time();
        keyboard.input::<(), _>(
            self,
            Keycode::new(code),
            if down {
                KeyState::Pressed
            } else {
                KeyState::Released
            },
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }

    pub(super) fn press(&mut self, button: u32, down: bool) {
        if down {
            if self.user.buttons.contains(&button) {
                return;
            }
            self.user.buttons.push(button);
            self.user_acted();
            let under = self.seat.get_pointer().and_then(|p| p.current_focus());
            self.leave_menus(under.as_ref());
        } else {
            let held = self.user.buttons.iter().position(|b| *b == button);
            match held {
                Some(i) => {
                    self.user.buttons.remove(i);
                }
                // The press went to the window, the release to its new menu.
                None if self.user.hand == Some(Hand::Window) => (),
                None => return,
            }
        }
        self.send_button(button, down);
    }

    /// The pointer left the app. It does that with a button down when the
    /// desktop takes over to move or resize the window, and then the app hears
    /// nothing about the release, like with any other window.
    pub(super) fn away(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        self.point(None, pointer.current_location());
        let held = std::mem::take(&mut self.user.buttons);
        if !held.is_empty() {
            // Only now does the app lose the pointer.
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), self.time());
        }
        for button in held {
            self.send_button(button, false);
        }
    }

    fn send_button(&mut self, button: u32, down: bool) {
        self.settle();
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let event = ButtonEvent {
            button,
            state: if down {
                ButtonState::Pressed
            } else {
                ButtonState::Released
            },
            serial: SERIAL_COUNTER.next_serial(),
            time: self.time(),
        };
        pointer.button(self, &event);
        pointer.frame(self);
    }

    pub(super) fn wheel(&mut self, wheel: &Wheel) {
        self.settle();
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let mut frame = AxisFrame::new(self.time());
        if let Some(source) = wheel.source {
            frame = frame.source(match source {
                1 => AxisSource::Finger,
                2 => AxisSource::Continuous,
                3 => AxisSource::WheelTilt,
                _ => AxisSource::Wheel,
            });
        }
        for (axis, value, v120, stop) in [
            (Axis::Horizontal, wheel.value.0, wheel.v120.0, wheel.stop.0),
            (Axis::Vertical, wheel.value.1, wheel.v120.1, wheel.stop.1),
        ] {
            if value != 0.0 {
                frame = frame.value(axis, value);
            }
            if v120 != 0 {
                frame = frame.v120(axis, v120);
            }
            if stop {
                frame = frame.stop(axis);
            }
        }
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// Moves the pointer. [`Self::settle`] completes it.
    pub(super) fn point(&mut self, under: Option<Under>, at: Point<f64, Logical>) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let event = MotionEvent {
            location: at,
            serial: SERIAL_COUNTER.next_serial(),
            time: self.time(),
        };
        let focus = under.as_ref().map(|u| &u.0);
        let new = focus.is_some() && pointer.current_focus().as_ref() != focus;
        pointer.motion(self, under.clone(), &event);
        if new {
            // Xwayland only notes the place of a motion, not of an enter.
            pointer.frame(self);
            pointer.motion(self, under, &event);
        }
        self.user.moved = true;
    }

    /// The raw part of a motion. Xwayland needs it in the same frame as the
    /// place, or it moves the pointer twice.
    pub(super) fn nudge(&mut self, delta: (f64, f64), raw: (f64, f64)) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let at = pointer.current_location();
        // The place only matters to a new focus, and this keeps the old one.
        let Some(focus) = pointer.current_focus() else {
            return;
        };
        if self.user.raw {
            self.settle();
        }
        pointer.relative_motion(
            self,
            Some((focus, at)),
            &RelativeMotionEvent {
                delta: delta.into(),
                delta_unaccel: raw.into(),
                utime: self.start.elapsed().as_micros() as u64,
            },
        );
        self.user.moved = true;
        self.user.raw = true;
    }

    /// Ends the frame of the last motion.
    pub(super) fn settle(&mut self) {
        self.user.raw = false;
        if std::mem::take(&mut self.user.moved) {
            if let Some(pointer) = self.seat.get_pointer() {
                pointer.frame(self);
            }
        }
    }

    fn move_on_screen(&mut self, (x, y): (f64, f64), delta: (f64, f64)) {
        let caught = self.hold_pointer(true);
        if caught != self.user.caught {
            self.user.caught = caught;
            self.user.notes.push(Note::Caught(caught));
        }
        if !caught {
            let (w, h) = self.size;
            let at: Point<f64, Logical> = (
                x.clamp(0.0, f64::from(w) - 1.0),
                y.clamp(0.0, f64::from(h) - 1.0),
            )
                .into();
            let under = self.space.element_under(at).and_then(|(window, origin)| {
                let (surface, offset) =
                    window.surface_under(at - origin.to_f64(), WindowSurfaceType::ALL)?;
                Some((surface, (offset + origin).to_f64()))
            });
            self.point(under, at);
        }
        if delta != (0.0, 0.0) {
            self.nudge(delta, delta);
        }
        self.settle();
    }

    fn raise_under_pointer(&mut self) {
        let Some(at) = self.seat.get_pointer().map(|p| p.current_location()) else {
            return;
        };
        let window = self.space.element_under(at).map(|(w, _)| w.clone());
        if let Some(window) = window {
            if self.space.elements().next_back() != Some(&window) {
                self.space.raise_element(&window, false);
                self.dirty = true;
                self.refresh();
            }
        }
    }

    /// Whether the app under the pointer holds it in place. With `grant` an app
    /// that asked for it gets it.
    pub(super) fn hold_pointer(&self, grant: bool) -> bool {
        let Some(pointer) = self.seat.get_pointer() else {
            return false;
        };
        let Some(focus) = pointer.current_focus() else {
            return false;
        };
        with_pointer_constraint(&focus, &pointer, |constraint| {
            let Some(constraint) = constraint else {
                return false;
            };
            if grant && !constraint.is_active() {
                constraint.activate();
            }
            constraint.is_active() && matches!(&*constraint, PointerConstraint::Locked(_))
        })
    }

    /// Menus that asked to close on a click somewhere else.
    pub(super) fn leave_menus(&mut self, under: Option<&WlSurface>) {
        self.menus.retain(|m| m.alive());
        let same = |menu: &WlSurface| under.is_some_and(|u| u.id().same_client_as(&menu.id()));
        // An app sees clicks in its own windows and closes its menus by itself.
        if self.menus.iter().any(|m| !same(m.wl_surface())) {
            for menu in self.menus.drain(..).rev() {
                menu.send_popup_done();
            }
        }
    }

    /// The open menu that has the keyboard, if it belongs to `window`.
    pub(super) fn menu_of(&self, window: &Window) -> Option<WlSurface> {
        let top = window.toplevel()?.wl_surface();
        self.menus
            .iter()
            .rev()
            .filter(|m| m.alive())
            .find(|m| {
                find_popup_root_surface(&PopupKind::Xdg((*m).clone()))
                    .is_ok_and(|root| root == *top)
            })
            .map(|m| m.wl_surface().clone())
    }

    /// The keyboard is in this window or in one of its menus.
    pub(super) fn has_keyboard(&self, window: &Window) -> bool {
        let Some(focus) = self.seat.get_keyboard().and_then(|k| k.current_focus()) else {
            return false;
        };
        window.toplevel().is_some_and(|t| *t.wl_surface() == focus)
            || self.menu_of(window) == Some(focus)
    }

    /// The part of the hidden screen that apps can use.
    pub(super) fn bounds(&self) -> Rectangle<i32, Logical> {
        Rectangle::from_size(self.size.into())
    }
}

impl PointerConstraintsHandler for Scene {
    fn new_constraint(&mut self, _: &WlSurface, _: &smithay::input::pointer::PointerHandle<Self>) {}

    fn cursor_position_hint(
        &mut self,
        _: &WlSurface,
        _: &smithay::input::pointer::PointerHandle<Self>,
        _: Point<f64, Logical>,
    ) {
    }
}
smithay::delegate_pointer_constraints!(Scene);
