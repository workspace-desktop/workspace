use crate::{
    check, clone, directory, file_id, open_regular, read_small, settings,
    sweep::{cache, child, display, each, recovery::rest_of_git, CHANGED},
    Result,
};
use rustix::fs::{fstat, renameat_with, FileType, OFlags, RenameFlags};
use rustix::process::{set_parent_process_death_signal, Signal};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Error, ErrorKind, Read, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::{ffi::OsStrExt, process::CommandExt};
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
    pub end: Instant,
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

/// Why deleting an item could lose work.
pub struct Problems {
    /// The user decides and has to know all of them. Automatic cleanup needs only one.
    pub all: bool,
    /// Git stops then, and nothing that it says after that is true.
    pub end: Instant,
    pub list: Vec<Error>,
}

impl Problems {
    pub fn new(all: bool) -> Self {
        let (end, list) = (Instant::now(), vec![]);
        Self { all, end, list }
    }

    /// Go on after a problem when all of them count.
    pub fn note(&mut self, result: Result<()>) -> Result<()> {
        if Instant::now() >= self.end {
            return result;
        }
        self.keep(result)
    }

    /// The same for what Git found before the time was up.
    fn keep(&mut self, result: Result<()>) -> Result<()> {
        match result {
            Err(e) if self.all => {
                let last = self.list.last().map(Error::to_string);
                if last != Some(e.to_string()) {
                    self.list.push(e);
                }
                Ok(())
            }
            result => result,
        }
    }
}

/// Check the repository at `rest` in an item, where `rest` is empty for the item
/// itself. An empty marker is for an item that nobody marked. A worktree comes back
/// to be pruned.
pub fn inspect(
    item: &File,
    path: &Path,
    rest: &Path,
    marker: &str,
    problems: &mut Problems,
) -> Result<Option<Worktree>> {
    let before = problems.list.len();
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
            clone::inspect(&fd, &path.join(rest).join(".git"), problems)?;
            return Ok(None);
        }
        Worktree::inspect(item, &fd, path, rest, marker, problems).map(Some)
    })();
    let mut own = problems.list.split_off(before);
    let found = result.unwrap_or_else(|e| {
        let late = Instant::now() >= problems.end;
        own.push(if late {
            Error::other("Checking {} took too long.")
        } else {
            e
        });
        None
    });
    let mut own = own.into_iter().map(|e| {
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
    });
    if problems.all {
        problems.list.extend(own);
        return Ok(found);
    }
    own.next().map_or(Ok(found), Err)
}

pub fn git(dir: &Path, end: Instant) -> Command {
    let left = end.saturating_duration_since(Instant::now()).as_secs() + 1;
    let mut cmd = Command::new("/usr/bin/timeout");
    cmd.env_clear()
        .env("PATH", "/usr/bin")
        // Git stops at an include in `~/` without it. The settings of the user stay out.
        .env("HOME", settings::home())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        // Some Git processes ignore the first signal. The alarm of the helper comes later.
        .arg("--kill-after=5")
        .arg(left.to_string())
        .arg("/usr/bin/git")
        .arg("--git-dir")
        .arg(dir)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.excludesFile=/dev/null",
            "-c",
            "core.attributesFile=/dev/null",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    // Settings stops a check that nobody waits for any more. `timeout` passes this on to Git.
    // If the helper ends just before this call, `timeout` still ends Git when the time is up.
    unsafe {
        cmd.pre_exec(|| Ok(set_parent_process_death_signal(Some(Signal::TERM))?));
    }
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
    let mut pipe = BufReader::new(pipe);
    let mut found = None;
    let mut entry = vec![];
    // The last one has no end when something stopped Git.
    while pipe.read_until(end, &mut entry)? > 0 && entry.pop() == Some(end) {
        if wanted(&entry) {
            found = Some(entry);
            break;
        }
        entry.clear();
    }
    drop(pipe);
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
pub fn unused(admin: &Path) -> Result<Option<PathBuf>> {
    let fd = directory(admin)?;
    let checkout = linked(admin, &fd)?;
    let common = checkout.is_some().then(|| admin.join("../.."));
    // Its HEAD and its histories are in another format there.
    let table = common.as_deref().unwrap_or(admin).join("reftable");
    check(!table.try_exists()?, UNKNOWN)?;
    unused_dir(&fd, "Git is using {}.")?;
    Ok(checkout)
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

/// The checkout that the registration of a linked worktree names. Other repositories have none.
fn linked(path: &Path, admin: &File) -> Result<Option<PathBuf>> {
    if !settings::exists(admin, "commondir")? {
        return Ok(None);
    }
    // A second pointer would send Git to a repository that nobody checked.
    let next = path.join("../../commondir");
    check(
        line(&path.join("commondir"))? == "../.." && !next.try_exists()?,
        UNKNOWN,
    )?;
    checkout_file(admin).map(Some)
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

fn gone(path: &Path) -> bool {
    matches!(directory(path), Err(e) if e.kind() == ErrorKind::NotFound)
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

/// The files of a clone can be in another folder. An include can say so too, and nothing
/// follows it here. The ordinary clone check reads Git's effective settings.
fn local_checkout(item: &File, at: &Path, admin: &File, end: Instant) -> Result<()> {
    // Most build caches have neither key. Avoid starting Git for each entry.
    for (key, value) in own_settings(admin, &["worktree", "include"], end)? {
        let include =
            key == "include.path" || key.starts_with("includeif.") && key.ends_with(".path");
        check(
            !include && (key != "core.worktree" || inside(item, at, &value)),
            "Another checkout may need this repository.",
        )?;
    }
    Ok(())
}

/// Does the repository itself say that it has no checkout? One that somebody made with
/// `--separate-git-dir` looks the same, and only its checkout knows where it is.
pub fn bare(admin: &File, end: Instant) -> bool {
    let list = own_settings(admin, &["bare", "worktree"], end).unwrap_or_default();
    let mut values = list.iter().filter(|(key, _)| key == "core.bare").peekable();
    values.peek().is_some()
        && values.all(|(_, value)| value == "true")
        && !list.iter().any(|(key, _)| key == "core.worktree")
}

/// The settings in the files of a repository, without what they include. A file without any
/// of these words has nothing to say.
fn own_settings(admin: &File, words: &[&str], end: Instant) -> Result<Vec<(String, String)>> {
    let mut list = vec![];
    for name in ["config", "config.worktree"] {
        let fd = match child(admin, Path::new(name), OFlags::PATH) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            fd => fd?,
        };
        let mut file = open_regular(&fd)?;
        let mut bytes = vec![];
        file.by_ref().take((1 << 20) + 1).read_to_end(&mut bytes)?;
        check(bytes.len() <= 1 << 20, UNKNOWN)?;
        bytes.make_ascii_lowercase();
        let has = |word: &&str| {
            bytes
                .windows(word.len())
                .any(|part| part == word.as_bytes())
        };
        if !words.iter().any(has) {
            continue;
        }
        file.rewind()?;
        let mut cmd = git(Path::new("/dev/null"), end);
        cmd.args(["config", "--file", "-", "--no-includes", "--list", "-z"]);
        for entry in output(cmd.stdin(file))?.split_terminator('\0') {
            let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
            list.push((key.into(), value.into()));
        }
    }
    Ok(list)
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
    // An unreadable registration cannot tell us whether Git is busy.
    let checkout = fs::read_link(link)?;
    let path = checkout
        .parent()
        .ok_or_else(|| Error::other(unknown))?
        .join(admin);
    if gone(&path) {
        // Git cannot be using what is not there.
        return Ok(());
    }
    let dir = directory(&path).map_err(|_| Error::other(unknown))?;
    check(settings::git_admin(&dir)?, unknown)?;
    if let Some(pointer) = linked(&path, &dir).map_err(|_| Error::other(unknown))? {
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

/// The folder for the private Git directories. Only the helper uses it.
fn private_folder() -> Result<PathBuf> {
    let folder = settings::state().join("git");
    let mut make = fs::DirBuilder::new();
    make.recursive(true).mode(0o700).create(&folder)?;
    let st = folder.symlink_metadata()?;
    let mine = st.uid() == rustix::process::getuid().as_raw();
    check(st.is_dir() && mine && st.mode() & 0o077 == 0, UNKNOWN)?;
    Ok(folder)
}

/// The process that made a private Git directory, from a name such as `1234-aB3xYz`.
fn maker(name: &OsStr) -> Option<u32> {
    let (id, rest) = name.to_str()?.split_once('-')?;
    let own = rest.len() == 6
        && (id.to_owned() + rest)
            .bytes()
            .all(|b| b.is_ascii_alphanumeric());
    id.parse().ok().filter(|_| own)
}

/// Delete the private Git directories of runs that somebody stopped.
pub fn leftovers() {
    let entries = private_folder().and_then(fs::read_dir);
    for entry in entries.into_iter().flatten().flatten() {
        let ended =
            maker(&entry.file_name()).is_some_and(|id| !Path::new(&format!("/proc/{id}")).exists());
        // This is the type of the entry itself, so never of what a link leads to.
        if ended && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// An empty Git directory. With the objects of a repository it answers questions
/// about its commits and files, and no setting, filter or hook of it can run.
pub fn private(oid: &str) -> Result<tempfile::TempDir> {
    let name = format!("{}-", std::process::id());
    let temp = tempfile::Builder::new()
        .prefix(&name)
        .rand_bytes(6)
        .tempdir_in(private_folder()?)?;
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

/// Files that Git ignores can be made again, except for settings, keys, notes and data.
/// Those are often the only copy.
fn secret(name: &[u8]) -> bool {
    const NAMES: &str = ".env .envrc .dev.vars .netrc .npmrc .pypirc .htpasswd credentials \
        credentials.json id_rsa id_ecdsa id_ed25519 notes.md notes.txt todo.md todo.txt";
    const ENDS: &str = ".env .pem .key .p12 .pfx .jks .keystore .kdbx .ppk .tfstate \
        .tfstate.backup .tfvars .sqlite .sqlite3 .db";
    let name = name.rsplit(|b| *b == b'/').next().unwrap_or(name);
    let name = String::from_utf8_lossy(name).to_lowercase();
    let ends = |list: &str| list.split(' ').any(|end| name.ends_with(end));
    if name.starts_with(".env.") || name.starts_with(".dev.vars.") {
        return !ends(".example .sample .template .dist");
    }
    NAMES.split(' ').any(|known| name == known) || ends(ENDS)
}

/// Programs fill these folders again. Nobody looks for own files in there.
const BUILT: &str =
    "node_modules bower_components site-packages vendor target dist build coverage \
    DerivedData __pycache__ venv .venv .tox .nox .next .nuxt .svelte-kit .output .turbo .cache \
    .parcel-cache .gradle .terraform .pnpm-store .yarn .npm";

fn built(name: &OsStr) -> bool {
    BUILT.split(' ').any(|built| name == built)
}

/// So many ignored files outside of those folders are fine for one repository.
const ENTRIES: u32 = if cfg!(test) { 1000 } else { 1_000_000 };

/// Name the first files of a list. Nobody reads a thousand.
fn files(one: &str, many: &str, names: &[String]) -> Result<()> {
    Err(Error::other(match names {
        [] => return Ok(()),
        [name] => format!("{{}} has {one} {name}."),
        [a, b, c, _, ..] => format!("{{}} has {many} {a}, {b}, {c} and more."),
        _ => format!("{{}} has {many} {}.", names.join(", ")),
    }))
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

/// Look for files in a checkout that its commit does not have. `admin` holds its index
/// and `common` its objects.
pub fn no_own_files(
    fd: &File,
    admin: &Path,
    common: &Path,
    oid: &str,
    marked: bool,
    problems: &mut Problems,
) -> Result<()> {
    let end = problems.end;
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
    let staged = staged(temp.path(), admin, common, oid, end)?;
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
    let same = !staged && diff.arg("--").status()?.success();
    problems.note(check(same, DIRTY))?;
    let left = Cell::new(ENTRIES + 1);
    let list = |args: &[&str], names: &mut Vec<String>, wanted: &dyn Fn(&[u8]) -> bool| {
        let mut cmd = cmd();
        first(
            cmd.args(["ls-files", "--others", "-z"]).args(args),
            0,
            |name| {
                if wanted(name) {
                    let path = display(Path::new(OsStr::from_bytes(name)));
                    if !names.contains(&path) {
                        names.push(path);
                    }
                }
                names.len() > 3 || left.get() == 0
            },
        )
    };
    let mut names = vec![];
    if !marked {
        let result = list(&[], &mut names, &|_| true);
        problems.keep(check(names.is_empty(), DIRTY))?;
        return result.map(drop);
    }
    // `info/exclude` is a list that only this repository has. People put their own files
    // there, so what it names is untracked. Only builds and repositories in there are not.
    let listed = |name: &[u8]| {
        let folder = Path::new(OsStr::from_bytes(name)).parent();
        name.ends_with(b"/") || folder.is_some_and(|folder| folder.iter().any(built))
    };
    let standard = "--exclude-standard";
    let mut keys = vec![];
    // The same in folders that Git ignores as a whole.
    let tagged =
        |dir: &&Path| child(fd, dir, OFlags::PATH | OFlags::DIRECTORY).is_ok_and(|dir| cache(&dir));
    // The folder of the last file, and the last cache.
    let at = RefCell::new((PathBuf::new(), None::<PathBuf>));
    let own = |name: &[u8]| {
        let path = Path::new(OsStr::from_bytes(name));
        let folder = path.parent().unwrap_or(path);
        if folder.iter().any(built) {
            return false;
        }
        let (last, tag) = &mut *at.borrow_mut();
        if folder != last {
            if !tag.as_ref().is_some_and(|tag| folder.starts_with(tag)) {
                // The folders that both files are in have no tag.
                let new = folder.ancestors().take_while(|dir| !last.starts_with(dir));
                *tag = new.filter(tagged).last().map(Path::to_owned);
            }
            folder.clone_into(last);
        }
        if tag.is_some() {
            return false;
        }
        left.set(left.get() - 1);
        secret(name)
    };
    // The folders that Git ignores as a whole, and those in build folders that only
    // `info/exclude` names.
    let (whole, hidden) = (RefCell::new(HashSet::new()), RefCell::new(HashSet::new()));
    let folder = |name: &[u8]| {
        let path = Path::new(OsStr::from_bytes(name));
        name.ends_with(b"/").then(|| path.to_owned())
    };
    let ignored = |name: &[u8]| {
        whole.borrow_mut().extend(folder(name));
        secret(name)
    };
    // A key next to tracked files in a build folder is not on the first lists.
    let key = |name: &[u8]| {
        hidden.borrow_mut().extend(folder(name).filter(|path| {
            let inside = path.parent().is_some_and(|dir| dir.iter().any(built));
            inside && !path.file_name().is_some_and(built) && !whole.borrow().contains(path)
        }));
        listed(name) && secret(name)
    };
    let inside = |name: &[u8]| {
        let path = Path::new(OsStr::from_bytes(name));
        let hidden = hidden.borrow();
        let mut dirs = path.ancestors().skip(1);
        let first = dirs.find(|dir| hidden.contains(*dir) || dir.file_name().is_some_and(built));
        secret(name)
            && first.is_some_and(|dir| hidden.contains(dir))
            && !path.ancestors().skip(1).any(|dir| tagged(&dir))
    };
    // The first list leaves these to a later one, which an error can prevent.
    let later = RefCell::new(vec![]);
    let first_list = |name: &[u8]| {
        if listed(name) && secret(name) && later.borrow().len() < 4 {
            let path = display(Path::new(OsStr::from_bytes(name)));
            later.borrow_mut().push(path);
        }
        !listed(name)
    };
    let result = (|| {
        list(&[standard], &mut names, &first_list)?;
        list(&[standard, "--ignored", "--directory"], &mut keys, &ignored)?;
        list(&[standard, "--ignored"], &mut keys, &own)?;
        // The other lists have no limit.
        let few = left.replace(1) > 0;
        copy(common, temp.path(), "info/exclude")?;
        list(&[standard], &mut names, &listed)?;
        list(&[standard, "--ignored", "--directory"], &mut keys, &key)?;
        if !hidden.borrow().is_empty() {
            list(&[standard, "--ignored"], &mut keys, &inside)?;
        }
        check(few, "{} has too many ignored files to check.")
    })();
    // The user has to know what is on the lists, also when a later one failed.
    if result.is_err() {
        let mut later = later.into_inner();
        later.retain(|name| !names.contains(name) && !keys.contains(name));
        names.splice(0..0, later);
    }
    problems.keep(files("an untracked file,", "untracked files:", &names))?;
    problems.keep(files(
        "an ignored file that can be the only copy,",
        "ignored files that can be the only copy:",
        &keys,
    ))?;
    problems.note(result)?;
    // Git does not list files in the folder of a submodule that nobody fetched.
    let mut names = vec![];
    let result = first(cmd().args(["ls-files", "--stage", "-z"]), 0, |entry| {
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
            names.push(display(path));
        }
        names.len() > 3
    });
    problems.keep(files(
        "untracked files in the submodule",
        "untracked files in the submodules",
        &names,
    ))?;
    result.map(drop)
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
        problems: &mut Problems,
    ) -> Result<Self> {
        let end = problems.end;
        let gitfile = child(fd, Path::new(".git"), OFlags::PATH)?;
        let admin = registration(&gitfile)?;
        let at = path.join(rest).join(&admin);
        if gone(&at) {
            let common = at.parent().and_then(Path::parent);
            return Err(Error::other(if common.is_none_or(gone) {
                "The repository of {} is gone or has moved."
            } else {
                "The repository of {} does not know it any more."
            }));
        }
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
        let old = unused(&admin)?.ok_or_else(|| Error::other(UNKNOWN))?;
        check_checkout(&old, path, rest, marker)?;
        problems.note(no_submodules(&admin))?;
        problems.note(no_own_refs(&admin, end))?;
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
        // Its folder does not hold the branch, so that stays after a deletion.
        let unique = match worktree.state.0.strip_prefix("ref: refs/heads/") {
            Some(branch) => format!(
                "{{}} is on the branch {}, and no other branch or remote has all of its commits. The branch stays in its repository.",
                display(Path::new(branch))
            ),
            None => "{} has commits that no branch or remote has.".into(),
        };
        problems.note(worktree.saved().and_then(|saved| check(saved, &unique)))?;
        let Self {
            common, admin, oid, ..
        } = &worktree;
        let marked = !marker.is_empty();
        no_own_files(fd, admin, common, oid, marked, problems)?;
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
        let same = unused(&self.admin).is_ok_and(|old| old.as_ref() == Some(&self.old))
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
                    && unused(&moved).is_ok_and(|old| old.as_ref() == Some(&self.old))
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

#[test]
fn half_an_entry() {
    let mut list = Command::new("printf");
    let mut seen = vec![];
    let see = |entry: &[u8]| {
        seen.push(entry.to_vec());
        false
    };
    first(list.arg("a\\0b\\0half"), 0, see).unwrap();
    assert_eq!(seen, [b"a", b"b"]);
}

#[test]
fn found_before_the_end() {
    let mut problems = Problems::new(true);
    assert!(problems.note(Err(Error::other("late"))).is_err());
    assert!(problems.keep(Err(Error::other("found"))).is_ok());
    assert_eq!(problems.list.len(), 1);
    assert!(Problems::new(false)
        .keep(Err(Error::other("found")))
        .is_err());
}

#[test]
fn own_names() {
    for name in [
        ".env",
        "app/prod.env",
        ".env.local",
        ".dev.vars",
        "terraform.tfstate",
        "data.sqlite",
        "local/Server.KEY",
        "NOTES.md",
    ] {
        assert!(secret(name.as_bytes()), "{name}");
    }
    for name in [".env.example", "a.log", "keys", "main.o", "notes.md.html"] {
        assert!(!secret(name.as_bytes()), "{name}");
    }
}
