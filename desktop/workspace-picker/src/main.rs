//! The window in which a person chooses files for an app.
//!
//! `workspace-portal` starts it for every call, writes the call to its input as one line of
//! JSON, and reads the answer as one line from its output. A line before that says that the
//! window is there. Nothing keeps running between two calls. If the portal closes the input, the call is over and so is the window.

mod ask;
mod folders;
mod list;
mod look;
mod picker;
mod stars;
mod thumbs;
mod window;

use eframe::egui::ViewportBuilder;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::io::{BufRead, Read, Write};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry::WlRegistry, wl_surface::WlSurface};
use wayland_client::{delegate_noop, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1;
use wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1;
use wayland_protocols::xdg::foreign::zv2::client::zxdg_imported_v2::ZxdgImportedV2;
use wayland_protocols::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2;
use wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel;
use winit::platform::wayland::WindowExtWayland;

/// More than any call that `workspace-portal` lets through.
const CALL: u64 = 8 << 20;
/// The line for `workspace-portal` once the window is on the screen.
const SHOWN: &str = r#"{"shown":true}"#;

fn main() -> std::process::ExitCode {
    let mut line = String::new();
    let mut input = std::io::BufReader::new(std::io::stdin().take(CALL));
    let ask = input
        .read_line(&mut line)
        .ok()
        .and_then(|_| ask::Ask::read(&line));
    let Some(ask) = ask else {
        eprintln!("workspace-picker: no call to answer. workspace-portal starts this program.");
        return 2.into();
    };
    drop(line);
    std::thread::spawn(|| {
        let mut rest = [0; 64];
        while std::io::stdin().read(&mut rest).is_ok_and(|n| n > 0) {}
        std::process::exit(0);
    });
    // SAFETY: before any other thread could read the settings: the one above does not.
    unsafe { libc::setlocale(libc::LC_TIME, c"".as_ptr()) };
    spare_memory();

    let look = look::Look::new(&ask.look);
    // The graphics take most of the time until the window is there. The rest comes meanwhile.
    let family = look.family.clone();
    let font = std::thread::spawn(move || look::family(&family).or_else(look::any));
    let memory = folders::Memory::load();
    let (size, title) = (memory.size, window::title(ask.what, &ask.title).to_owned());
    let files = std::thread::spawn(move || (picker::Known::read(&ask, memory), ask));
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_app_id("org.workspacedesktop.Picker")
            .with_title(title)
            .with_inner_size(size)
            .with_min_inner_size([560.0, 400.0])
            // It takes a scale of 125% for 200%, and the screen for half as big. Workspace
            // tells the window how much room there is.
            .with_clamp_size_to_monitor_size(false)
            .with_decorations(false)
            .with_transparent(true),
        ..Default::default()
    };
    let ran = eframe::run_native(
        "org.workspacedesktop.Picker",
        options,
        Box::new(move |cc| {
            let (known, ask) = files.join().map_err(|_| "no files")?;
            tie(cc, &ask);
            look.apply(&cc.egui_ctx);
            cc.egui_ctx
                .options_mut(|options| options.zoom_with_keyboard = false);
            let font = font.join().ok().flatten().ok_or("no font")?;
            let fonts = look::Fonts::new(&cc.egui_ctx, font);
            Ok(Box::new(picker::Picker::new(
                &cc.egui_ctx,
                ask,
                known,
                look,
                fonts,
            )))
        }),
    );
    if let Err(e) = ran {
        eprintln!("workspace-picker: no window: {e}");
    }
    // Without a window, the portal then asks the picker of GTK.
    3.into()
}

/// Write a line for the portal. If it is gone, so is the reason for this window.
fn tell(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// Answer and leave. Closing the window and its graphics in order would only take time.
fn end(picker: &mut picker::Picker, answer: Option<String>) -> ! {
    tell(answer.as_deref().unwrap_or("{}"));
    let _ = picker.memory.save();
    picker.wait_for_stars(std::time::Duration::from_millis(300));
    std::process::exit(0);
}

/// Give back what the threads no longer use.
fn spare_memory() {
    #[cfg(target_env = "gnu")]
    // SAFETY: numbers for the allocator, set before there are many threads.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 256 * 1024);
    }
}

struct Nothing;

impl Dispatch<WlRegistry, GlobalListContents> for Nothing {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Nothing: ignore ZxdgImporterV2);
delegate_noop!(Nothing: ignore ZxdgImportedV2);
delegate_noop!(Nothing: ignore XdgWmDialogV1);
delegate_noop!(Nothing: ignore XdgDialogV1);

/// Tie the window to that of the app, so that it opens over it and stays in front. winit has no
/// way to do this. How to reach the window behind winit is from Filespace
/// (https://github.com/workspace-desktop/filespace, Apache-2.0).
///
/// `ask.parent` is what the app gave the portal. Without a parent, or one that this desktop does
/// not know, the desktop looks for the window itself. `ask.modal` tells it that the app waits.
fn tie(cc: &eframe::CreationContext<'_>, ask: &ask::Ask) -> Option<()> {
    let handle = ask
        .parent
        .strip_prefix("wayland:")
        .filter(|handle| !handle.is_empty() && handle.len() <= 200);
    if handle.is_none() && !ask.modal {
        return None;
    }
    let RawDisplayHandle::Wayland(display) = cc.display_handle().ok()?.as_raw() else {
        return None;
    };
    let RawWindowHandle::Wayland(window) = cc.window_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: this is the display that winit has opened. It stays open longer than this function
    // runs, and nothing here outlives that.
    let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
    let connection = Connection::from_backend(backend);
    // SAFETY: this is the surface of the window that winit has just made on that display.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), window.surface.as_ptr().cast()) }
        .ok()?;
    let surface = WlSurface::from_id(&connection, id).ok()?;
    let (globals, queue) = registry_queue_init::<Nothing>(&connection).ok()?;
    let queue = queue.handle();
    let importer = globals.bind::<ZxdgImporterV2, _, _>(&queue, 1..=1, ());
    if let Some((importer, handle)) = importer.ok().zip(handle) {
        let app = importer.import_toplevel(handle.to_owned(), &queue, ());
        app.set_parent_of(&surface);
    }
    let dialogs = globals.bind::<XdgWmDialogV1, _, _>(&queue, 1..=1, ());
    let toplevel = cc.winit_window().and_then(|window| window.xdg_toplevel());
    if let Some((dialogs, toplevel)) = dialogs.ok().zip(toplevel).filter(|_| ask.modal) {
        // SAFETY: the toplevel of the same window, on the same display.
        let id = unsafe { ObjectId::from_ptr(XdgToplevel::interface(), toplevel.as_ptr().cast()) };
        let toplevel = XdgToplevel::from_id(&connection, id.ok()?).ok()?;
        dialogs.get_xdg_dialog(&toplevel, &queue, ()).set_modal();
    }
    connection.flush().ok()
}
