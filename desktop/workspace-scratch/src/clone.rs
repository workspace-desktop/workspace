//! A clone can go when its remotes have every commit in it. The commits that came
//! from a remote are the saved ones, and everything else has to lead to one of them.
use crate::{
    check, directory, file_id, read_small,
    sweep::child,
    worktree::{
        copy, first, git, head, is_commit_id, line, no_own_files, no_own_refs, no_submodules,
        output, private, unused, UNKNOWN,
    },
    Result,
};
use rustix::fs::OFlags;
use std::fs::{self, File};
use std::io::{Error, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

const UNIQUE: &str = "{} has commits that no remote has.";

/// Is this repository on another computer? A copy on this one can go next.
fn network(url: &str) -> bool {
    let host = if let Some((scheme, rest)) = url.split_once("://") {
        if !["https", "http", "ssh", "git"].contains(&scheme) {
            return false;
        }
        let host = rest.split('/').next().unwrap_or_default();
        host.rsplit_once('@').map_or(host, |(_, host)| host)
    } else {
        // Git takes `user@host:path` for a path when a slash comes first.
        match url.split_once(':').and_then(|(at, _)| at.split_once('@')) {
            Some((user, host)) if !user.contains('/') && !host.contains(['/', '[']) => host,
            _ => return false,
        }
    };
    let local = ["localhost", "127.", "[::1]"];
    !host.is_empty() && !local.iter().any(|name| host.starts_with(name))
}

/// Each remote, and whether all its addresses are on the network.
fn remotes(dir: &Path, end: Instant) -> Result<Vec<(String, bool)>> {
    let config = output(git(dir, end).args(["config", "--list", "-z"]))?;
    let mut found = vec![];
    for entry in config.split_terminator('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        // These can send every address, or all the files, to another place.
        check(
            !(key.starts_with("url.") && key.ends_with(".insteadof")) && key != "core.worktree",
            UNKNOWN,
        )?;
        let name = key.strip_prefix("remote.");
        if let Some(name) = name.and_then(|name| name.strip_suffix(".url")) {
            found.push((format!("refs/remotes/{name}/"), network(value)));
        }
    }
    Ok(found)
}

/// The commit and the time of `git clone`, from the first line of the history.
fn cloned(fd: &File) -> Result<Option<(String, u64)>> {
    let log = Path::new(".git/logs/HEAD");
    let file = match child(fd, log, OFlags::RDONLY | OFlags::NONBLOCK) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    check(file.metadata()?.is_file(), UNKNOWN)?;
    let mut bytes = vec![];
    file.take(16384).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let Some((who, url)) = text
        .split_once('\n')
        .and_then(|(line, _)| line.split_once('\t'))
        .and_then(|(who, what)| Some((who, what.strip_prefix("clone: from ")?)))
    else {
        return Ok(None);
    };
    // The names of its remote can have been those of the other folder ever since.
    check(
        network(url),
        "{} was cloned from this computer, so its remote may not have everything.",
    )?;
    let commit = who.split(' ').nth(1).filter(|id| is_commit_id(id));
    let time = who.rsplit(' ').nth(1).and_then(|time| time.parse().ok());
    Ok(commit.map(str::to_owned).zip(time))
}

/// Commits of earlier fetches that came over the network.
fn fetched(dir: &Path) -> Result<Vec<String>> {
    let bytes = match read_small(&dir.join("FETCH_HEAD"), 1 << 20) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        bytes => bytes?,
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines = text.lines().filter_map(|line| {
        let mut fields = line.splitn(3, '\t');
        let (id, from) = (fields.next()?, fields.nth(1)?);
        // A name in Git has no spaces, so the first of these ends it.
        let named = ["'", "branch '", "tag '", "remote-tracking branch '"]
            .iter()
            .any(|kind| from.starts_with(kind));
        let url = if named {
            from.split_once("' of ")?.1
        } else {
            from
        };
        // Git leaves out the user here. Only `host:path` still shows that it did.
        let ssh = !url.contains("://") && network(&format!("git@{url}"));
        (is_commit_id(id) && (network(url) || ssh)).then(|| id.to_owned())
    });
    Ok(lines.collect())
}

/// `dir` is the `.git` folder in `fd`.
pub fn inspect(fd: &File, dir: &Path, end: Instant) -> Result<()> {
    let admin = child(fd, Path::new(".git"), OFlags::PATH | OFlags::DIRECTORY)?;
    check(file_id(&admin)? == file_id(&directory(dir)?)?, UNKNOWN)?;
    unused(dir)?;
    no_submodules(dir)?;
    let oid = head(dir, end)?;
    let mut own = vec![oid.clone()];
    match fs::read_dir(dir.join("worktrees")) {
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        entries => {
            for entry in entries? {
                let entry = entry?.path();
                let checkout = PathBuf::from(line(&entry.join("gitdir"))?);
                check(
                    checkout.is_absolute() && !checkout.try_exists()?,
                    "Another checkout needs {}.",
                )?;
                unused(&entry)?;
                no_submodules(&entry)?;
                no_own_refs(&entry, end)?;
                own.push(head(&entry, end)?);
            }
        }
    }

    let clone = cloned(fd)?;
    let remotes = remotes(dir, end)?;
    let mut saved = fetched(dir)?;
    saved.extend(clone.iter().map(|(commit, _)| commit.clone()));
    let mut tags = vec![];
    let refs = output(git(dir, end).args([
        "for-each-ref",
        "--format=%(objectname) %(objecttype) %(*objecttype) %(refname)",
    ]))?;
    for entry in refs.lines() {
        let fields: Vec<_> = entry.split(' ').collect();
        let [id, kind, target, name] = fields[..] else {
            return Err(Error::other(UNKNOWN));
        };
        check(
            is_commit_id(id) && (kind == "commit" || (kind == "tag" && target == "commit")),
            "{} has a Git ref that leads to no commit.",
        )?;
        // One remote can have the name of another at the start of its own.
        let mut from = remotes
            .iter()
            .filter(|(prefix, _)| name.starts_with(prefix));
        let list = if from.clone().next().is_some() && from.all(|(_, network)| *network) {
            &mut saved
        } else if name.starts_with("refs/tags/") {
            &mut tags
        } else {
            &mut own
        };
        list.push(id.to_owned());
    }

    let temp = private(&oid)?;
    copy(dir, temp.path(), "shallow")?;
    let unsaved = |ids: &[String], wanted: &dyn Fn(&[u8]) -> bool| {
        let mut list = String::new();
        for id in ids {
            list.push_str(&format!("{id}\n"));
        }
        for id in &saved {
            list.push_str(&format!("^{id}\n"));
        }
        let file = temp.path().join("commits");
        fs::write(&file, list)?;
        // Git may have dropped an old fetched commit. All others were read above.
        let mut cmd = git(temp.path(), end);
        cmd.env("GIT_OBJECT_DIRECTORY", dir.join("objects"))
            .args(["rev-list", "--timestamp", "--ignore-missing", "--stdin"])
            .stdin(File::open(file)?);
        Ok::<_, Error>(first(&mut cmd, b'\n', wanted)?.is_some())
    };
    check(!unsaved(&own, &|_| true)?, UNIQUE)?;
    // `git clone` also fetches tags that are on no branch. Their commits are older
    // than the clone.
    let new = |line: &[u8]| {
        let time = line.split(|b| *b == b' ').next().unwrap_or_default();
        let time: Option<u64> = std::str::from_utf8(time).ok().and_then(|t| t.parse().ok());
        !matches!((time, &clone), (Some(time), Some((_, made))) if time < *made)
    };
    check(!unsaved(&tags, &new)?, UNIQUE)?;
    no_own_files(fd, dir, dir, &oid, true, end)
}

#[test]
fn addresses() {
    for url in [
        "https://example.invalid/x.git",
        "http://user:word@example.invalid:80/x",
        "ssh://git@example.invalid/x",
        "git://example.invalid/x",
        "git@example.invalid:x/y.git",
    ] {
        assert!(network(url), "{url}");
    }
    for url in [
        "",
        "/home/a/x",
        "../x",
        "file:///home/a/x",
        "example.invalid:x",
        "./a@b:c",
        "a/b@c:d",
        "https:///x",
        "https://localhost:3000/x",
        "ssh://git@127.0.0.1/x",
        "http://[::1]/x",
        "git@localhost:x",
        "git@[::1]:x",
        "ext::sh -c x@y:z",
        "x::https://example.invalid/x",
    ] {
        assert!(!network(url), "{url}");
    }
}
