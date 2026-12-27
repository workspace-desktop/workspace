// Builds every Settings page with a good config, one with wrong types and one that
// does not parse. A page must open in all three: a missing import shows up here,
// also one that only code after the opening needs. GJS writes errors in callbacks to
// stderr and goes on, so the test runs in a child and its parent reads them.
//
//   python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-settings/tests/pages-build.test.gjs
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';
import { privateBuses } from './private-buses.js';
import { PAGES } from '../pages/index.js';

const CHILD = 'WORKSPACE_PAGES_BUILD_CHILD';
if (!GLib.getenv(CHILD)) {
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDERR_PIPE });
    launcher.setenv(CHILD, '1', true);
    const child = launcher.spawnv(['gjs', '-m', GLib.filename_from_uri(import.meta.url)[0]]);
    const err = child.communicate_utf8(null, null)[2] ?? '';
    printerr(err);
    // A missing service is expected here, a mistake in the code is not.
    const bugs = err.match(/^.*(TypeError|ReferenceError|SyntaxError|RangeError|failed to load).*$/gm) ?? [];
    if (bugs.length) printerr(`pages-build: ${bugs.length} errors after a page opened, the first: ${bugs[0]}`);
    System.exit(child.get_if_exited() && child.get_exit_status() === 0 && !bugs.length ? 0 : 1);
}
privateBuses();
const root = GLib.getenv('WORKSPACE_TEST_ROOT');
const DESKTOP = GLib.build_filenamev([GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]), '..', '..']);
if (GLib.get_user_config_dir() !== `${root}/xdg_config_home`) throw new Error('Expected the private Settings fixture');
const config = `${root}/xdg_config_home/workspace/config.json`;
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
const wait = (ms) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT_IDLE, ms, () => {
    done();
    return GLib.SOURCE_REMOVE;
}));
// Not with settle(): a page's own promises go on only while this one waits.
const until = async (ready, ms) => {
    const end = GLib.get_monotonic_time() + ms * 1000;
    while (!ready() && GLib.get_monotonic_time() < end) await wait(5);
    return ready();
};
// Appearance puts its groups in one by one once it shows. This one is its last.
const LAST = { appearance: 'Intro' };
const children = (w) => {
    const all = [];
    for (let c = w.get_first_child(); c; c = c.get_next_sibling()) all.push(c);
    return all;
};
const hasLabel = (w, text) => w instanceof Gtk.Label && w.label === text || children(w).some((c) => hasLabel(c, text));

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
            win.present();
            if (!await until(() => widget.get_mapped(), 2000)) throw new Error('it does not show');
            const last = LAST[meta.id];
            if (last && !await until(() => hasLabel(widget, last), 10000)) throw new Error(`no "${last}" after it opened`);
            await wait(40);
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

// The same for a list of choices. GTK reports the choice that is put back once more.
{
    const { comboRow } = await import('../lib/widgets.js');
    let asked = 0;
    const { _dropdown: dd } = comboRow('One', null, ['a', 'b'], 0, (i) => { if (++asked < 9) dd.set_selected(1 - i); });
    dd.set_selected(1);
    if (dd.get_selected() !== 0 || asked !== 1) failures.push(`a choice that could not be saved asked ${asked} times and is ${dd.get_selected()}`);
}

// Appearance says when the accent comes from the theme, also when the theme changed on another page.
{
    const { default: page } = await PAGES.find((p) => p.id === 'appearance').load();
    const { shellForTheme } = await import('../../workspace-theme/accent.js');
    const shows = (w, text) => w.get_visible() && (w instanceof Gtk.Label && w.label.includes(text) || children(w).some((c) => shows(c, text)));
    const themeButton = (w) => (w.has_css_class('accent-sw-theme') ? w : children(w).map(themeButton).find(Boolean));
    const choose = (file, own) => {
        const [, css] = GLib.file_get_contents(GLib.build_filenamev([DESKTOP, 'config', 'themes', `${file}.css`]));
        GLib.file_set_contents(`${root}/xdg_config_home/workspace/theme.css`, css);
        const cfg = JSON.parse(CONFIGS.good);
        cfg.shell = shellForTheme({ accent: '#e62d42' }, own);
        GLib.file_set_contents(config, JSON.stringify(cfg));
    };
    const accent = () => JSON.parse(new TextDecoder().decode(GLib.file_get_contents(config)[1])).shell.accent;
    choose('workspace', null);
    const teardowns = [];
    const stack = new Gtk.Stack();
    const win = new Gtk.Window({ child: stack });
    const widget = page.build({ getWindow: () => win, oops: () => {}, onTeardown: (fn) => teardowns.push(fn), hasPage: () => true, hasRow: () => false, openPage: () => {}, labsChanged: () => {} });
    stack.add_named(widget, 'appearance');
    stack.add_named(new Gtk.Label({ label: 'other' }), 'other');
    win.present();
    await until(() => hasLabel(widget, LAST.appearance), 10000);
    const note = 'theme set this color';
    if (shows(widget, note) || themeButton(widget).visible) failures.push('appearance: Workspace brings no accent');
    stack.set_visible_child_name('other');
    choose('meadow', '#386bd4');
    stack.set_visible_child_name('appearance');
    await until(() => shows(widget, note), 3000);
    if (!shows(widget, note) || !themeButton(widget).visible || !themeButton(widget).has_css_class('selected'))
        failures.push('appearance: no note about the accent of Meadow after a change on another page');
    // One of the user's own takes its place, and the theme's can be picked again.
    const cfg = JSON.parse(CONFIGS.good);
    cfg.shell = { accent: '#3a944a' };
    GLib.file_set_contents(config, JSON.stringify(cfg));
    stack.set_visible_child_name('other');
    stack.set_visible_child_name('appearance');
    await until(() => !shows(widget, note), 3000);
    if (shows(widget, note) || themeButton(widget).has_css_class('selected')) failures.push('appearance: a picked accent is shown as the one of the theme');
    themeButton(widget).emit('clicked');
    await until(() => accent() === '#386bd4', 5000);
    if (accent() !== '#386bd4') failures.push('appearance: the accent of the theme cannot be picked again');
    teardowns.forEach((fn) => fn());
    win.destroy();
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
