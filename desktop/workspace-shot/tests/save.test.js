// Checks for where a screenshot goes (save.js): the config keys and their
// defaults, the folder checks, the fallback to the default folder, the save
// through a hidden temp file that never follows a planted symlink, and the
// notice text. Works in a temp dir; touches nothing in the user's home.
//
//   dbus-run-session -- gjs -m desktop/workspace-shot/tests/save.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';
import {
    captureNotice,
    displayPath,
    expandFolder,
    folderProblem,
    readShotOptions,
    saveInto,
    saveTarget,
    shotOptions,
} from '../save.js';

let failures = 0;
let passes = 0;
function check(name, ok, detail = '') {
    if (ok) {
        passes += 1;
    } else {
        failures += 1;
        printerr(`FAIL ${name}${detail ? `: ${detail}` : ''}`);
    }
}
const eq = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const uid = new Gio.Credentials().get_unix_user();
const root = GLib.dir_make_tmp('shot-save-XXXXXX');
const at = (...p) => GLib.build_filenamev([root, ...p]);
const write = (path, text) => GLib.file_set_contents(path, text);
const read = (path) => new TextDecoder().decode(GLib.file_get_contents(path)[1]);
const exists = (path) => GLib.file_test(path, GLib.FileTest.EXISTS);
const list = (dir) => {
    const names = [];
    const e = Gio.File.new_for_path(dir).enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
    let info;
    while ((info = e.next_file(null))) names.push(info.get_name());
    return names.sort();
};

// Options.
check('no section: both on, default folder', eq(shotOptions({}), { clipboard: true, save: true, folder: null }));
check('not an object: defaults', eq(shotOptions(null), { clipboard: true, save: true, folder: null }));
check('section not an object: defaults', eq(shotOptions({ screenshots: [1] }), { clipboard: true, save: true, folder: null }));
check('clipboard off', eq(shotOptions({ screenshots: { copyToClipboard: false } }), { clipboard: false, save: true, folder: null }));
check('save off', eq(shotOptions({ screenshots: { saveToFolder: false } }), { clipboard: true, save: false, folder: null }));
check('both off keeps saving', eq(shotOptions({ screenshots: { copyToClipboard: false, saveToFolder: false } }),
    { clipboard: false, save: true, folder: null }));
check('a non-boolean switch counts as on', shotOptions({ screenshots: { saveToFolder: 'no' } }).save === true);
check('absolute folder', shotOptions({ screenshots: { folder: '/data/shots' } }).folder === '/data/shots');

// Folder values.
check('~/ expands', expandFolder('~/Shots', '/home/u') === '/home/u/Shots');
check('~ alone is home', expandFolder('~', '/home/u') === '/home/u');
check('relative is refused', expandFolder('Shots', '/home/u') === null);
check('~user is refused', expandFolder('~other/x', '/home/u') === null);
check('empty is the default', expandFolder('  ', '/home/u') === null);
check('NUL is refused', expandFolder('/tmp/a\0b', '/home/u') === null);
check('a number is refused', expandFolder(5, '/home/u') === null);
check('.. is resolved by name', expandFolder('~/x/../../../etc', '/home/u') === '/etc');
check('trailing slash dropped', expandFolder('/data/shots/', '/home/u') === '/data/shots');

// Reading the file.
write(at('config.json'), JSON.stringify({ screenshots: { copyToClipboard: false, folder: '/x' } }));
check('reads the config file', eq(readShotOptions(at('config.json')), { clipboard: false, save: true, folder: '/x' }));
write(at('broken.json'), '{nope');
check('a broken file gives the defaults', eq(readShotOptions(at('broken.json')), { clipboard: true, save: true, folder: null }));
check('a missing file gives the defaults', readShotOptions(at('nothing.json')).save === true);

// Folder checks.
GLib.mkdir_with_parents(at('mine'), 0o755);
write(at('file'), 'x');
check('own folder is fine', folderProblem(at('mine'), uid) === null);
check('missing', folderProblem(at('gone'), uid) === 'missing');
check('a file is not a folder', folderProblem(at('file'), uid) === 'not-a-folder');
check('another owner', folderProblem(at('mine'), uid + 1) === 'not-yours');
GLib.mkdir_with_parents(at('open'), 0o755);
GLib.chmod(at('open'), 0o777);
check('world-writable', folderProblem(at('open'), uid) === 'open-to-all');
Gio.File.new_for_path(at('link-to-mine')).make_symbolic_link(at('mine'), null);
check('a symlink to an own folder is fine', folderProblem(at('link-to-mine'), uid) === null);
check('root-owned /', folderProblem('/', uid) === (uid === 0 ? null : 'not-yours'));

// Target.
const def = at('Pictures', 'Screenshots');
let t = saveTarget({ folder: null }, { defaultDir: def, uid });
check('default is created when missing', t.dir === def && exists(def) && t.fallback === null);
t = saveTarget({ folder: at('mine') }, { defaultDir: def, uid });
check('a good chosen folder is used', t.dir === at('mine') && t.fallback === null);
t = saveTarget({ folder: at('gone') }, { defaultDir: def, uid });
check('a missing chosen folder falls back', t.dir === def && eq(t.fallback, { folder: at('gone'), problem: 'missing' }));
check('a missing chosen folder is not created', !exists(at('gone')));
let threw = null;
try {
    saveTarget({ folder: at('mine') }, { defaultDir: def, uid: uid + 1 });
} catch (e) {
    threw = e.message;
}
check('a default that is not usable throws', threw !== null && threw.includes('belongs to another user'), threw);
t = saveTarget({ folder: def }, { defaultDir: def, uid });
check('the default named as a folder is the default', t.dir === def && t.fallback === null);

// Saving.
const src = at('capture.png');
write(src, 'PNGDATA');
const dir = at('mine');
const first = saveInto(dir, src, 'Screenshot-1');
check('saved under its name', first === GLib.build_filenamev([dir, 'Screenshot-1.png']) && read(first) === 'PNGDATA');
check('the source stays for the caller', exists(src));
check('no temp file left', eq(list(dir), ['Screenshot-1.png']), list(dir).join(','));
const second = saveInto(dir, src, 'Screenshot-1');
check('a taken name gets -2', second === GLib.build_filenamev([dir, 'Screenshot-1-2.png']));
check('the first file is untouched', read(first) === 'PNGDATA');
// A symlink planted at the name: never followed, never replaced.
write(at('victim'), 'KEEP');
Gio.File.new_for_path(GLib.build_filenamev([dir, 'Trap.png'])).make_symbolic_link(at('victim'), null);
const trapped = saveInto(dir, src, 'Trap');
check('a symlink at the name is skipped', trapped === GLib.build_filenamev([dir, 'Trap-2.png']));
check('the symlink target is untouched', read(at('victim')) === 'KEEP');
// A dangling symlink at the name is a name that is taken too.
Gio.File.new_for_path(GLib.build_filenamev([dir, 'Dangle.png'])).make_symbolic_link(at('nowhere'), null);
saveInto(dir, src, 'Dangle');
check('a dangling symlink is not written through', !exists(at('nowhere')));
// A missing source fails and leaves nothing behind.
let failed = false;
try {
    saveInto(dir, at('no-such.png'), 'Missing');
} catch (e) {
    failed = true;
}
check('a missing source throws', failed);
check('and leaves no temp file', !list(dir).some((n) => n.startsWith('.')), list(dir).join(','));

// Notices.
const home = '/home/u';
check('both', eq(captureNotice({ saved: '/home/u/P/S/a.png', copied: true, home }),
    { summary: 'Screenshot captured', body: 'Saved to ~/P/S/a.png and copied to the clipboard.' }));
check('file only', captureNotice({ saved: '/data/a.png', home }).body === 'Saved to /data/a.png.');
check('clipboard only', captureNotice({ copied: true, home }).body === 'Copied to the clipboard.');
const fb = captureNotice({ saved: '/home/u/P/S/a.png', copied: false, fallback: { folder: '/home/u/Gone', problem: 'missing' }, home });
check('fallback says why', fb.body === '~/Gone does not exist. Saved to ~/P/S instead.', fb.body);
const fb2 = captureNotice({ saved: '/home/u/P/S/a.png', copied: true, fallback: { folder: '/home/u/Gone', problem: 'not-yours' }, home });
check('fallback with clipboard', fb2.body === '~/Gone belongs to another user. Saved to ~/P/S instead and copied to the clipboard.', fb2.body);
const err = captureNotice({ copied: true, error: 'disk full', home });
check('save failed, on the clipboard', err.summary === 'Screenshot copied, not saved' && err.body === 'Could not save it: disk full. It is on the clipboard.', err.body);
check('save failed, nothing kept', captureNotice({ error: 'disk full', home }).summary === 'Screenshot failed');
check('nothing at all', captureNotice({ home }).summary === 'Screenshot failed');
check('displayPath home', displayPath('/home/u', '/home/u') === '~' && displayPath('/home/uu/x', '/home/u') === '/home/uu/x');

// Clean up the temp tree.
GLib.chmod(at('open'), 0o755);
GLib.spawn_command_line_sync(`rm -rf -- ${GLib.shell_quote(root)}`);

print(`save: ${passes} passed, ${failures} failed`);
if (failures) System.exit(1);
