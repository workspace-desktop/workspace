//! A clone can go when its remotes have every commit in it. The commits that came
//! from a remote are the saved ones, and everything else has to lead to one of them.
use crate::{
    check, directory, file_id, read_small,
    sweep::child,
    worktree::{
        copy, first, git, head, is_commit_id, line, no_own_files, no_own_refs, no_submodules,
        output, private, refs, staged, unused, Problems, UNKNOWN,
    },
    Result,
};
use rustix::fs::{access, Access, OFlags};
use std::fs::{self, File};
use std::io::{Error, ErrorKind, Read};
use std::net::IpAddr;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};
use std::time::Instant;

const UNIQUE: &str = "{} has commits that no remote has.";
const LOCAL: &str = "{} was cloned from this computer, so its remote may not have everything.";
const NEEDED: &str = "Another checkout needs {}.";

/// Is this repository on another computer? A copy on this one can go next.
fn network(url: &str) -> bool {
    let at = if let Some((scheme, rest)) = url.split_once("://") {
        if !["https", "http", "ssh", "git"].contains(&scheme) {
            return false;
        }
        rest.split(['/', '?', '#']).next().unwrap_or_default()
    } else {
        // Git takes `host:path` for a path when a slash comes first, and `name::` for a
        // program. It leaves out the user when it writes down where a commit came from.
        match url.split_once(':') {
            Some((at, path)) if !at.contains(['/', '[']) && !path.starts_with(':') => at,
            _ => return false,
        }
    };
    let host = at.rsplit_once('@').map_or(at, |(_, host)| host);
    let host = host.to_ascii_lowercase();
    let name = match host.strip_prefix('[') {
        Some(ip) => ip.split([']', '%']).next(),
        None => host.split(':').next(),
    };
    let name = name.unwrap_or_default().trim_end_matches('.');
    if let Ok(ip) = name.parse::<IpAddr>() {
        let ip = ip.to_canonical();
        return !ip.is_loopback() && !ip.is_unspecified();
    }
    // Programs also read 127.1 and 0x7f000001 as addresses.
    let last = name.rsplit('.').next().unwrap_or_default();
    let uname = rustix::system::uname();
    let own = uname.nodename().to_string_lossy().to_ascii_lowercase();
    let own = in_this_house(own.trim_end_matches('.'));
    let short = own.split('.').next().unwrap_or(own);
    let name = in_this_house(name);
    // Some of them also decode %6c, and Git takes a port in the brackets.
    let plain = |c: char| c.is_ascii_alphanumeric() || ".-_".contains(c);
    !name.is_empty()
        && name.chars().all(plain)
        && last.starts_with(|c: char| !c.is_ascii_digit())
        && !["localhost", "ip6-localhost", "ip6-loopback", own, short].contains(&name)
        && !name.ends_with(".localhost")
}

/// The name of a computer without the endings that say that it is near.
fn in_this_house(name: &str) -> &str {
    let name = name.strip_suffix(".localdomain").unwrap_or(name);
    name.strip_suffix(".local").unwrap_or(name)
}

/// Each remote, and whether all its addresses are on the network.
fn remotes(dir: &Path, end: Instant) -> Result<Vec<(String, bool)>> {
    let config = output(git(dir, end).args(["config", "--list", "-z"]))?;
    let mut found = vec![];
    for entry in config.split_terminator('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        // These can send every address, or all the files, to another place.
        let instead = [".insteadof", ".pushinsteadof"];
        check(
            !(key.starts_with("url.") && instead.iter().any(|end| key.ends_with(end)))
                && key != "core.worktree",
            UNKNOWN,
        )?;
        // After a push, Git moves the refs of the remote as after a fetch.
        let name = key.strip_prefix("remote.");
        let url = name.and_then(|n| n.strip_suffix(".url").or(n.strip_suffix(".pushurl")));
        if let Some(name) = url {
            found.push((name.to_owned(), network(value)));
        }
    }
    Ok(found)
}

/// The commit and the time of `git clone`, from the first line of the history.
fn cloned(fd: &File) -> Result<Option<(String, u64)>> {
    let log = Path::new(".git/logs/HEAD");
    let file = match child(fd, log, OFlags::PATH) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    let mut bytes = vec![];
    crate::open_regular(&file)?
        .take(16384)
        .read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let Some((who, url)) = text
        .split_once('\n')
        .and_then(|(line, _)| line.split_once('\t'))
        .and_then(|(who, what)| Some((who, what.strip_prefix("clone: from ")?)))
    else {
        return Ok(None);
    };
    // The names of its remote can have been those of the other folder ever since.
    check(network(url), LOCAL)?;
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
        (is_commit_id(id) && network(url)).then(|| id.to_owned())
    });
    Ok(lines.collect())
}

/// Is the missing checkout with this `.git` file still there under another name? Marking
/// renames it like that, or a folder that it is in, or both. `entry` is its registration.
fn renamed(gitfile: &Path, entry: &Path, end: Instant) -> Result<bool> {
    let names: Vec<_> = gitfile.iter().skip(1).collect();
    let [folders @ .., last] = &names[..] else {
        return Err(Error::other(UNKNOWN));
    };
    let mut seen = 0;
    let mut open = vec![(PathBuf::from("/"), 0)];
    while let Some((path, depth)) = open.pop() {
        let Some(name) = folders.get(depth) else {
            if registered(&path.join(last), entry)? {
                return Ok(true);
            }
            continue;
        };
        let others = match fs::read_dir(&path) {
            Err(e) if absent(&e) => continue,
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                // Only the exact name can be there, unless the user can change this folder.
                not_ours(&path)?;
                open.push((path.join(name), depth + 1));
                continue;
            }
            others => others?,
        };
        for other in others {
            // Short names are in many others. The clone stays when this takes too long.
            seen += 1;
            check(seen < 200_000 && Instant::now() < end, UNKNOWN)?;
            let file = other?.file_name();
            let mut parts = file.as_bytes().windows(name.len());
            if parts.any(|part| part == name.as_bytes()) {
                open.push((path.join(file), depth + 1));
            }
        }
    }
    Ok(false)
}

fn absent(e: &Error) -> bool {
    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// Nobody can look into this folder. If it is one of the user, a checkout can be in there.
fn not_ours(folder: &Path) -> Result<()> {
    let user = rustix::process::getuid().as_raw();
    let owned = fs::metadata(folder).is_ok_and(|m| m.uid() == user);
    let open = access(folder, Access::WRITE_OK).is_ok();
    check(!owned && !open, UNKNOWN)
}

/// Is this the `.git` file of the checkout with the registration `entry`? Worktrees of other
/// repositories can have the same names.
fn registered(gitfile: &Path, entry: &Path) -> Result<bool> {
    let file = match fs::canonicalize(gitfile) {
        Err(e) if absent(&e) => return Ok(false),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            not_ours(gitfile.parent().unwrap_or(gitfile))?;
            return Ok(false);
        }
        file => file?,
    };
    // A clone has a folder there.
    if file.is_dir() {
        return Ok(false);
    }
    let link = line(&file)?;
    let admin = Path::new(link.strip_prefix("gitdir: ").unwrap_or(&link));
    match directory(admin) {
        Ok(dir) => Ok(file_id(&dir)? == file_id(&directory(entry)?)?),
        Err(_) => Ok(admin.file_name() == entry.file_name()),
    }
}

/// The word after `git fetch` or `git pull` that says from where, as the history of a ref
/// has it. None when there is none, and an error when an option is not known here: the word
/// after that can belong to it.
fn source<'a>(command: &str, words: &[&'a str]) -> Result<Option<&'a str>> {
    const ALONE: &str = "-4 -6 -P -a -f -k -n -p -q -r -t -u -v --all --append --atomic \
        --autostash --ff --ff-only --force --ipv4 --ipv6 --keep --no-auto-gc \
        --no-auto-maintenance --no-edit --no-ff --no-progress --no-rebase \
        --no-recurse-submodules --no-stat --no-tags --no-write-commit-graph \
        --no-write-fetch-head --progress --prune --prune-tags --quiet --rebase \
        --recurse-submodules --refetch --set-upstream --tags --unshallow --update-head-ok \
        --update-shallow --verbose";
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let jobs = ["--jobs", "-j"].contains(word);
        if *word == "--" {
            return Ok(words.next().copied());
        } else if jobs && command == "pull" {
            // The number is only in the same word there.
        } else if jobs || ["--deepen", "--depth"].contains(word) {
            words.next();
        } else if !word.starts_with('-') {
            return Ok(Some(word));
        } else {
            let number = word.strip_prefix("-j").unwrap_or_default();
            let known = ALONE.split_whitespace().any(|option| option == *word)
                || number.parse::<u32>().is_ok();
            check(
                known || word.starts_with("--") && word.contains('='),
                UNKNOWN,
            )?;
        }
    }
    Ok(None)
}

/// Did a remote have the commit `id`, to which its ref `name` points? Somebody can also set
/// such a ref by hand, or fetch it from a folder. The last line of its history says so. The
/// refs from `git clone` have none, and are together in one file.
fn received(dir: &Path, name: &str, id: &str, remotes: &[(String, bool)]) -> Result<bool> {
    let bytes = match read_small(&dir.join("logs").join(name), 1 << 20) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(!dir.join(name).try_exists()?),
        bytes => bytes?,
    };
    let text = String::from_utf8_lossy(&bytes);
    let last = text.lines().next_back().unwrap_or_default();
    let (who, what) = last.split_once('\t').unwrap_or_default();
    if who.split(' ').nth(1) != Some(id) {
        return Ok(false);
    }
    let all = remotes.iter().all(|(_, network)| *network);
    let action = what.split(": ").next().unwrap_or_default();
    let words: Vec<_> = action.split(' ').collect();
    Ok(match words[0] {
        "fetch" | "pull" if !words.contains(&"--multiple") => match source(words[0], &words[1..]) {
            Ok(Some(from)) => {
                let mut named = remotes.iter().filter(|(name, _)| name == from).peekable();
                match named.peek() {
                    Some(_) => named.all(|(_, network)| *network),
                    None => network(from),
                }
            }
            Ok(None) => all,
            Err(_) => false,
        },
        // These do not say which remote it was.
        "clone" | "fetch" | "pull" => all,
        _ => action == "update by push" && all,
    })
}

/// `dir` is the `.git` folder in `fd`.
pub fn inspect(fd: &File, dir: &Path, problems: &mut Problems) -> Result<()> {
    let end = problems.end;
    let admin = child(fd, Path::new(".git"), OFlags::PATH | OFlags::DIRECTORY)?;
    check(file_id(&admin)? == file_id(&directory(dir)?)?, UNKNOWN)?;
    unused(dir)?;
    problems.note(no_submodules(dir))?;
    // The files themselves can be in here.
    let annex = dir.join("annex").try_exists()?;
    problems.note(check(!annex, "{} has files of git-annex."))?;
    // Its refs and files would be in another folder.
    check(!dir.join("commondir").try_exists()?, UNKNOWN)?;
    let oid = head(dir, end)?;
    let commits = saved(fd, dir, &oid, problems);
    problems.note(commits)?;
    // A clone that nobody marked stays, so nobody asks about it here.
    no_own_files(fd, dir, dir, &oid, true, problems)
}

/// Fails when no remote may have a commit in this clone.
fn saved(fd: &File, dir: &Path, oid: &str, problems: &mut Problems) -> Result<()> {
    let end = problems.end;
    let temp = private(oid)?;
    let mut own = vec![oid.to_owned()];
    match fs::read_dir(dir.join("worktrees")) {
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        entries => {
            let mut commit = |entry: std::io::Result<fs::DirEntry>| {
                let entry = entry?.path();
                let checkout = PathBuf::from(line(&entry.join("gitdir"))?);
                check(
                    checkout.is_absolute()
                        && !checkout.try_exists()?
                        && !renamed(&checkout, &entry, end)?,
                    NEEDED,
                )?;
                unused(&entry)?;
                no_submodules(&entry)?;
                no_own_refs(&entry, end)?;
                let commit = head(&entry, end)?;
                // Somebody can have moved the checkout, and only this has what they staged.
                check(!staged(temp.path(), &entry, dir, &commit, end)?, NEEDED)?;
                own.push(commit);
                Ok(())
            };
            for entry in entries? {
                let checked = commit(entry);
                problems.note(checked)?;
            }
        }
    }

    let clone = cloned(fd);
    let remotes = remotes(dir, end)?;
    let mut saved = fetched(dir)?;
    if let Ok(Some((commit, _))) = &clone {
        saved.push(commit.clone());
    }
    let mut tags = vec![];
    let format = "--format=%(objectname) %(objecttype) %(*objecttype) %(refname) %(symref)";
    let refs = refs(dir, &[format], end)?;
    for entry in refs.lines() {
        let fields: Vec<_> = entry.split(' ').collect();
        let [id, kind, target, name, other] = fields[..] else {
            return Err(Error::other(UNKNOWN));
        };
        let commit =
            is_commit_id(id) && (kind == "commit" || (kind == "tag" && target == "commit"));
        problems.note(check(commit, "{} has a Git ref that leads to no commit."))?;
        // The ref has only the newest stash.
        problems.note(check(name != "refs/stash", "{} has a stash."))?;
        if !commit || name == "refs/stash" {
            continue;
        }
        // One remote can have the name of another at the start of its own.
        let mut from = remotes.iter().filter(|(remote, _)| {
            let rest = name.strip_prefix("refs/remotes/");
            let rest = rest.and_then(|rest| rest.strip_prefix(remote.as_str()));
            rest.is_some_and(|rest| rest.starts_with('/'))
        });
        let network = from.clone().next().is_some() && from.all(|(_, network)| *network);
        // One that only names another ref says nothing itself.
        let list = if network && other.is_empty() && received(dir, name, id, &remotes)? {
            &mut saved
        } else if name.starts_with("refs/tags/") && !dir.join(name).try_exists()? {
            // `git clone` puts all tags in one file. One that has its own came later.
            &mut tags
        } else {
            &mut own
        };
        list.push(id.to_owned());
    }

    let clone = clone?;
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
    check(!unsaved(&tags, &new)?, UNIQUE)
}

#[test]
fn addresses() {
    for url in [
        "https://example.invalid/x.git",
        "http://user:word@example.invalid:80/x",
        "ssh://git@example.invalid/x",
        "git://example.invalid/x",
        "git@example.invalid:x/y.git",
        "example.invalid:x",
        "https://git.localhost.invalid:80/x",
        "https://192.0.2.7/x",
        "ssh://git@[2001:db8::7]:22/x",
    ] {
        assert!(network(url), "{url}");
    }
    for url in [
        "",
        "/home/a/x",
        "../x",
        "file:///home/a/x",
        "a/b:c",
        "./a@b:c",
        "a/b@c:d",
        "https:///x",
        "https://localhost:3000/x",
        "ssh://git@127.0.0.1/x",
        "http://[::1]/x",
        "git@localhost:x",
        "localhost:x",
        "[::1]:x",
        "ext::sh",
        "http://0.0.0.0:3000/x",
        "https://localhost./x",
        "https://git.localhost/x",
        "https://git.localhost.:3000/x",
        "git@git.localhost:x",
        "git@[::1]:x",
        "ext::sh -c x@y:z",
        "x::https://example.invalid/x",
        "https://LocalHost/x",
        "http://localhost.localdomain/x",
        "http://git.localhost.localdomain:80/x",
        "git@Localhost:x",
        "https://user@/x",
        "https://:80/x",
        "https://?x@example.invalid",
        "https://127.1/x",
        "https://2130706433/x",
        "https://0x7f000001/x",
        "https://127.0.0.1./x",
        "http://[::ffff:127.0.0.1]:80/x",
        "http://[0:0:0:0:0:0:0:1]/x",
        "http://[::]/x",
        "http://[::1%lo]/x",
        "http://[::1%25lo]/x",
        "ssh://git@[localhost:22]/x",
        "http://%6c%6f%63%61%6c%68%6f%73%74/x",
        "http://ip6-localhost/x",
        "https://.local/x",
        "https://.localdomain:80/x",
    ] {
        assert!(!network(url), "{url}");
    }
    let uname = rustix::system::uname();
    let own = uname.nodename().to_str().unwrap();
    let near = format!("git@{}.local:x", in_this_house(own));
    assert!(!network(&format!("https://{own}/x")) && !network(&near));
    for (name, short) in [
        ("box.local", "box"),
        ("a.b.localdomain", "a.b"),
        ("box", "box"),
    ] {
        assert_eq!(in_this_house(name), short);
    }
}

#[test]
fn sources() {
    for (words, from) in [
        ("", None),
        ("-q --prune", None),
        ("origin main", Some("origin")),
        ("--depth 5 origin", Some("origin")),
        ("--depth=5 --filter=blob:none -j 8 origin", Some("origin")),
        ("-q 123 topic:refs/remotes/origin/topic", Some("123")),
        ("-- backup x:y", Some("backup")),
        ("--no-write-fetch-head -j4 origin", Some("origin")),
    ] {
        let words: Vec<_> = words.split_whitespace().collect();
        assert_eq!(source("fetch", &words).unwrap(), from, "{words:?}");
    }
    // The number after `-j` is optional there, so it is in the same word.
    for (words, from) in [
        (["-j", "origin"], "origin"),
        (["--jobs", "8"], "8"),
        (["-j8", "origin"], "origin"),
    ] {
        assert_eq!(source("pull", &words).unwrap(), Some(from), "{words:?}");
    }
    for option in [
        "--filter",
        "-m",
        "-o",
        "--upload-pack",
        "--shallow-since",
        "-qo",
    ] {
        assert!(
            source("fetch", &[option, "blob:none", "backup"]).is_err(),
            "{option}"
        );
    }
}
