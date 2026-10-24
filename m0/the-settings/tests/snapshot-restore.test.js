// Headless check that a restore point goes back all or nothing (lib/snapshots.js):
// when one file cannot be written, or one replacement fails halfway, every live
// file stays as it was and the error names the file that failed.
//
//   dbus-run-session -- gjs -m m0/the-settings/tests/snapshot-restore.test.js
import GLib from 'gi://GLib';
import System from 'system';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const dir = GLib.dir_make_tmp('theshell-snapshot-restore-XXXXXX');
// GLib caches the XDG paths on first use, so these go in before the import.
GLib.setenv('XDG_CONFIG_HOME', `${dir}/config`, true);
GLib.setenv('XDG_STATE_HOME', `${dir}/state`, true);
for (const v of ['THESHELL_CONFIG', 'THESHELL_THEME', 'THESHELL_DISPLAYS', 'THESHELL_WORKSPACES']) GLib.unsetenv(v);
const { applySnapshot, snapTarget, takeSnapshot } = await import('../lib/snapshots.js');

const live = `${dir}/config/theshell`;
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

// One file cannot be written: nothing changes.
changed();
const themeTmp = `${live}/theme.css.restore-tmp`;
block(themeTmp);
let err = applySnapshot(snap);
check('a write failure is an error', typeof err === 'string');
check('the error names the file that failed', err && err.includes('theme.css') && !err.includes('config.json'));
check('after a write failure no live file changed', unchanged());
check('the written temp files are gone',
    !GLib.file_test(`${live}/config.json.restore-tmp`, GLib.FileTest.EXISTS)
    && !GLib.file_test(`${live}/workspaces.json.restore-tmp`, GLib.FileTest.EXISTS));
unblock(themeTmp);

// A replacement fails after config.json was already replaced: it goes back.
// displays.json comes after config.json and is to be removed; moving it aside fails.
const displaysAside = `${live}/displays.json.restore-old`;
block(displaysAside);
err = applySnapshot(snap);
check('a failed replacement is an error', typeof err === 'string' && err.includes('displays.json'));
check('the error says no file was changed', err && err.includes('no file was changed'));
check('after a failed replacement no live file changed', unchanged());
unblock(displaysAside);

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
