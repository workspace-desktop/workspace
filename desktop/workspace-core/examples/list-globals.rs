//! Connect to `$WAYLAND_DISPLAY` and print the registry globals. Diagnostic for
//! confirming what the Core advertises (e.g. `zwlr_layer_shell_v1`).
//!
//! ```text
//! WAYLAND_DISPLAY=wayland-1 cargo run --example list-globals
//! ```

use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle};

struct App;

impl Dispatch<WlRegistry, ()> for App {
    fn event(
        _state: &mut Self,
        _registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            println!("{name:>3}  {interface}  v{version}");
        }
    }
}

fn main() {
    let conn = Connection::connect_to_env().expect("connect to WAYLAND_DISPLAY");
    let display = conn.display();
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = display.get_registry(&qh, ());
    queue.roundtrip(&mut App).expect("registry roundtrip");
}
