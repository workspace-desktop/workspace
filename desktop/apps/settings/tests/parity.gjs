// The changes of tests/parity.rs, made by using the pages of the old Settings.
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';

import { privateBuses } from '../../../workspace-settings/tests/private-buses.js';

privateBuses();
Gtk.init();

const wait = (ms) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT_IDLE, ms, () => {
    done();
    return GLib.SOURCE_REMOVE;
}));

function* below(widget) {
    for (let w = widget.get_first_child(); w; w = w.get_next_sibling()) {
        yield w;
        yield* below(w);
    }
}
const find = (widget, test) => {
    for (const w of below(widget)) if (test(w)) return w;
    return null;
};
const label = (widget, text) => find(widget, (w) => w instanceof Gtk.Label && w.label === text);

// The control in the row that says `title`.
function control(widget, title, type) {
    for (let at = label(widget, title); at && at !== widget; at = at.get_parent()) {
        const found = find(at, (w) => w instanceof type);
        if (found) return found;
    }
    throw new Error(`No ${type.name} for "${title}"`);
}

async function until(test, what) {
    const end = GLib.get_monotonic_time() + 10 * GLib.USEC_PER_SEC;
    let found;
    while (!(found = test())) {
        if (GLib.get_monotonic_time() > end) throw new Error(`Not there: ${what}`);
        await wait(20);
    }
    return found;
}

const teardowns = [];
const win = new Gtk.Window({ default_width: 900, default_height: 900 });
const ctx = {
    getWindow: () => win, oops: (m) => printerr(`old app: ${m}`), onTeardown: (f) => teardowns.push(f),
    hasPage: () => true, hasRow: () => false, openPage: () => {}, labsChanged: () => {},
};

async function open(name, last) {
    const { default: page } = await import(`../../../workspace-settings/pages/${name}.js`);
    const widget = page.build(ctx);
    win.set_child(widget);
    win.present();
    await until(() => label(widget, last), `"${last}" on ${name}`);
    await wait(500);
    return widget;
}

// Each change is saved before the next one, as when a person makes them.
async function change(what) {
    what();
    await wait(500);
}

const appearance = await open('appearance', 'Intro');
const on = (title) => control(appearance, title, Gtk.Switch);
const tooltip = (text, type) => find(appearance, (w) => w instanceof type && w.tooltip_text === text);
await change(() => tooltip('Red', Gtk.Button).emit('clicked'));
await change(() => {
    let card = label(appearance, 'Meadow');
    while (!(card instanceof Gtk.Button)) card = card.get_parent();
    card.emit('clicked');
});
const keep = await until(() => Gtk.Window.list_toplevels()
    .filter((w) => w !== win)
    .map((w) => find(w, (b) => b instanceof Gtk.Button && b.label === 'Keep'))
    .find(Boolean), 'the question of the theme');
await change(() => keep.emit('clicked'));
await change(() => control(appearance, 'Transparency', Gtk.Scale).set_value(35));
await change(() => control(appearance, 'Blur strength', Gtk.Scale).set_value(7));
await change(() => { on('Blur').active = false; });
await change(() => { on('Apply appearance to apps').active = false; });
await change(() => { on('Style GTK apps').active = true; });
await change(() => control(appearance, 'Rounded corners', Gtk.SpinButton).set_value(6));
await change(() => { on('Animate windows').active = false; });
await change(() => { control(appearance, 'Motion curve', Gtk.DropDown).selected = 2; });
await change(() => { control(appearance, 'Play', Gtk.DropDown).selected = 2; });
await change(() => { on('Show desktop icons').active = true; });
await change(() => { on('Use stacks').active = true; });
await change(() => {
    const child = tooltip('No picture, only a color', Gtk.FlowBoxChild);
    child.get_parent().emit('child-activated', child);
});

const bars = await open('bars', 'Widgets');
const pick = (title, n) => change(() => { control(bars, title, Gtk.DropDown).selected = n; });
await change(() => { control(bars, 'Enabled', Gtk.Switch).active = false; });
await pick('Edge', 1);
await pick('Mode', 1);
await change(() => control(bars, 'Rounded corners', Gtk.SpinButton).set_value(6));
await change(() => control(bars, 'Thickness', Gtk.SpinButton).set_value(40));
await change(() => { control(bars, 'Transparency', Gtk.DropDown).selected = 1; });
await change(() => control(bars, 'Transparency', Gtk.Scale).set_value(35));
await pick('Blur', 2);

const notifications = await open('notifications', 'Notification sounds');
await change(() => { control(notifications, 'Notification sounds', Gtk.Switch).active = false; });
await change(() => { control(notifications, 'Warn me when memory is almost full', Gtk.Switch).active = false; });

for (const teardown of teardowns) teardown();
await wait(300);
