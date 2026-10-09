// Checks for the shared config resolver and watcher (config-path.js): the
// candidate order, and the watch following a created file, a file moved
// away, and a symlinked config whose target is replaced in its own directory.
//
//   dbus-run-session -- gjs -m m0/the-theme/tests/config-path.test.js
import GLib from 'gi://GLib';
import System from 'system';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const dir = GLib.dir_make_tmp('theshell-config-path-XXXXXX');
// Set before anything asks GLib for the user config dir (it caches it).
GLib.setenv('XDG_CONFIG_HOME', `${dir}/xdg`, true);
GLib.setenv('THESHELL_CONFIG', `${dir}/override/config.json`, true);
const { configCandidates, resolveConfigPath, userConfigPath, watchConfig, watchPaths } = await import('../config-path.js');

const userXdg = `${dir}/xdg/theshell/config.json`;
const inTree = `${dir}/tree/config.default.json`;
GLib.mkdir_with_parents(`${dir}/tree`, 0o755);
GLib.file_set_contents(inTree, '{}');

check('candidates in order', JSON.stringify(configCandidates(inTree)) === JSON.stringify(
    [`${dir}/override/config.json`, userXdg, '/etc/xdg/theshell/config.json', inTree]));
check('writes go to the override', userConfigPath() === `${dir}/override/config.json`);
const systemExists = GLib.file_test('/etc/xdg/theshell/config.json', GLib.FileTest.EXISTS);
if (!systemExists) check('only the in-tree default exists: it is in use', resolveConfigPath(inTree) === inTree);
GLib.mkdir_with_parents(`${dir}/xdg/theshell`, 0o755);
GLib.file_set_contents(userXdg, '{}');
check('a missing override falls through to the XDG user config', resolveConfigPath(inTree) === userXdg);

// The watch.
let fired = 0;
const handle = watchConfig(() => fired++, { inTree, delayMs: 50 });
// A file whose directory does not exist yet, two levels down: the watch sits
// on the nearest existing ancestor and moves down as the directories appear.
const later = `${dir}/later/deep/late.json`;
let lateFired = 0;
let lateWrote = -1;
const lateHandle = watchPaths(() => [later], () => lateFired++, { delayMs: 50 });
check('a missing directory is watched from its nearest existing ancestor',
    lateHandle.monitors.has(dir) && lateHandle.awaited.has(`${dir}/later`));
const loop = new GLib.MainLoop(null, false);
const override = `${dir}/override/config.json`;
const elsewhere = `${dir}/elsewhere`;
GLib.mkdir_with_parents(elsewhere, 0o755);
const steps = [
    () => GLib.file_set_contents(override, '{"a":1}'),
    () => { check('creating the override fires', fired === 1); },
    () => { move(override, `${elsewhere}/moved.json`); },
    () => { check('moving the active config away fires', fired === 2); },
    () => {
        // The override becomes a symlink to a file in another directory.
        GLib.file_set_contents(`${elsewhere}/real.json`, '{"b":1}');
        GLib.spawn_command_line_sync(`ln -s ${elsewhere}/real.json ${override}`);
    },
    () => { check('linking the override fires', fired === 3); },
    () => GLib.file_set_contents(`${elsewhere}/real.json`, '{"b":2}'),
    () => { check('replacing the link target in its own directory fires', fired === 4); },
    () => GLib.mkdir_with_parents(`${dir}/later/deep`, 0o755),
    () => {
        check('the watch moved down to the new directory', lateHandle.monitors.has(`${dir}/later/deep`));
        lateWrote = lateFired;
        GLib.file_set_contents(later, '{}');
    },
    () => { check('a file in a directory created later fires', lateFired > lateWrote); },
];
function move(from, to) {
    GLib.spawn_command_line_sync(`mv ${from} ${to}`);
}
let i = 0;
GLib.timeout_add(GLib.PRIORITY_DEFAULT, 400, () => {
    try { steps[i++](); } catch (e) { failures++; print(`FAIL - ${e}`); }
    if (i < steps.length) return GLib.SOURCE_CONTINUE;
    loop.quit();
    return GLib.SOURCE_REMOVE;
});
loop.run();
for (const m of [...handle.monitors.values(), ...lateHandle.monitors.values()]) m.cancel();
GLib.spawn_command_line_sync(`rm -rf ${dir}`);

if (failures) {
    print(`${failures} failure(s)`);
    System.exit(1);
}
print('config-path: all checks passed');
