// gjs -m desktop/workspace-search/tests/session.test.gjs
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
            async call(bus, name, path, iface, method) { if (!/^(Can|List)/.test(method)) called.push(method); return method === 'Confirm' ? [answer] : []; },
            async gsettingsGet() { return dark; },
            async setDarkStyle(on) { dark = on ? 'prefer-dark' : 'default'; return true; },
        },
    };
    return { s, called };
}

// Rates that arrive after the first search reach the front end. In a process of
// its own, with its own folders and a download that only writes a file.
async function rates(tmp) {
    const s = new SearchSession({ GLib, Gio }, { root: `${tmp}/shell` });
    const sums = () => s.query('100 eur in usd', []).filter((g) => g.kind === 'calculator').length;
    let before;
    const after = await new Promise((resolve) => {
        s.onRates = () => resolve(sums());
        s.refresh();
        before = sums();
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 20000, () => { resolve(null); return GLib.SOURCE_REMOVE; });
    });
    check('a search is asked again when the first rates arrive', before === 0 && after === 1, [before, after]);
}
function ratesInOwnFolders() {
    const tmp = GLib.dir_make_tmp('workspace-checkout-session-XXXXXX');
    const run = (argv, env = null) => GLib.spawn_sync(null, argv, env, GLib.SpawnFlags.SEARCH_PATH, null);
    for (const d of ['cache/workspace', 'config', 'shell/workspace-search', 'shell/workspace-settings']) GLib.mkdir_with_parents(`${tmp}/${d}`, 0o700);
    run(['cp', '-r', '--', `${here}/../data`, `${tmp}/shell/workspace-search/data`]);
    GLib.file_set_contents(`${tmp}/shell/workspace-settings/search-index.json`, '{}');
    GLib.file_set_contents(`${tmp}/config.json`, '{"search":{"currency":true}}');
    GLib.file_set_contents(`${tmp}/shell/workspace-search/fetch-rates.js`, `import GLib from 'gi://GLib';
GLib.file_set_contents('${tmp}/cache/workspace/ecb-rates.txt', ['workspace-ecb-rates 1', 'date 2026-12-22', 'USD 1.25', ''].join(String.fromCharCode(10)));
`);
    let env = GLib.get_environ();
    for (const [k, v] of [['XDG_CACHE_HOME', `${tmp}/cache`], ['XDG_CONFIG_HOME', `${tmp}/config`], ['WORKSPACE_CONFIG', `${tmp}/config.json`]])
        env = GLib.environ_setenv(env, k, v, true);
    const [, out, err] = run(['gjs', '-m', GLib.filename_from_uri(import.meta.url)[0], 'rates', tmp], env);
    run(['rm', '-rf', '--', tmp]);
    const text = new TextDecoder().decode(out).trim();
    check('the check of the rates ran', text.startsWith('ok - '), `${text}\n${new TextDecoder().decode(err)}`);
}

const loop = new GLib.MainLoop(null, false);
const [mode, dir] = System.programArgs;
(async () => {
    if (mode === 'rates') return rates(dir);
    ratesInOwnFolders();
    for (const [id, method] of [['logout', 'Quit'], ['restart', 'Reboot'], ['power-off', 'PowerOff']]) {
        const no = launcher('cancel');
        const r = await no.s.runAction({ action: id });
        check(`${id} asks and stops at "no"`, !r.ok && r.cancelled && no.called.join() === 'Confirm', no.called);
        const yes = launcher('confirm');
        const done = await yes.s.runAction({ action: id });
        check(`${id} runs after "yes"`, done.ok && yes.called.join() === `Confirm,${method}`, yes.called);
    }
    const { s } = launcher('cancel');
    const told = [];
    s.onToggleState = (id, on) => told.push(`${id} ${on}`);
    const r = await s.runAction({ action: 'dark-style' });
    check('the list hears about the new state', told.join() === 'dark-style true', told);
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
