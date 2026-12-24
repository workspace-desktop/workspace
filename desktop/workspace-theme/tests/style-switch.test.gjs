// The setting is written after the Core's answer, the last of several quick
// changes wins, and the Core never keeps a style that the setting does not have.
// Run: dbus-run-session -- gjs -m desktop/workspace-theme/tests/style-switch.test.gjs
import Gio from 'gi://Gio?version=2.0';
import GLib from 'gi://GLib?version=2.0';
import { changeLook, fadeWallpaper, switchStyle } from '../style-switch.js';

const loop = new GLib.MainLoop(null, false);
let failed = 0;
const check = (name, ok) => { print(`${ok ? 'ok' : 'FAIL'} ${name}`); if (!ok) failed++; };
const wait = ms => new Promise(r => GLib.timeout_add(0, ms, () => { r(); return false; }));

const log = [];
let style = 'default', writable = true, accepts = true;
const settings = {
    get_string: () => style,
    is_writable: () => writable,
    set_string(_, v) { log.push('write ' + v); if (accepts) style = v; return accepts; },
};

async function run() {
    // No Core on the bus: written at once.
    check('without a Core', await switchStyle({ Gio, GLib }, settings, 'prefer-dark') && style === 'prefer-dark');
    style = 'default';
    log.length = 0;
    let delay = 40, coreDark = false;
    const node = Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.workspacedesktop.Core1"><method name="SwitchStyle"><arg type="b" direction="in"/></method><method name="FadeLook"/><method name="FadeWallpaper"/></interface></node>');
    Gio.DBus.session.register_object('/org/workspacedesktop/Core', node.interfaces[0], (_c, _s, _p, _i, method, params, call) => {
        if (method === 'SwitchStyle') coreDark = params.deepUnpack()[0];
        log.push(method === 'SwitchStyle' ? 'core ' + coreDark : method);
        GLib.timeout_add(0, delay, () => { log.push('answer'); call.return_value(null); return false; });
    }, null, null);
    await new Promise(r => Gio.bus_own_name_on_connection(Gio.DBus.session, 'org.workspacedesktop.Core', 0, r, null));

    await switchStyle({ Gio, GLib }, settings, 'prefer-dark');
    check('the Core first, then the setting', log.join() === 'core true,answer,write prefer-dark');
    log.length = 0;
    await switchStyle({ Gio, GLib }, settings, 'prefer-dark');
    check('nothing to do', log.length === 0);

    // On, off, on again before the Core answered.
    style = 'default'; log.length = 0;
    const a = switchStyle({ Gio, GLib }, settings, 'prefer-dark'), b = switchStyle({ Gio, GLib }, settings, 'default');
    await Promise.all([a, b]);
    check('there and back leaves the setting', style === 'default' && !log.some(l => l.startsWith('write')));
    check('and the Core with it', coreDark === false);

    // The same change twice: neither is written before the Core's answer.
    log.length = 0;
    await Promise.all([1, 2].map(() => switchStyle({ Gio, GLib }, settings, 'prefer-dark')));
    check('twice the same waits for the answer', log.join() === 'core true,answer,write prefer-dark');
    style = 'default'; coreDark = false;

    // A locked key, and a write that fails.
    log.length = 0; writable = false;
    check('a locked key', !await switchStyle({ Gio, GLib }, settings, 'prefer-dark') && log.length === 0);
    writable = true; accepts = false;
    check('a failed write', !await switchStyle({ Gio, GLib }, settings, 'prefer-dark'));
    await wait(80);
    check('puts the Core back', coreDark === false);
    log.length = 0;
    check('a failed write in the same style', !await switchStyle({ Gio, GLib }, settings, 'prefer-light'));
    await wait(80);
    check('leaves the Core as it is', coreDark === false);

    // A new accent color.
    log.length = 0;
    check('a color gives the result of the write', await changeLook({ Gio, GLib }, () => { log.push('red'); return false; }) === false);
    check('the copies first, then the color', log.join() === 'FadeLook,answer,red');
    log.length = 0;
    await Promise.all(['red', 'green', 'blue'].map((c) => changeLook({ Gio, GLib }, () => log.push(c))));
    check('only the last of several colors is written', log.filter((l) => /red|green|blue/.test(l)).join() === 'blue');

    log.length = 0;
    await fadeWallpaper({ Gio, GLib });
    check('a late wallpaper waits for the copies', log.join() === 'FadeWallpaper,answer');

    // A Core that does not answer holds nothing up for long.
    accepts = true; delay = 2000;
    const t = GLib.get_monotonic_time();
    await switchStyle({ Gio, GLib }, settings, 'prefer-dark');
    check('a silent Core', style === 'prefer-dark' && GLib.get_monotonic_time() - t < 600000);
}
GLib.idle_add(0, () => { run().catch(e => { logError(e); failed++; }).finally(() => loop.quit()); return false; });
loop.run();
if (failed) imports.system.exit(1);
