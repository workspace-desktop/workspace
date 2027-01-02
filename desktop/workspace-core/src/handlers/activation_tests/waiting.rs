//! Programs that wait for a dialog: whoever chooses the window behind it gets the dialog.
use super::*;
use crate::bus::BusSignal;
use crate::dialogs::{Call, Press, Process};
use crate::layout::{window_state, LayoutKind};
use crate::state::with_test_layout;
use smithay::desktop::Window;
use smithay::utils::{Logical, Point, Rectangle};

pub(super) fn draw(desk: &mut Desk, p: &mut Peer, surface: &WlSurface) {
    let q = p.queue.handle();
    let mut pixels = std::fs::File::from(memfd_create(c"px", MemfdFlags::CLOEXEC).unwrap());
    pixels.write_all(&[0x80; 200 * 100 * 4]).unwrap();
    let shm = p.app.shm.as_ref().unwrap();
    let pool = shm.create_pool(pixels.as_fd(), 200 * 100 * 4, &q, ());
    let buffer = pool.create_buffer(0, 200, 100, 800, wl_shm::Format::Xrgb8888, &q, ());
    surface.attach(Some(&buffer), 0, 0);
    let opaque = p.app.compositor.as_ref().unwrap().create_region(&q, ());
    opaque.add(0, 0, 200, 100);
    surface.set_opaque_region(Some(&opaque));
    surface.commit();
    desk.pump(p);
}

/// A dialog of `parent`.
fn dialog(desk: &mut Desk, p: &mut Peer, parent: &XdgToplevel, modal: bool) -> Dialog {
    let q = p.queue.handle();
    let mut said = None;
    let surface = desk.quiet_window(p, |app, top| {
        top.set_parent(Some(parent));
        let dialog = app.dialogs.as_ref().unwrap().get_xdg_dialog(top, &q, ());
        if modal {
            dialog.set_modal();
        }
        said = Some(dialog);
    });
    let id = newest(desk);
    Dialog {
        id,
        top: p.app.toplevel.clone().unwrap(),
        said: said.unwrap(),
        surface,
    }
}

struct Dialog {
    id: u32,
    top: XdgToplevel,
    said: XdgDialogV1,
    surface: WlSurface,
}

fn every(desk: &Desk) -> Vec<Window> {
    let state = &desk.data.state;
    let stashed = state.workspaces.iter().flat_map(|ws| &ws.stashed);
    let hidden = stashed.map(|(w, _)| w);
    let hidden = hidden.chain(state.minimized.iter().map(|m| &m.window));
    state.space.elements().chain(hidden).cloned().collect()
}

fn id_of(window: &Window) -> u32 {
    window_state(window).unwrap().id as u32
}

fn newest(desk: &Desk) -> u32 {
    every(desk).iter().map(id_of).max().unwrap()
}

fn window(desk: &Desk, id: u32) -> Window {
    desk.data.state.window_by_id(id).unwrap().0
}

fn parent(desk: &Desk, id: u32) -> Option<u32> {
    let parent = window(desk, id).toplevel()?.parent()?;
    let is = |w: &Window| *w.toplevel().unwrap().wl_surface() == parent;
    every(desk).iter().find(|w| is(w)).map(id_of)
}

/// The open windows from the lowest to the one in front, as the next frame draws them.
fn stack(desk: &mut Desk) -> Vec<u32> {
    desk.data.state.keep_dialogs_in_front(None);
    desk.data.state.space.elements().map(id_of).collect()
}

fn flashes(desk: &mut Desk) -> Option<u32> {
    let window = desk.data.state.flash_ends()?;
    Some(id_of(&window))
}

fn put(desk: &mut Desk, id: u32, at: (i32, i32)) {
    let window = window(desk, id);
    desk.data.state.space.map_element(window, at, false);
}

fn point(desk: &mut Desk, to: (i32, i32)) {
    let state = &mut desk.data.state;
    let pointer = state.seat.get_pointer().unwrap();
    let to: Point<i32, Logical> = to.into();
    let event = smithay::input::pointer::MotionEvent {
        location: to.to_f64(),
        serial: smithay::utils::SERIAL_COUNTER.next_serial(),
        time: 0,
    };
    let under = state.pointer_surface_under(event.location);
    pointer.motion(state, under, &event);
}

/// The surface that hears of a click at `at`.
fn click(desk: &mut Desk, p: &mut Peer, at: (i32, i32)) -> Option<u32> {
    point(desk, at);
    Desk::button(&mut desk.data.state, true);
    let pointer = desk.data.state.seat.get_pointer().unwrap();
    let heard = pointer.current_focus();
    Desk::button(&mut desk.data.state, false);
    desk.pump(p);
    let is = |w: &&Window| Some(w.toplevel().unwrap().wl_surface()) == heard.as_ref();
    every(desk).iter().find(is).map(id_of)
}

fn key(desk: &mut Desk, code: u32, pressed: bool) {
    use crate::gamepad::backend::{Key, PadBackend, PadDevice, PadEvent};
    let event = PadEvent {
        device: PadDevice("keys".into()),
        usec: 0,
        what: Key { code, pressed },
    };
    let event = smithay::backend::input::InputEvent::Keyboard { event };
    desk.data.state.process_input_event::<PadBackend>(event);
}

fn alt_tab(desk: &mut Desk, times: usize) {
    const ALT: u32 = 56;
    const TAB: u32 = 15;
    key(desk, ALT, true);
    for _ in 0..times {
        key(desk, TAB, true);
        key(desk, TAB, false);
    }
    key(desk, ALT, false);
}

fn modes() -> [&'static str; 6] {
    ["chill", "floating", "mixed", "smeary", "tiled", "stack"]
}

/// A chat with a dialog that it waits for, and a window of another program in front of both.
struct Chat {
    desk: Desk,
    app: Peer,
    main: u32,
    main_surface: WlSurface,
    main_top: XdgToplevel,
    dialog: Dialog,
    other: u32,
    _other_app: Peer,
}

fn chat(mode: &str, modal: bool) -> Chat {
    let mut desk = Desk::new();
    let kind = LayoutKind::from_mode(mode).unwrap();
    desk.data.state.set_workspace_layout(0, kind);
    let mut app = desk.app();
    let (main_surface, main) = desk.window(&mut app);
    let main_top = app.app.toplevel.clone().unwrap();
    let dialog = dialog(&mut desk, &mut app, &main_top, modal);
    assert_eq!(desk.front(), Some(dialog.id), "{mode}: a new dialog");
    let mut other_app = desk.app();
    let (_, other) = desk.window(&mut other_app);
    Chat {
        desk,
        app,
        main,
        main_surface,
        main_top,
        dialog,
        other,
        _other_app: other_app,
    }
}

/// Discord waits for its file picker, which is behind another window. However the user goes to
/// Discord, the picker comes.
#[test]
fn every_way_to_the_window_leads_to_its_dialog() {
    for mode in modes() {
        for way in ["dock", "overview", "Alt+Tab", "activation", "restore"] {
            let case = format!("{mode}, {way}");
            let mut c = chat(mode, true);
            let desk = &mut c.desk;
            match way {
                "dock" => desk.data.state.focus_window_by_id(c.main),
                "overview" => {
                    desk.data.state.set_overview(true, true);
                    desk.data.state.focus_window_by_id(c.main);
                    assert!(!desk.data.state.overview_showing());
                }
                // The other window, the dialog, the chat.
                "Alt+Tab" => alt_tab(desk, 2),
                "activation" => {
                    desk.press(c.other, NOW);
                    let token = desk.token(&mut c._other_app);
                    desk.activate(&mut c.app, token, &c.main_surface);
                }
                _ => {
                    let main = window(desk, c.main);
                    assert!(desk.data.state.minimize_window(&main), "{case}");
                    desk.data.state.focus_window_by_id(c.other);
                    assert!(desk.data.state.restore_window_by_id(c.main), "{case}");
                }
            }
            desk.pump(&mut c.app);
            assert_eq!(desk.front(), Some(c.dialog.id), "{case}");
            assert_eq!(flashes(desk), Some(c.dialog.id), "{case}");
            assert!(desk.data.state.answers_for(c.main));
            assert_eq!(stack(desk).last(), Some(&c.dialog.id), "{case}");
        }
    }
}

/// The windows that look active.
fn active(desk: &Desk) -> Vec<u32> {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
    let mut found = every(desk);
    found.retain(|w| {
        let top = w.toplevel().unwrap();
        top.with_pending_state(|s| s.states.contains(State::Activated))
    });
    found.iter().map(id_of).collect()
}

/// The title bar still moves the window that waits, and the dialog keeps the keyboard.
#[test]
fn a_window_that_waits_is_still_dragged() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    put(desk, c.main, (100, 100));
    put(desk, c.dialog.id, (150, 150));
    desk.data.state.focus_window_by_id(c.other);
    point(desk, (110, 110));
    Desk::button(&mut desk.data.state, true);
    let main = window(desk, c.main);
    let state = &mut desk.data.state;
    let start = state.seat.get_pointer().unwrap().grab_start_data().unwrap();
    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    assert!(state.start_window_move(main.clone(), start, serial));
    for to in [(130, 150), (160, 180)] {
        point(desk, to);
        assert_eq!(active(desk), [c.dialog.id]);
    }
    Desk::button(&mut desk.data.state, false);
    desk.pump(&mut c.app);
    let at = desk.data.state.space.element_location(&main).unwrap();
    assert_eq!((at.x, at.y), (150, 170));
    assert_eq!(active(desk), [c.dialog.id]);
    assert_eq!(desk.front(), Some(c.dialog.id));
    assert_eq!(stack(desk), [c.other, c.main, c.dialog.id]);
}

/// The dialog is minimised or on another workspace. It comes when the user lets go: the drag
/// goes on until then, and the close button gets the press and the release.
#[test]
fn a_dialog_out_of_sight_waits_until_the_button_is_up() {
    for away in ["minimised", "workspace"] {
        for drags in [false, true] {
            let case = format!("{away}, drags {drags}");
            let mut c = chat("floating", true);
            let desk = &mut c.desk;
            put(desk, c.main, (100, 100));
            put(desk, c.other, (600, 600));
            let hidden = window(desk, c.dialog.id);
            let state = &mut desk.data.state;
            if away == "minimised" {
                assert!(state.minimize_window(&hidden));
            } else {
                state.move_window_by_id(c.dialog.id, 1);
            }
            state.focus_window_itself(c.other);
            point(desk, (110, 110));
            Desk::button(&mut desk.data.state, true);
            let main = window(desk, c.main);
            let state = &mut desk.data.state;
            let pointer = state.seat.get_pointer().unwrap();
            if drags {
                let start = pointer.grab_start_data().unwrap();
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                assert!(state.start_window_move(main.clone(), start, serial));
            }
            // Everything that waits for the event loop runs.
            desk.pump(&mut c.app);
            assert!(pointer.is_grabbed(), "{case}");
            let shown = |desk: &Desk| desk.data.state.space.elements().any(|w| *w == hidden);
            assert!(!shown(desk), "{case}");
            point(desk, (140, 150));
            desk.pump(&mut c.app);
            let heard = pointer.current_focus();
            let own = main.toplevel().unwrap().wl_surface();
            assert_eq!(heard.as_ref() == Some(own), !drags, "{case}");
            assert!(pointer.is_grabbed() && !shown(desk), "{case}");
            Desk::button(&mut desk.data.state, false);
            desk.pump(&mut c.app);
            assert!(shown(desk), "{case}");
            assert_eq!(desk.front(), Some(c.dialog.id), "{case}");
            assert_eq!(flashes(desk), Some(c.dialog.id), "{case}");
            let at = desk.data.state.space.element_location(&main).unwrap();
            let to = if drags { (130, 140) } else { (100, 100) };
            assert_eq!((at.x, at.y), to, "{case}");
        }
    }
}

/// They went to another window with the button still down. Nothing pulls them back.
#[test]
fn a_dialog_out_of_sight_stays_there_when_the_user_goes_on() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    put(desk, c.main, (100, 100));
    put(desk, c.other, (600, 600));
    let hidden = window(desk, c.dialog.id);
    assert!(desk.data.state.minimize_window(&hidden));
    point(desk, (110, 110));
    Desk::button(&mut desk.data.state, true);
    assert_eq!(desk.front(), Some(c.main));
    desk.data.state.focus_window_by_id(c.other);
    Desk::button(&mut desk.data.state, false);
    desk.pump(&mut c.app);
    assert_eq!(desk.front(), Some(c.other));
    assert_eq!(flashes(desk), None);
}

/// Snapped or maximised, the window that waits does not look like the one with the keyboard.
#[test]
fn a_window_that_waits_is_snapped_without_getting_active() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    desk.data.state.focus_window_by_id(c.main);
    let main = window(desk, c.main);
    let area = smithay::utils::Rectangle::new((0, 0).into(), (1600, 1000).into());
    let half = smithay::utils::Rectangle::new((0, 0).into(), (800, 1000).into());
    desk.data.state.snap_window(&main, half, area, None);
    assert_eq!(active(desk), [c.dialog.id]);
}

/// A window opened behind the overview, and the user chooses the one that waits. The new one
/// does not even get the keyboard for a moment, which would put it first in the switcher.
#[test]
fn a_new_window_does_not_take_the_keyboard_from_the_dialog() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    desk.data.state.set_overview(true, true);
    let mut app = desk.app();
    desk.quiet_window(&mut app, |_, _| {});
    assert!(desk.data.state.pending_map_focus.is_some());
    let new = newest(desk);
    let used = |desk: &Desk| {
        let mut used = desk.data.state.mru_windows.clone();
        used.retain(|id| ![c.main, c.dialog.id].contains(&(*id as u32)));
        used
    };
    let before = used(desk);
    desk.data.state.focus_window_by_id(c.main);
    desk.pump(&mut app);
    assert_eq!(desk.front(), Some(c.dialog.id));
    assert!(desk.data.state.pending_map_focus.is_none());
    assert_eq!(used(desk), before);
    assert_ne!(before.first(), Some(&new.into()));
}

/// The press reaches the window that was clicked, for its title bar and its close button.
#[test]
fn a_click_on_the_window_brings_the_dialog_and_still_arrives() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    for (id, at) in [
        (c.main, (100, 100)),
        (c.dialog.id, (150, 150)),
        (c.other, (160, 160)),
    ] {
        put(desk, id, at);
    }
    desk.data.state.focus_window_by_id(c.other);
    assert_eq!(flashes(desk), None);
    assert_eq!(click(desk, &mut c.app, (110, 110)), Some(c.main));
    assert_eq!(desk.front(), Some(c.dialog.id));
    assert_eq!(stack(desk), [c.other, c.main, c.dialog.id]);
    assert_eq!(flashes(desk), Some(c.dialog.id));
    assert_eq!(active(desk), [c.dialog.id]);
    // Again, with the dialog in front already.
    assert_eq!(click(desk, &mut c.app, (110, 110)), Some(c.main));
    assert_eq!(desk.front(), Some(c.dialog.id));
    // One that went away is brought back, after the press has arrived.
    let dialog = window(desk, c.dialog.id);
    assert!(desk.data.state.minimize_window(&dialog));
    assert_eq!(click(desk, &mut c.app, (110, 110)), Some(c.main));
    assert_eq!(desk.front(), Some(c.dialog.id));
    // The dialog itself works like any window.
    let at = desk.data.state.space.element_location(&dialog).unwrap();
    let inside = (at.x + 190, at.y + 90);
    assert_eq!(click(desk, &mut c.app, inside), Some(c.dialog.id));
}

/// The sound comes with the flash, once, and only after a click on the window that waits.
/// Whoever picks that window in the dock or drags it did not try the window itself.
#[test]
fn a_click_on_a_window_that_waits_asks_for_one_sound() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    for (id, at) in [
        (c.main, (100, 100)),
        (c.dialog.id, (150, 150)),
        (c.other, (600, 600)),
    ] {
        put(desk, id, at);
    }
    let (tx, rx) = crate::bus::signal_queue();
    desk.data.state.bus_signal_tx = Some(tx);
    let sounds = || {
        let waits = |s: &&BusSignal| matches!(s, BusSignal::DialogWaits);
        rx.take().iter().filter(waits).count()
    };
    let next_flash = |desk: &mut Desk| {
        desk.data.state.flash_ends();
        desk.data.state.flash_rested();
    };
    // Picked in the dock or the overview.
    desk.data.state.focus_window_by_id(c.main);
    assert!(desk.data.state.flash_running());
    assert_eq!(sounds(), 0);
    next_flash(desk);
    click(desk, &mut c.app, (110, 110));
    assert_eq!(sounds(), 1);
    // The flash is still on.
    click(desk, &mut c.app, (110, 110));
    assert_eq!(sounds(), 0);
    // The dialog itself, and a window of another program.
    next_flash(desk);
    click(desk, &mut c.app, (340, 240));
    click(desk, &mut c.app, (610, 610));
    assert_eq!(sounds(), 0);
    // The dialog is out of sight: it comes when the button is up, with the sound.
    let dialog = window(desk, c.dialog.id);
    assert!(desk.data.state.minimize_window(&dialog));
    next_flash(desk);
    click(desk, &mut c.app, (110, 110));
    assert_eq!(flashes(desk), Some(c.dialog.id));
    assert_eq!(sounds(), 1);
    // Super and a drag moves the window, which works.
    for minimised in [false, true] {
        if minimised {
            assert!(desk.data.state.minimize_window(&dialog));
        }
        desk.data.state.flash_rested();
        let main = window(desk, c.main);
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        desk.data.state.press_chooses(&main, serial, Press::Move);
        desk.data.state.dialog_after_press();
        desk.pump(&mut c.app);
        assert_eq!(sounds(), 0, "minimised: {minimised}");
        next_flash(desk);
    }
}

#[test]
fn a_dialog_that_nobody_waits_for_takes_nothing() {
    let mut c = chat("floating", false);
    let desk = &mut c.desk;
    desk.data.state.focus_window_by_id(c.main);
    assert_eq!(desk.front(), Some(c.main));
    assert_eq!(flashes(desk), None);
    // The program says that it waits, and then that it does not.
    c.dialog.said.set_modal();
    desk.pump(&mut c.app);
    desk.data.state.focus_window_by_id(c.other);
    desk.data.state.focus_window_by_id(c.main);
    assert_eq!(desk.front(), Some(c.dialog.id));
    c.dialog.said.unset_modal();
    desk.pump(&mut c.app);
    desk.data.state.focus_window_by_id(c.main);
    assert_eq!(desk.front(), Some(c.main));
    c.dialog.said.set_modal();
    c.dialog.said.destroy();
    desk.pump(&mut c.app);
    desk.data.state.focus_window_by_id(c.main);
    assert_eq!(desk.front(), Some(c.main));
}

/// A dialog of the dialog, and one that is newer than another.
#[test]
fn the_newest_dialog_at_the_end_answers() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    let second = dialog(desk, &mut c.app, &c.main_top, true);
    let last = dialog(desk, &mut c.app, &second.top, true);
    let aside = dialog(desk, &mut c.app, &last.top, false);
    for chosen in [c.main, second.id, last.id] {
        desk.data.state.focus_window_by_id(c.other);
        desk.data.state.focus_window_by_id(chosen);
        assert_eq!(desk.front(), Some(last.id));
    }
    desk.data.state.focus_window_by_id(c.main);
    let order = stack(desk);
    let place = |id| order.iter().position(|w| *w == id).unwrap();
    assert!(place(c.other) < place(c.main) && place(c.main) < place(second.id));
    assert!(place(second.id) < place(last.id));
    desk.data.state.focus_window_by_id(aside.id);
    assert_eq!(desk.front(), Some(aside.id));
    last.surface.destroy();
    desk.pump(&mut c.app);
    aside.surface.destroy();
    desk.pump(&mut c.app);
}

/// The chat went to another workspace without its dialog, and the dialog was minimised.
#[test]
fn a_dialog_comes_to_the_workspace_of_its_window() {
    for away in [false, true] {
        let mut c = chat("floating", true);
        let desk = &mut c.desk;
        let state = &mut desk.data.state;
        let (main, dialog) = (c.main, c.dialog.id);
        let (window, _) = state.window_by_id(dialog).unwrap();
        state.minimize_window(&window);
        if !away {
            state.restore_window_by_id(dialog);
        }
        state.move_window_by_id(main, 1);
        assert_eq!(state.active_workspace, 0);
        state.focus_window_by_id(main);
        assert_eq!(state.active_workspace, 1, "minimised {away}");
        assert_eq!(desk.front(), Some(dialog));
        assert_eq!(stack(desk), [main, dialog]);
    }
}

/// The user goes to another workspace before the dialog is there. It opens where its window is,
/// and they stay where they are.
#[test]
fn a_dialog_opens_on_the_workspace_of_its_window() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let (_, _) = desk.window(&mut app);
    let main_top = app.app.toplevel.clone().unwrap();
    desk.data.state.activate_workspace(1);
    let mut editor = desk.app();
    let (_, writing) = desk.window(&mut editor);
    let modal = dialog(&mut desk, &mut app, &main_top, true);
    assert_eq!(desk.front(), Some(writing));
    assert_eq!(desk.data.state.active_workspace, 1);
    assert_eq!(desk.data.state.window_by_id(modal.id).unwrap().1, 0);
    desk.data.state.activate_workspace(0);
    assert_eq!(desk.front(), Some(modal.id));
}

/// The tiles of the first workspace, and its tabs with the one in front.
type Tiles = (Vec<(u64, Rectangle<i32, Logical>)>, Vec<Vec<(u64, bool)>>);

fn tiles(desk: &mut Desk) -> Tiles {
    desk.data.state.activate_workspace(0);
    let layout = desk.data.state.workspaces[0].layout("DP-1").unwrap();
    let mut tiles = layout.tiles();
    tiles.sort_by_key(|(_, rect)| (rect.loc.x, rect.loc.y));
    let tabs = |bar: &crate::layout::TabBar| bar.tabs.iter().map(|t| (t.win, t.active)).collect();
    (tiles, layout.tab_bars().iter().map(tabs).collect())
}

/// Two windows of `app` in tabs next to a third one, in a split that the user has moved.
/// Returns the first window and its toplevel, which is the tab behind.
fn tabs(desk: &mut Desk, app: &mut Peer, mode: &str) -> (u32, XdgToplevel) {
    let kind = LayoutKind::from_mode(mode).unwrap();
    desk.data.state.set_workspace_layout(0, kind);
    let (_, main) = desk.window(app);
    let main_top = app.app.toplevel.clone().unwrap();
    desk.window(app);
    let (_, tab) = desk.window(app);
    let (_, all) = tiles(desk)
        .0
        .iter()
        .find(|t| t.0 == main as u64)
        .copied()
        .unwrap();
    let middle = all.loc + all.size.downscale(2).to_point();
    let dragged = window(desk, tab);
    let state = &mut desk.data.state;
    state.end_drag_tile(&dragged, middle.to_f64());
    let gutter = (0..1600).step_by(2).find_map(|x| {
        let at = Point::from((x as f64, 500.0));
        let action = state.with_layout_on("DP-1", |layout, space, area| {
            layout.pointer_action(space, area, at)
        });
        match action {
            crate::layout::PointerAction::ResizeGutter { gutter } => Some(gutter),
            _ => None,
        }
    });
    state.resize_active_gutter(&gutter.unwrap(), "DP-1", 0.2);
    state.flush_gutter_resize();
    desk.pump(app);
    let (sizes, tabs) = tiles(desk);
    let widths: std::collections::HashSet<i32> = sizes.iter().map(|t| t.1.size.w).collect();
    assert_eq!((widths.len(), tabs.len()), (2, 1), "{mode}: {sizes:?}");
    (main, main_top)
}

/// The user looks at another workspace when the dialog comes to its window, or any window goes
/// there. The tabs stay together and the split stays where they put it.
#[test]
fn a_window_that_comes_to_a_hidden_workspace_leaves_the_others_as_they_are() {
    for mode in ["mixed", "tiled"] {
        for way in ["opens", "is chosen", "is moved", "is new to tiles"] {
            let case = format!("{mode}, the window {way}");
            let mut desk = Desk::new();
            let mut app = desk.app();
            let (main, main_top) = tabs(&mut desk, &mut app, mode);
            let before = tiles(&mut desk);
            let state = &mut desk.data.state;
            let elsewhere = if way == "is new to tiles" {
                "floating"
            } else {
                mode
            };
            state.set_workspace_layout(1, LayoutKind::from_mode(elsewhere).unwrap());
            state.activate_workspace(1);
            let mut editor = desk.app();
            let (_, writing) = desk.window(&mut editor);
            let (came, close) = match way {
                "opens" | "is chosen" => {
                    let came = dialog(&mut desk, &mut app, &main_top, true);
                    assert_eq!(
                        desk.data.state.window_by_id(came.id).unwrap().1,
                        0,
                        "{case}"
                    );
                    if way == "is chosen" {
                        let state = &mut desk.data.state;
                        state.move_window_by_id(came.id, 1);
                        state.focus_window_by_id(main);
                        assert_eq!(state.active_workspace, 0, "{case}");
                        assert_eq!(desk.front(), Some(came.id), "{case}");
                    }
                    came.said.destroy();
                    (came.id, came.top)
                }
                _ => {
                    desk.data.state.move_window_by_id(writing, 0);
                    (writing, editor.app.toplevel.clone().unwrap())
                }
            };
            let with = tiles(&mut desk);
            let tiled = mode == "tiled" || way.contains("moved") || way.contains("new");
            let its = with.0.iter().filter(|t| t.0 == came as u64).count();
            assert_eq!(its, usize::from(tiled), "{case}");
            assert_eq!(
                desk.data.state.window_floats(&window(&desk, came)),
                !tiled,
                "{case}"
            );
            // The tab with the keyboard comes to the front.
            let who = |tiles: &Tiles| -> Vec<Vec<u64>> {
                tiles
                    .1
                    .iter()
                    .map(|bar| bar.iter().map(|t| t.0).collect())
                    .collect()
            };
            assert_eq!(who(&with), who(&before), "{case}");
            let rects =
                |tiles: &Tiles| -> Vec<_> { tiles.0.iter().map(|(_, rect)| *rect).collect() };
            if !tiled {
                assert_eq!(rects(&with), rects(&before), "{case}");
            }
            // The apps answer what came until now while the window is there.
            desk.pump(&mut app);
            desk.pump(&mut editor);
            close.destroy();
            desk.pump(&mut app);
            desk.pump(&mut editor);
            let after = tiles(&mut desk);
            assert_eq!(rects(&after), rects(&before), "{case}");
            assert_eq!(who(&after), who(&before), "{case}");
        }
    }
}

/// The desk with a second screen to the right.
fn two_screens() -> Desk {
    let mut desk = Desk::new();
    let id = crate::screenfit::desk::DP2_ID;
    let (size, scale) = ((1600, 1000), Scale::Integer(1));
    let state = &mut desk.data.state;
    plug(state, "DP-2", id, size, Transform::Normal, scale, (1600, 0));
    desk
}

/// The user is at the other screen. The dialog opens on the screen of its window, and a window that
/// comes from the side screen stays there. Neither changes the main screen, also when only that one
/// has workspaces, and the hidden one has no layout for the other.
#[test]
fn a_window_from_the_side_screen_leaves_the_main_screen_as_it_is() {
    let ways = [
        ("mixed", true),
        ("tiled", true),
        ("mixed", false),
        ("tiled", false),
    ];
    for (only, (mode, opens)) in ways.map(|way| [(true, way), (false, way)]).concat() {
        let config = serde_json::json!({ "workspacesOnlyOnPrimary": only });
        with_test_layout(config, || {
            let case = format!("{mode}, opens {opens}, workspaces only on the main screen {only}");
            let mut desk = two_screens();
            let mut app = desk.app();
            let (_, main_top) = tabs(&mut desk, &mut app, mode);
            let before = tiles(&mut desk);
            desk.data.state.activate_workspace(1);
            point(&mut desk, (2400, 500));
            let mut editor = desk.app();
            let (_, writing) = desk.window(&mut editor);
            let has = |desk: &Desk, at: usize| {
                let layout = desk.data.state.workspaces[at].layout("DP-2");
                layout.is_some()
            };
            assert!(has(&desk, 1) && has(&desk, 0) != only, "{case}");
            let came = if opens {
                let came = dialog(&mut desk, &mut app, &main_top, true).id;
                let at = desk.data.state.workspaces[0].stashed.iter();
                let mut at = at.filter(|(w, _)| id_of(w) == came).map(|(_, at)| at.x);
                assert!(at.next().is_some_and(|x| x < 1600), "{case}");
                assert_ne!(has(&desk, 0), only, "{case}");
                came
            } else {
                desk.data.state.move_window_by_id(writing, 0);
                writing
            };
            assert_eq!(desk.data.state.window_by_id(came).unwrap().1, 0, "{case}");
            let mut with = tiles(&mut desk);
            if opens && mode == "tiled" {
                assert_eq!(with.0.len(), before.0.len() + 1, "{case}");
                let dialog = window(&desk, came);
                assert!(desk.data.state.minimize_window(&dialog));
                with = tiles(&mut desk);
            }
            let rects = |tiles: &Tiles| tiles.0.iter().map(|t| t.1).collect::<Vec<_>>();
            assert_eq!(rects(&with), rects(&before), "{case}");
            assert_eq!(with.1.len(), before.1.len(), "{case}");
            if !opens {
                let window = window(&desk, writing);
                let on = desk.data.state.output_name_for_window(&window);
                assert_eq!(on, "DP-2", "{case}");
                let side = desk.data.state.workspaces[0].layout("DP-2").unwrap();
                assert!(side.tracks(writing.into()), "{case}");
            }
        });
    }
}

/// Only the main screen has workspaces. The user drags a tile to the side screen and switches
/// before they let go, so the layout of the hidden workspace still has it. When the window comes
/// back there it has one tile.
#[test]
fn a_window_that_comes_back_to_a_hidden_workspace_has_one_tile() {
    let config = serde_json::json!({ "workspacesOnlyOnPrimary": true });
    with_test_layout(config, || {
        for mode in ["tiled", "mixed", "smeary"] {
            let mut desk = two_screens();
            let kind = LayoutKind::from_mode(mode).unwrap();
            desk.data.state.set_workspace_layout(0, kind);
            let mut app = desk.app();
            let (_, stays) = desk.window(&mut app);
            let (_, goes) = desk.window(&mut app);
            let dragged = window(&desk, goes);
            let state = &mut desk.data.state;
            state.space.map_element(dragged.clone(), (2100, 300), false);
            state.activate_workspace(1);
            let left = state.workspaces[0].layout("DP-1").unwrap();
            assert!(left.tracks(goes.into()), "{mode}");
            assert_eq!(state.window_by_id(goes).unwrap().1, 1, "{mode}");
            state.space.map_element(dragged, (300, 300), false);
            state.move_window_by_id(goes, 0);
            let (tiles, _) = tiles(&mut desk);
            let mut has: Vec<u64> = tiles.iter().map(|t| t.0).collect();
            has.sort_unstable();
            assert_eq!(has, [u64::from(stays), u64::from(goes)], "{mode}");
        }
    });
}

/// The same for a strip that the user has scrolled, and for the layouts that go by where the
/// windows are.
#[test]
fn a_dialog_that_comes_to_a_hidden_workspace_moves_no_window() {
    for mode in ["smeary", "chill", "floating"] {
        let mut desk = Desk::new();
        let kind = LayoutKind::from_mode(mode).unwrap();
        desk.data.state.set_workspace_layout(0, kind);
        let mut app = desk.app();
        let windows = [(); 4].map(|_| desk.window(&mut app).1);
        let main_top = app.app.toplevel.clone().unwrap();
        let places = |desk: &Desk| {
            windows.map(|id| {
                let window = window(desk, id);
                desk.data.state.space.element_location(&window).unwrap()
            })
        };
        if mode == "smeary" {
            let there = places(&desk);
            let at = Point::from((800.0, 500.0));
            // To the start first, because it can still be on its way to the last window.
            desk.data.state.layout_scroll_at(at, -9000.0);
            assert!(desk.data.state.layout_scroll_at(at, 300.0));
            assert_ne!(places(&desk), there);
        }
        let before = places(&desk);
        desk.data.state.activate_workspace(1);
        let modal = dialog(&mut desk, &mut app, &main_top, true);
        assert_eq!(desk.data.state.window_by_id(modal.id).unwrap().1, 0);
        desk.data.state.activate_workspace(0);
        assert_eq!(places(&desk), before, "{mode}");
        assert_eq!(desk.front(), Some(modal.id), "{mode}");
    }
}

/// The user put the dialog in the same stack as its window, and it has the keyboard. A click on the
/// tab of the window leaves it in front, so it goes on painting.
#[test]
fn a_click_on_the_tab_of_the_window_leaves_the_dialog_in_front() {
    for mode in ["tiled", "mixed"] {
        let mut desk = Desk::new();
        let mut app = desk.app();
        let (main, main_top) = tabs(&mut desk, &mut app, mode);
        let modal = dialog(&mut desk, &mut app, &main_top, true);
        let dialog = window(&desk, modal.id);
        // In Mixed it floats at first. Tiled gives it a tile.
        if desk.data.state.window_floats(&dialog) {
            desk.data.state.toggle_focused_window_float();
        }
        let layout = desk.data.state.workspaces[0].layout("DP-1").unwrap();
        let middle = layout.tab_bars()[0].tabs[0].rect.loc + Point::from((200, 400));
        desk.data.state.end_drag_tile(&dialog, middle.to_f64());
        desk.pump(&mut app);
        desk.data.state.focus_window_by_id(modal.id);
        let bar = |desk: &Desk| {
            let layout = desk.data.state.workspaces[0].layout("DP-1").unwrap();
            let bars = layout.tab_bars().iter();
            let mut bars = bars.filter(|bar| bar.tabs.iter().any(|t| t.win == modal.id as u64));
            bars.next().expect(mode).tabs.clone()
        };
        let tab = bar(&desk).into_iter().find(|t| t.win == main as u64);
        let tab = tab.expect(mode).rect;
        assert_eq!(desk.front(), Some(modal.id), "{mode}");
        point(&mut desk, (tab.loc.x + 12, tab.loc.y + tab.size.h / 2));
        for pressed in [true, false] {
            Desk::button(&mut desk.data.state, pressed);
            desk.pump(&mut app);
            assert_eq!(desk.front(), Some(modal.id), "{mode}");
            let active = bar(&desk).into_iter().find(|t| t.active).unwrap();
            assert_eq!(active.win, modal.id as u64, "{mode}, pressed {pressed}");
            assert!(!crate::layout::is_covered(&dialog), "{mode}");
            assert!(crate::layout::is_covered(&window(&desk, main)), "{mode}");
        }
    }
}

/// A click on a tab whose window waits for a minimised dialog. The app never hears of the
/// button, and the dialog comes when it is up.
#[test]
fn a_click_on_a_tab_brings_the_dialog() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let (main, main_top) = tabs(&mut desk, &mut app, "mixed");
    let modal = dialog(&mut desk, &mut app, &main_top, true);
    let hidden = window(&desk, modal.id);
    assert!(desk.data.state.minimize_window(&hidden));
    let layout = desk.data.state.workspaces[0].layout("DP-1").unwrap();
    let tab = layout.tab_bars()[0].tabs.iter();
    let tab = tab.copied().find(|t| t.win == main as u64).unwrap().rect;
    let shown = |desk: &Desk| desk.data.state.space.elements().any(|w| *w == hidden);
    for clicks in 0..2 {
        point(&mut desk, (tab.loc.x + 12, tab.loc.y + tab.size.h / 2));
        Desk::button(&mut desk.data.state, true);
        desk.pump(&mut app);
        assert!(!shown(&desk), "{clicks}");
        Desk::button(&mut desk.data.state, false);
        desk.pump(&mut app);
        assert!(shown(&desk), "{clicks}");
        assert_eq!(desk.front(), Some(modal.id), "{clicks}");
        assert!(desk.data.state.minimize_window(&hidden));
    }
}

/// Both were minimised. The window fills the screen again behind its dialog.
#[test]
fn a_fullscreen_window_still_fills_the_screen_after_both_were_minimised() {
    let config = serde_json::json!({ "fullscreenToNewWorkspace": false });
    with_test_layout(config, || {
        for (mode, own) in modes().map(|mode| [(mode, true), (mode, false)]).concat() {
            let mut desk = Desk::new();
            let kind = LayoutKind::from_mode(mode).unwrap();
            desk.data.state.set_workspace_layout(0, kind);
            let mut app = desk.app();
            let (surface, main) = desk.window(&mut app);
            let main_top = app.app.toplevel.clone().unwrap();
            // The app does it, or the desktop does without telling the app.
            if own {
                main_top.set_fullscreen(None);
            } else {
                let window = self::window(&desk, main);
                desk.data.state.set_compositor_fullscreen(&window, true);
            }
            desk.pump(&mut app);
            draw(&mut desk, &mut app, &surface);
            let modal = dialog(&mut desk, &mut app, &main_top, true);
            let window = window(&desk, main);
            let fills = |desk: &Desk| {
                let toplevel = window.toplevel().unwrap();
                let size = toplevel.with_pending_state(|state| state.size);
                let at = desk.data.state.space.element_location(&window);
                (at, size) == (Some((0, 0).into()), Some((1600, 1000).into()))
            };
            assert!(fills(&desk), "{mode}, own {own}: before");
            for id in [modal.id, main] {
                let window = self::window(&desk, id);
                assert!(
                    desk.data.state.minimize_window(&window),
                    "{mode}, own {own}"
                );
            }
            desk.data.state.focus_window_by_id(main);
            assert_eq!(desk.front(), Some(modal.id), "{mode}, own {own}");
            assert!(fills(&desk), "{mode}, own {own}: after");
        }
    });
}

/// The keyboard needs a new window, because the one that had it went to another workspace, or a
/// menu or the lock screen is gone. The one on top waits for a dialog.
#[test]
fn a_window_that_waits_does_not_inherit_the_keyboard() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    desk.quiet_window(&mut c.app, |_, _| {});
    let closes = window(desk, newest(desk));
    let gone = closes.toplevel().unwrap().wl_surface().downgrade();
    drop(closes);
    c.app.app.toplevel.take().unwrap().destroy();
    desk.pump(&mut c.app);
    let main = window(desk, c.main);
    let own = main.toplevel().unwrap().wl_surface().clone();
    let state = &mut desk.data.state;
    state.space.raise_element(&main, false);
    let top = state.top_window_surface().unwrap();
    assert_eq!(state.answering_surface(own.clone()), top);
    let dialog = window(desk, c.dialog.id);
    assert_eq!(dialog.toplevel().unwrap().wl_surface(), &top);
    let state = &mut desk.data.state;
    let keyboard = state.seat.get_keyboard().unwrap();
    for before in [Some(own.downgrade()), None] {
        keyboard.set_focus(state, None, 0.into());
        // The window that had it before the menu, or one that has closed since.
        let before = before.or_else(|| Some(gone.clone()));
        let root = own.downgrade();
        state.popup_focus_return = Some(crate::popupfocus::Opened { before, root });
        state.hand_back_popup_focus(1.into());
        assert_eq!(keyboard.current_focus().as_ref(), Some(&top));
    }
    state.focus_window_by_id(c.other);
    let other = window(desk, c.other);
    let state = &mut desk.data.state;
    state.space.raise_element(&main, false);
    state.space.raise_element(&other, false);
    state.move_window_by_id(c.other, 1);
    assert_eq!(desk.front(), Some(c.dialog.id));
    assert_eq!(active(desk), [c.dialog.id]);
}

/// A dialog opens while the launcher has the keyboard, and goes on having it.
#[test]
fn a_dialog_waits_for_the_launcher() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let (surface, main) = desk.window(&mut app);
    let main_top = app.app.toplevel.clone().unwrap();
    let layer = window(&desk, main).toplevel().unwrap().wl_surface().clone();
    desk.data.state.focused_layer = Some(layer.clone());
    desk.data.state.focus_before_layer = Some(layer);
    let modal = dialog(&mut desk, &mut app, &main_top, true);
    assert_eq!(desk.front(), Some(main));
    // Not the one that opened meanwhile, but the window from before.
    desk.data.state.pending_map_focus = None;
    desk.data.state.refresh_layer_keyboard_focus();
    desk.pump(&mut app);
    assert_eq!(desk.front(), Some(modal.id));
    surface.destroy();
}

/// The window fills the screen, in the workspace or in one of its own. The dialog is in front.
#[test]
fn a_dialog_opens_in_front_of_a_fullscreen_window() {
    for own in [false, true] {
        let config = serde_json::json!({ "fullscreenToNewWorkspace": own });
        with_test_layout(config, || {
            for mode in modes() {
                let case = format!("{mode}, own workspace {own}");
                let mut desk = Desk::new();
                let kind = LayoutKind::from_mode(mode).unwrap();
                desk.data.state.set_workspace_layout(0, kind);
                let mut app = desk.app();
                let (_, main) = desk.window(&mut app);
                let main_top = app.app.toplevel.clone().unwrap();
                main_top.set_fullscreen(None);
                desk.pump(&mut app);
                let modal = dialog(&mut desk, &mut app, &main_top, true);
                assert_eq!(desk.front(), Some(modal.id), "{case}");
                for _ in 0..2 {
                    assert_eq!(stack(&mut desk).last(), Some(&modal.id), "{case}");
                    desk.data.state.focus_window_by_id(main);
                    desk.pump(&mut app);
                    assert_eq!(desk.front(), Some(modal.id), "{case}");
                }
            }
        });
    }
}

/// The app makes the window fullscreen while the dialog is open, which gives it a workspace of
/// its own.
#[test]
fn a_dialog_follows_a_window_that_got_its_own_workspace() {
    let config = serde_json::json!({ "fullscreenToNewWorkspace": true });
    with_test_layout(config, || {
        let mut c = chat("floating", true);
        c.main_top.set_fullscreen(None);
        c.desk.pump(&mut c.app);
        c.desk.data.state.focus_window_by_id(c.main);
        assert_eq!(c.desk.front(), Some(c.dialog.id));
        assert_eq!(stack(&mut c.desk), [c.main, c.dialog.id]);
    });
}

/// The window goes, and with it whatever its dialogs knew of it.
#[test]
fn dialogs_let_go_of_a_window_that_closes() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    let inner = dialog(desk, &mut c.app, &c.dialog.top, true);
    assert_eq!(parent(desk, inner.id), Some(c.dialog.id));
    desk.data.state.focus_window_by_id(c.main);
    let toplevel = window(desk, c.dialog.id).toplevel().unwrap().clone();
    toplevel.send_close();
    // The app closes the one in the middle: its dialog belongs to the chat now.
    c.dialog.said.destroy();
    c.dialog.top.destroy();
    desk.pump(&mut c.app);
    assert_eq!(parent(desk, inner.id), Some(c.main));
    desk.data.state.focus_window_by_id(c.other);
    desk.data.state.focus_window_by_id(c.main);
    assert_eq!(desk.front(), Some(inner.id));
    c.main_top.destroy();
    desk.pump(&mut c.app);
    let left = window(desk, inner.id);
    assert_eq!(left.toplevel().unwrap().parent(), None);
    desk.data.state.focus_window_by_id(c.other);
    desk.data.state.focus_window_by_id(inner.id);
    assert_eq!(desk.front(), Some(inner.id));
    // The app goes with everything it has.
    let app = c.app;
    drop(app);
    let mut other = c._other_app;
    desk.pump(&mut other);
    assert_eq!(flashes(desk), None);
    desk.data.state.focus_window_by_id(c.other);
    assert_eq!(desk.front(), Some(c.other));
}

/// Smithay ends an app that sets parents in a circle. The walk ends in one all the same.
#[test]
fn a_circle_of_dialogs_is_harmless() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    let main = window(desk, c.main);
    let dialog = window(desk, c.dialog.id);
    let own = dialog.toplevel().unwrap().wl_surface().clone();
    crate::dialogs::force_parent(&main, Some(own));
    for id in [c.main, c.dialog.id, c.other] {
        desk.data.state.focus_window_by_id(id);
        desk.data.state.keep_dialogs_in_front(None);
        assert!(desk.front().is_some());
    }
    crate::dialogs::force_parent(&main, None);
    c.main_top.set_parent(Some(&c.dialog.top));
    c.app.conn.flush().unwrap();
    for _ in 0..6 {
        let events = &mut desk.events;
        events.dispatch(Duration::ZERO, &mut desk.data).unwrap();
        let _ = desk.data.display_handle.flush_clients();
    }
    assert!(desk.data.state.window_by_id(c.main).is_none());
    desk.data.state.focus_window_by_id(c.other);
    assert_eq!(desk.front(), Some(c.other));
}

/// A program changes its mind all the time and opens dialogs on dialogs. It gets no flash and
/// no focus for it, and a click stays quick.
#[test]
fn a_program_that_says_it_all_the_time_gets_nothing() {
    let mut c = chat("floating", true);
    let desk = &mut c.desk;
    desk.data.state.focus_window_by_id(c.other);
    desk.data.state.dirty_all = false;
    for _ in 0..2000 {
        c.dialog.said.unset_modal();
        c.dialog.said.set_modal();
    }
    desk.pump(&mut c.app);
    assert_eq!(desk.front(), Some(c.other));
    assert_eq!(flashes(desk), None);
    assert!(!desk.data.state.dirty_all, "no frame for it");
    let mut top = c.dialog.top.clone();
    let mut last = c.dialog.id;
    for _ in 0..crate::layout::RESTACK_CAP + 6 {
        let next = dialog(desk, &mut c.app, &top, true);
        (top, last) = (next.top, next.id);
    }
    desk.data.state.focus_window_by_id(c.other);
    let start = Instant::now();
    desk.data.state.focus_window_by_id(c.main);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(desk.front(), Some(last));
}

/// The outline never comes more than three times in a second.
#[test]
fn a_flash_does_not_start_over_with_each_click() {
    let mut c = chat("floating", true);
    let state = &mut c.desk.data.state;
    state.focus_window_by_id(c.main);
    assert!(state.flash_running());
    assert!(state.flash_ends().is_some());
    for _ in 0..20 {
        state.focus_window_by_id(c.other);
        state.focus_window_by_id(c.main);
        assert!(!state.flash_running());
    }
}

fn of(scope: &str) -> ClientState {
    ClientState {
        flatpak_scope: Some(scope.into()),
        ..Default::default()
    }
}

fn call(scope: &str, modal: bool) -> Call {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CALLS: AtomicU64 = AtomicU64::new(1);
    Call {
        id: CALLS.fetch_add(1, Ordering::Relaxed),
        dialog: Process::of(std::process::id()).unwrap(),
        title: None,
        modal,
        // Its bus proxy, which has no window.
        asker: Process::of(std::os::unix::process::parent_id()),
        scope: Some(scope.into()),
    }
}

/// The program of a portal opens a window called `title`. Returns its id.
fn titled(desk: &mut Desk, portal: &mut Peer, title: &str) -> u32 {
    desk.quiet_window(portal, |_, top| top.set_title(title.into()));
    newest(desk)
}

/// Discord on X11, or with a desktop that does not let it name its window: the portal gets no
/// parent. It still knows which process asked.
#[test]
fn a_portal_window_without_a_parent_finds_the_program_that_asked() {
    for mode in modes() {
        let mut desk = Desk::new();
        let kind = LayoutKind::from_mode(mode).unwrap();
        desk.data.state.set_workspace_layout(0, kind);
        let mut chat = desk.connect(of("chat.scope"));
        let (_, first) = desk.window(&mut chat);
        let (_, second) = desk.window(&mut chat);
        let mut editor = desk.app();
        let (_, writing) = desk.window(&mut editor);
        for (chosen, front) in [(first, first), (second, writing)] {
            let mut picker = desk.app();
            // The window that had the keyboard when it asked, else the one used last.
            desk.data.state.focus_window_by_id(chosen);
            desk.data.state.focus_window_by_id(front);
            desk.data.state.dialog_called(call("chat.scope", true));
            desk.data.state.focus_window_by_id(writing);
            let (_, dialog) = desk.window(&mut picker);
            assert_eq!(parent(&desk, dialog), Some(chosen), "{mode}");
            if mode == "mixed" {
                assert!(desk.data.state.window_floats(&window(&desk, dialog)));
            }
            desk.data.state.focus_window_by_id(writing);
            desk.data.state.focus_window_by_id(chosen);
            assert_eq!(desk.front(), Some(dialog), "{mode}");
            drop(picker);
            desk.pump(&mut chat);
        }
    }
}

/// Nothing is tied to a window of another program, and one call is good for one window.
#[test]
fn a_portal_window_is_never_tied_to_another_program() {
    let mut desk = Desk::new();
    let mut editor = desk.connect(of("editor.scope"));
    let (_, writing) = desk.window(&mut editor);
    let mut picker = desk.app();
    // The program that asked has no window.
    desk.data.state.dialog_called(call("chat.scope", true));
    let (_, dialog) = desk.window(&mut picker);
    assert_eq!(parent(&desk, dialog), None);
    desk.data.state.focus_window_by_id(writing);
    assert_eq!(desk.front(), Some(writing));
    // Nobody knows which program asked.
    let nobody = Call {
        asker: None,
        scope: None,
        ..call("", true)
    };
    desk.data.state.dialog_called(nobody);
    let (_, dialog) = desk.window(&mut picker);
    assert_eq!(parent(&desk, dialog), None);
    // One that does not wait.
    let mut chat = desk.connect(of("chat.scope"));
    let (_, main) = desk.window(&mut chat);
    desk.data.state.dialog_called(call("chat.scope", false));
    let (_, dialog) = desk.window(&mut picker);
    assert_eq!(parent(&desk, dialog), Some(main));
    desk.data.state.focus_window_by_id(main);
    assert_eq!(desk.front(), Some(main));
    // No call is left for the next window.
    let (_, dialog) = desk.window(&mut picker);
    assert_eq!(parent(&desk, dialog), None);
    // A call of long ago, and many of them.
    desk.data.state.dialog_called(call("chat.scope", true));
    desk.data.state.age_dialog_calls(Duration::from_secs(31));
    let (_, dialog) = desk.window(&mut picker);
    assert_eq!(parent(&desk, dialog), None);
    for _ in 0..100 {
        desk.data.state.dialog_called(call("chat.scope", true));
    }
    assert!(desk.data.state.dialog_calls() <= 16);
}

/// The portal knows the window by its name. The call only adds that the program waits.
#[test]
fn a_portal_window_keeps_the_parent_it_names() {
    let mut desk = Desk::new();
    let mut chat = desk.connect(of("chat.scope"));
    let (named, first) = desk.window(&mut chat);
    let q = chat.queue.handle();
    let exporter = chat.app.exporter.clone().unwrap();
    exporter.export_toplevel(&named, &q, ());
    desk.pump(&mut chat);
    let handle = chat.app.token.take().unwrap();
    let (_, second) = desk.window(&mut chat);
    let mut editor = desk.connect(of("editor.scope"));
    desk.window(&mut editor);
    desk.data.state.focus_window_by_id(second);
    // A call of the editor waits too. The window is not for that.
    desk.data.state.dialog_called(call("editor.scope", false));
    desk.data.state.dialog_called(call("chat.scope", true));
    let mut picker = desk.app();
    let q = picker.queue.handle();
    let compositor = picker.app.compositor.clone().unwrap();
    let surface = compositor.create_surface(&q, ());
    let shell = picker.app.shell.clone().unwrap();
    let toplevel = shell.get_xdg_surface(&surface, &q, ()).get_toplevel(&q, ());
    let importer = picker.app.importer.clone().unwrap();
    importer
        .import_toplevel(handle, &q, ())
        .set_parent_of(&surface);
    surface.commit();
    desk.pump(&mut picker);
    draw(&mut desk, &mut picker, &surface);
    let dialog = desk.front().unwrap();
    assert_eq!(parent(&desk, dialog), Some(first));
    desk.data.state.focus_window_by_id(first);
    assert_eq!(desk.front(), Some(dialog));
    assert_eq!(desk.data.state.dialog_calls(), 1);
    toplevel.destroy();
}

/// What the bus says: the windows that are a dialog of another program. Nothing here asks for
/// it to be made again, so a change that nobody publishes shows.
fn listed(desk: &mut Desk, peer: &mut Peer) -> Vec<u32> {
    // A second change within 100 ms waits for the end of them.
    let since = Instant::now();
    while since.elapsed() < Duration::from_millis(150) {
        desk.pump(peer);
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut all = desk.data.state.shared.windows_snapshot();
    all.retain(|w| w.states.iter().any(|s| s == "dialog"));
    all.into_iter().map(|w| w.id).collect()
}

/// The taskbar leaves out a dialog of another program. The list of windows says which one that
/// is while its window can be seen. The dialog itself draws nothing after its first picture.
#[test]
fn the_list_of_windows_names_a_dialog_of_another_program() {
    let mut desk = Desk::new();
    let mut chat = desk.connect(of("chat.scope"));
    let (surface, talking) = desk.window(&mut chat);
    let main = chat.app.toplevel.clone().unwrap();
    let own = dialog(&mut desk, &mut chat, &main, true);
    let mut portal = desk.app();
    let shown = desk.quiet_window(&mut portal, |_, _| {});
    let picker = newest(&desk);
    assert_eq!(listed(&mut desk, &mut portal), [0; 0]);

    let q = chat.queue.handle();
    let exporter = chat.app.exporter.clone().unwrap();
    let name = |desk: &mut Desk, chat: &mut Peer, portal: &mut Peer| {
        let exported = exporter.export_toplevel(&surface, &q, ());
        desk.pump(chat);
        let handle = chat.app.token.take().unwrap();
        let q = portal.queue.handle();
        let importer = portal.app.importer.clone().unwrap();
        importer
            .import_toplevel(handle, &q, ())
            .set_parent_of(&shown);
        assert_eq!(listed(desk, portal), [picker]);
        exported
    };
    // The program names its window late, and takes that back.
    let exported = name(&mut desk, &mut chat, &mut portal);
    assert_eq!(parent(&desk, own.id), Some(talking), "its own dialog");
    exported.destroy();
    assert_eq!(listed(&mut desk, &mut chat), [0; 0]);

    // The window goes out of sight and stays the parent.
    name(&mut desk, &mut chat, &mut portal);
    surface.attach(None, 0, 0);
    surface.commit();
    assert_eq!(listed(&mut desk, &mut chat), [0; 0]);
    assert_eq!(parent(&desk, picker), Some(talking));
}

/// It closes, or its program ends.
#[test]
fn a_dialog_is_listed_like_any_window_once_its_own_is_gone() {
    let mut desk = Desk::new();
    let mut chat = desk.connect(of("chat.scope"));
    desk.window(&mut chat);
    desk.data.state.dialog_called(call("chat.scope", true));
    let mut portal = desk.app();
    let picker = titled(&mut desk, &mut portal, "Open");
    assert_eq!(listed(&mut desk, &mut portal), [picker]);
    drop(chat);
    assert_eq!(listed(&mut desk, &mut portal), [0; 0]);
}

/// One process opens the windows of several calls. Which one is whose shows in the title, and
/// where it does not, the window belongs to nobody.
#[test]
fn a_portal_window_that_could_be_for_two_programs_is_tied_to_none() {
    for titles in [None, Some(["Send a file", "Open"]), Some(["Open", "Open"])] {
        for turned in [false, true] {
            let mut desk = Desk::new();
            let mut chat = desk.connect(of("chat.scope"));
            let (_, talking) = desk.window(&mut chat);
            let mut editor = desk.connect(of("editor.scope"));
            let (_, writing) = desk.window(&mut editor);
            let title = |at: usize| titles.map(|t| t[at].to_string());
            for (at, scope) in ["chat.scope", "editor.scope"].into_iter().enumerate() {
                let title = title(at);
                let call = call(scope, true);
                desk.data.state.dialog_called(Call { title, ..call });
            }
            let mut portal = desk.app();
            let mut order = [(0, talking), (1, writing)];
            if turned {
                order.reverse();
            }
            for (at, whose) in order {
                let name = title(at).unwrap_or_default();
                let window = titled(&mut desk, &mut portal, &name);
                let clear = titles.is_some_and(|t| t[0] != t[1]);
                let found = parent(&desk, window);
                assert_eq!(found, clear.then_some(whose), "{titles:?}, {turned}");
            }
            assert_eq!(desk.data.state.dialog_calls(), 0);
        }
    }
    // Two calls of one program say the same.
    let mut desk = Desk::new();
    let mut chat = desk.connect(of("chat.scope"));
    let (_, talking) = desk.window(&mut chat);
    let mut portal = desk.app();
    for _ in 0..2 {
        desk.data.state.dialog_called(call("chat.scope", true));
    }
    for _ in 0..2 {
        let window = titled(&mut desk, &mut portal, "Open");
        assert_eq!(parent(&desk, window), Some(talking));
    }
}

/// The user cancels before the portal of GTK has opened anything. Its next window is for
/// another program, or has another title than the call.
#[test]
fn a_call_that_is_over_ties_nothing() {
    let mut desk = Desk::new();
    let mut chat = desk.connect(of("chat.scope"));
    let (_, talking) = desk.window(&mut chat);
    let mut portal = desk.app();
    let over = call("chat.scope", true);
    desk.data.state.dialog_called(over.clone());
    desk.data.state.dialog_gone(over.id);
    let window = titled(&mut desk, &mut portal, "Print");
    assert_eq!(parent(&desk, window), None);
    let title = Some("Send a file".to_string());
    let call = call("chat.scope", true);
    desk.data.state.dialog_called(Call { title, ..call });
    let window = titled(&mut desk, &mut portal, "Print");
    assert_eq!(parent(&desk, window), None);
    let window = titled(&mut desk, &mut portal, "Send a file");
    assert_eq!(parent(&desk, window), Some(talking));
    // Another process, or one that had this number before.
    let other = Process::of(std::os::unix::process::parent_id()).unwrap();
    let call = self::call("chat.scope", true);
    let dialog = other;
    desk.data.state.dialog_called(Call { dialog, ..call });
    let window = titled(&mut desk, &mut portal, "Send a file");
    assert_eq!(parent(&desk, window), None);
}

/// The option of the call decides whether the program waits, also for a window of another
/// process than the one that asked.
#[test]
fn the_call_says_whether_the_program_waits() {
    for asker in ["chat.scope", "helper.scope"] {
        for modal in [Some(true), Some(false), None] {
            let mut desk = Desk::new();
            let mut chat = desk.connect(of("chat.scope"));
            let (named, main) = desk.window(&mut chat);
            let q = chat.queue.handle();
            let exporter = chat.app.exporter.clone().unwrap();
            exporter.export_toplevel(&named, &q, ());
            desk.pump(&mut chat);
            let handle = chat.app.token.take().unwrap();
            let mut portal = desk.app();
            let surface = desk.quiet_window(&mut portal, |_, _| {});
            // Before its first picture in real life, which `quiet_window` leaves no room for.
            let window = window(&desk, newest(&desk));
            let q = portal.queue.handle();
            let importer = portal.app.importer.clone().unwrap();
            importer
                .import_toplevel(handle, &q, ())
                .set_parent_of(&surface);
            desk.pump(&mut portal);
            if let Some(modal) = modal {
                desk.data.state.dialog_called(call(asker, modal));
            }
            desk.data.state.tie_dialog(&window);
            assert_eq!(parent(&desk, id_of(&window)), Some(main));
            desk.data.state.focus_window_by_id(main);
            let waits = desk.front() == Some(id_of(&window));
            assert_eq!(waits, modal == Some(true), "{asker}, {modal:?}");
        }
    }
}

/// The X11 windows of a program are found by their class. That can take longer than the
/// dialog, as for Discord on X11.
#[test]
fn an_x11_program_gets_its_dialog_in_either_order() {
    for mode in modes() {
        for late in [false, true] {
            let case = format!("{mode}, late {late}");
            let mut desk = Desk::new();
            let kind = LayoutKind::from_mode(mode).unwrap();
            desk.data.state.set_workspace_layout(0, kind);
            // One client for all X11 programs, and a Wayland program with the same name.
            let mut x11 = desk.connect(ClientState {
                x11_bridge: true,
                ..Default::default()
            });
            desk.quiet_window(&mut x11, |_, top| top.set_app_id("discord".into()));
            let chat = newest(&desk);
            desk.quiet_window(&mut x11, |_, top| top.set_app_id("steam".into()));
            let mut other = desk.app();
            desk.quiet_window(&mut other, |_, top| top.set_app_id("discord".into()));
            let front = newest(&desk);
            desk.data.state.focus_window_by_id(front);
            let names = std::collections::HashSet::from(["discord".to_string()]);
            let asked = call("discord.scope", true);
            desk.data.state.await_dialog(asked.clone(), true);
            // Another call has other names.
            desk.data.state.dialog_classes(0, names.clone());
            let mut portal = desk.app();
            if !late {
                desk.data.state.dialog_classes(asked.id, names.clone());
            }
            let window = titled(&mut desk, &mut portal, "Upload");
            if late {
                assert_eq!(parent(&desk, window), None, "{case}");
                // The next window is not for that call.
                let next = titled(&mut desk, &mut portal, "Upload");
                desk.data.state.dialog_classes(asked.id, names.clone());
                assert_eq!(parent(&desk, next), None, "{case}");
            }
            assert_eq!(parent(&desk, window), Some(chat), "{case}");
            assert_eq!(desk.data.state.dialog_calls(), 0, "{case}");
            if mode == "mixed" {
                assert_eq!(listed(&mut desk, &mut portal), [window], "{case}");
                let window = self::window(&desk, window);
                assert!(desk.data.state.window_floats(&window), "{case}");
            }
            desk.data.state.focus_window_by_id(front);
            desk.data.state.focus_window_by_id(chat);
            assert_eq!(desk.front(), Some(window), "{case}");
        }
    }
}

/// The window that asked closes, and another X11 program opens one with the same class before
/// the dialog is there.
#[test]
fn an_x11_window_that_came_later_did_not_ask() {
    let names = std::collections::HashSet::from(["electron".to_string()]);
    for late in [false, true] {
        let mut desk = Desk::new();
        let mut x11 = desk.connect(ClientState {
            x11_bridge: true,
            ..Default::default()
        });
        desk.quiet_window(&mut x11, |_, top| top.set_app_id("electron".into()));
        let renamed = x11.app.toplevel.clone().unwrap();
        desk.quiet_window(&mut x11, |_, top| top.set_app_id("electron".into()));
        let closes = x11.app.toplevel.clone().unwrap();
        let mut asked = call("chat.scope", true);
        // The windows of a test are all of one process.
        asked.title = Some("Upload".into());
        desk.data.state.await_dialog(asked.clone(), true);
        if !late {
            desk.data.state.dialog_classes(asked.id, names.clone());
        }
        closes.destroy();
        renamed.set_app_id("steam".into());
        desk.quiet_window(&mut x11, |_, top| top.set_app_id("electron".into()));
        let mut portal = desk.app();
        let window = titled(&mut desk, &mut portal, "Upload");
        if late {
            desk.data.state.dialog_classes(asked.id, names.clone());
        }
        assert_eq!(parent(&desk, window), None, "late {late}");
        assert_eq!(desk.data.state.dialog_calls(), 0, "late {late}");
    }
}

/// Two programs without a window ask, and one of the dialogs opens. When the second one opens,
/// one of the programs has a window, but it can still be the dialog of the other.
#[test]
fn a_dialog_of_nobody_does_not_use_up_the_call_of_another() {
    let mut desk = Desk::new();
    let mut portal = desk.app();
    for scope in ["chat.scope", "editor.scope"] {
        desk.data.state.dialog_called(call(scope, true));
    }
    let window = titled(&mut desk, &mut portal, "Open");
    assert_eq!(parent(&desk, window), None);
    assert_eq!(desk.data.state.dialog_calls(), 2);
    let mut editor = desk.connect(of("editor.scope"));
    desk.window(&mut editor);
    let window = titled(&mut desk, &mut portal, "Open");
    assert_eq!(parent(&desk, window), None);
    // A call that is alone has its dialog.
    desk.data.state.dialog_called(call("chat.scope", true));
    titled(&mut desk, &mut portal, "Open");
    assert_eq!(desk.data.state.dialog_calls(), 0);
}

/// The answer about the X11 windows comes when the dialog has closed, or its call is over.
#[test]
fn a_late_answer_for_a_dialog_that_closed_is_harmless() {
    let names = std::collections::HashSet::from(["discord".to_string()]);
    for closes in [true, false] {
        let mut desk = Desk::new();
        let mut x11 = desk.connect(ClientState {
            x11_bridge: true,
            ..Default::default()
        });
        desk.quiet_window(&mut x11, |_, top| top.set_app_id("discord".into()));
        let asked = call("discord.scope", true);
        desk.data.state.await_dialog(asked.clone(), true);
        let mut portal = desk.app();
        let window = titled(&mut desk, &mut portal, "Upload");
        if closes {
            drop(portal);
            desk.pump(&mut x11);
        } else {
            desk.data.state.dialog_gone(asked.id);
        }
        desk.data.state.dialog_classes(asked.id, names.clone());
        assert_eq!(desk.data.state.dialog_calls(), 0);
        if !closes {
            assert_eq!(parent(&desk, window), None);
        }
    }
}

/// A window that shows nothing yet is not the one that waits.
#[test]
fn a_dialog_is_not_tied_to_a_window_without_a_picture() {
    let mut desk = Desk::new();
    let mut chat = desk.connect(of("chat.scope"));
    let (_, main) = desk.window(&mut chat);
    let q = chat.queue.handle();
    let surface = chat.app.compositor.clone().unwrap().create_surface(&q, ());
    let shell = chat.app.shell.clone().unwrap();
    let _empty = shell.get_xdg_surface(&surface, &q, ()).get_toplevel(&q, ());
    surface.commit();
    desk.pump(&mut chat);
    assert_eq!(every(&desk).len(), 2);
    let mut editor = desk.app();
    desk.window(&mut editor);
    desk.data.state.mru_windows.clear();
    desk.data.state.dialog_called(call("chat.scope", true));
    let mut portal = desk.app();
    let window = titled(&mut desk, &mut portal, "Open");
    assert_eq!(parent(&desk, window), Some(main));
}

/// The session is locked and unlocked for real. The dialog has the keyboard after that, whether
/// it was open before or opened meanwhile, for a program that names its window or not.
#[test]
fn a_dialog_has_the_keyboard_after_the_lock_screen() {
    for before in [true, false] {
        for named in [true, false] {
            let case = format!("before {before}, named {named}");
            let mut desk = Desk::new();
            let mut app = desk.connect(of("chat.scope"));
            let (_, main) = desk.window(&mut app);
            let main_top = app.app.toplevel.clone().unwrap();
            let mut portal = desk.app();
            let mut open = |desk: &mut Desk, app: &mut Peer| {
                if named {
                    return dialog(desk, app, &main_top, true).id;
                }
                // On the way that the portal takes.
                let called = crate::bus::DbusCmd::DialogCalled(call("chat.scope", true));
                desk.data
                    .state
                    .dbus_cmd_tx
                    .as_ref()
                    .unwrap()
                    .send(called)
                    .unwrap();
                desk.pump(app);
                titled(desk, &mut portal, "Open")
            };
            let mut id = before.then(|| open(&mut desk, &mut app));
            desk.data.state.cover_session();
            let mut locker = desk.locker();
            let q = locker.queue.handle();
            let lock = locker.app.locker.as_ref().unwrap().lock(&q, ());
            desk.pump(&mut locker);
            desk.data.state.lock.nested_frame();
            desk.data.state.update_lock();
            desk.pump(&mut locker);
            assert!(locker.app.locked && desk.data.state.locked(), "{case}");
            let id = *id.get_or_insert_with(|| open(&mut desk, &mut app));
            // Nothing gets the keyboard behind the lock screen.
            desk.data.state.focus_window_by_id(main);
            assert_eq!(desk.front(), None, "{case}");
            lock.unlock_and_destroy();
            desk.pump(&mut locker);
            desk.pump(&mut app);
            assert!(!desk.data.state.locked(), "{case}");
            assert_eq!(parent(&desk, id), Some(main), "{case}");
            assert_eq!(desk.front(), Some(id), "{case}");
            desk.data.state.focus_window_by_id(main);
            assert_eq!(desk.front(), Some(id), "{case}");
        }
    }
}
