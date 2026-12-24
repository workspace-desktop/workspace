// Headless check that a restore point goes back all or nothing (lib/snapshots.js):
// when one file cannot be written, or one replacement fails halfway, every live
// file stays as it was and the error names the file that failed. A file that an
// earlier restore left beside the live ones is never overwritten, and the error
// says what each one holds. When putting a file back fails as well, the error names
// it and the restore point taken first still holds the old content. A symlinked
// dotfile stays a symlink, and its target gets the restored content.
//
//   dbus-run-session -- gjs -m desktop/workspace-settings/tests/snapshot-restore.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const dir = GLib.dir_make_tmp('workspace-snapshot-restore-XXXXXX');
// GLib caches the XDG paths on first use, so these go in before the import.
GLib.setenv('XDG_CONFIG_HOME', `${dir}/config`, true);
GLib.setenv('XDG_STATE_HOME', `${dir}/state`, true);
for (const v of ['WORKSPACE_CONFIG', 'WORKSPACE_THEME', 'WORKSPACE_DISPLAYS', 'WORKSPACE_WORKSPACES']) GLib.unsetenv(v);
const { KEEP_SNAPSHOTS, applySnapshot, listSnapshots, snapTarget, takeSnapshot } = await import('../lib/snapshots.js');

const live = `${dir}/config/workspace`;
GLib.mkdir_with_parents(live, 0o755);
const read = (f) => {
    try {
        const [, bytes] = GLib.file_get_contents(`${live}/${f}`);
        return new TextDecoder().decode(bytes);
    } catch (e) {
        return null;
    }
};
const write = (f, body) => GLib.file_set_contents(`${live}/${f}`, body);
// Something a rename or a write cannot replace, even for root: a directory
// that is not empty.
const block = (path) => {
    GLib.mkdir_with_parents(path, 0o755);
    GLib.file_set_contents(`${path}/x`, 'x');
};
const unblock = (path) => {
    GLib.unlink(`${path}/x`);
    GLib.rmdir(path);
};
const changed = () => {
    write('config.json', 'config 2');
    write('theme.css', 'theme 2');
    write('workspaces.json', 'workspaces 2');
    write('displays.json', 'displays 2');
};
const unchanged = () => read('config.json') === 'config 2' && read('theme.css') === 'theme 2'
    && read('workspaces.json') === 'workspaces 2' && read('displays.json') === 'displays 2';

check('the live files are where the restore writes', snapTarget('theme.css') === `${live}/theme.css`);

// The point: three files, and displays.json absent.
write('config.json', 'config 1');
write('theme.css', 'theme 1');
write('workspaces.json', 'workspaces 1');
const point = takeSnapshot('manual');
check('a restore point is taken', point !== null);
const snap = { dir: point };

// A temp name that an earlier, interrupted restore left behind is in the way:
// nothing changes, and the leftover is not overwritten.
changed();
const themeTmp = `${live}/theme.css.restore-tmp`;
block(themeTmp);
const pointsBefore = listSnapshots().length;
let err = applySnapshot(snap);
check('a leftover temp file stops the restore', typeof err === 'string' && err.includes('earlier restore'));
check('the error names the leftover', err && err.includes('theme.css.restore-tmp') && !err.includes('config.json'));
check('the error says a leftover temp file can be deleted', err && err.includes('can be deleted'));
check('a stopped restore takes no restore point', listSnapshots().length === pointsBefore);
check('after a leftover temp file no live file changed', unchanged());
check('the leftover temp file is untouched', GLib.file_test(`${themeTmp}/x`, GLib.FileTest.EXISTS));
check('the written temp files are gone',
    !GLib.file_test(`${live}/config.json.restore-tmp`, GLib.FileTest.EXISTS)
    && !GLib.file_test(`${live}/workspaces.json.restore-tmp`, GLib.FileTest.EXISTS));
unblock(themeTmp);

// The same for the name a file to remove is moved aside to.
const displaysAside = `${live}/displays.json.restore-old`;
block(displaysAside);
err = applySnapshot(snap);
check('a leftover aside file stops the restore', typeof err === 'string' && err.includes('displays.json.restore-old'));
check('the error says no file was changed', err && err.includes('no file was changed'));
check('the error says how to put an aside file back',
    err && err.includes(`rename ${displaysAside} back to ${live}/displays.json`) && !err.includes('can be deleted'));
check('the error points to the restore point from before', err && err.includes('replaced by a restore'));
check('after a leftover aside file no live file changed', unchanged());
check('the leftover aside file is untouched', GLib.file_test(`${displaysAside}/x`, GLib.FileTest.EXISTS));
unblock(displaysAside);

// The point's list of absent files cannot be read. Restoring the other three files
// without it would leave the newer displays.json beside them, so nothing changes.
// A directory stands in for the unreadable list, because root reads any file.
const absentList = `${point}/.absent`;
const [, absentBody] = GLib.file_get_contents(absentList);
GLib.unlink(absentList);
block(absentList);
const namesBeforeAbsent = listSnapshots().map((p) => p.name).join(' ');
err = applySnapshot(snap);
check('an unreadable list of absent files stops the restore', typeof err === 'string' && err.includes(absentList));
check('the error says the unreadable list changed nothing', err && err.includes('no file was changed'));
check('an unreadable list of absent files takes no restore point', listSnapshots().map((p) => p.name).join(' ') === namesBeforeAbsent);
check('after an unreadable list of absent files no live file changed', unchanged());
unblock(absentList);
GLib.file_set_contents(absentList, absentBody);
changed();

// One file cannot be written: theme.css links to a path below a regular file,
// which no write gets through, even as root. Nothing changes.
const notADir = `${dir}/not-a-dir`;
GLib.file_set_contents(notADir, 'x');
GLib.unlink(`${live}/theme.css`);
Gio.File.new_for_path(`${live}/theme.css`).make_symbolic_link(`${notADir}/theme.css`, null);
const pointsBeforeWrite = listSnapshots().length;
err = applySnapshot(snap);
check('a write failure is an error', typeof err === 'string' && err.includes('theme.css'));
check('a write failure leaves no new restore point', listSnapshots().length === pointsBeforeWrite);
check('the error names only the file that failed', err && !err.includes('config.json'));
check('after a write failure no live file changed', read('config.json') === 'config 2'
    && read('displays.json') === 'displays 2' && read('workspaces.json') === 'workspaces 2');
check('the written temp files are gone after a write failure',
    !GLib.file_test(`${live}/config.json.restore-tmp`, GLib.FileTest.EXISTS)
    && !GLib.file_test(`${live}/workspaces.json.restore-tmp`, GLib.FileTest.EXISTS));
GLib.unlink(`${live}/theme.css`);
GLib.unlink(notADir);
write('theme.css', 'theme 2');

// A replacement fails after config.json was replaced and displays.json moved aside:
// the rename onto theme.css fails, as a disk error would. Everything goes back.
const failThemeRename = (from, to) => (to === `${live}/theme.css` ? false : GLib.rename(from, to) === 0);
const pointsBeforeRollback = listSnapshots().length;
err = applySnapshot(snap, null, { rename: failThemeRename });
check('a failed replacement is an error', typeof err === 'string' && err.includes('theme.css'));
check('a failed replacement says no file was changed', err && err.includes('no file was changed'));
check('after a failed replacement no live file changed', unchanged());
check('a replacement that went back leaves no new restore point', listSnapshots().length === pointsBeforeRollback);

// At the retention limit, a restore that changes nothing must not cost an older
// point: its pre-restore point is dropped again, and nothing is pruned for it.
// The newest point is restored, so the oldest is not the protected one.
while (listSnapshots().length < KEEP_SNAPSHOTS) takeSnapshot('manual');
const oldestName = listSnapshots().at(-1).name;
err = applySnapshot({ dir: listSnapshots()[0].dir }, null, { rename: failThemeRename });
check('a restore rolled back at the limit keeps every older point',
    typeof err === 'string' && listSnapshots().length === KEEP_SNAPSHOTS
    && listSnapshots().some((p) => p.name === oldestName));
check('nothing is left beside the live files after a rollback',
    !GLib.file_test(`${live}/displays.json.restore-old`, GLib.FileTest.EXISTS)
    && !GLib.file_test(`${live}/config.json.restore-tmp`, GLib.FileTest.EXISTS)
    && !GLib.file_test(`${live}/theme.css.restore-tmp`, GLib.FileTest.EXISTS));

// With nothing in the way the whole point comes back.
err = applySnapshot(snap);
check('a clean restore succeeds', err === null);
check('every file is restored', read('config.json') === 'config 1' && read('theme.css') === 'theme 1'
    && read('workspaces.json') === 'workspaces 1');
check('a file absent from the point is removed', !GLib.file_test(`${live}/displays.json`, GLib.FileTest.EXISTS));
check('nothing is left beside the live files',
    !GLib.file_test(`${live}/displays.json.restore-old`, GLib.FileTest.EXISTS)
    && !GLib.file_test(`${live}/theme.css.restore-tmp`, GLib.FileTest.EXISTS));

// `only` limits a failure to the files asked for: config.json is not touched.
changed();
block(themeTmp);
err = applySnapshot(snap, ['theme.css']);
check('a limited restore reports its failure', typeof err === 'string' && err.includes('theme.css'));
check('a limited restore that failed changed nothing', unchanged());
unblock(themeTmp);
err = applySnapshot(snap, ['theme.css']);
check('a limited restore succeeds', err === null && read('theme.css') === 'theme 1' && read('config.json') === 'config 2');

// A restore that only removes a file that is already gone changes nothing. It
// succeeds, and the point it took is dropped again, so no older point is pruned.
GLib.unlink(`${live}/displays.json`);
const namesBeforeNoop = listSnapshots().map((p) => p.name).join(' ');
err = applySnapshot(snap, ['displays.json']);
check('removing a file that is already gone succeeds', err === null);
check('removing a file that is already gone leaves the restore points as they were', listSnapshots().map((p) => p.name).join(' ') === namesBeforeNoop);

// Putting a file back fails too: theme.css cannot be replaced, and config.json,
// already replaced, cannot be put back. The error names config.json, and the
// restore point taken first still holds what config.json was.
changed();
const namesBefore = new Set(listSnapshots().map((p) => p.name));
let themeFailed = false;
const failThemeAndPutBack = (from, to) => {
    if (to === `${live}/theme.css`) {
        themeFailed = true;
        return false;
    }
    if (themeFailed && to === `${live}/config.json`) return false;
    return GLib.rename(from, to) === 0;
};
err = applySnapshot(snap, null, { rename: failThemeAndPutBack });
check('a failed put-back is an error', typeof err === 'string' && err.includes('theme.css'));
check('the error names the file that could not be put back', err && err.includes('putting back config.json failed'));
const kept = listSnapshots().find((p) => !namesBefore.has(p.name));
const keptConfig = kept && (() => {
    const [, bytes] = GLib.file_get_contents(`${kept.dir}/config.json`);
    return new TextDecoder().decode(bytes);
})();
check('the newest restore point is the one taken before the restore', kept && kept.reason === 'pre-restore'
    && listSnapshots()[0].name === kept.name);
check('that restore point holds the old config.json', keptConfig === 'config 2');
check('the other files were put back', read('theme.css') === 'theme 2' && read('displays.json') === 'displays 2');

// A symlinked dotfile (stow, chezmoi): the restore writes through the link.
const elsewhere = `${dir}/dotfiles`;
GLib.mkdir_with_parents(elsewhere, 0o755);
GLib.file_set_contents(`${elsewhere}/theme.css`, 'theme 2');
GLib.unlink(`${live}/theme.css`);
Gio.File.new_for_path(`${live}/theme.css`).make_symbolic_link(`${elsewhere}/theme.css`, null);
err = applySnapshot(snap);
check('a restore through a symlink succeeds', err === null);
check('theme.css is still a symlink', GLib.file_test(`${live}/theme.css`, GLib.FileTest.IS_SYMLINK));
const [, themeBytes] = GLib.file_get_contents(`${elsewhere}/theme.css`);
check('the symlink target holds the restored theme', new TextDecoder().decode(themeBytes) === 'theme 1');
check('nothing is left beside the symlink target',
    !GLib.file_test(`${elsewhere}/theme.css.restore-tmp`, GLib.FileTest.EXISTS));

// Best-effort cleanup of the temp tree.
const rmTree = (path) => {
    if (GLib.file_test(path, GLib.FileTest.IS_DIR) && !GLib.file_test(path, GLib.FileTest.IS_SYMLINK)) {
        const d = GLib.Dir.open(path, 0);
        let name;
        while ((name = d.read_name()) !== null) rmTree(`${path}/${name}`);
        d.close();
        GLib.rmdir(path);
    } else {
        GLib.unlink(path);
    }
};
rmTree(dir);

System.exit(failures ? 1 : 0);
