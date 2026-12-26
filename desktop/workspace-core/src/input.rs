//! Input handling: route winit keyboard/pointer events to the focused surface.
//!
//! Lifted from smallvil. Pointer-button press also raises + focuses the window
//! under the cursor (click-to-focus).

use crate::overview::Dragged;
use smithay::utils::{Logical, Point};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
        KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    input::{
        keyboard::{keysyms, xkb, FilterResult},
        pointer::{
            AxisFrame, ButtonEvent, Focus, GrabStartData as PointerGrabStartData, MotionEvent,
            RelativeMotionEvent,
        },
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, SERIAL_COUNTER},
};

use crate::grabs::GutterResizeGrab;
use crate::layout::PointerAction;
use crate::state::WorkspaceCore;

/// Whether a scroll event moves anything: one without a distance ends a scroll.
fn scrolls<I: InputBackend>(event: &I::PointerAxisEvent) -> bool {
    [Axis::Horizontal, Axis::Vertical].into_iter().any(|axis| {
        event.amount(axis).is_some_and(|a| a != 0.0)
            || event.amount_v120(axis).is_some_and(|a| a != 0.0)
    })
}

impl WorkspaceCore {
    /// Show a resize cursor when the pointer is over something draggable.
    ///
    /// The compositor drew ONE cursor and never changed it, so every grab affordance
    /// it owns was invisible — the reason a mouse-driven tiler reads as having no
    /// grab points at all. Only applied where the compositor actually owns the
    /// pointer (no client surface under it, i.e. in the gap between tiles): inside a
    /// window the client sets its own cursor on enter, and overriding it there would
    /// strand the wrong shape until the pointer left and came back.
    pub(crate) fn update_resize_hint(&mut self, pos: Point<f64, Logical>) {
        if self.overview_showing() || self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            return;
        }
        let client_owns_cursor =
            self.space.element_under(pos).is_some() || self.chrome_surface_under(pos).is_some();
        let icon = if client_owns_cursor {
            None
        } else {
            let out = self.output_name_at(pos);
            self.with_layout_on(&out, |layout, _, _| {
                layout.gutter_axis_at(pos, crate::layout::GUTTER_HOVER_SLOP)
            })
            .map(|axis| match axis {
                // A split laid out along X puts its children side by side, so the
                // strip between them is dragged left/right.
                crate::layout::Orientation::Horizontal => {
                    smithay::input::pointer::CursorIcon::EwResize
                }
                crate::layout::Orientation::Vertical => {
                    smithay::input::pointer::CursorIcon::NsResize
                }
            })
        };
        if icon == self.resize_hint {
            return;
        }
        // Only ever clear a hint WE set: a client that owns the cursor here has
        // already told us what it wants.
        if icon.is_none() && !client_owns_cursor {
            self.cursor_status = smithay::input::pointer::CursorImageStatus::default_named();
        }
        if let Some(i) = icon {
            self.cursor_status = smithay::input::pointer::CursorImageStatus::Named(i);
        }
        self.resize_hint = icon;
        self.queue_redraw();
    }

    /// The logical position a point of the DRAWN, pulse-scaled frame corresponds
    /// to: the inverse of the scale around the centre of the screen the point is
    /// on, clamped to that screen. Identity when no pulse is running.
    fn unpulse(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        let Some(s) = self.hotplug_pulse_scale() else {
            return pos;
        };
        if s <= 0.0 || (s - 1.0).abs() < f64::EPSILON {
            return pos;
        }
        let Some(geo) = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .find(|g| g.to_f64().contains(pos))
        else {
            return pos;
        };
        let g = geo.to_f64();
        let cx = g.loc.x + g.size.w / 2.0;
        let cy = g.loc.y + g.size.h / 2.0;
        let x = (cx + (pos.x - cx) / s).clamp(g.loc.x, g.loc.x + g.size.w - 1.0);
        let y = (cy + (pos.y - cy) / s).clamp(g.loc.y, g.loc.y + g.size.h - 1.0);
        (x, y).into()
    }
    /// Which settings the device `device_id` (a libinput sysname) takes.
    fn pointer(&self, device_id: &str) -> &crate::inputcfg::Pointer {
        let known = self.pointers.get(device_id);
        known.unwrap_or(&crate::inputcfg::UNKNOWN_POINTER)
    }
    /// The scroll multiplier for one device.
    fn scroll_multiplier_for(&self, device_id: &str) -> f64 {
        if device_id.starts_with(crate::gamepad::backend::ID_PREFIX) {
            // It has its own speed setting.
            return 1.0;
        }
        self.input_cfg.scroll_multiplier(self.pointer(device_id))
    }
    /// A scaled v120 delta as the whole number the wire carries, keeping the
    /// fraction for the next event on the same device and axis (0 = horizontal,
    /// 1 = vertical). A high-resolution wheel scaled by 0.5 is a stream of 30s that
    /// would otherwise all truncate to 0.
    fn v120_whole(&mut self, device_id: &str, axis: u8, scaled: f64) -> i32 {
        let carry = self
            .scroll_v120_carry
            .entry((device_id.to_string(), axis))
            .or_insert(0.0);
        let total = *carry + scaled;
        let whole = total.trunc();
        *carry = total - whole;
        whole as i32
    }
    /// Handle an extra mouse button bound to an action. Returns true when the
    /// event was consumed (the press ran the action; the release is swallowed so
    /// the client never sees half a click). The main three buttons are never
    /// consumed, whatever the config says.
    fn consume_extra_button(
        &mut self,
        button: u32,
        state: ButtonState,
        device_id: &str,
        pointer_grabbed: bool,
    ) -> bool {
        // A release whose press was consumed is swallowed whatever else is going
        // on — the client must never see half a click.
        if state == ButtonState::Released {
            return self
                .swallowed_buttons
                .remove(&(device_id.to_string(), button));
        }
        if matches!(button, 0x110..=0x112) {
            return false;
        }
        // Mid-drag (a move, a resize, a gutter or tile drag) the grab owns the
        // pointer: switching workspace or minimising the window underneath it
        // would leave the grab's release working on a layout that is gone.
        // The press goes to the grab like any other button.
        if pointer_grabbed {
            return false;
        }
        // A trusted modal owns every input event; a shell action running
        // underneath it would be exactly the bypass the modal role exists to
        // prevent. The press goes on to the modal like any other.
        if self.modal.as_ref().is_some_and(|s| s.alive()) {
            return false;
        }
        // While the Alt+Tab switcher is open, pointer presses select a tile or
        // dismiss the overlay rather than firing desktop extra-button actions.
        if self.switcher.is_open() {
            return false;
        }
        let pointer = self.pointer(device_id);
        let Some(action) = self.input_cfg.button_action(pointer, button) else {
            return false;
        };
        if action == crate::inputcfg::ButtonAction::Passthrough {
            return false;
        }
        // Keyed by device too: two mice pressing the same code must each keep
        // their own release to swallow.
        self.swallowed_buttons
            .insert((device_id.to_string(), button));
        // A bound button IS the gesture; a Super held meanwhile must not fire the
        // bare-Super overview on its release as well.
        self.pending_super_overview = false;
        self.run_button_action(action);
        true
    }
    pub(crate) fn run_button_action(&mut self, action: crate::inputcfg::ButtonAction) {
        use crate::inputcfg::ButtonAction as A;
        use smithay::wayland::shell::xdg::XdgShellHandler;
        match action {
            A::Passthrough => {}
            A::Overview => self.toggle_overview(),
            A::Launcher => self.toggle_launcher(),
            A::WorkspacePrev | A::WorkspaceNext => {
                let step: i32 = if action == A::WorkspacePrev { -1 } else { 1 };
                let last = self.workspaces.len() as i32 - 1;
                if last >= 0 {
                    let next = (self.active_workspace as i32 + step).clamp(0, last);
                    if next as usize != self.active_workspace {
                        self.activate_workspace(next as u32);
                        self.queue_redraw();
                    }
                }
            }
            A::Minimize | A::Maximize | A::CloseWindow => {
                let Some(window) = self.focused_window() else {
                    return;
                };
                match action {
                    A::Minimize => {
                        self.minimize_window(&window);
                    }
                    A::Maximize => {
                        if let Some(t) = window.toplevel().cloned() {
                            if crate::layout::premaximize_geometry(&window).is_some() {
                                self.unmaximize_request(t);
                            } else {
                                self.maximize_request(t);
                            }
                        }
                    }
                    A::CloseWindow => {
                        if let Some(t) = window.toplevel() {
                            t.send_close();
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    /// The window that has keyboard focus, if it is a mapped toplevel.
    pub(crate) fn focused_window(&self) -> Option<smithay::desktop::Window> {
        let focus = self.seat.get_keyboard()?.current_focus()?;
        self.space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| *t.wl_surface() == focus))
            .cloned()
    }
    /// Remember that the key event with `serial` just went to `focus`'s client, so a
    /// popup grab that client asks for with this serial is accepted (see
    /// [`crate::inputserial`]). Call it after the event was delivered, with the focus
    /// it was delivered to. An event nobody received (`None`) records nothing; see
    /// [`Self::process_input_event`] for what an undelivered press does.
    pub(crate) fn note_input_delivered(
        &mut self,
        serial: smithay::utils::Serial,
        focus: Option<WlSurface>,
    ) {
        let client = focus
            .and_then(|s| smithay::reexports::wayland_server::Resource::client(&s))
            .map(|c| c.id());
        self.recent_inputs
            .note(serial.into(), client, std::time::Instant::now());
    }
    /// The same for a button event, with `grab` the pointer grab it ran through,
    /// taken from [`Self::button_grab`] just before `pointer.button`.
    pub(crate) fn note_button_delivered(
        &mut self,
        serial: smithay::utils::Serial,
        grab: crate::inputserial::ButtonGrab,
        focus: Option<WlSurface>,
    ) {
        let client = focus
            .and_then(|s| smithay::reexports::wayland_server::Resource::client(&s))
            .map(|c| c.id());
        self.recent_inputs
            .note_button(serial.into(), grab, client, std::time::Instant::now());
    }
    /// Which kind of pointer grab the next button event will run through. Only
    /// smithay's implicit click grab and a client's popup grab hand the event to the
    /// pointer focus; every other grab is the compositor's own (move, resize, gutter,
    /// rio) or a drag and drop, and a release that ends one restores pointer focus to a
    /// client that never saw the button. Call it outside any grab callback.
    pub(crate) fn button_grab(
        pointer: &smithay::input::pointer::PointerHandle<WorkspaceCore>,
    ) -> crate::inputserial::ButtonGrab {
        use crate::inputserial::ButtonGrab;
        pointer
            .with_grab(|_, g| {
                if g.is::<smithay::input::pointer::ClickGrab<WorkspaceCore>>()
                    || g.is::<smithay::desktop::PopupPointerGrab<WorkspaceCore>>()
                {
                    ButtonGrab::ToFocus
                } else {
                    ButtonGrab::Other
                }
            })
            .unwrap_or(ButtonGrab::None)
    }
    pub(crate) fn reset_lock_shortcuts(&mut self) {
        self.pending_super_overview = false;
        self.last_super_tap = None;
        self.shortcut_keys.clear();
        self.picker_keys.clear();
        self.switcher_commit_pending = None;
        self.switcher.swallowed_keys.clear();
        self.pending_overview_releases.clear();
        self.snap.held.clear();
        self.pending_tab_release = false;
        self.swallowed_buttons.clear();
        self.lock
            .released_buttons
            .extend(self.lock.held_buttons.drain());
    }

    // Record the device before any grab or shell shortcut can consume the press.
    fn lock_button(&mut self, device: String, button: u32, state: ButtonState) -> bool {
        let key = (device, button);
        match state {
            ButtonState::Pressed if self.locked() => {
                self.lock.released_buttons.insert(key);
                true
            }
            ButtonState::Pressed => {
                self.lock.released_buttons.remove(&key);
                self.lock.held_buttons.insert(key);
                false
            }
            ButtonState::Released => {
                self.lock.held_buttons.remove(&key);
                self.lock.released_buttons.remove(&key)
            }
        }
    }

    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        if !matches!(
            &event,
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
        ) {
            // A queued input event can arrive before an expired timer dispatches.
            if self.idle_lock_due() {
                self.request_lock();
            }
            self.idle_activity();
        }
        let press = match &event {
            InputEvent::Keyboard { event, .. } => Some(event.state() == KeyState::Pressed),
            InputEvent::PointerButton { event, .. } => Some(event.state() == ButtonState::Pressed),
            _ => None,
        };
        // Before anything can keep the press: the user does something else now.
        if press == Some(true) {
            self.pending_forward = None;
        }
        if let InputEvent::PointerButton { event, .. } = &event {
            let device = smithay::backend::input::Device::id(&event.device());
            if self.lock_button(device.clone(), event.button_code(), event.state()) {
                // Voice had this press before the screen locked, and waits for its
                // release. Left behind, it would take the release of a later click.
                if event.button_code() == 0x110 && event.state() == ButtonState::Released {
                    self.live_button(&device, false);
                }
                return;
            }
        }
        if let InputEvent::PointerButton { event, .. } = &event {
            if event.button_code() == 0x110
                && (self.live.connected()
                    || event.state() == ButtonState::Released && self.live.button_pending())
                && self.live_button(
                    &smithay::backend::input::Device::id(&event.device()),
                    event.state() == ButtonState::Pressed,
                )
            {
                // Voice kept the press, so no client may open a menu with an older one.
                if event.state() == ButtonState::Pressed {
                    self.recent_inputs.revoke();
                }
                return;
            }
        }
        if !self.live.connected() && self.live.has_permission() {
            if let InputEvent::Keyboard { event, .. } = &event {
                if event.state() == KeyState::Pressed && event.key_code().raw() == 9 {
                    self.live_physical(true);
                }
            }
        } else if self.live.connected() {
            match &event {
                InputEvent::Keyboard { event, .. }
                    if self.voice.live_binding(event.key_code().raw()) =>
                {
                    if event.state() == KeyState::Released {
                        self.finish_live_ink();
                    }
                }
                InputEvent::Keyboard { event, .. } => self.live_key_event(
                    event.state() == KeyState::Pressed,
                    event.key_code().raw() == 9,
                ),
                InputEvent::PointerButton { event, .. }
                    if event.state() == ButtonState::Released => {}
                InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. }
                    if self.voice.held() => {}
                InputEvent::PointerMotion { event, .. } => {
                    let delta = event.delta();
                    self.live_pointer_distance(delta.x.hypot(delta.y));
                }
                InputEvent::PointerMotionAbsolute { event, .. } => {
                    if let (Some(b), Some(pointer)) = (self.outputs_bbox(), self.seat.get_pointer())
                    {
                        let pos = event.position_transformed(b.size) + b.loc.to_f64();
                        let delta = pos - pointer.current_location();
                        self.live_pointer_distance(delta.x.hypot(delta.y));
                    } else {
                        self.live_physical(false);
                    }
                }
                InputEvent::DeviceRemoved { .. } | InputEvent::DeviceAdded { .. } => {}
                _ => self.live_physical(false),
            }
        }
        if let InputEvent::DeviceRemoved { device } = &event {
            let device = smithay::backend::input::Device::id(device);
            self.voice_device_removed(&device);
            self.live_button(&device, false);
        }
        if self.locked() && !matches!(&event, InputEvent::Keyboard { .. }) {
            return;
        }
        // A button or key press that reached no client, because the shell kept it or
        // nothing had focus, revokes every popup grab serial, and a release never moves
        // ownership (see [`crate::inputserial`]). The handler has many early returns,
        // so the check wraps it.
        if let Some(pressed) = press {
            self.recent_inputs.begin_event(pressed);
        }
        self.dispatch_input_event(event);
        if press.is_some() {
            self.recent_inputs.end_event();
            // A key or button may have started a compositor grab (Super+click, a
            // titlebar drag). smithay ends the constraint as the grab clears the
            // pointer focus; the follow-up (the cursor hint, the keyboard blink
            // for browsers) must not wait for the next motion.
            if self.constraints.active.is_some() {
                self.constraint_queue_refresh();
            }
        }
    }

    /// Return true if the compositor consumed the event.
    #[cfg(test)]
    pub(crate) fn route_keyboard_key(
        &mut self,
        phys_key: (String, u32),
        key_state: KeyState,
        event_usec: u64,
    ) -> bool {
        let (dev, code) = phys_key;
        self.route_keyboard_key_with(code, || dev.clone(), key_state, event_usec)
    }

    /// Return true if the compositor consumed the event.
    /// `device_id` is called only when a pending key map is non-empty or a key is intercepted,
    /// so ordinary typing allocates no device-id string.
    fn route_keyboard_key_with(
        &mut self,
        key_code: u32,
        device_id: impl FnMut() -> String,
        key_state: KeyState,
        event_usec: u64,
    ) -> bool {
        let serial = SERIAL_COUNTER.next_serial();
        let time = (event_usec / 1000) as u32;
        let pressed = key_state == KeyState::Pressed;
        let ring = self.magic.armed();
        if pressed {
            self.reset_magic();
        }
        if self.lock.released_keys.remove(&key_code.into()) && !pressed {
            return true;
        }
        if !pressed {
            self.agent_control_key(key_code, false);
        }
        let locked = self.locked();
        // Smithay logs keycodes and symbols at trace level.
        let _quiet = locked.then(|| tracing::dispatcher::set_default(&tracing::Dispatch::none()));
        let keyboard = self.seat.get_keyboard().unwrap();
        use crate::shortcuts::{Action, Builtin};
        use smithay::reexports::wayland_server::Resource;
        use smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitorSeat;
        let inhibitor = keyboard
            .current_focus()
            .and_then(|surface| self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface))
            .filter(|i| i.is_active() && self.inhibitor_allowed(i));
        let mut phys = PhysKey::new(key_code, device_id);
        let mut dispatch = None;
        let mut watch_key = None;
        let mut control_key = false;
        let mut enter = false;
        let mut lock_requested = false;
        let mut voice_action = crate::voice::KeyAction::None;
        self.voice_key_time(event_usec);
        let intercepted = keyboard.input::<(), _>(
            self,
            key_code.into(),
            key_state,
            serial,
            time,
            |state, mods, keysym| {
                // Translate the modified keysym once per event and reuse it below.
                let modified_sym = keysym.modified_sym();
                let raw_sym = modified_sym.raw();
                enter = pressed && matches!(raw_sym, keysyms::KEY_Return | keysyms::KEY_KP_Enter);
                if !locked && state.voice.first_look(key_code, raw_sym, pressed) {
                    let taken = inhibitor.is_some();
                    let first = state.voice_key_first(phys.get(), raw_sym, mods, pressed, taken);
                    if let Some(action) = first {
                        voice_action = action;
                        return FilterResult::Intercept(());
                    }
                }
                if !pressed && state.voice.owns_code(key_code) {
                    let (owned, action) = state.voice_key(phys.get(), raw_sym, mods, false, false);
                    if owned {
                        voice_action = action;
                        return FilterResult::Intercept(());
                    }
                }
                // VT switching must still work during a modal or session lock.
                // Nested sessions have no udev backend and leave it to the host.
                // Only the physical key that switched VTs owes us a release.
                if !state.pending_vt_release.is_empty()
                    && state.pending_vt_release.remove(phys.get()).is_some()
                    && !pressed
                {
                    return FilterResult::Intercept(());
                }
                if let Some(vt) = vt_request(pressed, raw_sym, mods.ctrl && mods.alt) {
                    if let Some(udev) = state.udev.as_mut() {
                        use smithay::backend::session::Session;
                        voice_action = crate::voice::KeyAction::Cancel;
                        tracing::info!(vt, "vt switch requested (ctrl+alt+f{vt})");
                        if let Err(e) = udev.session.change_vt(vt) {
                            tracing::warn!(error = %e, vt, "vt switch failed");
                        }
                        if state.pending_vt_release.len() > 32 {
                            state
                                .pending_vt_release
                                .retain(|_, at| at.elapsed() <= crate::state::VT_PENDING_TTL);
                        }
                        state
                            .pending_vt_release
                            .insert(phys.take_owned(), std::time::Instant::now());
                        return FilterResult::Intercept(());
                    }
                }
                if locked {
                    // Smithay's grab must see releases even between lockers.
                    if keyboard
                        .current_focus()
                        .is_some_and(|s| !state.lock.owns_surface(&s))
                    {
                        return FilterResult::Intercept(());
                    }
                    return FilterResult::Forward;
                }
                if pressed
                    && mods.logo
                    && !mods.ctrl
                    && !mods.alt
                    && crate::shortcuts::fold(raw_sym) == keysyms::KEY_l
                {
                    lock_requested = true;
                    return FilterResult::Intercept(());
                }
                let picker_release = if !state.picker_keys.is_empty() {
                    state.picker_keys.remove(phys.get()).filter(|_| !pressed)
                } else {
                    None
                };
                // A frozen screen shows windows as they were before a GPU
                // loss, not as they are: a window mapped since then could
                // have the focus. Presses reach no one until a new frame is
                // up, and neither do their releases. Keys held from before
                // still release normally, so none sticks.
                if pressed {
                    if crate::udev::display_frozen(state, event_usec) {
                        state.frozen_keys.insert(phys.take_owned());
                        return FilterResult::Intercept(());
                    }
                    // A plain press starts a new pair: a release lost to a
                    // VT switch must not swallow this one's.
                    if !state.frozen_keys.is_empty() {
                        state.frozen_keys.remove(phys.get());
                    }
                } else if !state.frozen_keys.is_empty() && state.frozen_keys.remove(phys.get()) {
                    // A modifier's release goes out, straight to the client:
                    // Smithay counted its press as held, and only a release
                    // the client receives carries the modifier state that
                    // clears it. No shell chord runs on it.
                    if modified_sym.is_modifier_key() {
                        return FilterResult::Forward;
                    }
                    return FilterResult::Intercept(());
                }
                // Consume releases for keys the Alt+Tab switcher
                // intercepted before modal routing so an arriving
                // system modal cannot leave a stale record behind.
                // A fresh press that will be forwarded retires any
                // stale entry from a lost release (for example after a
                // VT switch).
                if !state.switcher.swallowed_keys.is_empty()
                    && consume_switcher_swallowed_key(state, pressed, phys.get())
                {
                    return FilterResult::Intercept(());
                }
                if pressed && raw_sym == keysyms::KEY_Escape {
                    state.magic_escape();
                }
                if pressed && raw_sym == keysyms::KEY_Escape && ring {
                    state
                        .shortcut_keys
                        .insert(phys.take_owned(), std::time::Instant::now());
                    return FilterResult::Intercept(());
                }
                // Settle intercepted keys before a focus change, inhibitor or
                // config reload can route the release to a different owner.
                if !pressed
                    && !state.shortcut_keys.is_empty()
                    && state.shortcut_keys.remove(phys.get()).is_some()
                {
                    return FilterResult::Intercept(());
                }
                let blocked = state.modal.as_ref().is_some_and(|s| s.alive());
                if let Some(enter) = picker_release {
                    if enter
                        && !blocked
                        && inhibitor.is_none()
                        && picker_active(state)
                        && !mods.logo
                        && !mods.ctrl
                        && !mods.alt
                    {
                        state.overview_activate_selection();
                    }
                    return FilterResult::Intercept(());
                }
                if pressed {
                    state.pending_super_overview = false;
                    if !state.shortcut_keys.is_empty() {
                        if let Some(at) = state.shortcut_keys.get_mut(phys.get()) {
                            if !blocked && at.elapsed() < crate::state::SHORTCUT_REPEAT_WINDOW {
                                *at = std::time::Instant::now();
                                return FilterResult::Intercept(());
                            }
                            state.shortcut_keys.remove(phys.get());
                        }
                    }
                }
                if state.agent_watch.is_some() {
                    if !pressed {
                        return FilterResult::Forward;
                    }
                    if state.live_viewer() && state.voice.binding() == raw_sym {
                        let (owned, next) = state.voice_key(phys.get(), raw_sym, mods, true, false);
                        if owned {
                            voice_action = next;
                            return FilterResult::Intercept(());
                        }
                    }
                    state.frozen_keys.insert(phys.take_owned());
                    let give = matches!(raw_sym, keysyms::KEY_Super_L | keysyms::KEY_Super_R);
                    if state.agent_controlled() && !give {
                        control_key = true;
                    } else {
                        watch_key = Some(raw_sym);
                    }
                    return FilterResult::Intercept(());
                }
                use crate::shortcuts::{route, Route};
                let escape = pressed && mods.logo && raw_sym == keysyms::KEY_Escape;
                match route(blocked, inhibitor.is_some(), escape) {
                    Route::Shell => {}
                    Route::Forward => {
                        state.pending_super_overview = false;
                        state.last_super_tap = None;
                        return FilterResult::Forward;
                    }
                    Route::ReleaseInhibitor => {
                        if let Some(i) = &inhibitor {
                            state.revoked_shortcuts = i.wl_surface().client().map(|c| c.id());
                            i.inactivate();
                        }
                        state
                            .shortcut_keys
                            .insert(phys.take_owned(), std::time::Instant::now());
                        return FilterResult::Intercept(());
                    }
                }
                // Type-to-search: while the WINDOW_PICKER stage owns the screen,
                // keystrokes build a live filter query instead of reaching any
                // client. APP_GRID cedes the keyboard to the grid client, so only
                // the plain picker captures here. Modifier chords (Super+X,
                // Ctrl/Alt+key) fall through to the bindings below — only
                // unmodified text / edit keys are search input.
                // A keyboard-interactive LAYER (launcher, screenshot tool)
                // holds keyboard focus: its keys are ITS keys — the overview
                // capture below must not intercept them (belt-and-braces on
                // top of closing the overview when the shot maps).
                if pressed && picker_active(state) {
                    let sym = raw_sym;
                    let chord = mods.logo || mods.ctrl || mods.alt;
                    if sym == keysyms::KEY_Escape && !state.overview.search.is_empty() {
                        state.clear_overview_search();
                        state.queue_redraw();
                        state
                            .shortcut_keys
                            .insert(phys.take_owned(), std::time::Instant::now());
                        return FilterResult::Intercept(());
                    }
                    if !chord {
                        let printable = char::from_u32(xkb::keysym_to_utf32(modified_sym))
                            .filter(|c| !c.is_control());
                        // Tab moves through the results only while searching;
                        // without a query it stays free.
                        let searching = !state.overview.search.is_empty();
                        let is_edit = matches!(
                            sym,
                            keysyms::KEY_BackSpace
                                | keysyms::KEY_Return
                                | keysyms::KEY_KP_Enter
                                | keysyms::KEY_Left
                                | keysyms::KEY_Right
                                | keysyms::KEY_Up
                                | keysyms::KEY_Down
                        ) || (searching
                            && matches!(sym, keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab));
                        if is_edit || printable.is_some() {
                            let is_enter =
                                matches!(sym, keysyms::KEY_Return | keysyms::KEY_KP_Enter);
                            state.picker_keys.insert(phys.take_owned(), is_enter);
                            if !is_enter {
                                match sym {
                                    keysyms::KEY_BackSpace => {
                                        if state.overview.search.pop().is_some() {
                                            state.overview_search_changed();
                                        }
                                    }
                                    keysyms::KEY_Left => state.overview_move_selection(-1),
                                    keysyms::KEY_Right | keysyms::KEY_Down => {
                                        state.overview_move_selection(1)
                                    }
                                    keysyms::KEY_Up => state.overview_move_selection(-1),
                                    keysyms::KEY_Tab => state.overview_jump_group(true),
                                    keysyms::KEY_ISO_Left_Tab => state.overview_jump_group(false),
                                    _ => {
                                        if let Some(c) = printable {
                                            state.overview.search.push(c);
                                            state.overview_search_changed();
                                        }
                                    }
                                }
                            }
                            return FilterResult::Intercept(());
                        }
                    }
                }
                let is_super = matches!(raw_sym, keysyms::KEY_Super_L | keysyms::KEY_Super_R);
                let action = if pressed && state.shortcuts.might_match(mods, raw_sym) {
                    let sym = if mods.shift {
                        base_keysym(&keysym, key_code, raw_sym)
                    } else {
                        raw_sym
                    };
                    state
                        .shortcuts
                        .lookup(mods, raw_sym, sym, key_code)
                        .filter(|action| {
                            !matches!(action, Action::Builtin(Builtin::MagicCursor))
                                || state.magic.enabled()
                        })
                        .cloned()
                } else {
                    None
                };
                if state.voice.wants_key(key_code, raw_sym) {
                    if action.is_some()
                        && state.voice.binding() == raw_sym
                        && !state.voice.owns_code(key_code)
                    {
                        voice_action = crate::voice::KeyAction::Cancel;
                    } else {
                        let (owned, next) = state.voice_key(
                            phys.get(),
                            raw_sym,
                            mods,
                            pressed,
                            modified_sym.is_modifier_key(),
                        );
                        voice_action = next;
                        if owned {
                            return FilterResult::Intercept(());
                        }
                    }
                }
                if state.switcher.is_open()
                    || action.as_ref().is_some_and(|a| a.switcher().is_some())
                {
                    if let Some(decision) = handle_switcher_key(
                        state,
                        pressed,
                        mods,
                        raw_sym,
                        modified_sym.is_modifier_key(),
                        phys.get(),
                        action.as_ref(),
                    ) {
                        return decision;
                    }
                }
                if pressed {
                    state.pending_super_overview = is_super;
                    if raw_sym == keysyms::KEY_Escape && !state.overview_showing() {
                        if state.focused_layer.is_none() && state.snap_assist_escape() {
                            state
                                .shortcut_keys
                                .insert(phys.take_owned(), std::time::Instant::now());
                            return FilterResult::Intercept(());
                        }
                        if state.rio_interaction_active() {
                            state.rio_cancel_pending = true;
                            state
                                .shortcut_keys
                                .insert(phys.take_owned(), std::time::Instant::now());
                            return FilterResult::Intercept(());
                        }
                    }
                    if let Some(action) = action {
                        if action.switcher().is_some()
                            || (action == Action::Builtin(Builtin::AgentWatch)
                                && state.shared.agents.screens().is_empty())
                            || (action == Action::Builtin(Builtin::CloseOverview)
                                && (!state.overview_showing() || state.focused_layer.is_some()))
                        {
                            return FilterResult::Forward;
                        }
                        state
                            .shortcut_keys
                            .insert(phys.take_owned(), std::time::Instant::now());
                        dispatch = Some(action);
                        return FilterResult::Intercept(());
                    }
                } else if is_super && state.pending_super_overview {
                    state.pending_super_overview = false;
                    let now = state.start_time.elapsed();
                    let double = state
                        .last_super_tap
                        .is_some_and(|t| now.saturating_sub(t).as_millis() < 400);
                    state.last_super_tap = Some(now);
                    dispatch = state
                        .shortcuts
                        .tap_action(double, state.overview_stage() == 2);
                }
                FilterResult::Forward
            },
        );
        // Stopping the run can release the keyboard grab.
        if let Some(sym) = watch_key {
            self.agent_key(sym);
        }
        if control_key {
            self.agent_control_key(key_code, true);
        }
        self.voice_key_action(voice_action, event_usec);
        if locked {
            return intercepted.is_some();
        }
        if keyboard.modifier_state().logo != self.reveal.logo_held {
            self.reveal.input_changed = true;
        }
        if lock_requested {
            self.request_lock();
            return true;
        }
        if intercepted.is_none() {
            let focus = keyboard.current_focus();
            if enter && focus.is_some() {
                self.recent_inputs.expect_answer(std::time::Instant::now());
            }
            self.note_input_delivered(serial, focus);
        }
        // Record delivery before an action can change keyboard focus.
        if let Some(action) = dispatch {
            self.dispatch_shortcut(action);
        }
        // Escape asked to end a rio interaction: drop its pointer grab here,
        // with the keyboard filter off the stack.
        if self.rio_cancel_pending {
            self.rio_cancel_pending = false;
            self.rio_cancel();
        }
        if let Some(id) = self.switcher_commit_pending.take() {
            if let Ok(id32) = u32::try_from(id) {
                self.focus_window_by_id(id32);
            }
        }
        intercepted.is_some()
    }

    fn route_voice_motion(&mut self, pos: Point<f64, Logical>, time: u32) -> bool {
        if !self.voice.grabs_pointer() && !self.live.dragging() {
            return false;
        }
        if let Some(pointer) = self.seat.get_pointer() {
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: pos,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            pointer.frame(self);
            if !self.live_motion(pos) {
                self.sample_voice(pos, false);
            }
        }
        true
    }

    fn dispatch_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        if self.agent_watch.is_some() && !matches!(&event, InputEvent::Keyboard { .. }) {
            let Some(pointer) = self.seat.get_pointer() else {
                return;
            };
            // As below: nothing moves on a screen the user can't see. The end of a
            // scroll (all zeros) and button releases still go out.
            let hidden = match &event {
                InputEvent::PointerMotion { event, .. } => {
                    crate::udev::display_frozen(self, Event::time(event))
                }
                InputEvent::PointerMotionAbsolute { event, .. } => {
                    crate::udev::display_frozen(self, Event::time(event))
                }
                InputEvent::PointerAxis { event, .. } => {
                    scrolls::<I>(event) && crate::udev::display_frozen(self, Event::time(event))
                }
                _ => false,
            };
            if hidden {
                return;
            }
            let (pos, time) = match event {
                InputEvent::PointerMotion { event, .. } => (
                    pointer.current_location() + event.delta(),
                    event.time_msec(),
                ),
                InputEvent::PointerMotionAbsolute { event, .. } => {
                    let Some(bbox) = self.outputs_bbox() else {
                        return;
                    };
                    (
                        event.position_transformed(bbox.size) + bbox.loc.to_f64(),
                        event.time_msec(),
                    )
                }
                InputEvent::PointerButton { event, .. } => {
                    let key = (
                        smithay::backend::input::Device::id(&event.device()),
                        event.button_code(),
                    );
                    if event.button_code() == 0x110
                        && self.live_button(&key.0, event.state() == ButtonState::Pressed)
                    {
                        return;
                    }
                    let down = event.state() == ButtonState::Pressed;
                    let frozen = down && crate::udev::display_frozen(self, Event::time(&event));
                    let at = pointer.current_location();
                    if !frozen && self.agent_button(at, event.button_code(), down) {
                        if down {
                            self.swallowed_buttons.insert(key);
                        } else {
                            self.swallowed_buttons.remove(&key);
                        }
                        return;
                    }
                    if event.state() == ButtonState::Pressed {
                        self.swallowed_buttons.insert(key);
                        if event.button_code() == 0x110
                            && !crate::udev::display_frozen(self, Event::time(&event))
                        {
                            self.agent_click(pointer.current_location());
                        }
                    } else {
                        self.swallowed_buttons.remove(&key);
                    }
                    return;
                }
                InputEvent::PointerAxis { event, .. } => {
                    let speed = self.scroll_multiplier_for(&smithay::backend::input::Device::id(
                        &event.device(),
                    ));
                    let v120 = |axis| event.amount_v120(axis).unwrap_or(0.0);
                    let amount = |axis| event.amount(axis).unwrap_or(v120(axis) * 15.0 / 120.0);
                    let stop = |axis| {
                        event.source() == AxisSource::Finger && event.amount(axis) == Some(0.0)
                    };
                    let (x, y) = (Axis::Horizontal, Axis::Vertical);
                    let wheel = crate::agent::user::Wheel {
                        source: Some(match event.source() {
                            AxisSource::Wheel => 0,
                            AxisSource::Finger => 1,
                            AxisSource::Continuous => 2,
                            AxisSource::WheelTilt => 3,
                        }),
                        value: (amount(x) * speed, amount(y) * speed),
                        v120: ((v120(x) * speed) as i32, (v120(y) * speed) as i32),
                        stop: (stop(x), stop(y)),
                    };
                    self.agent_wheel(pointer.current_location(), wheel);
                    return;
                }
                _ => return,
            };
            let pos = self.agent_motion(pointer.current_location(), pos);
            let location = self.clamp_to_outputs(pos);
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location,
                    time,
                    serial: SERIAL_COUNTER.next_serial(),
                },
            );
            pointer.frame(self);
            self.queue_redraw();
            return;
        }
        match event {
            InputEvent::Keyboard { event, .. } => {
                self.route_keyboard_key_with(
                    event.key_code().raw(),
                    || smithay::backend::input::Device::id(&event.device()),
                    event.state(),
                    Event::time(&event),
                );
            }
            InputEvent::PointerMotion { event, .. } => {
                // A frozen screen does not draw the cursor either, so motion
                // would move it, and retarget focus, where the user can't see.
                // A drag or a move begun before the loss also stays on the
                // target the user saw: Smithay only retargets grabs on motion.
                if crate::udev::display_frozen(self, Event::time(&event)) {
                    return;
                }
                // Relative motion (libinput mice on the TTY backend; winit only ever
                // emits the absolute variant). Accumulate the delta onto the current
                // pointer location and clamp to the visible outputs: the cursor can
                // cross between monitors, but can't land in a mixed-resolution dead
                // zone (where it wouldn't render and nothing would take focus).
                if self.space.outputs().next().is_none() {
                    return;
                }
                let Some(pointer) = self.seat.get_pointer() else {
                    return;
                };

                // A pointer constraint decides first; ending one may move the
                // cursor to the client's hint, so read `from` after it.
                let hold = self.constraint_hold();
                let from = pointer.current_location();
                let relative = RelativeMotionEvent {
                    delta: event.delta(),
                    delta_unaccel: event.delta_unaccel(),
                    utime: Event::time(&event),
                };
                if matches!(hold, crate::constraints::Hold::Locked) {
                    self.reset_magic();
                    // The cursor stays; only the client hears of the motion.
                    let under = self.pointer_surface_under(from);
                    if crate::constraints::moves(&relative) {
                        pointer.relative_motion(self, under, &relative);
                    }
                    pointer.frame(self);
                    return;
                }
                let pos = self.clamp_to_outputs(from + event.delta());
                self.voice_hover(pos);
                if self.route_voice_motion(pos, event.time_msec()) {
                    return;
                }
                let pos = match &hold {
                    // A confined pointer skips the hot corners and their barrier.
                    crate::constraints::Hold::Confined(area) => area.clamp(from, pos),
                    // A corner where two screens meet may hold the pointer there,
                    // and so may the edge of a hidden bar where they meet.
                    _ => {
                        let pos = self.hot_corner_motion(
                            pos,
                            Some((from, event.delta())),
                            event.time_msec(),
                        );
                        self.bar_edge_motion(from, event.delta(), pos)
                    }
                };
                // The overview drag must follow RELATIVE motion too (libinput mice
                // on the TTY backend) — it only tracked the absolute path before,
                // so on real hardware the ghost froze and the slop never crossed.
                if self.overview.drag.is_some() {
                    self.update_overview_drag(pos);
                    if self.overview_render_active() {
                        self.queue_redraw();
                    }
                }
                self.magic_motion(pos, event.time_msec());
                self.update_overview_close_hover(pos);

                let serial = SERIAL_COUNTER.next_serial();
                let under = self.pointer_surface_under(pos);
                pointer.motion(
                    self,
                    under.clone(),
                    &MotionEvent {
                        location: pos,
                        serial,
                        time: event.time_msec(),
                    },
                );
                if crate::constraints::moves(&relative) {
                    pointer.relative_motion(self, under, &relative);
                }
                pointer.frame(self);
                if hold.is_free() {
                    // The pointer may now sit on a surface that asked for a constraint.
                    self.constraint_refresh();
                }
                self.update_resize_hint(pos);
                self.snap_assist_motion(pos);
                self.screencopy_cursor_moved(from, pointer.current_location());
                self.reveal.input_changed = true;
                // The udev backend draws the cursor itself: mark only outputs
                // touched by the cursor path instead of waking idle CRTCs.
                if self.udev.is_some() {
                    let to = pointer.current_location();
                    if pointer.is_grabbed() {
                        self.queue_redraw();
                    } else {
                        self.queue_redraw_cursor_move(from, to);
                    }
                } else if self.drag_icon.is_some() {
                    self.queue_redraw();
                }
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                // As for relative motion above.
                if crate::udev::display_frozen(self, Event::time(&event)) {
                    return;
                }
                // Absolute devices (tablets, touchpads in absolute mode, the nested
                // winit pointer) map onto the union of all outputs — same frame the
                // relative-motion clamp uses.
                let Some(bbox) = self.outputs_bbox() else {
                    return;
                };
                if bbox.size.w <= 0 || bbox.size.h <= 0 {
                    return;
                }

                let raw = event.position_transformed(bbox.size) + bbox.loc.to_f64();
                // Clients that use relative motion (games, Pointer Lock) get the
                // step between two absolute positions. The nested backend only has
                // absolute motion.
                let delta =
                    crate::constraints::absolute_delta(&mut self.constraints.last_absolute, raw);
                let relative = RelativeMotionEvent {
                    delta,
                    delta_unaccel: delta,
                    utime: Event::time(&event),
                };
                let hold = self.constraint_hold();
                if matches!(hold, crate::constraints::Hold::Locked) {
                    self.reset_magic();
                    if let Some(pointer) = self.seat.get_pointer() {
                        let under = self.pointer_surface_under(pointer.current_location());
                        if crate::constraints::moves(&relative) {
                            pointer.relative_motion(self, under, &relative);
                        }
                        pointer.frame(self);
                    }
                    return;
                }
                let pos = self.clamp_to_outputs(raw);
                // While the hotplug pulse scales the frame, a finger or pen lands on
                // the picture as drawn: map the contact point back through the
                // inverse of the pulse around its screen's centre. Relative
                // pointers need nothing — their cursor is scaled with the scene.
                let pos = self.unpulse(pos);
                self.voice_hover(pos);
                if self.route_voice_motion(pos, event.time_msec()) {
                    return;
                }
                let pos = match &hold {
                    // A confined pointer skips the hot corners.
                    crate::constraints::Hold::Confined(area) => {
                        let from = self
                            .seat
                            .get_pointer()
                            .map(|p| p.current_location())
                            .unwrap_or(pos);
                        area.clamp(from, pos)
                    }
                    _ => self.hot_corner_motion(pos, None, event.time_msec()),
                };

                // An armed overview drag follows the cursor; past the slop threshold it
                // becomes a real drag (the renderer draws the ghost + drop feedback).
                let mut drag_active = false;
                if self.overview.drag.is_some() {
                    self.update_overview_drag(pos);
                    drag_active = self.overview.drag.as_ref().is_some_and(|d| d.started);
                }
                if drag_active {
                    self.queue_redraw();
                }
                self.magic_motion(pos, event.time_msec());
                self.update_overview_close_hover(pos);

                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                let from = pointer.current_location();
                let under = self.pointer_surface_under(pos);

                pointer.motion(
                    self,
                    under.clone(),
                    &MotionEvent {
                        location: pos,
                        serial,
                        time: event.time_msec(),
                    },
                );
                if crate::constraints::moves(&relative) {
                    pointer.relative_motion(self, under, &relative);
                }
                pointer.frame(self);
                if hold.is_free() {
                    self.constraint_refresh();
                }
                self.update_resize_hint(pos);
                self.snap_assist_motion(pos);
                self.screencopy_cursor_moved(from, pointer.current_location());
                self.reveal.input_changed = true;
                // The udev backend draws the cursor itself: mark only outputs
                // touched by the cursor path instead of waking idle CRTCs.
                if self.udev.is_some() {
                    let to = pointer.current_location();
                    if drag_active || pointer.is_grabbed() {
                        self.queue_redraw();
                    } else {
                        self.queue_redraw_cursor_move(from, to);
                    }
                } else if self.drag_icon.is_some() {
                    self.queue_redraw();
                }
            }
            InputEvent::PointerButton { event, .. } => {
                self.reset_magic();
                if self.voice_button(
                    smithay::backend::input::Device::id(&event.device()),
                    event.button_code(),
                    event.state() == ButtonState::Pressed,
                ) {
                    return;
                }
                // A frozen screen: the click would land on what is there now,
                // not on what the user sees (see the keyboard path). Its release
                // is swallowed too, like a consumed extra button's.
                if event.state() == ButtonState::Pressed
                    && crate::udev::display_frozen(self, Event::time(&event))
                {
                    self.swallowed_buttons.insert((
                        smithay::backend::input::Device::id(&event.device()),
                        event.button_code(),
                    ));
                    return;
                }
                let pointer = self.seat.get_pointer().unwrap();
                let keyboard = self.seat.get_keyboard().unwrap();
                let serial = SERIAL_COUNTER.next_serial();
                let button = event.button_code();
                let button_state = event.state();
                // BTN_LEFT / BTN_RIGHT from linux/input-event-codes.h.
                const BTN_LEFT: u32 = 0x110;
                const BTN_RIGHT: u32 = 0x111;

                // An extra button bound to an action (input.mouse.buttons) is the
                // shell's, press and release; anything else goes on to the client.
                let grabbed = pointer.is_grabbed();
                if self.consume_extra_button(
                    button,
                    button_state,
                    &smithay::backend::input::Device::id(&event.device()),
                    grabbed,
                ) {
                    return;
                }
                // Inside a rio grab every press is the compositor's, whichever
                // device it comes from: kept with its device, so that a grab Escape
                // drops can swallow exactly the releases that are still to come.
                if self.rio.phase.is_some() {
                    let dev = smithay::backend::input::Device::id(&event.device());
                    match button_state {
                        ButtonState::Pressed => self.rio.held.push((dev, button)),
                        ButtonState::Released => {
                            self.rio.held.retain(|(d, b)| !(*d == dev && *b == button))
                        }
                    }
                }

                // Swallow the left-release that matches a press we consumed as a tab /
                // detach-button click, so the client never sees a bare mouse-up.
                if button_state == ButtonState::Released
                    && button == BTN_LEFT
                    && self.pending_tab_release
                {
                    self.pending_tab_release = false;
                    return;
                }

                // Any pointer button turns a held Super into a chord (drag/click), not
                // an overview tap.
                self.pending_super_overview = false;

                // The release of a press the snap assist took is the assist's too,
                // even when a modal opened in between: neither the modal nor the
                // window under the pointer saw that press.
                if button_state == ButtonState::Released && self.snap.held.remove(&button) {
                    return;
                }

                // While the system modal is up it owns all pointer input: deliver the
                // button straight to it (pointer_surface_under already focused it) and
                // skip every compositor click path — overview hit-testing, the launcher
                // guard, Super+drag window move/resize, tab clicks, window activation.
                if self.modal.as_ref().is_some_and(|s| s.alive()) {
                    let grab = Self::button_grab(&pointer);
                    pointer.button(
                        self,
                        &ButtonEvent {
                            button,
                            state: button_state,
                            serial,
                            time: event.time_msec(),
                        },
                    );
                    pointer.frame(self);
                    self.note_button_delivered(serial, grab, pointer.current_focus());
                    // If that release ended a grab left over from before the modal opened,
                    // pointer focus is still on the old surface — snap it to the modal now
                    // (deferred by apply_modal via needs_pointer_refresh) so a stationary
                    // click can't reach the client behind the scrim.
                    if !self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
                        self.needs_pointer_refresh = false;
                        self.refresh_pointer_focus();
                    }
                    return;
                }

                // The snap assist takes presses inside it (and their releases); a
                // press outside dismisses it and goes on as usual.
                if self.snap_assist_button(
                    pointer.current_location(),
                    button,
                    button_state == ButtonState::Pressed,
                ) {
                    return;
                }

                // Swallow ONLY the release whose matching press the overview consumed
                // (per button code, and even if that click closed the overview). Every
                // OTHER release must fall through to pointer.button: a press that was
                // forwarded (the bar, or one held from before the overview opened) has
                // an implicit ClickGrab owed its release — swallowing it wedges the
                // grab and leaves the client with a stuck button.
                if button_state == ButtonState::Released
                    && self.pending_overview_releases.remove(&button)
                {
                    if button == BTN_LEFT {
                        if let Some(drag) = self.overview.drag.take() {
                            let size = Some(drag.out_size);
                            if let Some(size) = size {
                                // The drag's own output-local frame (motion kept it
                                // current) — not the first output + a global pos.
                                let gloc = pointer.current_location();
                                let loc =
                                    smithay::utils::Point::<f64, smithay::utils::Logical>::from((
                                        gloc.x - drag.origin.x as f64,
                                        gloc.y - drag.origin.y as f64,
                                    ));
                                if drag.started {
                                    // Test the card before handing the window to another
                                    // screen. A disappearing card takes no drop.
                                    let drag_output =
                                        self.space.outputs().find(|o| o.name() == drag.output);
                                    let hit = self.overview_hit(size, loc, drag_output);
                                    let target_out = self.output_name_at(gloc);
                                    let window = match &drag.what {
                                        Dragged::Window(w) => w.clone(),
                                        Dragged::Agent(pick) => {
                                            let pick = pick.clone();
                                            self.drop_agent_pick(&drag, pick, hit, target_out);
                                            self.queue_redraw();
                                            return;
                                        }
                                    };
                                    if let crate::overview::OverviewHit::Agent(i) = hit {
                                        if self.return_to_agent(&window, i) {
                                            self.queue_redraw();
                                            return;
                                        }
                                    }
                                    let moves = hit != crate::overview::OverviewHit::Ignore
                                        && target_out != self.output_name_for_window(&window);
                                    if moves {
                                        // The user chose its screen, so it stays there.
                                        self.forget_away(&window);
                                    }
                                    if moves && self.hand_window_to_output(&window, &target_out) {
                                        // Its miniature glides in from the ghost.
                                        self.note_overview_drop(&drag, &window);
                                        // Settle geometry BEFORE any workspace move: the
                                        // stash records the window's current location, so
                                        // stashing first would preserve the OLD screen's
                                        // coordinates and undo the handover on restore.
                                        self.arrange_all();
                                        self.queue_redraw();
                                    }
                                    if let crate::overview::OverviewHit::Thumb(i) = hit {
                                        self.move_window_to_workspace(&window, i);
                                        // Moved to another workspace: it is not in this
                                        // exposé, so no glide in from the ghost later.
                                        if !self.space.elements().any(|w| *w == window) {
                                            self.overview.spread.forget_arrival(&window);
                                        }
                                        // The dynamic invariant — an emptied workspace
                                        // collapses, exactly one trailing empty stays —
                                        // ran on workspace switches and on leaving the
                                        // overview, not here: a workspace emptied by
                                        // this very drop lingered in the strip until
                                        // the overview was closed (report).
                                        self.ensure_workspace_invariant();
                                    }
                                } else if let Dragged::Agent(pick) = &drag.what {
                                    // A closer look at what an agent does. Watch
                                    // closes the overview itself.
                                    let _ = self.agent_open(&pick.run, &drag.output);
                                } else if let Dragged::Window(window) = &drag.what {
                                    // A CLICK on a window miniature (never crossed the
                                    // slop): activate it. In the tile that means focus
                                    // + leave the overview; on a thumbnail it switches
                                    // to that workspace (staying in the overview).
                                    match drag.hit {
                                        // The row can lose a workspace during the
                                        // click: go where the window is now.
                                        crate::overview::OverviewHit::Thumb(_) => {
                                            if let Some(i) = self.workspace_of(window) {
                                                self.activate_workspace(i as u32);
                                            }
                                            if self.focused_layer.is_some() {
                                                self.refresh_layer_keyboard_focus();
                                            }
                                        }
                                        _ => {
                                            let id = crate::layout::window_state(window)
                                                .map(|s| s.id as u32);
                                            if let Some(id) = id {
                                                self.focus_window_by_id(id); // focuses + leaves
                                            } else {
                                                self.set_overview(false, true);
                                            }
                                        }
                                    }
                                }
                            }
                            self.queue_redraw(); // ghost / feedback disappears
                        }
                    }
                    return;
                }

                // While the Alt+Tab switcher is open, a click on a tile selects
                // that window and a click outside cancels the switcher. Record
                // the button in swallowed_buttons so its matching release does
                // not reach the window behind the overlay.
                if self.switcher.is_open() && button_state == ButtonState::Pressed {
                    let dev = smithay::backend::input::Device::id(&event.device());
                    self.swallowed_buttons.insert((dev, button));
                    match self.switcher_hit_test(pointer.current_location()) {
                        Some(crate::switcher::SwitcherClick::Select(id)) => {
                            self.cancel_switcher();
                            if let Ok(id32) = u32::try_from(id) {
                                self.focus_window_by_id(id32);
                            }
                        }
                        Some(crate::switcher::SwitcherClick::InsidePanel) => {}
                        Some(crate::switcher::SwitcherClick::Outside) | None => {
                            self.cancel_switcher();
                        }
                    }
                    return;
                }

                // While the overview is on screen, its show and hide motions
                // included, PRESSES that don't land on the Top/Overlay chrome (the
                // bar keeps working) are overview UI: a thumbnail switches workspaces
                // (staying in the overview), the card or the backdrop leaves it.
                // Nothing is forwarded, the windows on screen are miniatures, and
                // during the leave presses are swallowed and act on nothing, as
                // GNOME's cover pane does (a double click must not land its second
                // press on whatever window sits under the card drawn there). The
                // keyboard moves to the window as soon as the leave starts.
                // Releases never enter here.
                if self.overview_render_active()
                    && button_state == ButtonState::Pressed
                    && self
                        .chrome_surface_under(pointer.current_location())
                        .is_none()
                {
                    let gloc = pointer.current_location();
                    // This press is consumed here and never reaches `pointer.button`,
                    // so smithay's PopupPointerGrab — the ONLY thing that would have
                    // dismissed an open menu on a click outside it — never runs. Do its
                    // job explicitly, or clicking the overview behind an open popover
                    // silently strands that popover on the seat's grab stack.
                    self.dismiss_popup_grab();
                    self.pending_overview_releases.insert(button);
                    if button == BTN_LEFT && self.overview_showing() {
                        // The overview rects are in the pointer's OUTPUT-local
                        // space; resolve that output and shift loc into it.
                        let hit_output = self.overview_output_at(gloc);
                        let out_geo = hit_output
                            .as_ref()
                            .and_then(|o| self.space.output_geometry(o));
                        let loc = out_geo
                            .map(|g| {
                                smithay::utils::Point::<f64, smithay::utils::Logical>::from((
                                    gloc.x - g.loc.x as f64,
                                    gloc.y - g.loc.y as f64,
                                ))
                            })
                            .unwrap_or(gloc);
                        let size = out_geo.map(|g| g.size);
                        // During the app grid's entry motion presses on the grid's
                        // screen are swallowed and act on nothing: the picker's
                        // targets are not on screen there any more, the grid's not
                        // yet (it takes the pointer once settled). The other screens
                        // stay in the picker and keep their clicks.
                        let grid_entering = self.overview.app_grid
                            && self.overview_moving()
                            && hit_output
                                .as_ref()
                                .is_some_and(|o| self.grid_output().is_some_and(|g| g == *o));
                        // A swipe can still reverse. Ignore presses until the
                        // fingers release the overview.
                        let swipe_held = self.overview.anim.held();
                        if let Some(size) = size.filter(|_| !grid_entering && !swipe_held) {
                            let h = self.overview_hit(size, loc, hit_output.as_ref());
                            // A press ON a window miniature arms a potential drag; the
                            // action (click-to-activate vs drop-to-move) resolves at
                            // release. Presses on empty overview ground keep their
                            // immediate click semantics. In APP_GRID the grid client
                            // overlay owns all pointer input, so no drags arm here.
                            let btn_origin = out_geo.map(|g| g.loc).unwrap_or_default();
                            if let Some(w) = crate::overview::close_button_at(
                                self,
                                size,
                                btn_origin,
                                loc,
                                hit_output.as_ref(),
                            ) {
                                // Close button beats everything under it: no drag
                                // arms, the overview stays open, the window closes.
                                if let Some(t) = w.toplevel() {
                                    t.send_close();
                                }
                                self.queue_redraw();
                            } else if let Some(i) =
                                self.overview_app_at(size, loc, hit_output.as_ref())
                            {
                                // App tiles draw ABOVE the spread: they win the
                                // hit even when a large window sits underneath.
                                let app = self.overview.search_apps[i].clone();
                                // Not during a logout: the teardown's snapshot is
                                // final, and a launch now would outlive the display.
                                if self.shutdown_fade_started.is_none() {
                                    let launched = self.note_own_launch();
                                    crate::appsearch::launch(
                                        &app,
                                        self.socket_name.as_os_str(),
                                        launched,
                                    );
                                }
                                self.set_overview(false, true);
                            } else if let Some(i) =
                                self.overview_result_at(size, loc, hit_output.as_ref())
                            {
                                // A calculator, Settings or action row (crate::search_panel).
                                self.run_search_result(i);
                            } else if self.overview_on_results(size, loc, hit_output.as_ref()) {
                                // The list's card between rows: nothing under it is hit.
                            } else if let Some((window, _ws)) = self
                                .picker_target_on(hit_output.as_ref())
                                .then(|| {
                                    let origin = out_geo.map(|g| g.loc).unwrap_or_default();
                                    crate::overview::window_at(
                                        self,
                                        size,
                                        origin,
                                        loc,
                                        hit_output.as_ref(),
                                    )
                                })
                                .flatten()
                            {
                                let (origin, out_size) = out_geo
                                    .map(|g| (g.loc, g.size))
                                    .unwrap_or((smithay::utils::Point::default(), size));
                                self.overview.drag = Some(crate::overview::OverviewDrag {
                                    what: Dragged::Window(window),
                                    press: loc,
                                    pos: loc,
                                    origin,
                                    out_size,
                                    // The output `press`/`pos` are local to — the same
                                    // one the hit-test above resolved against.
                                    output: hit_output
                                        .as_ref()
                                        .map(|o| o.name())
                                        .unwrap_or_default(),
                                    started: false,
                                    hit: h,
                                });
                            } else {
                                match h {
                                    crate::overview::OverviewHit::Thumb(i) => {
                                        self.activate_workspace(i as u32);
                                        // A switch normally focuses the restored top
                                        // window — but a keyboard-interactive layer
                                        // (the launcher) is modal: give focus back.
                                        if self.focused_layer.is_some() {
                                            self.refresh_layer_keyboard_focus();
                                        }
                                    }
                                    // Opens Watch when it stays a click. A drag
                                    // takes a window out.
                                    crate::overview::OverviewHit::Agent(i) => {
                                        let output = hit_output.as_ref();
                                        let pick = self
                                            .overview_agent_tile(size, output, i)
                                            .and_then(|tile| self.agent_pick(i, tile, loc));
                                        if let Some(pick) = pick {
                                            let g = out_geo.unwrap_or_default();
                                            self.overview.drag =
                                                Some(crate::overview::OverviewDrag {
                                                    what: Dragged::Agent(pick),
                                                    press: loc,
                                                    pos: loc,
                                                    origin: g.loc,
                                                    out_size: size,
                                                    output: output
                                                        .map(|o| o.name())
                                                        .unwrap_or_default(),
                                                    started: false,
                                                    hit: h,
                                                });
                                        }
                                    }
                                    crate::overview::OverviewHit::Tile
                                    | crate::overview::OverviewHit::Backdrop => {
                                        self.set_overview(false, true)
                                    }
                                    // The search field: the press is swallowed and
                                    // does nothing.
                                    crate::overview::OverviewHit::Ignore => {}
                                    crate::overview::OverviewHit::SearchClear => {
                                        if !self.overview.search.is_empty() {
                                            self.overview.search.clear();
                                            self.overview_search_changed();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    return;
                }

                // Release an outside popup grab before click-to-focus so the
                // press can focus and reach the surface under the pointer.
                let closed_menu =
                    button_state == ButtonState::Pressed && self.press_leaves_popup(&pointer);
                if closed_menu {
                    self.end_popup_grab_for_press(&pointer, serial, event.time_msec());
                }

                // While a keyboard-interactive layer (the launcher) is up it is modal:
                // a click must NOT focus/raise a window behind it (that would steal
                // keyboard focus from the launcher, breaking Up/Down/Enter). Let the
                // press fall straight through to pointer.button so the layer still gets
                // it. Without this guard the launcher loses focus the moment it's clicked.
                {
                    let loc = pointer.current_location();
                    // Rio mode: Super + right button opens rio's menu where the
                    // pointer is, over a window or the desktop alike. The press
                    // starts the grab that carries the whole interaction. A Super
                    // chord is the compositor's, so the wallpaper's on-demand layer
                    // under the pointer does not take it (VM finding: no menu on
                    // the desktop).
                    // A click on the desktop hands the keyboard to the wallpaper's
                    // on-demand layer; that must not silence the chord, while a Top or
                    // Overlay layer holding it (the launcher) still does.
                    if ButtonState::Pressed == button_state
                        && !pointer.is_grabbed()
                        && !self.focused_layer_is_chrome()
                        && keyboard.modifier_state().logo
                        && button == BTN_RIGHT
                        && self.rio_active_at(loc)
                        && !self.overview_showing()
                    {
                        self.rio_open_menu(loc);
                        self.rio.held.clear();
                        self.rio
                            .held
                            .push((smithay::backend::input::Device::id(&event.device()), button));
                        let start_data = PointerGrabStartData {
                            focus: None,
                            button,
                            location: loc,
                        };
                        pointer.set_grab(
                            self,
                            crate::grabs::RioGrab::new(start_data),
                            serial,
                            Focus::Clear,
                        );
                        pointer.button(
                            self,
                            &ButtonEvent {
                                button,
                                state: button_state,
                                serial,
                                time: event.time_msec(),
                            },
                        );
                        pointer.frame(self);
                        return;
                    }
                }

                if ButtonState::Pressed == button_state
                    && !pointer.is_grabbed()
                    && self.focused_layer.is_none()
                {
                    let loc = pointer.current_location();

                    // An ON-DEMAND layer under the pointer (a bar set to keyboard:
                    // on-demand, the wallpaper's edit HUD) takes the press — checked
                    // FIRST, before Super-drag, a stack tab or a gutter under it could
                    // act on the window beneath. It gets the keyboard non-modally: the
                    // next window click takes it back.
                    let on_demand = self.on_demand_layer_under(loc);
                    if let Some(layer) = on_demand.clone() {
                        self.focus_on_demand_layer(layer, serial);
                    }

                    // Super+drag a window from anywhere on it: LEFT moves (free-move if
                    // floating, re-tile grab if tiled), RIGHT resizes a floating window
                    // from the nearest corner. Beats aiming at a titlebar / CSD edge.
                    if on_demand.is_none()
                        && keyboard.modifier_state().logo
                        && (button == BTN_LEFT || button == BTN_RIGHT)
                    {
                        if let Some((window, _)) =
                            self.space.element_under(loc).map(|(w, l)| (w.clone(), l))
                        {
                            self.space.raise_element(&window, true);
                            keyboard.set_focus(
                                self,
                                Some(window.toplevel().unwrap().wl_surface().clone()),
                                serial,
                            );
                            for w in self.space.elements() {
                                w.set_activated(w == &window);
                                w.toplevel().unwrap().send_pending_configure();
                            }
                            let start_data = PointerGrabStartData {
                                focus: None,
                                button,
                                location: loc,
                            };
                            let started = if button == BTN_LEFT {
                                self.start_window_move(window, start_data, serial)
                            } else {
                                self.start_window_resize(window, start_data, serial, loc)
                            };
                            // Started a grab → consume the press. Otherwise (Super+right
                            // on a tiled window) fall through to normal handling.
                            if started {
                                // Feed the initiating press THROUGH the now-set grab so
                                // Smithay records it in pressed_buttons; the grab ends on
                                // this button's release (and survives a second button
                                // being pressed mid-drag). Focus::Clear keeps the client
                                // from seeing it.
                                pointer.button(
                                    self,
                                    &ButtonEvent {
                                        button,
                                        state: button_state,
                                        serial,
                                        time: event.time_msec(),
                                    },
                                );
                                pointer.frame(self);
                                self.queue_redraw();
                                return;
                            }
                        }
                    }

                    // A LEFT press on a stack tab: the detach button pops the window
                    // out of the stack, otherwise the tab switches the active window.
                    // Both return the window to focus, so the block below is shared.
                    // Detach is checked first (its button sits inside the tab).
                    let tab_win = if on_demand.is_none() && button == BTN_LEFT {
                        let out = self.output_name_at(loc);
                        self.with_layout_on(&out, |layout, _, _| {
                            layout.tab_detach(loc).or_else(|| layout.click_tab(loc))
                        })
                    } else {
                        None
                    };
                    if let Some(active_win) = tab_win {
                        self.arrange_all();
                        // Give the newly-shown window keyboard focus + activated state.
                        let win_handle = self
                            .space
                            .elements()
                            .find(|w| {
                                crate::layout::window_state(w).is_some_and(|s| s.id == active_win)
                            })
                            .cloned();
                        if let Some(window) = win_handle {
                            self.space.raise_element(&window, true);
                            keyboard.set_focus(
                                self,
                                Some(window.toplevel().unwrap().wl_surface().clone()),
                                serial,
                            );
                            for w in self.space.elements() {
                                w.set_activated(w == &window);
                                w.toplevel().unwrap().send_pending_configure();
                            }
                        }
                        self.queue_redraw();
                        self.refresh_pointer_focus();
                        // The press landed on compositor chrome (a tab / its detach
                        // button), so it's consumed here — do NOT forward it to the
                        // client. Otherwise, after a detach re-tiles the window under
                        // the cursor, the app would receive a real mouse-down (stray
                        // click / drag / text selection). Mark the matching release to
                        // be swallowed too, so the client never sees a bare mouse-up.
                        self.pending_tab_release = true;
                        return;
                    }

                    // Tiling: a LEFT press on a gutter starts a split-resize grab
                    // instead of focusing a window. (The grab only lives while left is
                    // held, so don't start it for other buttons.) Floating returns Move
                    // (ignored here), so only ResizeGutter diverts.
                    let action = if on_demand.is_none() && button == BTN_LEFT {
                        // The gutter under the cursor belongs to the layout of the
                        // screen the cursor is on — a single-output lookup could only
                        // ever find gutters on one monitor, so a tiled window was not
                        // resizable anywhere else.
                        let out = self.output_name_at(loc);
                        self.with_layout_on(&out, |layout, space, area| {
                            layout.pointer_action(space, area, loc)
                        })
                    } else {
                        PointerAction::None
                    };
                    if on_demand.is_some() {
                        // Handled above: the layer has the keyboard; the press itself
                        // still goes to the client through pointer.button below.
                    } else if let PointerAction::ResizeGutter { gutter } = action {
                        let start_data = PointerGrabStartData {
                            focus: None,
                            button,
                            location: loc,
                        };
                        let output = self.output_name_at(loc);
                        pointer.set_grab(
                            self,
                            GutterResizeGrab::new(start_data, gutter, output, loc),
                            serial,
                            Focus::Clear,
                        );
                    } else if let Some((window, _loc)) =
                        self.space.element_under(loc).map(|(w, l)| (w.clone(), l))
                    {
                        self.space.raise_element(&window, true);
                        keyboard.set_focus(
                            self,
                            Some(window.toplevel().unwrap().wl_surface().clone()),
                            serial,
                        );
                        // Mark the clicked window active and the rest inactive
                        // (set_focus does not touch xdg_toplevel.activated).
                        for w in self.space.elements() {
                            w.set_activated(w == &window);
                            w.toplevel().unwrap().send_pending_configure();
                        }
                    } else if self.surface_under(loc).is_none() {
                        // Clicked truly empty space (not a layer surface like the
                        // bar): deactivate windows and drop keyboard focus.
                        self.space.elements().for_each(|window| {
                            window.set_activated(false);
                            window.toplevel().unwrap().send_pending_configure();
                        });
                        keyboard.set_focus(self, Option::<WlSurface>::None, serial);
                    }
                }

                if closed_menu {
                    self.hand_back_after_press(serial);
                }

                let grab = Self::button_grab(&pointer);
                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state: button_state,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
                self.note_button_delivered(serial, grab, pointer.current_focus());

                // A grab teardown during the button dispatch (e.g. a drag drop) moved
                // tiles under the cursor but couldn't refresh focus itself without
                // re-entering the PointerHandle. The dispatch has now returned, so it's
                // safe to refresh — otherwise a click/scroll right after a drop, with
                // no motion, would target the pre-drop (empty) focus.
                if self.needs_pointer_refresh {
                    self.needs_pointer_refresh = false;
                    self.refresh_pointer_focus();
                }
            }
            InputEvent::GestureSwipeBegin { event, .. } => self.on_swipe_begin::<I>(event),
            InputEvent::GestureSwipeUpdate { event, .. } => self.on_swipe_update::<I>(event),
            InputEvent::GestureSwipeEnd { event, .. } => self.on_swipe_end::<I>(event),
            InputEvent::GesturePinchBegin { event, .. } => self.on_pinch_begin::<I>(event),
            InputEvent::GesturePinchUpdate { event, .. } => self.on_pinch_update::<I>(event),
            InputEvent::GesturePinchEnd { event, .. } => self.on_pinch_end::<I>(event),
            InputEvent::GestureHoldBegin { event, .. } => self.on_hold_begin::<I>(event),
            InputEvent::GestureHoldEnd { event, .. } => self.on_hold_end::<I>(event),
            InputEvent::PointerAxis { event, .. } => {
                self.reset_magic();
                if self.voice.grabs_pointer() {
                    return;
                }
                // A frozen screen: scrolling would move content the user can't
                // see. A zero-length event, the end of a touchpad scroll, still
                // goes out so a scroll begun before the loss ends cleanly.
                if scrolls::<I>(&event) && crate::udev::display_frozen(self, Event::time(&event)) {
                    return;
                }
                let source = event.source();
                // A wheel notch (or a swipe) while Super is down makes it a chord —
                // Super+scroll walks workspaces below — not a tap: releasing Super
                // afterwards must not open the overview on top of the switch
                // (report: "holding Super and scrolling, letting go opens the
                // overview"). Same rule as pointer buttons and other keys.
                self.pending_super_overview = false;
                if self.switcher.is_open() {
                    self.overview_scroll_accum = 0.0;
                    return;
                }

                let horizontal_amount = event.amount(Axis::Horizontal).unwrap_or_else(|| {
                    event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.
                });
                let vertical_amount = event.amount(Axis::Vertical).unwrap_or_else(|| {
                    event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.
                });
                // Scroll speed: libinput has no such knob, so the compositor scales the
                // deltas — per class of device, because a wheel notch and a finger
                // swipe want different distances (input.mouse/touchpad.scrollSpeed).
                let dev_id = smithay::backend::input::Device::id(&event.device());
                let scroll_mult = self.scroll_multiplier_for(&dev_id);
                let horizontal_amount = horizontal_amount * scroll_mult;
                let vertical_amount = vertical_amount * scroll_mult;
                if self.scroll_voice(vertical_amount) {
                    return;
                }
                // A pointer grab (a rio menu or sweep, a drag) owns the wheel: the
                // shell's own wheel bindings below step aside and the event goes to
                // the grab, which may use or drop it. A prompt owns it too, like the
                // keys and the clicks.
                let shell_wheel = !self.modal.as_ref().is_some_and(|s| s.alive())
                    && !self.seat.get_pointer().is_some_and(|p| p.is_grabbed());

                // GNOME: while the overview picker owns the screen, the wheel
                // walks workspaces instead of scrolling any client. One step per
                // wheel notch (±15.0 accumulated — trackpads add up too); no
                // wrap-around, matching GNOME. The APP_GRID stage cedes input to
                // the grid client (it pages itself), so only the picker captures.
                if self.overview_showing()
                    && !self.overview.app_grid
                    && self.focused_layer.is_none()
                    && shell_wheel
                {
                    let amount = if vertical_amount != 0.0 {
                        vertical_amount
                    } else {
                        horizontal_amount
                    };
                    self.overview_scroll_accum += amount;
                    if self.overview_scroll_accum.abs() >= 15.0 {
                        let step: i32 = if self.overview_scroll_accum > 0.0 {
                            1
                        } else {
                            -1
                        };
                        self.overview_scroll_accum = 0.0;
                        // An EMPTY workspace list would invert the clamp range
                        // and panic (min > max) — degrade to a no-op.
                        let last = self.workspaces.len() as i32 - 1;
                        if last >= 0 {
                            let next = (self.active_workspace as i32 + step).clamp(0, last);
                            if next as usize != self.active_workspace {
                                self.activate_workspace(next as u32);
                                self.queue_redraw();
                            }
                        }
                    }
                    return;
                }
                // A Smeary workspace pans its strip: Super+Shift+wheel anywhere, or a
                // plain wheel over empty desktop with no window under the pointer.
                // Super+wheel alone keeps walking workspaces below. A static layout
                // consumes nothing, so the event carries on to the client.
                {
                    let (logo, shift, ctrl, alt) = self
                        .seat
                        .get_keyboard()
                        .map(|k| {
                            let m = k.modifier_state();
                            (m.logo, m.shift, m.ctrl, m.alt)
                        })
                        .unwrap_or((false, false, false, false));
                    let pointer_loc = self
                        .seat
                        .get_pointer()
                        .map(|p| p.current_location())
                        .unwrap_or_default();
                    // Empty desktop: no window and no bar or other top layer under
                    // the pointer (the wallpaper itself does not count).
                    let over_desktop = self.space.element_under(pointer_loc).is_none()
                        && self.chrome_surface_under(pointer_loc).is_none();
                    if !self.overview_showing()
                        && shell_wheel
                        && self.focused_layer.is_none()
                        && ((logo && shift) || (!logo && !shift && !ctrl && !alt && over_desktop))
                    {
                        let amount = if vertical_amount != 0.0 {
                            vertical_amount
                        } else {
                            horizontal_amount
                        };
                        // A wheel notch is 15 units: ~90 px per notch. A finger
                        // swipe already comes in pixels and wants a lighter touch.
                        let px = if source == AxisSource::Finger {
                            amount * 1.5
                        } else {
                            amount * 6.0
                        };
                        if px != 0.0 && self.layout_scroll_at(pointer_loc, px) {
                            self.overview_scroll_accum = 0.0;
                            return;
                        }
                    }
                }
                // SUPER + wheel on the desktop: same workspace walk as the
                // overview (one step per notch, accumulated for trackpads, no
                // wrap) — the chord GNOME users reach for without opening the
                // overview first. Swallowed: a client must not also scroll.
                let logo_held = self
                    .seat
                    .get_keyboard()
                    .map(|k| k.modifier_state().logo)
                    .unwrap_or(false);
                // Desktop only: with the APP_GRID stage or a keyboard-interactive
                // layer focused, the axis event belongs to that client (bot review).
                if logo_held
                    && shell_wheel
                    && !self.overview_showing()
                    && self.focused_layer.is_none()
                {
                    let amount = if vertical_amount != 0.0 {
                        vertical_amount
                    } else {
                        horizontal_amount
                    };
                    self.overview_scroll_accum += amount;
                    if self.overview_scroll_accum.abs() >= 15.0 {
                        let step: i32 = if self.overview_scroll_accum > 0.0 {
                            1
                        } else {
                            -1
                        };
                        self.overview_scroll_accum = 0.0;
                        // An EMPTY workspace list would invert the clamp range
                        // and panic (min > max) — degrade to a no-op.
                        let last = self.workspaces.len() as i32 - 1;
                        if last >= 0 {
                            let next = (self.active_workspace as i32 + step).clamp(0, last);
                            if next as usize != self.active_workspace {
                                self.activate_workspace(next as u32);
                                self.queue_redraw();
                            }
                        }
                    }
                    return;
                }
                // A plain (non-chord) scroll ends any accumulate-toward-a-switch
                // session: sub-threshold residue must not combine with a LATER
                // chord/overview gesture into a surprise switch (bot review).
                self.overview_scroll_accum = 0.0;
                let horizontal_amount_discrete =
                    event.amount_v120(Axis::Horizontal).map(|v| v * scroll_mult);
                let vertical_amount_discrete =
                    event.amount_v120(Axis::Vertical).map(|v| v * scroll_mult);

                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                if horizontal_amount != 0.0 {
                    frame = frame.value(Axis::Horizontal, horizontal_amount);
                    if let Some(discrete) = horizontal_amount_discrete {
                        let whole = self.v120_whole(&dev_id, 0, discrete);
                        frame = frame.v120(Axis::Horizontal, whole);
                    }
                }
                if vertical_amount != 0.0 {
                    frame = frame.value(Axis::Vertical, vertical_amount);
                    if let Some(discrete) = vertical_amount_discrete {
                        let whole = self.v120_whole(&dev_id, 1, discrete);
                        frame = frame.v120(Axis::Vertical, whole);
                    }
                }

                if source == AxisSource::Finger {
                    if event.amount(Axis::Horizontal) == Some(0.0) {
                        frame = frame.stop(Axis::Horizontal);
                    }
                    if event.amount(Axis::Vertical) == Some(0.0) {
                        frame = frame.stop(Axis::Vertical);
                    }
                }

                let pointer = self.seat.get_pointer().unwrap();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }
}

/// Lazy `(device_id, keycode)` pair so ordinary key events never allocate a device id string.
struct PhysKey<F> {
    code: u32,
    make_device: F,
    cached: Option<(String, u32)>,
}

impl<F: FnMut() -> String> PhysKey<F> {
    fn new(code: u32, make_device: F) -> Self {
        Self {
            code,
            make_device,
            cached: None,
        }
    }

    fn get(&mut self) -> &(String, u32) {
        let code = self.code;
        let make = &mut self.make_device;
        self.cached.get_or_insert_with(|| (make(), code))
    }

    fn take_owned(&mut self) -> (String, u32) {
        self.cached
            .take()
            .unwrap_or_else(|| ((self.make_device)(), self.code))
    }
}

/// Read the level-zero keysym in the key's active layout without allocating a Vec.
fn base_keysym(
    keysym: &smithay::input::keyboard::KeysymHandle<'_>,
    key_code: u32,
    fallback: u32,
) -> u32 {
    let xkb = keysym.xkb().lock().unwrap();
    let code = key_code.into();
    // SAFETY: `state` is borrowed only within this lock guard; no ref-count outlives `Xkb`.
    let layout = unsafe { xkb.state().key_get_layout(code) };
    xkb.raw_syms_for_key_in_layout(code, smithay::input::keyboard::Layout(layout))
        .first()
        .map_or(fallback, |s| s.raw())
}

fn picker_active(state: &WorkspaceCore) -> bool {
    state.overview_showing() && !state.overview.app_grid && state.focused_layer.is_none()
}

fn vt_request(pressed: bool, sym: u32, ctrl_alt: bool) -> Option<i32> {
    if !pressed {
        return None;
    }
    if (keysyms::KEY_XF86Switch_VT_1..=keysyms::KEY_XF86Switch_VT_12).contains(&sym) {
        Some((sym - keysyms::KEY_XF86Switch_VT_1 + 1) as i32)
    } else if ctrl_alt && (keysyms::KEY_F1..=keysyms::KEY_F12).contains(&sym) {
        Some((sym - keysyms::KEY_F1 + 1) as i32)
    } else {
        None
    }
}

/// Consume key releases matched to presses swallowed by the Alt+Tab switcher.
/// Runs before modal routing so a modal taking focus cannot leak a stale release.
fn consume_switcher_swallowed_key(
    state: &mut WorkspaceCore,
    pressed: bool,
    phys_key: &(String, u32),
) -> bool {
    if !pressed && state.switcher.swallowed_keys.remove(phys_key) {
        return true;
    }
    if pressed && !state.switcher.is_open() {
        state.switcher.swallowed_keys.remove(phys_key);
    }
    false
}

/// Handle keyboard events for the Alt+Tab switcher. Returns `Some(decision)`
/// when the switcher owns routing for this key and `None` to continue to normal
/// compositor bindings.
fn handle_switcher_key(
    state: &mut WorkspaceCore,
    pressed: bool,
    mods: &smithay::input::keyboard::ModifiersState,
    raw_sym: u32,
    is_modifier_key: bool,
    phys_key: &(String, u32),
    action: Option<&crate::shortcuts::Action>,
) -> Option<FilterResult<()>> {
    let switch = action.and_then(crate::shortcuts::Action::switcher);
    let is_logout_chord = matches!(
        action,
        Some(crate::shortcuts::Action::Builtin(
            crate::shortcuts::Builtin::Logout
        ))
    );
    if !pressed {
        if state.switcher.is_open() {
            let held = state.switcher_hold.map_or(mods.alt, |c| {
                (!c.alt || mods.alt)
                    && (!c.ctrl || mods.ctrl)
                    && (!c.logo || mods.logo)
                    && (c.alt || c.ctrl || c.logo)
            });
            if !held {
                state.switcher_commit_pending = state.switcher.commit();
                state.queue_redraw();
            }
            // Forward non-swallowed releases so clients keep balanced modifier
            // state, without falling through into shell release handlers.
            return Some(FilterResult::Forward);
        }
        return None;
    }
    if state.switcher.is_open() && state.focused_layer.is_none() && !is_logout_chord {
        state.pending_super_overview = false;
        // Once open, Tab and the physical key above it navigate the switcher
        // even if another modifier was pressed after Alt.
        let navigation = match raw_sym {
            keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab => Some((
                crate::switcher::SwitcherMode::AllWindows,
                mods.shift || raw_sym == keysyms::KEY_ISO_Left_Tab,
            )),
            _ if phys_key.1 == 49 => Some((crate::switcher::SwitcherMode::SameApp, mods.shift)),
            _ => None,
        };
        if let Some((mode, reverse)) = switch.or(navigation) {
            state.switcher.swallowed_keys.insert(phys_key.clone());
            state.switcher_trigger(mode, reverse);
            return Some(FilterResult::Intercept(()));
        }
        if raw_sym == keysyms::KEY_Escape {
            state.switcher.swallowed_keys.insert(phys_key.clone());
            state.cancel_switcher();
            return Some(FilterResult::Intercept(()));
        }
        if matches!(
            raw_sym,
            keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space
        ) {
            state.switcher.swallowed_keys.insert(phys_key.clone());
            state.switcher_commit_pending = state.switcher.commit();
            state.queue_redraw();
            return Some(FilterResult::Intercept(()));
        }
        if matches!(raw_sym, keysyms::KEY_Right | keysyms::KEY_Down) {
            state.switcher.swallowed_keys.insert(phys_key.clone());
            if state.switcher.step(1) {
                state.queue_redraw();
            }
            return Some(FilterResult::Intercept(()));
        }
        if matches!(raw_sym, keysyms::KEY_Left | keysyms::KEY_Up) {
            state.switcher.swallowed_keys.insert(phys_key.clone());
            if state.switcher.step(-1) {
                state.queue_redraw();
            }
            return Some(FilterResult::Intercept(()));
        }
        if !is_modifier_key {
            state.switcher.swallowed_keys.insert(phys_key.clone());
            return Some(FilterResult::Intercept(()));
        }
        // Forward modifier presses without falling through into Super-tap or
        // normal shell bindings while the switcher is open.
        return Some(FilterResult::Forward);
    }
    let (mode, reverse) = switch?;
    if !state.overview_showing()
        && !state.overview_render_active()
        && state.focused_layer.is_none()
        && !state.rio_interaction_active()
        && !state.freeze_grab
        && (state.popup_grab.is_some() || !state.seat.get_pointer().is_some_and(|p| p.is_grabbed()))
        && state.switcher_trigger(mode, reverse)
    {
        state.switcher_hold = Some(*mods);
        if !mods.alt && !mods.ctrl && !mods.logo {
            state.switcher_commit_pending = state.switcher.commit();
        }
        state.pending_super_overview = false;
        state.switcher.swallowed_keys.insert(phys_key.clone());
        return Some(FilterResult::Intercept(()));
    }
    None
}

#[cfg(test)]
mod switcher_input_tests {
    use super::{consume_switcher_swallowed_key, handle_switcher_key};
    use crate::switcher::{SwitcherItem, SwitcherMode};
    use smithay::input::keyboard::{keysyms, FilterResult, ModifiersState};
    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::wayland_server::Display;

    fn test_core() -> crate::state::WorkspaceCore {
        let mut event_loop: EventLoop<crate::CalloopData> = EventLoop::try_new().unwrap();
        let display: Display<crate::state::WorkspaceCore> = Display::new().unwrap();
        crate::state::WorkspaceCore::new(&mut event_loop, display)
    }

    #[test]
    fn lock_swallows_only_the_matching_mouse_release() {
        use super::ButtonState::{Pressed, Released};
        let mut state = test_core();
        assert!(!state.lock_button("a".into(), 0x110, Pressed));
        state.reset_lock_shortcuts();
        state.lock.active = Some(1);
        assert!(state.lock_button("b".into(), 0x110, Pressed));
        state.lock.active = None;
        assert!(!state.lock_button("c".into(), 0x110, Pressed));
        assert!(!state.lock_button("c".into(), 0x110, Released));
        assert!(state.lock_button("b".into(), 0x110, Released));
        assert!(state.lock_button("a".into(), 0x110, Released));
    }

    fn open_two_item_switcher(state: &mut crate::state::WorkspaceCore) {
        let items = vec![
            SwitcherItem {
                id: 1,
                app_id: "org.app.One".into(),
                title: "One".into(),
                workspace: 0,
                minimized: false,
            },
            SwitcherItem {
                id: 2,
                app_id: "org.app.Two".into(),
                title: "Two".into(),
                workspace: 0,
                minimized: false,
            },
        ];
        assert!(state.switcher.open(
            SwitcherMode::AllWindows,
            items,
            "DP-1".into(),
            0,
            false,
            true,
        ));
    }

    #[test]
    fn ordinary_typing_does_not_query_device_id() {
        use super::KeyState::{Pressed, Released};
        let mut state = test_core();
        state.shortcuts = std::sync::Arc::new(crate::shortcuts::Table::parse(None));
        let device_queries = std::cell::Cell::new(0usize);
        let mut send = |code, ks, t| {
            state.route_keyboard_key_with(
                code,
                || {
                    device_queries.set(device_queries.get() + 1);
                    "kbd".to_string()
                },
                ks,
                t,
            )
        };
        // Plain 'a' press and release: no device id allocated.
        assert!(!send(38, Pressed, 1000));
        assert!(!send(38, Released, 2000));
        // Shifted 'A' press and release: no device id allocated.
        assert!(!send(50, Pressed, 3000));
        assert!(!send(38, Pressed, 4000));
        assert!(!send(38, Released, 5000));
        assert!(!send(50, Released, 6000));
        // Ctrl+c press and release: no device id allocated.
        assert!(!send(37, Pressed, 7000));
        assert!(!send(54, Pressed, 8000));
        assert!(!send(54, Released, 9000));
        assert!(!send(37, Released, 10_000));
        assert_eq!(device_queries.get(), 0);

        // An actual shortcut (Super+F) queries device id for press and release tracking.
        assert!(!send(133, Pressed, 11_000));
        assert!(send(41, Pressed, 12_000));
        assert!(send(41, Released, 13_000));
        assert!(!send(133, Released, 14_000));
        assert!(device_queries.get() > 0);
    }

    #[test]
    fn locked_keyboard_skips_launch_switcher_and_overview_bindings() {
        use super::KeyState::{Pressed, Released};
        let mut state = test_core();
        let config = serde_json::json!({
            "shortcuts": { "custom": [{ "key": "Super+E", "command": ["false"] }] }
        });
        state.shortcuts = std::sync::Arc::new(crate::shortcuts::Table::parse(Some(&config)));
        state.lock.active = Some(1);

        for (code, key_state) in [
            (133, Pressed),
            (26, Pressed),
            (26, Released),
            (133, Released),
            (64, Pressed),
            (23, Pressed),
            (23, Released),
            (64, Released),
            (133, Pressed),
            (133, Released),
        ] {
            assert!(!state.route_keyboard_key(("kbd".into(), code), key_state, 0));
        }

        assert!(state.shortcut_keys.is_empty());
        assert!(!state.switcher.is_open());
        assert_eq!(state.overview_stage(), 0);
        assert!(state.last_super_tap.is_none());
    }

    #[test]
    fn picker_releases_follow_the_press_across_visibility_and_device_changes() {
        use super::KeyState::{Pressed, Released};
        let mut state = test_core();
        let a = ("kbd".to_string(), 38);
        state.overview.showing = true;
        assert!(state.route_keyboard_key(a.clone(), Pressed, 0));
        state.overview.showing = false;
        assert!(!state.route_keyboard_key(("other".into(), 38), Released, 1));
        assert!(state.route_keyboard_key(a.clone(), Released, 2));
        assert!(!state.route_keyboard_key(a.clone(), Pressed, 3));
        state.overview.showing = true;
        assert!(!state.route_keyboard_key(a, Released, 4));
        assert!(!state.route_keyboard_key(("kbd".into(), 36), Released, 5));
    }

    #[test]
    fn vt_modifiers_added_after_f1_do_not_claim_its_release() {
        assert_eq!(super::vt_request(true, keysyms::KEY_F1, false), None);
        for sym in [keysyms::KEY_F1, keysyms::KEY_XF86Switch_VT_1] {
            assert_eq!(super::vt_request(false, sym, true), None);
            assert_eq!(super::vt_request(true, sym, true), Some(1));
        }
    }

    #[test]
    fn shift_held_before_super_still_allows_a_double_tap() {
        use super::KeyState::{Pressed, Released};
        let mut state = test_core();
        state.shortcuts = std::sync::Arc::new(crate::shortcuts::Table::parse(None));
        state.route_keyboard_key(("kbd".into(), 50), Pressed, 0);
        for stage in [1, 2] {
            state.route_keyboard_key(("kbd".into(), 133), Pressed, 1);
            state.route_keyboard_key(("kbd".into(), 133), Released, 2);
            assert_eq!(state.overview_stage(), stage);
        }
    }

    #[test]
    fn open_switcher_navigates_with_extra_ctrl() {
        let mut state = test_core();
        open_two_item_switcher(&mut state);
        let mods = ModifiersState {
            alt: true,
            ctrl: true,
            ..Default::default()
        };
        let before = state.switcher.selected_id();
        handle_switcher_key(
            &mut state,
            true,
            &mods,
            keysyms::KEY_Tab,
            false,
            &("kbd".into(), 23),
            None,
        );
        assert_ne!(before, state.switcher.selected_id());
        handle_switcher_key(
            &mut state,
            true,
            &mods,
            keysyms::KEY_dead_circumflex,
            false,
            &("kbd".into(), 49),
            None,
        );
        // Rebuilding the same-app list finds no real windows on this test seat.
        assert!(!state.switcher.is_open());
    }

    #[test]
    fn switcher_key_filter_blocks_modifier_fallthrough_and_commits_on_alt_release() {
        let mut state = test_core();
        open_two_item_switcher(&mut state);
        let tab_key = ("kbd0".to_string(), 23u32);
        let super_key = ("kbd0".to_string(), 133u32);
        let alt_key = ("kbd0".to_string(), 64u32);

        let alt_mods = ModifiersState {
            alt: true,
            ..Default::default()
        };
        let alt_super_mods = ModifiersState {
            alt: true,
            logo: true,
            ..Default::default()
        };

        // Super press while switcher is open must forward without falling
        // through to set pending_super_overview.
        let res = handle_switcher_key(
            &mut state,
            true,
            &alt_super_mods,
            keysyms::KEY_Super_L,
            true,
            &super_key,
            None,
        );
        assert!(matches!(res, Some(FilterResult::Forward)));
        assert!(!state.pending_super_overview);
        assert!(state.switcher.is_open());

        // Super release while Alt stays held must also return Forward and keep
        // the switcher open without falling through to bare-Super overview.
        let res = handle_switcher_key(
            &mut state,
            false,
            &alt_mods,
            keysyms::KEY_Super_L,
            true,
            &super_key,
            None,
        );
        assert!(matches!(res, Some(FilterResult::Forward)));
        assert!(state.switcher.is_open());

        // Tab press steps selection and records phys_key for release swallowing.
        let res = handle_switcher_key(
            &mut state,
            true,
            &alt_mods,
            keysyms::KEY_Tab,
            false,
            &tab_key,
            Some(&crate::shortcuts::Action::Builtin(
                crate::shortcuts::Builtin::Switch,
            )),
        );
        assert!(matches!(res, Some(FilterResult::Intercept(()))));
        assert!(state.switcher.swallowed_keys.contains(&tab_key));
        assert!(consume_switcher_swallowed_key(&mut state, false, &tab_key));
        assert!(!state.switcher.swallowed_keys.contains(&tab_key));

        // Logout chord bypasses the open switcher so the escape hatch runs.
        let logout_mods = ModifiersState {
            alt: true,
            ctrl: true,
            logo: true,
            ..Default::default()
        };
        let del_key = ("kbd0".to_string(), 119u32);
        assert!(handle_switcher_key(
            &mut state,
            true,
            &logout_mods,
            keysyms::KEY_Delete,
            false,
            &del_key,
            Some(&crate::shortcuts::Action::Builtin(
                crate::shortcuts::Builtin::Logout
            )),
        )
        .is_none());

        // Releasing Alt commits the selected window and forwards the modifier.
        let no_mods = ModifiersState::default();
        let res = handle_switcher_key(
            &mut state,
            false,
            &no_mods,
            keysyms::KEY_Alt_L,
            true,
            &alt_key,
            None,
        );
        assert!(matches!(res, Some(FilterResult::Forward)));
        assert!(!state.switcher.is_open());
        assert_eq!(state.switcher_commit_pending, Some(1));
    }

    #[test]
    fn modal_preemption_still_swallows_previously_intercepted_release() {
        let mut state = test_core();
        open_two_item_switcher(&mut state);
        let tab_key = ("kbd0".to_string(), 23u32);
        let alt_mods = ModifiersState {
            alt: true,
            ..Default::default()
        };
        let res = handle_switcher_key(
            &mut state,
            true,
            &alt_mods,
            keysyms::KEY_Tab,
            false,
            &tab_key,
            Some(&crate::shortcuts::Action::Builtin(
                crate::shortcuts::Builtin::Switch,
            )),
        );
        assert!(matches!(res, Some(FilterResult::Intercept(()))));

        // Cancel as modal arrival does: the held Tab release stays swallowed.
        state.cancel_switcher();
        assert!(!state.switcher.is_open());
        assert!(consume_switcher_swallowed_key(&mut state, false, &tab_key));
        assert!(!consume_switcher_swallowed_key(&mut state, false, &tab_key));
    }
}
