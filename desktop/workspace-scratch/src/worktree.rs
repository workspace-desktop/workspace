use crate::{
    check, clone, directory, file_id, open_regular, read_small, settings,
    sweep::{child, display, each, recovery::rest_of_git, CHANGED},
    Result,
};
use rustix::fs::{fstat, renameat_with, FileType, OFlags, RenameFlags};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Error, ErrorKind, Read, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

pub struct Worktree {
    gitfile: PathBuf,
    common: PathBuf,
    admin: PathBuf,
    identity: String,
    old: PathBuf,
    state: State,
    oid: String,
    end: Instant,
}

/// What `git add`, a commit or a checkout changes in the registration of a worktree.
#[derive(PartialEq)]
struct State(String, u64, i64, i64, u64);

fn state(admin: &Path) -> Result<State> {
    let index = fs::symlink_metadata(admin.join("index"))?;
    Ok(State(
        line(&admin.join("HEAD"))?,
        index.ino(),
        index.mtime(),
        index.mtime_nsec(),
        index.size(),
    ))
}

// `inspect` puts the name of the repository in place of the brackets.
pub const UNKNOWN: &str = "Could not verify {}.";
const DIRTY: &str = "{} has uncommitted changes.";
const UNIQUE: &str = "{} has commits that no other branch or remote has.";

/// Check the repository at `rest` in an item, where `rest` is empty for the item
/// itself. It fails when deleting the item could lose work. An empty marker is
/// for an item that nobody marked. A worktree comes back to be pruned.
pub fn inspect(
    item: &File,
    path: &Path,
    rest: &Path,
    marker: &str,
    end: Instant,
) -> Result<Option<Worktree>> {
    let top = rest == Path::new("");
    let mut what = "this worktree";
    let result = (|| {
        let fd = if top {
            item.try_clone()?
        } else {
            child(item, rest, OFlags::PATH | OFlags::DIRECTORY)?
        };
        if child(&fd, Path::new(".git"), OFlags::PATH)?
            .metadata()?
            .is_dir()
        {
            what = "this clone";
            clone::inspect(&fd, &path.join(rest).join(".git"), end)?;
            return Ok(None);
        }
        Worktree::inspect(item, &fd, path, rest, marker, end).map(Some)
    })();
    result.map_err(|e: Error| {
        let name = if top { what.into() } else { display(rest) };
        let text = e.to_string();
        Error::new(
            e.kind(),
            match text.strip_prefix("{}") {
                Some(tail) if top => format!("T{}{tail}", &name[1..]),
                _ if text.contains("{}") => text.replacen("{}", &name, 1),
                _ => format!("Could not verify {name}. {text}"),
            },
        )
    })
}

pub fn git(dir: &Path, end: Instant) -> Command {
    let left = end.saturating_duration_since(Instant::now()).as_secs() + 1;
    let mut cmd = Command::new("/usr/bin/timeout");
    cmd.env_clear()
        .env("PATH", "/usr/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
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

pub fn output(cmd: &mut Command) -> Result<String> {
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

/// The refs of a repository. Git leaves out a damaged one and says so only in a
/// warning, and nobody can tell which commit it had.
pub fn refs(admin: &Path, args: &[&str], end: Instant) -> Result<String> {
    let mut warnings = tempfile::tempfile()?;
    let mut cmd = git(admin, end);
    cmd.arg("for-each-ref").args(args);
    let refs = output(cmd.stderr(warnings.try_clone()?))?;
    let mut text = vec![];
    warnings.rewind()?;
    warnings.take(1 << 20).read_to_end(&mut text)?;
    check(text.len() < 1 << 20, UNKNOWN)?;
    let text = String::from_utf8_lossy(&text);
    let damaged = ["ignoring broken ref", "ignoring ref with broken name"];
    check(
        !damaged.iter().any(|warning| text.contains(warning)),
        "{} has a damaged Git ref.",
    )?;
    Ok(refs)
}

/// The first entry of a list that `wanted` accepts. The list can have any length.
pub fn first(
    cmd: &mut Command,
    end: u8,
    mut wanted: impl FnMut(&[u8]) -> bool,
) -> Result<Option<Vec<u8>>> {
    let mut process = cmd.stdout(Stdio::piped()).spawn()?;
    let pipe = process.stdout.take().ok_or_else(|| Error::other(UNKNOWN))?;
    let mut found = None;
    for entry in BufReader::new(pipe).split(end) {
        let entry = entry?;
        if wanted(&entry) {
            found = Some(entry);
            break;
        }
    }
    // Git stops at the closed pipe when the rest of the list is not needed.
    let status = process.wait()?;
    check(found.is_some() || status.success(), UNKNOWN)?;
    Ok(found)
}

pub fn line(path: &Path) -> Result<String> {
    let text = String::from_utf8(read_small(path, 16384)?).map_err(|_| Error::other(UNKNOWN))?;
    let text = text.trim_end_matches('\n');
    check(!text.contains(['\n', '\r']) && !text.is_empty(), UNKNOWN)?;
    Ok(text.to_owned())
}

/// Git keeps the repositories of a worktree's submodules next to its
/// registration, also after `git submodule deinit`. Their commits can be the
/// only copy, and pruning the registration deletes them.
pub fn no_submodules(admin: &Path) -> Result<()> {
    let empty = match fs::read_dir(admin.join("modules")) {
        Err(e) if e.kind() == ErrorKind::NotFound => true,
        entries => entries?.next().is_none(),
    };
    check(empty, "{} has submodules of its own.")
}

/// `refs/worktree/saved` and its like belong to one worktree and go with its
/// registration. No branch or remote has to contain what they point to.
pub fn no_own_refs(admin: &Path, end: Instant) -> Result<()> {
    let args = [
        "--count=1",
        "--format=%(refname)",
        "refs/worktree",
        "refs/bisect",
        "refs/rewritten",
    ];
    let refs = refs(admin, &args, end)?;
    check(refs.is_empty(), "{} has Git refs of its own.")
}

/// Refuse a busy repository. For a linked worktree, return its checkout pointer.
pub fn unused(admin: &Path, end: Instant) -> Result<Option<PathBuf>> {
    let fd = directory(admin)?;
    let checkout = check_metadata(admin, &fd, end)?;
    unused_dir(&fd, "Git is using {}.")?;
    Ok(checkout)
}

/// A symbolic ref can send Git to a pipe outside the refs we checked.
/// Check each link in the chain, including HEAD, without following it.
fn check_ref(fd: &File) -> Result<()> {
    let mut bytes = vec![];
    open_regular(fd)?.take(4097).read_to_end(&mut bytes)?;
    let Some(target) = bytes.strip_prefix(b"ref:") else {
        return Ok(());
    };
    let target = target.trim_ascii();
    if bytes.len() > 4096
        || !target.starts_with(b"refs/")
        || target.iter().any(u8::is_ascii_control)
        || target
            .split(|&b| b == b'/')
            .any(|p| matches!(p, b"" | b"." | b".."))
    {
        return Err(Error::new(ErrorKind::InvalidData, UNKNOWN));
    }
    Ok(())
}

/// A linked worktree's object store is outside the item we already walked.
/// Check object types from directory entries. Only refs need their contents read.
fn git_files(dir: &File, name: &Path, depth: u8, end: Instant, refs: bool) -> Result<()> {
    check(depth < 96, UNKNOWN)?;
    let fd = match child(dir, name, OFlags::PATH) {
        Err(e) if depth == 0 && e.kind() == ErrorKind::NotFound => return Ok(()),
        fd => fd?,
    };
    match FileType::from_raw_mode(fstat(&fd)?.st_mode) {
        FileType::RegularFile if depth > 0 && refs => check_ref(&fd),
        FileType::RegularFile if depth > 0 => Ok(()),
        FileType::Directory => each(&fd, |entry, kind| {
            if Instant::now() >= end {
                return Err(Error::new(ErrorKind::TimedOut, UNKNOWN));
            }
            if !refs && kind == FileType::RegularFile {
                return Ok(());
            }
            git_files(&fd, entry, depth + 1, end, refs)
        }),
        _ => Err(Error::other(UNKNOWN)),
    }
}

fn check_refs(dir: &File, end: Instant) -> Result<()> {
    // Both the shared repository and the worktree can have their own tables.
    check(!settings::exists(dir, "reftable")?, UNKNOWN)?;
    check_ref(&child(dir, Path::new("HEAD"), OFlags::PATH)?)?;
    git_files(dir, Path::new("refs"), 0, end, true)
}

/// A linked worktree's registration must point back to a checkout.
/// Marking the checkout can leave the old path missing.
fn checkout_file(admin: &File) -> Result<PathBuf> {
    let file = child(admin, Path::new("gitdir"), OFlags::PATH)?;
    let mut text = String::new();
    open_regular(&file)?.take(16385).read_to_string(&mut text)?;
    check(text.len() <= 16384, UNKNOWN)?;
    let value = text.strip_suffix('\n').unwrap_or(&text);
    check(
        !value.contains(['\0', '\n', '\r']) && value.ends_with("/.git"),
        UNKNOWN,
    )?;
    Ok(PathBuf::from(value))
}

/// Check Git's files before calling Git. Return the checkout pointer for a linked worktree.
fn check_metadata(path: &Path, dir: &File, end: Instant) -> Result<Option<PathBuf>> {
    let readable = |dir: &File, name: &str| match child(dir, Path::new(name), OFlags::PATH) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        fd => open_regular(&fd?).map(drop),
    };
    let linked = settings::exists(dir, "commondir")?;
    check_refs(dir, end)?;
    let checkout = if linked {
        Some(checkout_file(dir)?)
    } else {
        readable(dir, "gitdir")?;
        None
    };
    readable(dir, "index")?;
    check_includes(path, dir, !linked && path.ends_with(".git"), end)?;
    let shared;
    let repository = if linked {
        let common = path
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| Error::other(UNKNOWN))?;
        check(line(&path.join("commondir"))? == "../..", UNKNOWN)?;
        shared = directory(common)?;
        // Git also runs directly on the common directory. A second pointer
        // would send it to an unchecked repository.
        check(!settings::exists(&shared, "commondir")?, UNKNOWN)?;
        check_refs(&shared, end)?;
        check_includes(common, &shared, false, end)?;
        &shared
    } else {
        dir
    };
    for name in ["packed-refs", "shallow", "info/grafts"] {
        readable(repository, name)?;
    }
    git_files(repository, Path::new("objects"), 0, end, false)?;
    // Alternate object stores can in turn name more stores outside this one.
    check(
        !settings::exists(repository, "objects/info/alternates")?,
        UNKNOWN,
    )?;
    Ok(checkout)
}

fn unused_dir(admin: &File, reason: &str) -> Result<()> {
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
        if settings::exists(admin, flag)? {
            return Err(Error::new(ErrorKind::ResourceBusy, reason.to_owned()));
        }
    }
    Ok(())
}

fn registration(gitfile: &File) -> Result<PathBuf> {
    let mut text = String::new();
    open_regular(gitfile)?
        .take(4097)
        .read_to_string(&mut text)?;
    check(text.len() < 4097, UNKNOWN)?;
    Ok(PathBuf::from(
        text.trim_end_matches('\n')
            .strip_prefix("gitdir: ")
            .ok_or_else(|| Error::other(UNKNOWN))?,
    ))
}

/// A submodule can point back to its checkout with a path like ../../../sub.
/// Resolve it from the pinned item without crossing a link or mount. A missing
/// checkout is fine after deinit, provided no later ".." could lead outside.
fn inside(item: &File, at: &Path, value: &str) -> bool {
    if value.is_empty() || value.starts_with(['~', '%', '/']) {
        return false;
    }
    let path = Path::new(value);
    let mut parts = path
        .components()
        .skip_while(|part| *part == Component::ParentDir);
    if parts.any(|part| part == Component::ParentDir) {
        return false;
    }
    match child(item, &at.join(path), OFlags::PATH | OFlags::DIRECTORY) {
        Ok(_) => true,
        Err(e) => e.kind() == ErrorKind::NotFound,
    }
}

/// Have Git parse only this file. It must not open an include before we
/// know whether the target is a pipe.
fn config_fields(mut file: File, end: Instant) -> Result<String> {
    let mut bytes = vec![];
    file.by_ref().take((1 << 20) + 1).read_to_end(&mut bytes)?;
    check(bytes.len() <= 1 << 20, UNKNOWN)?;
    // Most build caches have neither key. Avoid starting Git for each entry.
    bytes.make_ascii_lowercase();
    if !bytes.windows(8).any(|s| s == b"worktree") && !bytes.windows(7).any(|s| s == b"include") {
        return Ok(String::new());
    }
    file.rewind()?;
    output(
        git(Path::new("/dev/null"), end)
            .args(["config", "--file", "-", "--no-includes", "--list", "-z"])
            .stdin(file),
    )
}

fn include(key: &str) -> bool {
    key == "include.path" || key.starts_with("includeif.") && key.ends_with(".path")
}

fn config_entries(
    admin: &File,
    end: Instant,
    mut visit: impl FnMut(&str, &str) -> Result<()>,
) -> Result<()> {
    for name in ["config", "config.worktree"] {
        let fd = match child(admin, Path::new(name), OFlags::PATH) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            fd => fd?,
        };
        let config = config_fields(open_regular(&fd)?, end)?;
        for entry in config.split_terminator('\0') {
            let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
            visit(key, value)?;
        }
    }
    Ok(())
}

/// Check direct includes before any command that reads repository settings.
/// Leave nested includes and paths that need Git's expansion alone.
fn check_includes(path: &Path, admin: &File, clone: bool, end: Instant) -> Result<()> {
    let mut left = 10;
    config_entries(admin, end, |key, value| {
        if include(key) {
            check(
                left > 0 && !value.is_empty() && !value.starts_with(['~', '%']),
                UNKNOWN,
            )?;
            left -= 1;
            let target = Path::new(value);
            let fd = if target.is_relative() {
                child(admin, target, OFlags::PATH)?
            } else if let Ok(local) = target.strip_prefix(path) {
                child(admin, local, OFlags::PATH)?
            } else {
                // Ordinary clones can share a settings file in the user's home.
                // A linked worktree must keep its includes in Git's directory.
                let home = settings::home();
                check(clone && home.is_absolute(), UNKNOWN)?;
                let local = target
                    .strip_prefix(&home)
                    .map_err(|_| Error::other(UNKNOWN))?;
                child(&directory(&home)?, local, OFlags::PATH)?
            };
            let fields = config_fields(open_regular(&fd)?, end)?;
            for entry in fields.split_terminator('\0') {
                let key = entry.split_once('\n').map_or(entry, |(key, _)| key);
                check(!include(key), UNKNOWN)?;
            }
        }
        Ok(())
    })
}

/// A config include can redirect the checkout too. Do not follow it during
/// an override. The ordinary clone check reads Git's effective settings.
fn local_checkout(item: &File, at: &Path, admin: &File, end: Instant) -> Result<()> {
    let reason = "Another checkout may need this repository.";
    config_entries(admin, end, |key, value| {
        check(
            !include(key) && (key != "core.worktree" || inside(item, at, value)),
            reason,
        )
    })
}

fn check_checkout(old: &Path, path: &Path, rest: &Path, marker: &str) -> Result<()> {
    // A worktree may have been registered through an area's bind mount.
    // Compare open parent directories even when marking broke the old path.
    let old_dir = old
        .parent()
        .filter(|dir| dir.ends_with(rest))
        .and_then(|dir| dir.ancestors().nth(rest.components().count()))
        .ok_or_else(|| Error::other(UNKNOWN))?;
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
    let recorded = old_dir
        .file_name()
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
    )
}

/// Check a clone or worktree even when the user accepted the loss of its commits.
/// The worktree registration lives outside the item. Never change it here.
pub fn check_idle(
    git: &File,
    item: &File,
    at: &Path,
    marker: &str,
    original: Option<&Path>,
    end: Instant,
) -> Result<()> {
    let busy = "Git is using this repository.";
    let info = git.metadata()?;
    if info.is_dir() {
        unused_dir(git, busy)?;
        return local_checkout(item, at, git, end);
    }
    let unknown = "Could not check the Git registration.";
    check(info.is_file(), unknown)?;
    let link = format!("/proc/self/fd/{}", git.as_raw_fd());
    let admin = registration(git).map_err(|_| Error::other(unknown))?;
    // Both worktrees and submodules can record a relative Git directory.
    // A missing or unreadable registration cannot tell us whether Git is busy.
    let checkout = fs::read_link(link)?;
    let path = checkout
        .parent()
        .ok_or_else(|| Error::other(unknown))?
        .join(admin);
    let dir = directory(&path).map_err(|_| Error::other(unknown))?;
    check(settings::git_admin(&dir)?, unknown)?;
    // Resolve ".." in a relative pointer before comparing absolute includes.
    let path = fs::read_link(format!("/proc/self/fd/{}", dir.as_raw_fd()))
        .map_err(|_| Error::other(unknown))?;
    if let Some(pointer) = check_metadata(&path, &dir, end).map_err(|_| Error::other(unknown))? {
        let rest = at.parent().ok_or_else(|| Error::other(unknown))?;
        let root = original
            .or_else(|| checkout.ancestors().nth(at.components().count()))
            .ok_or_else(|| Error::other(unknown))?;
        check_checkout(&path.join(pointer), root, rest, marker)
            .map_err(|_| Error::other(unknown))?;
    }
    unused_dir(&dir, busy)
}

pub fn is_commit_id(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn head(admin: &Path, end: Instant) -> Result<String> {
    let oid = output(git(admin, end).args(["rev-parse", "--verify", "HEAD^{commit}"]))?;
    let oid = oid.trim();
    check(is_commit_id(oid), UNKNOWN)?;
    Ok(oid.to_owned())
}

/// An empty Git directory. With the objects of a repository it answers questions
/// about its commits and files, and no setting, filter or hook of it can run.
pub fn private(oid: &str) -> Result<tempfile::TempDir> {
    let temp = tempfile::tempdir()?;
    for dir in ["refs", "objects", "info"] {
        fs::create_dir(temp.path().join(dir))?;
    }
    fs::write(temp.path().join("HEAD"), format!("{oid}\n"))?;
    Ok(temp)
}

/// Copy a small file of a repository to its private Git directory, if it has one.
pub fn copy(common: &Path, private: &Path, name: &str) -> Result<()> {
    match read_small(&common.join(name), 1 << 20) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        bytes => fs::write(private.join(name), bytes?),
    }
}

/// Files that Git ignores can be made again, except for settings and keys. Those
/// are often the only copy.
fn secret(name: &[u8]) -> bool {
    let ends = |list: &[&str]| list.iter().any(|end| name.ends_with(end.as_bytes()));
    let name = name.rsplit(|b| *b == b'/').next().unwrap_or(name);
    match name {
        b".env" | b".envrc" | b".netrc" | b"id_rsa" | b"id_ecdsa" | b"id_ed25519" => true,
        _ if name.starts_with(b".env.") => !ends(&[".example", ".sample", ".template", ".dist"]),
        _ => ends(&[".pem", ".key", ".p12", ".pfx", ".jks", ".keystore"]),
    }
}

/// Does the index in `admin` have changes that the commit does not have? The
/// private Git directory in `temp` keeps the settings of the repository out.
pub fn staged(temp: &Path, admin: &Path, common: &Path, oid: &str, end: Instant) -> Result<bool> {
    let index = admin.join("index");
    check(index.symlink_metadata()?.is_file(), UNKNOWN)?;
    let same = git(temp, end)
        .env("GIT_OBJECT_DIRECTORY", common.join("objects"))
        .env("GIT_INDEX_FILE", index)
        .args(["diff-index", "--cached", "--quiet", oid, "--"])
        .status()?
        .success();
    Ok(!same)
}

/// Fails when a checkout has files that its commit does not have. `admin` holds
/// its index and `common` its objects.
pub fn no_own_files(
    fd: &File,
    admin: &Path,
    common: &Path,
    oid: &str,
    marked: bool,
    end: Instant,
) -> Result<()> {
    // The checkout can define filters. Compare against a clean index in
    // a private Git directory so no repository or user filters can run.
    let temp = private(oid)?;
    let cmd = || {
        let mut cmd = git(temp.path(), end);
        cmd.current_dir(format!("/proc/self/fd/{}", fd.as_raw_fd()))
            .env("GIT_OBJECT_DIRECTORY", common.join("objects"))
            .arg("--work-tree=.");
        cmd
    };
    check(!staged(temp.path(), admin, common, oid, end)?, DIRTY)?;
    check(cmd().args(["read-tree", oid]).status()?.success(), UNKNOWN)?;
    let mut diff = cmd();
    diff.args(["diff", "--quiet", "--no-ext-diff", "--no-textconv"]);
    // Git would start another Git in a nested repository, with the settings there.
    diff.arg("--ignore-submodules=dirty");
    if marked {
        // A missing file is in the commit. An interrupted cleanup leaves some out,
        // and so does a sparse checkout.
        diff.arg("--diff-filter=d");
    }
    check(diff.arg("--").status()?.success(), DIRTY)?;
    let list = |args: &[&str], wanted: fn(&[u8]) -> bool| {
        let found = first(
            cmd().args(["ls-files", "--others", "-z"]).args(args),
            0,
            wanted,
        )?;
        Ok::<_, Error>(found.map(|name| display(Path::new(OsStr::from_bytes(&name)))))
    };
    if !marked {
        return check(list(&[], |_| true)?.is_none(), DIRTY);
    }
    copy(common, temp.path(), "info/exclude")?;
    if let Some(name) = list(&["--exclude-standard"], |_| true)? {
        return Err(Error::other(format!("{{}} has an untracked file, {name}.")));
    }
    let ignored = ["--exclude-standard", "--ignored", "--directory"];
    if let Some(name) = list(&ignored, secret)? {
        return Err(Error::other(format!(
            "{{}} has a file that can hold settings or keys, {name}."
        )));
    }
    // Git does not list files in the folder of a submodule that nobody fetched.
    let mut stray = None;
    let submodule = |entry: &[u8]| {
        let path = entry
            .strip_prefix(b"160000 ")
            .and_then(|entry| entry.splitn(2, |b| *b == b'\t').nth(1));
        let Some(path) = path.map(|path| Path::new(OsStr::from_bytes(path))) else {
            return false;
        };
        let own = match child(fd, path, OFlags::PATH | OFlags::DIRECTORY) {
            Ok(dir) => !matches!(settings::exists(&dir, ".git"), Ok(true)) && !nothing_in(&dir),
            Err(e) => e.kind() != ErrorKind::NotFound,
        };
        if own {
            stray = Some(display(path));
        }
        own
    };
    first(cmd().args(["ls-files", "--stage", "-z"]), 0, submodule)?;
    if let Some(name) = stray {
        return Err(Error::other(format!(
            "{{}} has untracked files in the submodule {name}."
        )));
    }
    Ok(())
}

/// A cleanup that somebody stopped can leave a part of a `.git` folder.
fn nothing_in(dir: &File) -> bool {
    each(dir, |name, _| {
        let rest = child(dir, name, OFlags::PATH | OFlags::DIRECTORY)?;
        check(rest_of_git(&rest, Some(name.as_os_str()))?, UNKNOWN)
    })
    .is_ok()
}

impl Worktree {
    fn inspect(
        item: &File,
        fd: &File,
        path: &Path,
        rest: &Path,
        marker: &str,
        end: Instant,
    ) -> Result<Self> {
        let gitfile = child(fd, Path::new(".git"), OFlags::PATH)?;
        let admin = registration(&gitfile)?;
        let entries = admin.parent().ok_or_else(|| Error::other(UNKNOWN))?;
        let common = entries
            .parent()
            .ok_or_else(|| Error::other(UNKNOWN))?
            .to_owned();
        check(
            entries.ends_with("worktrees"),
            "{} belongs to another repository, such as a submodule does.",
        )?;
        // The item can have another path through a bind mount.
        let top = item.metadata()?;
        let inside = common
            .ancestors()
            .any(|p| fs::metadata(p).is_ok_and(|m| (m.dev(), m.ino()) == (top.dev(), top.ino())));
        check(
            admin.is_absolute()
                && !admin.components().any(|c| c == Component::ParentDir)
                && common.ends_with(".git")
                && !inside
                && line(&admin.join("commondir"))? == "../..",
            UNKNOWN,
        )?;
        let identity = file_id(&directory(&admin)?)?;
        let old = unused(&admin, end)?.ok_or_else(|| Error::other(UNKNOWN))?;
        check_checkout(&old, path, rest, marker)?;
        no_submodules(&admin)?;
        no_own_refs(&admin, end)?;
        let state = state(&admin)?;
        let oid = head(&admin, end)?;
        let worktree = Self {
            gitfile: rest.join(".git"),
            common,
            admin,
            identity,
            old,
            state,
            oid,
            end,
        };
        check(worktree.saved()?, UNIQUE)?;
        let Self {
            common, admin, oid, ..
        } = &worktree;
        no_own_files(fd, admin, common, oid, !marker.is_empty(), end)?;
        Ok(worktree)
    }

    /// Does another branch or a remote have its commit?
    fn saved(&self) -> Result<bool> {
        let own = self.state.0.strip_prefix("ref: ").unwrap_or("");
        let args = [
            "--format=%(refname)",
            "--contains",
            &self.oid,
            "refs/heads",
            "refs/remotes",
        ];
        let refs = refs(&self.common, &args, self.end)?;
        Ok(refs.lines().any(|name| name != own))
    }

    /// A registration can change while we check the other worktrees in
    /// the item. Check both pointers once more before claiming the item.
    pub fn check_registration(&self, item: &File) -> Result<()> {
        let gitfile = child(item, &self.gitfile, OFlags::PATH)?;
        let dir = directory(&self.admin)?;
        check(
            registration(&gitfile)? == self.admin
                && file_id(&dir)? == self.identity
                && checkout_file(&dir)? == self.old,
            CHANGED,
        )
    }

    pub fn unchanged(&self) -> Result<()> {
        // `git reset --soft` only moves the branch.
        let same = unused(&self.admin, self.end).is_ok_and(|old| old.as_ref() == Some(&self.old))
            && no_submodules(&self.admin).is_ok()
            && no_own_refs(&self.admin, self.end).is_ok()
            && self.state == state(&self.admin)?
            && self.oid == head(&self.admin, self.end)?;
        check(same && self.saved()?, CHANGED)
    }

    pub fn prune(self) -> Result<()> {
        let msg = "Deleted the worktree. Check its Git registration.";
        check(
            self.identity == file_id(&directory(&self.admin)?)? && !self.old.try_exists()?,
            msg,
        )?;
        self.unchanged()?;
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
        check(settings::private_dir(&source, &fstat(&source)?), msg)?;
        private_registration(&registration, 0)?;
        check(file_id(&registration)? == self.identity, msg)?;
        renameat_with(&source, name, &dest, name, RenameFlags::NOREPLACE)?;
        let moved = temp.path().join("worktrees").join(name);
        let result = (|| {
            private_registration(&registration, 0)?;
            check(
                file_id(&child(
                    &dest,
                    Path::new(name),
                    OFlags::PATH | OFlags::DIRECTORY,
                )?)? == self.identity
                    // Git can have written there up to the rename, and to the other branches.
                    && unused(&moved, self.end).is_ok_and(|old| old.as_ref() == Some(&self.old))
                    && no_submodules(&moved).is_ok()
                    && no_own_refs(&moved, self.end).is_ok()
                    && self.state == state(&moved)?
                    && self.saved()?,
                msg,
            )?;
            check(
                git(temp.path(), self.end)
                    .args(["worktree", "prune", "--expire=now"])
                    .status()?
                    .success()
                    && !moved.try_exists()?,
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

// Git prunes the registration recursively. Leave it alone if another user
// can change it or a program could be waiting on a pipe or socket.
fn private_registration(dir: &File, depth: u8) -> Result<()> {
    check(
        depth < 96 && settings::private_dir(dir, &fstat(dir)?),
        UNKNOWN,
    )?;
    each(dir, |name, _| {
        let fd = child(dir, name, OFlags::PATH)?;
        let st = fstat(&fd)?;
        check(st.st_uid == rustix::process::getuid().as_raw(), UNKNOWN)?;
        match FileType::from_raw_mode(st.st_mode) {
            FileType::Directory => private_registration(&fd, depth + 1)?,
            FileType::RegularFile | FileType::Symlink => (),
            _ => return Err(Error::other(UNKNOWN)),
        }
        Ok(())
    })
}
