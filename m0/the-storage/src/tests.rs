use crate::{mounts, scan};
use rustix::fs::{statx, AtFlags, StatxFlags, CWD};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

/// Where a walk of `disk` counts what is at `path`.
fn canonical(disk: &mounts::Mount, list: &[mounts::Mount], path: &Path) -> Option<PathBuf> {
    mounts::counted(list, &disk.roots(list), &disk.inner(list, path)?)
}

#[test]
fn mount_roots_and_aliases() {
    let list = mounts::parse(
        r#"1 0 0:1 /@ / rw - btrfs /dev/disk rw
2 1 0:2 /@home /home rw - btrfs /dev/disk rw
3 1 8:1 / /mnt/scratch rw - xfs /dev/sdb rw
4 2 8:1 /worktrees /home/me/.t3/worktrees rw - xfs /dev/sdb rw
5 1 8:1 /tmp /tmp rw - xfs /dev/sdb rw
6 1 0:3 / /mnt/remote\040files rw - nfs4 example:/nas rw
7 1 0:4 / /proc rw - proc proc rw
8 1 0:5 / /mnt/auto rw - autofs systemd rw
broken input"#,
    );
    let disks = mounts::disks(&list);
    assert_eq!(disks.len(), 3);
    assert_eq!(disks[0].roots(&list).len(), 2);
    let scratch = disks.iter().find(|m| m.id == 3).unwrap();
    assert_eq!(scratch.roots(&list).len(), 1);
    assert_eq!(
        canonical(scratch, &list, Path::new("/home/me/.t3/worktrees/test")).unwrap(),
        Path::new("/mnt/scratch/worktrees/test")
    );
    assert_eq!(
        canonical(scratch, &list, Path::new("/tmp")).unwrap(),
        Path::new("/mnt/scratch/tmp")
    );
    assert!(canonical(disks[0], &list, Path::new("/tmp")).is_none());
    assert!(disks
        .iter()
        .any(|m| m.remote && m.path == Path::new("/mnt/remote files")));
    assert!(canonical(disks[0], &list, Path::new("/mnt/auto")).is_none());
}

#[test]
fn a_folder_mounted_where_it_already_is_gets_its_own_walk() {
    let list = mounts::parse(
        r#"1 0 0:1 /@ / rw - btrfs /dev/disk rw
2 1 0:2 /@/home /home rw - btrfs /dev/disk rw
3 1 8:1 / /mnt/data rw - xfs /dev/sdb rw
4 3 8:1 /in /mnt/data/in rw - xfs /dev/sdb rw
5 1 8:1 /in/deep /srv rw - xfs /dev/sdb rw
"#,
    );
    let disks = mounts::disks(&list);
    let paths = |i: usize| {
        let mut p: Vec<_> = disks[i]
            .roots(&list)
            .iter()
            .map(|m| m.path.clone())
            .collect();
        p.sort();
        p
    };
    assert_eq!(paths(0), [Path::new("/"), Path::new("/home")]);
    assert_eq!(
        canonical(disks[0], &list, Path::new("/home/me/x")).unwrap(),
        Path::new("/home/me/x")
    );
    // /srv is a second way to a folder that a walk already reaches.
    assert_eq!(
        paths(1),
        [Path::new("/mnt/data"), Path::new("/mnt/data/in")]
    );
    assert_eq!(
        canonical(disks[1], &list, Path::new("/srv/x")).unwrap(),
        Path::new("/mnt/data/in/deep/x")
    );
}

#[test]
fn a_folder_below_another_disk_is_walked_where_it_still_shows() {
    let list = mounts::parse(
        r#"1 0 8:1 / / rw - ext4 /dev/sda rw
2 1 8:2 / /mnt/data rw - xfs /dev/sdb rw
3 1 8:2 /in /srv rw - xfs /dev/sdb rw
4 2 8:3 / /mnt/data/in/deep rw - xfs /dev/sdc rw
"#,
    );
    let disks = mounts::disks(&list);
    let paths =
        |i: usize| -> Vec<_> { disks[i].roots(&list).into_iter().map(|r| r.path).collect() };
    assert_eq!(paths(0), [Path::new("/")]);
    assert_eq!(paths(1), [Path::new("/mnt/data"), Path::new("/srv/deep")]);
    assert_eq!(paths(2), [Path::new("/mnt/data/in/deep")]);
    for (path, counted) in [("/srv/deep/x", "/srv/deep/x"), ("/srv/x", "/mnt/data/in/x")] {
        assert_eq!(
            canonical(disks[1], &list, Path::new(path)).unwrap(),
            Path::new(counted)
        );
    }
}

fn fixture(home: &Path) -> Vec<mounts::Mount> {
    let id = statx(CWD, home, AtFlags::empty(), StatxFlags::MNT_ID)
        .unwrap()
        .stx_mnt_id;
    mounts::parse(&format!(
        "{id} 0 8:1 / {} rw - xfs /dev/test rw",
        home.display()
    ))
}

#[test]
fn links_missing_folders_and_odd_names() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let dir = home.join("Downloads");
    fs::create_dir(&dir).unwrap();
    let file = dir.join("-<b>\n\u{202e}$(echo bad)");
    const SIZE: usize = 64 * 1024;
    fs::write(&file, [3; SIZE]).unwrap();
    fs::hard_link(&file, dir.join("alias")).unwrap();
    symlink("..", dir.join("loop")).unwrap();
    symlink("Downloads", home.join("Pictures")).unwrap();
    let private = home.join("Documents");
    fs::create_dir(&private).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o000)).unwrap();
    let vanished = home.join("Videos");
    fs::create_dir(&vanished).unwrap();
    fs::rename(&vanished, home.join("gone")).unwrap();
    let mounts = fixture(home);
    let report =
        serde_json::to_value(scan::measure_disk(&mounts[0], &mounts, home).unwrap()).unwrap();
    // Two names, counted once. The exact number depends on the file system.
    let bytes = report["categories"]["downloads"]["bytes"].as_u64().unwrap();
    assert!((SIZE as u64..2 * SIZE as u64).contains(&bytes), "{bytes}");
    assert!(report["categories"]["pictures"].is_null());
    assert!(report["categories"]["videos"].is_null());
    if fs::read_dir(&private).is_err() {
        assert_eq!(report["denied"], true);
        assert_eq!(
            report["categories"]["documents"]["denied"][0],
            private.to_str().unwrap()
        );
    }
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn worktrees_and_build_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let repo = home.join("Projects/One/One");
    let metadata = repo.join(".git/worktrees/test");
    let checkout = home.join(".t3/worktrees/One/test");
    fs::create_dir_all(&metadata).unwrap();
    fs::create_dir_all(&checkout).unwrap();
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(metadata.join("HEAD"), "ref: refs/heads/topic\n").unwrap();
    fs::write(
        checkout.join(".git"),
        format!("gitdir: {}\n", metadata.display()),
    )
    .unwrap();
    for build in ["target", "node_modules", ".venv"] {
        fs::create_dir(checkout.join(build)).unwrap();
        fs::write(checkout.join(build).join("artifact"), [42; 8192]).unwrap();
    }
    fs::write(checkout.join("target/.rustc_info.json"), b"{}").unwrap();
    let mounts = fixture(home);
    let report =
        serde_json::to_value(scan::measure_disk(&mounts[0], &mounts, home).unwrap()).unwrap();
    let items = report["categories"]["code"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let tree = items.iter().find(|i| i["branch"] == "topic").unwrap();
    assert_eq!(tree["project"], "One");
    assert!(tree["build"].as_u64().unwrap() >= 3 * 8192);
    assert!(items.iter().any(|i| i["branch"] == "main"));
}

#[test]
fn no_descent_into_another_mount() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let remote = home.join("Downloads/nas");
    fs::create_dir_all(&remote).unwrap();
    fs::write(remote.join("skip"), [42; 8192]).unwrap();
    let mut list = fixture(home);
    list.extend(mounts::parse(&format!(
        "2 1 0:3 / {} rw - nfs server:/dir rw",
        remote.display()
    )));
    let report = serde_json::to_value(scan::measure_disk(&list[0], &list, home).unwrap()).unwrap();
    assert!(report["categories"]["downloads"].is_null());
}

fn measure(home: &Path) -> serde_json::Value {
    let list = fixture(home);
    serde_json::to_value(scan::measure_disk(&list[0], &list, home).unwrap()).unwrap()
}

#[test]
fn steam_parent_includes_games_in_details_only() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let steam = home.join(".local/share/Steam/steamapps");
    fs::create_dir_all(steam.join("common/game")).unwrap();
    fs::write(steam.join("common/game/data"), [27; 32768]).unwrap();
    fs::write(steam.join("manifest"), [18; 8192]).unwrap();
    let report = measure(home);
    let apps = &report["categories"]["apps"];
    let rows = apps["items"].as_array().unwrap();
    let folder = &rows[0];
    assert!(folder["path"].as_str().unwrap().ends_with("/steamapps"));
    assert_eq!(folder["partial"], true);
    assert_eq!(folder["unreadable"], false);
    assert!(folder["included"].as_u64().unwrap() >= 32768);
    assert_eq!(
        folder["bytes"].as_u64().unwrap() + folder["included"].as_u64().unwrap(),
        apps["bytes"].as_u64().unwrap()
    );
    assert_eq!(rows.len(), 2);
}

#[test]
fn only_tagged_targets_are_build_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let dir = home.join("Projects/demo/repo/target");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("notes"), [1; 8192]).unwrap();
    assert_eq!(measure(home)["categories"]["code"]["build"], 0);
    symlink("notes", dir.join(".rustc_info.json")).unwrap();
    assert_eq!(measure(home)["categories"]["code"]["build"], 0);
    fs::write(dir.join("CACHEDIR.TAG"), b"").unwrap();
    assert!(
        measure(home)["categories"]["code"]["build"]
            .as_u64()
            .unwrap()
            >= 8192
    );
}

#[test]
fn nested_claude_worktrees_keep_their_project() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let repo = home.join("Projects/One/checkout");
    let metadata = repo.join(".git/worktrees/test");
    let nested = repo.join(".claude/worktrees/test");
    fs::create_dir_all(&metadata).unwrap();
    fs::create_dir_all(&nested).unwrap();
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(metadata.join("HEAD"), "ref: refs/heads/claude-test\n").unwrap();
    fs::write(
        nested.join(".git"),
        format!("gitdir: {}\n", metadata.display()),
    )
    .unwrap();
    fs::write(nested.join("file"), [4; 8192]).unwrap();
    let report = measure(home);
    let code = &report["categories"]["code"];
    let items = code["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let tree = items.iter().find(|i| i["branch"] == "claude-test").unwrap();
    assert_eq!(tree["project"], "One");
    assert_eq!(
        items.iter().find(|i| i["branch"] == "main").unwrap()["included"],
        tree["bytes"]
    );
    assert!(
        items
            .iter()
            .map(|i| i["bytes"].as_u64().unwrap())
            .sum::<u64>()
            <= code["bytes"].as_u64().unwrap()
    );
}

#[test]
fn symlinked_home_and_roots_but_no_links_within_them() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("user");
    let photos = root.join("photos");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&photos).unwrap();
    symlink(&home, root.join("alias")).unwrap();
    symlink("../photos", home.join("Pictures")).unwrap();
    fs::write(photos.join("photo"), [4; 8192]).unwrap();
    symlink(&home, photos.join("loop")).unwrap();
    fs::write(home.join("notes"), [3; 32768]).unwrap();
    let list = fixture(root);
    let report =
        serde_json::to_value(scan::measure_disk(&list[0], &list, &root.join("alias")).unwrap())
            .unwrap();
    let size = report["categories"]["pictures"]["bytes"].as_u64().unwrap();
    assert!((8192..32768).contains(&size));
}

#[test]
fn unreadable_child_marks_whole_folder_partial() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let private = home.join("Downloads/parent/denied");
    fs::create_dir_all(&private).unwrap();
    fs::write(home.join("Downloads/parent/public"), [2; 8192]).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&private).is_err() {
        let report = measure(home);
        let folder = &report["categories"]["downloads"]["items"][0];
        assert_eq!(folder["partial"], true);
        assert_eq!(folder["unreadable"], true);
    }
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
}
