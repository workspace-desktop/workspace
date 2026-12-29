//! What happens to the repositories in marked items.
use super::*;
use std::os::unix::process::CommandExt;

const URL: &str = "https://example.invalid/x.git";
const TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# A cache.\n";
const OLD: &str = "2020-01-01T00:00:00Z";

pub struct Fixture {
    pub home: PathBuf,
    pub folder: PathBuf,
    pub cfg: Settings,
}

pub fn put(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Run Git with the date of long ago.
fn old(path: &Path, args: &[&str]) {
    let who = [
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
    ];
    let mut cmd = Command::new("/usr/bin/git");
    cmd.current_dir(path).args(who).args(args);
    cmd.env("GIT_COMMITTER_DATE", OLD);
    assert!(cmd.status().unwrap().success());
}

pub fn commit(path: &Path, text: &str) {
    put(&path.join("tracked"), text);
    git(path, &["commit", "-qam", text]);
}

fn read(path: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("/usr/bin/git");
    let out = cmd.current_dir(path).args(args).output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Git got this commit from the remote or sent it there.
fn sent(path: &Path, name: &str, what: &str) {
    let name = format!("refs/remotes/{name}");
    git(path, &["update-ref", "-m", what, &name, "HEAD"]);
}

impl Fixture {
    pub fn new() -> Self {
        rustix::process::umask(Mode::from_raw_mode(0o077));
        let home = settings::home();
        let folder = home.join("Scratch");
        fs::create_dir(&folder).unwrap();
        let mut cfg = blank(&folder);
        cfg.identity = file_id(&directory(&folder).unwrap()).unwrap();
        store(&[&cfg]);
        // The other side of every clone. No branch has the commit of `loose`.
        let origin = home.join("origin");
        git(&home, &["init", "-q", "-b", "main", "origin"]);
        let ignore = "ignored/\nnode_modules/\n.env*\n*.log\n*.pem\n";
        put(&origin.join(".gitignore"), ignore);
        put(&origin.join("deep/file"), "deep");
        put(&origin.join("tracked"), "one");
        git(&origin, &["config", "uploadpack.allowFilter", "true"]);
        old(&origin, &["add", "."]);
        old(&origin, &["commit", "-qm", "one"]);
        old(&origin, &["checkout", "-q", "--detach"]);
        old(&origin, &["commit", "-qm", "loose", "--allow-empty"]);
        old(&origin, &["tag", "loose"]);
        old(&origin, &["tag", "-am", "loose", "signed"]);
        old(&origin, &["checkout", "-q", "main"]);
        put(&origin.join("tracked"), "two");
        old(&origin, &["commit", "-qam", "two"]);
        old(&origin, &["branch", "other"]);
        Self { home, folder, cfg }
    }

    /// A clone that looks as if it came from the network.
    pub fn clone(&self, to: &str, args: &[&str]) -> PathBuf {
        let path = self.folder.join(to);
        let from = format!("file://{}", self.home.join("origin").display());
        let all = [&["clone", "-q"], args, &[&from, path.to_str().unwrap()]].concat();
        git(&self.home, &all);
        git(&path, &["remote", "set-url", "origin", URL]);
        let log = path.join(".git/logs/HEAD");
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.contains(&from));
        fs::write(log, text.replace(&from, URL)).unwrap();
        path
    }

    /// A worktree of a repository outside the scratch folder.
    pub fn worktree(&self, to: &str) -> PathBuf {
        let repo = self.home.join("repo");
        if !repo.exists() {
            let origin = self.home.join("origin");
            let origin = origin.to_str().unwrap();
            git(&self.home, &["clone", "-q", origin, "repo"]);
        }
        let path = self.folder.join(to);
        let at = path.to_str().unwrap();
        git(&repo, &["worktree", "add", "-q", "--detach", at]);
        path
    }

    pub fn mark(&self, name: &str) -> PathBuf {
        let marked = self.folder.join(format!("delete-me--{name}"));
        fs::rename(self.folder.join(name), &marked).unwrap();
        marked
    }

    pub fn clean(&self) -> Report {
        scan_at(&self.cfg, true, now() + 7200).unwrap()
    }

    pub fn run(&self) -> Run<'_> {
        let config = rustix::fs::stat(settings::config()).unwrap();
        let folder = directory(&self.folder).unwrap();
        start(&self.cfg, true, &moment(now() + 7200), config, folder, None).unwrap()
    }

    /// Clean up the marked item until one of these parts comes.
    fn stop_at(&self, marked: &Path, parts: &[&str]) {
        self.stop(marked, parts, || ());
    }

    /// The same, and `then` runs before the next cleanup starts with what is left.
    fn stop(&self, marked: &Path, parts: &[&str], then: impl Fn()) {
        let mut run = self.run();
        let parent = directory(&self.folder).unwrap();
        let item = Path::new(marked.file_name().unwrap());
        let fd = child(&parent, item, OFlags::PATH).unwrap();
        let before = rustix::fs::fstat(&fd).unwrap();
        for part in parts {
            let part = rustix::fs::stat(marked.join(part)).unwrap();
            run.own.insert(part.st_ino);
        }
        assert!(run.claim(&parent, item, &fd, &before, 0, None).is_err());
        then();
        run.restore().map_err(Error::from).unwrap();
    }

    /// The power goes after so many steps. True when the item had gone before that.
    pub fn cut(&self, marked: &Path, after: usize, forced: bool) -> bool {
        let mut run = self.run();
        run.forced = forced;
        if forced {
            run.cutoff = i64::MAX;
        }
        let parent = directory(&self.folder).unwrap();
        let item = Path::new(marked.file_name().unwrap());
        let fd = child(&parent, item, OFlags::PATH).unwrap();
        let before = rustix::fs::fstat(&fd).unwrap();
        run.cut.after.set(Some(after));
        let gone = run.claim(&parent, item, &fd, &before, 0, None).is_ok();
        let journal = run.journal().unwrap();
        journal.set_len(0).unwrap();
        if !gone {
            let on_disk = run.cut.on_disk.borrow();
            std::os::unix::fs::FileExt::write_all_at(journal, &on_disk, 0).unwrap();
        }
        run.restore().map_err(Error::from).unwrap();
        gone || !marked.exists()
    }

    /// Delete the marked item right after `then` has run, which is after the check.
    fn late(&self, name: &str, then: impl Fn()) -> Result<()> {
        let mut run = self.run();
        let parent = directory(&self.folder).unwrap();
        let item = PathBuf::from(format!("delete-me--{name}"));
        let fd = child(&parent, &item, OFlags::PATH).unwrap();
        let before = rustix::fs::fstat(&fd).unwrap();
        let repos = run.repositories(&item, &fd, vec![PathBuf::new()], &mut Problems::new(false));
        then();
        assert_eq!(run.used(&item, &[]), None);
        run.remove(&parent, &item, &fd, &before, Some(repos.unwrap()), None)
    }

    /// Mark these items and clean up. An item with an empty reason has to go.
    fn expect(&self, cases: &[(&str, &str)]) {
        let marked: Vec<_> = cases.iter().map(|(name, _)| self.mark(name)).collect();
        let preview = scan_at(&self.cfg, false, now() + 7200).unwrap();
        assert!(marked.iter().all(|path| path.exists()));
        let report = self.clean();
        // Cleanup stops at the first problem, and a preview lists all of them.
        assert_eq!(report.items.len(), preview.items.len());
        for ((item, first), (same, all)) in report.items.iter().zip(&preview.items) {
            assert!(item == same && all.starts_with(first), "{first}: {all}");
            assert_eq!(first.is_empty(), all.is_empty(), "{first}: {all}");
        }
        for ((name, wanted), path) in cases.iter().zip(marked) {
            let marked = format!("delete-me--{name}");
            let found = report.items.iter().find(|(item, _)| *item == marked);
            let reason = &found.unwrap().1;
            assert_eq!(reason.is_empty(), wanted.is_empty(), "{name}: {reason}");
            assert!(reason.contains(wanted), "{name}: {reason}");
            assert_eq!(path.exists(), !wanted.is_empty(), "{name}");
        }
        assert_eq!(report.prune_failed, 0);
    }
}

const COMMITS: &str = "This clone has commits that no remote has.";
const PUSH: &str = "update by push";
const CHANGES: &str = "This clone has uncommitted changes.";

#[test]
fn saved_commits() {
    in_home("sweep::tests::repos::saved_commits", || {
        let f = Fixture::new();
        f.clone("full", &[]);
        f.clone("shallow", &["--depth", "1"]);
        let tag = f.clone("tag", &["--depth", "1", "--branch", "loose"]);
        assert_eq!(read(&tag, &["for-each-ref", "refs/remotes"]), "");
        f.clone("below/one", &[]);
        f.clone("below/deep/two", &[]);
        // This ref points at a branch that went away, so it held nothing.
        let dangling = f.clone("dangling", &[]);
        git(
            &dangling,
            &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/x"],
        );
        // Git leaves out the user when it writes down the address.
        let ssh = f.clone("ssh", &[]);
        git(
            &ssh,
            &["remote", "set-url", "origin", "git@example.invalid:x"],
        );
        let log = ssh.join(".git/logs/HEAD");
        let text = fs::read_to_string(&log).unwrap();
        fs::write(log, text.replace(URL, "example.invalid:x")).unwrap();
        // A push moves the ref of its remote, and so does a fetch.
        for what in [PUSH, "fetch -q origin main: fast-forward"] {
            let path = f.clone(what.split(' ').next().unwrap(), &[]);
            commit(&path, "mine");
            sent(&path, "origin/main", what);
        }
        // Settings and the instructions say that dropped commits go.
        let dropped = f.clone("dropped", &[]);
        commit(&dropped, "mine");
        git(&dropped, &["reset", "-q", "--hard", "origin/main"]);
        // Nothing but the last fetch has this commit.
        let fetched = f.clone("fetched", &[]);
        let commit_id = read(&f.home.join("origin"), &["rev-parse", "loose"]);
        git(&fetched, &["checkout", "-q", "loose"]);
        git(&fetched, &["tag", "-d", "loose", "signed"]);
        let line = format!("{commit_id}\t\ttag 'loose' of example.invalid:x\n");
        fs::write(fetched.join(".git/FETCH_HEAD"), line).unwrap();
        f.expect(&[
            ("full", ""),
            ("shallow", ""),
            ("ssh", ""),
            ("update", ""),
            ("fetch", ""),
            ("dangling", ""),
            ("tag", ""),
            ("below", ""),
            ("dropped", ""),
            ("fetched", ""),
        ]);
    });
}

#[test]
fn unsaved_commits() {
    in_home("sweep::tests::repos::unsaved_commits", || {
        let f = Fixture::new();
        let origin = f.home.join("origin");
        commit(&f.clone("branch", &[]), "mine");
        let other = f.clone("other", &[]);
        git(&other, &["checkout", "-qb", "side"]);
        commit(&other, "mine");
        git(&other, &["checkout", "-q", "main"]);
        let detached = f.clone("detached", &["--depth", "1"]);
        git(&detached, &["checkout", "-q", "--detach"]);
        commit(&detached, "mine");
        let stash = f.clone("stash", &[]);
        put(&stash.join("tracked"), "mine");
        git(&stash, &["stash", "-q"]);
        // Only the newest stash is a ref.
        let stashes = f.clone("stashes", &[]);
        for text in ["first", "second"] {
            put(&stashes.join("tracked"), text);
            git(&stashes, &["stash", "-q"]);
        }
        let wip = ["update-ref", "-m", PUSH, "refs/remotes/origin/wip", "stash"];
        git(&stashes, &wip);
        git(&f.clone("note", &[]), &["notes", "add", "-m", "mine"]);
        // Nobody sent this commit, whatever the ref is called.
        let hand = f.clone("hand", &[]);
        commit(&hand, "mine");
        git(&hand, &["update-ref", "refs/remotes/origin/mine", "HEAD"]);
        // A new name for the remote adds a line to the history of its refs.
        let renamed = f.clone("renamed", &[]);
        commit(&renamed, "mine");
        git(
            &renamed,
            &["update-ref", "refs/remotes/origin/mine", "HEAD"],
        );
        git(&renamed, &["remote", "rename", "origin", "upstream"]);
        let log = renamed.join(".git/logs/refs/remotes/upstream/mine");
        assert!(fs::read_to_string(log).unwrap().contains("remote: renamed"));
        // Git can be told to write no history, for a new ref or for a change.
        let quiet = f.clone("quiet", &[]);
        let silent = f.clone("silent", &[]);
        sent(&silent, "origin/main", PUSH);
        for (path, name) in [(&quiet, "mine"), (&silent, "main")] {
            commit(path, "mine");
            let name = format!("refs/remotes/origin/{name}");
            let log = path.join(".git/logs").join(&name);
            let text = fs::read(&log).unwrap_or_default();
            git(path, &["update-ref", &name, "HEAD"]);
            fs::write(&log, text).unwrap();
        }
        fs::remove_file(quiet.join(".git/logs/refs/remotes/origin/mine")).unwrap();
        // From another remote, which is a folder.
        let backup = f.clone("backup", &[]);
        git(
            &backup,
            &["remote", "add", "backup", origin.to_str().unwrap()],
        );
        git(&backup, &["tag", "-d", "loose", "signed"]);
        let to = "loose:refs/remotes/origin/loose";
        git(&backup, &["fetch", "-q", "--no-tags", "backup", to]);
        let number = f.clone("number", &[]);
        git(&number, &["remote", "add", "123", origin.to_str().unwrap()]);
        git(&number, &["tag", "-d", "loose", "signed"]);
        git(&number, &["fetch", "-q", "--no-tags", "123", to]);
        let symref = f.clone("symref", &[]);
        commit(&symref, "mine");
        let to = [
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/heads/main",
        ];
        git(&symref, &to);
        let folder = f.clone("folder", &[]);
        git(&folder, &["tag", "-d", "loose", "signed"]);
        let to = "loose:refs/remotes/origin/loose";
        let from = ["fetch", "-q", "--no-tags", origin.to_str().unwrap(), to];
        git(&folder, &from);
        // A tag that came after the clone, and nothing says any more who sent it.
        let cut = f.clone("cut", &["--depth", "1"]);
        let from = format!("file://{}", f.home.join("origin").display());
        git(
            &cut,
            &["fetch", "-q", "--depth", "1", &from, "tag", "loose"],
        );
        fs::remove_file(cut.join(".git/FETCH_HEAD")).unwrap();
        for (name, to) in [("newtag", "refs/tags/mine"), ("ref", "refs/t3/mine")] {
            let path = f.clone(name, &[]);
            commit(&path, "mine");
            git(&path, &["update-ref", to, "HEAD"]);
            git(&path, &["reset", "-q", "--hard", "origin/main"]);
        }
        // An old tag proves nothing without the time of the clone.
        let nolog = f.clone("nolog", &[]);
        fs::remove_file(nolog.join(".git/logs/HEAD")).unwrap();
        let blob = f.clone("blob", &[]);
        git(&blob, &["update-ref", "refs/t3/blob", "HEAD:tracked"]);
        // Fetched from a folder on this computer.
        let local = f.clone("fetched", &[]);
        git(&local, &["checkout", "-q", "loose"]);
        git(&local, &["tag", "-d", "loose", "signed"]);
        git(&local, &["fetch", "-q", origin.to_str().unwrap(), "loose"]);
        for (name, url) in [
            ("path", origin.to_str().unwrap().to_owned()),
            ("file", format!("file://{}", origin.display())),
        ] {
            // Without the line of the clone, its commit is not saved either.
            let path = f.clone(name, &[]);
            git(&path, &["remote", "set-url", "origin", &url]);
            fs::remove_file(path.join(".git/logs/HEAD")).unwrap();
        }
        let gone = f.clone("gone", &[]);
        git(&gone, &["fetch", "-q", origin.to_str().unwrap(), "loose"]);
        git(&gone, &["update-ref", "refs/remotes/gone/x", "loose"]);
        // The folder it came from can have had branches of its own.
        let from = f.clone("from", &[]);
        let log = from.join(".git/logs/HEAD");
        let text = fs::read_to_string(&log).unwrap();
        fs::write(&log, text.replace(URL, origin.to_str().unwrap())).unwrap();
        // One remote with the name of another in front of its own.
        let nested = f.clone("nested", &[]);
        git(&nested, &["config", "remote.origin/mine.url", "../x"]);
        commit(&nested, "mine");
        sent(&nested, "origin/mine/x", PUSH);
        let instead = f.clone("instead", &[]);
        git(&instead, &["config", "url./home/.insteadOf", "https://"]);
        let push = f.clone("push", &[]);
        git(&push, &["config", "url.x.pushInsteadOf", "https://"]);
        // A push moves the refs of a remote too, wherever it goes.
        let pushed = f.clone("pushed", &[]);
        git(&pushed, &["config", "remote.origin.pushurl", "../x"]);
        commit(&pushed, "mine");
        sent(&pushed, "origin/main", PUSH);
        // Git skips an empty ref and lists the others.
        for (name, file) in [("work", "refs/heads/work"), ("stashed", "refs/stash")] {
            let path = f.clone(name, &[]);
            commit(&path, "mine");
            git(&path, &["update-ref", file, "HEAD"]);
            git(&path, &["reset", "-q", "--hard", "origin/main"]);
            fs::write(path.join(".git").join(file), "").unwrap();
        }
        let named = f.clone("named", &[]);
        let heads = named.join(".git/refs/heads");
        fs::copy(heads.join("main"), heads.join("a..b")).unwrap();
        commit(&f.clone("below/one", &[]), "mine");
        let damaged = "This clone has a damaged Git ref.";
        f.expect(&[
            ("work", damaged),
            ("stashed", damaged),
            ("named", damaged),
            ("push", "Could not verify this clone."),
            ("pushed", COMMITS),
            ("branch", COMMITS),
            ("other", COMMITS),
            ("detached", COMMITS),
            ("stash", "This clone has a stash."),
            ("stashes", "This clone has a stash."),
            ("hand", COMMITS),
            ("renamed", COMMITS),
            ("quiet", COMMITS),
            ("silent", COMMITS),
            ("backup", COMMITS),
            ("number", COMMITS),
            ("folder", COMMITS),
            ("symref", COMMITS),
            ("cut", COMMITS),
            ("note", COMMITS),
            ("newtag", COMMITS),
            ("ref", COMMITS),
            ("nolog", COMMITS),
            ("blob", "This clone has a Git ref that leads to no commit."),
            ("fetched", COMMITS),
            ("path", COMMITS),
            ("file", COMMITS),
            ("gone", COMMITS),
            ("from", "This clone was cloned from this computer"),
            ("nested", COMMITS),
            ("instead", "Could not verify this clone."),
            ("below", "one has commits that no remote has."),
        ]);
    });
}

#[test]
fn files() {
    in_home("sweep::tests::repos::files", || {
        let f = Fixture::new();
        for kind in ["clone", "tree"] {
            let make = |name: &str| {
                let name = format!("{kind}-{name}");
                match kind {
                    "clone" => f.clone(&name, &[]),
                    _ => f.worktree(&name),
                }
            };
            put(&make("changed").join("tracked"), "mine");
            let staged = make("staged");
            put(&staged.join("tracked"), "mine");
            git(&staged, &["add", "tracked"]);
            put(&staged.join("tracked"), "two");
            put(&make("untracked").join("new/file"), "mine");
            // The new folder has the name of a file in the commit.
            let replaced = make("replaced");
            fs::remove_file(replaced.join("tracked")).unwrap();
            put(&replaced.join("tracked/file"), "mine");
            put(&make("env").join(".env"), "KEY=1");
            put(&make("local").join("app/.env.local"), "KEY=1");
            put(&make("pem").join("deep/my.pem"), "KEY");
            let ignored = make("ignored");
            put(&ignored.join("ignored/file"), "out");
            put(&ignored.join("ignored/target/x/.env"), "KEY=1");
            put(&ignored.join("ignored/cache/CACHEDIR.TAG"), TAG);
            put(&ignored.join("ignored/cache/cert.pem"), "KEY");
            put(&ignored.join("node_modules/x/test.pem"), "KEY");
            put(&ignored.join(".env.example"), "KEY=");
            let inside = make("inside");
            put(&inside.join("ignored/secrets/.env"), "KEY=1");
            put(&inside.join("ignored/data.sqlite"), "data");
            put(&ignored.join("a.log"), "log");
            // An interrupted cleanup leaves some files out.
            fs::remove_file(make("missing").join("deep/file")).unwrap();
        }
        // Only this clone ignores the notes. The rest of the list is for builds.
        for (name, file) in [("exclude", "NOTES.md"), ("excluded", "app/target/x/a.key")] {
            let path = f.clone(name, &[]);
            let list = "# own files\n/NOTES.md\ntarget/\n";
            put(&path.join(".git/info/exclude"), list);
            put(&path.join(file), "mine");
        }
        put(&f.clone("target", &[]).join("target/file"), "mine");
        // Only this clone ignores the keys, and their build folders have tracked files.
        for (name, file, key) in [
            ("vendored", "vendor/app/code", "vendor/app/.env"),
            ("signing", "build/code", "build/signing.key"),
            ("build", "build/code", "build/.env"),
            ("vendor", "vendor/code", "vendor/.env"),
            ("lone", "vendor/code", "vendor/app/deep/.env"),
        ] {
            let path = f.clone(name, &[]);
            put(&path.join(file), "code");
            put(&path.join(".gitignore"), "ignored/\n");
            git(&path, &["add", "."]);
            commit(&path, "code");
            sent(&path, "origin/main", PUSH);
            put(&path.join(".git/info/exclude"), &format!("/{key}\n"));
            put(&path.join(key), "KEY=1");
        }
        let many = f.clone("many", &[]).join("ignored/many");
        fs::create_dir_all(&many).unwrap();
        for i in 0..1001 {
            fs::write(many.join(i.to_string()), "").unwrap();
        }
        let path = f.folder.join("many");
        put(&path.join(".git/info/exclude"), "/vendor/my.key\n");
        put(&path.join("vendor/my.key"), "KEY");
        let most = f.clone("most", &[]).join("ignored");
        for i in 0..1001 {
            put(&most.join(i.to_string()), "");
        }
        // Only this clone ignores the folders. A folder that also everybody else ignores, or
        // that is itself for builds, does not count.
        for (name, key) in [
            ("folder", "vendor/private/x/my.key"),
            ("built", "vendor/private/dist/my.key"),
            ("alone", "private/vendor/my.key"),
            ("inner", "private/node_modules/x/my.key"),
        ] {
            let path = f.clone(name, &[]);
            put(&path.join("vendor/code"), "code");
            git(&path, &["add", "."]);
            commit(&path, "code");
            sent(&path, "origin/main", PUSH);
            put(
                &path.join(".git/info/exclude"),
                "/private/\n/vendor/private/\n/vendor/build/\n",
            );
            put(&path.join(key), "KEY");
            put(&path.join("vendor/build/x/my.key"), "KEY");
            put(&path.join("private/dist/out"), "out");
        }
        // A cache does not count. The files around it do.
        let cached = f.clone("cached", &[]).join("ignored");
        for i in 0..1000 {
            put(&cached.join(format!("b/{}/{i}", i % 9)), "");
        }
        put(&cached.join("b/CACHEDIR.TAG"), TAG);
        for i in 0..999 {
            put(&cached.join(format!("a/{i}")), "");
        }
        put(&cached.join("c/file"), "");
        f.clone("behind", &[]);
        put(&f.folder.join("behind/ignored/b/CACHEDIR.TAG"), TAG);
        put(&f.folder.join("behind/ignored/b/x/file"), "");
        put(&f.folder.join("behind/ignored/c/.env"), "KEY=1");
        // Only the list of the user ignores this one.
        let list = f.home.join("list");
        fs::write(&list, "/mine\n").unwrap();
        let user = f.clone("user", &[]);
        git(
            &user,
            &["config", "core.excludesFile", list.to_str().unwrap()],
        );
        put(&user.join("mine"), "mine");
        // The index says that this file is as in the commit.
        let hidden = f.clone("hidden", &[]);
        git(&hidden, &["update-index", "--assume-unchanged", "tracked"]);
        put(&hidden.join("tracked"), "mine");
        let skipped = f.clone("skipped", &[]);
        git(&skipped, &["update-index", "--skip-worktree", "tracked"]);
        put(&skipped.join("tracked"), "mine");
        // A submodule that nobody fetched. Git says nothing about files in there.
        for (name, file) in [("unfetched", None), ("stray", Some("sub/deep/mine"))] {
            let path = f.clone(name, &[]);
            let link = "160000,1234567890123456789012345678901234567890,sub";
            git(&path, &["update-index", "--add", "--cacheinfo", link]);
            git(&path, &["commit", "-qm", "sub"]);
            sent(&path, "origin/sub", PUSH);
            fs::create_dir_all(path.join("sub")).unwrap();
            file.iter().for_each(|file| put(&path.join(file), "mine"));
        }
        // A partial clone does not have the files that it leaves out.
        let partial = ["--filter=blob:none", "--sparse", "--depth", "1"];
        let sparse = f.clone("sparse", &partial);
        assert!(!sparse.join("deep").exists());
        put(&f.clone("lazy", &partial).join("deep/file"), "mine");

        let key = "an ignored file that can be the only copy, ";
        let (env, local, pem) = (
            format!("{key}.env."),
            format!("{key}app/.env.local."),
            format!("{key}deep/my.pem."),
        );
        let inside = "ignored files that can be the only copy: ";
        let tree = "This worktree has uncommitted changes.";
        f.expect(&[
            ("clone-changed", CHANGES),
            ("clone-staged", CHANGES),
            (
                "clone-untracked",
                "This clone has an untracked file, new/file.",
            ),
            ("clone-replaced", "an untracked file, tracked/file."),
            ("clone-env", &env),
            ("clone-local", &local),
            ("clone-pem", &pem),
            ("clone-ignored", ""),
            ("clone-inside", inside),
            ("clone-missing", ""),
            ("tree-changed", tree),
            ("tree-staged", tree),
            (
                "tree-untracked",
                "This worktree has an untracked file, new/file.",
            ),
            ("tree-replaced", "an untracked file, tracked/file."),
            ("tree-env", &env),
            ("tree-local", &local),
            ("tree-pem", &pem),
            ("tree-ignored", ""),
            ("tree-inside", inside),
            ("tree-missing", ""),
            ("exclude", "This clone has an untracked file, NOTES.md."),
            ("excluded", ""),
            ("target", "an untracked file, target/file."),
            ("vendored", "can be the only copy, vendor/app/.env."),
            ("signing", "can be the only copy, build/signing.key."),
            ("build", "can be the only copy, build/.env."),
            ("vendor", "can be the only copy, vendor/.env."),
            ("lone", "can be the only copy, vendor/app/deep/.env."),
            ("cached", ""),
            ("folder", "can be the only copy, vendor/private/x/my.key."),
            ("built", "can be the only copy, vendor/private/dist/my.key."),
            ("alone", "can be the only copy, private/vendor/my.key."),
            ("inner", ""),
            ("behind", "can be the only copy, ignored/c/.env."),
            ("many", "can be the only copy, vendor/my.key."),
            ("most", "This clone has too many ignored files to check."),
            ("user", "an untracked file, mine."),
            ("hidden", CHANGES),
            ("skipped", CHANGES),
            ("unfetched", ""),
            (
                "stray",
                "This clone has untracked files in the submodule sub.",
            ),
            ("sparse", ""),
            ("lazy", CHANGES),
        ]);

        // The lists that Git made before an error count too.
        let path = f.clone("error", &[]);
        put(&path.join("mine"), "mine");
        put(&path.join(".env"), "KEY=1");
        put(&path.join("build/signing.key"), "KEY");
        let list = path.join(".git/info/exclude");
        put(&list, "");
        fs::set_permissions(&list, fs::Permissions::from_mode(0o000)).unwrap();
        f.mark("error");
        let (reason, offer) = f.kept("delete-me--error");
        for part in [
            "untracked files: build/signing.key, mine.",
            "copy, .env.",
            "Permission denied",
        ] {
            assert!(reason.contains(part), "{part}: {reason}");
        }
        assert!(offer.unwrap().git);

        // The same with the button. It names the key, and a key after the preview is new.
        let many = f.folder.join("delete-me--many");
        let (reason, offer) = f.kept("delete-me--many");
        assert!(reason.contains("too many") && reason.contains("vendor/my.key"));
        assert_eq!(f.confirm(&offer.unwrap()).ready, 1);
        assert!(!many.exists());
        for file in ["build/.env", "vendor/.env"] {
            let path = f.clone("late", &[]);
            put(&path.join("build/code"), "code");
            put(&path.join("vendor/code"), "code");
            put(&path.join(".gitignore"), "ignored/\n");
            git(&path, &["add", "."]);
            commit(&path, "code");
            put(&path.join(".git/info/exclude"), ".env\n");
            let key = f.mark("late").join(file);
            let offer = f.kept("delete-me--late").1.unwrap();
            put(&key, "KEY=1");
            assert_eq!(f.confirm(&offer).ready, 0);
            assert!(key.exists());
            let (reason, offer) = f.kept("delete-me--late");
            assert!(
                reason.contains(COMMITS) && reason.contains(file),
                "{reason}"
            );
            assert_eq!(f.confirm(&offer.unwrap()).ready, 1);
            assert!(!key.exists());
        }
    });
}

#[test]
fn nested_worktrees() {
    in_home("sweep::tests::repos::nested_worktrees", || {
        let f = Fixture::new();
        let admin = f.home.join("repo/.git/worktrees");
        // In a plain folder, in a worktree, and both with one more next to it.
        f.worktree("plain/build/lib-a");
        f.worktree("plain/build/lib-b");
        f.worktree("outer");
        f.worktree("outer/ignored/lib-c");
        // Marked from the start, so it still has its first name.
        f.worktree("delete-me--named/lib-d");
        commit(&f.worktree("commit/lib-e"), "mine");
        put(&f.worktree("change/lib-f").join("tracked"), "mine");
        // The folder with the first name has a worktree again.
        f.worktree("again/lib-g");
        f.worktree("moved/here/lib-h");
        fs::rename(f.folder.join("moved/here"), f.folder.join("moved/there")).unwrap();
        // Not the name that Git knows.
        f.worktree("name/lib-i");
        fs::rename(f.folder.join("name"), f.folder.join("unrelated")).unwrap();
        // The repository of a worktree is in the same item.
        let clone = f.clone("delete-me--both/repo", &[]);
        let at = f.folder.join("delete-me--both/lib-j");
        git(
            &clone,
            &["worktree", "add", "-q", "--detach", at.to_str().unwrap()],
        );
        // The same in a cache, where nothing checks the repository itself.
        let cached = f.folder.join("delete-me--cached");
        let clone = f.clone("delete-me--cached/cache/git/db/repo", &[]);
        put(&cached.join("cache/CACHEDIR.TAG"), TAG);
        commit(&clone, "mine");
        let last = cached.join("lib-k");
        let to = last.to_str().unwrap();
        git(&clone, &["worktree", "add", "-q", "--detach", to]);
        let module = f.clone("module", &[]);
        put(
            &module.join("ignored/sub/.git"),
            "gitdir: ../../.git/modules/sub",
        );
        assert_eq!(fs::read_dir(&admin).unwrap().count(), 10);

        // A folder and a worktree in it, both marked, need the clone next to them.
        let tree = f.folder.join("group/lib-m");
        let needed = f.clone("needed", &[]);
        let to = tree.to_str().unwrap();
        git(&needed, &["worktree", "add", "-q", "--detach", to]);
        put(&tree.join("tracked"), "mine");
        fs::rename(&tree, f.folder.join("group/delete-me--lib-m")).unwrap();
        fs::rename(f.folder.join("group"), f.folder.join("delete-me--group")).unwrap();

        let again = f.mark("again");
        put(&f.folder.join("again/lib-g/.git"), "gitdir: elsewhere");
        fs::rename(again, f.folder.join("again-1")).unwrap();
        f.expect(&[
            ("plain", ""),
            ("outer", ""),
            ("needed", "Another checkout needs this clone."),
            ("commit", "lib-e has commits that no branch or remote has."),
            ("change", "lib-f has uncommitted changes."),
            ("again-1", "Could not verify lib-g."),
            ("moved", "Could not verify there/lib-h."),
            ("unrelated", "Could not verify lib-i."),
            ("module", "The repository of ignored/sub does not know it"),
        ]);
        assert!(!f.folder.join("delete-me--named").exists());
        assert!(at.exists() && clone.exists() && last.exists());
        let mut left: Vec<_> = fs::read_dir(&admin)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["lib-e", "lib-f", "lib-g", "lib-h", "lib-i"]);
    });
}

#[test]
fn clones_in_use() {
    in_home("sweep::tests::repos::clones_in_use", || {
        let f = Fixture::new();
        let add = |clone: &Path, name: &str| {
            let at = f.home.join(name);
            git(
                clone,
                &["worktree", "add", "-q", "--detach", at.to_str().unwrap()],
            );
            at
        };
        add(&f.clone("linked", &[]), "elsewhere");
        // These worktrees are gone. One had a commit, one a ref, one is locked.
        let gone = |name: &str, last: &dyn Fn(&Path, &Path)| {
            let clone = f.clone(name, &[]);
            let at = add(&clone, &format!("{name}-tree"));
            last(&clone, &at);
            fs::remove_dir_all(at).unwrap();
        };
        gone("gone", &|_, _| ());
        gone("commit", &|_, at| commit(at, "mine"));
        gone("refs", &|_, at| {
            commit(at, "mine");
            git(at, &["update-ref", "refs/worktree/mine", "HEAD"]);
            git(at, &["reset", "-q", "--hard", "origin/main"]);
        });
        // Only the index of the missing worktree has this.
        gone("staged", &|_, at| {
            put(&at.join("tracked"), "mine");
            git(at, &["add", "tracked"]);
        });
        // This one is only marked, and goes later.
        let waits = add(&f.clone("waits", &[]), "waits-tree");
        fs::rename(waits, f.home.join("delete-me--waits-tree-2")).unwrap();
        // Another scratch space can have another mark.
        let other = add(&f.clone("other", &[]), "other-tree");
        fs::rename(other, f.home.join("trash.other-tree")).unwrap();
        // Nobody can look for this one.
        let closed = f.home.join("closed");
        fs::create_dir(&closed).unwrap();
        let tree = add(&f.clone("closed-main", &[]), "closed/tree");
        fs::rename(tree, closed.join("delete-me--tree")).unwrap();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o300)).unwrap();
        // The worktrees with these names belong to other repositories.
        gone("similar", &|_, _| ());
        add(&f.folder.join("linked"), "delete-me--similar-tree");
        let link = f.home.join("delete-me--similar-trees/.git");
        put(&link, "gitdir: /elsewhere/.git/worktrees/similar-trees");
        // Here a folder around it is marked, and stays because of an unsaved file. There is
        // a new one in its place.
        let deep = add(&f.clone("inside", &[]), "Scratch/around/deep/tree");
        put(&deep.join("mine"), "");
        f.mark("around");
        put(&f.folder.join("around/new"), "");
        // Here the item itself has the mark and the name of the missing worktree.
        let same = f.clone("same-main", &[]);
        fs::remove_dir_all(add(&same, "Scratch/same")).unwrap();
        gone("damaged", &|clone, at| {
            git(at, &["update-ref", "refs/worktree/mine", "HEAD"]);
            let entry = clone.join(".git/worktrees/damaged-tree");
            fs::write(entry.join("refs/worktree/mine"), "").unwrap();
        });
        gone("locked", &|clone, at| {
            git(clone, &["worktree", "lock", at.to_str().unwrap()]);
        });
        fs::create_dir(f.clone("annex", &[]).join(".git/annex")).unwrap();
        fs::create_dir(f.clone("reftable", &[]).join(".git/reftable")).unwrap();
        let modules = f.clone("modules", &[]);
        git(&modules, &["init", "-q", "--bare", ".git/modules/sub"]);
        fs::create_dir(f.clone("empty", &[]).join(".git/modules")).unwrap();
        put(&f.clone("merge", &[]).join(".git/MERGE_HEAD"), "");
        // Its files are in another folder.
        let far = f.clone("far", &[]);
        git(&far, &["config", "core.worktree", f.home.to_str().unwrap()]);
        // Somebody hid a repository in here.
        let hidden = f.clone("hidden", &[]);
        git(&hidden, &["init", "-q", "--bare", ".git/mine"]);
        let twice = f.clone("twice", &[]);
        git(&twice, &["init", "-q", ".git/mine"]);
        let bare = f.folder.join("bare");
        fs::create_dir(&bare).unwrap();
        git(&bare, &["init", "-q", "--bare", "store.git"]);
        let link = f.clone("link", &[]);
        fs::rename(link.join(".git"), f.home.join("real")).unwrap();
        symlink(f.home.join("real"), link.join(".git")).unwrap();
        for n in 0..257 {
            fs::create_dir_all(f.folder.join(format!("many/{n}/.git"))).unwrap();
        }
        let internal = "This folder contains Git's internal files.";
        let needed = "Another checkout needs this clone.";
        f.expect(&[
            ("linked", needed),
            ("staged", needed),
            ("waits", needed),
            ("other", needed),
            ("closed-main", "Could not verify this clone."),
            ("similar", ""),
            ("inside", needed),
            ("annex", "This clone has files of git-annex."),
            ("reftable", "Could not verify this clone."),
            ("same-main", ""),
            ("damaged", "This clone has a damaged Git ref."),
            ("gone", ""),
            ("commit", COMMITS),
            ("refs", "This clone has Git refs of its own."),
            ("locked", "Git is using this clone."),
            ("modules", "This clone has submodules of its own."),
            ("empty", ""),
            ("merge", "Git is using this clone."),
            ("far", "Could not verify this clone."),
            (
                "hidden",
                ".git/mine is a Git repository without a checkout.",
            ),
            ("twice", internal),
            ("bare", "store.git is a Git repository without a checkout."),
            ("link", "Could not verify this worktree."),
            ("many", "more than 256 Git repositories"),
        ]);
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
    });
}

#[test]
fn caches() {
    in_home("sweep::tests::repos::caches", || {
        let f = Fixture::new();
        for name in ["tagged", "untagged", "wrong", "linked"] {
            let cache = f.folder.join(name).join("git");
            fs::create_dir_all(cache.join("db")).unwrap();
            git(&cache, &["init", "-q", "--bare", "db/one"]);
            commit(&f.clone(&format!("{name}/git/checkouts/one"), &[]), "any");
        }
        put(&f.folder.join("tagged/git/CACHEDIR.TAG"), TAG);
        put(
            &f.folder.join("wrong/git/CACHEDIR.TAG"),
            "Signature: 8a477f59",
        );
        put(&f.home.join("tag"), TAG);
        let link = f.folder.join("linked/git/CACHEDIR.TAG");
        symlink(f.home.join("tag"), link).unwrap();
        // The tag of uv is further up. It also has an empty `.git` file.
        let uv = f.folder.join("uv");
        git(
            &f.home,
            &["init", "-q", "--bare", "Scratch/uv/git-v0/db/one"],
        );
        commit(&f.clone("uv/git-v0/checkouts/one/two", &[]), "any");
        put(&uv.join("sdists-v9/.git"), "");
        put(&uv.join("CACHEDIR.TAG"), TAG);
        // Without a tag such a file says nothing.
        put(&f.folder.join("empty/.git"), "");
        // People work below a tag too. Only the names of Cargo and uv are enough.
        for name in ["tree", "unpushed", "saved", "store", "other"] {
            put(&f.folder.join(name).join("target/CACHEDIR.TAG"), TAG);
        }
        put(&f.worktree("tree/target/try").join("tracked"), "mine");
        commit(&f.clone("unpushed/target/src/one", &[]), "mine");
        f.clone("saved/target/src/one", &[]);
        f.worktree("saved/target/two");
        for path in ["store/target/db/one", "other/target/git/mine/one"] {
            let path = f.folder.join(path);
            git(&f.home, &["init", "-q", "--bare", path.to_str().unwrap()]);
        }
        // A checkout is no cache, whatever is in it.
        let checkout = f.clone("checkout", &[]);
        put(&checkout.join("CACHEDIR.TAG"), TAG);
        git(&checkout, &["init", "-q", "--bare", "ignored/git/db/one"]);
        // A cache can be in use like everything else.
        put(&f.folder.join("busy/CACHEDIR.TAG"), TAG);
        let open = f.folder.join("busy/git/db/one/.git/file");
        put(&open, "");
        let mut user = Command::new("/usr/bin/sleep")
            .arg("60")
            .stdin(File::open(open).unwrap())
            .spawn()
            .unwrap();
        let bare = "one is a Git repository without a checkout.";
        f.expect(&[
            ("tagged", ""),
            ("untagged", bare),
            ("wrong", bare),
            ("linked", bare),
            ("uv", ""),
            ("empty", "Could not verify this worktree."),
            ("tree", "target/try has uncommitted changes."),
            ("unpushed", "target/src/one has commits that no remote has."),
            ("saved", ""),
            ("store", bare),
            ("other", bare),
            ("checkout", bare),
            ("busy", "A process is using this item."),
        ]);
        user.kill().unwrap();
        user.wait().unwrap();
    });
}

#[test]
fn settings_run_nothing() {
    in_home("sweep::tests::repos::settings_run_nothing", || {
        let f = Fixture::new();
        let ran = f.home.join("ran");
        let program = f.home.join("program");
        let text = format!("#!/bin/sh\necho \"$0 $@\" >> '{}'\n", ran.display());
        put(&program, &text);
        fs::set_permissions(&program, Permissions::from_mode(0o700)).unwrap();
        let run = program.to_str().unwrap();
        let prepare = |clone: &Path| {
            let admin = clone.join(".git");
            put(&admin.join("info/attributes"), "* filter=x diff=x\n");
            for hook in [
                "post-index-change",
                "reference-transaction",
                "post-checkout",
            ] {
                fs::copy(&program, admin.join("hooks").join(hook)).unwrap();
            }
            let more = "[filter \"x\"]\n\tclean = RUN\n[diff]\n\texternal = RUN\n\
                [core]\n\tfsmonitor = RUN\n\tsshCommand = RUN\n\tpager = RUN\n\
                [diff \"x\"]\n\ttextconv = RUN\n\tcommand = RUN\n";
            put(&f.home.join("more"), &more.replace("RUN", run));
            let text = format!("[include]\n\tpath = {}\n", f.home.join("more").display());
            let config = admin.join("config");
            fs::write(&config, fs::read_to_string(&config).unwrap() + &text).unwrap();
        };
        prepare(&f.clone("clean", &[]));
        let changed = f.clone("changed", &[]);
        put(&changed.join("tracked"), "mine");
        prepare(&changed);
        // Reading a file that the clone left out would fetch it.
        let partial = ["--filter=blob:none", "--sparse"];
        let lazy = f.clone("lazy", &partial);
        git(
            &lazy,
            &["remote", "set-url", "origin", "ssh://git@example.invalid/x"],
        );
        put(&lazy.join("deep/file"), "mine");
        prepare(&lazy);
        // Git asks a repository in a repository for its changes.
        let outer = f.clone("outer", &[]);
        let inner = f.clone("outer/inner", &[]);
        git(&outer, &["add", "inner"]);
        git(&outer, &["commit", "-qm", "inner"]);
        sent(&outer, "origin/inner", PUSH);
        prepare(&inner);
        prepare(&outer);
        // They would run if Git got the chance.
        git(&changed, &["status", "--short"]);
        assert!(ran.exists());
        fs::remove_file(&ran).unwrap();
        f.expect(&[
            ("clean", ""),
            ("changed", CHANGES),
            ("lazy", CHANGES),
            ("outer", ""),
        ]);
        assert!(!ran.exists(), "{}", fs::read_to_string(&ran).unwrap());
    });
}

/// Git waits for ever for a named pipe that a setting names.
#[test]
fn git_that_hangs() {
    in_home("sweep::tests::repos::git_that_hangs", || {
        let f = Fixture::new();
        let pipe = f.home.join("pipe");
        let made = Command::new("/usr/bin/mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        // In any order of the listing, one file comes after the clone.
        put(&f.folder.join("delete-me--one"), "");
        let path = f.clone("hangs", &[]);
        git(&path, &["config", "include.path", pipe.to_str().unwrap()]);
        f.mark("hangs");
        put(&f.folder.join("delete-me--two"), "");
        let mut run = f.run();
        run.start -= Duration::from_secs(limit() - 24);
        let report = run.finish(&directory(&f.folder).unwrap()).unwrap();
        assert!(!report.incomplete);
        assert_eq!((report.ready, report.kept), (2, 1), "{:?}", report.items);
        let hangs = "Checking this clone took too long.".to_owned();
        assert!(report.items.contains(&("delete-me--hangs".into(), hangs)));
        assert!(f.folder.join("delete-me--hangs/tracked").exists());
        // It had only a part of the time, so the next run starts with it, but not every run.
        let position = settings::state().join(format!("position-{}", f.cfg.identity));
        assert_eq!(fs::read(&position).unwrap(), b"\0delete-me--hangs");
        // A preview still has everything.
        put(&f.folder.join("delete-me--three"), "");
        put(&f.folder.join("delete-me--four"), "");
        let mut run = f.run();
        run.delete = false;
        run.start -= Duration::from_secs(limit() - 8);
        let report = run.finish(&directory(&f.folder).unwrap()).unwrap();
        assert_eq!((report.resumed, report.ready, report.kept), (false, 2, 1));
        for name in ["three", "four"] {
            fs::remove_file(f.folder.join(format!("delete-me--{name}"))).unwrap();
        }
        let mut run = f.run();
        run.start -= Duration::from_secs(limit() - 16);
        assert!(run.finish(&directory(&f.folder).unwrap()).unwrap().resumed);
        assert_eq!(fs::read(&position).unwrap(), b"");

        // Git also ends with the helper, here with the thread that started it.
        let admin = f.folder.join("delete-me--hangs/.git");
        let start = move || {
            let end = Instant::now() + Duration::from_secs(60);
            worktree::git(&admin, end).arg("status").spawn().unwrap()
        };
        let began = Instant::now();
        let mut left = std::thread::spawn(start).join().unwrap();
        assert!(!left.wait().unwrap().success());
        assert!(began.elapsed().as_secs() < 30);

        // It also ends when it ignores the first signal.
        let admin = f.folder.join("delete-me--hangs/.git");
        let mut deaf = worktree::git(&admin, Instant::now());
        unsafe {
            deaf.pre_exec(|| {
                let mut set = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGTERM);
                libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                Ok(())
            });
        }
        let began = Instant::now();
        let mut left = deaf.arg("status").spawn().unwrap();
        while left.try_wait().unwrap().is_none() {
            assert!(began.elapsed().as_secs() < 20);
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(began.elapsed().as_secs() >= 5);
    });
}

/// Each item that had too little time gets its turn.
#[test]
fn two_late_items() {
    in_home("sweep::tests::repos::two_late_items", || {
        let f = Fixture::new();
        let pipe = f.home.join("pipe");
        let made = Command::new("/usr/bin/mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        for name in ["a", "b"] {
            let path = f.clone(name, &[]);
            git(&path, &["config", "include.path", pipe.to_str().unwrap()]);
            f.mark(name);
        }
        let mut run = f.run();
        run.start -= Duration::from_secs(limit() - 24);
        let report = run.finish(&directory(&f.folder).unwrap()).unwrap();
        assert!(!report.incomplete && report.kept == 2);
        let position = settings::state().join(format!("position-{}", f.cfg.identity));
        let position = fs::read_to_string(position).unwrap();
        assert_eq!(position, format!("\0{}", report.items[0].0));
    });
}

/// The repository of a worktree can borrow objects and settings.
#[test]
fn worktrees_of_borrowing_repositories() {
    const NAME: &str = "sweep::tests::repos::worktrees_of_borrowing_repositories";
    in_home(NAME, || {
        let f = Fixture::new();
        let origin = f.home.join("origin");
        let origin = origin.to_str().unwrap();
        let more = f.home.join("more");
        put(&more, "[user]\n\tname = Test\n");
        let more = more.to_str().unwrap();
        let from = format!("file://{origin}");
        let shared: &[&str] = &["--shared", origin];
        for (name, args, key) in [
            ("shared", shared, ""),
            ("reference", &["--reference", origin, &from], ""),
            ("include", &[origin], "include.path"),
            ("include-if", &[origin], "includeIf.gitdir:/home/.path"),
            ("include-home", &[origin], "include.path"),
        ] {
            git(&f.home, &[&["clone", "-q"], args, &[name]].concat());
            let repo = f.home.join(name);
            if !key.is_empty() {
                let home = name == "include-home";
                git(&repo, &["config", key, if home { "~/more" } else { more }]);
            }
            for (part, text) in [("clean", "two"), ("changed", "mine")] {
                let path = f.folder.join(format!("{name}-{part}"));
                let at = path.to_str().unwrap();
                git(&repo, &["worktree", "add", "-q", "--detach", at]);
                put(&path.join("tracked"), text);
            }
            let changed = format!("{name}-changed");
            f.expect(&[
                (&format!("{name}-clean"), ""),
                (&changed, "This worktree has uncommitted changes."),
            ]);
            assert_eq!(f.press(&format!("delete-me--{changed}")).ready, 1);
        }
    });
}

/// The user decides about the whole item, so the preview names everything in it.
#[test]
fn every_problem() {
    in_home("sweep::tests::repos::every_problem", || {
        let f = Fixture::new();
        // The first clone has only a stray file. The second has the only copy of a commit.
        put(&f.clone("work/first", &[]).join("mine"), "mine");
        let second = f.clone("work/second", &[]);
        commit(&second, "mine");
        put(&second.join("tracked"), "stash");
        git(&second, &["stash", "-q"]);
        for name in ["a", "b", "c", ".env"] {
            put(&second.join(name), "mine");
        }
        let tree = f.worktree("work/tree");
        git(&tree, &["switch", "-qc", "side"]);
        commit(&tree, "mine");
        put(&tree.join("tracked"), "more");
        commit(&f.worktree("work/zz"), "loose");
        let closed = f.folder.join("work/aa");
        put(&closed.join("file"), "mine");
        let mode = |mode| fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
        mode(0o000);
        f.mark("work");
        let closed = f.folder.join("delete-me--work/aa");
        let (reason, offer) = f.kept("delete-me--work");
        let mut found: Vec<_> = reason.lines().collect();
        found.sort();
        assert_eq!(
            found,
            [
                super::super::UNREADABLE,
                "first has an untracked file, mine.",
                "second has a stash.",
                "second has an ignored file that can be the only copy, .env.",
                "second has commits that no remote has.",
                "second has untracked files: a, b, c.",
                "tree has uncommitted changes.",
                "tree is on the branch side, and no other branch or remote has all of its commits. The branch stays in its repository.",
                "zz has commits that no branch or remote has.",
            ]
            .map(String::from)
        );
        let offer = offer.unwrap();
        assert!(offer.git && offer.partial);

        // One more commit after the preview needs a new decision.
        commit(&f.folder.join("delete-me--work/first"), "late");
        assert_eq!(f.confirm(&offer).ready, 0);
        fs::set_permissions(closed, fs::Permissions::from_mode(0o700)).unwrap();

        // A list that is too long says how much is missing.
        for i in 0..25 {
            let bare = f.folder.join(format!("many/{i}"));
            fs::create_dir_all(bare.join("objects")).unwrap();
            fs::create_dir(bare.join("refs")).unwrap();
            put(&bare.join("HEAD"), "ref: refs/heads/main\n");
            put(&bare.join("config"), "[core]\n\tbare = true\n");
        }
        f.mark("many");
        let (reason, offer) = f.kept("delete-me--many");
        assert_eq!(reason.lines().count(), 21, "{reason}");
        let last = reason.lines().last().unwrap();
        assert_eq!(last, "More problems that are not listed here: 5.");
        assert_eq!(f.confirm(&offer.unwrap()).ready, 1);
    });
}

/// Nothing can check these, so they stay until the user decides.
#[test]
fn repositories_nobody_can_check() {
    const NAME: &str = "sweep::tests::repos::repositories_nobody_can_check";
    in_home(NAME, || {
        let f = Fixture::new();
        let repo = f.home.join("repo");
        f.worktree("pruned");
        fs::rename(f.folder.join("pruned"), f.home.join("away")).unwrap();
        git(&repo, &["worktree", "prune"]);
        fs::rename(f.home.join("away"), f.folder.join("pruned")).unwrap();
        f.expect(&[(
            "pruned",
            "The repository of this worktree does not know it any more.",
        )]);
        f.worktree("one");
        f.worktree("deep/two");
        let relative = "gitdir: ../../repo/.git/worktrees/one\n";
        put(&f.folder.join("one/.git"), relative);
        fs::rename(&repo, f.home.join("elsewhere")).unwrap();
        // Go keeps such repositories in its module cache.
        for name in ["go/mod/cache/vcs/1f", "busy/1f", "linked/1f"] {
            let to = f.folder.join(name);
            let to = ["clone", "-q", "--bare", "origin", to.to_str().unwrap()];
            git(&f.home, &to);
        }
        put(&f.folder.join("busy/1f/index.lock"), "");
        fs::create_dir(f.folder.join("linked/1f/worktrees")).unwrap();
        // The checkout of this one is outside. Nothing in the Git folder says where.
        let apart = f.folder.join("apart/1f");
        fs::create_dir(f.folder.join("apart")).unwrap();
        let at = format!("--separate-git-dir={}", apart.display());
        git(&f.home, &["clone", "-q", &at, "origin", "checkout"]);
        // This one says nothing at all.
        git(&f.folder, &["init", "-q", "--bare", "silent/1f"]);
        fs::remove_file(f.folder.join("silent/1f/config")).unwrap();
        // The second settings file of a repository can name a checkout too.
        let both = f.home.join("both");
        git(&f.home, &["init", "-q", "--bare", "both"]);
        let bare = || {
            worktree::bare(
                &directory(&both).unwrap(),
                Instant::now() + Duration::from_secs(9),
            )
        };
        assert!(bare());
        put(
            &both.join("config.worktree"),
            "[core]\n\tworktree = /elsewhere\n",
        );
        assert!(!bare());
        f.expect(&[
            (
                "one",
                "The repository of this worktree is gone or has moved.",
            ),
            ("deep", "The repository of two is gone or has moved."),
            (
                "go",
                "mod/cache/vcs/1f is a Git repository without a checkout.",
            ),
            ("busy", "Git is using this repository."),
            ("linked", "Another checkout may need this repository."),
            ("apart", "Another checkout may need this repository."),
            ("silent", "Another checkout may need this repository."),
        ]);
        for name in ["busy", "linked", "apart", "silent"] {
            assert_eq!(f.kept(&format!("delete-me--{name}")).1, None);
        }
        for name in ["pruned", "one", "deep", "go"] {
            let name = format!("delete-me--{name}");
            assert!(f.kept(&name).1.unwrap().git);
            assert_eq!(f.press(&name).ready, 1);
            assert!(!f.folder.join(name).exists());
        }
    });
}

#[test]
fn damaged_branch() {
    in_home("sweep::tests::repos::damaged_branch", || {
        let f = Fixture::new();
        f.worktree("tree");
        let own = f.worktree("own");
        git(&own, &["update-ref", "refs/worktree/mine", "HEAD"]);
        let entry = f.home.join("repo/.git/worktrees/own");
        fs::write(entry.join("refs/worktree/mine"), "").unwrap();
        let damaged = "This worktree has a damaged Git ref.";
        f.expect(&[("tree", ""), ("own", damaged)]);
        f.worktree("late");
        fs::write(f.home.join("repo/.git/refs/heads/work"), "").unwrap();
        f.expect(&[("late", damaged)]);
    });
}

#[test]
fn late_registration_change() {
    in_home("sweep::tests::repos::late_registration_change", || {
        let f = Fixture::new();
        let tree = f.worktree("tree");
        fs::set_permissions(&tree, Permissions::from_mode(0o555)).unwrap();
        let marked = f.mark("tree");
        let pointer = f.home.join("repo/.git/worktrees/tree/gitdir");
        let original = fs::read(&pointer).unwrap();
        let other = format!("{}/other/.git\n", f.home.display());
        let result = f.late("tree", || fs::write(&pointer, other.as_bytes()).unwrap());
        assert!(marked.join("tracked").exists());
        assert_eq!(result.unwrap_err().to_string(), CHANGED);
        assert_eq!(fs::read(&pointer).unwrap(), other.as_bytes());
        assert_eq!(
            fs::metadata(&marked).unwrap().permissions().mode() & 0o777,
            0o555
        );
        // It can also change while another checkout in the same item is checked.
        fs::write(&pointer, &original).unwrap();
        let late = pointer.clone();
        BEFORE_CLAIM.set(Some(Box::new(move || fs::write(late, other).unwrap())));
        let report = f.clean();
        assert_eq!(report.ready, 0, "{:?}", report.items);
        assert!(marked.join("tracked").exists());
        fs::write(&pointer, original).unwrap();
        assert_eq!(f.clean().ready, 1);
        assert!(!marked.exists() && !pointer.exists());
    });
}

#[test]
fn late_registration_forward() {
    in_home("sweep::tests::repos::late_registration_forward", || {
        let f = Fixture::new();
        let other = fs::read(f.worktree("other").join(".git")).unwrap();
        let tree = f.worktree("tree");
        fs::set_permissions(&tree, Permissions::from_mode(0o555)).unwrap();
        let marked = f.mark("tree");
        let pointer = marked.join(".git");
        let original = fs::read(&pointer).unwrap();
        // A save just after the scan must stop cleanup before it reaches any tracked files.
        let late = pointer.clone();
        let data = other.clone();
        BEFORE_CLAIM.set(Some(Box::new(move || {
            fs::write(&late, data).unwrap();
            fs::File::open(late)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(now() + 7200))
                .unwrap();
        })));
        let report = f.clean();
        assert_eq!(report.ready, 0, "{:?}", report.items);
        assert!(marked.join("tracked").exists());
        assert_eq!(
            fs::metadata(&marked).unwrap().permissions().mode() & 0o777,
            0o555
        );
        assert_eq!(fs::read(&pointer).unwrap(), other);
        fs::write(&pointer, original).unwrap();
        assert_eq!(f.clean().ready, 1);
    });
}

/// Something changes between the check and the end of a long one.
#[test]
fn late_changes() {
    in_home("sweep::tests::repos::late_changes", || {
        let f = Fixture::new();
        // The registration is outside the item, so only another check sees this.
        f.worktree("tree/lib");
        f.mark("tree");
        let lock = f.home.join("repo/.git/worktrees/lib/index.lock");
        let meanwhile = lock.clone();
        LONG_CHECK.set(Some(Box::new(move || fs::write(meanwhile, "").unwrap())));
        let report = f.clean();
        assert_eq!((report.ready, report.kept), (0, 1), "{:?}", report.items);
        assert_eq!(report.items[0].1, "Git is using lib.");
        fs::remove_file(lock).unwrap();
        assert_eq!(f.clean().ready, 1);

        // The same in a check that was not long. This is also the last moment to see it.
        put(&f.worktree("quick").join("ignored/mine"), "mine");
        let marked = f.mark("quick");
        let mut run = f.run();
        let parent = directory(&f.folder).unwrap();
        let item = Path::new("delete-me--quick");
        let fd = child(&parent, item, OFlags::PATH).unwrap();
        let before = rustix::fs::fstat(&fd).unwrap();
        let check = |run: &Run| {
            run.repositories(item, &fd, vec![PathBuf::new()], &mut Problems::new(false))
        };
        let git_data = check(&run).unwrap();
        let first = check(&run).unwrap().worktrees.remove(0);
        git(&marked, &["add", "-f", "ignored/mine"]);
        assert_eq!(run.used(item, &[]), None);
        let result = run.remove(&parent, item, &fd, &before, Some(git_data), None);
        assert_eq!(result.unwrap_err().to_string(), CHANGED);
        assert!(marked.join("ignored/mine").exists());
        drop(run);
        fs::rename(&marked, f.home.join("quick")).unwrap();
        assert!(first.prune().is_err());
        assert!(f.home.join("repo/.git/worktrees/quick/index").exists());

        // Nothing here can read the refs of this format.
        let repo = f.home.join("repo");
        f.worktree("table");
        f.mark("table");
        let table = repo.join(".git/reftable");
        fs::create_dir(&table).unwrap();
        let report = f.clean();
        assert_eq!((report.ready, report.kept), (0, 1), "{:?}", report.items);
        assert_eq!(report.items[0].1, "Could not verify this worktree.");
        fs::remove_dir(table).unwrap();
        assert_eq!(f.clean().ready, 1);

        // Only the branch moves here, and what was committed is staged again.
        let soft = f.worktree("soft");
        git(&soft, &["switch", "-qc", "soft"]);
        put(&soft.join("tracked"), "mine");
        git(&soft, &["commit", "-qam", "mine"]);
        git(&repo, &["branch", "soft-too", "soft"]);
        let marked = f.mark("soft");
        let back = || git(&marked, &["update-ref", "refs/heads/soft", "HEAD~1"]);
        let result = f.late("soft", back);
        assert_eq!(result.unwrap_err().to_string(), CHANGED);
        assert!(marked.join("tracked").exists());
        git(&repo, &["update-ref", "refs/heads/soft", "soft-too"]);
        assert_eq!(f.clean().ready, 1);
        git(&repo, &["branch", "-qD", "soft", "soft-too"]);

        // The only branch with the commit of a worktree goes after the check.
        let branch = f.worktree("last");
        commit(&branch, "mine");
        let id = read(&branch, &["rev-parse", "HEAD"]);
        git(&repo, &["branch", "mine", &id]);
        f.mark("last");
        let meanwhile = repo.clone();
        LONG_CHECK.set(Some(Box::new(move || {
            git(&meanwhile, &["branch", "-qD", "mine"])
        })));
        let report = f.clean();
        assert_eq!((report.ready, report.kept), (0, 1), "{:?}", report.items);
        git(&repo, &["branch", "mine", &id]);
        let result = f.late("last", || git(&repo, &["branch", "-qD", "mine"]));
        assert_eq!(result.unwrap_err().to_string(), CHANGED);
        git(&repo, &["branch", "mine", &id]);
        assert_eq!(f.clean().ready, 1);

        f.clone("clone/lib", &[]);
        let path = f.mark("clone").join("lib");
        let file = path.join("ignored/new");
        let meanwhile = file.clone();
        LONG_CHECK.set(Some(Box::new(move || {
            put(&meanwhile, "");
            fs::File::open(&meanwhile)
                .unwrap()
                .set_modified(std::time::SystemTime::now() + Duration::from_secs(9000))
                .unwrap();
        })));
        let report = f.clean();
        assert_eq!((report.ready, report.kept), (0, 1), "{:?}", report.items);
        assert_eq!(report.items[0].1, RECENT);
        assert!(file.exists() && path.join(".git/HEAD").exists());
    });
}

/// The time can end while a checkout goes. The next cleanup has to take the rest.
#[test]
fn git_folder_goes_last() {
    in_home("sweep::tests::repos::git_folder_goes_last", || {
        let f = Fixture::new();
        for name in [
            "clone",
            "tree",
            "cache",
            "clone-moved",
            "tree-moved",
            "cache-moved",
        ] {
            let path = match name.split('-').next() {
                Some("clone") => f.clone(name, &[]),
                Some("tree") => f.worktree(name),
                _ => f.folder.join(name),
            };
            if name.starts_with("cache") {
                put(&path.join("CACHEDIR.TAG"), TAG);
                put(&path.join("deep/file"), "");
                git(&path, &["init", "-q", "--bare", "ignored/git/db/one"]);
            }
            for n in 0..50 {
                put(&path.join(format!("ignored/{n}")), "");
            }
            if name.ends_with("moved") {
                // Another order in the listing of the folder.
                for file in ["CACHEDIR.TAG", ".gitignore", ".git"] {
                    if !path.join(file).exists() {
                        continue;
                    }
                    fs::rename(path.join(file), path.join("x")).unwrap();
                    fs::rename(path.join("x"), path.join(file)).unwrap();
                }
            }
            let checkout = path.join(".git").exists();
            let marked = f.mark(name);
            let preview = scan_at(&f.cfg, false, now() + 7200).unwrap();
            assert_eq!(preview.ready, 1, "{:?}", preview.items);
            // Two folders that may not go stop the cleanup halfway.
            f.stop_at(&marked, &["deep", "ignored"]);
            assert!(marked.join("deep/file").exists());
            assert_eq!(marked.join(".git").exists(), checkout);
            let report = f.clean();
            assert_eq!(report.ready, 1, "{:?}", report.items);
            assert!(!marked.exists());
        }
        assert!(!f.home.join("repo/.git/worktrees/tree").exists());
    });
}

/// Cleanup changes the times of folders itself. That does not make them too recent.
#[test]
fn registrations_go_at_once() {
    in_home("sweep::tests::repos::registrations_go_at_once", || {
        let f = Fixture::new();
        let clone = f.clone("clone", &[]);
        for name in ["one", "two"] {
            let tree = f.home.join(name);
            let at = tree.to_str().unwrap();
            git(&clone, &["worktree", "add", "-q", "--detach", at]);
            fs::remove_dir_all(tree).unwrap();
        }
        let marked = f.mark("clone");
        std::thread::sleep(Duration::from_millis(1100));
        // Everything that changes from now on is too recent.
        let report = scan_at(&f.cfg, true, now() + 3600).unwrap();
        assert_eq!(report.ready, 1, "{:?}", report.items);
        assert!(!marked.exists());
    });
}

/// Taking away a large `.git` folder can end in the middle too.
#[test]
fn git_folder_goes_in_parts() {
    in_home("sweep::tests::repos::git_folder_goes_in_parts", || {
        let f = Fixture::new();
        for (name, part) in [
            ("before", ".git"),
            ("after", ".git/worktrees"),
            ("later", ".git/objects"),
        ] {
            let clone = f.clone(name, &[]);
            let tree = f.home.join(format!("{name}-tree"));
            let at = tree.to_str().unwrap();
            git(&clone, &["worktree", "add", "-q", "--detach", at]);
            fs::remove_dir_all(tree).unwrap();
            let marked = f.mark(name);
            // The power can go right after the HEAD of the clone, so the one in its
            // registration is still there.
            f.stop(&marked, &[part], || {
                let mut items = fs::read_dir(&f.folder).unwrap();
                let item = items.next().unwrap().unwrap().path();
                for git in fs::read_dir(item).unwrap() {
                    let entry = git
                        .unwrap()
                        .path()
                        .join("worktrees")
                        .join(format!("{name}-tree"));
                    if part != ".git" && entry.join("commondir").exists() {
                        fs::write(entry.join("HEAD"), "0".repeat(40)).unwrap();
                    }
                }
            });
            // What is left is a whole repository, or none.
            let whole = name == "before";
            assert_eq!(marked.join(".git/HEAD").exists(), whole);
            assert_eq!(marked.join(".git").exists(), whole);
            assert!(!marked.join("tracked").exists());
            assert!(fs::read_dir(&marked).unwrap().next().is_some());
            let report = f.clean();
            assert_eq!(report.ready, 1, "{:?}", report.items);
            assert!(!marked.exists());
        }
    });
}

/// The power can go after each step, and a name that was not on the disk yet is lost. The
/// folder `deep` can keep its hidden name then. Git calls the file in it untracked, so the
/// half-deleted clone stays, and the user has to delete it. Waiting for the disk before each
/// folder made a cleanup of 4000 folders take 11 to 62 seconds instead of 3.
#[test]
fn power_cuts() {
    in_home("sweep::tests::repos::power_cuts", || {
        let f = Fixture::new();
        let outer = f.clone("outer", &[]);
        let inner = f.clone("outer/inner", &[]);
        git(&outer, &["add", "inner"]);
        git(&outer, &["commit", "-qm", "inner"]);
        sent(&outer, "origin/inner", PUSH);
        let tree = f.home.join("tree");
        let at = tree.to_str().unwrap();
        git(&inner, &["worktree", "add", "-q", "--detach", at]);
        fs::remove_dir_all(tree).unwrap();
        for clone in [&outer, &inner] {
            fs::remove_dir_all(clone.join(".git/hooks")).unwrap();
        }
        // The same clone as a project in a folder.
        let group = f.folder.join("group");
        fs::create_dir(&group).unwrap();
        for (name, from, to) in [
            ("outer", &outer, f.home.join("outer")),
            ("group", &inner, group.join("project")),
        ] {
            let copy = |from: &Path, to: &Path| {
                let mut cp = Command::new("cp");
                assert!(cp.arg("-a").args([from, to]).status().unwrap().success());
            };
            copy(from, &to);
            let first = if name == "outer" { &to } else { &group };
            let saved = f.home.join("saved");
            fs::rename(first, &saved).unwrap();
            let marked = f.folder.join(format!("delete-me--{name}"));
            let mut cuts = 0;
            let mut stayed = 0;
            loop {
                copy(&saved, &marked);
                if f.cut(&marked, cuts, false) {
                    break;
                }
                let report = f.clean();
                if report.ready == 0 {
                    let reason = &report.items[0].1;
                    let hidden = reason.contains(" an untracked file, ")
                        && reason.contains(".workspace-scratch-")
                        && reason.ends_with("/file.");
                    assert!(hidden, "{name}, {cuts}: {reason}");
                    stayed += 1;
                    fs::remove_dir_all(&marked).unwrap();
                }
                assert!(!marked.exists(), "{name}, {cuts}");
                cuts += 1;
            }
            assert!((1..4).contains(&stayed), "{name}: {stayed}");
            assert!(cuts > 20, "{name}: {cuts}");
            fs::remove_dir_all(saved).unwrap();
        }
    });
}

#[test]
fn unmarked_items() {
    in_home("sweep::tests::repos::unmarked_items", || {
        let mut f = Fixture::new();
        f.cfg.level = Level::Untouched;
        store(&[&f.cfg]);
        f.worktree("clean");
        put(&f.worktree("ignored").join("ignored/file"), "out");
        fs::remove_file(f.worktree("missing").join("deep/file")).unwrap();
        f.worktree("plain/lib");
        f.clone("clone", &[]);
        let cache = f.folder.join("cache");
        fs::create_dir(&cache).unwrap();
        git(&cache, &["init", "-q", "--bare", "one"]);
        put(&cache.join("CACHEDIR.TAG"), TAG);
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
        assert_eq!(report.ready, 1, "{:?}", report.items);
        assert!(!f.folder.join("clean").exists());
        let dirty = "This worktree has uncommitted changes.";
        for (name, wanted) in [
            ("ignored", dirty),
            ("missing", dirty),
            ("plain", "This folder contains another Git worktree."),
            ("clone", "This folder contains a full Git clone."),
            ("cache", BARE),
        ] {
            let found = report.items.iter().find(|(item, _)| item == name);
            let reason = &found.unwrap().1;
            assert!(reason.contains(wanted), "{name}: {reason}");
        }
    });
}

/// The next check can get further, and then "Delete anyway" has to work all the same.
#[test]
fn unchecked_repositories_do_not_change_the_offer() {
    let st = rustix::fs::stat("/").unwrap();
    let seen = |reason: &str| {
        let mut item = Item::default();
        item.keep(Why::Git, "a has a stash.");
        item.keep(Why::Git, reason);
        item.offer(Path::new("x"), &st, 1).unwrap().seen
    };
    let left = |n: &str| seen(&format!("{UNCHECKED}{n}"));
    assert_eq!(left("7."), left("12."));
    assert_ne!(left("7."), left("x has a stash."));
    assert_ne!(left("7."), seen("b has a stash."));
}

/// A run that somebody stopped cannot delete its private Git folder.
#[test]
fn leftover_git_folders() {
    in_home("sweep::tests::repos::leftover_git_folders", || {
        let f = Fixture::new();
        let make = || worktree::private(&"0".repeat(40));
        let mine = make().unwrap().keep();
        let folder = mine.parent().unwrap();
        assert_eq!(folder, settings::state().join("git"));
        assert_eq!(
            fs::metadata(folder).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let mut other = Command::new("true").spawn().unwrap();
        other.wait().unwrap();
        let id = other.id();
        let old = folder.join(format!("{id}-aB3xYz"));
        put(&old.join("info/exclude"), "");
        // Everything else belongs to somebody.
        let named = |name: &str| format!("{id}-{name}");
        let temp = std::env::temp_dir().join(format!("workspace-scratch-git-{id}-aB3xYz"));
        let kept = [
            temp,
            f.home.join("target"),
            folder.join(named("backup1")),
            folder.join(named("a.b_cd")),
            folder.join("notes"),
        ];
        for path in &kept {
            put(&path.join("file"), "mine");
        }
        let link = folder.join(named("linked"));
        std::os::unix::fs::symlink(&kept[1], &link).unwrap();
        put(&folder.join(named("single")), "mine");
        scan(&f.cfg, false).unwrap();
        assert!(mine.exists() && !old.exists());
        assert!(kept.iter().all(|path| path.join("file").exists()));
        assert!(link.symlink_metadata().is_ok() && folder.join(named("single")).exists());

        // The folder itself cannot lead somewhere else, or be open to others.
        let moved = f.home.join("moved");
        fs::rename(folder, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, folder).unwrap();
        put(&moved.join(named("aB3xYz")).join("file"), "mine");
        scan(&f.cfg, false).unwrap();
        assert!(make().is_err() && moved.join(named("aB3xYz/file")).exists());
        fs::remove_file(folder).unwrap();
        fs::rename(&moved, folder).unwrap();
        fs::set_permissions(folder, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(make().is_err());
    });
}
