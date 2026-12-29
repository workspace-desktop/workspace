use super::*;
use crate::{
    file_id,
    place::{self, blank},
    spaces,
};
use serde_json::{json, Value};
use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::process::Command;
use std::sync::Mutex;

thread_local! {
    /// Runs once after a check and lets that check count as one that took minutes.
    pub(super) static LONG_CHECK: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    pub(super) static BEFORE_CLAIM: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

fn now() -> u64 {
    Moment::now().unwrap().date
}

/// A later time by both clocks, without the wait.
fn moment(date: u64) -> Moment {
    let now = Moment::now().unwrap();
    Moment {
        up: now.up + date - now.date,
        date,
        ..now
    }
}

fn scan_at(cfg: &Settings, delete: bool, date: u64) -> Result<Report> {
    scan_when(cfg, delete, &moment(date))
}

/// Write a settings file that holds just these spaces.
fn store(spaces: &[&Settings]) {
    let text = json!({"version":2,"spaces":spaces}).to_string();
    settings::replace(&settings::config(), text.as_bytes()).unwrap();
}

fn only() -> Settings {
    let all = Store::load().unwrap();
    assert_eq!(all.entries.len(), 1);
    all.entries[0].space.clone().unwrap()
}

fn add(name: &str, place: &Value) -> Result<Settings> {
    spaces::add(
        serde_json::from_value(json!({
            "name":name, "kind":"custom", "tmp":false, "interval":15, "untouched":60,
            "marker":"delete-me--", "place":place,
        }))
        .unwrap(),
    )
}

fn places(folder: &Path, name: &str) -> Result<Vec<Value>> {
    let ask = serde_json::from_value(json!({"folder":folder, "name":name})).unwrap();
    Ok(place::places(ask)?["places"].as_array().unwrap().clone())
}

/// A check sees every process. One test at a time, so that no test finds the
/// made-up containers and hidden processes of another.
fn one_at_a_time() -> impl Drop {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(|failed| failed.into_inner())
}

/// Only processes of the test are in here, so no real containers.
const PRIVATE: [&str; 6] = ["--dev-bind", "/", "/", "--unshare-pid", "--proc", "/proc"];

/// This program, and where the machine allows it without the other processes.
fn this_program(private: bool) -> Command {
    let program = std::env::current_exe().unwrap();
    let mut sandbox = Command::new("/usr/bin/bwrap");
    sandbox.args(PRIVATE).arg("/usr/bin/true");
    if !private || !sandbox.output().is_ok_and(|o| o.status.success()) {
        return Command::new(program);
    }
    let mut command = Command::new("/usr/bin/bwrap");
    command.args(PRIVATE).arg(program);
    command
}

// Run with a private HOME even when cargo test inherits a desktop session.
fn in_home(name: &str, run: impl FnOnce()) {
    in_home_with(name, true, run);
}

fn in_home_with(name: &str, private: bool, run: impl FnOnce()) {
    if std::env::var_os("SCRATCH_TEST_CHILD").is_some() {
        fs::create_dir(settings::home()).unwrap();
        run();
        return;
    }
    let _turn = one_at_a_time();
    let tmp = tempfile::tempdir().unwrap();
    let status = this_program(private)
        .args(["--exact", name, "--nocapture", "--include-ignored"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("SCRATCH_TEST_CHILD", "1")
        .env("HOME", tmp.path().join("home"))
        .env("TMPDIR", tmp.path())
        .current_dir(tmp.path())
        .status()
        .unwrap();
    assert!(status.success());
}

fn git(path: &Path, args: &[&str]) {
    assert!(Command::new("/usr/bin/git")
        .current_dir(path)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid"
        ])
        .args(args)
        .status()
        .unwrap()
        .success());
}

#[test]
fn scratch() {
    in_home("sweep::tests::scratch", cases);
}

fn cases() {
    let home = settings::home();
    rustix::process::umask(Mode::from_raw_mode(0o077));
    settings::test_timer();
    let folder = home.join("Scratch");
    fs::create_dir(&folder).unwrap();
    let mut cfg = blank(&folder);
    cfg.identity = file_id(&cfg.open(true).unwrap()).unwrap();
    // A reboot can change the device number without changing this inode.
    let inode = rustix::fs::stat(&folder).unwrap().st_ino;
    assert!(cfg.identity.starts_with(&format!("{inode}:")));
    assert_eq!(cfg.identity.split(':').count(), 3);
    let save = || store(&[&cfg]);
    for marker in [
        "", "short", "-123456", ".123456", "abs/def", "x[y]zz", "abc?123", "abcdef*", "abcdef\n",
    ] {
        assert!(Settings {
            marker: marker.into(),
            ..cfg.clone()
        }
        .open(true)
        .is_err());
    }
    for p in [
        "/",
        "/home",
        "/etc",
        "/tmp",
        "/usr",
        "/var",
        "/proc",
        home.to_str().unwrap(),
        home.parent().unwrap().to_str().unwrap(),
    ] {
        assert!(Settings {
            folder: p.into(),
            ..cfg.clone()
        }
        .open(true)
        .is_err());
    }
    for p in [
        ".config/workspace",
        ".config/workspace",
        ".local/state/workspace",
    ] {
        fs::create_dir_all(home.join(p)).unwrap();
        assert!(Settings {
            folder: home.join(p),
            ..cfg.clone()
        }
        .open(true)
        .is_err());
    }
    for broken in [
        b"{\"enabled\":true}".as_slice(),
        b"{",
        b"{\"version\":3,\"spaces\":[]}",
    ] {
        settings::replace(&settings::config(), broken).unwrap();
        let error = Store::load().err().unwrap();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert!(spaces::status().unwrap()["broken"].as_bool().unwrap());
        let change = json!({"previous":cfg,"next":cfg});
        assert!(spaces::save(serde_json::from_value(change).unwrap()).is_err());
        let offer = places(&folder, "Other").unwrap();
        assert_eq!(offer[1]["how"], "use");
        let space = add("Other", &offer[1]).unwrap();
        assert_eq!(
            (&space.folder, space.made, space.enabled),
            (&folder, false, false)
        );
        assert_eq!(space, only());
        assert_eq!(space.identity, cfg.identity);
    }
    let backups = fs::read_dir(settings::config().parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .as_bytes()
                .starts_with(b"scratch.json.broken-")
        })
        .map(|e| fs::read(e.path()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(backups.len(), 3);
    assert!(backups.contains(&b"{\"enabled\":true}".to_vec()) && backups.contains(&b"{".to_vec()));
    save();
    let lock = settings::lock("run.lock").unwrap();
    assert!(settings::lock("run.lock").is_err());
    settings::lock("run-b2.lock").unwrap();
    drop(lock);
    let shared = home.join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, Permissions::from_mode(0o777)).unwrap();
    let offer = places(&shared, "My Scratch").unwrap();
    assert_eq!(offer.len(), 1);
    assert_eq!(offer[0]["how"], "create");
    let fresh = shared.join("my-scratch");
    assert_eq!(offer[0]["folder"], fresh.to_str().unwrap());
    assert!(!fresh.exists());
    let mut moved = offer[0].clone();
    moved["identity"] = json!("1:2:3");
    assert!(add("Mine", &moved).is_err() && !fresh.exists());
    let space = add("Mine", &offer[0]).unwrap();
    assert!(space.made && !space.enabled && space.level == Level::Marked);
    assert_eq!(rustix::fs::stat(&fresh).unwrap().st_mode & 0o777, 0o700);
    assert!(add("Again", &offer[0]).is_err());
    assert_eq!(
        places(&shared, "My Scratch").unwrap()[0]["folder"],
        shared.join("my-scratch-2").to_str().unwrap()
    );
    save();
    let future = || now() + 7200;
    let clean = || scan_at(&cfg, true, future()).unwrap();
    let bare = folder.join("store.git");
    git(&folder, &["init", "-q", "--bare", "store.git"]);
    let branch = bare.join("refs/heads/delete-me--idea");
    fs::write(&branch, "keep").unwrap();
    let admin = folder.join(".git");
    fs::create_dir(&admin).unwrap();
    fs::create_dir(admin.join("unreadable")).unwrap();
    fs::set_permissions(admin.join("unreadable"), Permissions::from_mode(0o000)).unwrap();
    let preview = scan(&cfg, false).unwrap();
    fs::set_permissions(admin.join("unreadable"), Permissions::from_mode(0o700)).unwrap();
    assert_eq!(preview.skipped, 0);
    assert!(serde_json::to_value(preview)
        .unwrap()
        .get("bytes")
        .is_none());
    for dir in [bare.clone(), bare.join("refs"), admin] {
        assert!(places(&dir, "Git").is_err());
    }
    assert_eq!(clean().ready, 0);
    assert!(branch.exists());
    fs::create_dir(folder.join("objects")).unwrap();
    fs::write(folder.join("HEAD"), "ref: refs/heads/main").unwrap();
    assert!(scan(&cfg, true).is_err());
    fs::rename(folder.join("HEAD"), folder.join("former-head")).unwrap();

    let readonly = folder.join("delete-me--cache/pkg");
    fs::create_dir_all(&readonly).unwrap();
    fs::write(readonly.join("module"), "keep").unwrap();
    fs::set_permissions(&readonly, Permissions::from_mode(0o555)).unwrap();
    assert_eq!(scan_at(&cfg, false, future()).unwrap().ready, 1);
    assert_eq!(rustix::fs::stat(&readonly).unwrap().st_mode & 0o777, 0o555);
    assert_eq!(clean().ready, 1);
    let large = folder.join("delete-me--build");
    fs::create_dir(&large).unwrap();
    for i in 0..2048 {
        fs::write(large.join(i.to_string()), "").unwrap();
    }
    // A slow disk may need several runs to sync all the renames.
    let mut remaining = 2048;
    let mut report = clean();
    while report.incomplete && large.exists() {
        let count = fs::read_dir(&large).unwrap().count();
        assert!(count < remaining);
        remaining = count;
        report = clean();
        if report.resumed && !report.incomplete && large.exists() {
            report = clean();
        }
    }
    assert_eq!(report.ready, 1, "{:?}", report.items);
    assert!(!large.exists());
    let target = home.join("untouched");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("delete-me--valuable"), "untouched").unwrap();
    symlink(&target, folder.join("link")).unwrap();
    symlink(&target, folder.join("delete-me--link")).unwrap();
    fs::write(folder.join("plain"), "safe").unwrap();
    fs::write(folder.join(OsStr::from_bytes(b"delete-me--\n\xff")), "file").unwrap();
    let nested = folder.join("build/delete-me--target");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("output"), "out").unwrap();
    symlink(&target, nested.join("nested-link")).unwrap();
    let recent = scan(&cfg, true).unwrap();
    assert_eq!(recent.kept, 3, "{:?}", recent.items);
    assert!(recent.items.iter().any(|(n, _)| n.contains("\\n\\xff")));
    let exe = folder.join("delete-me--sleep");
    fs::copy("/usr/bin/sleep", &exe).unwrap();
    let open = folder.join("delete-me--open");
    fs::write(&open, "in use").unwrap();
    let mut sleeper = Command::new(&exe)
        .arg("60")
        .stdin(File::open(&open).unwrap())
        .current_dir(&nested)
        .spawn()
        .unwrap();
    let report = clean();
    sleeper.kill().unwrap();
    sleeper.wait().unwrap();
    assert_eq!(report.ready, 2, "{:?}", report.items);
    assert!(nested.exists() && exe.exists() && open.exists());
    assert_eq!(clean().ready, 3);
    assert!(folder.join("plain").exists() && target.join("delete-me--valuable").exists());
    fs::rename(&folder, home.join("stale")).unwrap();
    fs::create_dir(&folder).unwrap();
    assert!(scan(&cfg, true).is_err());
    fs::rename(home.join("stale"), &folder).unwrap();
    let unreadable = folder.join("delete-me--denied");
    fs::create_dir(&unreadable).unwrap();
    fs::set_permissions(&unreadable, Permissions::from_mode(0o000)).unwrap();
    assert_eq!(clean().kept, 1);
    fs::set_permissions(&unreadable, Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(home.join(".local/bin")).unwrap();
    symlink(&unreadable, home.join(".local/bin/installed")).unwrap();
    assert_eq!(clean().kept, 1);

    let proj = folder.join("proj");
    fs::create_dir_all(proj.join("target/release")).unwrap();
    fs::write(proj.join("target/release/tool"), "installed").unwrap();
    symlink(&folder, home.join("alias")).unwrap();
    let command = home.join(".local/bin/tool");
    symlink("../../alias/proj/target/release/tool", &command).unwrap();
    let marked = proj.join("delete-me--target");
    fs::rename(proj.join("target"), &marked).unwrap();
    assert_eq!(clean().kept, 2);
    assert!(marked.join("release/tool").exists());
    fs::remove_file(&command).unwrap();
    // Several links in a row, as npm link makes them, and untidy paths.
    let library = home.join(".local/lib/tool");
    fs::create_dir(home.join(".local/lib")).unwrap();
    symlink("../../Scratch/proj/target", &library).unwrap();
    let untidy = format!("{}//proj/./target/release/tool", folder.display());
    for link in ["../lib/tool/release/tool", &untidy] {
        symlink(link, &command).unwrap();
        assert_eq!(clean().kept, 2, "{link}");
        fs::remove_file(&command).unwrap();
    }
    let bin = home.join("bin");
    symlink(proj.join("target/release"), &bin).unwrap();
    assert_eq!(clean().kept, 2);
    fs::remove_file(bin).unwrap();
    // A launcher with a space in its name, linked to a file in the scratch folder.
    let apps = home.join(".local/share/applications");
    fs::create_dir_all(&apps).unwrap();
    let launcher = proj.join("delete-me--app.desktop");
    fs::write(&launcher, "[Desktop Entry]\n").unwrap();
    symlink(proj.join("app.desktop"), apps.join("My App.desktop")).unwrap();
    fs::rename(&launcher, proj.join("app.desktop")).unwrap();
    symlink(proj.join("app.desktop"), apps.join("Other.desktop")).unwrap();
    fs::rename(proj.join("app.desktop"), &launcher).unwrap();
    assert_eq!(clean().kept, 2);
    assert!(launcher.exists());
    fs::remove_dir_all(&apps).unwrap();
    fs::remove_file(&launcher).unwrap();
    // Paths in a script, with a space or an early closing quote.
    let spaced = folder.join("My App/delete-me--target");
    fs::create_dir_all(&spaced).unwrap();
    symlink(folder.join("My App"), home.join("space")).unwrap();
    for line in [
        "exec \"$HOME/Scratch/My App/target/tool\" \"$@\"",
        "exec '~/Scratch/My App/target/tool'",
        "exec \"$HOME\"/Scratch/My\\ App/target/tool --now",
        "exec ~/Scratch/My\\ App/target/tool",
        "WorkingDirectory=%h/Scratch/My App/target",
        "#!/home/Scratch/My App/target/python",
        "#!/home/space/target/python",
    ] {
        let line = line.replace("/home/", &format!("{}/", home.display()));
        fs::write(&command, line.clone() + "\n").unwrap();
        clean();
        assert!(spaced.exists(), "{line}");
    }
    fs::write(&command, "#!/bin/sh\nexec true\n").unwrap();
    clean();
    assert!(!spaced.exists());
    fs::remove_file(&command).unwrap();
    fs::remove_dir(folder.join("My App")).unwrap();
    assert!(!marked.exists());
    fs::create_dir_all(marked.join("release")).unwrap();
    fs::write(marked.join("release/tool"), "installed").unwrap();
    let service = home.join(".config/systemd/user/tool.service");
    for base in [
        "%h/",
        "-%h",
        "~",
        "$HOME",
        "${HOME}",
        home.to_str().unwrap(),
    ] {
        fs::write(
            &service,
            format!("ExecStart={base}/alias/proj/target/release/tool\n"),
        )
        .unwrap();
        assert_eq!(clean().kept, 2);
    }
    // The same service, but only a link to a file in another folder.
    let elsewhere = home.join("dotfiles.service");
    fs::rename(&service, &elsewhere).unwrap();
    symlink(&elsewhere, &service).unwrap();
    assert_eq!(clean().kept, 2);
    fs::remove_file(&service).unwrap();
    fs::write(
        service,
        "WantedBy=default.target\nExecStart=%h/Scratch/proj/target2",
    )
    .unwrap();
    assert_eq!(clean().ready, 1);

    let repo = home.join("repo");
    git(&home, &["init", "-q", "-b", "main", "repo"]);
    fs::write(repo.join("tracked"), "committed").unwrap();
    git(&repo, &["add", "tracked"]);
    git(&repo, &["commit", "-qm", "first"]);
    for name in ["clean", "unique", "dirty", "untracked", "staged"] {
        let path = folder.join(name);
        git(
            &repo,
            &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
        );
        match name {
            "unique" => git(&path, &["commit", "--allow-empty", "-qm", "unique"]),
            "dirty" => fs::write(path.join("tracked"), "unsaved").unwrap(),
            "untracked" => fs::write(path.join("other"), "unsaved").unwrap(),
            "staged" => {
                fs::write(path.join("tracked"), "staged").unwrap();
                git(&path, &["add", "tracked"]);
            }
            _ => (),
        }
        fs::rename(&path, folder.join(format!("delete-me--{name}"))).unwrap();
    }
    fs::create_dir_all(folder.join("delete-me--clone/.git")).unwrap();
    let report = clean();
    assert_eq!(report.ready, 1, "{:?}", report.items);
    assert_eq!(report.kept, 6, "{:?}", report.items);
    assert!(!repo.join(".git/worktrees/clean").exists());
    assert!(repo.join(".git/worktrees/dirty").exists());

    // Git starts to work in a worktree while it is checked.
    let late = folder.join("late");
    let path = late.to_str().unwrap();
    git(&repo, &["worktree", "add", "-q", "--detach", path]);
    fs::rename(&late, folder.join("delete-me--late")).unwrap();
    let lock = repo.join(".git/worktrees/late/index.lock");
    let meanwhile = lock.clone();
    LONG_CHECK.set(Some(Box::new(move || fs::write(meanwhile, "").unwrap())));
    let report = clean();
    assert_eq!((report.ready, report.kept), (0, 7), "{:?}", report.items);
    fs::remove_file(lock).unwrap();
    assert_eq!(clean().ready, 1);

    // Exchange a marked directory and a symlink after opening the directory.
    let fd = cfg.open(false).unwrap();
    let name = Path::new("delete-me--race");
    let mut run = Run {
        cfg: &cfg,
        root: fd.try_clone().unwrap(),
        drive: None,
        shared: false,
        loose: false,
        forced: false,
        own: HashSet::new(),
        original: Cell::new(rustix::fs::stat(settings::config()).unwrap()),
        start: Instant::now(),
        cursor: Default::default(),
        visited: Cell::new(0),
        checked_at: future() as i64,
        cutoff: future() as i64,
        read_delay: 0,
        watch: Default::default(),
        delete: true,
        uses_at: std::time::Instant::now(),
        uses: Some(Uses::snapshot(&folder, false)),
        changed: Default::default(),
        links: RefCell::default(),
        old: 0,
        journal: None,
        restoring: Cell::new(false),
        cut: Default::default(),
        stuck: HashSet::new(),
        report: Report::default(),
    };
    run.open_journal().unwrap();
    fs::create_dir(folder.join(name)).unwrap();
    let original = child(&fd, name, OFlags::PATH).unwrap();
    for _ in 0..100 {
        let before = rustix::fs::fstat(&original).unwrap();
        rustix::fs::renameat_with(&fd, name, &fd, "link", RenameFlags::EXCHANGE).unwrap();
        assert!(run
            .remove(&fd, name, &original, &before, None, None)
            .is_err());
        rustix::fs::renameat_with(&fd, name, &fd, "link", RenameFlags::EXCHANGE).unwrap();
        assert!(target.join("delete-me--valuable").exists());
    }
    // Simulate process death with two renames in flight, then check that
    // preview makes no changes and that a collision is never overwritten.
    let leaf = Path::new(OsStr::from_bytes(b"output\n\xff"));
    fs::write(folder.join(name).join(leaf), b"safe").unwrap();
    let nested = child(&original, leaf, OFlags::PATH).unwrap();
    run.uses = Some(Uses::snapshot(&folder, false));
    let before = rustix::fs::fstat(&original).unwrap();
    let mut late = Command::new("/usr/bin/sleep")
        .arg("60")
        .stdin(File::open(folder.join(name).join(leaf)).unwrap())
        .spawn()
        .unwrap();
    let result = run.remove(&fd, name, &original, &before, None, None);
    late.kill().unwrap();
    late.wait().unwrap();
    assert!(result.unwrap_err().to_string().contains("process"));
    assert!(folder.join(name).join(leaf).exists());
    // A program that starts to use one part during a long check keeps all of it.
    let parts: Vec<_> = (0..20)
        .map(|n| folder.join(name).join(format!("part{n}")))
        .collect();
    for part in &parts {
        fs::create_dir(part).unwrap();
    }
    let before = rustix::fs::fstat(&original).unwrap();
    let user = std::rc::Rc::new(Cell::new(None));
    let (started, inside) = (user.clone(), parts[10].clone());
    LONG_CHECK.set(Some(Box::new(move || {
        let mut sleep = Command::new("/usr/bin/sleep");
        started.set(Some(sleep.arg("60").current_dir(inside).spawn().unwrap()));
    })));
    let result = run.remove(&fd, name, &original, &before, None, None);
    let mut user = user.take().unwrap();
    user.kill().unwrap();
    user.wait().unwrap();
    assert!(result.unwrap_err().to_string().contains("process"));
    assert!(parts.iter().all(|part| part.is_dir()));
    for part in &parts {
        fs::remove_dir(part).unwrap();
    }
    // An installed command that appears while a large item is checked keeps it.
    let command = home.join(".local/bin/late");
    symlink(folder.join(name).join(leaf), &command).unwrap();
    let before = rustix::fs::fstat(&original).unwrap();
    run.uses_at -= std::time::Duration::from_secs(111);
    let result = run.remove(&fd, name, &original, &before, None, None);
    fs::remove_file(&command).unwrap();
    assert!(result.unwrap_err().to_string().contains("refers to it"));
    assert!(folder.join(name).join(leaf).exists());
    run.uses = Some(Uses::snapshot(&folder, false));
    let slot = run.prepare(&fd, name, &original, 0).unwrap();
    fs::rename(folder.join(name), folder.join(&slot)).unwrap();
    let inner = run
        .prepare(&original, &Path::new(&slot).join(leaf), &nested, 1)
        .unwrap();
    fs::rename(
        folder.join(&slot).join(leaf),
        folder.join(&slot).join(&inner),
    )
    .unwrap();
    let decoy = folder.join(".workspace-scratch-0123456789abcdef");
    fs::write(&decoy, "unrelated").unwrap();
    assert!(scan(&cfg, false).unwrap().pending);
    assert!(folder.join(&slot).join(&inner).exists());
    fs::write(folder.join(name), b"new").unwrap();
    assert!(scan(&cfg, true).is_err());
    assert_eq!(fs::read(folder.join(name)).unwrap(), b"new");
    fs::rename(folder.join(name), folder.join("new")).unwrap();
    assert!(scan(&cfg, true).unwrap().restored);
    assert_eq!(fs::read(folder.join(name).join(leaf)).unwrap(), b"safe");
    assert_eq!(fs::read(&decoy).unwrap(), b"unrelated");
    assert!(!scan(&cfg, false).unwrap().pending);

    let before = rustix::fs::fstat(&original).unwrap();
    // A change to another space does not stop this one. A change to it does.
    let other = Settings {
        id: "other".into(),
        name: "Other".into(),
        folder: home.join("elsewhere"),
        ..cfg.clone()
    };
    store(&[&cfg, &other]);
    run.current().unwrap();
    store(&[
        &Settings {
            interval: 30,
            ..cfg.clone()
        },
        &other,
    ]);
    assert!(run.current().is_err());
    assert!(run
        .remove(&fd, name, &original, &before, None, None)
        .is_err());
    assert!(folder.join(name).exists());
    save();

    run.start -= std::time::Duration::from_secs(111);
    run.record(Path::new("earlier"), String::new(), None);
    let partial = run.finish(&fd).unwrap();
    assert!(partial.incomplete && partial.ready == 1);
    assert!(partial.summary().contains("ran out of time"));
    assert!(scan(&cfg, false).unwrap().resumed);
    assert!(scan(&cfg, true).unwrap().resumed);
    assert!(!scan(&cfg, false).unwrap().resumed);

    let batch = folder.join("batch");
    fs::create_dir(&batch).unwrap();
    for file in ["delete-me--one", "delete-me--two"] {
        fs::write(batch.join(file), "old").unwrap();
    }
    let names = fs::read_dir(&batch)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    let position = settings::state().join(format!("position-{}", cfg.identity));
    fs::write(
        position,
        names[1]
            .strip_prefix(&folder)
            .unwrap()
            .as_os_str()
            .as_bytes(),
    )
    .unwrap();
    let resumed = clean();
    assert!(resumed.resumed && names[0].exists() && !names[1].exists());
    assert!(!clean().resumed && !names[0].exists());
}

#[test]
fn mount_boundary() {
    let root = directory(Path::new("/")).unwrap();
    assert_eq!(
        child(&root, Path::new("proc"), OFlags::PATH)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EXDEV)
    );
}

#[test]
fn real_timing() {
    in_home("sweep::tests::real_timing", timed_cases);
}

fn timed_cases() {
    let home = settings::home();
    rustix::process::umask(Mode::from_raw_mode(0o022));
    let folder = home.join("Scratch");
    fs::create_dir(&folder).unwrap();
    let mut cfg = blank(&folder);
    cfg.identity = file_id(&cfg.open(true).unwrap()).unwrap();
    store(&[&cfg]);
    for (name, mode) in [("plain", 0o755), ("links", 0o755), ("groupdir", 0o775)] {
        let d = folder.join(format!("delete-me--{name}"));
        fs::create_dir_all(d.join("a")).unwrap();
        fs::create_dir_all(d.join("b/c")).unwrap();
        for i in 0..20 {
            let file = d.join(format!("a/{i}"));
            fs::write(&file, b"x").unwrap();
            if name == "links" {
                fs::hard_link(&file, d.join(format!("b/c/{i}"))).unwrap();
                fs::hard_link(&file, d.join(format!("b/{i}"))).unwrap();
            }
        }
        fs::set_permissions(d.join("a"), Permissions::from_mode(mode)).unwrap();
    }
    fs::set_permissions(&folder, Permissions::from_mode(0o775)).unwrap();
    // CI can run under an anonymous or shared group. Only user-private
    // groups can use this mode, on the root and on nested folders alike.
    let root = directory(&folder).unwrap();
    let private = settings::private_dir(&root, &rustix::fs::fstat(&root).unwrap());
    assert_eq!(cfg.open(false).is_ok(), private);
    if !private {
        fs::set_permissions(&folder, Permissions::from_mode(0o755)).unwrap();
    }
    let _lock = settings::lock("run.lock").unwrap();
    let library = folder.join("delete-me--mapped library");
    fs::write(&library, "mapped").unwrap();
    let mut mapped = start_process(Some(&library));
    let denied = start_process(None);
    std::thread::sleep(std::time::Duration::from_secs(2));
    let cutoff = now() - 1;
    let report = scan_at(&cfg, true, cutoff + 3600).unwrap();
    drop(mapped.stdin.take());
    mapped.wait().unwrap();
    assert!(report
        .items
        .iter()
        .any(|(name, reason)| name == "delete-me--mapped library" && reason.contains("process")));
    fs::remove_file(library).unwrap();
    let mut denied = denied;
    drop(denied.stdin.take());
    denied.wait().unwrap();
    assert!(report.inaccessible >= 1, "{}", report.summary());
    assert!(report.summary().contains("Could not inspect"));
    assert_eq!(
        report.ready,
        if private { 3 } else { 2 },
        "{:?}",
        report.items
    );
    assert_eq!(
        fs::read_dir(&folder).unwrap().count(),
        usize::from(!private)
    );
    println!("private primary group: {private}, {}", report.summary());
}

#[test]
fn private_process() {
    use std::io::{Read, Write};
    let Some(path) = std::env::var_os("SCRATCH_TEST_PROCESS") else {
        return;
    };
    if path.is_empty() {
        // This disposable process models systemd --user on a desktop. It
        // can also hide that it has a file open.
        let open = std::env::var_os("SCRATCH_TEST_OPEN").map(|p| File::open(p).unwrap());
        std::mem::forget(open);
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) }, 0);
    } else {
        use std::os::fd::AsRawFd;
        let f = File::open(path).unwrap();
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                1,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                f.as_raw_fd(),
                0,
            )
        };
        assert_ne!(address, libc::MAP_FAILED);
        drop(f);
    }
    std::io::stdout().write_all(b"ready\n").unwrap();
    std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
}

fn start_process(mapped: Option<&Path>) -> std::process::Child {
    start_with(mapped, Command::new(std::env::current_exe().unwrap()))
}

fn start_with(mapped: Option<&Path>, mut command: Command) -> std::process::Child {
    use std::io::{BufRead, BufReader, Read};
    use std::process::Stdio;
    let mut denied = command
        .args(["--exact", "sweep::tests::private_process", "--nocapture"])
        .env("SCRATCH_TEST_PROCESS", mapped.unwrap_or(Path::new("")))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(denied.stdout.take().unwrap());
    assert!(output
        .by_ref()
        .lines()
        .any(|s| s.unwrap().ends_with("ready")));
    denied.stdout = Some(output.into_inner());
    if mapped.is_some() {
        return denied;
    }
    let blocked = format!("/proc/{}/cwd", denied.id());
    assert_eq!(
        fs::metadata(blocked).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    denied
}

#[test]
#[ignore = "creates and deletes 100,000 files"]
fn measure_delete() {
    in_home("sweep::tests::measure_delete", || {
        let home = settings::home();
        let folder = home.join("Scratch");
        let target = folder.join("delete-me--build");
        rustix::process::umask(Mode::from_raw_mode(0o077));
        fs::create_dir_all(&target).unwrap();
        let mut cfg = Settings {
            untouched: 10,
            ..blank(&folder)
        };
        cfg.identity = file_id(&cfg.open(true).unwrap()).unwrap();
        store(&[&cfg]);
        for i in 0..10_000 {
            let dir = target.join(i.to_string());
            fs::create_dir(&dir).unwrap();
            for j in 0..10 {
                fs::write(dir.join(j.to_string()), b"build output").unwrap();
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
        let cutoff = now() - 1;
        crate::idle().unwrap();
        let start = Instant::now();
        let _lock = settings::lock("run.lock").unwrap();
        let report = scan_at(&cfg, true, cutoff + 600).unwrap();
        println!("Deletion in {:?}. {}", start.elapsed(), report.summary());
        assert_eq!(report.ready, 1, "{:?}", report.items);
        assert!(!target.exists());
        println!(
            "{}",
            fs::read_to_string("/proc/self/status")
                .unwrap()
                .lines()
                .find(|l| l.starts_with("VmHWM"))
                .unwrap()
        );
    });
}

#[test]
fn whole_drive() {
    in_home("sweep::tests::whole_drive", drive_cases);
}

fn drive_cases() {
    rustix::process::umask(Mode::from_raw_mode(0o077));
    let home = settings::home();
    let folder = home.join("drive");
    let tmp = folder.join("tmp");
    let work = folder.join("work");
    let shared = folder.join("unsafe");
    let area = folder.join("delete-me--area");
    for dir in [&tmp, &work, &shared, &area] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::set_permissions(&tmp, Permissions::from_mode(0o1777)).unwrap();
    fs::set_permissions(&shared, Permissions::from_mode(0o777)).unwrap();
    symlink(&tmp, folder.join("alias")).unwrap();
    let root = directory(&folder).unwrap();
    let mut cfg = Settings {
        untouched: 10,
        drive: Some(Default::default()),
        ..blank(&folder)
    };
    cfg.identity = cfg.id(&root).unwrap();
    let entries = [
        "1 0 8:2 / /mnt/disk rw - xfs /dev/disk rw",
        "2 0 8:2 /tmp /fake-tmp rw - xfs /dev/disk rw",
        "3 0 8:2 /work /alias/work rw - xfs /dev/disk rw",
        "4 0 8:2 /work/delete-me--mounted/bin /other rw - xfs /dev/disk rw",
    ];
    let inventory = |cfg: &Settings| drive::fixture(cfg, &root, &entries);
    let sweep = |cfg: &Settings, delete| {
        store(&[cfg]);
        run_in(
            cfg,
            delete,
            &moment(now() + 7200),
            rustix::fs::stat(settings::config()).unwrap(),
            directory(&folder).unwrap(),
            Some(inventory(cfg)),
        )
    };
    let unseen = inventory(&cfg);
    assert!(unseen.areas.iter().all(|a| a.new && !a.enabled));
    assert_eq!(sweep(&cfg, true).unwrap().ready, 0);
    cfg.drive = Some(unseen.choices());
    let initial = inventory(&cfg);
    assert!(initial.areas.iter().all(|a| !a.new));
    assert_eq!(initial.areas.len(), 3);
    assert_eq!(initial.areas[1].name, "tmp");
    assert!(!initial.areas[1].enabled);
    assert!(initial.areas[2].enabled);
    assert_eq!(initial.areas[2].aliases, [Path::new("/alias/work")]);
    let vfs = rustix::fs::fstatvfs(&root).unwrap();
    assert_eq!(initial.total, vfs.f_blocks * vfs.f_frsize);
    let service = home.join(".config/systemd/user/tool.service");
    fs::create_dir_all(service.parent().unwrap()).unwrap();
    fs::write(
        &service,
        "ExecStart=/alias/work/build/tool\nWorkingDirectory=/fake-tmp/kept\n",
    )
    .unwrap();
    for path in [
        folder.join("delete-me--root"),
        work.join("delete-me--build"),
        tmp.join("delete-me--kept"),
        tmp.join("delete-me--old"),
        shared.join("delete-me--shared"),
        area.join("delete-me--inside"),
    ] {
        fs::write(path, b"example").unwrap();
    }
    fs::create_dir_all(work.join("delete-me--mounted/bin")).unwrap();
    let first = sweep(&cfg, true).unwrap();
    assert_eq!((first.ready, first.kept), (1, 1), "{:?}", first.items);
    assert!(area.exists() && !area.join("delete-me--inside").exists());
    assert!(folder.join("delete-me--root").exists() && shared.join("delete-me--shared").exists());
    assert!(work.join("delete-me--build").exists() && work.join("delete-me--mounted/bin").exists());
    assert!(tmp.join("delete-me--old").exists());
    cfg.drive
        .as_mut()
        .unwrap()
        .insert("tmp".into(), initial.areas[1].key.clone());
    cfg.drive
        .as_mut()
        .unwrap()
        .insert("work".into(), String::new());
    // Inject a foreign uid into the same stat used for discovery and
    // deletion. The test needs neither root nor a second login.
    let mut foreign = rustix::fs::stat(tmp.join("delete-me--old")).unwrap();
    foreign.st_uid = foreign.st_uid.wrapping_add(1);
    assert!(!owned(&foreign));
    let mut run = Run {
        cfg: &cfg,
        root: root.try_clone().unwrap(),
        own: HashSet::new(),
        original: Cell::new(rustix::fs::stat(settings::config()).unwrap()),
        drive: Some(inventory(&cfg)),
        shared: true,
        loose: false,
        forced: false,
        start: Instant::now(),
        cursor: Default::default(),
        visited: Cell::new(0),
        checked_at: (now() + 7200) as i64,
        cutoff: (now() + 7200) as i64,
        read_delay: 0,
        watch: Default::default(),
        delete: true,
        uses: None,
        uses_at: std::time::Instant::now(),
        changed: Default::default(),
        links: RefCell::default(),
        old: 0,
        journal: None,
        restoring: Cell::new(false),
        cut: Default::default(),
        stuck: HashSet::new(),
        report: Report::default(),
    };
    assert!(run.safe(&foreign).is_err());
    run.open_journal().unwrap();
    let parent = directory(&tmp).unwrap();
    let path = Path::new("tmp/delete-me--old");
    let fd = child(&root, path, OFlags::PATH).unwrap();
    let before = rustix::fs::fstat(&fd).unwrap();
    fs::rename(folder.join(path), tmp.join("swapped")).unwrap();
    fs::write(folder.join(path), "replacement").unwrap();
    assert!(run.claim(&parent, path, &fd, &before, 0, None).is_err());
    assert_eq!(fs::read(folder.join(path)).unwrap(), b"replacement");
    run.restore().map_err(Error::from).unwrap();
    fs::rename(tmp.join("swapped"), folder.join(path)).unwrap();
    let slot = run.prepare(&parent, path, &fd, 0).unwrap();
    fs::rename(folder.join(path), tmp.join(&slot)).unwrap();
    fs::write(folder.join(path), "collision").unwrap();
    assert!(run.restore().is_err());
    assert_eq!(fs::read(folder.join(path)).unwrap(), b"collision");
    fs::rename(folder.join(path), tmp.join("collision")).unwrap();
    assert!(run.restore().map_err(Error::from).unwrap());
    assert_eq!(fs::read(folder.join(path)).unwrap(), b"example");
    drop(run);
    let socket = tmp.join("delete-me--socket");
    let _socket = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let names = [
        "ssh-t1",
        ".X11-unix",
        "dbus-p",
        "systemd-private",
        "pulse-x",
        "pipewire-0",
        "cache.lock",
    ];
    for name in names {
        fs::create_dir_all(tmp.join(name).join("delete-me--nested")).unwrap();
        fs::write(tmp.join(format!("delete-me--{name}")), "keep").unwrap();
    }
    symlink(&work, tmp.join("delete-me--link")).unwrap();
    fs::write(work.join("delete-me--off"), "").unwrap();
    let next = folder.join("new");
    fs::create_dir(&next).unwrap();
    fs::write(next.join("delete-me--new"), "").unwrap();
    let report = sweep(&cfg, true).unwrap();
    // The report says why a marked link, socket or session name stays.
    let kept = report.kept as usize;
    assert_eq!((report.ready, kept), (1, 3 + names.len()));
    let reason = |item: &str| {
        let item = format!("tmp/delete-me--{item}");
        let found = report.items.iter().find(|(name, _)| *name == item);
        found.unwrap().1.clone()
    };
    for (item, expected) in [
        ("link", "Shared folders keep links and special files."),
        ("socket", "Shared folders keep links and special files."),
        ("cache.lock", "This looks like a session file."),
    ] {
        assert_eq!(reason(item), expected);
    }
    assert!(next.join("delete-me--new").exists());
    assert!(tmp.join("delete-me--kept").exists() && work.join("delete-me--off").exists());
    assert!(socket.exists() && tmp.join("delete-me--link").is_symlink());
    assert!(!tmp.join("delete-me--old").exists() && next.exists());
    for name in names {
        assert!(tmp.join(name).join("delete-me--nested").exists());
        assert!(tmp.join(format!("delete-me--{name}")).exists());
    }
    fs::rename(&next, home.join("gone")).unwrap();
    fs::rename(&tmp, home.join("former")).unwrap();
    fs::create_dir(&tmp).unwrap();
    fs::set_permissions(&tmp, Permissions::from_mode(0o1777)).unwrap();
    fs::write(tmp.join("delete-me--replacement"), "").unwrap();
    assert!(initial.areas[1].open(&root).is_err());
    assert_eq!(inventory(&cfg).areas.len(), 3);
    assert_eq!(sweep(&cfg, true).unwrap().ready, 0);
    assert!(tmp.join("delete-me--replacement").exists());
    fs::rename(&folder, home.join("old-drive")).unwrap();
    fs::create_dir(&folder).unwrap();
    assert!(sweep(&cfg, true).is_err());
}

#[path = "space_tests.rs"]
mod many;

#[path = "use_tests.rs"]
mod used;

#[path = "git_tests.rs"]
mod repos;

#[path = "stuck_tests.rs"]
mod stuck;
