// GJS regression checks for config persistence (config.js imports gi://GLib).
// Run: gjs -m desktop/workspace-bar/tests/config.test.gjs

import GLib from 'gi://GLib';

import { deleteBar, fileMtime, loadConfig } from '../config.js';

function assert(condition, message) {
    if (!condition) throw new Error(message);
}

const dir = GLib.dir_make_tmp('workspace-config-test-XXXXXX');
const path = GLib.build_filenamev([dir, 'config.json']);
const previous = GLib.getenv('WORKSPACE_CONFIG');

try {
    GLib.setenv('WORKSPACE_CONFIG', path, true);
    const initial = {
        version: 1,
        unrelated: { keep: true },
        bars: [
            { id: 'top', mode: 'bar', custom: 'preserved' },
            { id: 'dock', mode: 'dock' },
        ],
    };
    GLib.file_set_contents(path, `${JSON.stringify(initial, null, 2)}\n`);

    assert(deleteBar(path, 'dock'), 'deleting an existing bar should succeed');
    let [, bytes] = GLib.file_get_contents(path);
    let raw = JSON.parse(new TextDecoder().decode(bytes));
    assert(raw.bars.length === 1 && raw.bars[0].id === 'top', 'only the selected bar is removed');
    assert(raw.bars[0].custom === 'preserved', 'other bar values are preserved');
    assert(raw.unrelated.keep === true, 'unrelated top-level values are preserved');

    const beforeMissing = new TextDecoder().decode(bytes);
    assert(!deleteBar(path, 'missing'), 'deleting a missing bar should fail');
    [, bytes] = GLib.file_get_contents(path);
    assert(new TextDecoder().decode(bytes) === beforeMissing, 'a missing id must not rewrite the file');

    assert(deleteBar(path, 'top'), 'deleting the final bar should succeed');
    assert(loadConfig(null).bars.length === 0, 'an explicit empty bars array must remain empty');

    GLib.file_set_contents(path, '{"version":1,"bars":[null]}\n');
    assert(loadConfig(null).bars.length === 1, 'a non-empty all-invalid array uses the fallback');

    GLib.file_set_contents(path, '{"version":1}\n');
    assert(loadConfig(null).bars.length === 1, 'a missing bars array uses the fallback');

    // Per-bar translucency overrides: valid values pass (clamped), absent,
    // null and wrong types become null (inherit), and `shell` rides along.
    GLib.file_set_contents(path, JSON.stringify({
        version: 1,
        shell: { transparency: 0.4 },
        bars: [
            { id: 'a', transparency: 0.3, blur: false },
            { id: 'b' },
            { id: 'c', transparency: 9, blur: 'no' },
            { id: 'd', transparency: null, blur: null },
        ],
    }));
    const tl = loadConfig(null);
    const [a, b, c, d] = tl.bars;
    assert(a.transparency === 0.3 && a.blur === false, 'valid overrides are kept');
    assert(b.transparency === null && b.blur === null, 'absent overrides inherit');
    assert(c.transparency === 0.8 && c.blur === null, 'out-of-range clamps, a wrong type inherits');
    assert(d.transparency === null && d.blur === null, 'null inherits');
    assert(tl.shell && tl.shell.transparency === 0.4, 'shell is passed through');

    // A half-written file is flagged so the translucency keeps its last state;
    // a parsed file whose bars fall back still carries its `shell`.
    GLib.file_set_contents(path, '{ "shell": { "transparency": 0.4 }, "bars": [');
    assert(loadConfig(null).unreadable === true, 'a file that does not parse is flagged unreadable');
    GLib.file_set_contents(path, '{"version":1,"shell":{"transparency":0.4},"bars":"oops"}');
    const fb = loadConfig(null);
    assert(!fb.unreadable && fb.shell && fb.shell.transparency === 0.4, 'a bars fallback keeps shell');

    // The write guards compare this before and after; a helper that always
    // answers null (it did once, for want of an import) makes them blind.
    const stamp = fileMtime(path);
    assert(typeof stamp === 'string' && stamp.length > 0, 'fileMtime reads an existing file');
    assert(fileMtime(`${path}.missing`) === null, 'fileMtime is null for a missing file');
    GLib.usleep(20_000);
    GLib.file_set_contents(path, '{"version":1,"touched":true}\n');
    assert(fileMtime(path) !== stamp, 'fileMtime changes when the file is rewritten');
} finally {
    if (previous === null) GLib.unsetenv('WORKSPACE_CONFIG');
    else GLib.setenv('WORKSPACE_CONFIG', previous, true);
    GLib.unlink(path);
    GLib.rmdir(dir);
}

print('config.test.gjs: all assertions passed');
