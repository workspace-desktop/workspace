// Headless check of the config fallback the settings pages read and write
// through (lib/widgets.js): with no user config, a fallback file that exists
// but does not parse reads as 'corrupt', and writes refuse instead of seeding
// a user config from the next file down.
//
//   dbus-run-session -- gjs -m m0/the-settings/tests/active-config.test.js
import GLib from 'gi://GLib';
import System from 'system';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const dir = GLib.dir_make_tmp('theshell-active-config-XXXXXX');
const userPath = `${dir}/user/config.json`;
const fallback = `${dir}/root/config/config.default.json`;
GLib.mkdir_with_parents(`${dir}/root/config`, 0o755);
GLib.setenv('THESHELL_CONFIG', userPath, true);
// A missing $THESHELL_CONFIG falls through to the XDG user config, so point
// that at an empty place too (before anything asks GLib, which caches it).
GLib.setenv('XDG_CONFIG_HOME', `${dir}/xdg`, true);
GLib.setenv('THESHELL_ROOT', `${dir}/root`, true);
// The module reads both variables once, at import.
const { activeConfig, defaultConfig, inputConfig, mutateConfig, patchShell, readConfig, shellConfig } = await import('../lib/widgets.js');

if (GLib.file_test('/etc/xdg/theshell/config.json', GLib.FileTest.EXISTS)) {
    print('skip - /etc/xdg/theshell/config.json exists on this machine and comes first');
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
GLib.rmdir(`${dir}/root/config`);
GLib.rmdir(`${dir}/root`);
GLib.rmdir(dir);

if (failures) {
    print(`${failures} failure(s)`);
    System.exit(1);
}
print('active-config: all checks passed');
