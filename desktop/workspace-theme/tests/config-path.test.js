// Checks for the shared config resolver and watcher (config-path.js): the
// candidate order, and the watch following a created file, a file moved
// away, and a symlinked config whose target is replaced in its own directory.
//
//   dbus-run-session -- gjs -m desktop/workspace-theme/tests/config-path.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const dir = GLib.dir_make_tmp('workspace-config-path-XXXXXX');
// Set before anything asks GLib for the user config dir (it caches it).
GLib.setenv('XDG_CONFIG_HOME', `${dir}/xdg`, true);
GLib.setenv('WORKSPACE_CONFIG', `${dir}/override/config.json`, true);
const { configCandidates, resolveConfigPath, userConfigPath, watchConfig, watchPaths } = await import('../config-path.js');

const userXdg = `${dir}/xdg/workspace/config.json`;
const inTree = `${dir}/tree/config.default.json`;
GLib.mkdir_with_parents(`${dir}/tree`, 0o755);
GLib.file_set_contents(inTree, '{}');

check('candidates in order', JSON.stringify(configCandidates(inTree)) === JSON.stringify(
    [`${dir}/override/config.json`, userXdg, '/etc/xdg/workspace/config.json', inTree]));
check('writes go to the override', userConfigPath() === `${dir}/override/config.json`);
const systemExists = GLib.file_test('/etc/xdg/workspace/config.json', GLib.FileTest.EXISTS);
if (!systemExists) check('only the in-tree default exists: it is in use', resolveConfigPath(inTree) === inTree);
GLib.mkdir_with_parents(`${dir}/xdg/workspace`, 0o755);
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
// A watch that cannot be set up (the inotify limit) is retried, and each
// retry reloads; the timer stops once the watch is up.
const flaky = `${dir}/flaky`;
GLib.mkdir_with_parents(flaky, 0o755);
const realNewForPath = Gio.File.new_for_path;
let refuse = true;
Gio.File.new_for_path = (p) => {
    const f = realNewForPath(p);
    if (refuse && p === flaky) f.monitor_directory = () => { throw new Error('no inotify watches left'); };
    return f;
};
let flakyRuns = 0;
const flakyHandle = watchPaths(() => [`${flaky}/c.json`], () => flakyRuns++, { delayMs: 50, retrySeconds: 1 });
check('a failed watch arms the retry', flakyHandle.retrying() && !flakyHandle.monitors.has(flaky));
// A watched directory that is replaced or moved away keeps no dead watch,
// and a file made readable by chmod reloads.
const repl = `${dir}/replace`;
GLib.mkdir_with_parents(repl, 0o755);
GLib.file_set_contents(`${repl}/c.json`, '{}');
let replFired = 0;
let replMark = 0;
let replOld = null;
const replHandle = watchPaths(() => [`${repl}/c.json`], () => replFired++, { delayMs: 50 });
// A symlinked directory on the path (~/.config linked into a dotfiles tree)
// that is repointed: the watch follows the new target.
for (const t of ['dotA', 'dotB']) {
    GLib.mkdir_with_parents(`${dir}/${t}/workspace`, 0o755);
    GLib.file_set_contents(`${dir}/${t}/workspace/c.json`, '{}');
}
GLib.spawn_command_line_sync(`ln -s ${dir}/dotA ${dir}/cfg`);
let dotFired = 0;
let dotMark = 0;
const dotHandle = watchPaths(() => [`${dir}/cfg/workspace/c.json`], () => dotFired++, { delayMs: 50 });
check('the real directory behind a symlinked one is watched', dotHandle.monitors.has(`${dir}/dotA/workspace`));
check('the symlink itself is watched in its parent', dotHandle.wanted.has(`${dir}/cfg`) && dotHandle.monitors.has(dir));
// A hard-linked config edited through its other link raises no event in the
// watched directory: the metadata poll sees it, and stops with the last link.
GLib.mkdir_with_parents(`${dir}/hl`, 0o755);
GLib.mkdir_with_parents(`${dir}/hl-other`, 0o755);
GLib.file_set_contents(`${dir}/hl/c.json`, '{}');
GLib.spawn_command_line_sync(`ln ${dir}/hl/c.json ${dir}/hl-other/link.json`);
let hlFired = 0;
let hlMark = 0;
const hlHandle = watchPaths(() => [`${dir}/hl/c.json`], () => hlFired++, { delayMs: 50, pollMs: 200 });
check('a hard-linked file arms the poll', hlHandle.polling());
const loop = new GLib.MainLoop(null, false);
const override = `${dir}/override/config.json`;
const elsewhere = `${dir}/elsewhere`;
GLib.mkdir_with_parents(elsewhere, 0o755);
// Each check waits for its condition (up to WAIT_MS) instead of a fixed
// sleep: event delivery and the retry timer run on their own clocks.
const WAIT_MS = 5000;
const until = (name, cond) => ({ name, cond });
const steps = [
    () => GLib.file_set_contents(override, '{"a":1}'),
    until('creating the override fires', () => fired >= 1),
    () => move(override, `${elsewhere}/moved.json`),
    until('moving the active config away fires', () => fired >= 2),
    () => {
        // The override becomes a symlink to a file in another directory.
        GLib.file_set_contents(`${elsewhere}/real.json`, '{"b":1}');
        GLib.spawn_command_line_sync(`ln -s ${elsewhere}/real.json ${override}`);
    },
    until('linking the override fires', () => fired >= 3),
    () => GLib.file_set_contents(`${elsewhere}/real.json`, '{"b":2}'),
    until('replacing the link target in its own directory fires', () => fired >= 4),
    () => GLib.mkdir_with_parents(`${dir}/later/deep`, 0o755),
    until('the watch moved down to the new directory', () => lateHandle.monitors.has(`${dir}/later/deep`)),
    () => {
        lateWrote = lateFired;
        GLib.file_set_contents(later, '{}');
    },
    until('a file in a directory created later fires', () => lateFired > lateWrote),
    until('the retry reloads while the watch is down', () => flakyRuns >= 1),
    () => { refuse = false; },
    until('the retry set the watch up and stopped', () => flakyHandle.monitors.has(flaky) && !flakyHandle.retrying()),
    () => { Gio.File.new_for_path = realNewForPath; },
    () => {
        replOld = replHandle.monitors.get(repl);
        GLib.spawn_command_line_sync(`sh -c 'rm -rf ${repl} && mkdir ${repl}'`);
    },
    until('a replaced directory gets a new watch', () => {
        const m = replHandle.monitors.get(repl);
        return m && m !== replOld;
    }),
    () => {
        replMark = replFired;
        GLib.file_set_contents(`${repl}/c.json`, '{"x":1}');
    },
    until('a file in the replaced directory fires', () => replFired > replMark),
    () => {
        replOld = replHandle.monitors.get(repl);
        GLib.spawn_command_line_sync(`sh -c 'mv ${repl} ${repl}-old && mkdir ${repl}'`);
    },
    until('a moved directory gets a new watch at the old path', () => {
        const m = replHandle.monitors.get(repl);
        return m && m !== replOld;
    }),
    () => {
        replMark = replFired;
        GLib.file_set_contents(`${repl}/c.json`, '{"x":2}');
    },
    until('a file in the new directory fires', () => replFired > replMark),
    () => {
        replMark = replFired;
        GLib.spawn_command_line_sync(`chmod 000 ${repl}/c.json`);
    },
    until('making the file unreadable fires', () => replFired > replMark),
    () => {
        replMark = replFired;
        GLib.spawn_command_line_sync(`chmod 644 ${repl}/c.json`);
    },
    until('making it readable again fires', () => replFired > replMark),
    () => {
        dotMark = dotFired;
        GLib.file_set_contents(`${dir}/dotA/workspace/c.json`, '{"a":1}');
    },
    until('a write through a symlinked directory fires', () => dotFired > dotMark),
    () => {
        dotMark = dotFired;
        GLib.spawn_command_line_sync(`ln -sfn ${dir}/dotB ${dir}/cfg`);
    },
    until('repointing the symlinked directory fires and moves the watch',
        () => dotFired > dotMark && dotHandle.monitors.has(`${dir}/dotB/workspace`)
            && !dotHandle.monitors.has(`${dir}/dotA/workspace`)),
    () => {
        dotMark = dotFired;
        GLib.file_set_contents(`${dir}/dotB/workspace/c.json`, '{"b":1}');
    },
    until('a write in the new target fires', () => dotFired > dotMark),
    () => {
        hlMark = hlFired;
        // In place through the other link: same inode, an event only there.
        GLib.spawn_command_line_sync(`sh -c 'echo "{\\"x\\": 1}" > ${dir}/hl-other/link.json'`);
    },
    until('an edit through another hard link fires', () => hlFired > hlMark),
    () => {
        hlMark = hlFired;
        GLib.spawn_command_line_sync(`chmod 600 ${dir}/hl-other/link.json`);
    },
    until('a chmod through another hard link fires', () => hlFired > hlMark),
    () => GLib.spawn_command_line_sync(`rm ${dir}/hl-other/link.json`),
    until('the poll stops once only one link is left', () => !hlHandle.polling()),
];
function move(from, to) {
    GLib.spawn_command_line_sync(`mv ${from} ${to}`);
}
let i = 0;
let waitedMs = 0;
const TICK_MS = 50;
GLib.timeout_add(GLib.PRIORITY_DEFAULT, TICK_MS, () => {
    const step = steps[i];
    try {
        if (typeof step === 'function') {
            step();
            i++;
        } else if (step.cond()) {
            check(step.name, true);
            i++;
            waitedMs = 0;
        } else if ((waitedMs += TICK_MS) >= WAIT_MS) {
            check(`${step.name} (gave up after ${WAIT_MS} ms)`, false);
            i++;
            waitedMs = 0;
        }
    } catch (e) {
        failures++;
        print(`FAIL - ${e}`);
        i++;
    }
    if (i < steps.length) return GLib.SOURCE_CONTINUE;
    loop.quit();
    return GLib.SOURCE_REMOVE;
});
loop.run();
for (const h of [handle, lateHandle, flakyHandle, replHandle, dotHandle, hlHandle]) for (const m of h.monitors.values()) m.cancel();
GLib.spawn_command_line_sync(`rm -rf ${dir}`);

if (failures) {
    print(`${failures} failure(s)`);
    System.exit(1);
}
print('config-path: all checks passed');
