// The title bars of our real windows, measured in every bundled theme: the same height,
// the same title text, and window buttons of 24 px in the same place. The buttons change
// while the windows are open. Each app runs in two processes of its own,
// with half of the themes each.
//
//   python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-settings/tests/title-bars.test.gjs
//
// Set WORKSPACE_SHEETS to a folder to keep pictures of the windows in the default theme.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import System from 'system';
import { privateBuses } from './private-buses.js';
import { LAYOUT_KEY, layoutSettings } from '../../workspace-theme/window-buttons.js';

const DESKTOP = GLib.build_filenamev([GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]), '..', '..']);
const APPS = {
    settings: 'workspace-settings/settings.js',
    setup: 'workspace-setup/setup.js',
    monitor: 'tools/workspace-monitor/monitor.js',
    check: 'tools/workspace-check/check.js',
    placeholder: 'workspace-placeholder/placeholder.js',
    wallpaper: 'workspace-wallpaper/settings.js',
};
const THEMES = ['stock', 'garden', 'workspace', 'nord', 'sunset', 'mono', 'river', 'meadow', 'olive', 'silver'];
// The key's text and the buttons it gives, from the edge of the window inwards.
const LAYOUTS = [
    ['appmenu:close', 'right', ['close']],
    ['appmenu:minimize,maximize,close', 'right', ['close', 'maximize', 'minimize']],
    ['close,minimize,maximize:appmenu', 'left', ['close', 'minimize', 'maximize']],
];
const CHILD = 'WORKSPACE_TITLE_BARS_CHILD';
const MARK = 'MEASURED ';

privateBuses();
const root = GLib.getenv('WORKSPACE_TEST_ROOT');
if (GLib.getenv('GSETTINGS_BACKEND') !== 'memory') throw new Error('Expected the private Settings fixture');

// Runs a generator that yields the time to wait. Two of the apps hold back every
// promise in their process, so the steps in a child cannot be async.
function steps(run) {
    const step = () => {
        const { done, value } = run.next();
        if (!done) GLib.timeout_add(GLib.PRIORITY_DEFAULT, value, () => { step(); return GLib.SOURCE_REMOVE; });
    };
    step();
}
// Without a browser on the test display, GTK takes most of a second to place a change.
function* until(test, ms) {
    const end = GLib.get_monotonic_time() + ms * 1000;
    let got;
    while (!(got = test()) && GLib.get_monotonic_time() < end) yield 50;
    return got;
}

function* below(widget) {
    for (let w = widget.get_first_child(); w; w = w.get_next_sibling()) {
        yield w;
        yield* below(w);
    }
}

const barOf = (win) => [...below(win)].find((w) => w.get_css_name() === 'headerbar');

function measure(bar) {
    const all = [...below(bar)];
    const rect = (w) => {
        const [, r] = w.compute_bounds(bar);
        return { x: r.get_x(), y: r.get_y(), w: r.get_width(), h: r.get_height() };
    };
    const whole = rect(bar);
    const buttons = [];
    for (const controls of all.filter((w) => w instanceof Gtk.WindowControls && w.get_mapped())) {
        for (const b of [...below(controls)].filter((w) => w instanceof Gtk.Button)) {
            const image = [...below(b)].find((w) => w instanceof Gtk.Image);
            const plain = rect(image);
            b.set_state_flags(Gtk.StateFlags.PRELIGHT | Gtk.StateFlags.ACTIVE, false);
            const pressed = rect(image);
            b.unset_state_flags(Gtk.StateFlags.PRELIGHT | Gtk.StateFlags.ACTIVE);
            const left = plain.x - whole.x;
            const right = whole.x + whole.w - plain.x - plain.w;
            buttons.push({
                name: ['close', 'maximize', 'minimize'].find((c) => b.has_css_class(c)),
                side: left < right ? 'left' : 'right', inset: Math.min(left, right), top: plain.y - whole.y,
                size: `${plain.w}x${plain.h}`, pressed: `${pressed.w}x${pressed.h}`,
            });
        }
    }
    const title = all.find((w) => w instanceof Gtk.Label && w.has_css_class('title'));
    return {
        height: whole.h, buttons: buttons.sort((a, b) => a.inset - b.inset),
        title: title ? title.get_pango_context().get_font_description().to_string() : null,
    };
}

/** What is wrong with the title bar `m` of the window `who`. */
function problems(m, who, id, [, side, names]) {
    const found = [];
    const expect = (ok, message) => { if (!ok) found.push(message); };
    // GTK gives a dialog over another window only the button to close it.
    const want = who === 'dialog' ? ['close'] : names;
    // The line below the bar is 1 px. River draws 2 px.
    expect(m.height === (id === 'river' ? 44 : 43), `the title bar is ${m.height} px high`);
    expect(`${m.buttons.map((b) => b.name)}` === `${want}`, `the buttons are ${m.buttons.map((b) => b.name)}`);
    m.buttons.forEach((b, i) => {
        expect(b.size === '24x24' && b.pressed === '24x24', `${b.name} is ${b.size}, and ${b.pressed} while it is pressed`);
        expect(b.side === side && b.inset === 9 + 36 * i && b.top === 9, `${b.name} is ${b.inset} px from the ${b.side} and ${b.top} px from the top`);
    });
    return found;
}

function* picture(win, path) {
    const paintable = new Gtk.WidgetPaintable({ widget: win });
    const node = yield* until(() => {
        const snapshot = new Gtk.Snapshot();
        paintable.snapshot(snapshot, win.get_width(), win.get_height());
        return snapshot.to_node();
    }, 2000);
    win.get_renderer().render_texture(node, null).save_to_png(path);
}

function* child(name, themes) {
    const win = yield* until(() => Gtk.Window.list_toplevels()
        .find((w) => w.get_mapped() && barOf(w)), 10000);
    if (!win) throw new Error('No window with a title bar');
    // A color of its own in every theme tells when the window has it.
    let shown = 0;
    const show = function* (id) {
        const css = id === 'stock' ? '' : new TextDecoder().decode(GLib.file_get_contents(`${DESKTOP}/config/themes/${id}.css`)[1]);
        const mark = `title_bars_${++shown}`;
        GLib.file_set_contents(GLib.getenv('WORKSPACE_THEME'), `${css}\n@define-color ${mark} #000000;\n`);
        if (!(yield* until(() => win.get_style_context().lookup_color(mark)[0], 5000))) throw new Error(`${id} did not load`);
    };
    const windows = { [name]: win };
    if (name === 'settings') {
        windows.dialog = new Gtk.Window({ css_classes: ['background', 'workspace-settings', 'settings-dialog'], title: 'Time zone', transient_for: win, modal: true });
        windows.dialog.present();
    }
    const key = layoutSettings(Gio);
    const measured = [];
    let failed = false;
    const bars = Object.entries(windows).map(([who, w]) => [who, barOf(w)]);
    for (const id of themes) {
        yield* show(id);
        for (const layout of LAYOUTS) {
            key.set_string(LAYOUT_KEY, layout[0]);
            for (const [who, bar] of bars) {
                let m, wrong;
                yield* until(() => {
                    m = measure(bar);
                    wrong = problems(m, who, id, layout);
                    return !wrong.length;
                }, failed ? 200 : 3000);
                failed ||= wrong.length > 0;
                measured.push({ who, id, title: m.title, wrong: wrong.map((what) => `${who}, ${id}, ${layout[0]}: ${what}`) });
            }
        }
    }
    const out = GLib.getenv('WORKSPACE_SHEETS');
    if (out && themes.includes('workspace')) {
        windows.dialog?.destroy();
        GLib.mkdir_with_parents(out, 0o755);
        yield* show('workspace');
        const gtk = Gtk.Settings.get_default();
        for (const dark of [true, false]) {
            Gio.Settings.new('org.gnome.desktop.interface').set_string('color-scheme', dark ? 'prefer-dark' : 'default');
            if ('gtk_interface_color_scheme' in gtk) gtk.gtk_interface_color_scheme = dark ? 2 : 3;
            for (const [n, [text]] of [[1, LAYOUTS[0]], [3, LAYOUTS[1]]]) {
                key.set_string(LAYOUT_KEY, text);
                yield 700;
                yield* picture(win, `${out}/${name}-${dark ? 'dark' : 'light'}-${n}.png`);
            }
        }
    }
    print(MARK + JSON.stringify(measured));
}

function* childToItsEnd(name, themes) {
    try { yield* child(name, themes); } catch (e) { printerr(`${e}\n${e.stack}`); } finally { Gio.Application.get_default().quit(); }
}

const me = GLib.getenv(CHILD);
if (me) {
    const [app, ...themes] = me.split(' ');
    // The other half of the themes runs in a second process of the same app.
    for (const name of ['run', 'runAsync']) {
        const real = Gio.Application.prototype[name];
        Gio.Application.prototype[name] = function (...args) {
            this.flags |= Gio.ApplicationFlags.NON_UNIQUE;
            return real.apply(this, args);
        };
    }
    steps(childToItsEnd(app, themes));
    await import(`file://${DESKTOP}/${APPS[app]}`);
} else {
    const failures = [];
    const run = (name, themes) => new Promise((done) => {
        const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE });
        launcher.setenv(CHILD, [name, ...themes].join(' '), true);
        launcher.setenv('WORKSPACE_THEME', `${root}/${name}-${themes[0]}.css`, true);
        const process = launcher.spawnv(['timeout', '40', 'gjs', '-m', GLib.filename_from_uri(import.meta.url)[0]]);
        process.communicate_utf8_async(null, null, (_p, res) => {
            const [, out, err] = process.communicate_utf8_finish(res);
            const line = out.split('\n').find((l) => l.startsWith(MARK));
            if (!line) failures.push(`${name} was not measured:\n${err}`);
            done(line ? JSON.parse(line.slice(MARK.length)) : []);
        });
    });
    const all = (await Promise.all(Object.keys(APPS).flatMap((name) => [run(name, THEMES.slice(0, 5)), run(name, THEMES.slice(5))]))).flat();
    for (const m of all) {
        failures.push(...m.wrong);
        const same = all.find((o) => o.id === m.id && o.title);
        if (m.title && m.title !== same.title) failures.push(`${m.who}, ${m.id}: the title is ${m.title}, in ${same.who} it is ${same.title}`);
    }
    for (const f of failures) printerr(`FAIL  ${f}`);
    print(failures.length ? `${failures.length} title bar checks failed` : `${all.length} title bars measured, all the same.`);
    System.exit(failures.length ? 1 : 0);
}
