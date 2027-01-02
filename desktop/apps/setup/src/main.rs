//! The first setup of Workspace, shown at the first login. `--dry-run` shows it and
//! writes nothing, `--force` shows it again, and `--non-interactive` applies the answers
//! from its options without a window.

mod ui;

use std::fs::{File, TryLockError};
use std::process::ExitCode;

use workspace_setup::answers::{Choice, Pair, Touched};
use workspace_setup::files::{self, Dirs};
use workspace_setup::session::Desk;

const HELP: &str = "\
The first setup of Workspace.

  --force            show it again, also with a config of your own
  --dry-run          show it and change nothing
  --welcome a|b      which first page to show, while one is being chosen
  --non-interactive  apply the options below without a window
      --preset NAME       a layout from config/presets
      --theme light|dark
      --accent '#rrggbb'
      --wallpaper PATH
      --only-primary, --no-only-primary
                          switch workspaces on the main screen only";

/// What follows `name` on the command line.
fn value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let at = args.iter().position(|a| a == name)?;
    args.get(at + 1).map(String::as_str)
}

/// Apply the answers from the options. A flag that is not passed leaves its setting, and
/// what a chosen layout brings, as it was.
fn apply(desk: &mut Desk, args: &[String]) -> bool {
    let has = |name: &str| args.iter().any(|a| a == name);
    let mut choice = Choice::default();
    desk.seed(&mut choice);
    let text = |name: &str| value(args, name).map(str::to_owned);
    choice.preset = text("--preset");
    choice.theme = text("--theme");
    if let Some(accent) = text("--accent") {
        choice.accent = Some(accent);
    }
    choice.wallpaper = text("--wallpaper")
        .filter(|p| !p.is_empty())
        .map(Pair::both);
    if has("--only-primary") {
        choice.only_primary = true;
    } else if has("--no-only-primary") {
        choice.only_primary = false;
    }
    let touched = Touched {
        theme: has("--theme"),
        accent: has("--accent"),
        wallpaper: has("--wallpaper"),
        only_primary: has("--only-primary") || has("--no-only-primary"),
        ..Touched::default()
    };
    let mut done = desk.apply(&choice, &touched);
    if done && let Some(theme @ ("light" | "dark")) = choice.theme.as_deref() {
        done = desk.set_style(theme == "dark");
    }
    if done {
        desk.mark_done();
    }
    let what = if done { "applied" } else { "failed" };
    println!("workspace-setup: {what} {}", choice.json());
    done
}

/// Only one setup at a time: two would share the note of what to put back.
fn only_one(dirs: &Dirs) -> Result<Option<File>, ()> {
    let path = dirs.state.join("setup.lock");
    let open = files::make_parent(&path, 0o700).and_then(|()| {
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
    });
    // Without a lock file the setup still works. It only cannot see a second one.
    let Ok(file) = open else {
        return Ok(None);
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Err(()),
        Err(TryLockError::Error(_)) => Ok(None),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let has = |name: &str| args.iter().any(|a| a == name);
    if has("--help") || has("-h") {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let (force, dry_run) = (has("--force"), has("--dry-run"));
    let quiet = has("--non-interactive");
    let dirs = Dirs::from_env();
    let _lock = match (!dry_run).then(|| only_one(&dirs)) {
        Some(Err(())) => {
            println!("workspace-setup: the setup is open already");
            return ExitCode::SUCCESS;
        }
        Some(Ok(lock)) => lock,
        None => None,
    };
    let mut desk = Desk::new(dirs, dry_run, quiet);
    if !dry_run && !desk.undo_leftover() {
        eprintln!("workspace-setup: not everything could be put back; the next login tries again");
        return ExitCode::FAILURE;
    }
    if quiet {
        return match apply(&mut desk, &args) {
            true => ExitCode::SUCCESS,
            false => ExitCode::FAILURE,
        };
    }
    if !force && !dry_run && desk.dirs.marker().exists() {
        println!("workspace-setup: already run, nothing to do");
        return ExitCode::SUCCESS;
    }
    // A config of somebody's own means this is not a first run, whatever the marker
    // says. A layout would replace a desktop that somebody has set up already.
    if !force && !dry_run && !desk.is_default_config() {
        desk.mark_done();
        println!("workspace-setup: a config already exists, treating setup as done");
        return ExitCode::SUCCESS;
    }
    let welcome = match value(&args, "--welcome") {
        Some("b") => ui::Version::B,
        _ => ui::Version::A,
    };
    match ui::run(desk, welcome) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("workspace-setup: could not open the window: {error}");
            ExitCode::FAILURE
        }
    }
}
