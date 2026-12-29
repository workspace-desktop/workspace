// Runs one search action for the Core, which starts this short-lived process
// from the overview for the actions it does not run itself (actions.js
// coreOwns). It needs no Core bus access: GSettings, the notification
// daemon, nmcli, bluetoothctl and logind only.
//
//   gjs -m run-action.js --state             print the toggles' states as JSON
//   gjs -m run-action.js <toggle> on|off     dark-style night-light dnd wifi bluetooth
//   gjs -m run-action.js media play|pause|next|previous
//   gjs -m run-action.js brightness <0 to 100>|up|down
//                                            both print "none" with nothing to control
//   gjs -m run-action.js suspend|restart|power-off
//                                            print the question that comes first, as
//                                            JSON { body, blocked }. {} when there is
//                                            nothing left to do: it sleeps at once when
//                                            nothing speaks against it.
//   gjs -m run-action.js suspend|restart|power-off --confirmed|--anyway
//
// The Core passes --confirmed only after the user said yes on its system prompt, and
// --anyway when that question said that an app blocks it. Unknown ids exit 2.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';

import { HELPER_TOGGLES, controlMedia, readToggle, setBrightness, setToggle } from './actions.js';
import { gioBackend } from './actions-gio.js';
import { POWER_IDS, powerQuestion, runPower } from './power.js';

const backend = gioBackend({ GLib, Gio });
const [id, arg] = ARGV;

async function main() {
    if (id === '--state') {
        const states = await Promise.all(HELPER_TOGGLES.map((t) => readToggle(backend, t)));
        const out = {};
        HELPER_TOGGLES.forEach((t, i) => {
            if (typeof states[i] === 'boolean') out[t] = states[i];
        });
        print(JSON.stringify(out));
        return 0;
    }
    if (HELPER_TOGGLES.includes(id) && arg === 'toggle') {
        const on = await readToggle(backend, id);
        return typeof on === 'boolean' && await setToggle(backend, id, !on) ? 0 : 1;
    }
    if (HELPER_TOGGLES.includes(id) && (arg === 'on' || arg === 'off')) {
        return (await setToggle(backend, id, arg === 'on')) ? 0 : 1;
    }
    if ((id === 'media' || id === 'brightness') && arg) {
        const done = await (id === 'media' ? controlMedia : setBrightness)(backend, arg);
        if (done === undefined) print('none');
        return done ? 0 : 1;
    }
    if (POWER_IDS.includes(id) && arg === undefined) {
        const question = await powerQuestion(backend, id);
        if (!question) await runPower(backend, id, { confirmed: true });
        print(JSON.stringify(question ?? {}));
        return 0;
    }
    if (POWER_IDS.includes(id) && (arg === '--confirmed' || arg === '--anyway'))
        return (await runPower(backend, id, { confirmed: true, skip: arg === '--anyway' })).ok ? 0 : 1;
    printerr(`run-action: unknown action ${id ?? ''}`);
    return 2;
}

const loop = GLib.MainLoop.new(null, false);
let code = 1;
main().then((c) => { code = c; }, (e) => printerr(`run-action: ${e.message}`)).finally(() => loop.quit());
loop.run();
System.exit(code);
