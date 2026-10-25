// Restore points: the four files that are the arrangement, saved and put back.
// Shared by the Profiles page and the trial-apply countdown (lib/trial.js).
// Mirrors session/lib/snapshot.sh; the session keeps the same points.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { readFile } from './widgets.js';


export const CONFIG_DIR = GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell']);
/**
 * Where each snapshotted file actually LIVES.
 *
 * $THESHELL_CONFIG and $THESHELL_THEME redirect the config and the theme, and every
 * other component honours them. Reading and writing the XDG paths regardless would
 * snapshot a file the session is not using and "restore" without touching the broken
 * one, reporting success either way. Mirrors snap_target in session/lib/snapshot.sh.
 */
const SNAP_ENV = {
    'config.json': 'THESHELL_CONFIG',
    'theme.css': 'THESHELL_THEME',
    'displays.json': 'THESHELL_DISPLAYS',
    'workspaces.json': 'THESHELL_WORKSPACES',
};
export const snapTarget = (f) => {
    const env = SNAP_ENV[f];
    const override = env ? GLib.getenv(env) : null;
    return override || GLib.build_filenamev([CONFIG_DIR, f]);
};
export const SNAP_ROOT = GLib.build_filenamev([
    GLib.get_user_state_dir(), 'workspace', 'snapshots',
]);
/** The four files that ARE the arrangement, the same set session/lib/snapshot.sh keeps. */
export const SNAP_FILES = ['config.json', 'displays.json', 'theme.css', 'workspaces.json'];

/** Restore points on disk, newest first. */
export function listSnapshots() {
    const out = [];
    try {
        // Symlinks are not followed: a link dropped into the snapshot directory must
        // not make some other directory look like a restore point, and the pruning
        // that removes old points must never reach through one.
        const e = Gio.File.new_for_path(SNAP_ROOT).enumerate_children(
            'standard::name,standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        try {
            let info;
            while ((info = e.next_file(null)) !== null) {
                if (info.get_file_type() !== Gio.FileType.DIRECTORY) continue;
                const name = info.get_name();
                const dir = GLib.build_filenamev([SNAP_ROOT, name]);
                const reason = (readFile(GLib.build_filenamev([dir, '.reason'])) || '').trim();
                out.push({ name, dir, reason });
            }
        } finally {
            e.close(null);
        }
    } catch (err) {
        // No snapshots directory yet: the first is taken once a session has stayed up.
    }
    return out.sort((a, b) => b.name.localeCompare(a.name));
}

/**
 * How a snapshot's name reads to a person. The directory is `YYYYMMDD-HHMMSS-reason`,
 * in UTC, because that sorts, but nobody thinks in UTC stamps.
 */
export function snapshotLabel(snap) {
    const m = /^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})/.exec(snap.name);
    let when = snap.name;
    if (m) {
        const utc = GLib.DateTime.new_utc(
            Number(m[1]), Number(m[2]), Number(m[3]),
            Number(m[4]), Number(m[5]), Number(m[6]));
        const local = utc && utc.to_local();
        if (local) when = local.format('%e %b, %H:%M').trim();
    }
    const why = {
        good: 'after a session that stayed up',
        manual: 'saved by hand',
        'pre-restore': 'replaced by a restore',
        'pre-profile': 'before a pre-made workspace',
        'pre-theme': 'before a theme',
        'pre-plan9': 'before the Plan 9 look',
    }[snap.reason] || snap.reason || '';
    return why ? `${when}, ${why}` : when;
}

// The rename applySnapshot uses. Tests pass their own to make one replacement fail,
// which is the only way to reach the rollback once every name was checked free.
const renameFile = (from, to) => GLib.rename(from, to) === 0;

// A symlinked dotfile (stow, chezmoi), $THESHELL_CONFIG or $THESHELL_THEME can put
// the file outside ~/.config/theshell, so the message names no folder.
const checkPermissions = (files) => (files.length > 1
    ? 'Check the permissions of those files and of the folders that hold them.'
    : 'Check the permissions of that file and of the folder that holds it.');

// The files a point lists as absent, which a restore removes. A point without the
// list has none. A list that exists but cannot be read gives no answer (null):
// restoring the other files without it would leave newer files beside them.
const readAbsent = (dir) => {
    const path = GLib.build_filenamev([dir, '.absent']);
    if (!GLib.file_test(path, GLib.FileTest.EXISTS) && !GLib.file_test(path, GLib.FileTest.IS_SYMLINK)) return [];
    const text = readFile(path);
    return text === null ? null : text.split('\n').map((l) => l.trim()).filter(Boolean);
};

/**
 * Put a restore point back. `only` limits it to those files (a theme trial touched
 * theme.css alone, and a revert must not clobber what the bar or the compositor
 * wrote to config.json meanwhile); null restores every file the point holds.
 *
 * All or nothing: a half-restored arrangement (the old bars with the new displays)
 * is a state nobody chose. Every new file is written beside its target first, and
 * only once all of them are written do they replace the live files. When a
 * replacement fails, the files already replaced go back to what they were. Returns
 * an error string naming the files that failed, or null.
 */
export function applySnapshot(snap, only = null, { rename = renameFile } = {}) {
    const absent = readAbsent(snap.dir);
    if (absent === null) {
        const list = GLib.build_filenamev([snap.dir, '.absent']);
        return `Could not read ${list}, the list of files this restore point removes, so no file was changed. `
            + checkPermissions([list]);
    }
    const wanted = SNAP_FILES.filter((f) => !Array.isArray(only) || only.includes(f));

    // Every name this restore writes or moves to must be free first: a rename
    // replaces whatever it finds, and a file left there by an earlier restore that
    // was interrupted may be the only copy of what it held. This runs before the
    // restore point below, so that retrying does not add points, and the pruning
    // they trigger does not remove the one taken before the interrupted restore.
    const taken = (path) => GLib.file_test(path, GLib.FileTest.EXISTS)
        || GLib.file_test(path, GLib.FileTest.IS_SYMLINK);
    const leftTmp = [];
    const leftOld = [];
    for (const f of wanted) {
        if (absent.includes(f)) {
            const dest = snapTarget(f);
            if (taken(`${dest}.restore-old`)) leftOld.push(dest);
        } else if (GLib.file_test(GLib.build_filenamev([snap.dir, f]), GLib.FileTest.EXISTS)) {
            const tmp = `${resolveLink(snapTarget(f))}.restore-tmp`;
            if (taken(tmp)) leftTmp.push(tmp);
        }
    }
    if (leftTmp.length || leftOld.length) {
        // A .restore-old file is the live file as it was, moved aside to be removed.
        // When the live file is missing it is the only copy, so it must not be
        // thrown away.
        const lines = ['An earlier restore was interrupted, so no file was changed.'];
        if (leftTmp.length) {
            lines.push(`${leftTmp.join(', ')} ${leftTmp.length > 1 ? 'hold' : 'holds'} `
                + 'unfinished new content and can be deleted.');
        }
        for (const dest of leftOld) {
            lines.push(`${dest}.restore-old holds ${dest} as it was before that restore. `
                + 'Delete it to continue. If you need that file and '
                + `${dest} is missing, rename ${dest}.restore-old back to ${dest} instead.`);
        }
        lines.push('Then try again. The restore point marked "replaced by a restore" from when '
            + 'the interrupted restore started holds the arrangement from before it.');
        return lines.join(' ');
    }

    // Keep what is about to be replaced. Restoring the wrong point should not be the
    // step there is no way back from. The shell script does the same before it writes.
    // The point being restored is protected from the pruning that this new point
    // triggers: at the limit it would be the oldest, and gone before it was read.
    // With nothing saved there is no way back from this restore, so it does not run.
    // Taken without pruning: a restore that changes nothing drops this point again,
    // and must not cost an older one. Pruning waits for an outcome that keeps it.
    const kept = takeSnapshot('pre-restore', { protect: snap.dir, allowEmpty: true, prune: false });
    const keepPoint = () => pruneSnapshots([kept, snap.dir]);
    if (!kept) return 'The current arrangement could not be saved first, so nothing was restored.';

    // Step 1: write every new file next to its target. Nothing live changes yet.
    const steps = [];
    const failed = [];
    for (const f of wanted) {
        if (absent.includes(f)) {
            // Absent when the point was taken: remove what was created since.
            const dest = snapTarget(f);
            steps.push({ f, remove: true, dest, aside: `${dest}.restore-old` });
            continue;
        }
        const src = GLib.build_filenamev([snap.dir, f]);
        if (!GLib.file_test(src, GLib.FileTest.EXISTS)) continue;
        const body = readFile(src);
        if (body === null) {
            failed.push(f);
            continue;
        }
        try {
            // Write through a symlinked dotfile (stow, chezmoi) rather than replacing
            // the link, the way the shell's `cp -p` does.
            const dest = resolveLink(snapTarget(f));
            GLib.mkdir_with_parents(GLib.path_get_dirname(dest), 0o755);
            const tmp = `${dest}.restore-tmp`;
            if (GLib.file_set_contents(tmp, body)) steps.push({ f, dest, tmp });
            else failed.push(f);
        } catch (err) {
            logError(err, `the-settings: could not write ${f} for the restore`);
            failed.push(f);
        }
    }
    const dropTemps = () => {
        for (const s of steps) if (s.tmp) GLib.unlink(s.tmp);
    };
    // Nothing live changed on these two paths, so the point just taken only
    // duplicates the current files. Dropping it keeps repeated attempts from
    // pruning older points (trialApply does the same with an unused point).
    if (failed.length) {
        dropTemps();
        removeSnapshotDir(kept);
        return `Could not restore ${failed.join(', ')}, so no file was changed. ${checkPermissions(failed)}`;
    }
    if (!steps.length) {
        removeSnapshotDir(kept);
        return 'This restore point holds none of the files to restore, so nothing was changed.';
    }

    // Step 2: replace the live files. A file to remove is moved aside rather than
    // deleted, so that a later failure can move it back exactly as it was.
    const done = [];
    for (const s of steps) {
        let ok = true;
        if (s.remove) {
            if (GLib.file_test(s.dest, GLib.FileTest.EXISTS)) {
                ok = rename(s.dest, s.aside);
                s.moved = ok;
            }
        } else {
            ok = rename(s.tmp, s.dest);
        }
        if (!ok) {
            failed.push(s.f);
            break;
        }
        done.push(s);
    }
    if (!failed.length) {
        // The restore itself succeeded, so a file moved aside that cannot be deleted
        // is not a failed restore: callers would skip their follow-up work and tell
        // the user it failed. It would stop the next restore, though, so say which.
        for (const s of done) {
            if (s.moved && GLib.unlink(s.aside) !== 0) {
                console.warn(`the-settings: restored, but could not delete ${s.aside}; delete it before the next restore`);
            }
        }
        // Removing only files that were already gone changed nothing, so the point
        // just taken duplicates the current files and must not cost an older one.
        if (done.every((s) => s.remove && !s.moved)) removeSnapshotDir(kept);
        else keepPoint();
        return null;
    }

    // A replacement failed: put back what was already replaced, newest first.
    dropTemps();
    // The point saved just now lists what did not exist before the restore. When
    // that list cannot be read, those files are not in the point either, so below
    // they count as not put back and the point is kept.
    const keptAbsent = readAbsent(kept) || [];
    const notBack = [];
    for (const s of done.reverse()) {
        if (s.remove) {
            if (s.moved && !rename(s.aside, s.dest)) notBack.push(s.f);
            continue;
        }
        // The point saved just now holds the file as it was, or lists it as absent.
        try {
            if (keptAbsent.includes(s.f)) {
                if (GLib.unlink(s.dest) !== 0) notBack.push(s.f);
                continue;
            }
            const old = readFile(GLib.build_filenamev([kept, s.f]));
            if (old === null || !GLib.file_set_contents(s.tmp, old) || !rename(s.tmp, s.dest)) {
                GLib.unlink(s.tmp);
                notBack.push(s.f);
            }
        } catch (err) {
            logError(err, `the-settings: could not put back ${s.f}`);
            notBack.push(s.f);
        }
    }
    if (notBack.length) {
        keepPoint();
        return `Could not restore ${failed.join(', ')}, and putting back ${notBack.join(', ')} failed too. `
            + 'The arrangement from before the restore is the newest restore point.';
    }
    // Everything went back, so no live file changed and the point is not needed.
    removeSnapshotDir(kept);
    return `Could not restore ${failed.join(', ')}, so no file was changed. ${checkPermissions(failed)}`;
}

/**
 * Take a restore point now. Mirrors session/lib/snapshot.sh. `protect` is a point
 * the pruning must leave alone (the one a restore is about to put back).
 * `allowEmpty` keeps a point even when none of the four files exists: a trial on a
 * fresh setup needs one, so that reverting takes the created files away again.
 */
export function takeSnapshot(reason, { protect = null, allowEmpty = false, prune = true } = {}) {
    const now = GLib.DateTime.new_now_utc();
    const stamp = `${now.format('%Y%m%d-%H%M%S')}-${reason}`;
    let copied = 0;
    try {
        // The name has one-second precision: a second point with the same reason in
        // the same second gets its own directory rather than mixing into the first.
        // 0700, like the rest of the state directory (it holds the private session log).
        // mkdir_with_parents keeps the mode of a directory that already exists, so an
        // older install's 0755 is set to 0700 here, before anything is written into it.
        // A failed chmod alone does not stop the point: what matters is that the
        // snapshots end up closed to other users. Only when it is not does the point
        // go untaken, with a warning, so missing restore points have a reason in the log.
        if (GLib.mkdir_with_parents(SNAP_ROOT, 0o700) !== 0) return null;
        const stateDir = GLib.path_get_dirname(SNAP_ROOT);
        GLib.chmod(stateDir, 0o700);
        GLib.chmod(SNAP_ROOT, 0o700);
        const isClosed = (path) => (Gio.File.new_for_path(path)
            .query_info('unix::mode', Gio.FileQueryInfoFlags.NONE, null)
            .get_attribute_uint32('unix::mode') & 0o077) === 0;
        // The state directory has to be closed, or another user could swap the
        // snapshots directory for a symlink. A symlinked snapshots directory is
        // reached through its target, so then the target has to be closed as well.
        const snapIsLink = GLib.file_test(SNAP_ROOT, GLib.FileTest.IS_SYMLINK);
        if (!isClosed(stateDir) || (snapIsLink && !isClosed(SNAP_ROOT))) {
            console.warn(`the-settings: ${SNAP_ROOT} is open to other users and cannot be made private; no restore point taken`);
            return null;
        }
        let dir = null;
        for (let n = 0; n < 100 && dir === null; n += 1) {
            const candidate = GLib.build_filenamev([SNAP_ROOT, n === 0 ? stamp : `${stamp}-${n + 1}`]);
            if (GLib.file_test(candidate, GLib.FileTest.EXISTS)) continue;
            if (GLib.mkdir(candidate, 0o755) === 0) dir = candidate;
        }
        if (dir === null) return null;
        const absent = [];
        for (const f of SNAP_FILES) {
            const path = snapTarget(f);
            // Absent means the file is not there. A file that is there but cannot
            // be read is not "absent": a restore would delete it, so no point is
            // taken at all.
            if (!GLib.file_test(path, GLib.FileTest.EXISTS)) {
                absent.push(f);
                continue;
            }
            const body = readFile(path);
            if (body === null) {
                removeSnapshotDir(dir);
                return null;
            }
            if (GLib.file_set_contents(GLib.build_filenamev([dir, f]), body)) copied += 1;
        }
        // A file that did not exist is part of the arrangement too: a stock theme is
        // no theme.css, and a restore must take a created one away again.
        let absentWritten = true;
        if (absent.length) {
            absentWritten = GLib.file_set_contents(GLib.build_filenamev([dir, '.absent']), `${absent.join('\n')}\n`);
        }
        // A restore point holding nothing is not a restore point; it is something that
        // would wipe the config it claims to protect. Its directory goes too, or the
        // `.absent` list alone would make it one. A point that could not record what
        // was absent is no way back either.
        if (!absentWritten || (!copied && !allowEmpty)) {
            removeSnapshotDir(dir);
            return null;
        }
        if (copied < SNAP_FILES.length - absent.length) {
            // A file that could not be copied would come back wrong on restore.
            removeSnapshotDir(dir);
            return null;
        }
        if (prune) pruneSnapshots([dir, protect].filter(Boolean));
        GLib.file_set_contents(GLib.build_filenamev([dir, '.reason']), `${reason}\n`);
        return dir;
    } catch (err) {
        logError(err, 'the-settings: could not save a restore point');
        return null;
    }
}

/** Whether any arrangement file exists: then a restore point can be taken, and a
 * failure to take one is an error rather than "nothing to keep". */
export function snapshotPossible() {
    return SNAP_FILES.some((f) => GLib.file_test(snapTarget(f), GLib.FileTest.EXISTS));
}

/** Follow a symlink at `path` (one level, relative links resolved) so a restore
 * writes through it; a plain file or a missing one is returned as is. */
export function resolveLink(path) {
    try {
        if (!GLib.file_test(path, GLib.FileTest.IS_SYMLINK)) return path;
        const target = GLib.file_read_link(path);
        return GLib.path_is_absolute(target) ? target : GLib.build_filenamev([GLib.path_get_dirname(path), target]);
    } catch (e) {
        return path;
    }
}

/** Remove a restore point directory and its files. Only a real directory right
 * under the snapshot root qualifies; a symlink there is left as it is. */
export function removeSnapshotDir(dir) {
    try {
        if (GLib.path_get_dirname(dir) !== SNAP_ROOT) return;
        if (GLib.file_test(dir, GLib.FileTest.IS_SYMLINK) || !GLib.file_test(dir, GLib.FileTest.IS_DIR)) return;
        const d = Gio.File.new_for_path(dir);
        const e = d.enumerate_children('standard::name,standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        try {
            let info;
            while ((info = e.next_file(null)) !== null) {
                // A point holds plain files only; unlink removes a stray link itself,
                // never what it points at, and a directory inside is not ours.
                if (info.get_file_type() === Gio.FileType.DIRECTORY) continue;
                GLib.unlink(GLib.build_filenamev([dir, info.get_name()]));
            }
        } finally {
            e.close(null);
        }
        GLib.rmdir(dir);
    } catch (e) {
        // Best effort: an undeletable directory is the file system's problem, not a crash.
    }
}

/** Keep the newest KEEP restore points, as session/lib/snapshot.sh does; the
 * `protect` directories are never removed (the point just taken, and the one a
 * restore is about to put back). */
export const KEEP_SNAPSHOTS = 10;
export function pruneSnapshots(protect = []) {
    const keep = new Set(Array.isArray(protect) ? protect : [protect]);
    const all = listSnapshots().sort((a, b) => (a.name < b.name ? 1 : a.name > b.name ? -1 : 0));
    for (const snap of all.slice(KEEP_SNAPSHOTS)) {
        if (keep.has(snap.dir)) continue;
        removeSnapshotDir(snap.dir);
    }
}
