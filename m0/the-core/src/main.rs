//! the-core binary entry point. All logic lives in the library crate
//! (`the_core`); this is a thin shell so the modules can also be reached from the
//! isolation probe (`src/bin/bus-probe.rs`) and integration tests (`tests/`).
//!
//! Run nested inside an existing Wayland/X11 session:
//! ```text
//! cargo run -- --winit
//! ```

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // An icon helper decodes one icon and exits. Checked before anything else:
    // no logging, no environment, no compositor (`the_core::iconhelper`).
    if the_core::iconhelper::is_helper_invocation() {
        std::process::exit(the_core::iconhelper::helper_main());
    }
    if let Ok(env_filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
        tracing_subscriber::fmt().with_env_filter(env_filter).init();
    } else {
        tracing_subscriber::fmt().init();
    }

    match the_core::run() {
        Err(e) => {
            eprintln!("the-core: {e}");
            std::process::exit(2);
        }
        // A client asked the shell to exit — leave with the shutdown code so the supervisor
        // ends the session instead of respawning the compositor.
        Ok(true) => std::process::exit(the_core::SHUTDOWN_EXIT_CODE),
        Ok(false) => Ok(()),
    }
}
