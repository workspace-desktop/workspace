use crate::{check, directory, file_id, read_small, sweep::child, Result};
use rustix::fs::{fstat, renameat_with, OFlags, RenameFlags};
use std::fs::{self, File};
use std::io::{Error, Read};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

pub struct Worktree {
    common: PathBuf,
    admin: PathBuf,
    identity: String,
    old: PathBuf,
    end: Instant,
    /// When the check started.
    pub at: Instant,
}

const UNKNOWN: &str = "Could not verify this Git worktree.";
const DIRTY: &str = "This worktree has uncommitted changes.";
const UNIQUE: &str = "No other branch or remote contains this commit.";

fn git(dir: &Path, end: Instant) -> Command {
    let left = end.saturating_duration_since(Instant::now()).as_secs() + 1;
    let mut cmd = Command::new("/usr/bin/timeout");
    cmd.env_clear()
        .env("PATH", "/usr/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .arg(left.to_string())
        .arg("/usr/bin/git")
        .arg("--git-dir")
        .arg(dir)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn output(cmd: &mut Command) -> Result<String> {
    let mut process = cmd.stdout(Stdio::piped()).spawn()?;
    let mut bytes = vec![];
    process
        .stdout
        .take()
        .ok_or_else(|| Error::other(UNKNOWN))?
        .take(1 << 20)
        .read_to_end(&mut bytes)?;
    check(process.wait()?.success() && bytes.len() < 1 << 20, UNKNOWN)?;
    String::from_utf8(bytes).map_err(|_| Error::other(UNKNOWN))
}

fn line(path: &Path) -> Result<String> {
    let text = String::from_utf8(read_small(path, 16384)?).map_err(|_| Error::other(UNKNOWN))?;
    let text = text.trim_end_matches('\n');
    check(!text.contains(['\n', '\r']) && !text.is_empty(), UNKNOWN)?;
    Ok(text.to_owned())
}

/// Git keeps the repositories of a worktree's submodules next to its
/// registration, also after `git submodule deinit`. Their commits can be the
/// only copy, and pruning the registration deletes them.
fn no_submodules(admin: &Path) -> Result<()> {
    let empty = match fs::read_dir(admin.join("modules")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        entries => entries?.next().is_none(),
    };
    check(empty, "This worktree has submodules of its own.")
}

/// `refs/worktree/saved` and its like belong to one worktree and go with its
/// registration. No branch or remote has to contain what they point to.
fn no_own_refs(admin: &Path, end: Instant) -> Result<()> {
    let refs = output(git(admin, end).args([
        "for-each-ref",
        "--count=1",
        "--format=%(refname)",
        "refs/worktree",
        "refs/bisect",
        "refs/rewritten",
    ]))?;
    check(refs.is_empty(), "This worktree has Git refs of its own.")
}

impl Worktree {
    pub fn inspect(fd: &File, path: &Path, marker: &str, end: Instant) -> Result<Self> {
        let at = Instant::now();
        let gitfile = child(fd, Path::new(".git"), OFlags::RDONLY | OFlags::NONBLOCK)?;
        check(gitfile.metadata()?.is_file(), UNKNOWN)?;
        let mut text = String::new();
        gitfile.take(4097).read_to_string(&mut text)?;
        check(text.len() < 4097, UNKNOWN)?;
        let admin = PathBuf::from(
            text.trim_end_matches('\n')
                .strip_prefix("gitdir: ")
                .ok_or_else(|| Error::other(UNKNOWN))?,
        );
        let entries = admin.parent().ok_or_else(|| Error::other(UNKNOWN))?;
        let common = entries
            .parent()
            .ok_or_else(|| Error::other(UNKNOWN))?
            .to_owned();
        check(
            admin.is_absolute()
                && !admin
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
                && entries.ends_with("worktrees")
                && common.ends_with(".git")
                && !common.starts_with(path)
                && line(&admin.join("commondir"))? == "../..",
            UNKNOWN,
        )?;
        let identity = file_id(&directory(&admin)?)?;
        let old = PathBuf::from(line(&admin.join("gitdir"))?);
        // A worktree may have been registered through an area's bind mount.
        // Compare open parent directories even when marking broke the old path.
        let old_dir = old.parent().ok_or_else(|| Error::other(UNKNOWN))?;
        let old_parent = old_dir.parent().ok_or_else(|| Error::other(UNKNOWN))?;
        let parent = path.parent().ok_or_else(|| Error::other(UNKNOWN))?;
        let a = fstat(directory(old_parent)?)?;
        let b = fstat(directory(parent)?)?;
        let same_name = old_dir.file_name() == path.file_name();
        check(
            old.ends_with(".git")
                && old.is_absolute()
                && a.st_dev == b.st_dev
                && a.st_ino == b.st_ino
                && (same_name || !old.try_exists()?),
            UNKNOWN,
        )?;
        let recorded = old
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .ok_or_else(|| Error::other(UNKNOWN))?;
        let marked = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix(marker))
            .ok_or_else(|| Error::other(UNKNOWN))?;
        check(
            same_name
                || marked == recorded
                || marked
                    .strip_prefix(recorded)
                    .is_some_and(|s| s.starts_with('-')),
            UNKNOWN,
        )?;
        for flag in [
            "locked",
            "rebase-apply",
            "rebase-merge",
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "sequencer",
            "BISECT_LOG",
            "index.lock",
        ] {
            check(
                !admin.join(flag).try_exists()?,
                "Git is using this worktree.",
            )?;
        }
        no_submodules(&admin)?;
        no_own_refs(&admin, end)?;
        let head = line(&admin.join("HEAD"))?;
        let branch = head.strip_prefix("ref: ").unwrap_or("");
        let oid = output(git(&admin, end).args(["rev-parse", "--verify", "HEAD^{commit}"]))?;
        let oid = oid.trim();
        check(
            oid.len() == 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()),
            UNKNOWN,
        )?;
        let refs = output(git(&common, end).args([
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            oid,
            "refs/heads",
            "refs/remotes",
        ]))?;
        check(refs.lines().any(|r| r != branch), UNIQUE)?;

        // The checkout can define filters. Compare against a clean index in
        // a private Git directory so no repository or user filters can run.
        let temp = tempfile::tempdir()?;
        let private = temp.path();
        fs::create_dir(private.join("refs"))?;
        fs::create_dir(private.join("objects"))?;
        fs::write(private.join("HEAD"), format!("{oid}\n"))?;
        let cmd = || {
            let mut cmd = git(private, end);
            cmd.current_dir(format!("/proc/self/fd/{}", fd.as_raw_fd()))
                .env("GIT_OBJECT_DIRECTORY", common.join("objects"))
                .arg("--work-tree=.");
            cmd
        };
        let index = admin.join("index");
        check(index.symlink_metadata()?.is_file(), UNKNOWN)?;
        check(
            cmd()
                .env("GIT_INDEX_FILE", index)
                .args(["diff-index", "--cached", "--quiet", oid, "--"])
                .status()?
                .success(),
            DIRTY,
        )?;
        check(cmd().args(["read-tree", oid]).status()?.success(), UNKNOWN)?;
        check(
            cmd()
                .args(["diff", "--quiet", "--no-ext-diff", "--no-textconv", "--"])
                .status()?
                .success(),
            DIRTY,
        )?;
        check(
            output(cmd().args(["ls-files", "--others", "-z"]))?.is_empty(),
            DIRTY,
        )?;
        Ok(Self {
            common,
            admin,
            identity,
            old,
            end,
            at,
        })
    }

    pub fn prune(self) -> Result<()> {
        let msg = "Deleted the worktree. Check its Git registration.";
        check(
            self.identity == file_id(&directory(&self.admin)?)?
                && !self.old.try_exists()?
                && self.old == Path::new(&line(&self.admin.join("gitdir"))?),
            msg,
        )?;
        no_submodules(&self.admin)?;
        no_own_refs(&self.admin, self.end)?;
        let name = self
            .admin
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::other(msg))?;
        // Several renamed worktrees may look stale at once. Let Git prune
        // just this entry in an otherwise empty repository on the same disk.
        let source = directory(&self.common.join("worktrees"))?;
        let temp = tempfile::Builder::new()
            .prefix(".workspace-prune-")
            .tempdir_in(&self.common)?;
        fs::create_dir(temp.path().join("refs"))?;
        fs::create_dir(temp.path().join("objects"))?;
        fs::create_dir(temp.path().join("worktrees"))?;
        fs::write(temp.path().join("HEAD"), b"ref: refs/heads/main\n")?;
        let dest = directory(&temp.path().join("worktrees"))?;
        let registration = child(&source, Path::new(name), OFlags::PATH | OFlags::DIRECTORY)?;
        check(crate::settings::private_dir(&source, &fstat(&source)?), msg)?;
        private_registration(&registration, 0)?;
        check(file_id(&registration)? == self.identity, msg)?;
        renameat_with(&source, name, &dest, name, RenameFlags::NOREPLACE)?;
        let result = (|| {
            check(
                file_id(&child(
                    &dest,
                    Path::new(name),
                    OFlags::PATH | OFlags::DIRECTORY,
                )?)? == self.identity,
                msg,
            )?;
            check(
                git(temp.path(), self.end)
                    .args(["worktree", "prune", "--expire=now"])
                    .status()?
                    .success()
                    && !temp.path().join("worktrees").join(name).try_exists()?,
                msg,
            )
        })();
        if result.is_err()
            && renameat_with(&dest, name, &source, name, RenameFlags::NOREPLACE).is_err()
        {
            let _retained = temp.keep();
        }
        result
    }
}

// Git prunes the registration recursively. Leave it for the user if a
// different account owns any part of it or can replace its contents.
fn private_registration(dir: &File, depth: u8) -> Result<()> {
    check(
        depth < 96 && crate::settings::private_dir(dir, &fstat(dir)?),
        UNKNOWN,
    )?;
    crate::sweep::each(dir, |name, _| {
        let fd = child(dir, name, OFlags::PATH)?;
        let st = fstat(&fd)?;
        check(st.st_uid == rustix::process::getuid().as_raw(), UNKNOWN)?;
        if fd.metadata()?.is_dir() {
            private_registration(&fd, depth + 1)?;
        }
        Ok(())
    })
}
