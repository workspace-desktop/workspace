//! Input handling: route winit keyboard/pointer events to the focused surface.
//!
//! Lifted from smallvil. Pointer-button press also raises + focuses the window
//! under the cursor (click-to-focus), satisfying acceptance criterion 2.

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
        },
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, SERIAL_COUNTER},
};

use crate::grabs::GutterResizeGrab;
use crate::layout::PointerAction;
use crate::state::TheCore;

impl TheCore {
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
                crate::layout::Orientation::Horizontal => smithay::input::pointer::CursorIcon::EwResize,
                crate::layout::Orientation::Vertical => smithay::input::pointer::CursorIcon::NsResize,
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
    /// The scroll multiplier for the device class `device_id` (a libinput sysname)
    /// belongs to: touchpads and mice have their own.
    fn scroll_multiplier_for(&self, device_id: &str) -> f64 {
        if self.touchpad_ids.contains(device_id) {
            self.input_cfg.touchpad.scroll_multiplier()
        } else {
            self.input_cfg.mouse.scroll_multiplier()
        }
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
        // would leave the grab's release working on a layout that is gone
        // (Greptile). The press goes to the grab like any other button.
        if pointer_grabbed {
            return false;
        }
        // A trusted modal owns every input event; a shell action running
        // underneath it would be exactly the bypass the modal role exists to
        // prevent (review). The press goes on to the modal like any other.
        if self.modal.as_ref().is_some_and(|s| s.alive()) {
            return false;
        }
        let cfg = if self.touchpad_ids.contains(device_id) {
            &self.input_cfg.touchpad
        } else {
            &self.input_cfg.mouse
        };
        let Some(action) = cfg.button_action(button) else {
            return false;
        };
        if action == crate::inputcfg::ButtonAction::Passthrough {
            return false;
        }
        // Keyed by device too: two mice pressing the same code must each keep
        // their own release to swallow (review).
        self.swallowed_buttons
            .insert((device_id.to_string(), button));
        // A bound button IS the gesture; a Super held meanwhile must not fire the
        // bare-Super overview on its release as well (CodeRabbit).
        self.pending_super_overview = false;
        self.run_button_action(action);
        true
    }
    fn run_button_action(&mut self, action: crate::inputcfg::ButtonAction) {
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
    fn focused_window(&self) -> Option<smithay::desktop::Window> {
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
    fn note_input_delivered(&mut self, serial: smithay::utils::Serial, focus: Option<WlSurface>) {
        let client = focus
            .and_then(|s| smithay::reexports::wayland_server::Resource::client(&s))
            .map(|c| c.id());
        self.recent_inputs
            .note(serial.into(), client, std::time::Instant::now());
    }
    /// The same for a button event, with `grab` the pointer grab it ran through,
    /// taken from [`Self::button_grab`] just before `pointer.button`.
    fn note_button_delivered(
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
    fn button_grab(pointer: &smithay::input::pointer::PointerHandle<TheCore>) -> crate::inputserial::ButtonGrab {
        use crate::inputserial::ButtonGrab;
        pointer
            .with_grab(|_, g| {
                if g.is::<smithay::input::pointer::ClickGrab<TheCore>>()
                    || g.is::<smithay::desktop::PopupPointerGrab<TheCore>>()
                {
                    ButtonGrab::ToFocus
                } else {
                    ButtonGrab::Other
                }
            })
            .unwrap_or(ButtonGrab::None)
    }
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        // A button or key press that reached no client, because the shell kept it or
        // nothing had focus, revokes every popup grab serial, and a release never moves
        // ownership (see [`crate::inputserial`]). The handler has many early returns,
        // so the check wraps it.
        let press = match &event {
            InputEvent::Keyboard { event, .. } => Some(event.state() == KeyState::Pressed),
            InputEvent::PointerButton { event, .. } => Some(event.state() == ButtonState::Pressed),
            _ => None,
        };
        if let Some(pressed) = press {
            self.recent_inputs.begin_event(pressed);
        }
        self.dispatch_input_event(event);
        if press.is_some() {
            self.recent_inputs.end_event();
        }
    }
    fn dispatch_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event, .. } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time_msec(&event);
                let pressed = event.state() == KeyState::Pressed;
                if pressed {
                    // Attention follows typing: keys land where the keyboard is.
                    self.note_attention_keyboard();
                }
                // Physical identity of THIS key event, for exact VT-chord
                // release matching (device ids may be recycled, but not within
                // the seconds a chord lives).
                let phys_key = (
                    smithay::backend::input::Device::id(&event.device()),
                    event.key_code().raw(),
                );

                let event_usec = Event::time(&event);
                let keyboard = self.seat.get_keyboard().unwrap();
                let intercepted = keyboard.input::<(), _>(
                    self,
                    event.key_code(),
                    event.state(),
                    serial,
                    time,
                    |state, mods, keysym| {
                        // VT SWITCH (Ctrl+Alt+F1..F12) — checked before EVERYTHING,
                        // including the modal guard and the overview capture: this is the
                        // emergency escape hatch on a bare TTY, and a wedged shell (hung
                        // modal, stuck grab) must never trap the user on our VT. Two
                        // spellings, because the hatch must survive keymap configuration:
                        // the XF86Switch_VT_n keysyms xkb synthesizes via srvr_ctrl
                        // (fkey2vt), AND raw Ctrl+Alt+F1..F12 for keymaps without that
                        // mapping (e.g. XKB_DEFAULT_OPTIONS=srvrkeys:none — Sol review).
                        // On the winit/nested backend there's no session, so the chord
                        // falls through harmlessly to the host compositor's own handling.
                        let raw_sym = keysym.modified_sym().raw();
                        // The VT number this sym maps to under EITHER spelling (the
                        // synthesized XF86 keysym, or the plain F key once the mods
                        // are up) — used both to fire and to match the pending release.
                        let sym_vt: Option<i32> = if (keysyms::KEY_XF86Switch_VT_1
                            ..=keysyms::KEY_XF86Switch_VT_12)
                            .contains(&raw_sym)
                        {
                            Some((raw_sym - keysyms::KEY_XF86Switch_VT_1 + 1) as i32)
                        } else if (keysyms::KEY_F1..=keysyms::KEY_F12).contains(&raw_sym) {
                            Some((raw_sym - keysyms::KEY_F1 + 1) as i32)
                        } else {
                            None
                        };
                        // A dangling release from a fired chord: if Ctrl/Alt were let
                        // go BEFORE the F key, the release no longer matches the chord
                        // predicates below. Swallow ONLY the key that fired — an
                        // unrelated F key pressed in between keeps its balanced
                        // press/release delivery (bot review round 2).
                        // Exact physical-key ownership of pending VT releases:
                        //  - a RELEASE of a key we owe swallows + clears it (even
                        //    with the modifiers long gone);
                        //  - a PLAIN re-press of that key clears the debt and
                        //    forwards normally (a clean new press/release pair
                        //    begins — its release must reach the client);
                        //  - entries older than VT_PENDING_TTL are dead (their
                        //    release happened on another VT) and are ignored.
                        // Another keyboard's identical F key has a different
                        // device id and is untouched. No lifecycle hooks needed.
                        if state.pending_vt_release.contains_key(&phys_key) {
                            if !pressed {
                                // A pending release is swallowed however old: the
                                // key was HELD this whole time (long chords, slow
                                // VT round trips) and its down never reached any
                                // client. Age never expires ownership of a key
                                // that eventually speaks (bot review round 7).
                                state.pending_vt_release.remove(&phys_key);
                                return FilterResult::Intercept(());
                            } else {
                                let chord_press = (keysyms::KEY_XF86Switch_VT_1
                                    ..=keysyms::KEY_XF86Switch_VT_12)
                                    .contains(&raw_sym)
                                    || (mods.ctrl && mods.alt);
                                if !chord_press {
                                    // Plain re-press: the old debt is void.
                                    state.pending_vt_release.remove(&phys_key);
                                }
                            }
                        }
                        // The TTL is PURE map hygiene: entries whose key never
                        // speaks again (release consumed by another VT, device
                        // unplugged mid-chord) are pruned only when the map grows
                        // past any plausible live set. It never gates swallowing.
                        if state.pending_vt_release.len() > 32 {
                            state
                                .pending_vt_release
                                .retain(|_, at| at.elapsed() <= crate::state::VT_PENDING_TTL);
                        }
                        let chord = (keysyms::KEY_XF86Switch_VT_1
                            ..=keysyms::KEY_XF86Switch_VT_12)
                            .contains(&raw_sym)
                            || (mods.ctrl && mods.alt);
                        if let (Some(vt), true) = (sym_vt, chord) {
                            if let Some(udev) = state.udev.as_mut() {
                                if pressed {
                                    tracing::info!(vt, "vt switch requested (ctrl+alt+f{vt})");
                                    use smithay::backend::session::Session;
                                    if let Err(e) = udev.session.change_vt(vt) {
                                        tracing::warn!(error = %e, vt, "vt switch failed");
                                    }
                                    state
                                        .pending_vt_release
                                        .insert(phys_key.clone(), std::time::Instant::now());
                                } else {
                                    state.pending_vt_release.remove(&phys_key);
                                }
                                // Swallow press AND release: no client should see half a
                                // chord for a key that moved the whole seat elsewhere.
                                return FilterResult::Intercept(());
                            }
                        }
                        // A frozen screen shows windows as they were before a GPU
                        // loss, not as they are: a window mapped since then could
                        // have the focus. Presses reach no one until a new frame is
                        // up, and neither do their releases. Keys held from before
                        // still release normally, so none sticks.
                        if pressed {
                            if crate::udev::display_frozen(state, event_usec) {
                                state.frozen_keys.insert(phys_key.clone());
                                return FilterResult::Intercept(());
                            }
                            // A plain press starts a new pair: a release lost to a
                            // VT switch must not swallow this one's.
                            state.frozen_keys.remove(&phys_key);
                        } else if state.frozen_keys.remove(&phys_key) {
                            // A modifier's release goes out, straight to the client:
                            // Smithay counted its press as held, and only a release
                            // the client receives carries the modifier state that
                            // clears it. No shell chord runs on it.
                            if keysym.modified_sym().is_modifier_key() {
                                return FilterResult::Forward;
                            }
                            return FilterResult::Intercept(());
                        }
                        // While the system modal is up it owns the keyboard exclusively:
                        // no compositor chord (Super+Space/F/T/M/G, Print, the Super-tap
                        // overview) may fire — every key goes to the modal so it can't be
                        // dismissed or worked around by a global shortcut.
                        if state.modal.as_ref().is_some_and(|s| s.alive()) {
                            return FilterResult::Forward;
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
                        if state.overview_showing()
                            && !state.overview.app_grid
                            && state.focused_layer.is_none()
                        {
                            let sym = keysym.modified_sym().raw();
                            let chord = mods.logo || mods.ctrl || mods.alt;
                            // Esc while the picker owns the screen: a PRESS with a
                            // non-empty query clears it (staying in the overview); an
                            // empty query falls through to the Esc-leaves binding below.
                            // Either way, the Esc RELEASE is swallowed HERE while still
                            // showing — no stale `pending_esc_release` to leak later (that
                            // flag is only for the leave path, whose release lands AFTER
                            // the overview is already gone, so this guard is false then).
                            if sym == keysyms::KEY_Escape {
                                if pressed && !state.overview.search.is_empty() {
                                    state.clear_overview_search();
                                    state.queue_redraw();
                                    return FilterResult::Intercept(());
                                }
                                if !pressed {
                                    return FilterResult::Intercept(());
                                }
                            }
                            if !chord {
                                let printable =
                                    char::from_u32(xkb::keysym_to_utf32(keysym.modified_sym()))
                                        .filter(|c| !c.is_control());
                                let is_edit = matches!(
                                    sym,
                                    keysyms::KEY_BackSpace
                                        | keysyms::KEY_Return
                                        | keysyms::KEY_KP_Enter
                                        | keysyms::KEY_Left
                                        | keysyms::KEY_Right
                                );
                                if is_edit || printable.is_some() {
                                    let is_enter =
                                        matches!(sym, keysyms::KEY_Return | keysyms::KEY_KP_Enter);
                                    if pressed && !is_enter {
                                        match sym {
                                            keysyms::KEY_BackSpace => {
                                                if state.overview.search.pop().is_some() {
                                                    state.overview_search_changed();
                                                }
                                            }
                                            keysyms::KEY_Left => state.overview_move_selection(-1),
                                            keysyms::KEY_Right => state.overview_move_selection(1),
                                            _ => {
                                                if let Some(c) = printable {
                                                    state.overview.search.push(c);
                                                    state.overview_search_changed();
                                                }
                                            }
                                        }
                                    } else if !pressed && is_enter {
                                        // Activate on RELEASE, not press: activation leaves the
                                        // overview, so acting on the press would let THIS key's
                                        // release (overview now gone, capture guard above false)
                                        // fall through to the freshly focused client as a bare
                                        // key-up. On the release we're still in the picker at the
                                        // guard, so the whole event is intercepted below.
                                        state.overview_activate_selection();
                                    }
                                    // Swallow BOTH press and release so a still-focused client
                                    // never sees a half key event for a key the overview consumed.
                                    return FilterResult::Intercept(());
                                }
                            }
                        }
                        // Workspace mode SET keys (idempotent): Super+T = Tiling,
                        // Super+M = Mixed, Super+G = Floating. Act on press; swallow the
                        // matching release (tracked via pending_super_*_release) so the
                        // client never sees an unmatched key-up if Super is freed first.
                        let is_t = keysym.modified_sym().raw() == keysyms::KEY_t;
                        let is_m = keysym.modified_sym().raw() == keysyms::KEY_m;
                        let is_g = keysym.modified_sym().raw() == keysyms::KEY_g;
                        // Super+Space summons the app launcher (a separate process).
                        let is_space = keysym.modified_sym().raw() == keysyms::KEY_space;
                        // Log-out escape hatch (see the binding below).
                        let is_delete = matches!(
                            keysym.modified_sym().raw(),
                            keysyms::KEY_Delete | keysyms::KEY_KP_Delete
                        );
                        // Super+F toggles the focused window tiled<->floating (Mixed);
                        // Super+Shift+F pins/unpins its app to always-float. Match both
                        // cases since Shift maps the modified sym to 'F'.
                        let is_f =
                            matches!(keysym.modified_sym().raw(), keysyms::KEY_f | keysyms::KEY_F);
                        // A bare Super TAP (press → release with nothing between, the
                        // GNOME gesture) toggles the overview on the RELEASE; Esc leaves
                        // it. Any other key press while Super is down makes it a chord
                        // and disarms the tap (the Super+X binds below all do).
                        let is_super = matches!(
                            keysym.modified_sym().raw(),
                            keysyms::KEY_Super_L | keysyms::KEY_Super_R
                        );
                        let is_esc = keysym.modified_sym().raw() == keysyms::KEY_Escape;
                        // PrintScreen opens the screenshot UI (the-shot). Bound here for
                        // real TTY sessions; a nested host usually grabs the key first —
                        // the system-control menu button is the always-works path.
                        let is_print = keysym.modified_sym().raw() == keysyms::KEY_Print;
                        if pressed {
                            if is_print {
                                state.pending_super_overview = false;
                                // Key REPEATS re-enter here (~50ms apart while held):
                                // the pending flag doubles as the repeat guard, so
                                // exactly one spawn per physical keypress.
                                if !state.pending_print_release {
                                    state.pending_print_release = true;
                                    state.spawn_shot_ui();
                                }
                                return FilterResult::Intercept(());
                            }
                            state.pending_super_overview = is_super;
                            // `focused_layer.is_none()` is the load-bearing part. A
                            // keyboard-interactive layer (the screenshot tool, the
                            // launcher) owns Esc: without this guard the first Esc closed
                            // the overview BEHIND the tool instead of the tool itself
                            // (user report). That was previously worked around by
                            // dismissing the overview when the-shot mapped — which is
                            // what made the overview-only dock impossible to screenshot,
                            // because dismissing it unmaps the dash a frame later. Guard
                            // the key here and the workaround is unnecessary.
                            if is_esc && state.overview_showing() && state.focused_layer.is_none() {
                                state.pending_esc_release = true;
                                state.set_overview(false, true);
                                return FilterResult::Intercept(());
                            }
                            // Escape leaves a rio menu, pick or sweep. The grab is
                            // dropped after this filter returns (see below), not from
                            // inside it.
                            // A rio interaction is checked before the stale-release guard
                            // below: a lost release must never leave rio without Escape.
                            if is_esc && state.rio_interaction_active() {
                                state.rio_cancel_pending = true;
                                // The matching release is swallowed too (below), or the
                                // focused client gets a key-up it never saw go down.
                                state.pending_esc_release = true;
                                return FilterResult::Intercept(());
                            }
                            // Repeats of an Escape whose release is still owed stay ours
                            // too; the client saw no key-down to match.
                            if is_esc && state.pending_esc_release {
                                return FilterResult::Intercept(());
                            }
                            if mods.logo && is_t {
                                state.pending_super_t_release = true;
                                state.set_active_mode(crate::layout::LayoutKind::Tiled);
                                return FilterResult::Intercept(());
                            }
                            if mods.logo && is_m {
                                state.pending_super_m_release = true;
                                state.set_active_mode(crate::layout::LayoutKind::Mixed(
                                    crate::layout::tiled::TilingStrategy::Bsp,
                                ));
                                return FilterResult::Intercept(());
                            }
                            if mods.logo && is_g {
                                state.pending_super_g_release = true;
                                state.set_active_mode(crate::layout::LayoutKind::Floating);
                                return FilterResult::Intercept(());
                            }
                            // ESCAPE HATCH: Ctrl+Alt+Super+Delete logs out, the same
                            // clean path as the bar's power menu (fade, exit 42, the
                            // supervisor ends the session). The bar is the ONLY way out
                            // otherwise, so a broken or empty bar stranded the session
                            // with no way to log out (dogfooding report). Deliberately
                            // a four-key chord: nothing hits it by accident.
                            if mods.logo && mods.ctrl && mods.alt && is_delete {
                                state.pending_logout_release = true;
                                tracing::info!("logout requested via Ctrl+Alt+Super+Delete");
                                state.start_shutdown_fade();
                                return FilterResult::Intercept(());
                            }
                            if mods.logo && is_space {
                                state.pending_super_space_release = true;
                                state.toggle_launcher();
                                return FilterResult::Intercept(());
                            }
                            if mods.logo && is_f {
                                state.pending_super_f_release = true;
                                if mods.shift {
                                    state.toggle_focused_app_always_float();
                                } else {
                                    state.toggle_focused_window_float();
                                }
                                return FilterResult::Intercept(());
                            }
                        } else if is_super && state.pending_super_overview {
                            // Complete the bare-Super tap: toggle, but FORWARD the
                            // release. The press was forwarded, so intercepting the
                            // release would leave the client's modifier state (and
                            // smithay's forwarded_pressed_keys) claiming Super is held
                            // forever — every later keystroke would read as Super+key
                            // until a refocus. A balanced press+release is harmless.
                            state.pending_super_overview = false;
                            let now = state.start_time.elapsed();
                            let double = state
                                .last_super_tap
                                .is_some_and(|t| now.saturating_sub(t).as_millis() < 400);
                            state.last_super_tap = Some(now);
                            if double && state.overview_stage() != 2 {
                                // Double-Super → APP_GRID, GNOME-style.
                                state.set_overview_stage(2, true);
                            } else {
                                state.toggle_overview();
                            }
                            return FilterResult::Forward;
                        } else if is_print && state.pending_print_release {
                            state.pending_print_release = false;
                            return FilterResult::Intercept(());
                        } else if is_esc && state.pending_esc_release {
                            state.pending_esc_release = false;
                            return FilterResult::Intercept(());
                        } else if is_t && state.pending_super_t_release {
                            state.pending_super_t_release = false;
                            return FilterResult::Intercept(());
                        } else if is_m && state.pending_super_m_release {
                            state.pending_super_m_release = false;
                            return FilterResult::Intercept(());
                        } else if is_g && state.pending_super_g_release {
                            state.pending_super_g_release = false;
                            return FilterResult::Intercept(());
                        } else if is_space && state.pending_super_space_release {
                            state.pending_super_space_release = false;
                            return FilterResult::Intercept(());
                        } else if is_f && state.pending_super_f_release {
                            state.pending_super_f_release = false;
                            return FilterResult::Intercept(());
                        } else if is_delete && state.pending_logout_release {
                            state.pending_logout_release = false;
                            return FilterResult::Intercept(());
                        }
                        FilterResult::Forward
                    },
                );
                if intercepted.is_none() {
                    self.note_input_delivered(serial, keyboard.current_focus());
                }
                // Escape asked to end a rio interaction: drop its pointer grab here,
                // with the keyboard filter off the stack.
                if self.rio_cancel_pending {
                    self.rio_cancel_pending = false;
                    self.rio_cancel();
                }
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

                let from = pointer.current_location();
                let pos = self.clamp_to_outputs(from + event.delta());
                self.check_hot_corner(pos);
                self.note_attention_at(pos);
                // The overview drag must follow RELATIVE motion too (libinput mice
                // on the TTY backend) — it only tracked the absolute path before,
                // so on real hardware the ghost froze and the slop never crossed.
                if self.overview.drag.is_some() {
                    self.update_overview_drag(pos);
                    if self.overview_render_active() {
                        self.queue_redraw();
                    }
                }

                let serial = SERIAL_COUNTER.next_serial();
                let under = self.pointer_surface_under(pos);
                pointer.motion(
                    self,
                    under,
                    &MotionEvent {
                        location: pos,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
                self.update_resize_hint(pos);
                self.screencopy_cursor_moved(from, pointer.current_location());
                // The udev backend draws the cursor itself — every motion is damage.
                if self.udev.is_some() {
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

                let pos = self
                    .clamp_to_outputs(event.position_transformed(bbox.size) + bbox.loc.to_f64());
                // While the hotplug pulse scales the frame, a finger or pen lands on
                // the picture as drawn: map the contact point back through the
                // inverse of the pulse around its screen's centre (review). Relative
                // pointers need nothing — their cursor is scaled with the scene.
                let pos = self.unpulse(pos);
                self.check_hot_corner(pos);
                self.note_attention_at(pos);

                // An armed overview drag follows the cursor; past the slop threshold it
                // becomes a real drag (the renderer draws the ghost + drop feedback).
                let mut drag_active = false;
                if self.overview.drag.is_some() {
                    self.update_overview_drag(pos);
                    drag_active = self
                        .overview
                        .drag
                        .as_ref()
                        .is_some_and(|d| d.started);
                }
                if drag_active {
                    self.queue_redraw();
                }

                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                let from = pointer.current_location();
                let under = self.pointer_surface_under(pos);

                pointer.motion(
                    self,
                    under,
                    &MotionEvent {
                        location: pos,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
                self.update_resize_hint(pos);
                self.screencopy_cursor_moved(from, pointer.current_location());
                // The udev backend draws the cursor itself — every motion is damage.
                // (The drag-redraw above covers the overview case; this is the normal one.)
                if self.udev.is_some() {
                    self.queue_redraw();
                }
            }
            InputEvent::PointerButton { event, .. } => {
                // A frozen screen: the click would land on what is there now,
                // not on what the user sees (see the keyboard path). Its release
                // is swallowed too, like a consumed extra button's.
                if event.state() == ButtonState::Pressed && crate::udev::display_frozen(self, Event::time(&event)) {
                    self.swallowed_buttons
                        .insert((smithay::backend::input::Device::id(&event.device()), event.button_code()));
                    return;
                }
                let pointer = self.seat.get_pointer().unwrap();
                let keyboard = self.seat.get_keyboard().unwrap();
                let serial = SERIAL_COUNTER.next_serial();
                let button = event.button_code();
                let button_state = event.state();
                if ButtonState::Pressed == button_state {
                    // Attention follows clicks — including one that only closes a
                    // popover or presses a launcher button on another screen.
                    self.note_attention_at(pointer.current_location());
                }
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
                        ButtonState::Released => self.rio.held.retain(|(d, b)| !(*d == dev && *b == button)),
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
                                let loc = smithay::utils::Point::<f64, smithay::utils::Logical>::from((
                                    gloc.x - drag.origin.x as f64,
                                    gloc.y - drag.origin.y as f64,
                                ));
                                if drag.started {
                                    // A DROP answers two INDEPENDENT questions, and this
                                    // handler used to resolve only one of them.
                                    //
                                    // WHICH SCREEN — the output under the cursor at
                                    // release. The overview draws every monitor, so
                                    // dragging onto another monitor's spread is the
                                    // obvious gesture for "put it over there"; but the
                                    // only action here was the `Thumb` arm below, and
                                    // `hit()` has no notion of outputs, so such a drop
                                    // came back `Tile` and did precisely nothing (user
                                    // report: windows cannot be dragged to other screens
                                    // from the overview). Hand the window over the same
                                    // way a desktop tile-drag does — the source layout
                                    // forgets it, the target adopts it — then let the
                                    // target's arrange place it.
                                    let target_out = self.output_name_at(gloc);
                                    if target_out != self.output_name_for_window(&drag.window)
                                        && self.hand_window_to_output(&drag.window, &target_out)
                                    {
                                        // Settle geometry BEFORE any workspace move: the
                                        // stash records the window's current location, so
                                        // stashing first would preserve the OLD screen's
                                        // coordinates and undo the handover on restore.
                                        self.arrange_all();
                                        self.queue_redraw();
                                    }
                                    // WHICH WORKSPACE — unchanged: a drop on a workspace
                                    // thumbnail moves it there. A same-workspace drop is
                                    // still a no-op, which is now correct rather than
                                    // load-bearing, because the screen half is handled.
                                    // `size`/`loc` below are the DRAG's frame — the
                                    // output the press happened on (drag.out_size /
                                    // drag.origin). Counting workspaces from the release
                                    // output would test one screen's coordinates against
                                    // another screen's strip.
                                    let drop_ws_count = self
                                        .space
                                        .outputs()
                                        .find(|o| o.name() == drag.output)
                                        .map(|o| self.workspaces_for_output(o))
                                        .unwrap_or_else(|| self.workspaces.len());
                                    let drag_output = self
                                        .space
                                        .outputs()
                                        .find(|o| o.name() == drag.output)
                                        .cloned();
                                    if let crate::overview::OverviewHit::Thumb(i) =
                                        crate::overview::hit(
                                            size,
                                            loc,
                                            drop_ws_count,
                                            self.active_workspace,
                                            self.overview_chrome(),
                                            self.bar_bands_of(drag_output.as_ref()),
                                            self.picker_target_on(drag_output.as_ref()),
                                        )
                                    {
                                        self.move_window_to_workspace(&drag.window, i);
                                        // The dynamic invariant — an emptied workspace
                                        // collapses, exactly one trailing empty stays —
                                        // ran on workspace switches and on leaving the
                                        // overview, not here: a workspace emptied by
                                        // this very drop lingered in the strip until
                                        // the overview was closed (report).
                                        self.ensure_workspace_invariant();
                                    }
                                } else {
                                    // A CLICK on a window miniature (never crossed the
                                    // slop): activate it. In the tile that means focus
                                    // + leave the overview; on a thumbnail it switches
                                    // to that workspace (staying in the overview).
                                    match drag.hit {
                                        crate::overview::OverviewHit::Thumb(i) => {
                                            self.activate_workspace(i as u32);
                                            if self.focused_layer.is_some() {
                                                self.refresh_layer_keyboard_focus();
                                            }
                                        }
                                        _ => {
                                            let id = crate::layout::window_state(&drag.window)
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
                        let gp = smithay::utils::Point::<i32, smithay::utils::Logical>::from((gloc.x as i32, gloc.y as i32));
                        // Keep the OUTPUT, not just its geometry: the overview spreads
                        // only that output's windows, so the hit-tests need it too or a
                        // click would be matched against a different screen's spread.
                        // Mirrors are skipped, exactly as the renderer skips them. A
                        // mirror and its source cover the SAME global region, so a plain
                        // "which output contains this point" answers with whichever the
                        // iteration reached first. When that was the mirror, the click
                        // was matched against a spread computed for a different output
                        // than the one on screen, and clicks and close buttons landed on
                        // the wrong window or on nothing.
                        let usable = |o: &&smithay::output::Output| {
                            !self.displays.mirrors.contains_key(&o.name())
                        };
                        let hit_output = self
                            .space
                            .outputs()
                            .filter(usable)
                            .find(|o| {
                                self.space.output_geometry(o).is_some_and(|g| g.contains(gp))
                            })
                            .or_else(|| self.space.outputs().find(usable))
                            .cloned();
                        let out_geo = hit_output
                            .as_ref()
                            .and_then(|o| self.space.output_geometry(o));
                        let loc = out_geo
                            .map(|g| smithay::utils::Point::<f64, smithay::utils::Logical>::from((gloc.x - g.loc.x as f64, gloc.y - g.loc.y as f64)))
                            .unwrap_or(gloc);
                        let size = out_geo.map(|g| g.size);
                        // During the app grid's entry motion presses on the grid's
                        // screen are swallowed and act on nothing: the picker's
                        // targets are not on screen there any more, the grid's not
                        // yet (it takes the pointer once settled). The other screens
                        // stay in the picker and keep their clicks.
                        let grid_entering = self.overview.app_grid
                            && self.overview_anim_active()
                            && hit_output.as_ref().is_some_and(|o| self.grid_output().is_some_and(|g| g == *o));
                        if let Some(size) = size.filter(|_| !grid_entering) {
                            // Ask the SAME question the renderer asked for this screen:
                            // a strip that was not drawn must not be clickable.
                            let ws_count = hit_output
                                .as_ref()
                                .map(|o| self.workspaces_for_output(o))
                                .unwrap_or_else(|| self.workspaces.len());
                            let h = crate::overview::hit(
                                size,
                                loc,
                                ws_count,
                                self.active_workspace,
                                self.overview_chrome(),
                                self.bar_bands_of(hit_output.as_ref()),
                                self.picker_target_on(hit_output.as_ref()),
                            );
                            // A press ON a window miniature arms a potential drag; the
                            // action (click-to-activate vs drop-to-move) resolves at
                            // release. Presses on empty overview ground keep their
                            // immediate click semantics. In APP_GRID the grid client
                            // overlay owns all pointer input, so no drags arm here.
                            let btn_origin = out_geo.map(|g| g.loc).unwrap_or_default();
                            if let Some(w) =
                                crate::overview::close_button_at(
                                    self,
                                    size,
                                    btn_origin,
                                    loc,
                                    hit_output.as_ref(),
                                )
                            {
                                // Close button beats everything under it: no drag
                                // arms, the overview stays open, the window closes.
                                if let Some(t) = w.toplevel() {
                                    t.send_close();
                                }
                                self.queue_redraw();
                            } else if let Some(i) = self.overview_app_at(size, loc, hit_output.as_ref()) {
                                // App tiles draw ABOVE the spread: they win the
                                // hit even when a large window sits underneath.
                                let app = self.overview.search_apps[i].clone();
                                // Not during a logout: the teardown's snapshot is
                                // final, and a launch now would outlive the display.
                                if self.shutdown_fade_started.is_none() {
                                    crate::appsearch::launch(&app, self.socket_name.as_os_str());
                                }
                                self.set_overview(false, true);
                            } else if let Some((window, _ws)) = self
                                .picker_target_on(hit_output.as_ref())
                                .then(|| {
                                    let origin = out_geo.map(|g| g.loc).unwrap_or_default();
                                    crate::overview::window_at(self, size, origin, loc, hit_output.as_ref())
                                })
                                .flatten()
                            {
                                let (origin, out_size) = out_geo
                                    .map(|g| (g.loc, g.size))
                                    .unwrap_or((smithay::utils::Point::default(), size));
                                self.overview.drag = Some(crate::overview::OverviewDrag {
                                    window,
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
                                    crate::overview::OverviewHit::Tile
                                    | crate::overview::OverviewHit::Backdrop => {
                                        self.set_overview(false, true)
                                    }
                                    // The search field: the press is swallowed and
                                    // does nothing.
                                    crate::overview::OverviewHit::Ignore => {}
                                }
                            }
                        }
                    }
                    return;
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
                        self.rio.held.push((smithay::backend::input::Device::id(&event.device()), button));
                        let start_data = PointerGrabStartData {
                            focus: None,
                            button,
                            location: loc,
                        };
                        pointer.set_grab(self, crate::grabs::RioGrab::new(start_data), serial, Focus::Clear);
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
            InputEvent::PointerAxis { event, .. } => {
                // A frozen screen: scrolling would move content the user can't
                // see. A zero-length event, the end of a touchpad scroll, still
                // goes out so a scroll begun before the loss ends cleanly.
                if crate::udev::display_frozen(self, Event::time(&event)) {
                    let moves = [Axis::Horizontal, Axis::Vertical].into_iter().any(|axis| {
                        event.amount(axis).is_some_and(|a| a != 0.0) || event.amount_v120(axis).is_some_and(|a| a != 0.0)
                    });
                    if moves {
                        return;
                    }
                }
                let source = event.source();
                // A wheel notch (or a swipe) while Super is down makes it a chord —
                // Super+scroll walks workspaces below — not a tap: releasing Super
                // afterwards must not open the overview on top of the switch
                // (report: "holding Super and scrolling, letting go opens the
                // overview"). Same rule as pointer buttons and other keys.
                self.pending_super_overview = false;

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
                // A pointer grab (a rio menu or sweep, a drag) owns the wheel: the
                // shell's own wheel bindings below step aside and the event goes to
                // the grab, which may use or drop it.
                let pointer_grabbed = self.seat.get_pointer().is_some_and(|p| p.is_grabbed());

                // GNOME: while the overview picker owns the screen, the wheel
                // walks workspaces instead of scrolling any client. One step per
                // wheel notch (±15.0 accumulated — trackpads add up too); no
                // wrap-around, matching GNOME. The APP_GRID stage cedes input to
                // the grid client (it pages itself), so only the picker captures.
                if self.overview_showing()
                    && !self.overview.app_grid
                    && self.focused_layer.is_none()
                    && !pointer_grabbed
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
                        // and panic (min > max) — degrade to a no-op (Kimi).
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
                        && !pointer_grabbed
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
                        let px = if source == AxisSource::Finger { amount * 1.5 } else { amount * 6.0 };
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
                if logo_held && !pointer_grabbed && !self.overview_showing() && self.focused_layer.is_none() {
                    let amount = if vertical_amount != 0.0 {
                        vertical_amount
                    } else {
                        horizontal_amount
                    };
                    self.overview_scroll_accum += amount;
                    if self.overview_scroll_accum.abs() >= 15.0 {
                        let step: i32 = if self.overview_scroll_accum > 0.0 { 1 } else { -1 };
                        self.overview_scroll_accum = 0.0;
                        // An EMPTY workspace list would invert the clamp range
                        // and panic (min > max) — degrade to a no-op (Kimi).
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
