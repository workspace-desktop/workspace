//! An input method (zwp_input_method_v2) for tests. Lines on stdin:
//! `preedit TEXT BEGIN END`, `commit TEXT`, `delete BEFORE AFTER`.
//! It prints what it hears about the text field, and shows a yellow box as its candidate window.

use std::sync::mpsc;
use std::time::Duration;
use try_shell::sctk::compositor::{CompositorHandler, CompositorState};
use try_shell::sctk::output::{OutputHandler, OutputState};
use try_shell::sctk::registry::{ProvidesRegistryState, RegistryState};
use try_shell::sctk::shm::{Shm, ShmHandler, slot::SlotPool};
use try_shell::sctk::{self, delegate_compositor, delegate_output, delegate_registry, delegate_shm};
use try_shell::wayland_client::globals::registry_queue_init;
use try_shell::wayland_client::protocol::{wl_output, wl_seat::WlSeat, wl_shm, wl_surface::WlSurface};
use try_shell::wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::{self, ZwpInputPopupSurfaceV2},
};

struct State {
    registry: RegistryState,
    outputs: OutputState,
    shm: Shm,
    done: u32,
    active: bool,
}

impl Dispatch<ZwpInputMethodV2, ()> for State {
    fn event(state: &mut Self, _: &ZwpInputMethodV2, event: zwp_input_method_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwp_input_method_v2::Event;
        match event {
            Event::Activate => {
                state.active = true;
                println!("activate");
            }
            Event::Deactivate => {
                state.active = false;
                println!("deactivate");
            }
            Event::SurroundingText { text, cursor, anchor } => println!("surrounding {text:?} {cursor} {anchor}"),
            Event::ContentType { hint, purpose } => println!("content-type {hint:?} {purpose:?}"),
            Event::Done => state.done += 1,
            Event::Unavailable => println!("unavailable"),
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputPopupSurfaceV2, ()> for State {
    fn event(_: &mut Self, _: &ZwpInputPopupSurfaceV2, event: zwp_input_popup_surface_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwp_input_popup_surface_v2::Event::TextInputRectangle { x, y, width, height } = event {
            println!("rectangle {x} {y} {width} {height}");
        }
    }
}

delegate_noop!(State: ignore ZwpInputMethodManagerV2);
delegate_noop!(State: ignore WlSeat);

fn main() {
    let conn = Connection::connect_to_env().unwrap();
    let (globals, mut queue) = registry_queue_init::<State>(&conn).unwrap();
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).unwrap();
    let shm = Shm::bind(&globals, &qh).unwrap();
    let seat: WlSeat = globals.bind(&qh, 1..=8, ()).unwrap();
    let manager: ZwpInputMethodManagerV2 = globals.bind(&qh, 1..=1, ()).unwrap();
    let mut state = State {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        shm,
        done: 0,
        active: false,
    };
    let method = manager.get_input_method(&seat, &qh, ());
    let surface = compositor.create_surface(&qh);
    let _popup = method.get_input_popup_surface(&surface, &qh, ());
    let mut pool = SlotPool::new(120 * 40 * 4, &state.shm).unwrap();

    let (send, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                return;
            }
        }
    });
    let mut shown = false;
    loop {
        queue.roundtrip(&mut state).unwrap();
        if state.active && !shown {
            let (buffer, bytes) = pool.create_buffer(120, 40, 480, wl_shm::Format::Argb8888).unwrap();
            for p in bytes.chunks_exact_mut(4) {
                p.copy_from_slice(&[0, 220, 255, 255]);
            }
            buffer.attach_to(&surface).unwrap();
            surface.damage_buffer(0, 0, 120, 40);
            surface.commit();
        }
        shown = state.active;
        while let Ok(line) = lines.try_recv() {
            let words: Vec<&str> = line.split(' ').collect();
            let number = |i: usize| words.get(i).and_then(|w| w.parse::<i32>().ok()).unwrap_or(0);
            match words[0] {
                "preedit" => method.set_preedit_string(words.get(1).unwrap_or(&"").to_string(), number(2), number(3)),
                "commit" => method.commit_string(words.get(1).unwrap_or(&"").to_string()),
                "delete" => method.delete_surrounding_text(number(1) as u32, number(2) as u32),
                _ => continue,
            }
            method.commit(state.done);
            println!("sent {line}");
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

impl CompositorHandler for State {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: &wl_output::WlOutput) {}
}
impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}
impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}
impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    sctk::registry_handlers![OutputState];
}
delegate_compositor!(State);
delegate_output!(State);
delegate_shm!(State);
delegate_registry!(State);
