// Builds every Settings page with a good config, one with wrong types and one that
// does not parse. A page must open in all three: a missing import shows up here.
//
//   python3 -B m0/the-settings/tests/private-buses.py --broadway gjs -m m0/the-settings/tests/pages-build.test.gjs
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import System from 'system';
import { privateBuses } from './private-buses.js';
import { PAGES } from '../pages/index.js';

privateBuses();
const root = GLib.getenv('WORKSPACE_TEST_ROOT');
if (GLib.get_user_config_dir() !== `${root}/xdg_config_home`) throw new Error('Expected the private Settings fixture');
const config = `${root}/xdg_config_home/theshell/config.json`;
GLib.mkdir_with_parents(GLib.path_get_dirname(config), 0o755);
Gtk.init();

const CONFIGS = {
    good: '{"bars": []}',
    'wrong types': JSON.stringify(Object.fromEntries(['shell', 'layout', 'bars', 'input', 'wallpaper', 'search', 'labs', 'voice', 'voiceMemory',
        'agent', 'agentWorkspaces', 'notifications', 'gamepad', 'nightLight', 'idle', 'screenshots', 'hotCorner', 'keybindings', 'animations', 'startup']
        .map((key, i) => [key, ['text', 7, ['list']][i % 3]]))),
    broken: '{ "bars": ',
};
const failures = [];
const settle = () => { for (let i = 0; i < 40 && GLib.MainContext.default().iteration(false); i++); };

for (const [name, text] of Object.entries(CONFIGS)) {
    GLib.file_set_contents(config, text);
    for (const meta of PAGES) {
        const teardowns = [];
        const win = new Gtk.Window();
        const ctx = {
            getWindow: () => win, oops: () => {}, onTeardown: (fn) => teardowns.push(fn),
            hasPage: () => true, hasRow: () => false, openPage: () => {}, labsChanged: () => {},
        };
        try {
            const { default: page } = await meta.load();
            const widget = page.build(ctx);
            if (!(widget instanceof Gtk.Widget)) throw new Error('build() gave no widget');
            win.set_child(widget);
            settle();
        } catch (e) {
            failures.push(`${meta.id}, ${name} config: ${e.message}\n${e.stack}`);
        }
        for (const fn of teardowns) {
            try { fn(); } catch (e) { failures.push(`${meta.id}, ${name} config, closing: ${e.message}`); }
        }
        win.destroy();
    }
}

// The switch goes back once when nothing can be saved, and asks once.
{
    const { default: page } = await import('../pages/search.js');
    let asked = 0;
    const widget = page.build({ getWindow: () => null, oops: () => { asked++; }, onTeardown: () => {} });
    const find = (w) => {
        if (w instanceof Gtk.Switch) return w;
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            const hit = find(c);
            if (hit) return hit;
        }
        return null;
    };
    const sw = find(widget);
    const was = sw.active;
    sw.set_active(!was); // as a click does it
    if (sw.active !== was || asked !== 1) failures.push(`search: a switch that could not be saved asked ${asked} times and is ${sw.active}`);
}

// Another page comes up while the shortcut page waits for a key. Coming back shows its buttons.
{
    GLib.file_set_contents(config, CONFIGS.good);
    const { buildShortcuts } = await import('../pages/shortcuts.js');
    const teardowns = [];
    const { widget, refresh } = buildShortcuts({ getWindow: () => null, oops: () => {}, onTeardown: (fn) => teardowns.push(fn) }, () => {});
    const stack = new Gtk.Stack();
    stack.add_named(widget, 'shortcuts');
    stack.add_named(new Gtk.Label({ label: 'other' }), 'other');
    const win = new Gtk.Window({ child: stack });
    win.present();
    refresh();
    const press = (text) => {
        const find = (w) => {
            if (w instanceof Gtk.Button && w.label === text && w.get_mapped()) return w;
            for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
                const hit = find(c);
                if (hit) return hit;
            }
            return null;
        };
        const b = find(widget);
        b?.emit('clicked');
        settle();
        return b !== null;
    };
    settle();
    if (!press('Add shortcut…') || !press('Record shortcut')) failures.push('shortcuts: no button to record a key');
    if (press('Save')) failures.push('shortcuts: the form shows while the page waits for a key');
    stack.set_visible_child_name('other');
    settle();
    stack.set_visible_child_name('shortcuts');
    settle();
    if (!press('Cancel') || !press('Add shortcut…')) failures.push('shortcuts: the page is empty after another page was open');
    for (const fn of teardowns) fn();
    win.destroy();
    // Collected here, because GTK complains about widgets that go at the exit.
    settle();
    System.gc();
    settle();
}

if (failures.length) printerr(failures.join('\n'));
else print(`pages-build: ${PAGES.length} pages open with ${Object.keys(CONFIGS).length} configs`);
System.exit(failures.length ? 1 : 0);
