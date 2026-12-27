// Headless check of the config fallback the settings pages read and write
// through (lib/widgets.js): with no user config, a fallback file that exists
// but does not parse reads as 'corrupt', and writes refuse instead of seeding
// a user config from the next file down.
//
//   dbus-run-session -- gjs -m desktop/workspace-settings/tests/active-config.test.js
import GLib from 'gi://GLib';
import System from 'system';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const dir = GLib.dir_make_tmp('workspace-active-config-XXXXXX');
const userPath = `${dir}/user/config.json`;
const fallback = `${dir}/root/config/config.default.json`;
GLib.mkdir_with_parents(`${dir}/root/config`, 0o755);
GLib.setenv('WORKSPACE_CONFIG', userPath, true);
// A missing $WORKSPACE_CONFIG falls through to the XDG user config, so point
// that at an empty place too (before anything asks GLib, which caches it).
GLib.setenv('XDG_CONFIG_HOME', `${dir}/xdg`, true);
GLib.setenv('WORKSPACE_ROOT', `${dir}/root`, true);
// The module reads both variables once, at import.
const { activeConfig, defaultConfig, inputConfig, mutateConfig, patchShell, readConfig, shellConfig } = await import('../lib/widgets.js');

if (GLib.file_test('/etc/xdg/workspace/config.json', GLib.FileTest.EXISTS)) {
    print('skip - /etc/xdg/workspace/config.json exists on this machine and comes first');
} else {
    GLib.file_set_contents(fallback, '{ "shell": { "transparency": 0.5 }, "bars": [');
    check('a fallback that does not parse is corrupt', defaultConfig() === 'corrupt');
    check('the active config is corrupt too', activeConfig() === 'corrupt');
    check('shell reads as empty', JSON.stringify(shellConfig()) === '{}');
    check('a write refuses', mutateConfig((cfg) => { cfg.x = 1; }) === false);
    check('no user config was seeded', !GLib.file_test(userPath, GLib.FileTest.EXISTS));

    GLib.file_set_contents(fallback, '[1, 2]');
    check('a fallback that is not an object is corrupt', defaultConfig() === 'corrupt');

    GLib.file_set_contents(fallback, '{ "shell": { "transparency": 0.5 }, "input": { "keyboard": { "repeatDelay": 300 } } }');
    check('a valid fallback is read', shellConfig().transparency === 0.5);
    check('input settings come from the config in use', inputConfig().keyboard.repeatDelay === 300);
    check('a write seeds the user config from it', mutateConfig((cfg) => { cfg.x = 1; }) === true);
    const [, bytes] = GLib.file_get_contents(userPath);
    const written = JSON.parse(new TextDecoder().decode(bytes));
    check('the seeded copy keeps the fallback keys', written.shell.transparency === 0.5 && written.x === 1);

    const { idleOptions, idleReadable, locksItself, saveIdle } = await import('../lib/idle.js');
    let errors = 0;
    const ctx = { oops() { errors++; } };
    check('the screen locks by itself at first', locksItself());
    check('blanking can be disabled', saveIdle(ctx, { blankMinutes: 0 }));
    check('a screen that stays on does not lock by itself', !locksItself());
    check('it does before the computer goes to sleep', saveIdle(ctx, { sleep: true }) && locksItself()
        && saveIdle(ctx, { sleep: false }) && !locksItself());
    check('it does when the user wants that', saveIdle(ctx, { automaticLock: true }) && locksItself());
    check('the lock delay is independent', saveIdle(ctx, { lockMinutes: 2 }));
    check('automatic lock can be disabled', saveIdle(ctx, { automaticLock: false }));
    check('and not after that', !locksItself());
    const idle = idleOptions();
    check('idle changes preserve other settings', idle.blankMinutes === 0 && idle.lockMinutes === 2
        && idle.automaticLock === false && activeConfig().x === 1 && errors === 0);
    GLib.file_set_contents(userPath, '{ "idle": [] }');
    check('a malformed idle setting survives a refused write',
        !saveIdle(ctx, { lockMinutes: 10 }) && errors === 1 && Array.isArray(activeConfig().idle));
    check('the idle settings can be read', idleReadable());
    GLib.file_set_contents(userPath, '{ "idle": {');
    check('nobody knows whether the screen locks with a broken config', !idleReadable());

    // A user config whose root is not a plain object is corrupt for reads and
    // writes alike: a property set on an array root vanishes in JSON.stringify.
    for (const root of ['[1, 2]', 'null', '7']) {
        GLib.file_set_contents(userPath, root);
        check(`a ${root} root reads as corrupt`, readConfig() === 'corrupt' && activeConfig() === 'corrupt');
        check(`a ${root} root refuses a shell write`, patchShell({ transparency: 0.3 }) === false);
        const [, b] = GLib.file_get_contents(userPath);
        check(`a ${root} root is left as it was`, new TextDecoder().decode(b) === root);
    }
    GLib.unlink(userPath);
    GLib.rmdir(`${dir}/user`);
}
GLib.unlink(fallback);

// $WORKSPACE_CONFIG names a missing file and the XDG user config is in use:
// an edit to that file while a Settings write is in flight must not be lost
// behind the new override. The write refuses; nothing is created.
{
    const xdgDir = `${dir}/xdg/workspace`;
    const xdgPath = `${xdgDir}/config.json`;
    GLib.mkdir_with_parents(xdgDir, 0o755);
    GLib.file_set_contents(xdgPath, '{ "shell": { "transparency": 0.5 } }');
    check('the XDG config is the one in use', shellConfig().transparency === 0.5);
    const raced = mutateConfig((cfg) => {
        cfg.x = 1;
        GLib.file_set_contents(xdgPath, '{ "shell": { "transparency": 0.6 }, "edited": true }');
    });
    check('an edit to the fallback during a write refuses it', raced === false);
    check('no override was created over the edit', !GLib.file_test(userPath, GLib.FileTest.EXISTS));
    check('a write with no race goes through', mutateConfig((cfg) => { cfg.y = 1; }) === true);
    const [, b] = GLib.file_get_contents(userPath);
    const w = JSON.parse(new TextDecoder().decode(b));
    check('it is seeded from the edited fallback', w.edited === true && w.y === 1);
    GLib.unlink(userPath);
    GLib.unlink(xdgPath);
    GLib.rmdir(xdgDir);
    GLib.rmdir(`${dir}/xdg`);
    GLib.rmdir(`${dir}/user`);
}
GLib.rmdir(`${dir}/root/config`);
GLib.rmdir(`${dir}/root`);
GLib.rmdir(dir);

if (failures) {
    print(`${failures} failure(s)`);
    System.exit(1);
}
print('active-config: all checks passed');
