//! Starts the window. `workspace-settings [page [row]]`, as `run-settings.sh` of the old one.

use std::process::ExitCode;
use workspace_kit::egui::vec2;
use workspace_settings_app::app::Settings;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (page, row) = (args.next(), args.next());
    let shown = workspace_kit::run(
        "org.workspacedesktop.SettingsPreview",
        "Settings",
        vec2(1040.0, 700.0),
        move |ctx| match Settings::new(ctx, page.as_deref(), row.as_deref()) {
            Ok(app) => app,
            Err(error) => {
                eprintln!("workspace-settings: {error}");
                std::process::exit(1);
            }
        },
    );
    match shown {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("workspace-settings: {error}");
            ExitCode::FAILURE
        }
    }
}
