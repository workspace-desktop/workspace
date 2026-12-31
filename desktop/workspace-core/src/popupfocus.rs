//! Where the keyboard goes when a client's menu (an `xdg_popup` with a grab) closes.
//!
//! smithay's popup grab hands the keyboard to the menu's ROOT surface when the grab
//! ends. For an app's own context menu that is the app window, which is right. For a
//! bar menu the root is the bar's layer surface, which the user never focused: it is
//! usually `keyboard: none`, and its focused widget is the button that opened the
//! menu. So after the quick settings closed, Enter opened them again, and the click
//! that closed them never focused the window it landed on (smithay keeps the press
//! inside its grab, where the compositor's click-to-focus does not run).
//!
//! The fix has two parts. A press outside the menu's client ends the grab before the
//! normal click handling runs, so the window under the pointer is focused and gets
//! the press like any other click. And whenever a grab ends, the keyboard goes back
//! to where it was before the menu opened, decided by [`hand_back`].

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Resource, Weak};
use smithay::utils::{IsAlive, Serial, SERIAL_COUNTER};

use crate::state::WorkspaceCore;

/// Recorded when a menu chain takes the keyboard.
///
/// Both surfaces are held weakly so a window that closes while a menu is open
/// can free its surface state without waiting for the menu record to clear.
#[derive(Debug, Clone)]
pub struct Opened {
    /// Where the keyboard was just before.
    pub before: Option<Weak<WlSurface>>,
    /// The menu's root surface (the bar, or the app window).
    pub root: Weak<WlSurface>,
}

/// State of the surface that held keyboard focus when the menu opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Before<S> {
    /// Nothing held keyboard focus.
    None,
    /// The surface is still alive and can take keyboard focus back.
    Usable(S),
    /// The surface closed or left the active workspace while the menu was open.
    Gone,
}

/// What to do with the keyboard focus once a menu has closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandBack<S> {
    /// Leave the focus where it is: something else owns the keyboard.
    Leave,
    /// Move the keyboard to this surface, or to nothing.
    Focus(Option<S>),
}

/// The state [`hand_back`] decides from. `S` is a surface; tests use plain values.
#[derive(Debug, Clone)]
pub struct Closed<S> {
    /// A system modal is up. It holds the keyboard and its own code restores focus.
    pub modal: bool,
    /// The screen is frozen after a GPU loss. Focus changes wait for the thaw.
    pub frozen: bool,
    /// The keyboard is still where the menu put it: on the menu, on the menu's root,
    /// on a surface that is gone, or on nothing. When some other live surface holds
    /// it, the compositor or the user moved it on purpose and it stays there.
    pub held_by_menu: bool,
    /// The exclusive layer that owns the keyboard (the launcher), if one is up.
    pub exclusive_layer: Option<S>,
    /// Where the keyboard was when the menu opened, and whether it can still
    /// take focus back.
    pub before: Before<S>,
    /// The topmost window on the active workspace, for when `before` is gone.
    pub top_window: Option<S>,
}

/// Decide where the keyboard goes after a menu closed.
pub fn hand_back<S>(c: Closed<S>) -> HandBack<S> {
    if c.modal || c.frozen || !c.held_by_menu {
        return HandBack::Leave;
    }
    if let Some(layer) = c.exclusive_layer {
        return HandBack::Focus(Some(layer));
    }
    match c.before {
        Before::None => HandBack::Focus(None),
        Before::Usable(before) => HandBack::Focus(Some(before)),
        // The window closed or left the active workspace while the menu was open.
        // Take the one a workspace switch would have focused.
        Before::Gone => HandBack::Focus(c.top_window),
    }
}

/// Does a button press end the menu grab before it is handled?
///
/// smithay dismisses a popup grab on a press whose pointer focus is not the menu's
/// client. That focus is the surface under the pointer (`under_client`) when it
/// belongs to the menu's client (`menu_client`), and nothing otherwise. Only a live
/// grab that smithay's popup pointer grab is running counts (`grab_live`), so a
/// second button during a click or a compositor grab is left alone.
pub fn press_leaves_menu<C: PartialEq>(
    grab_live: bool,
    under_client: Option<C>,
    menu_client: Option<C>,
) -> bool {
    if !grab_live {
        return false;
    }
    match (under_client, menu_client) {
        (Some(under), Some(menu)) => under != menu,
        // Nothing under the pointer (the desktop, compositor chrome), or a menu
        // whose client is gone: smithay dismisses on both.
        _ => true,
    }
}

/// Whether the grab of a menu has `pointer`, also one that its app has closed.
pub(crate) fn menu_has(pointer: &smithay::input::pointer::PointerHandle<WorkspaceCore>) -> bool {
    pointer
        .with_grab(|_, g| g.is::<smithay::desktop::PopupPointerGrab<WorkspaceCore>>())
        .unwrap_or(false)
}

impl WorkspaceCore {
    /// Note where the keyboard is as a menu takes it. A nested menu, or a menu that
    /// replaces a live one, keeps the place the first menu of the chain took it from:
    /// the keyboard is on that first menu now.
    pub(crate) fn note_popup_opened(&mut self, root: Weak<WlSurface>, chain_live: bool) {
        let before = match self.popup_focus_return.take() {
            Some(opened) if chain_live => opened.before,
            _ => self
                .seat
                .get_keyboard()
                .and_then(|k| k.current_focus())
                .map(|s| s.downgrade()),
        };
        self.popup_focus_return = Some(Opened { before, root });
    }

    /// Does this press need to release the popup pointer grab before click-to-focus?
    /// Call before `pointer.button`, outside any grab callback.
    pub(crate) fn press_leaves_popup(
        &self,
        pointer: &smithay::input::pointer::PointerHandle<WorkspaceCore>,
    ) -> bool {
        if !menu_has(pointer) {
            return false;
        }
        // The app closed its menu and the pointer has not moved since. What is left
        // of the grab would keep the click from the window under the pointer.
        let Some(grab) = self.popup_grab.as_ref().filter(|g| !g.has_ended()) else {
            return true;
        };
        let bh = self.display_handle.backend_handle();
        let menu_client = grab.current_grab().and_then(|s| bh.get_client(s.id()).ok());
        let under_client = menu_client.as_ref().and_then(|_| {
            self.pointer_surface_under(pointer.current_location())
                .and_then(|(s, _)| bh.get_client(s.id()).ok())
        });
        press_leaves_menu(true, under_client, menu_client)
    }

    /// End the menu grab for a press outside it, so the press is handled as if no
    /// menu had been open. `popup_done` goes to the menu chain and the pointer focus
    /// moves to the surface under the pointer. The keyboard stays on the menu for
    /// the moment: the click handling decides where it goes, then
    /// [`Self::hand_back_after_press`] runs. A click path that returns early (a
    /// Super drag, a stack tab) sets the focus itself, and the record stays for
    /// [`Self::popup_closed`], which finds the keyboard moved and leaves it.
    pub(crate) fn end_popup_grab_for_press(
        &mut self,
        pointer: &smithay::input::pointer::PointerHandle<WorkspaceCore>,
        serial: Serial,
        time: u32,
    ) {
        // smithay's popup pointer grab drops its keyboard grab in `unset` and gives
        // the keyboard to the menu's root, the bar: an enter and a leave the bar
        // would see for nothing. Drop the keyboard grab first, so it skips that.
        let serials = self
            .popup_grab
            .as_ref()
            .map(|g| (g.serial(), g.previous_serial()));
        if let (Some((grab_serial, previous)), Some(keyboard)) = (serials, self.seat.get_keyboard())
        {
            if keyboard.has_grab(grab_serial) || previous.is_some_and(|s| keyboard.has_grab(s)) {
                keyboard.unset_grab(self);
            }
        }
        self.dismiss_popup_grab();
        pointer.unset_grab(self, serial, time);
        // The grab restores the focus from the last motion. Hit-test again
        // because a popup can map or move while the pointer is stationary.
        let location = pointer.current_location();
        let under = self.pointer_surface_under(location);
        pointer.motion(
            self,
            under,
            &smithay::input::pointer::MotionEvent {
                location,
                serial,
                time,
            },
        );
    }

    /// After the click handling for a press that closed a menu: if the click gave
    /// the keyboard to nothing new (a press on a gutter, or on another client's
    /// layer that takes no keyboard), it goes back to where it was before the menu
    /// opened. An empty desktop click that cleared the focus is a choice and stays.
    pub(crate) fn hand_back_after_press(&mut self, serial: Serial) {
        if let Some(opened) = self.popup_focus_return.take() {
            self.hand_back_from(opened, serial, false);
        }
    }

    /// The client destroyed a menu. Once the whole chain is gone the grab has ended
    /// (Escape, a menu item that closes the menu, a click on the menu's own button),
    /// and the keyboard goes back to where it was before the menu opened.
    pub(crate) fn popup_closed(&mut self) {
        self.popups.cleanup();
        if self.popup_grab.as_ref().is_some_and(|g| !g.has_ended()) {
            return;
        }
        self.popup_grab = None;
        // During a freeze the keyboard can't move: `end_input_freeze` asks again.
        if self.popup_focus_return.is_some() && !self.freeze_grab {
            self.hand_back_popup_focus(SERIAL_COUNTER.next_serial());
        }
    }

    /// Give the keyboard back after a menu grab ended. See [`hand_back`].
    pub(crate) fn hand_back_popup_focus(&mut self, serial: Serial) {
        if let Some(opened) = self.popup_focus_return.take() {
            self.hand_back_from(opened, serial, true);
        }
    }

    /// `none_is_menu`: does a keyboard focused on nothing count as left there by
    /// the menu? It does when the client closed the menu; after a click it is the
    /// click's choice.
    fn hand_back_from(&mut self, opened: Opened, serial: Serial, none_is_menu: bool) {
        let modal = self.modal.as_ref().is_some_and(|m| m.alive());
        if modal || self.freeze_grab {
            return;
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let current = keyboard.current_focus();
        let bh = self.display_handle.backend_handle();
        // Only the menu's root and the menu's own popups count, not every surface of
        // its client: another window of the same app may have been focused on purpose.
        let held_by_menu = match current.as_ref() {
            None => none_is_menu,
            Some(s) => {
                !s.alive()
                    || opened.root == *s
                    || (smithay::wayland::compositor::get_role(s)
                        == Some(smithay::wayland::shell::xdg::XDG_POPUP_ROLE)
                        && bh
                            .get_client(opened.root.id())
                            .ok()
                            .is_some_and(|rc| bh.get_client(s.id()).ok() == Some(rc)))
            }
        };
        if !held_by_menu {
            return;
        }
        let exclusive_layer = self.focused_layer.clone().filter(|l| l.alive());
        let (before, top_window, target_is_toplevel) = if exclusive_layer.is_some() {
            (Before::None, None, false)
        } else {
            let (before, before_is_toplevel) = match opened.before {
                None => (Before::None, false),
                Some(weak) => match weak.upgrade().ok() {
                    Some(s) if self.on_demand_layer.as_ref() == Some(&s) => {
                        (Before::Usable(s), false)
                    }
                    Some(s) if self.is_mapped_toplevel(&s) => (Before::Usable(s), true),
                    _ => (Before::Gone, false),
                },
            };
            if matches!(before, Before::Gone) {
                // From the top. It is nearly always the first one.
                let top = self
                    .space
                    .elements()
                    .rfind(|w| w.alive())
                    .and_then(|w| w.toplevel())
                    .map(|t| t.wl_surface().clone());
                let top_alive = top.as_ref().is_some_and(|s| s.alive());
                (before, top, top_alive)
            } else {
                (before, None, before_is_toplevel)
            }
        };
        let decision = hand_back(Closed {
            modal,
            frozen: self.freeze_grab,
            held_by_menu,
            exclusive_layer,
            before,
            top_window,
        });
        let HandBack::Focus(target) = decision else {
            return;
        };
        let target = target.map(|s| self.answering_surface(s));
        if target_is_toplevel {
            self.set_window_activation(target.as_ref());
        }
        // With the grab ended, smithay's popup keyboard grab (if it is still
        // installed) takes this focus and removes itself.
        keyboard.set_focus(self, target, serial);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn closed() -> Closed<&'static str> {
        Closed {
            modal: false,
            frozen: false,
            held_by_menu: true,
            exclusive_layer: None,
            before: Before::Usable("chat"),
            top_window: Some("top"),
        }
    }

    #[test]
    fn a_bar_menu_hands_the_keyboard_back_to_the_window_it_came_from() {
        assert_eq!(hand_back(closed()), HandBack::Focus(Some("chat")));
    }

    #[test]
    fn a_menu_opened_with_nothing_focused_leaves_nothing_focused() {
        // Not the bar: smithay would have left the bar holding the keyboard.
        let c = Closed {
            before: Before::None,
            ..closed()
        };
        assert_eq!(hand_back(c), HandBack::Focus(None));
    }

    #[test]
    fn a_window_that_went_away_meanwhile_falls_back_to_the_top_window() {
        let c = Closed {
            before: Before::Gone,
            ..closed()
        };
        assert_eq!(hand_back(c), HandBack::Focus(Some("top")));
        let c = Closed {
            before: Before::Gone,
            top_window: None,
            ..closed()
        };
        assert_eq!(hand_back(c), HandBack::Focus(None));
    }

    #[test]
    fn the_launcher_keeps_the_keyboard() {
        let c = Closed {
            exclusive_layer: Some("launcher"),
            ..closed()
        };
        assert_eq!(hand_back(c), HandBack::Focus(Some("launcher")));
    }

    #[test]
    fn a_modal_a_freeze_or_a_deliberate_focus_change_are_left_alone() {
        assert_eq!(
            hand_back(Closed {
                modal: true,
                ..closed()
            }),
            HandBack::Leave
        );
        assert_eq!(
            hand_back(Closed {
                frozen: true,
                ..closed()
            }),
            HandBack::Leave
        );
        assert_eq!(
            hand_back(Closed {
                held_by_menu: false,
                ..closed()
            }),
            HandBack::Leave
        );
    }

    #[test]
    fn a_press_on_another_client_or_on_nothing_ends_the_menu() {
        assert!(press_leaves_menu(true, Some(2), Some(1)));
        assert!(press_leaves_menu(true, None, Some(1)));
        assert!(press_leaves_menu::<u32>(true, Some(2), None));
    }

    #[test]
    fn a_press_on_the_menus_own_client_stays_with_the_client() {
        // The bar itself, or the menu: GTK decides what the press does.
        assert!(!press_leaves_menu(true, Some(1), Some(1)));
    }

    #[test]
    fn without_a_live_menu_grab_a_press_is_ordinary() {
        assert!(!press_leaves_menu(false, Some(2), Some(1)));
        assert!(!press_leaves_menu::<u32>(false, None, None));
    }

    mod wayland_tests {
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;
        use std::time::Duration;

        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::wayland_protocols::xdg::shell::client::{
            xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
        };
        use smithay::reexports::wayland_server::{Display, Resource};
        use smithay::wayland::compositor::with_states;
        use wayland_client::protocol::{
            wl_compositor, wl_keyboard, wl_registry, wl_seat, wl_surface,
        };
        use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};

        use crate::state::{ClientState, WorkspaceCore};
        use crate::CalloopData;

        #[derive(Default)]
        struct TestApp {
            compositor: Option<wl_compositor::WlCompositor>,
            seat: Option<wl_seat::WlSeat>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            keyboard: Option<wl_keyboard::WlKeyboard>,
            enters: Vec<u32>,
            leaves: Vec<u32>,
            popup_done: usize,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for TestApp {
            fn event(
                state: &mut Self,
                reg: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(4), qh, ()));
                        }
                        "wl_seat" => {
                            state.seat = Some(reg.bind(name, version.min(5), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(2), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }

        impl Dispatch<wl_seat::WlSeat, ()> for TestApp {
            fn event(
                state: &mut Self,
                seat: &wl_seat::WlSeat,
                event: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities {
                    capabilities: wayland_client::WEnum::Value(caps),
                } = event
                {
                    if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                        state.keyboard = Some(seat.get_keyboard(qh, ()));
                    }
                }
            }
        }

        impl Dispatch<wl_keyboard::WlKeyboard, ()> for TestApp {
            fn event(
                state: &mut Self,
                _: &wl_keyboard::WlKeyboard,
                event: wl_keyboard::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    wl_keyboard::Event::Enter { surface, .. } => {
                        state.enters.push(surface.id().protocol_id());
                    }
                    wl_keyboard::Event::Leave { surface, .. } => {
                        state.leaves.push(surface.id().protocol_id());
                    }
                    _ => {}
                }
            }
        }

        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for TestApp {
            fn event(
                _: &mut Self,
                wm: &xdg_wm_base::XdgWmBase,
                event: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm.pong(serial);
                }
            }
        }

        impl Dispatch<xdg_surface::XdgSurface, ()> for TestApp {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    surf.ack_configure(serial);
                }
            }
        }

        impl Dispatch<xdg_popup::XdgPopup, ()> for TestApp {
            fn event(
                state: &mut Self,
                _: &xdg_popup::XdgPopup,
                event: xdg_popup::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_popup::Event::PopupDone = event {
                    state.popup_done += 1;
                }
            }
        }

        wayland_client::delegate_noop!(TestApp: ignore wl_compositor::WlCompositor);
        wayland_client::delegate_noop!(TestApp: ignore wl_surface::WlSurface);
        wayland_client::delegate_noop!(TestApp: ignore xdg_positioner::XdgPositioner);
        wayland_client::delegate_noop!(TestApp: ignore xdg_toplevel::XdgToplevel);

        struct ClientConn {
            conn: Connection,
            queue: EventQueue<TestApp>,
            app: TestApp,
            server_client: smithay::reexports::wayland_server::Client,
        }

        impl ClientConn {
            fn connect(data: &mut CalloopData) -> Self {
                let (server_sock, client_sock) = UnixStream::pair().unwrap();
                let server_client = data
                    .display_handle
                    .insert_client(
                        server_sock,
                        Arc::new(ClientState {
                            layer_shell_allowed: true,
                            ..Default::default()
                        }),
                    )
                    .unwrap();
                let conn = Connection::from_socket(client_sock).unwrap();
                let queue = conn.new_event_queue::<TestApp>();
                let _reg = conn.display().get_registry(&queue.handle(), ());
                Self {
                    conn,
                    queue,
                    app: TestApp::default(),
                    server_client,
                }
            }

            fn drain(&mut self) {
                let _ = self.conn.flush();
                if let Some(guard) = self.conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = self.queue.dispatch_pending(&mut self.app);
                let _ = self.conn.flush();
            }

            fn server_surface(
                &self,
                data: &CalloopData,
                surf: &wl_surface::WlSurface,
            ) -> smithay::reexports::wayland_server::protocol::wl_surface::WlSurface {
                self.server_client
                    .object_from_protocol_id(&data.display_handle, surf.id().protocol_id())
                    .unwrap()
            }
        }

        fn pump(
            event_loop: &mut EventLoop<'static, CalloopData>,
            data: &mut CalloopData,
            clients: &mut [&mut ClientConn],
        ) {
            for _ in 0..4 {
                for c in clients.iter_mut() {
                    let _ = c.conn.flush();
                }
                event_loop.dispatch(Some(Duration::ZERO), data).unwrap();
                let _ = data.display_handle.flush_clients();
                for c in clients.iter_mut() {
                    c.drain();
                }
            }
        }

        #[test]
        fn saved_focus_record_does_not_keep_closed_window_surface_alive() {
            let mut event_loop: EventLoop<CalloopData> = EventLoop::try_new().unwrap();
            let display: Display<WorkspaceCore> = Display::new().unwrap();
            let display_handle = display.handle();
            let state = WorkspaceCore::new(&mut event_loop, display);
            let mut data = CalloopData {
                state,
                display_handle,
            };

            let mut app1 = ClientConn::connect(&mut data);
            let mut bar = ClientConn::connect(&mut data);
            pump(&mut event_loop, &mut data, &mut [&mut app1, &mut bar]);

            let app1_surf = app1
                .app
                .compositor
                .as_ref()
                .unwrap()
                .create_surface(&app1.queue.handle(), ());
            let bar_surf = bar
                .app
                .compositor
                .as_ref()
                .unwrap()
                .create_surface(&bar.queue.handle(), ());
            pump(&mut event_loop, &mut data, &mut [&mut app1, &mut bar]);

            let app1_server = app1.server_surface(&data, &app1_surf);
            let bar_server = bar.server_surface(&data, &bar_surf);

            // Attach a tracked Arc inside app1's SurfaceData so we can observe
            // whether the saved focus record keeps the surface user data alive
            // after the client destroys its wl_surface.
            let marker = Arc::new(());
            with_states(&app1_server, |states| {
                states.data_map.insert_if_missing(|| Arc::clone(&marker));
            });
            assert_eq!(Arc::strong_count(&marker), 2);

            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            let keyboard = data.state.seat.get_keyboard().unwrap();
            keyboard.set_focus(&mut data.state, Some(app1_server.clone()), serial);
            data.state.note_popup_opened(bar_server.downgrade(), false);

            // Move keyboard focus off app1 (as a popup taking the keyboard does)
            // and drop our local strong handle to app1_server.
            keyboard.set_focus(&mut data.state, Some(bar_server.clone()), serial);
            drop(app1_server);
            drop(bar_server);

            // The client destroys its window surface while popup_focus_return is
            // still populated.
            app1_surf.destroy();
            pump(&mut event_loop, &mut data, &mut [&mut app1, &mut bar]);

            let opened = data.state.popup_focus_return.as_ref().unwrap();
            assert!(
                opened.before.as_ref().unwrap().upgrade().is_err(),
                "weak focus record must fail to upgrade after the surface is destroyed"
            );
            assert_eq!(
                Arc::strong_count(&marker),
                1,
                "popup_focus_return must not keep a closed window's SurfaceData alive"
            );
        }

        fn create_toplevel(
            client: &ClientConn,
        ) -> (
            wl_surface::WlSurface,
            xdg_surface::XdgSurface,
            xdg_toplevel::XdgToplevel,
        ) {
            let qh = client.queue.handle();
            let surf = client
                .app
                .compositor
                .as_ref()
                .unwrap()
                .create_surface(&qh, ());
            let xdg_surf = client
                .app
                .wm_base
                .as_ref()
                .unwrap()
                .get_xdg_surface(&surf, &qh, ());
            let toplevel = xdg_surf.get_toplevel(&qh, ());
            surf.commit();
            (surf, xdg_surf, toplevel)
        }

        fn open_grabbed_popup(
            event_loop: &mut EventLoop<'static, CalloopData>,
            data: &mut CalloopData,
            bar: &mut ClientConn,
            bar_xdg: &xdg_surface::XdgSurface,
            others: &mut [&mut ClientConn],
        ) -> (
            wl_surface::WlSurface,
            xdg_surface::XdgSurface,
            xdg_popup::XdgPopup,
        ) {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            data.state.recent_inputs.record(
                serial.into(),
                bar.server_client.id(),
                std::time::Instant::now(),
            );
            let qh = bar.queue.handle();
            let wm = bar.app.wm_base.as_ref().unwrap();
            let pos = wm.create_positioner(&qh, ());
            pos.set_size(120, 80);
            pos.set_anchor_rect(0, 0, 40, 24);
            let surf = bar.app.compositor.as_ref().unwrap().create_surface(&qh, ());
            let xdg_surf = wm.get_xdg_surface(&surf, &qh, ());
            let popup = xdg_surf.get_popup(Some(bar_xdg), &pos, &qh, ());
            popup.grab(bar.app.seat.as_ref().unwrap(), serial.into());
            surf.commit();
            pos.destroy();

            let mut all: Vec<&mut ClientConn> = Vec::with_capacity(1 + others.len());
            all.push(bar);
            all.extend(others.iter_mut().map(|c| &mut **c));
            pump(event_loop, data, &mut all);
            (surf, xdg_surf, popup)
        }

        #[test]
        fn a_window_with_an_open_menu_is_still_the_focused_window() {
            let mut event_loop: EventLoop<CalloopData> = EventLoop::try_new().unwrap();
            let display: Display<WorkspaceCore> = Display::new().unwrap();
            let display_handle = display.handle();
            let state = WorkspaceCore::new(&mut event_loop, display);
            let mut data = CalloopData {
                state,
                display_handle,
            };
            let mut app = ClientConn::connect(&mut data);
            pump(&mut event_loop, &mut data, &mut [&mut app]);
            let (surf, xdg, _top) = create_toplevel(&app);
            pump(&mut event_loop, &mut data, &mut [&mut app]);
            let server = app.server_surface(&data, &surf);
            let keyboard = data.state.seat.get_keyboard().unwrap();
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            keyboard.set_focus(&mut data.state, Some(server.clone()), serial);
            let id = data.state.focused_window_id();
            assert!(id.is_some());

            let _menu = open_grabbed_popup(&mut event_loop, &mut data, &mut app, &xdg, &mut []);
            assert!(keyboard.current_focus().is_some_and(|f| f != server));
            assert_eq!(data.state.focused_window_id(), id);
        }

        #[test]
        fn a_menu_over_the_overview_gets_the_keys() {
            let mut event_loop: EventLoop<CalloopData> = EventLoop::try_new().unwrap();
            let display: Display<WorkspaceCore> = Display::new().unwrap();
            let display_handle = display.handle();
            let state = WorkspaceCore::new(&mut event_loop, display);
            let mut data = CalloopData {
                state,
                display_handle,
            };
            let mut app = ClientConn::connect(&mut data);
            pump(&mut event_loop, &mut data, &mut [&mut app]);
            let (_surf, xdg, _top) = create_toplevel(&app);
            pump(&mut event_loop, &mut data, &mut [&mut app]);

            data.state.overview.showing = true;
            assert!(crate::input::picker_active(&data.state));
            let (_menu, _menu_xdg, popup) =
                open_grabbed_popup(&mut event_loop, &mut data, &mut app, &xdg, &mut []);
            assert!(!crate::input::picker_active(&data.state));
            popup.destroy();
            pump(&mut event_loop, &mut data, &mut [&mut app]);
            assert!(crate::input::picker_active(&data.state));
        }

        #[test]
        fn click_dismiss_and_self_close_send_only_necessary_keyboard_enter_leave_events() {
            let mut event_loop: EventLoop<CalloopData> = EventLoop::try_new().unwrap();
            let display: Display<WorkspaceCore> = Display::new().unwrap();
            let display_handle = display.handle();
            let state = WorkspaceCore::new(&mut event_loop, display);
            let mut data = CalloopData {
                state,
                display_handle,
            };

            let mut bar = ClientConn::connect(&mut data);
            let mut app1 = ClientConn::connect(&mut data);
            let mut app2 = ClientConn::connect(&mut data);
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );

            let (bar_surf, bar_xdg, _bar_top) = create_toplevel(&bar);
            let (app1_surf, _app1_xdg, _app1_top) = create_toplevel(&app1);
            let (app2_surf, _app2_xdg, _app2_top) = create_toplevel(&app2);
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );

            let bar_server = bar.server_surface(&data, &bar_surf);
            let app1_server = app1.server_surface(&data, &app1_surf);
            let app2_server = app2.server_surface(&data, &app2_surf);

            // Unmap the bar's toplevel from Space so it behaves like a bar layer
            // surface (valid popup root, not a focusable workspace window).
            let bar_win = data
                .state
                .space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &bar_server))
                .cloned();
            if let Some(bar_win) = bar_win {
                data.state.space.unmap_elem(&bar_win);
            }

            let keyboard = data.state.seat.get_keyboard().unwrap();
            let pointer = data.state.seat.get_pointer().unwrap();
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            keyboard.set_focus(&mut data.state, Some(app1_server.clone()), serial);
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );

            let clear = |bar: &mut ClientConn, app1: &mut ClientConn, app2: &mut ClientConn| {
                bar.app.enters.clear();
                bar.app.leaves.clear();
                app1.app.enters.clear();
                app1.app.leaves.clear();
                app2.app.enters.clear();
                app2.app.leaves.clear();
            };

            let app1_id = app1_surf.id().protocol_id();
            let app2_id = app2_surf.id().protocol_id();

            // 1. Open bar menu while app1 has focus, then click app2 to dismiss.
            clear(&mut bar, &mut app1, &mut app2);
            let (p1_surf, p1_xdg, p1_popup) = open_grabbed_popup(
                &mut event_loop,
                &mut data,
                &mut bar,
                &bar_xdg,
                &mut [&mut app1, &mut app2],
            );
            let p1_id = p1_surf.id().protocol_id();
            assert_eq!(app1.app.leaves, vec![app1_id]);
            assert!(app1.app.enters.is_empty());
            assert_eq!(bar.app.enters, vec![p1_id]);
            assert!(bar.app.leaves.is_empty());
            assert!(app2.app.enters.is_empty() && app2.app.leaves.is_empty());

            clear(&mut bar, &mut app1, &mut app2);
            let click_serial = smithay::utils::SERIAL_COUNTER.next_serial();
            data.state
                .end_popup_grab_for_press(&pointer, click_serial, 100);
            keyboard.set_focus(&mut data.state, Some(app2_server.clone()), click_serial);
            data.state.hand_back_after_press(click_serial);
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );
            assert!(bar.app.popup_done >= 1);
            p1_popup.destroy();
            p1_xdg.destroy();
            p1_surf.destroy();
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );

            assert_eq!(
                bar.app.leaves,
                vec![p1_id],
                "click dismiss must leave the popup once"
            );
            assert!(
                bar.app.enters.is_empty(),
                "bar root must never receive a spurious keyboard enter"
            );
            assert_eq!(
                app2.app.enters,
                vec![app2_id],
                "clicked window must receive one keyboard enter"
            );
            assert!(app2.app.leaves.is_empty());
            assert!(app1.app.enters.is_empty() && app1.app.leaves.is_empty());

            // 2. Open bar menu while app2 has focus, then close it from the client (Escape / toggle).
            let (p2_surf, p2_xdg, p2_popup) = open_grabbed_popup(
                &mut event_loop,
                &mut data,
                &mut bar,
                &bar_xdg,
                &mut [&mut app1, &mut app2],
            );
            clear(&mut bar, &mut app1, &mut app2);
            p2_popup.destroy();
            p2_xdg.destroy();
            p2_surf.destroy();
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );
            // A click with the pointer where it was ends the leftover pointer grab,
            // and that must not hand focus back to bar root.
            assert!(data.state.popup_grab.is_none() && pointer.is_grabbed());
            assert!(data.state.press_leaves_popup(&pointer));
            let unset_serial = smithay::utils::SERIAL_COUNTER.next_serial();
            data.state
                .end_popup_grab_for_press(&pointer, unset_serial, 200);
            data.state.hand_back_after_press(unset_serial);
            assert!(!pointer.is_grabbed() && !data.state.press_leaves_popup(&pointer));
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );

            assert!(
                bar.app.enters.is_empty(),
                "self-close must not enter the bar root"
            );
            assert!(
                bar.app.leaves.len() <= 1,
                "self-close must send at most one leave"
            );
            assert_eq!(
                app2.app.enters,
                vec![app2_id],
                "previous window must receive one keyboard enter"
            );
            assert!(app2.app.leaves.is_empty());
            assert!(app1.app.enters.is_empty() && app1.app.leaves.is_empty());

            // 3. Open bar menu while app2 has focus, then press on a gutter (click takes no new focus).
            let (p3_surf, p3_xdg, p3_popup) = open_grabbed_popup(
                &mut event_loop,
                &mut data,
                &mut bar,
                &bar_xdg,
                &mut [&mut app1, &mut app2],
            );
            let p3_id = p3_surf.id().protocol_id();
            clear(&mut bar, &mut app1, &mut app2);
            let gutter_serial = smithay::utils::SERIAL_COUNTER.next_serial();
            data.state
                .end_popup_grab_for_press(&pointer, gutter_serial, 300);
            data.state.hand_back_after_press(gutter_serial);
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );
            p3_popup.destroy();
            p3_xdg.destroy();
            p3_surf.destroy();
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );

            assert_eq!(bar.app.leaves, vec![p3_id]);
            assert!(bar.app.enters.is_empty());
            assert_eq!(app2.app.enters, vec![app2_id]);
            assert!(app2.app.leaves.is_empty());

            // 4. Open bar menu while app2 has focus, then press empty desktop space (focus cleared).
            let (p4_surf, p4_xdg, p4_popup) = open_grabbed_popup(
                &mut event_loop,
                &mut data,
                &mut bar,
                &bar_xdg,
                &mut [&mut app1, &mut app2],
            );
            let p4_id = p4_surf.id().protocol_id();
            clear(&mut bar, &mut app1, &mut app2);
            let empty_serial = smithay::utils::SERIAL_COUNTER.next_serial();
            data.state
                .end_popup_grab_for_press(&pointer, empty_serial, 400);
            keyboard.set_focus(&mut data.state, None, empty_serial);
            data.state.hand_back_after_press(empty_serial);
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );
            p4_popup.destroy();
            p4_xdg.destroy();
            p4_surf.destroy();
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );

            assert_eq!(bar.app.leaves, vec![p4_id]);
            assert!(bar.app.enters.is_empty());
            assert!(app2.app.enters.is_empty() && app2.app.leaves.is_empty());
            assert!(app1.app.enters.is_empty() && app1.app.leaves.is_empty());

            // 5. Open bar menu while app2 has focus, close app2 while the menu is open,
            // then close the menu: focus falls back to the top remaining window (app1).
            keyboard.set_focus(
                &mut data.state,
                Some(app2_server.clone()),
                smithay::utils::SERIAL_COUNTER.next_serial(),
            );
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );
            let (p5_surf, p5_xdg, p5_popup) = open_grabbed_popup(
                &mut event_loop,
                &mut data,
                &mut bar,
                &bar_xdg,
                &mut [&mut app1, &mut app2],
            );
            clear(&mut bar, &mut app1, &mut app2);
            drop(app2_server);
            _app2_top.destroy();
            _app2_xdg.destroy();
            app2_surf.destroy();
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );
            p5_popup.destroy();
            p5_xdg.destroy();
            p5_surf.destroy();
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );

            assert!(bar.app.enters.is_empty());
            assert_eq!(app1.app.enters, vec![app1_id]);
            assert!(app1.app.leaves.is_empty());

            // 6. The screens freeze while a menu is open. The client closes it during
            // the freeze, and the thaw gives the keyboard back.
            let (p6_surf, p6_xdg, p6_popup) = open_grabbed_popup(
                &mut event_loop,
                &mut data,
                &mut bar,
                &bar_xdg,
                &mut [&mut app1, &mut app2],
            );
            data.state.start_input_freeze();
            p6_popup.destroy();
            p6_xdg.destroy();
            p6_surf.destroy();
            pump(
                &mut event_loop,
                &mut data,
                &mut [&mut bar, &mut app1, &mut app2],
            );
            assert_ne!(keyboard.current_focus().as_ref(), Some(&app1_server));
            data.state.end_input_freeze();
            assert_eq!(keyboard.current_focus().as_ref(), Some(&app1_server));
            assert!(data.state.popup_focus_return.is_none());
        }
    }
}
