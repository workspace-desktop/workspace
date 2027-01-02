// The running Settings gives the window the token of a second start.
//   gjs -m desktop/workspace-settings/tests/activation.test.js

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import system from 'system';

import { passActivationToken } from '../lib/activation.js';

// What GTK sends along with the arguments of a second start.
function given(platformData) {
    const commandLine = new Gio.ApplicationCommandLine({
        platform_data: new GLib.Variant('a{sv}', platformData),
    });
    const ids = [];
    passActivationToken(commandLine, { set_startup_id: (id) => ids.push(id) });
    return JSON.stringify(ids);
}

const cases = [
    ['a token', { 'activation-token': new GLib.Variant('s', 'abc') }, '["abc"]'],
    ['no token', {}, '[]'],
    ['not a string', { 'activation-token': new GLib.Variant('u', 7) }, '[]'],
];
let failed = 0;
for (const [name, data, expected] of cases) {
    const got = given(data);
    if (got === expected) continue;
    failed++;
    printerr(`FAIL ${name}: expected ${expected}, got ${got}`);
}
if (failed) system.exit(1);
print('activation: all checks passed');
