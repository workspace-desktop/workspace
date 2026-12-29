// The search field in the real Settings window.
//   python3 -B desktop/workspace-settings/tests/private-buses.py --broadway \
//     gjs -m desktop/workspace-settings/tests/search-field.test.gjs

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import System from 'system';

import { privateBuses } from './private-buses.js';

privateBuses();

let failures = 0;
const check = (name, ok, detail = '') => {
    print(`${ok ? 'PASS' : 'FAIL'}  ${name}${ok || !detail ? '' : `  (${detail})`}`);
    if (!ok) failures++;
};
const wait = (ms) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    done();
    return GLib.SOURCE_REMOVE;
}));
const until = async (test) => {
    for (let i = 0; i < 400; i++) {
        const got = test();
        if (got) return got;
        await wait(50);
    }
    return null;
};
function* below(widget) {
    for (let w = widget.get_first_child(); w; w = w.get_next_sibling()) {
        yield w;
        yield* below(w);
    }
}
const labels = (widget) => [...below(widget)].filter((w) => w instanceof Gtk.Label).map((w) => w.label);

async function run() {
    const win = await until(() => Gtk.Window.list_toplevels().find((w) => w.has_css_class('workspace-settings')));
    const all = [...below(win)];
    const search = all.find((w) => w instanceof Gtk.SearchEntry);
    const [nav, results] = ['navigation-sidebar', 'settings-search-results'].map((c) => all.find((w) => w instanceof Gtk.ListBox && w.has_css_class(c)));
    const rows = (list) => [...below(list)].filter((w) => w instanceof Gtk.ListBoxRow && w.get_child_visible()).map((w) => labels(w));
    const page = () => labels(nav.get_selected_row())[0];

    search.set_text('scale');
    const found = await until(() => rows(results).length && rows(results));
    check('"scale" lists the Scale setting of Displays first', `${found?.[0]}` === 'Scale,Displays', JSON.stringify(found));
    check('the pages with a fitting setting stay in the list', rows(nav).some(([title]) => title === 'Displays'), JSON.stringify(rows(nav)));

    nav.select_row(nav.get_row_at_index(0));
    search.set_text('currency');
    search.emit('activate');
    check('Enter opens the page of the best setting', page() === 'Search', page());

    // Notifications has "Notification sounds" and comes first in the list on the left.
    search.set_text('sound');
    search.emit('activate');
    check('a page of that name comes before a setting', page() === 'Sound', page());

    search.set_text('bluetooth');
    check('a setting with the name of its page is not listed again', await until(() => rows(nav).some(([title]) => title === 'Bluetooth')
        && !rows(results).some(([setting, on]) => setting === on)), JSON.stringify(rows(results)));

    search.set_text('qqq');
    check('a word that is nowhere lists nothing', await until(() => !results.get_visible() && !rows(nav).length));
}

let ended = false;
run().then(() => { ended = true; }, (e) => print(`${e}\n${e.stack}`)).finally(() => {
    const app = Gio.Application.get_default();
    if (app?.get_is_registered()) app.quit();
    else System.exit(1);
});
await import('../settings.js');   // Runs the app until it quits.
check('the test ran to its end', ended);
print(failures ? `${failures} failed` : 'all passed');
System.exit(failures ? 1 : 0);
