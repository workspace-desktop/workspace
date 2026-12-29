//! Marked items that stayed because of permissions or special files, and deleting an
//! item although the cleanup keeps it.
use super::repos::{commit, put, Fixture};
use super::used::{self, finish, ready, sandbox};
use super::*;
use std::os::unix::net::UnixListener;
use std::process::{Child, Stdio};

fn mode(path: &Path) -> u32 {
    rustix::fs::lstat(path).unwrap().st_mode & 0o7777
}

fn set(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn pipe(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let status = Command::new("/usr/bin/mkfifo").arg(path).status();
    assert!(status.unwrap().success());
}

/// A process with this file open. The shell opens a pipe for both directions.
fn holding(path: &Path) -> Child {
    let mut command = Command::new("/usr/bin/bash");
    command.args(["-c", "exec 7<>\"$1\"; echo ready; read x", "x"]);
    command.arg(path);
    ready(command)
}

impl Fixture {
    fn preview(&self) -> Report {
        scan_at(&self.cfg, false, now() + 7200).unwrap()
    }

    /// Why the item stays, and what the button for it would send.
    pub fn kept(&self, name: &str) -> (String, Option<Offer>) {
        found(&self.preview(), name)
    }

    fn target(&self, path: &str) -> Force {
        let st = rustix::fs::lstat(self.folder.join(path)).unwrap();
        self.wish(path, &state_of(&st))
    }

    fn wish(&self, path: &str, seen: &str) -> Force {
        Force {
            space: self.cfg.clone(),
            path: path.into(),
            seen: seen.into(),
        }
    }

    /// Press the button that the preview offers.
    pub fn press(&self, name: &str) -> Report {
        let offer = self.kept(name).1.expect(name);
        assert_eq!(offer.path, name);
        self.confirm(&offer)
    }

    pub fn confirm(&self, offer: &Offer) -> Report {
        let (original, root, drive) = super::super::ready(&self.cfg).unwrap();
        let target = self.wish(&offer.path, &offer.seen);
        force_in(&target, original, root, drive, &moment(now() + 7200)).unwrap()
    }
}

fn found(report: &Report, name: &str) -> (String, Option<Offer>) {
    assert_eq!(report.items.len(), report.force.len());
    let at = report.items.iter().position(|(item, _)| item == name);
    let at = at.unwrap_or_else(|| panic!("{name}: {:?}", report.items));
    (report.items[at].1.clone(), report.force[at].clone())
}

fn refused(report: &Report, part: &str) {
    assert_eq!((report.ready, report.kept), (0, 1), "{:?}", report.items);
    let (_, reason) = &report.items[0];
    assert!(reason.contains(part), "{part}: {reason}");
}

/// A tree with read-only folders, the top one too.
fn read_only_tree(top: &Path) {
    for file in ["a/b/file", "a/file", "a/empty/x", "file"] {
        put(&top.join(file), "data");
    }
    fs::remove_file(top.join("a/empty/x")).unwrap();
    for dir in ["a/b", "a/empty", "a", ""] {
        set(&top.join(dir), 0o555);
    }
}

#[test]
fn read_only_folders() {
    in_home("sweep::tests::stuck::read_only_folders", || {
        let f = Fixture::new();
        let tree = f.folder.join("delete-me--tree");
        read_only_tree(&tree);
        let before = rustix::fs::stat(tree.join("a/b")).unwrap();
        let report = f.preview();
        assert_eq!(report.ready, 1, "{:?}", report.items);
        assert_eq!(report.force, [None]);
        let after = rustix::fs::stat(tree.join("a/b")).unwrap();
        assert_eq!(state_of(&before), state_of(&after));
        assert_eq!((mode(&tree), mode(&tree.join("a/b"))), (0o555, 0o555));
        // What still changes stays, and its folders keep their mode.
        assert_eq!(scan(&f.cfg, true).unwrap().kept, 1);
        assert_eq!((mode(&tree), mode(&tree.join("a/b"))), (0o555, 0o555));
        assert_eq!(f.clean().ready, 1);
        assert!(!tree.exists());

        // The folder around the item is not marked.
        let outer = f.folder.join("project");
        put(&outer.join("delete-me--x/file"), "data");
        set(&outer, 0o555);
        let (reason, offer) = f.kept("project/delete-me--x");
        assert!(reason.contains("Cannot write to this folder."), "{reason}");
        assert_eq!(offer, None);
        assert_eq!(f.clean().ready, 0);
        assert!(outer.join("delete-me--x/file").exists() && mode(&outer) == 0o555);
        set(&outer, 0o755);
        assert_eq!(f.clean().ready, 1);

        // Nobody can check a folder without rights.
        let closed = f.folder.join("delete-me--closed");
        put(&closed.join("in/file"), "data");
        for rights in [0o000, 0o600, 0o300] {
            set(&closed.join("in"), rights);
            let report = f.clean();
            assert_eq!((report.kept, report.skipped), (1, 1));
            let (reason, offer) = f.kept("delete-me--closed");
            assert_eq!(reason, UNREADABLE);
            assert!(offer.is_some_and(|o| o.partial && !o.git));
            assert_eq!(mode(&closed.join("in")), rights);
        }
    });
}

#[test]
fn unmarked_items_keep_their_rules() {
    const NAME: &str = "sweep::tests::stuck::unmarked_items_keep_their_rules";
    in_home(NAME, || {
        let mut f = Fixture::new();
        f.cfg.level = Level::Untouched;
        store(&[&f.cfg]);
        put(&f.folder.join("plain/file"), "data");
        put(&f.folder.join("fixed/in/file"), "data");
        set(&f.folder.join("fixed/in"), 0o555);
        pipe(&f.folder.join("pipe/one"));
        let sweep = |days: u64| {
            run_in(
                &f.cfg,
                true,
                &moment(now() + days * 86400),
                rustix::fs::stat(settings::config()).unwrap(),
                directory(&f.folder).unwrap(),
                None,
            )
            .unwrap()
        };
        assert_eq!(sweep(0).ready, 0);
        let report = sweep(3);
        assert_eq!((report.ready, report.kept), (1, 2), "{:?}", report.items);
        for (name, wanted) in [("fixed", "Cannot write to this folder."), ("pipe", PIPE)] {
            let (reason, offer) = found(&report, name);
            assert!(reason.contains(wanted), "{name}: {reason}");
            assert_eq!(offer, None);
        }
    });
}

/// The power can go after each step of a read-only tree.
#[test]
fn interrupted_read_only_tree() {
    const NAME: &str = "sweep::tests::stuck::interrupted_read_only_tree";
    in_home(NAME, || {
        let f = Fixture::new();
        let marked = f.folder.join("delete-me--tree");
        for forced in [false, true] {
            let mut cuts = 0;
            loop {
                read_only_tree(&marked);
                if forced {
                    set(&marked.join("a/empty"), 0o000);
                }
                if forced {
                    // Simulate the access that the check granted just before the claim.
                    set(&marked.join("a/empty"), 0o700);
                    set(&marked, 0o700);
                }
                if f.cut(&marked, cuts, forced) {
                    break;
                }
                assert!(marked.exists(), "{cuts}");
                let report = match f.kept("delete-me--tree").1 {
                    Some(_) => f.press("delete-me--tree"),
                    None => f.clean(),
                };
                assert_eq!(report.ready, 1, "{cuts}: {:?}", report.items);
                assert!(!marked.exists(), "{cuts}");
                cuts += 1;
            }
            assert!(cuts > 6, "{cuts}");
        }
    });
}

#[test]
fn pipes_and_sockets() {
    in_home("sweep::tests::stuck::pipes_and_sockets", || {
        let f = Fixture::new();
        let folder = |name: &str| f.folder.join(format!("delete-me--{name}"));
        pipe(&folder("top"));
        pipe(&folder("tree").join("deep/one"));
        let open = folder("open").join("one");
        pipe(&open);
        // A cache tag that waits for a reader. Looking at it must not wake the writer.
        let tag = folder("tag").join("CACHEDIR.TAG");
        pipe(&tag);
        let mut writer = Command::new("/usr/bin/bash")
            .args(["-c", "echo x > \"$1\"", "x"])
            .arg(&tag)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Git would wait for this one.
        let repo = f.clone("repo", &[]);
        fs::remove_file(repo.join(".gitignore")).unwrap();
        pipe(&repo.join(".gitignore"));
        f.mark("repo");
        let live = folder("live").join("socket");
        fs::create_dir(folder("live")).unwrap();
        let listener = UnixListener::bind(&live).unwrap();
        listener.set_nonblocking(true).unwrap();
        fs::create_dir(folder("dead")).unwrap();
        drop(UnixListener::bind(folder("dead").join("socket")).unwrap());

        let child = holding(&open);
        let preview = f.preview();
        std::thread::sleep(Duration::from_millis(100));
        let report = f.clean();
        assert!(writer.try_wait().unwrap().is_none());
        writer.kill().unwrap();
        writer.wait().unwrap();
        finish(child);
        assert_eq!(report.items, preview.items);
        assert_eq!((report.ready, report.kept), (0, 7), "{:?}", report.items);
        for (name, wanted, offered) in [
            ("top", PIPE, false),
            ("tree", PIPE, false),
            ("tag", PIPE, false),
            ("open", USED, false),
            ("live", SPECIAL, false),
            ("dead", SPECIAL, false),
            ("repo", PIPE, false),
        ] {
            let (reason, offer) = found(&report, &format!("delete-me--{name}"));
            assert_eq!((&*reason, offer.is_some()), (wanted, offered), "{name}");
            assert!(folder(name).exists());
        }
        // The program with the socket saw no connection.
        let error = listener.accept().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::WouldBlock);
        drop(listener);
        for (name, reason) in [
            ("live", SPECIAL),
            ("dead", SPECIAL),
            ("repo", PIPE),
            ("tree", PIPE),
        ] {
            refused(
                &force(&f.target(&format!("delete-me--{name}"))).unwrap(),
                reason,
            );
            assert!(folder(name).exists());
        }
        assert_eq!(f.clean().ready, 0);
    });
}

/// Every reason that the user can overrule.
#[test]
fn forced_items_go() {
    in_home("sweep::tests::stuck::forced_items_go", || {
        let f = Fixture::new();
        commit(&f.clone("commits", &[]), "mine");
        put(&f.clone("changed", &[]).join("tracked"), "unsaved");
        put(&f.clone("untracked", &[]).join("other"), "unsaved");
        put(&f.clone("below/deep", &[]).join(".env"), "KEY=1");
        fs::create_dir_all(f.folder.join("broken/.git")).unwrap();
        put(&f.folder.join("broken/file"), "payload");
        let tree = f.worktree("tree");
        put(&tree.join("tracked"), "unsaved");
        put(&f.folder.join("closed/in/deep/file"), "data");
        put(&f.folder.join("top/file"), "data");
        let names = [
            ("commits", true),
            ("changed", true),
            ("untracked", true),
            ("below", true),
            ("broken", true),
            ("tree", true),
            ("closed", false),
            ("top", false),
        ];
        // An empty directory can take no blocks on some filesystems.
        for (name, _) in names {
            put(&f.folder.join(name).join("size.log"), &"x".repeat(8192));
        }
        let marked: Vec<_> = names.iter().map(|(name, _)| f.mark(name)).collect();
        set(&marked[6].join("in/deep"), 0o000);
        set(&marked[6].join("in"), 0o000);
        set(&marked[7], 0o000);
        let preview = f.preview();
        assert_eq!(preview.kept as usize, names.len(), "{:?}", preview.items);
        for ((name, git), path) in names.iter().zip(&marked) {
            let name = format!("delete-me--{name}");
            let (reason, offer) = found(&preview, &name);
            let offer = offer.unwrap_or_else(|| panic!("{name}: {reason}"));
            assert_eq!(offer.git, *git, "{name}: {reason}");
            assert_eq!(offer.partial, reason == UNREADABLE, "{name}");
            assert!(offer.bytes > 0 || offer.partial, "{name}");
            let report = f.confirm(&offer);
            assert_eq!(report.ready, 1, "{:?}", report.items);
            assert_eq!(report.skipped, 0);
            assert_eq!(report.items.len(), 1);
            assert!(!path.exists() && report.freed > 0, "{name}");
        }
        // Git still knows the worktree, so its commits stay until somebody prunes it.
        assert!(f.home.join("repo/.git/worktrees/tree").exists());
        assert_eq!(f.preview().ready + f.preview().kept, 0);

        // An item that only waits has no button or override.
        put(&f.folder.join("delete-me--new/file"), "data");
        let recent = scan(&f.cfg, false).unwrap();
        let (reason, offer) = found(&recent, "delete-me--new");
        assert_eq!((&*reason, offer), (RECENT, None));
        put(&f.folder.join("delete-me--other"), "data");
        let report = force(&f.target("delete-me--new")).unwrap();
        refused(&report, AGAIN);
        assert!(f.folder.join("delete-me--new/file").exists());
        // Nothing else goes.
        assert!(f.folder.join("delete-me--other").exists());
    });
}

#[test]
fn preview_pages() {
    in_home("sweep::tests::stuck::preview_pages", || {
        let f = Fixture::new();
        for i in 0..=PAGE_SIZE {
            let path = f.folder.join(format!("delete-me--{i}"));
            put(&path.join("file"), "data");
            set(&path, 0o000);
        }
        // The real preview clock must be past the last file's timestamp.
        std::thread::sleep(Duration::from_millis(2100));
        let first = preview(&f.cfg, 0).unwrap();
        let last = preview(&f.cfg, 1).unwrap();
        assert_eq!((first.items.len(), last.items.len()), (PAGE_SIZE, 1));
        assert_eq!(first.kept, last.kept);
        assert_eq!(last.offset, PAGE_SIZE as u64);
        assert!(!first.items.contains(&last.items[0]));
        let offer = last.force[0].as_ref().unwrap();
        assert_eq!(offer.path, last.items[0].0);
        assert!(offer.partial && !offer.git);
        assert!(preview(&f.cfg, u64::MAX).unwrap().items.is_empty());
        assert_eq!(f.confirm(offer).ready, 1);
        assert!(!f.folder.join(&offer.path).exists());
        assert_eq!(preview(&f.cfg, 0).unwrap().items, first.items);
    });
}

#[test]
fn save_after_the_last_check() {
    in_home("sweep::tests::stuck::save_after_the_last_check", || {
        let f = Fixture::new();
        let repo = f.clone("project", &[]);
        put(&repo.join("deep/file"), "unpublished");
        let top = f.mark("project");
        let file = top.join("deep/file");
        let late = file.clone();
        BEFORE_CLAIM.set(Some(Box::new(move || {
            fs::write(late, "saved during deletion").unwrap()
        })));
        refused(&f.press("delete-me--project"), CHANGED);
        assert_eq!(fs::read_to_string(file).unwrap(), "saved during deletion");
        assert!(top.join(".git/HEAD").exists() && top.join("tracked").exists());
        assert!(!pending(&f.cfg).unwrap());
        assert_eq!(f.press("delete-me--project").ready, 1);
    });
}

#[test]
fn save_during_recursive_deletion() {
    in_home(
        "sweep::tests::stuck::save_during_recursive_deletion",
        || {
            let f = Fixture::new();
            let name = Path::new("delete-me--tree");
            let top = f.folder.join(name);
            let file = top.join("file");
            put(&file, "kept");
            let alias = f.home.join("alias");
            fs::hard_link(&file, &alias).unwrap();
            std::thread::sleep(Duration::from_millis(2100));
            let mut run = f.run();
            run.checked_at = now() as i64;
            run.cutoff = i64::MAX;
            run.forced = true;
            let dir = directory(&top).unwrap();
            let mut item = Item::default();
            run.inspect(&dir, &mut item).unwrap();
            assert!(item.why.is_none());
            // The other name still works after claiming the whole folder.
            let claimed = Path::new("claimed");
            fs::rename(&top, f.folder.join(claimed)).unwrap();
            fs::write(&alias, "edit").unwrap();
            fs::remove_file(&alias).unwrap();
            let err = run
                .erase_child(&dir, claimed, Path::new("file"), 0)
                .unwrap_err();
            assert_eq!(err.to_string(), CHANGED);
            assert_eq!(
                fs::read_to_string(f.folder.join("claimed/file")).unwrap(),
                "edit"
            );
        },
    );
}

/// The end of the wait falls between what is there now and what comes next.
fn wait_from_here(f: &Fixture) -> u64 {
    let end = now() + 1 + u64::from(f.cfg.untouched) * 60;
    std::thread::sleep(Duration::from_millis(2100));
    end
}

#[test]
fn links_elsewhere_do_not_start_the_wait() {
    const NAME: &str = "sweep::tests::stuck::links_elsewhere_do_not_start_the_wait";
    in_home(NAME, || {
        let f = Fixture::new();
        for name in ["linked", "written", "delete-me--top"] {
            let file = match name {
                "delete-me--top" => f.folder.join(name),
                _ => f.folder.join(format!("delete-me--{name}/file")),
            };
            put(&file, "data");
            fs::hard_link(file, f.home.join(name)).unwrap();
        }
        let end = wait_from_here(&f);
        for name in ["linked", "written"] {
            fs::hard_link(f.home.join(name), f.home.join(format!("{name}-2"))).unwrap();
        }
        fs::write(f.home.join("written"), "more").unwrap();
        // Marking changes nothing else in a single file.
        let top = f.folder.join("delete-me--top");
        fs::rename(&top, f.folder.join("top")).unwrap();
        fs::rename(f.folder.join("top"), &top).unwrap();
        let report = scan_at(&f.cfg, true, end).unwrap();
        assert_eq!(found(&report, "delete-me--linked").0, "");
        assert_eq!(found(&report, "delete-me--written").0, RECENT);
        assert_eq!(found(&report, "delete-me--top").0, RECENT);
    });
}

#[test]
fn own_changes_do_not_start_the_wait() {
    const NAME: &str = "sweep::tests::stuck::own_changes_do_not_start_the_wait";
    in_home(NAME, || {
        let f = Fixture::new();
        let repo = f.clone("project", &[]);
        super::repos::commit(&repo, "mine");
        // Two names for one file, and the first one goes before the time ends.
        put(&repo.join("deep/one"), "data");
        fs::create_dir(repo.join("deeper")).unwrap();
        fs::hard_link(repo.join("deep/one"), repo.join("deeper/two")).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "links"]);
        let closed = f.folder.join("delete-me--closed");
        put(&closed.join("sub/file"), "data");
        set(&closed.join("sub"), 0o000);
        let top = f.mark("project");
        let end = wait_from_here(&f);
        let state = |name: &str| found(&scan_at(&f.cfg, false, end).unwrap(), name);
        let (reason, offer) = state("delete-me--project");
        assert!(reason.contains("no remote has") && offer.is_some());

        // The time ends in the middle, with one name of the file left or with none.
        let names = || ["deep/one", "deeper/two"].map(|name| top.join(name).exists());
        while names() == [true, true] {
            assert!(!f.cut(&top, 2, true));
        }
        assert_ne!(names(), [false, false]);
        assert_eq!(state("delete-me--project").0, reason);
        assert!(state("delete-me--project").1.is_some());
        // A new mark is not from the cleanup.
        fs::rename(&top, f.folder.join("project")).unwrap();
        f.mark("project");
        assert_eq!(state("delete-me--project").0, RECENT);

        // A program opens the file after the cleanup opened the folder.
        let offer = state("delete-me--closed").1.unwrap();
        let program = std::rc::Rc::new(Cell::new(None));
        let (late, file) = (program.clone(), closed.join("sub/file"));
        BEFORE_CLAIM.set(Some(Box::new(move || late.set(Some(holding(&file))))));
        refused(&f.confirm(&offer), USED);
        finish(program.take().unwrap());
        assert!(closed.join("sub/file").exists());
        assert_eq!(scan_at(&f.cfg, true, end).unwrap().ready, 1);
        assert!(!closed.exists());
    });
}

/// The user marks one name of a file while another one is in an item that goes.
#[test]
fn new_marks_on_other_names_wait() {
    const NAME: &str = "sweep::tests::stuck::new_marks_on_other_names_wait";
    in_home(NAME, || {
        let f = Fixture::new();
        // Nobody knows the order of the listing.
        let names = 0..12;
        for i in names.clone() {
            let file = f.folder.join(format!("delete-me--old{i}/file"));
            put(&file, "data");
            // Both names in the item have to go, although the file changed.
            fs::hard_link(&file, file.with_file_name("second")).unwrap();
            fs::hard_link(&file, f.folder.join(format!("new{i}"))).unwrap();
        }
        let end = wait_from_here(&f);
        for i in names.clone() {
            f.mark(&format!("new{i}"));
        }
        for old in [12, 0] {
            let report = scan_at(&f.cfg, true, end).unwrap();
            assert_eq!((report.ready, report.kept), (old, 12), "{:?}", report.items);
            for i in names.clone() {
                assert_eq!(found(&report, &format!("delete-me--new{i}")).0, RECENT);
            }
        }
        // They go when their own wait is over.
        assert_eq!(scan_at(&f.cfg, true, now() + 7200).unwrap().ready, 12);

        // The third name of an old file, which the user can mark at any time.
        for (name, marked, stops) in [
            ("early", true, false),
            ("never", false, false),
            ("back", true, true),
            ("calm", false, true),
            ("symlink", true, false),
        ] {
            let folder = f.folder.join(format!("delete-me--{name}"));
            put(&folder.join("one"), "data");
            if name == "symlink" {
                fs::remove_file(folder.join("one")).unwrap();
                std::os::unix::fs::symlink("nowhere", folder.join("one")).unwrap();
            }
            let third = f.home.join(name);
            for other in [&folder.join("two"), &third] {
                fs::hard_link(folder.join("one"), other).unwrap();
            }
            let mark = || {
                std::thread::sleep(Duration::from_millis(20));
                let to = third.with_extension("marked");
                fs::rename(&third, if marked { &to } else { &third }).unwrap();
                rustix::fs::lstat(if marked { &to } else { &third }).unwrap()
            };
            let mut run = f.run();
            // Only what the cleanup itself changed is old here.
            run.old = 0;
            run.own(&rustix::fs::lstat(&third).unwrap());
            let dir = directory(&folder).unwrap();
            let claim = |run: &mut Run, file: &str| {
                let fd = child(&dir, Path::new(file), OFlags::PATH).unwrap();
                let before = rustix::fs::fstat(&fd).unwrap();
                let path = Path::new(folder.file_name().unwrap()).join(file);
                run.claim(&dir, &path, &fd, &before, 0, None).is_ok()
            };
            assert!(claim(&mut run, "one"));
            run.clear_journal().unwrap();
            if stops {
                // The file itself is too new to go, so its name goes back.
                run.cutoff = 1;
                assert!(!claim(&mut run, "two"));
                mark();
                run.restore().map_err(Error::from).unwrap();
                assert!(folder.join("two").exists());
            } else {
                mark();
                assert!(claim(&mut run, "two"));
            }
            run.next_item();
            let path = if marked {
                third.with_extension("marked")
            } else {
                third.clone()
            };
            let st = rustix::fs::lstat(path).unwrap();
            assert_eq!(run.own_change(&st), !marked, "{name}");
        }

        // A deletion that stops puts the name back, in the same run or in the next one.
        for (name, forced, later) in [
            ("same", false, false),
            ("next", false, true),
            ("forced", true, false),
        ] {
            let folder = f.folder.join(format!("delete-me--{name}"));
            put(&folder.join("file"), "data");
            let other = f.home.join(name);
            fs::hard_link(folder.join("file"), &other).unwrap();
            let mut run = f.run();
            // The file is new, so it stays unless somebody forces it.
            let cutoff = if forced { i64::MAX } else { 1 };
            (run.cutoff, run.old, run.forced) = (cutoff, 1, forced);
            let dir = directory(&folder).unwrap();
            let fd = child(&dir, Path::new("file"), OFlags::PATH).unwrap();
            let before = rustix::fs::fstat(&fd).unwrap();
            let path = Path::new(folder.file_name().unwrap()).join("file");
            let gone = run.claim(&dir, &path, &fd, &before, 0, None).is_ok();
            assert_eq!(gone, forced);
            assert!(!folder.join("file").exists());
            if later {
                drop(run);
                // The other runs here are two hours ahead, and then the file is old.
                let config = rustix::fs::stat(settings::config()).unwrap();
                let root = directory(&f.folder).unwrap();
                run = start(&f.cfg, true, &Moment::now().unwrap(), config, root, None).unwrap();
            } else if forced {
                run.remember();
            } else {
                run.restore().map_err(Error::from).unwrap();
            }
            assert_eq!(folder.join("file").exists(), !forced);
            run.next_item();
            let st = rustix::fs::stat(&other).unwrap();
            assert!(!run.own_change(&st), "{name}");
            let list = settings::state().join(format!("changed-{}", f.cfg.identity));
            let list = fs::read_to_string(list).unwrap();
            assert!(
                !list.contains(&format!(",{}]", st.st_ino)),
                "{name}: {list}"
            );
        }
    });
}

#[test]
fn list_of_own_changes() {
    in_home("sweep::tests::stuck::list_of_own_changes", || {
        let f = Fixture::new();
        let top = f.folder.join("delete-me--file");
        put(&top, "data");
        let st = rustix::fs::stat(&top).unwrap();
        let (file, at) = (
            (st.st_dev, st.st_ino),
            (st.st_mtime, st.st_mtime_nsec, st.st_ctime, st.st_ctime_nsec),
        );
        let list = settings::state().join(format!("changed-{}", f.cfg.identity));
        let known = |text: Value| {
            fs::write(&list, text.to_string()).unwrap();
            let mut run = f.run();
            run.changed.borrow_mut().clear();
            run.cutoff = 0;
            run.recall();
            run
        };
        let run = f.run();
        run.own(&st);
        run.remember();
        let saved: Value = serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
        assert_eq!(saved, json!([[file, at]]));
        // A preview with an offer for this file has to come two seconds later.
        preview(&f.cfg, 0).unwrap();
        assert!(now() as i64 >= st.st_ctime + 2);
        // The next one does not wait, and neither does one after the clock went back or with
        // a damaged list.
        for date in [st.st_ctime, st.st_ctime + 7200, -1, i64::MIN, i64::MAX] {
            known(json!([[file, (0, 0, date, 0)]]));
            let began = Instant::now();
            preview(&f.cfg, 0).unwrap();
            assert!(began.elapsed().as_millis() < 1000);
        }
        // Before, the list had only the inode.
        assert!(!known(json!([[st.st_ino, at]])).own_change(&st));
        let run = known(saved);
        assert!(run.own_change(&st));
        for change in [
            |st: &mut Stat| st.st_dev += 1,
            |st: &mut Stat| st.st_mtime -= 1,
            |st: &mut Stat| st.st_ctime_nsec += 1,
        ] {
            let mut other = st;
            change(&mut other);
            assert!(!run.own_change(&other));
        }

        // The entry goes with the last name, because a new file can get the inode.
        fs::hard_link(&top, f.folder.join("delete-me--link")).unwrap();
        let fd = File::open(&top).unwrap();
        for left in [1, 0] {
            let before = rustix::fs::fstat(&fd).unwrap();
            let name = ["delete-me--link", "delete-me--file"][left];
            fs::remove_file(f.folder.join(name)).unwrap();
            run.record_links(&fd, &before).unwrap();
            let now = rustix::fs::fstat(&fd).unwrap();
            assert_eq!(run.changed.borrow().len(), left);
            assert_eq!(run.own_change(&now), left == 1);
        }
    });
}

#[test]
fn late_head_preserves_submodules() {
    in_home(
        "sweep::tests::stuck::late_head_preserves_submodules",
        || {
            let f = Fixture::new();
            let cache = f.folder.join("delete-me--cache");
            put(
                &cache.join("CACHEDIR.TAG"),
                "Signature: 8a477f597d28d172789f06886806bc55",
            );
            git(&cache, &["init", "-q", "--bare", "--template=", "git/db"]);
            let db = cache.join("git/db");
            git(&db, &["init", "-q", "--bare", "--template=", "modules/sub"]);
            let saved = db.join("modules/sub/HEAD");
            let before = fs::read(&saved).unwrap();
            let head = db.join("HEAD");
            BEFORE_CLAIM.set(Some(Box::new(move || {
                File::open(head)
                    .unwrap()
                    .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(now() + 7200))
                    .unwrap();
            })));
            refused(&f.clean(), RECENT);
            assert_eq!(fs::read(saved).unwrap(), before);
        },
    );
}

#[test]
fn repository_at_the_cache_root() {
    in_home("sweep::tests::stuck::repository_at_the_cache_root", || {
        let f = Fixture::new();
        let cache = f.folder.join("delete-me--cache");
        put(
            &cache.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55",
        );
        git(
            &cache,
            &[
                "clone",
                "-q",
                "--bare",
                f.home.join("origin").to_str().unwrap(),
                "git/db",
            ],
        );
        let db = cache.join("git/db");
        put(&db.join("index.lock"), "");
        assert_eq!(f.clean().ready, 0);
        fs::remove_file(db.join("index.lock")).unwrap();
        git(
            &db,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                f.home.join("outside").to_str().unwrap(),
            ],
        );
        assert_eq!(f.kept("delete-me--cache").1, None);
        assert_eq!(f.clean().ready, 0);
        assert!(db.join("worktrees").exists());
    });
}

#[test]
fn refused_access_change_preserves_other_readers() {
    const NAME: &str = "sweep::tests::stuck::refused_access_change_preserves_other_readers";
    in_home(NAME, || {
        let f = Fixture::new();
        let folder = f.folder.join("delete-me--shared/in");
        pipe(&folder.join("pipe"));
        set(&folder, 0o055);
        refused(&f.press("delete-me--shared"), PIPE);
        assert_eq!(mode(&folder), 0o755);
        assert!(folder.join("pipe").exists());
    });
}

/// Reasons that protect others and the system.
#[test]
fn forced_items_stay() {
    in_home("sweep::tests::stuck::forced_items_stay", || {
        let mut f = Fixture::new();
        let top = f.folder.join("delete-me--x");
        let file = top.join("in/file");
        put(&file, "data");
        set(&top.join("in"), 0o700);
        set(&top, 0o755);
        let name = "delete-me--x";
        let try_it = |part: &str| {
            let (reason, offer) = f.kept(name);
            assert_eq!(offer, None, "{reason}");
            refused(&force(&f.target(name)).unwrap(), part);
            assert!(file.exists());
            assert_eq!((mode(&top), mode(&top.join("in"))), (0o755, 0o700));
        };

        let child = holding(&file);
        try_it(USED);
        finish(child);

        let bin = f.home.join(".local/bin");
        fs::create_dir_all(&bin).unwrap();
        symlink(&file, bin.join("tool")).unwrap();
        try_it("An installed command or service refers to it.");
        fs::remove_file(bin.join("tool")).unwrap();

        if let Some(child) = sandbox(&[(&top.join("in"), "/run/in")], &[]) {
            try_it("A sandbox or container has this folder mounted.");
            finish(child);
        }

        // A permission warning never lets us remove a folder others can write to.
        set(&top.join("in"), 0o777);
        assert_eq!(f.kept(name), (OPEN.into(), None));
        refused(&force(&f.target(name)).unwrap(), OPEN);
        // Something that nobody may read hides the file in use from the preview.
        set(&top.join("in"), 0o700);
        let child = holding(&file);
        set(&top.join("in"), 0o000);
        assert_eq!(f.kept(name).0, UNREADABLE);
        refused(&f.press(name), USED);
        finish(child);
        // The folder that only the check had to open stays open.
        assert_eq!((mode(&top), mode(&top.join("in"))), (0o755, 0o700));

        // A change between the check and the deletion.
        let late = file.clone();
        set(&top.join("in"), 0o000);
        LONG_CHECK.set(Some(Box::new(move || fs::write(late, "new").unwrap())));
        refused(&f.press(name), CHANGED);
        assert!(file.exists() && mode(&top) == 0o755);
        set(&top.join("in"), 0o000);
        assert_eq!(f.press(name).ready, 1);

        // Git may have a checkout outside this folder, or an operation in progress.
        let clone = f.clone("linked", &[]);
        let other = f.home.join("worktree");
        git(
            &clone,
            &["worktree", "add", "-q", "--detach", other.to_str().unwrap()],
        );
        f.mark("linked");
        let locked = f.clone("locked", &[]);
        put(&locked.join(".git/index.lock"), "");
        f.mark("locked");
        git(&f.folder, &["init", "-q", "--bare", "delete-me--bare"]);
        put(&f.folder.join("delete-me--bare/index.lock"), "");
        for name in ["delete-me--linked", "delete-me--locked", "delete-me--bare"] {
            let (reason, offer) = f.kept(name);
            assert!(offer.is_none(), "{name}: {reason}");
            assert_eq!(force(&f.target(name)).unwrap().ready, 0);
            assert!(f.folder.join(name).exists());
        }
        let hidden = f.clone("hidden", &[]);
        put(&hidden.join(".git/index.lock"), "");
        set(&hidden.join(".git"), 0o000);
        let hidden = f.mark("hidden");
        refused(&f.press("delete-me--hidden"), "Git is using");
        assert!(hidden.join(".git/index.lock").exists());
        let checkout = f.worktree("checkout");
        put(
            &f.home.join("repo/.git/worktrees/checkout/locked"),
            "in use",
        );
        set(&checkout, 0o000);
        let checkout = f.mark("checkout");
        refused(&f.press("delete-me--checkout"), "Git is using");
        assert!(checkout.exists());
        set(&checkout, 0o700);
        put(
            &checkout.join(".git"),
            "gitdir: ../../repo/.git/worktrees/checkout\n",
        );
        assert!(f.kept("delete-me--checkout").1.is_none());
        refused(&force(&f.target("delete-me--checkout")).unwrap(), AGAIN);
        assert!(checkout.exists());
        let cache = f.folder.join("cache");
        put(
            &cache.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55",
        );
        let cached = f.clone("cache/git/checkouts/project", &[]);
        git(
            &cached,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                f.home.join("outside").to_str().unwrap(),
            ],
        );
        put(&cache.join("closed/file"), "data");
        set(&cache.join("closed"), 0o000);
        let marked = f.mark("cache");
        assert!(f.kept("delete-me--cache").1.is_none());
        assert_eq!(force(&f.target("delete-me--cache")).unwrap().ready, 0);
        assert!(marked.join("git/checkouts/project/.git/worktrees").exists());
        set(&marked.join("closed"), 0o700);
        // A whole project.
        let projects = f.home.join("Projects");
        fs::create_dir(&projects).unwrap();
        f.cfg = blank(&projects);
        f.cfg.identity = file_id(&directory(&projects).unwrap()).unwrap();
        f.folder = projects;
        store(&[&f.cfg]);
        put(&f.folder.join("delete-me--p/.git/x"), "data");
        let (reason, offer) = f.kept("delete-me--p");
        assert_eq!(offer, None, "{reason}");
        let report = force(&f.target("delete-me--p")).unwrap();
        refused(&report, "Only you can remove a whole project.");
        assert!(f.folder.join("delete-me--p/.git/x").exists());
    });
}

#[test]
fn private_group_permissions() {
    in_home("sweep::tests::stuck::private_group_permissions", || {
        let f = Fixture::new();
        let name = "delete-me--closed";
        let top = f.folder.join(name);
        put(&top.join("file"), "data");
        set(&top, 0o775);
        let fd = directory(&top).unwrap();
        // A shared primary group must stay protected even without an ACL.
        let private = settings::private_dir(&fd, &rustix::fs::fstat(&fd).unwrap());
        for mode_bits in [0o375, 0o675, 0o275, 0o075] {
            set(&top, mode_bits);
            let (reason, offer) = f.kept(name);
            assert_eq!(
                reason,
                if private { UNREADABLE } else { OPEN },
                "{mode_bits:o}"
            );
            assert_eq!(offer.is_some_and(|o| o.partial), private);
            assert_eq!(mode(&top), mode_bits);
        }
        set(&top, 0o775);
        // A private test namespace maps only our own ID. Even a redundant
        // named entry must prevent us from assuming there is no access ACL.
        let entry = format!("u:{}:rwx", rustix::process::getuid().as_raw());
        if Command::new("/usr/bin/setfacl")
            .args(["-m", &entry])
            .arg(&top)
            .status()
            .is_ok_and(|s| s.success())
        {
            set(&top, 0o375);
            assert_eq!(f.kept(name), (OPEN.into(), None));
            set(&top, 0o700);
        }
    });
}

#[test]
fn external_checkout() {
    in_home("sweep::tests::stuck::external_checkout", || {
        let f = Fixture::new();
        let name = "delete-me--far";
        let path = f.clone("far", &[]);
        git(
            &path,
            &["config", "core.worktree", f.home.to_str().unwrap()],
        );
        let marked = f.mark("far");
        assert!(f.kept(name).1.is_none());
        assert_eq!(force(&f.target(name)).unwrap().ready, 0);
        assert_eq!(f.clean().ready, 0);
        set(&marked.join(".git"), 0o000);
        refused(&f.press(name), "checkout");
        assert!(marked.join(".git/HEAD").exists());
        let other = f.clone("other", &[]);
        git(&other, &["config", "extensions.worktreeConfig", "true"]);
        put(
            &other.join(".git/config.worktree"),
            "[Core]\n WorkTree = ../../..\n",
        );
        f.mark("other");
        assert!(f.kept("delete-me--other").1.is_none());

        let cache = f.folder.join("delete-me--cache");
        put(
            &cache.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55",
        );
        let cached = f.clone("delete-me--cache/git/checkouts/project", &[]);
        symlink(&f.home, cached.join("outside")).unwrap();
        git(&cached, &["config", "core.worktree", "../outside"]);
        assert!(f.kept("delete-me--cache").1.is_none());
        assert_eq!(f.clean().ready, 0);
        assert!(cached.join(".git/HEAD").exists());

        // A config include can contain the same setting. Never open it for an override.
        let included = f.clone("included", &[]);
        put(&f.home.join("more"), "[core]\n worktree = ../../..\n");
        git(
            &included,
            &[
                "config",
                "include.path",
                f.home.join("more").to_str().unwrap(),
            ],
        );
        f.mark("included");
        assert!(f.kept("delete-me--included").1.is_none());
    });
}

#[test]
fn interrupted_submodule_cleanup() {
    in_home("sweep::tests::stuck::interrupted_submodule_cleanup", || {
        let f = Fixture::new();
        let saved = f.home.join("saved");
        git(&f.home, &["init", "-q", "--template=", "saved"]);
        git(
            &saved,
            &["init", "-q", "--bare", "--template=", ".git/modules/sub"],
        );
        put(
            &saved.join(".git/modules/sub/config"),
            "[core]\n worktree = ../../../sub\n",
        );
        put(&saved.join("sub/.git"), "gitdir: ../.git/modules/sub\n");
        put(&saved.join("sub/file"), "mine");
        let name = "delete-me--project";
        let marked = f.folder.join(name);
        let mut cuts = 0;
        loop {
            assert!(Command::new("cp")
                .arg("-a")
                .args([&saved, &marked])
                .status()
                .unwrap()
                .success());
            if f.cut(&marked, cuts, true) {
                break;
            }
            let report = if f.kept(name).1.is_some() {
                f.press(name)
            } else {
                f.clean()
            };
            assert_eq!(report.ready, 1, "cut {cuts}: {:?}", report.items);
            assert!(!marked.exists() && !pending(&f.cfg).unwrap());
            cuts += 1;
        }
        assert!(cuts > 10, "{cuts}");
    });
}

#[test]
fn linked_head_and_late_head_change() {
    in_home(
        "sweep::tests::stuck::linked_head_and_late_head_change",
        || {
            let f = Fixture::new();
            for name in ["clean", "dirty"] {
                let repo = f.clone(name, &[]);
                if name == "dirty" {
                    put(&repo.join("tracked"), "edit");
                }
                fs::hard_link(repo.join(".git/HEAD"), repo.join(".git/second")).unwrap();
                f.mark(name);
            }
            std::thread::sleep(Duration::from_millis(2100));
            let mut run = f.run();
            run.checked_at = now() as i64;
            run.cutoff = run.checked_at;
            let root = directory(&f.folder).unwrap();
            let report = run.finish(&root).unwrap();
            assert_eq!(report.ready, 1, "{:?}", report.items);
            assert!(!f.folder.join("delete-me--clean").exists());
            let mut preview = f.run();
            preview.delete = false;
            preview.checked_at = now() as i64;
            preview.cutoff = preview.checked_at;
            let offer = found(&preview.finish(&root).unwrap(), "delete-me--dirty")
                .1
                .unwrap();
            assert_eq!(f.confirm(&offer).ready, 1);
            assert!(!f.folder.join("delete-me--dirty").exists());
            // A write to HEAD leaves its parent unchanged.
            f.clone("late", &[]);
            let head = f.mark("late").join(".git/HEAD");
            let late = head.clone();
            BEFORE_CLAIM.set(Some(Box::new(move || {
                fs::write(&late, "ref: refs/heads/new\n").unwrap();
                File::open(late)
                    .unwrap()
                    .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(now() + 7200))
                    .unwrap();
            })));
            refused(&f.clean(), RECENT);
            assert_eq!(fs::read_to_string(head).unwrap(), "ref: refs/heads/new\n");
        },
    );
}

#[test]
fn registration_pointer_visible() {
    in_home("sweep::tests::stuck::registration_pointer_visible", || {
        let f = Fixture::new();
        let tree = f.worktree("tree");
        put(&tree.join("tracked"), "unsaved");
        let marked = f.mark("tree");
        let name = "delete-me--tree";
        let offer = f.kept(name).1.unwrap();
        let pointer = f.home.join("repo/.git/worktrees/tree/gitdir");
        let valid = fs::read(&pointer).unwrap();
        for bad in [
            "",
            "\n",
            "broken",
            "a/.git\nb/.git\n",
            "a\0/.git",
            "/elsewhere/.git",
            "../../../../Scratch/wrong/.git\n",
        ] {
            put(&pointer, bad);
            assert!(f.kept(name).1.is_none(), "offered {bad:?}");
            assert_eq!(f.confirm(&offer).ready, 0, "{bad:?}");
            assert_eq!(
                fs::read_to_string(marked.join("tracked")).unwrap(),
                "unsaved"
            );
        }
        fs::write(&pointer, valid).unwrap();
        // This one sends Git to another repository.
        let second = f.home.join("repo/.git/commondir");
        put(&second, "/elsewhere\n");
        assert!(f.kept(name).1.is_none());
        assert_eq!(f.clean().ready, 0);
        fs::remove_file(second).unwrap();
        assert_eq!(f.press(name).ready, 1);
    });
}

#[test]
fn registration_pointer_hidden() {
    in_home("sweep::tests::stuck::registration_pointer_hidden", || {
        let f = Fixture::new();
        f.worktree("tree");
        let marked = f.mark("tree");
        let name = "delete-me--tree";
        let pointer = f.home.join("repo/.git/worktrees/tree/gitdir");
        put(&pointer, "");
        set(&marked, 0);
        let offer = f.kept(name).1.unwrap();
        assert!(offer.partial);
        refused(&f.confirm(&offer), "registration");
        assert_eq!(mode(&marked), 0);
        set(&marked, 0o700);
        assert!(marked.join("tracked").exists());
        put(&pointer, "../../../../Scratch/tree/.git\n");
        put(
            &marked.join(".git"),
            "gitdir: ../../repo/.git/worktrees/tree\n",
        );
        // A relative registration can still include a file by its full path.
        let repo = f.home.join("repo");
        let extra = repo.join(".git/extra");
        put(&extra, "[user]\n name = Test\n");
        git(&repo, &["config", "include.path", extra.to_str().unwrap()]);
        set(&marked, 0);
        assert_eq!(f.press(name).ready, 1);
        assert!(!marked.exists() && pointer.exists());
    });
}

#[test]
fn git_override_checks() {
    in_home("sweep::tests::stuck::git_override_checks", || {
        let f = Fixture::new();
        let repo = f.clone("project", &[]);
        git(&repo, &["init", "-q", "--bare", ".git/modules/sub"]);
        put(&repo.join("sub/.git"), "gitdir: ../.git/modules/sub\n");
        let marked = f.mark("project");
        let name = "delete-me--project";
        let admin = marked.join(".git/modules/sub");
        let offer = f.kept(name).1.unwrap();
        assert!(offer.git);
        put(&admin.join("index.lock"), "");
        assert!(f.kept(name).1.is_none());
        assert_eq!(force(&f.wish(name, &offer.seen)).unwrap().ready, 0);
        fs::remove_file(admin.join("index.lock")).unwrap();
        assert_eq!(f.press(name).ready, 1);
        assert!(!marked.exists());

        // A deinitialized submodule has no checkout to point to its locks or worktrees.
        let other = f.clone("other", &[]);
        git(&other, &["init", "-q", "--bare", ".git/modules/other"]);
        let folder = f.mark("other").join(".git/modules/other");
        put(&folder.join("MERGE_HEAD"), "");
        assert!(f.kept("delete-me--other").1.is_none());
        fs::remove_file(folder.join("MERGE_HEAD")).unwrap();
        fs::create_dir(folder.join("worktrees")).unwrap();
        assert!(f.kept("delete-me--other").1.is_none());

        put(&f.folder.join("delete-me--bad/.git"), "damaged");
        assert!(f.kept("delete-me--bad").1.is_none());
        assert_eq!(force(&f.target("delete-me--bad")).unwrap().ready, 0);
        let cache = f.folder.join("delete-me--uv");
        put(
            &cache.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55",
        );
        put(&cache.join("git-v0/checkouts/pkg/.git"), "");
        put(&cache.join("closed/file"), "payload");
        set(&cache.join("closed"), 0o000);
        assert_eq!(f.press("delete-me--uv").ready, 1);
        assert!(!cache.exists());
    });
}

/// Only the item that the user saw, and only where a cleanup would look.
#[test]
fn forced_paths() {
    in_home("sweep::tests::stuck::forced_paths", || {
        let mut f = Fixture::new();
        let elsewhere = f.home.join("elsewhere/delete-me--x");
        put(&elsewhere.join("file"), "data");
        put(&f.folder.join("a/delete-me--x/delete-me--in/file"), "data");
        put(&f.folder.join("a/plain/file"), "data");
        put(&f.folder.join("a/other"), "data");
        symlink(f.home.join("elsewhere"), f.folder.join("link")).unwrap();
        symlink(f.folder.join("a"), f.folder.join("same")).unwrap();
        git(&f.folder, &["init", "-q", "--bare", "bare"]);
        put(&f.folder.join("bare/refs/heads/delete-me--idea"), "data");
        let absolute = elsewhere.to_str().unwrap();
        for path in [
            "",
            ".",
            "..",
            "a",
            "a/plain",
            "a/other",
            "../elsewhere/delete-me--x",
            "a/../a/delete-me--x",
            "a/./delete-me--x",
            "a//delete-me--x",
            "a/delete-me--x/",
            "link/delete-me--x",
            "same/delete-me--x",
            "a/delete-me--x/delete-me--in",
            "bare/refs/heads/delete-me--idea",
            absolute,
        ] {
            refused(&force(&f.target(path)).unwrap(), AGAIN);
        }
        refused(
            &force(&f.wish("a/delete-me--gone", "1:2:3:4")).unwrap(),
            AGAIN,
        );
        // A link alone never gets a button.
        symlink(&elsewhere, f.folder.join("delete-me--link")).unwrap();
        refused(&force(&f.target("delete-me--link")).unwrap(), AGAIN);
        assert!(f.folder.join("delete-me--link").is_symlink());
        assert!(elsewhere.join("file").exists());

        // Another item took the name, or somebody marked this one again.
        let x = f.folder.join("a/delete-me--x");
        fs::create_dir(x.join("closed")).unwrap();
        set(&x.join("closed"), 0o000);
        let offer = f.kept("a/delete-me--x").1.unwrap();
        let old = f.wish(&offer.path, &offer.seen);
        for path in ["a//delete-me--x", "a/./delete-me--x", "a/delete-me--x/"] {
            refused(&force(&f.wish(path, &old.seen)).unwrap(), AGAIN);
        }
        let nested = x.join("delete-me--in/file");
        fs::write(&nested, "edited after preview").unwrap();
        refused(&force(&old).unwrap(), AGAIN);
        assert_eq!(fs::read_to_string(&nested).unwrap(), "edited after preview");
        let offer = f.kept("a/delete-me--x").1.unwrap();
        let old = f.wish(&offer.path, &offer.seen);
        fs::rename(&x, f.folder.join("a/back")).unwrap();
        put(&x.join("file"), "new");
        refused(&force(&old).unwrap(), AGAIN);
        fs::remove_dir_all(&x).unwrap();
        fs::rename(f.folder.join("a/back"), &x).unwrap();
        set(&x, 0o755);
        refused(&force(&old).unwrap(), AGAIN);
        // Nobody touches the mode of an item that is not the one.
        assert_eq!(mode(&x), 0o755);

        // The settings changed, or the space deletes nothing.
        let mut target = f.target("a/delete-me--x");
        target.space.interval = 30;
        assert!(force(&target).is_err());
        f.cfg.level = Level::Never;
        store(&[&f.cfg]);
        assert!(f.preview().force.iter().all(Option::is_none));
        let error = force(&f.target("a/delete-me--x")).err().unwrap();
        assert!(error.to_string().contains("never deletes"));
        assert!(x.join("delete-me--in/file").exists());
    });
}

#[test]
fn forced_on_a_drive() {
    in_home("sweep::tests::stuck::forced_on_a_drive", || {
        let mut f = used::Fixture::new();
        let on = |f: &used::Fixture, path: &str| {
            let preview = f.scan(false).unwrap();
            let seen = preview
                .force
                .into_iter()
                .flatten()
                .find(|o| o.path == path)
                .map(|o| o.seen)
                .unwrap_or_default();
            let target = Force {
                space: f.cfg.clone(),
                path: path.into(),
                seen,
            };
            let config = rustix::fs::stat(settings::config()).unwrap();
            let root = directory(&f.folder).unwrap();
            force_in(
                &target,
                config,
                root,
                Some(f.drive()),
                &moment(now() + 7200),
            )
            .unwrap()
        };
        // Shared folders keep what other programs may look for by its name.
        f.put("tmp/delete-me--a/file");
        pipe(&f.folder.join("tmp/delete-me--a/pipe"));
        f.put("tmp/delete-me--b/x.lock");
        f.put("tmp/delete-me--c/in/file");
        for (item, part) in [("a", LINKS), ("b", "This folder contains session files.")] {
            let path = format!("tmp/delete-me--{item}");
            let (reason, offer) = found(&f.sweep().unwrap(), &path);
            assert!(reason.contains(part) && offer.is_none(), "{reason}");
            refused(&on(&f, &path), part);
        }
        assert!(!f.folder.join("tmp/delete-me--c").exists());
        f.put("tmp/delete-me--c/in/file");
        set(&f.folder.join("tmp/delete-me--c/in"), 0o000);
        assert_eq!(on(&f, "tmp/delete-me--c").ready, 1);

        // Another scratch space is inside.
        let inner = f.put("work/delete-me--d/space/file");
        let inner = inner.parent().unwrap();
        let id = file_id(&directory(inner).unwrap()).unwrap();
        f.cfg.skip.insert("work/delete-me--d/space".into(), id);
        refused(&on(&f, "work/delete-me--d"), OWN);
        assert!(inner.join("file").exists());

        // A separate space stays protected if a marked folder hides its new location.
        let moved = f.folder.join("work/delete-me--moved");
        fs::create_dir(&moved).unwrap();
        let hidden = moved.join("space");
        fs::rename(inner, &hidden).unwrap();
        let private = hidden.join("private");
        fs::create_dir(&private).unwrap();
        set(&private, 0);
        set(&moved, 0);
        refused(&on(&f, "work/delete-me--moved"), OWN);
        assert_eq!(mode(&moved), 0);
        set(&moved, 0o700);
        assert_eq!(mode(&private), 0);
        assert!(hidden.join("file").exists());

        // The drive still leaves out its old path, but not a similarly named sibling.
        let replacement = f.put("work/delete-me--d/space/new");
        let parent = f.folder.join("work/delete-me--d");
        set(&parent, 0);
        let (reason, offer) = found(&f.scan(false).unwrap(), "work/delete-me--d");
        assert_eq!(reason, OWN);
        assert!(offer.is_none());
        refused(&on(&f, "work/delete-me--d"), OWN);
        assert_eq!(mode(&parent), 0);
        set(&parent, 0o700);
        assert!(replacement.exists());
        let sibling = f.put("work/delete-me--draft/file");
        let report = f.sweep().unwrap();
        assert_eq!(report.ready, 1, "{:?}", report.items);
        assert!(!sibling.exists() && replacement.exists());

        // The user switched the folder off.
        f.put("other/delete-me--e/file");
        f.prefer("other", "");
        refused(&on(&f, "other/delete-me--e"), AGAIN);
        assert!(f.folder.join("other/delete-me--e/file").exists());
        f.put("delete-me--f");
        refused(&on(&f, "delete-me--f"), AGAIN);
    });
}

#[test]
fn moved_under_unreadable_directory() {
    in_home(
        "sweep::tests::stuck::moved_under_unreadable_directory",
        || {
            let f = Fixture::new();
            let name = "delete-me--tree";
            let hidden = f.folder.join(name).join("private");
            let inside = hidden.join("inside");
            fs::create_dir_all(&inside).unwrap();
            set(&hidden, 0o300);
            let incoming = f.folder.join("incoming");
            put(&incoming.join("saved"), "mine");
            let old = rustix::fs::lstat(incoming.join("saved")).unwrap();
            let before = rustix::fs::lstat(&hidden).unwrap();
            std::thread::sleep(Duration::from_millis(2100));
            let offer = found(&scan(&f.cfg, false).unwrap(), name).1.unwrap();
            assert!(offer.partial);
            let moved = inside.join("arrived");
            fs::rename(&incoming, &moved).unwrap();
            let saved = moved.join("saved");
            assert_eq!(
                state_of(&before),
                state_of(&rustix::fs::lstat(&hidden).unwrap())
            );
            assert_eq!(
                state_of(&old),
                state_of(&rustix::fs::lstat(&saved).unwrap())
            );
            refused(&f.confirm(&offer), CHANGED);
            assert_eq!(fs::read_to_string(saved).unwrap(), "mine");
            assert_eq!(f.clean().ready, 1);
        },
    );
}

#[test]
fn hidden_save_after_preview() {
    in_home("sweep::tests::stuck::hidden_save_after_preview", || {
        let f = Fixture::new();
        let name = "delete-me--tree";
        let top = f.folder.join(name);
        let hidden = top.join("file");
        put(&hidden, "kept");
        set(&top, 0o300);
        let before = rustix::fs::lstat(&top).unwrap();
        std::thread::sleep(Duration::from_millis(2100));
        let preview = now();
        assert!(rustix::fs::stat(&hidden).unwrap().st_ctime < preview as i64 - 1);
        let offer = found(&scan_at(&f.cfg, false, preview).unwrap(), name)
            .1
            .unwrap();
        assert!(offer.partial);
        // The confirmation cannot move the preview time forward.
        let future = f.kept(name).1.unwrap();
        refused(&force(&f.wish(name, &future.seen)).unwrap(), AGAIN);
        let changed =
            offer
                .seen
                .replacen(&format!("p:{preview}:"), &format!("p:{}:", preview + 1), 1);
        assert_ne!(changed, offer.seen);
        let mut tampered = offer.clone();
        tampered.seen = changed;
        refused(&f.confirm(&tampered), AGAIN);
        assert_eq!(mode(&top), 0o300);
        // A writer that knows the name need not list the folder.
        std::thread::sleep(Duration::from_millis(1100));
        fs::write(&hidden, "edit").unwrap();
        assert!(rustix::fs::stat(&hidden).unwrap().st_ctime > preview as i64);
        assert_eq!(
            state_of(&before),
            state_of(&rustix::fs::lstat(&top).unwrap())
        );
        // Confirm two hours later. Only a new preview may delete the edit.
        refused(&f.confirm(&offer), CHANGED);
        assert_eq!(mode(&top), 0o300);
        assert_eq!(fs::read_to_string(&hidden).unwrap(), "edit");
        assert_eq!(f.press(name).ready, 1);
    });
}

#[test]
fn changes_while_opening() {
    in_home("sweep::tests::stuck::changes_while_opening", || {
        let f = Fixture::new();
        let name = Path::new("delete-me--tree");
        let top = f.folder.join(name);
        put(&top.join("closed/file"), "hidden");
        let visible = top.join("visible");
        put(&visible, "original");
        // Make the two same-size saves distinct even on a coarse clock.
        File::open(&visible)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        set(&top.join("closed"), 0o000);
        let mut run = f.run();
        let parent = directory(&f.folder).unwrap();
        let fd = child(&parent, name, OFlags::PATH).unwrap();
        let before = rustix::fs::fstat(&fd).unwrap();
        let mut item = Item::default();
        assert!(run.used(name, &[]).is_none());
        run.inspect(&fd, &mut item).unwrap();
        assert!(item.partial);
        // A preview during the very second of the write has no safe override.
        let written = rustix::fs::stat(&visible).unwrap().st_ctime;
        let mut same_tick = f.run();
        same_tick.checked_at = written;
        let mut recent = Item::default();
        same_tick.inspect(&fd, &mut recent).unwrap();
        assert!(recent.offer(name, &before, written).is_none());
        same_tick.checked_at = written + 1;
        let mut boundary = Item::default();
        same_tick.inspect(&fd, &mut boundary).unwrap();
        assert!(boundary.offer(name, &before, written + 1).is_none());
        let offer = item.offer(name, &before, run.checked_at).unwrap();
        let wish = f.wish(&offer.path, &offer.seen);
        refused(&same_tick.force(&wish, &parent).unwrap(), AGAIN);
        assert_eq!(mode(&top.join("closed")), 0o000);
        put(&visible, "new work");
        let error = run
            .remove_confirmed(&parent, name, &fd, &before, &item)
            .unwrap_err();
        assert_eq!(error.to_string(), CHANGED);
        assert_eq!(fs::read_to_string(visible).unwrap(), "new work");
        assert!(top.join("closed/file").exists());
    });
}

/// Files of a container belong to another user number.
#[test]
fn forced_with_other_owner() {
    // A sandbox has no other user numbers to give out.
    const NAME: &str = "sweep::tests::stuck::forced_with_other_owner";
    in_home_with(NAME, false, || {
        let f = Fixture::new();
        let file = f.folder.join("delete-me--x/in/file");
        put(&file, "data");
        let owner = |id: &str| {
            Command::new("/usr/bin/unshare")
                .args(["-U", "--map-auto", "--map-root-user", "chown", id])
                .arg(&file)
                .status()
                .is_ok_and(|s| s.success())
        };
        if !owner("5") {
            eprintln!("skipped: no container users on this machine");
            return;
        }
        let (reason, offer) = f.kept("delete-me--x");
        assert!(reason.contains("Another user owns this item."), "{reason}");
        assert_eq!(offer, None);
        let report = force(&f.target("delete-me--x")).unwrap();
        refused(&report, "Another user owns this item.");
        assert!(file.exists() && owner("0"));
    });
}
