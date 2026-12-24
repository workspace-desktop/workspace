// Real pointer, touch and key events on real lists.
// Run with desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-theme/tests/clicks.test.gjs
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import system from 'system';
import { holdClicks } from '../clicks.js';
import { browser } from './broadway-browser.js';

const wait = (ms) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { done(); return false; }));
const PRESS = 3, RELEASE = 4, MOVE = 2, ENTER = 0, KEY_DOWN = 7, KEY_UP = 8, TOUCH = 5, SIZE = 12;
const BUTTON1 = 1 << 8;
const HOLDS = [30, 500, 1200];
const ROW = 60; // the height of one item
const X = 100;

if (Gtk.check_version(4, 20, 0)) {
    // Lists in older versions lose the clicks of the browser that this test plays.
    print('SKIP: clicks.test.gjs needs GTK 4.20');
    system.exit(0);
}
Gtk.init();
let send, window, heard = [], failed = 0;
const check = (name, got, want) => {
    const ok = JSON.stringify(got) === JSON.stringify(want);
    if (!ok) failed++;
    print(`${ok ? 'ok' : 'FAILED'} - ${name}${ok ? '' : `: got ${JSON.stringify(got)}, expected ${JSON.stringify(want)}`}`);
};
const SURFACE = 1;
const pos = (y, x = X) => [x, y, x, y];
const middle = (i) => i * ROW + ROW / 2;
const move = (y, state = 0, x = X) => send(MOVE, SURFACE, SURFACE, ...pos(y, x), state);
const down = (y, x = X) => send(PRESS, SURFACE, SURFACE, ...pos(y, x), BUTTON1, 1);
const up = (y, x = X) => send(RELEASE, SURFACE, SURFACE, ...pos(y, x), 0, 1);
const touch = (kind, y) => send(TOUCH, kind, SURFACE, 7, 1, ...pos(y), 0);
/** What the list reported while `act` ran. */
async function during(act) {
    await wait(450); // past the double-click time, so the last click does not count
    heard = [];
    await act();
    await wait(60);
    return heard;
}
const click = (i, hold = 30, x = X) => during(async () => {
    move(middle(i), 0, x); down(middle(i), x); await wait(hold); up(middle(i), x);
});
const twice = (i) => during(async () => {
    move(middle(i));
    for (let n = 0; n < 2; n++) { down(middle(i)); await wait(30); up(middle(i)); await wait(50); }
});
// Two items in a row, so close together that GTK counts a double click.
const neighbours = (i) => during(async () => {
    for (const y of [(i + 1) * ROW - 2, (i + 1) * ROW + 2]) { move(y); down(y); await wait(30); up(y); await wait(50); }
});
const dragOff = (from, to) => during(async () => {
    move(middle(from)); down(middle(from)); await wait(60);
    for (let y = middle(from); y <= middle(to); y += 10) { move(y, BUTTON1); await wait(5); }
    up(middle(to));
});
const swipe = (from, to) => during(async () => {
    touch(0, middle(from)); await wait(40);
    for (let y = middle(from); y >= middle(to); y -= 10) { touch(1, y); await wait(10); }
    touch(2, middle(to)); await wait(300);
});
const tap = (i, hold) => during(async () => { touch(0, middle(i)); await wait(hold); touch(2, middle(i)); });
const key = (sym) => during(async () => { send(KEY_DOWN, sym, 0); await wait(20); send(KEY_UP, sym, 0); });

const label = (text) => new Gtk.Label({ label: text, height_request: ROW });
const item = (Type, i) => new Type({ child: label(`Item ${i}`), css_classes: ['item'] });
const KINDS = {
    ListBox: () => {
        const list = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.NONE });
        for (let i = 0; i < 40; i++) list.append(item(Gtk.ListBoxRow, i));
        list.connect('row-activated', (_l, row) => heard.push(row.get_index()));
        return list;
    },
    'ListBox that selects': () => {
        const list = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.SINGLE });
        for (let i = 0; i < 40; i++) list.append(item(Gtk.ListBoxRow, i));
        list.connect('row-selected', (_l, row) => heard.push(row?.get_index()));
        return list;
    },
    FlowBox: () => {
        const list = new Gtk.FlowBox({ selection_mode: Gtk.SelectionMode.NONE, max_children_per_line: 1 });
        for (let i = 0; i < 40; i++) list.append(item(Gtk.FlowBoxChild, i));
        list.connect('child-activated', (_l, child) => heard.push(child.get_index()));
        return list;
    },
    ListView: () => {
        const factory = new Gtk.SignalListItemFactory();
        factory.connect('setup', (_f, row) => row.set_child(label('')));
        const model = new Gtk.NoSelection({ model: Gtk.StringList.new(Array(40).fill('item')) });
        const list = new Gtk.ListView({ model, factory, single_click_activate: true });
        list.connect('activate', (_l, i) => heard.push(i));
        return list;
    },
};
async function show(list, held = true) {
    if (held) holdClicks(Gtk, list);
    window.set_child(new Gtk.ScrolledWindow({ child: list, kinetic_scrolling: true, overlay_scrolling: true }));
    for (let i = 0; i < 100 && !list.get_height(); i++) await wait(20);
    if (!list.get_height()) throw new Error('GTK did not place the list');
}

async function main() {
    const css = new Gtk.CssProvider();
    css.load_from_string(`* { padding: 0; margin: 0; border: none; min-height: 0; } window { box-shadow: none; }`);
    window = new Gtk.Window({ default_width: 200, default_height: ROW * 8, decorated: false });
    Gtk.StyleContext.add_provider_for_display(window.get_display(), css, 1000);
    window.present();
    await wait(300);
    send = await browser();
    send(SIZE, 800, 600, 1);
    send(ENTER, SURFACE, SURFACE, ...pos(10), 0, 0);
    await wait(200);

    // GTK without the shared function. The day this reports slow clicks, it can go.
    await show(KINDS.ListBox(), false);
    check('GTK alone: a quick click opens a row', await click(2), [2]);
    if ((await click(3, 500)).length) print('note - GTK now keeps a slow click by itself');

    for (const [name, make] of Object.entries(KINDS)) {
        await show(make());
        for (const [n, hold] of HOLDS.entries())
            check(`${name}: a click of ${hold / 1000} s opens the item once`, await click(n + 1, hold), [n + 1]);
        check(`${name}: dragged off, it opens nothing`, await dragOff(1, 4), []);
        check(`${name}: a double click opens it once`, await twice(5), [5]);
        check(`${name}: two quick clicks on neighbours open both`, await neighbours(3), [3, 4]);
        check(`${name}: a slow tap opens it`, await tap(6, 500), [6]);
        check(`${name}: a scroll by touch opens nothing`, await swipe(6, 1), []);
        check(`${name}: the touch did scroll`, window.get_child().get_vadjustment().get_value() > ROW, true);
    }

    const list = KINDS.ListBox();
    await show(list);
    const row = (i) => list.get_row_at_index(i);
    row(2).set_sensitive(false);
    check('a disabled row opens nothing', await click(2, 500), []);
    row(3).set_activatable(false);
    check('a row that cannot open stays shut', await click(3, 500), []);
    const inner = new Gtk.Button({ label: 'Remove', height_request: ROW });
    inner.connect('clicked', () => heard.push('button'));
    row(4).set_child(inner);
    check('a button inside a row takes the click alone', await click(4, 500), ['button']);
    row(6).grab_focus();
    check('Enter opens the focused row', await key(0xff0d), [6]);
    await key(0xff54);
    check('Down moves on', list.get_focus_child()?.get_index(), 7);

    // Widgets keep what a list stores on them, through any number of collections.
    const keeps = new Gtk.ListBox();
    (() => { for (let i = 0; i < 50; i++) { const r = new Gtk.ListBoxRow(); r._app = { i }; keeps.append(r); } })();
    // And a list nobody needs any more goes away with its gesture.
    const gone = (() => {
        const old = KINDS.FlowBox();
        holdClicks(Gtk, old);
        return new WeakRef(old);
    })();
    for (let i = 0; i < 5; i++) { system.gc(); await wait(20); }
    let kept = 0;
    for (let i = 0; i < 50; i++) kept += keeps.get_row_at_index(i)._app?.i === i;
    check('rows keep their data after a garbage collection', kept, 50);
    check('a dropped list is freed', gone.deref() === undefined, true);
}

const loop = new GLib.MainLoop(null, false);
main().catch((e) => { failed++; print(`FAILED - ${e}\n${e.stack}`); }).finally(() => loop.quit());
await loop.runAsync();
window?.destroy();
system.exit(failed ? 1 : 0);
