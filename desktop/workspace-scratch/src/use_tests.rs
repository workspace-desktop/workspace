// What counts as using an item: sandboxes, containers and odd names.
use super::*;
use crate::drive::Mount;
use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};

/// A drive with a shared folder and two private ones. The bind mount is made up.
pub struct Fixture {
    pub home: PathBuf,
    pub folder: PathBuf,
    pub cfg: Settings,
}

const ENTRIES: [&str; 2] = [
    "1 0 8:2 / /mnt/disk rw - xfs /dev/disk rw",
    "2 0 8:2 /tmp /fake-tmp rw - xfs /dev/disk rw",
];

impl Fixture {
    pub fn new() -> Self {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let home = settings::home();
        let folder = home.join("drive");
        for name in ["tmp", "work", "other"] {
            fs::create_dir_all(folder.join(name)).unwrap();
        }
        fs::set_permissions(folder.join("tmp"), Permissions::from_mode(0o1777)).unwrap();
        let mut cfg = Settings {
            untouched: 10,
            drive: Some(Default::default()),
            ..blank(&folder)
        };
        cfg.identity = cfg.id(&directory(&folder).unwrap()).unwrap();
        let mut fixture = Self { home, folder, cfg };
        for area in fixture.drive().areas {
            fixture.prefer(&area.name, &area.key);
        }
        fixture
    }

    pub fn drive(&self) -> Drive {
        drive::fixture(&self.cfg, &directory(&self.folder).unwrap(), &ENTRIES)
    }

    pub fn prefer(&mut self, name: &str, key: &str) {
        let areas = self.cfg.drive.as_mut().unwrap();
        areas.insert(name.into(), key.into());
    }

    pub fn sweep(&self) -> Result<Report> {
        self.scan(true)
    }

    pub(super) fn scan(&self, delete: bool) -> Result<Report> {
        store(&[&self.cfg]);
        run_in(
            &self.cfg,
            delete,
            &moment(now() + 7200),
            rustix::fs::stat(settings::config()).unwrap(),
            directory(&self.folder).unwrap(),
            Some(self.drive()),
        )
    }

    pub fn put(&self, path: &str) -> PathBuf {
        let path = self.folder.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "data").unwrap();
        path
    }
}

/// Wait until a helper process says it is ready.
pub fn ready(mut command: Command) -> Child {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n");
    child
}

pub fn finish(mut child: Child) {
    assert!(child.try_wait().unwrap().is_none());
    drop(child.stdin.take());
    child.wait().unwrap();
}

/// Maps the files in its arguments, closes them and waits.
const MAP: &str = "import sys,os,mmap
maps=[]
for path in sys.argv[1:]:
    fd=os.open(path,os.O_RDONLY)
    maps.append(mmap.mmap(fd,0,prot=mmap.PROT_READ)); os.close(fd)
print('ready',flush=True)
sys.stdin.read()";

/// `bwrap` needs user namespaces. Some build machines do not allow them.
pub fn sandbox(binds: &[(&Path, &str)], args: &[&str]) -> Option<Child> {
    let bwrap = || {
        let mut c = Command::new("/usr/bin/bwrap");
        c.args(["--ro-bind", "/", "/", "--dev", "/dev", "--tmpfs", "/run"]);
        c
    };
    let works = Path::new("/usr/bin/bwrap").exists()
        && bwrap().arg("/usr/bin/true").status().unwrap().success();
    if !works {
        eprintln!("skipped: no sandbox on this machine");
        return None;
    }
    let mut command = bwrap();
    for (from, to) in binds {
        command.arg("--bind").arg(from).arg(to);
    }
    command.args(["--chdir", "/", "/usr/bin/python3", "-c", MAP]);
    command.args(args);
    Some(ready(command))
}

#[test]
fn sandboxes() {
    in_home("sweep::tests::used::sandboxes", || {
        let f = Fixture::new();
        let mapped = f.put("tmp/delete-me--lib");
        let newline = f.put("tmp/delete-me--a\nb");
        let bound = f.put("tmp/delete-me--home/data/state");
        let part = f.put("work/delete-me--part/cache/state");
        let around = f.put("work/project/delete-me--target");
        let free = f.put("other/delete-me--free");
        let Some(child) = sandbox(
            &[
                (&f.folder.join("tmp"), "/run/d"),
                (&newline, "/run/nl"),
                (&f.folder.join("tmp/delete-me--home"), "/run/home"),
                (part.parent().unwrap(), "/run/part"),
                (&f.folder.join("work/project"), "/run/project"),
            ],
            &["/run/d/delete-me--lib", "/run/nl"],
        ) else {
            return;
        };
        let report = f.sweep().unwrap();
        finish(child);
        for path in [&mapped, &newline, &bound, &part, &around] {
            assert!(path.exists(), "{path:?} {:?}", report.items);
        }
        // The sandbox sees all of /tmp, but nothing it does not use is kept.
        assert!(!free.exists(), "{:?}", report.items);
        assert_eq!((report.ready, report.kept), (1, 5), "{:?}", report.items);
        let after = f.sweep().unwrap();
        assert_eq!((after.ready, after.kept), (5, 0), "{:?}", after.items);
    });
}

#[test]
fn line_break_in_a_mapped_name() {
    in_home("sweep::tests::used::line_break_in_a_mapped_name", || {
        let f = Fixture::new();
        let path = f.put("work/delete-me--a\nb");
        let mut command = Command::new("/usr/bin/python3");
        command.args(["-c", MAP]).arg(&path);
        let child = ready(command);
        let report = f.sweep().unwrap();
        finish(child);
        assert!(path.exists(), "{:?}", report.items);
        assert_eq!(f.sweep().unwrap().ready, 1);
    });
}

#[test]
fn other_users() {
    // A sandbox has no other user numbers to give out.
    in_home_with("sweep::tests::used::other_users", false, || {
        let f = Fixture::new();
        let path = f.put("work/delete-me--db");
        for dir in path.ancestors().skip(1).take_while(|p| *p != f.home) {
            if dir != f.folder.join("tmp") {
                fs::set_permissions(dir, Permissions::from_mode(0o755)).unwrap();
            }
        }
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        // Runs as one of the user numbers that belong to this user's containers.
        let script = "exec 7<\"$1\"; exec setpriv --reuid 5 --regid 5 --clear-groups \
            bash -c 'echo ready; read x'";
        let shell = |script: &str| {
            let mut c = Command::new("/usr/bin/unshare");
            c.args([
                "-U",
                "--map-auto",
                "--map-root-user",
                "bash",
                "-c",
                script,
                "x",
            ]);
            c.arg(&path);
            c
        };
        if !shell("true").status().is_ok_and(|s| s.success()) {
            eprintln!("skipped: no container users on this machine");
            return;
        }
        if f.scan(false).unwrap().ready == 0 {
            eprintln!("skipped: a real container runs on this machine");
            return;
        }
        let child = ready(shell(script));
        let owner = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(format!("/proc/{}", child.id())).unwrap().uid()
        };
        assert_ne!(owner, rustix::process::getuid().as_raw());
        let report = f.sweep().unwrap();
        finish(child);
        assert!(path.exists(), "{:?}", report.items);
        assert_eq!(f.sweep().unwrap().ready, 1);
    });
}

#[test]
fn uncertain_uses() {
    use crate::protect::{mapping, Uses};
    let line = b"7f0000000000-7f0000001000 r--p 00000000 fd:01 131 /mnt/a b\\012c\n";
    assert_eq!(mapping(line), Some(((0xfd, 1), 131)));
    assert_eq!(mapping(b"7f00-7f01 rw-p 00000000 00:00 0 \n"), None);
    assert_eq!(mapping(b"7f00-7f01 rw-p 00000000 00:00 0 [heap]\n"), None);
    in_home("sweep::tests::used::uncertain_uses", || {
        let f = Fixture::new();
        let st = rustix::fs::stat(f.put("work/delete-me--x")).unwrap();
        let mut uses = Uses::snapshot(&f.folder, true).unwrap();
        assert!(!uses.active(&st));
        // Btrfs names another device in maps than in stat, so a device nobody
        // knows may be this one. Only a device that is mounted elsewhere is not.
        uses.pretend_mapped(st.st_ino, (999, 999));
        assert!(uses.active(&st));
        uses.refresh().unwrap();
        assert!(!uses.active(&st));
        let proc = Mount::all()
            .unwrap()
            .iter()
            .find(|m| m.source_location().dev != f.device())
            .unwrap()
            .source_location();
        let (major, minor) = proc.dev.split_once(':').unwrap();
        uses.pretend_mapped(st.st_ino, (major.parse().unwrap(), minor.parse().unwrap()));
        assert!(!uses.active(&st));
        // Mounts of other programs: the item, something in it, a folder around it.
        let item = Path::new("work/group/delete-me--x");
        for (source, seen, keep) in [
            ("work/group/delete-me--x", true, true),
            ("work/group/delete-me--x/deep/er", true, true),
            ("work/group", true, true),
            ("work/group/delete-me--x2", true, false),
            ("other", true, false),
            // The whole folder or everything around it, such as the home folder.
            ("work", true, false),
            ("", true, false),
            ("..", true, false),
            // The same, held by a process that cannot be checked.
            ("work", false, true),
            ("", false, true),
            ("..", false, true),
        ] {
            uses.refresh().unwrap();
            uses.pretend_bound(Path::new(source), seen);
            assert_eq!(uses.mounted(item).is_err(), keep, "{source} {seen}");
        }
    });
}

impl Fixture {
    fn device(&self) -> String {
        let fd = directory(&self.folder).unwrap();
        crate::drive::Location::of(&self.folder, &fd, &Mount::all().unwrap())
            .unwrap()
            .dev
    }
}

#[test]
fn reports_other_processes() {
    let report = |shared| Report {
        others: 3,
        shared,
        ..Report::default()
    };
    let text = "3 processes of other users and the system";
    assert!(report(true).summary().contains(text));
    assert!(!report(false).summary().contains(text));
}

#[test]
#[ignore = "measures this computer's own processes"]
fn measure_refresh() {
    in_home("sweep::tests::used::measure_refresh", || {
        let folder = settings::home();
        let mut uses = crate::protect::Uses::snapshot(&folder, false).unwrap();
        let start = Instant::now();
        for _ in 0..10 {
            uses.refresh().unwrap();
        }
        println!(
            "Checked all processes in {:?}. {} hidden, {} of others.",
            start.elapsed() / 10,
            uses.inaccessible,
            uses.others
        );
    });
}

#[test]
fn submodules() {
    in_home("sweep::tests::used::submodules", || {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let home = settings::home();
        let folder = home.join("Scratch");
        fs::create_dir(&folder).unwrap();
        let mut cfg = blank(&folder);
        cfg.identity = file_id(&directory(&folder).unwrap()).unwrap();
        store(&[&cfg]);
        let local = |path: &Path, args: &[&str]| {
            let all = [&["-c", "protocol.file.allow=always"], args].concat();
            git(path, &all);
        };
        for name in ["sub", "repo"] {
            git(&home, &["init", "-q", "-b", "main", name]);
            fs::write(home.join(name).join("file"), name).unwrap();
            git(&home.join(name), &["add", "."]);
            git(&home.join(name), &["commit", "-qm", "first"]);
        }
        let (repo, sub) = (home.join("repo"), home.join("sub"));
        local(
            &repo,
            &["submodule", "add", "-q", sub.to_str().unwrap(), "sub"],
        );
        git(&repo, &["commit", "-qm", "sub"]);
        for name in ["plain", "module", "revert", "own"] {
            let path = folder.join(name);
            git(
                &repo,
                &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
            );
        }
        let module = folder.join("module");
        local(&module, &["submodule", "update", "-q", "--init"]);
        fs::write(module.join("sub/file"), "only here").unwrap();
        git(&module.join("sub"), &["commit", "-qam", "only here"]);
        git(&module, &["submodule", "deinit", "-q", "-f", "sub"]);
        let admin = repo.join(".git/worktrees");
        fs::create_dir(admin.join("plain/modules")).unwrap();
        fs::write(admin.join("revert/REVERT_HEAD"), "").unwrap();
        // No branch has this commit, and pruning takes the ref to it along.
        let own = folder.join("own");
        git(&own, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        git(&own, &["update-ref", "refs/worktree/saved", "HEAD"]);
        git(&own, &["reset", "-q", "--hard", "main"]);
        for name in ["plain", "module", "revert", "own"] {
            fs::rename(folder.join(name), folder.join(format!("delete-me--{name}"))).unwrap();
        }
        let report = scan_at(&cfg, true, now() + 7200).unwrap();
        assert_eq!((report.ready, report.kept), (1, 3), "{:?}", report.items);
        let reason = |name| &report.items.iter().find(|i| i.0 == name).unwrap().1;
        assert!(reason("delete-me--module").contains("submodules"));
        assert!(reason("delete-me--revert").contains("Git is using"));
        assert!(reason("delete-me--own").contains("refs of its own"));
        assert!(admin.join("module/modules/sub").exists() && !admin.join("plain").exists());
    });
}

#[test]
fn new_and_renamed_folders() {
    in_home("sweep::tests::used::new_and_renamed_folders", || {
        let mut f = Fixture::new();
        let state = |f: &Fixture, name: &str| {
            let a = f
                .drive()
                .areas
                .into_iter()
                .find(|a| a.name == name)
                .unwrap();
            (a.enabled, a.new)
        };
        f.prefer("work", "");
        assert_eq!(
            (state(&f, "work"), state(&f, "other")),
            ((false, false), (true, false))
        );
        f.put("work/delete-me--x");
        f.put("other/delete-me--y");
        f.put("fresh/delete-me--z");
        // A folder that was off stays off under a new name, and so does a new
        // folder or one that takes the place of another.
        fs::rename(f.folder.join("work"), f.folder.join("work-2025")).unwrap();
        fs::rename(f.folder.join("other"), f.folder.join("moved")).unwrap();
        f.put("other/delete-me--w");
        for name in ["work-2025", "moved", "fresh", "other"] {
            assert_eq!(state(&f, name), (false, true), "{name}");
        }
        assert_eq!(f.sweep().unwrap().ready, 0);
        // Settings from before choices were saved turn nothing on.
        f.cfg.drive = Some(Default::default());
        assert!(f.drive().areas.iter().all(|a| !a.enabled && a.new));
        assert_eq!(f.sweep().unwrap().ready, 0);

        f.cfg.identity = "drive-12345-1:2:3".into();
        assert!(f.sweep().is_err());
    });
}

/// Settings for one folder keep working on every kind of mount they worked on before.
#[test]
fn single_folder_on_any_mount() {
    const NAME: &str = "sweep::tests::used::single_folder_on_any_mount";
    if std::env::var_os("SCRATCH_TEST_MOUNT").is_some() {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let folder = Path::new("/mnt/data/Scratch");
        fs::create_dir_all(folder).unwrap();
        fs::create_dir(settings::home()).unwrap();
        fs::write(folder.join("delete-me--x"), "").unwrap();
        let old = json!({"folder":folder, "identity":file_id(&directory(folder).unwrap()).unwrap(),
            "enabled":true, "interval":15, "untouched":60, "marker":"delete-me--"});
        settings::replace(&settings::config(), old.to_string().as_bytes()).unwrap();
        let space = only();
        assert!(space.enabled && space.drive.is_none());
        assert!(spaces::status().unwrap()["spaces"][0]["error"].is_null());
        assert_eq!(scan_at(&space, true, now() + 7200).unwrap().ready, 1);
        // Only a whole local drive can be used as a drive.
        let drive = Settings {
            folder: "/mnt/data".into(),
            drive: Some(Default::default()),
            ..blank(folder)
        };
        assert!(drive.open(true).is_err());
        return;
    }
    let _turn = one_at_a_time();
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    fs::create_dir(&data).unwrap();
    // The build folder and the temporary one can be below `/mnt` themselves.
    let exe = std::env::current_exe().unwrap();
    for mount in [["--bind", data.to_str().unwrap()].as_slice(), &["--tmpfs"]] {
        let mut command = Command::new("/usr/bin/bwrap");
        command
            .args(PRIVATE)
            .args(["--tmpfs", "/mnt", "--dir", "/mnt/data", "--ro-bind"])
            .args([exe.as_os_str(), OsStr::new("/mnt/test")])
            .args(mount)
            .arg("/mnt/data");
        if !command
            .arg("/usr/bin/true")
            .status()
            .is_ok_and(|s| s.success())
        {
            eprintln!("skipped: no sandbox on this machine");
            return;
        }
        let mut args: Vec<_> = command.get_args().map(OsStr::to_owned).collect();
        args.pop();
        let status = Command::new("/usr/bin/bwrap")
            .args(args)
            .args(["/mnt/test", "--exact", NAME, "--nocapture"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("SCRATCH_TEST_MOUNT", "1")
            .env("HOME", "/mnt/home")
            .status()
            .unwrap();
        assert!(status.success(), "{mount:?}");
    }
}

impl Fixture {
    /// Stop a cleanup right after it hid the name at `path`.
    fn crash(&self, path: &str) -> PathBuf {
        store(&[&self.cfg]);
        let root = directory(&self.folder).unwrap();
        let mut run = Run {
            cfg: &self.cfg,
            root: root.try_clone().unwrap(),
            own: HashSet::new(),
            original: Cell::new(rustix::fs::stat(settings::config()).unwrap()),
            drive: Some(self.drive()),
            shared: false,
            loose: false,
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
        let path = Path::new(path);
        let parent = child(&root, path.parent().unwrap(), OFlags::PATH).unwrap();
        let fd = child(&root, path, OFlags::PATH).unwrap();
        let slot = run.prepare(&parent, path, &fd, 0).unwrap();
        let hidden = self.folder.join(path).with_file_name(slot);
        fs::rename(self.folder.join(path), &hidden).unwrap();
        hidden
    }
}

fn recovery_files(word: &str) -> usize {
    fs::read_dir(settings::state())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_str()
                .unwrap()
                .contains(word)
        })
        .count()
}

#[test]
fn interrupted_folder_stops_only_itself() {
    const NAME: &str = "sweep::tests::used::interrupted_folder_stops_only_itself";
    in_home(NAME, || {
        let mut f = Fixture::new();
        let on = f.cfg.clone();
        // The folder is switched off after the crash.
        let item = f.put("work/delete-me--x");
        f.put("other/delete-me--y");
        let hidden = f.crash("work/delete-me--x");
        f.prefer("work", "");
        let report = f.sweep().unwrap();
        assert!(report.restored && item.exists() && !hidden.exists());
        assert_eq!(report.ready, 1, "{:?}", report.items);
        assert!(!f.sweep().unwrap().restored);

        // Something else took the old name. Only this folder waits.
        f.cfg = on.clone();
        let hidden = f.crash("work/delete-me--x");
        fs::write(&item, "new").unwrap();
        f.put("work/delete-me--also");
        for _ in 0..2 {
            f.put("other/delete-me--y");
            let report = f.sweep().unwrap();
            assert_eq!(report.ready, 1, "{:?}", report.items);
            assert_eq!(report.blocked.len(), 1);
            assert!(report.summary().contains("Skipped work. Could not restore"));
            assert_eq!(recovery_files("-wait-"), 1);
        }
        assert!(hidden.exists() && fs::read(&item).unwrap() == b"new");
        assert!(f.folder.join("work/delete-me--also").exists());
        // A second crash while the first one waits keeps both.
        f.put("other/delete-me--second");
        let other = f.crash("other/delete-me--second");
        fs::rename(&item, f.folder.join("work/new")).unwrap();
        let report = f.sweep().unwrap();
        assert!(report.restored && report.blocked.is_empty());
        assert!(!hidden.exists() && !other.exists() && recovery_files("-wait-") == 0);

        // The folder goes away, is replaced, or loses the part with the name.
        for case in ["gone", "replaced", "part"] {
            f.put("work/deep/delete-me--x");
            f.put("other/delete-me--y");
            f.cfg = on.clone();
            for area in f.drive().areas {
                f.prefer(&area.name, &area.key);
            }
            f.crash("work/deep/delete-me--x");
            let from = if case == "part" { "work/deep" } else { "work" };
            fs::rename(f.folder.join(from), f.home.join(case)).unwrap();
            if case == "replaced" {
                fs::create_dir(f.folder.join("work")).unwrap();
            }
            let report = f.sweep().unwrap();
            assert_eq!(
                (report.ready, report.lost.len()),
                (1, 1),
                "{case} {}",
                report.summary()
            );
            assert!(f.sweep().unwrap().lost.is_empty(), "{case}: said once");
        }
        assert_eq!(recovery_files("-lost-"), 3);
        // One of them comes back.
        fs::rename(f.home.join("part"), f.folder.join("work/deep")).unwrap();
        let report = f.sweep().unwrap();
        assert!(report.restored && report.ready == 1);
        assert_eq!(recovery_files("-lost-"), 2);

        // A recovery file that makes no sense.
        f.put("other/delete-me--y");
        let claim = settings::state().join(format!("claim-{}", f.cfg.identity));
        fs::write(claim, "{}\n").unwrap();
        let report = f.sweep().unwrap();
        assert_eq!((report.ready, report.lost.len()), (1, 1));
    });
}

/// A service with ProtectHome=read-only sees /home mounted on itself. When nobody
/// may inspect that service, this must not keep every item in the home folder.
#[test]
fn home_mounted_on_itself() {
    in_home("sweep::tests::used::home_mounted_on_itself", || {
        let home = settings::home();
        let folder = home.join("Scratch");
        fs::create_dir(&folder).unwrap();
        let mut uses = crate::protect::Uses::snapshot(&folder, false).unwrap();
        let mounts = Mount::all().unwrap();
        let line = |from: &Path, to: &Path| {
            let at = crate::drive::Location::of(from, &directory(from).unwrap(), &mounts).unwrap();
            format!(
                "902 871 {} {} {} ro,nosuid,relatime shared:2 master:1 - ext4 /dev/sda2 rw\n",
                at.dev,
                at.path.display(),
                to.display()
            )
        };
        let mut kept_in = |system: &str, from: &Path, to: &Path, seen| {
            let table = format!("{system}{}", line(from, to));
            uses.refresh().unwrap();
            uses.read_mounts(table.as_bytes(), seen).unwrap();
            uses.mounted(Path::new("delete-me--x")).is_err()
        };
        // A container has a system folder of its own. Root runs it, so nobody can
        // look inside, also when it shows the home folder under its own path.
        let container = "871 640 0:99 / / rw,relatime master:9 - overlay overlay rw\n";
        let part = "871 640 8:2 /images/one / rw,relatime - ext4 /dev/sda2 rw\n";
        let above = home.parent().unwrap();
        for path in [above, &home] {
            for system in [container, part, ""] {
                assert!(kept_in(system, path, path, false), "{system}");
                assert!(!kept_in(system, path, path, true), "{system}");
            }
        }
        // The same for a folder that we have mounted ourselves, such as /tmp.
        let mounted = mounts
            .iter()
            .rfind(|m| folder.starts_with(&m.path))
            .unwrap();
        for system in [container, ""] {
            // Where the folder is on / this line is the system folder itself.
            let own = mounted.path != Path::new("/");
            assert_eq!(kept_in(system, &mounted.path, &mounted.path, false), own);
            assert!(kept_in(system, &mounted.path, Path::new("/data"), false));
        }
        // A service with a protected home has ours.
        let ours = line(Path::new("/"), Path::new("/"));
        let mut kept = |from: &Path, to: &Path, seen| kept_in(&ours, from, to, seen);
        for path in [above, &home] {
            assert!(!kept(path, path, false) && !kept(path, path, true));
            // Under another name it is a sandbox, and nobody knows what it has open.
            assert!(kept(path, Path::new("/srv/data"), false));
        }
        assert!(!kept(&mounted.path, &mounted.path, false));
        assert!(kept(&mounted.path, Path::new("/srv/data"), false));
        // The scratch folder itself, and one item in it.
        assert!(kept(&folder, &folder, false) && !kept(&folder, &folder, true));
        let item = folder.join("delete-me--x");
        fs::create_dir(&item).unwrap();
        assert!(kept(&item, &item, true));
    });
}

#[test]
fn overlay_mounts() {
    let line = br"9 8 0:85 / /m rw - overlay overlay rw,lowerdir=/a\134:b/c:/d\040e,upperdir=/u,workdir=/w,index=off";
    let layers = Mount::parse(line).unwrap().layers;
    assert_eq!(layers, ["/a:b/c", "/d e", "/u"].map(PathBuf::from));
    in_home("sweep::tests::used::overlay_mounts", || {
        let f = Fixture::new();
        let lower = f.put("work/delete-me--lower/file");
        let free = f.put("other/delete-me--free");
        let script = "mkdir /mnt/m && mount -t overlay overlay -o lowerdir=\"$1\":/usr /mnt/m \
            && echo ready && read x";
        let overlay = |script: &str, folder: &Path| {
            let mut c = Command::new("/usr/bin/unshare");
            c.args([
                "-Urm",
                "bash",
                "-c",
                &format!("mount -t tmpfs t /mnt; {script}"),
                "x",
            ]);
            c.arg(folder);
            c
        };
        let folder = lower.parent().unwrap();
        if !overlay(&script.replace("echo ready && read x", "true"), folder)
            .status()
            .is_ok_and(|s| s.success())
        {
            eprintln!("skipped: no overlay mounts on this machine");
            return;
        }
        let child = ready(overlay(script, folder));
        let report = f.sweep().unwrap();
        finish(child);
        assert!(lower.exists() && !free.exists(), "{:?}", report.items);
        assert_eq!(f.sweep().unwrap().ready, 1);
        // The name of the folder can lead through a link.
        f.put("work/delete-me--lower/file");
        let link = settings::home().join("link");
        symlink(folder.parent().unwrap(), &link).unwrap();
        let child = ready(overlay(script, &link.join("delete-me--lower")));
        assert_eq!(f.sweep().unwrap().ready, 0);
        finish(child);
        // The mount names the folder as it was before the mark.
        let before = folder.parent().unwrap().join("lower");
        fs::rename(folder, &before).unwrap();
        let child = ready(overlay(script, &before));
        fs::rename(&before, folder).unwrap();
        assert_eq!(f.sweep().unwrap().ready, 0);
        finish(child);
        // Nothing shows where a relative name starts, so everything stays.
        let relative = format!("cd \"$1\" && {}", script.replace("\"$1\"", "."));
        let child = ready(overlay(&relative, folder));
        assert_eq!(f.sweep().unwrap().ready, 0);
        finish(child);
        assert_eq!(f.sweep().unwrap().ready, 1);
        // Bubblewrap hides which folder it uses. Nothing goes while it runs.
        let item = f.put("work/delete-me--lower/file");
        let mut command = Command::new("/usr/bin/bwrap");
        command
            .args(["--dev-bind", "/", "/", "--overlay-src"])
            .arg(item.parent().unwrap());
        command.args(["--tmp-overlay", "/mnt", "bash", "-c", "echo ready; read x"]);
        let child = ready(command);
        assert_eq!(f.sweep().unwrap().ready, 0);
        finish(child);
        assert_eq!(f.sweep().unwrap().ready, 1);
    });
}
