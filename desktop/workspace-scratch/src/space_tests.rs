// Several spaces next to each other, and cleanup without a mark.
use super::*;
use crate::drive::{Location, Mount};

fn later() -> u64 {
    now() + 7200
}

fn change(previous: &Settings, next: &Settings, confirmed: bool) -> Result<Settings> {
    spaces::save(
        serde_json::from_value(json!({"previous":previous,"next":next,"confirmed":confirmed}))
            .unwrap(),
    )
}

fn raw() -> Value {
    serde_json::from_slice(&fs::read(settings::config()).unwrap()).unwrap()
}

#[track_caller]
fn fail<T>(result: Result<T>, part: &str) {
    let text = result.err().expect(part).to_string();
    assert!(text.contains(part), "{text}");
}

fn age(path: &Path) {
    // Two days ago, for the file times a program can set itself.
    assert!(Command::new("/usr/bin/touch")
        .args(["-d", "2 days ago"])
        .arg(path)
        .status()
        .unwrap()
        .success());
}

#[test]
fn migration() {
    in_home("sweep::tests::many::migration", || {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let folder = settings::home().join("Scratch");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("delete-me--old"), "").unwrap();
        fs::write(folder.join("plain"), "").unwrap();
        let id = file_id(&directory(&folder).unwrap()).unwrap();
        let old = json!({"folder":folder,"identity":id,"enabled":true,"interval":30,
            "untouched":60,"marker":"discard--"});
        let save =
            |v: &Value| settings::replace(&settings::config(), v.to_string().as_bytes()).unwrap();
        save(&old);
        let space = only();
        assert_eq!(
            (space.id.as_str(), space.name.as_str()),
            ("scratch", "Scratch")
        );
        assert_eq!(
            (space.level, space.made, space.tmp),
            (Level::Marked, false, false)
        );
        assert_eq!(
            (
                &space.folder,
                &space.identity,
                space.enabled,
                space.interval
            ),
            (&folder, &id, true, 30)
        );
        assert_eq!((space.untouched, space.marker.as_str()), (60, "discard--"));
        assert!(space.drive.is_none() && space.skip.is_empty());
        // Reading old settings changes nothing on disk.
        assert_eq!(raw(), old);
        fs::write(folder.join("discard--new"), "").unwrap();
        assert_eq!(scan_at(&space, true, later()).unwrap().ready, 1);
        assert!(folder.join("delete-me--old").exists() && folder.join("plain").exists());
        // The first real change writes the new format with the same meaning.
        let off = Settings {
            enabled: false,
            ..space.clone()
        };
        assert_eq!(change(&space, &off, false).unwrap(), off);
        assert_eq!(raw()["version"], 2);
        assert_eq!(only(), off);
        let mut drive = old.clone();
        drive["drive"] = json!({"tmp":"shared:1:2:3","work":""});
        save(&drive);
        let space = only();
        assert_eq!(space.drive.unwrap()["tmp"], "shared:1:2:3");
        for (key, value) in [
            ("interval", json!(7)),
            ("extra", json!(1)),
            ("marker", json!("x")),
        ] {
            let mut wrong = old.clone();
            wrong[key] = value;
            save(&wrong);
            assert_eq!(
                Store::load().err().unwrap().kind(),
                ErrorKind::InvalidData,
                "{key}"
            );
        }
    });
}

#[test]
fn broken_space() {
    in_home("sweep::tests::many::broken_space", || {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let home = settings::home();
        let mut spaces = vec![];
        for name in ["one", "two", "three"] {
            fs::create_dir(home.join(name)).unwrap();
            fs::write(home.join(name).join("delete-me--x"), "").unwrap();
            let place = &places(&home.join(name), name).unwrap()[1];
            spaces.push(add(name, place).unwrap());
        }
        let mut doc = raw();
        doc["spaces"][1]["level"] = json!("everything");
        doc["spaces"][1]["note"] = json!("kept as it is");
        let broken = doc["spaces"][1].clone();
        settings::replace(&settings::config(), doc.to_string().as_bytes()).unwrap();
        let status = spaces::status().unwrap();
        assert_eq!(status["spaces"][1]["name"], "two");
        assert!(status["spaces"][1]["error"].is_string());
        assert!(status["spaces"][0]["error"].is_null() && status["spaces"][2]["error"].is_null());
        assert!(scan_at(&spaces[1], true, later()).is_err());
        assert!(home.join("two/delete-me--x").exists());
        assert_eq!(scan_at(&spaces[0], true, later()).unwrap().ready, 1);
        // Changing a good space keeps the broken one word for word.
        let next = Settings {
            marker: "discard--".into(),
            ..spaces[0].clone()
        };
        let next = change(&spaces[0], &next, false).unwrap();
        assert_eq!(raw()["spaces"][1], broken);
        fail(change(&spaces[0], &spaces[0], false), "changed");
        // A missing field, a second entry with the same ID and a folder that
        // is gone stop only the spaces they belong to.
        let mut doc = raw();
        doc["spaces"][2].as_object_mut().unwrap().remove("level");
        settings::replace(&settings::config(), doc.to_string().as_bytes()).unwrap();
        assert_eq!(Store::load().unwrap().spaces().count(), 1);
        doc["spaces"][2] = doc["spaces"][0].clone();
        settings::replace(&settings::config(), doc.to_string().as_bytes()).unwrap();
        assert_eq!(Store::load().unwrap().spaces().count(), 0);
        doc["spaces"][2] = json!(spaces[2]);
        settings::replace(&settings::config(), doc.to_string().as_bytes()).unwrap();
        fs::rename(home.join("three"), home.join("gone")).unwrap();
        assert!(scan_at(&spaces[2], true, later()).is_err());
        assert_eq!(scan_at(&next, true, later()).unwrap().ready, 0);
        // Off still works while the folder is missing. Other changes wait.
        let never = Settings {
            level: Level::Never,
            ..spaces[2].clone()
        };
        fail(
            change(
                &spaces[2],
                &Settings {
                    untouched: 10,
                    ..spaces[2].clone()
                },
                false,
            ),
            "Mount the drive",
        );
        change(&spaces[2], &never, false).unwrap();
        spaces::remove(never.clone()).unwrap();
        fail(spaces::remove(never), "changed");
        assert!(home.join("two/delete-me--x").exists());
        assert_eq!(raw()["spaces"], json!([next, broken]));
    });
}

#[test]
fn bind_mount_locations() {
    let mounts: Vec<_> = [
        "1 0 8:1 / / rw - ext4 /dev/a rw",
        "2 1 8:2 / /mnt/disk rw - xfs /dev/b rw",
        "3 1 8:2 /work/a /home/me/alias rw - xfs /dev/b rw",
    ]
    .iter()
    .map(|l| Mount::parse(l.as_bytes()).unwrap())
    .collect();
    let at = |id: usize, path: &str| Location::at(&mounts[id], Path::new(path)).unwrap();
    let whole = at(1, "/mnt/disk");
    let area = at(1, "/mnt/disk/work");
    let alias = at(2, "/home/me/alias/deep");
    assert_eq!(alias.path, Path::new("/work/a/deep"));
    assert_eq!(alias.within(&area), Some(Path::new("a/deep")));
    assert_eq!(alias.within(&whole), Some(Path::new("work/a/deep")));
    assert_eq!(area.within(&alias), None);
    assert_eq!(
        at(2, "/home/me/alias").within(&at(1, "/mnt/disk/work/a")),
        Some(Path::new(""))
    );
    // The same path on another drive, and a name that only starts the same.
    assert_eq!(at(0, "/work/a").within(&area), None);
    assert_eq!(at(1, "/mnt/disk/work2").within(&area), None);
}

#[test]
fn overlap() {
    in_home("sweep::tests::many::overlap", || {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let home = settings::home();
        let outer = home.join("outer");
        fs::create_dir_all(outer.join("inner/deep")).unwrap();
        let place = |path: &Path, name: &str| places(path, name).map(|p| p[1].clone());
        let offer = place(&outer, "Outer").unwrap();
        let inner = place(&outer.join("inner"), "Inner").unwrap();
        let space = add("Outer", &offer).unwrap();
        fail(place(&outer, "Twice"), "belongs to the space Outer");
        fail(
            place(&outer.join("inner"), "Inner"),
            "belongs to the space Outer",
        );
        // The earlier offers were fine when they were made.
        fail(add("Twice", &offer), "belongs to the space Outer");
        fail(add("Inner", &inner), "belongs to the space Outer");
        spaces::remove(space).unwrap();
        add("Inner", &inner).unwrap();
        fail(
            add("Outer", &offer),
            "The space Inner is inside this folder",
        );
        fail(
            add(
                "inner",
                &place(&home.join("outer/inner"), "x").unwrap_or(offer.clone()),
            ),
            "Inner",
        );
        // Somebody edits the file by hand. Neither space runs.
        let mut a = only();
        let mut b = Settings {
            id: "b".into(),
            name: "B".into(),
            folder: outer.join("inner/deep"),
            ..a.clone()
        };
        b.identity = file_id(&directory(&b.folder).unwrap()).unwrap();
        store(&[&a, &b]);
        fail(
            scan_at(&a, true, later()),
            "The space B is inside this folder",
        );
        fail(scan_at(&b, true, later()), "inside the space Inner");
        assert!(spaces::status().unwrap()["spaces"][0]["error"].is_string());
        // A space whose folder was replaced has nothing to overlap with.
        b.identity = "1:2:3".into();
        b.folder = home.join("nowhere");
        store(&[&a, &b]);
        scan_at(&a, true, later()).unwrap();
        // A folder keeps its identity when its drive shows up under another name.
        fs::rename(outer.join("inner"), home.join("renamed")).unwrap();
        b = a.clone();
        b.id = "b".into();
        b.name = "B".into();
        b.folder = home.join("renamed");
        store(&[&a, &b]);
        fail(scan_at(&b, true, later()), "inside the space");
        // Only one space replaces /tmp.
        fs::rename(home.join("renamed"), outer.join("inner")).unwrap();
        store(&[&a]);
        a = change(
            &a,
            &Settings {
                tmp: true,
                ..a.clone()
            },
            false,
        )
        .unwrap();
        fs::create_dir(home.join("c")).unwrap();
        let c = add("C", &place(&home.join("c"), "C").unwrap()).unwrap();
        fail(
            change(
                &c,
                &Settings {
                    tmp: true,
                    ..c.clone()
                },
                false,
            ),
            "The space Inner already replaces /tmp",
        );
        fail(
            change(
                &c,
                &Settings {
                    name: "INNER".into(),
                    ..c.clone()
                },
                false,
            ),
            "Another space has this name",
        );
        for name in ["", " x", "x ", "a`b", "a\"b", "a\nb", "-x", "a\u{202e}b"] {
            fail(
                change(
                    &c,
                    &Settings {
                        name: name.into(),
                        ..c.clone()
                    },
                    false,
                ),
                "Use a name",
            );
        }
        assert!(a.tmp);
    });
}

#[test]
fn presets() {
    in_home("sweep::tests::many::presets", || {
        rustix::process::umask(Mode::from_raw_mode(0o022));
        let home = settings::home();
        let offers = || spaces::status().unwrap()["presets"].clone();
        let first = offers();
        assert!(!home.join("Scratch").exists());
        assert_eq!(
            first["builds"]["folder"],
            home.join("Scratch/builds").to_str().unwrap()
        );
        assert_eq!(
            first["temporary"]["folder"],
            home.join("Scratch/agent-tmp").to_str().unwrap()
        );
        let builds = add("Builds", &first["builds"]).unwrap();
        assert!(builds.made);
        for path in [&home.join("Scratch"), &builds.folder] {
            assert_eq!(rustix::fs::stat(path).unwrap().st_mode & 0o777, 0o700);
        }
        // The other offer was made before Scratch existed.
        fail(add("Temp", &first["temporary"]), "Choose the place again");
        let second = offers();
        add("Temp", &second["temporary"]).unwrap();
        assert_eq!(
            second["builds"]["folder"],
            home.join("Scratch/builds-2").to_str().unwrap()
        );
        // An older space may be ~/Scratch itself.
        store(&[]);
        let old = add("Scratch", &places(&home.join("Scratch"), "x").unwrap()[1]).unwrap();
        assert_eq!(old.folder, home.join("Scratch"));
        assert_eq!(
            offers()["builds"]["folder"],
            home.join("Scratch-spaces/builds").to_str().unwrap()
        );
        // A failed save leaves no empty folder behind.
        let offer = offers()["builds"].clone();
        fail(add("Scratch", &offer), "Another space has this name");
        assert!(!home.join("Scratch-spaces").exists());
        // Links, Git folders, protected folders and system folders.
        symlink(home.join("Scratch"), home.join("link")).unwrap();
        for path in ["/", "/usr", "/etc"] {
            assert!(places(Path::new(path), "x").is_err(), "{path}");
        }
        fs::create_dir_all(home.join(".config/workspace/sub")).unwrap();
        for path in ["link", ".config/workspace", ".config/workspace/sub"] {
            assert!(places(&home.join(path), "x").is_err(), "{path}");
        }
        let picked = places(&home, "Übung & more!").unwrap();
        assert_eq!(picked.len(), 1);
        assert_eq!(
            picked[0]["folder"],
            home.join("Scratch-spaces/bung-more").to_str().unwrap()
        );
    });
}

#[test]
fn timers() {
    in_home("sweep::tests::many::timers", || {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let home = settings::home();
        let a = add("A", &spaces::status().unwrap()["presets"]["builds"]).unwrap();
        let b = add("B", &spaces::status().unwrap()["presets"]["temporary"]).unwrap();
        let units = home.join(".config/systemd/user");
        let timer = |s: &Settings| units.join(format!("workspace-scratch-{}.timer", s.id));
        let calls = std::cell::RefCell::new(Vec::new());
        let save = |previous: &Settings, next: &Settings, ok: bool| {
            spaces::save_with(
                serde_json::from_value(json!({"previous":previous,"next":next})).unwrap(),
                |args: &[&str]| {
                    calls.borrow_mut().push(args.join(" "));
                    crate::check(ok || args[0] != "enable", "no session")
                },
            )
        };
        let on = |s: &Settings, interval| Settings {
            enabled: true,
            interval,
            ..s.clone()
        };
        let a = save(&a, &on(&a, 10), true).unwrap();
        let b2 = save(&b, &on(&b, 360), true).unwrap();
        assert!(fs::read_to_string(timer(&a)).unwrap().contains("=10min"));
        assert!(fs::read_to_string(timer(&b2)).unwrap().contains("=360min"));
        assert!(a.enabled && b2.enabled);
        let before = fs::read(timer(&a)).unwrap();
        calls.borrow_mut().clear();
        // A timer that does not start leaves this space off and the other one alone.
        assert!(save(&b2, &on(&b2, 60), false).is_err());
        assert!(!timer(&b2).exists());
        assert!(calls.borrow().iter().all(|c| !c.contains(&a.id)));
        assert_eq!(fs::read(timer(&a)).unwrap(), before);
        let now = Store::load().unwrap();
        assert!(now.get(&a.id).unwrap().enabled && !now.get(&b.id).unwrap().enabled);
        // A space that never deletes has no timer.
        let never = Settings {
            level: Level::Never,
            ..a.clone()
        };
        fail(save(&a, &never, true), "never deletes");
        let never = Settings {
            enabled: false,
            ..never
        };
        save(&a, &never, true).unwrap();
        assert!(!timer(&a).exists());
    });
}

#[test]
fn unmarked() {
    in_home("sweep::tests::many::unmarked", unmarked_cases);
}

fn unmarked_cases() {
    rustix::process::umask(Mode::from_raw_mode(0o077));
    let home = settings::home();
    let offer = spaces::status().unwrap()["presets"]["builds"].clone();
    let made = add("Builds", &offer).unwrap();
    let folder = made.folder.clone();
    let wish = |s: &Settings| Settings {
        level: Level::Untouched,
        ..s.clone()
    };

    // Folders that must never lose unmarked items.
    fs::create_dir(home.join("mine")).unwrap();
    let mine = add("Mine", &places(&home.join("mine"), "x").unwrap()[1]).unwrap();
    fail(change(&mine, &wish(&mine), true), "a folder it made");
    fail(
        change(
            &mine,
            &Settings {
                made: true,
                ..wish(&mine)
            },
            true,
        ),
        "The folder changed",
    );
    let drive = Settings {
        drive: Some(Default::default()),
        made: true,
        ..wish(&made)
    };
    fail(drive.check_values(), "a folder it made");
    for mode in [0o1700, 0o770, 0o1777, 0o702] {
        fs::set_permissions(&folder, Permissions::from_mode(mode)).unwrap();
        let error = change(&made, &wish(&made), true).unwrap_err().to_string();
        assert!(
            error.to_lowercase().contains("other users"),
            "{mode:o} {error}"
        );
    }
    fs::set_permissions(&folder, Permissions::from_mode(0o700)).unwrap();
    fs::write(folder.join("notes"), "").unwrap();
    fail(
        change(&made, &wish(&made), true),
        "already holds other things",
    );
    fs::remove_file(folder.join("notes")).unwrap();
    // A checkout in the folder itself or anywhere above it.
    for git in [folder.join(".git"), home.join(".git")] {
        fs::write(&git, "gitdir: /elsewhere").unwrap();
        fail(change(&made, &wish(&made), true), "Git checkout");
        fs::remove_file(git).unwrap();
    }
    fail(change(&made, &wish(&made), false), "Confirm");
    assert_eq!(
        Store::load().unwrap().get(&made.id).unwrap().level,
        Level::Marked
    );
    let cfg = change(&made, &wish(&made), true).unwrap();
    assert!(!cfg.enabled);
    let shorter = Settings {
        untouched: 10,
        ..cfg.clone()
    };
    fail(change(&cfg, &shorter, false), "Confirm");
    change(
        &cfg,
        &Settings {
            untouched: 360,
            ..cfg.clone()
        },
        false,
    )
    .unwrap();
    let saved = Store::load().unwrap().get(&cfg.id).unwrap().clone();
    let cfg = change(&saved, &cfg, true).unwrap();

    // Where reads are recorded once a day, unmarked items stay a day longer.
    let time = later() + 86400;
    // Everything here is old enough unless the loop says otherwise.
    let repo = home.join("repo");
    git(&home, &["init", "-q", "-b", "main", "repo"]);
    fs::write(repo.join("tracked"), "committed").unwrap();
    git(&repo, &["add", "tracked"]);
    git(&repo, &["commit", "-qm", "first"]);
    for name in ["clean", "dirty"] {
        let path = folder.join(name);
        git(
            &repo,
            &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
        );
    }
    fs::write(folder.join("dirty/tracked"), "unsaved").unwrap();
    fs::create_dir_all(folder.join("clone/.git")).unwrap();
    fs::create_dir_all(folder.join("old/deep")).unwrap();
    fs::write(folder.join("old/deep/output"), "").unwrap();
    fs::write(folder.join("old.txt"), "").unwrap();
    fs::write(folder.join("delete-me--marked"), "").unwrap();
    symlink(&repo, folder.join("link")).unwrap();
    fs::create_dir(folder.join("busy")).unwrap();
    fs::write(folder.join("busy/open"), "").unwrap();
    let open = File::open(folder.join("busy/open")).unwrap();
    let mut holder = Command::new("/usr/bin/sleep")
        .arg("60")
        .stdin(open)
        .spawn()
        .unwrap();
    fs::create_dir(folder.join("installed")).unwrap();
    fs::write(folder.join("installed/tool"), "").unwrap();
    fs::create_dir_all(home.join(".local/bin")).unwrap();
    symlink(folder.join("installed/tool"), home.join(".local/bin/tool")).unwrap();
    fs::create_dir(folder.join("server")).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(folder.join("server/control")).unwrap();
    fs::create_dir(folder.join("tmux-1000")).unwrap();
    fs::write(folder.join(".workspace-scratch-0123456789abcdef"), "").unwrap();

    let before = fs::read_dir(&folder).unwrap().count();
    // Nothing is an hour old yet, not even a file with an old date on it.
    age(&folder.join("old.txt"));
    let report = scan(&cfg, true).unwrap();
    assert_eq!(report.ready, 0, "{:?}", report.items);
    let preview = scan_at(&cfg, false, time).unwrap();
    assert_eq!((preview.ready, preview.kept), (5, 6), "{:?}", preview.items);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), before);
    let report = scan_at(&cfg, true, time).unwrap();
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert_eq!((report.ready, report.kept), (5, 6), "{:?}", report.items);
    for name in ["clean", "old", "old.txt", "delete-me--marked"] {
        assert!(!folder.join(name).exists(), "{name}");
    }
    assert!(!folder.join("link").is_symlink() && repo.join("tracked").exists());
    assert!(!repo.join(".git/worktrees/clean").exists());
    for name in [
        "dirty",
        "clone",
        "busy",
        "installed",
        "server",
        "tmux-1000",
        ".workspace-scratch-0123456789abcdef",
    ] {
        assert!(folder.join(name).exists(), "{name}");
    }

    // Part of an item in use can be marked on its own.
    fs::create_dir(folder.join("dirty/delete-me--part")).unwrap();
    // Reading a file counts as using it.
    fs::write(folder.join("read"), "data").unwrap();
    set_read_time(&folder.join("read"), time as i64 - 60);
    let report = scan_at(&cfg, true, time + 1).unwrap();
    assert!(folder.join("read").exists(), "{:?}", report.items);
    assert!(report
        .items
        .iter()
        .any(|(n, r)| n == "read" && r.contains("read this item")));
    assert!(!folder.join("dirty/delete-me--part").exists() && folder.join("dirty").exists());
    let report = scan_at(&cfg, true, time + 86400 + 7200).unwrap();
    assert_eq!(report.ready, 1, "{:?}", report.items);
    assert!(!folder.join("read").exists());

    // The folder stops being only for this.
    fs::write(folder.join("late"), "").unwrap();
    fs::write(folder.join(".git"), "gitdir: /elsewhere").unwrap();
    fail(scan_at(&cfg, true, later()), "Git checkout");
    fs::remove_file(folder.join(".git")).unwrap();
    fs::set_permissions(&folder, Permissions::from_mode(0o770)).unwrap();
    assert!(scan_at(&cfg, true, later()).is_err());
    fs::set_permissions(&folder, Permissions::from_mode(0o700)).unwrap();
    assert!(folder.join("late").exists());

    // Never: the preview still counts marks, cleanup only puts names back.
    let never = change(
        &cfg,
        &Settings {
            level: Level::Never,
            ..cfg.clone()
        },
        false,
    )
    .unwrap();
    fs::write(folder.join("delete-me--shown"), "").unwrap();
    let report = scan_at(&never, false, later()).unwrap();
    assert!(report
        .items
        .iter()
        .all(|(n, _)| n.starts_with("delete-me--")));
    assert_eq!(report.ready, 1, "{:?}", report.items);
    assert_eq!(scan_at(&never, true, later()).unwrap().ready, 0);
    assert!(folder.join("delete-me--shown").exists() && folder.join("late").exists());
    let root = directory(&folder).unwrap();
    let fd = child(&root, Path::new("late"), OFlags::PATH).unwrap();
    let stat = Cell::new(rustix::fs::stat(settings::config()).unwrap());
    let mut run = Run {
        cfg: &never,
        root: root.try_clone().unwrap(),
        own: HashSet::new(),
        original: stat,
        drive: None,
        shared: false,
        loose: true,
        forced: false,
        start: Instant::now(),
        cursor: Default::default(),
        visited: Cell::new(0),
        checked_at: now() as i64,
        cutoff: 0,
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
    run.open_journal().unwrap();
    let slot = run.prepare(&root, Path::new("late"), &fd, 0).unwrap();
    fs::rename(folder.join("late"), folder.join(slot)).unwrap();
    drop(run);
    assert!(scan(&never, false).unwrap().pending);
    assert!(scan(&never, true).unwrap().restored && folder.join("late").exists());
    // Things in the folder now were safe without a mark until now.
    fail(
        change(&never, &wish(&never), true),
        "already holds other things",
    );
}

fn set_read_time(path: &Path, time: i64) {
    use rustix::fs::{utimensat, Timespec, Timestamps, UTIME_OMIT};
    let times = Timestamps {
        last_access: Timespec {
            tv_sec: time,
            tv_nsec: 0,
        },
        last_modification: Timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
    };
    utimensat(rustix::fs::CWD, path, &times, AtFlags::empty()).unwrap();
}

#[test]
fn left_out() {
    in_home("sweep::tests::many::left_out", || {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let folder = settings::home().join("drive");
        let own = folder.join("builds");
        let deep = folder.join("work/scratch");
        for dir in [&own, &deep, &folder.join("work/rest")] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("delete-me--x"), "").unwrap();
        }
        let id = |p: &Path| file_id(&directory(p).unwrap()).unwrap();
        let root = directory(&folder).unwrap();
        let mut cfg = Settings {
            drive: Some(Default::default()),
            skip: [
                ("builds".into(), id(&own)),
                ("work/scratch".into(), id(&deep)),
            ]
            .into(),
            ..blank(&folder)
        };
        cfg.identity = cfg.id(&root).unwrap();
        let entries = ["1 0 8:2 / /mnt/disk rw - xfs /dev/disk rw"];
        cfg.drive = Some(drive::fixture(&cfg, &root, &entries).choices());
        let sweep = || {
            store(&[&cfg]);
            run_in(
                &cfg,
                true,
                &moment(later()),
                rustix::fs::stat(settings::config()).unwrap(),
                directory(&folder).unwrap(),
                Some(drive::fixture(&cfg, &root, &entries)),
            )
            .unwrap()
        };
        let report = sweep();
        assert_eq!((report.ready, report.skipped), (1, 0), "{:?}", report.items);
        assert!(own.join("delete-me--x").exists() && deep.join("delete-me--x").exists());
        // Renaming a space's folder does not hand it to the drive, and marking
        // a folder around it deletes nothing.
        fs::rename(&own, folder.join("other")).unwrap();
        fs::create_dir(folder.join("work/delete-me--all")).unwrap();
        fs::rename(&deep, folder.join("work/delete-me--all/moved")).unwrap();
        let report = sweep();
        assert_eq!((report.ready, report.kept), (0, 1), "{:?}", report.items);
        assert!(report.items[0].1.contains("Another scratch space"));
        assert!(folder.join("other/delete-me--x").exists());
        // Another folder at the old place stays out as well.
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("delete-me--new"), "").unwrap();
        assert_eq!(sweep().ready, 0);
        // Taking the space away leaves a whole folder switched off.
        fs::rename(folder.join("other"), &own).unwrap();
        let space = Settings {
            id: "own".into(),
            name: "Own".into(),
            folder: own.clone(),
            identity: id(&own),
            ..blank(&own)
        };
        store(&[&cfg, &space]);
        spaces::remove(space).unwrap();
        let left = only();
        assert_eq!(left.drive.unwrap()["builds"], "");
        assert_eq!(left.skip.len(), 1);
    });
}

/// Unmarked items wait in time that the computer was on, whatever its clock says.
#[test]
fn clock_jumps() {
    in_home("sweep::tests::many::clock_jumps", || {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let offer = spaces::status().unwrap()["presets"]["builds"].clone();
        let made = add("Builds", &offer).unwrap();
        let wish = Settings {
            level: Level::Untouched,
            ..made.clone()
        };
        let cfg = change(&made, &wish, true).unwrap();
        let folder = &cfg.folder;
        let start = Moment::now().unwrap();
        // The wait is one hour. Where reads come late it is a day longer.
        let flags = rustix::fs::statvfs(folder).unwrap().f_flag.bits();
        let wait = 3600 + read_delay(flags) as u64;
        let at = |boot: &str, up: u64, date: u64| Moment {
            boot: boot.into(),
            up,
            date: start.date + date,
        };
        let day = 86400;
        let run = |delete, now: &Moment| {
            let report = scan_when(&cfg, delete, now).unwrap();
            (report.ready, report.kept)
        };
        fs::write(folder.join("new"), "").unwrap();
        let outside = settings::home().join("outside");
        fs::write(&outside, "").unwrap();
        // The clock was wrong by two days when the first check runs, and later
        // it jumps another year.
        assert_eq!(run(true, &at("one", 500, 2 * day)), (0, 1));
        assert_eq!(run(true, &at("one", 560, 365 * day)), (0, 1));
        // A preview counts like any other check.
        assert_eq!(run(false, &at("one", 500 + wait - 1, 365 * day)), (0, 1));
        assert_eq!(run(false, &at("one", 500 + wait, 365 * day)), (1, 0));
        // An item that moves here with old dates waits from now on.
        age(&outside);
        fs::rename(&outside, folder.join("moved")).unwrap();
        assert_eq!(run(true, &at("one", 500 + wait, 365 * day)), (1, 1));
        assert!(!folder.join("new").exists() && folder.join("moved").exists());
        // After a restart the earlier time still counts. The time off does not.
        assert_eq!(run(true, &at("one", 1000 + wait, 366 * day)), (0, 1));
        assert_eq!(run(true, &at("two", 10, 400 * day)), (0, 1));
        assert_eq!(run(true, &at("two", wait - 501, 400 * day)), (0, 1));
        assert_eq!(run(true, &at("two", wait - 500, 400 * day)), (1, 0));
        // A change starts the wait again, also when the dates stay old.
        let file = folder.join("again");
        fs::write(&file, "").unwrap();
        assert_eq!(run(true, &at("two", 2 * wait, 400 * day)), (0, 1));
        fs::write(&file, "more").unwrap();
        age(&file);
        assert_eq!(run(true, &at("two", 4 * wait, 400 * day)), (0, 1));
        // Nobody can shorten the wait by damaging the file.
        let seen = settings::state().join(format!("seen-{}.json", cfg.id));
        fs::write(&seen, "{").unwrap();
        assert_eq!(run(true, &at("two", 9 * wait, 400 * day)), (0, 1));
        // Without a place to save, a preview still shows its list. A cleanup
        // keeps the item, and both say why.
        let state = settings::state();
        let later = at("two", 10 * wait, 400 * day);
        fs::set_permissions(&state, Permissions::from_mode(0o500)).unwrap();
        assert_eq!((run(false, &later), run(true, &later)), ((1, 0), (0, 1)));
        for delete in [false, true] {
            let text = scan_when(&cfg, delete, &later).unwrap().summary();
            assert!(text.contains("could not save"), "{text}");
        }
        fs::set_permissions(&state, Permissions::from_mode(0o700)).unwrap();
        assert!(file.exists());
        assert_eq!(run(true, &later), (1, 0));
        // The file forgets items that are gone.
        assert_eq!(run(true, &later), (0, 0));
        assert!(fs::read_to_string(&seen).unwrap().contains("\"seen\":{}"));
        // A file that is too large starts every wait again, and the result says so.
        fs::write(&file, "").unwrap();
        assert_eq!(run(true, &later), (0, 1));
        fs::write(&seen, vec![b' '; (4 << 20) + 1]).unwrap();
        let report = scan_when(&cfg, true, &at("two", 11 * wait, 400 * day)).unwrap();
        assert!(report.kept == 1 && report.summary().contains("too many unmarked items"));
    });
}

/// On every desktop some processes hide their open files. The kernel still tells.
#[test]
fn hidden_process() {
    in_home("sweep::tests::many::hidden_process", || {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        unsafe { libc::signal(libc::SIGIO, libc::SIG_IGN) };
        let offer = spaces::status().unwrap()["presets"]["builds"].clone();
        let made = add("Builds", &offer).unwrap();
        let wish = Settings {
            level: Level::Untouched,
            ..made.clone()
        };
        let cfg = change(&made, &wish, true).unwrap();
        fs::create_dir(cfg.folder.join("held")).unwrap();
        for name in ["held/deep", "free"] {
            fs::write(cfg.folder.join(name), "data").unwrap();
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.env("SCRATCH_TEST_OPEN", cfg.folder.join("held/deep"));
        let mut hidden = start_with(None, command);
        scan(&cfg, true).unwrap();
        let time = later() + 86400;
        let report = scan_at(&cfg, true, time).unwrap();
        drop(hidden.stdin.take());
        hidden.wait().unwrap();
        assert_eq!((report.ready, report.kept), (1, 1), "{:?}", report.items);
        assert!(report.inaccessible > 0 && cfg.folder.join("held/deep").exists());
        assert!(report.items.iter().any(|(_, reason)| reason == USED));
        assert_eq!(scan_at(&cfg, true, time).unwrap().ready, 1);
    });
}

/// The dialog says that everything stays, so a hidden name has to go back first.
#[test]
fn removed_after_interruption() {
    in_home("sweep::tests::many::removed_after_interruption", || {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let home = settings::home();
        for (name, held) in [("one", false), ("two", true), ("three", false)] {
            fs::create_dir(home.join(name)).unwrap();
            let space = add(name, &places(&home.join(name), name).unwrap()[1]).unwrap();
            let item = space.folder.join("delete-me--x");
            fs::write(&item, name).unwrap();
            let root = directory(&space.folder).unwrap();
            let original = rustix::fs::stat(settings::config()).unwrap();
            let moment = Moment::now().unwrap();
            let run = start(
                &space,
                true,
                &moment,
                original,
                directory(&space.folder).unwrap(),
                None,
            )
            .unwrap();
            let fd = child(&root, Path::new("delete-me--x"), OFlags::PATH).unwrap();
            let slot = run
                .prepare(&root, Path::new("delete-me--x"), &fd, 0)
                .unwrap();
            drop(run);
            let hidden = space.folder.join(slot);
            fs::rename(&item, &hidden).unwrap();
            if held {
                fs::write(&item, "another").unwrap();
            }
            if name == "three" {
                fs::rename(&space.folder, home.join("away")).unwrap();
            }
            let said = spaces::remove(space).unwrap();
            match name {
                "one" => assert!(said.is_none() && fs::read(&item).unwrap() == b"one"),
                "two" => {
                    assert!(said.unwrap().contains(".workspace-scratch-"));
                    assert_eq!(fs::read(&hidden).unwrap(), b"two");
                    assert_eq!(fs::read(&item).unwrap(), b"another");
                }
                _ => assert!(said.unwrap().contains("three")),
            }
            assert_eq!(Store::load().unwrap().entries.len(), 0);
        }
    });
}
