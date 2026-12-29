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
//                                            print what to ask first as a line of JSON,
//                                            { "ask": question }, and go on only after the
//                                            line "yes" on the input. The question is
//                                            empty for a sleep that nothing speaks
//                                            against. When another app blocks it after the
//                                            yes, a second question comes the same way.
//                                            Exits 0 when it is done, the answer was no,
//                                            or the user was told why it did not work.
//
// Unknown ids exit 2.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';

import { HELPER_TOGGLES, controlMedia, readToggle, setBrightness, setToggle } from './actions.js';
import { gioBackend } from './actions-gio.js';
import { POWER_IDS, runPower } from './power.js';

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
        // GLib 2.80 moved it to GioUnix. Not at the top of the file: loop.run() below would
        // then stop every later await.
        const UnixInputStream = (await import('gi://GioUnix').catch(() => null))?.default.InputStream ?? Gio.UnixInputStream;
        const input = new Gio.DataInputStream({ base_stream: new UnixInputStream({ fd: 0 }) });
        const line = () => new Promise((resolve, reject) => {
            input.read_line_async(GLib.PRIORITY_DEFAULT, null, (_s, res) => {
                try {
                    resolve(input.read_line_finish_utf8(res)[0]);
                } catch (e) {
                    reject(e);
                }
            });
        });
        const { ok, cancelled, told } = await runPower(backend, id, {
            confirm: async (question) => {
                print(JSON.stringify({ ask: question }));
                return await line() === 'yes';
            },
        });
        return ok || cancelled || told ? 0 : 1;
    }
    printerr(`run-action: unknown action ${id ?? ''}`);
    return 2;
}

const loop = GLib.MainLoop.new(null, false);
let code = 1;
main().then((c) => { code = c; }, (e) => printerr(`run-action: ${e.message}`)).finally(() => loop.quit());
loop.run();
System.exit(code);
