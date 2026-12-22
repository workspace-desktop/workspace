// gjs -m m0/the-search/tests/session.test.gjs
//
// The launcher runs a result through SearchSession. That must keep the
// question before log out, restart and power off, and still flip switches.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { prepareActions } from '../providers.js';
import { SearchSession } from '../session.js';

let failures = 0;
const check = (name, ok, detail) => {
    print(`${ok ? 'ok' : 'FAIL'} - ${name}${ok ? '' : `: ${JSON.stringify(detail)}`}`);
    if (!ok) failures++;
};

const here = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const data = JSON.parse(new TextDecoder().decode(GLib.file_get_contents(`${here}/../data/actions.json`)[1]));

function launcher(answer) {
    const called = [];
    let dark = 'default';
    const s = new SearchSession({ GLib, Gio }, { surface: 'launcher', root: `${here}/../..` });
    s._data = {
        actions: prepareActions(data),
        backend: {
            async call(bus, name, path, iface, method) { called.push(method); return method === 'Confirm' ? [answer] : []; },
            async gsettingsGet() { return dark; },
            async setDarkStyle(on) { dark = on ? 'prefer-dark' : 'default'; return true; },
        },
    };
    return { s, called };
}

const loop = new GLib.MainLoop(null, false);
(async () => {
    for (const [id, method] of [['logout', 'Quit'], ['restart', 'Reboot'], ['power-off', 'PowerOff']]) {
        const no = launcher('cancel');
        const r = await no.s.runAction({ action: id });
        check(`${id} asks and stops at "no"`, !r.ok && r.cancelled && no.called.join() === 'Confirm', no.called);
        const yes = launcher('confirm');
        const done = await yes.s.runAction({ action: id });
        check(`${id} runs after "yes"`, done.ok && yes.called.join() === `Confirm,${method}`, yes.called);
    }
    const { s } = launcher('cancel');
    const r = await s.runAction({ action: 'dark-style' });
    check('a switch flips and the row knows its new state', r.ok && r.state === true && s.toggleState('dark-style') === true, r);
    // A slow read that started before the switch must not bring the old state back.
    let answer;
    s._data.backend.gsettingsGet = () => new Promise((resolve) => { answer = resolve; });
    s._states.clear();
    s.toggleState('dark-style');
    const slow = answer;
    s._data.backend.gsettingsGet = async () => 'default';
    const flip = await s.runAction({ action: 'dark-style' });
    slow('default');
    await new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 20, () => { resolve(); return GLib.SOURCE_REMOVE; }));
    check('an answer from before the switch is dropped', flip.ok && s.toggleState('dark-style') === flip.state && flip.state === true, flip);
})().catch((e) => check('no error', false, `${e}\n${e.stack}`)).finally(() => loop.quit());
loop.run();
System.exit(failures ? 1 : 0);
