// Run with python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-settings/tests/themes.test.gjs
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { privateBuses } from './private-buses.js';
import { THEMES, applyTheme, applyThemeAccent, currentThemeId, otherAppsGroup, titleBarRows } from '../pages/appearance.js';
import { patchShell, replaceConfig, shellConfig } from '../lib/widgets.js';
import { patchNightLight } from '../../workspace-theme/night-light-io.js';
import { trialApply } from '../lib/trial.js';
import { appPalette, libadwaitaCss } from '../../workspace-theme/app-styles.js';
import { stylePaths } from '../../workspace-theme/app-styles-io.js';
import { installUserTheme } from '../../workspace-theme/theme.js';
import { translateTheme } from '../../workspace-theme/contract.js';
import { palette } from '../../workspace-tour/palette.js';
import { css as tourCss } from '../../workspace-tour/style.js';

privateBuses();
const root = GLib.getenv('WORKSPACE_TEST_ROOT');
if (GLib.get_user_config_dir() !== `${root}/xdg_config_home` || GLib.getenv('GSETTINGS_BACKEND') !== 'memory')
    throw new Error('Expected the private Settings fixture');
Gtk.init();

const widget = new Gtk.Button();
const settings = Gio.Settings.new('org.gnome.desktop.interface');
const theme = id => THEMES.find(t => t.id === id);
const apply = id => {
    if (!applyTheme(theme(id)) || currentThemeId() !== id) throw new Error(`Could not select ${id}`);
};
const color = () => {
    const [found, rgba] = widget.get_style_context().lookup_color('workspace_panel_tint');
    return found ? rgba.to_string() : null;
};
async function expectColor(expected) {
    const end = GLib.get_monotonic_time() + 2 * GLib.USEC_PER_SEC;
    while (color() !== expected) {
        if (GLib.get_monotonic_time() > end) throw new Error(`Expected ${expected}, got ${color()}`);
        await new Promise(resolve => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 20, () => {
            resolve();
            return GLib.SOURCE_REMOVE;
        }));
    }
}

// The title bar rows show GNOME's key, follow it, and write it only on a choice.
{
    const wm = Gio.Settings.new('org.gnome.desktop.wm.preferences');
    const layout = () => wm.get_string('button-layout');
    const closing = [];
    wm.set_string('button-layout', 'appmenu:maximize,close');
    const [buttons, side] = titleBarRows({ oops: (m) => { throw new Error(m); }, onTeardown: (fn) => closing.push(fn) });
    const chosen = () => buttons._dropdown.selected;
    const sideButton = (label) => {
        for (let b = side.get_last_child().get_first_child(); b; b = b.get_next_sibling()) if (b.label === label) return b;
        throw new Error(`No button ${label}`);
    };
    const expect = (ok, what) => { if (!ok) throw new Error(`${what}: ${layout()}, choice ${chosen()}`); };
    expect(layout() === 'appmenu:maximize,close' && chosen() === 3, 'Another mix stays as it is');
    wm.set_string('button-layout', 'appmenu:close');
    expect(chosen() === 0 && buttons._dropdown.model.get_n_items() === 3 && sideButton('Right').active && layout() === 'appmenu:close', 'Close only');
    buttons._dropdown.selected = 2;
    expect(layout() === 'appmenu:minimize,maximize,close' && chosen() === 2, 'All three');
    sideButton('Left').active = true;
    expect(layout() === 'close,minimize,maximize,appmenu:' && chosen() === 2, 'On the left');
    wm.reset('button-layout');
    for (const fn of closing) fn();
}

// The page says which themes have one look only.
for (const t of THEMES) {
    apply(t.id);
    const [, bytes] = GLib.file_get_contents(`${root}/xdg_config_home/workspace/theme.css`);
    const both = new TextDecoder().decode(bytes).includes('light-dark(');
    if (both !== Boolean(t.dark) || both === ['light', 'dark'].includes(t.always))
        throw new Error(`${t.id} is described wrong`);
}

// A trial of a theme makes a config.json for somebody who has none. Going back takes it away.
{
    const folder = `${root}/xdg_config_home/workspace`;
    const there = (name) => GLib.file_test(`${folder}/${name}`, GLib.FileTest.EXISTS);
    if (there('config.json')) throw new Error('Expected no config.json yet');
    GLib.unlink(`${folder}/theme.css`);
    let complaint = '';
    const trial = (answer, meanwhile = null) => {
        let undo = null;
        const said = trialApply({ oops: (m) => { complaint = m; } }, {
            reason: 'pre-theme', what: 'the Meadow theme', files: ['theme.css'],
            apply: () => {
                undo = applyThemeAccent(theme('meadow'));
                return applyTheme(theme('meadow')) ? null : 'failed';
            },
            onRevert: () => { if (!undo()) throw new Error('The accent stays'); },
        });
        if (said || shellConfig().accent !== '#386bd4' || !there('config.json')) throw new Error(`The trial did not start: ${said}`);
        const asks = Gtk.Window.list_toplevels().find((w) => w.has_css_class('workspace-trial'));
        complaint = '';
        meanwhile?.();
        asks._buttons[answer].emit('clicked');
    };
    trial(0);
    if (complaint) throw new Error(complaint);
    if (there('config.json') || there('theme.css')) throw new Error('Going back left a file behind');
    trial(1);
    if (!there('config.json') || !there('theme.css')) throw new Error('Keep lost a file');
    for (const name of ['config.json', 'theme.css']) GLib.unlink(`${folder}/${name}`);
    // The theme becomes a link to another file while the question is open. That file stays.
    GLib.file_set_contents(`${root}/mine.css`, '/* mine */');
    trial(0, () => {
        GLib.unlink(`${folder}/theme.css`);
        Gio.File.new_for_path(`${folder}/theme.css`).make_symbolic_link(`${root}/mine.css`, null);
    });
    if (!complaint.includes('points elsewhere') || !there('theme.css') || !GLib.file_test(`${root}/mine.css`, GLib.FileTest.EXISTS))
        throw new Error(`Going back took a file of somebody else: ${complaint}`);
    for (const name of ['config.json', 'theme.css']) GLib.unlink(`${folder}/${name}`);
    // The folder can not be written when the answer comes. Then the trial stays whole, and says so.
    trial(0, () => GLib.chmod(folder, 0o555));
    GLib.chmod(folder, 0o755);
    if (!complaint.includes('Could not revert') || !there('config.json') || !there('theme.css'))
        throw new Error(`Going back failed without a word: ${complaint}`);
    for (const name of ['config.json', 'theme.css']) GLib.unlink(`${folder}/${name}`);
    // The link moves while the profile is applied, after the restore point was taken.
    GLib.file_set_contents(`${root}/a.json`, '{"bars":[]}');
    GLib.file_set_contents(`${root}/b.json`, '{"bars":[{"id":"theirs"}]}');
    const point = (to) => {
        GLib.unlink(`${folder}/config.json`);
        Gio.File.new_for_path(`${folder}/config.json`).make_symbolic_link(to, null);
    };
    point(`${root}/a.json`);
    if (trialApply({ oops: (m) => { complaint = m; } }, {
        reason: 'pre-profile', what: 'the profile', apply: () => {
            const done = replaceConfig(() => ({ version: 1, bars: [] }));
            point(`${root}/b.json`);
            return done ? null : 'failed';
        },
    })) throw new Error('The trial did not start');
    complaint = '';
    Gtk.Window.list_toplevels().find((w) => w.has_css_class('workspace-trial'))._buttons[0].emit('clicked');
    if (!complaint.includes('points elsewhere') || !new TextDecoder().decode(GLib.file_get_contents(`${root}/b.json`)[1]).includes('theirs'))
        throw new Error(`A link that moved early was not noticed: ${complaint}`);
    GLib.unlink(`${folder}/config.json`);
    // A profile is all the files. What another program writes meanwhile stays, and without it the config goes.
    for (const late of [true, false]) {
        const said = trialApply({ oops: (m) => { complaint = m; } }, {
            reason: 'pre-profile', what: 'the profile', apply: () => (replaceConfig(() => ({ version: 1, bars: [] })) ? null : 'failed'),
        });
        if (said) throw new Error(said);
        complaint = '';
        if (late && !patchNightLight({ enabled: true })) throw new Error('Night light was not saved');
        Gtk.Window.list_toplevels().find((w) => w.has_css_class('workspace-trial'))._buttons[0].emit('clicked');
        if (complaint || there('config.json') !== late) throw new Error(`Going back from a profile, ${late}: ${complaint}`);
        GLib.unlink(`${folder}/config.json`);
    }
}

// A theme with a color of its own puts it in the config. Going back and the next theme return the user's.
{
    const same = (want, what) => {
        if ((shellConfig().accent ?? null) !== want) throw new Error(`${what}: ${JSON.stringify(shellConfig())}`);
    };
    patchShell({ accent: '#e62d42' });
    // Between two themes without one there is nothing to write.
    const file = Gio.File.new_for_path(`${root}/xdg_config_home/workspace/config.json`);
    const stamp = () => file.query_info('etag::value', Gio.FileQueryInfoFlags.NONE, null).get_etag();
    const written = stamp();
    if (!applyThemeAccent(theme('garden'))() || stamp() !== written) throw new Error('A theme without an accent wrote config.json');
    const undo = applyThemeAccent(theme('meadow'));
    same('#386bd4', 'Meadow sets its accent');
    undo();
    same('#e62d42', 'going back');
    applyThemeAccent(theme('meadow'));
    applyThemeAccent(theme('silver'));
    const back = applyThemeAccent(theme('garden'));
    same('#e62d42', 'the next theme');
    patchShell({ accent: '#3a944a' });
    // Another program may sort the keys. That is no pick, and its own change stays.
    const sorted = (v) => (v && typeof v === 'object' && !Array.isArray(v)
        ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, sorted(v[k])])) : v);
    const rewritten = applyThemeAccent(theme('olive'));
    const [, now] = GLib.file_get_contents(file.get_path());
    const doc = JSON.parse(new TextDecoder().decode(now));
    doc.shell.accentFromTheme = { previous: doc.shell.accentFromTheme.previous, value: doc.shell.accentFromTheme.value };
    GLib.file_set_contents(file.get_path(), JSON.stringify(sorted({ ...doc, shell: { ...doc.shell, blur: false } })));
    rewritten();
    same('#3a944a', 'going back after the keys were sorted');
    if (shellConfig().blur !== false || 'accentFromTheme' in shellConfig()) throw new Error('going back undid too much or too little');
    // A linked config.json stays a link.
    const real = `${root}/linked-config.json`;
    GLib.rename(file.get_path(), real);
    // Two links in a row, the second one relative.
    const between = `${root}/between.json`;
    Gio.File.new_for_path(between).make_symbolic_link('linked-config.json', null);
    file.make_symbolic_link(between, null);
    applyThemeAccent(theme('meadow'))();
    for (const link of [file.get_path(), between]) {
        if (!GLib.file_test(link, GLib.FileTest.IS_SYMLINK)) throw new Error(`${link} is no link any more`);
    }
    same('#3a944a', 'going back through a link');
    const pickedSame = applyThemeAccent(theme('meadow'));
    patchShell({ accent: '#386bd4' });
    pickedSame();
    same('#386bd4', 'going back keeps the same color when it was picked');
    patchShell({ accent: '#3a944a' });
    if (!back()) throw new Error('An accent picked since is no failure');
    same('#3a944a', 'going back keeps an accent picked since');
    patchShell({ accent: '#e62d42' });
}

apply('garden');
const watches = installUserTheme({ Gtk, Gdk, Gio, GLib });
// The tour's windows to practise with are light in every theme, so their buttons are dark.
const tour = new Gtk.CssProvider();
tour.load_from_string(tourCss(palette('#3584e4', true), 16, null));
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), tour, Gtk.STYLE_PROVIDER_PRIORITY_USER + 10);
const glyph = new Gtk.Image();
const sampleBar = new Gtk.HeaderBar();
sampleBar.pack_end(new Gtk.Button({ child: glyph, css_classes: ['window-button'] }));
const sample = new Gtk.Window({ css_classes: ['tour-sample'], titlebar: sampleBar });
try {
    for (const id of ['garden', 'workspace', 'meadow', 'olive', 'silver']) {
        apply(id);
        const [, bytes] = GLib.file_get_contents(`${root}/xdg_config_home/workspace/theme.css`);
        for (const dark of [false, true]) {
            const css = new Gtk.CssProvider();
            const errors = [];
            css.connect('parsing-error', (_p, section, error) => {
                // GTK asks for the color scheme in a stylesheet from 4.20 on.
                if (Gtk.check_version(4, 20, 0) && error.message === 'Unknown @ rule') return;
                errors.push(`${section.to_string()} ${error.message}`);
            });
            css.load_from_string(translateTheme(new TextDecoder().decode(bytes), dark, Gtk.check_version(4, 16, 0) === null).css);
            const themeCss = new TextDecoder().decode(bytes);
            css.load_from_string(libadwaitaCss(appPalette({ themeCss }), appPalette({ themeCss, dark: true })));
            if (errors.length) throw new Error(errors.join('\n'));

            settings.set_string('color-scheme', dark ? 'prefer-dark' : 'default');
            const expected = new Gdk.RGBA();
            expected.parse((dark ? theme(id).dark : theme(id).sw)[0]);
            await expectColor(expected.to_string());
            const [, foreground] = widget.get_style_context().lookup_color('workspace_panel_fg');
            for (const cls of ['workspace-monitor', 'workspace-setup', 'workspace-placeholder',
                'settings-dialog', 'settings-card', 'shot-pill', 'prompt-card', 'toast']) {
                const panel = new Gtk.Box({ css_classes: [cls] });
                if (!panel.get_color().equal(foreground))
                    throw new Error(`${cls} does not follow ${id} in ${dark ? 'dark' : 'light'} mode`);
            }
            if (glyph.get_color().to_string() !== 'rgb(38,39,47)')
                throw new Error(`The tour's window buttons are ${glyph.get_color().to_string()} in ${id}, ${dark ? 'dark' : 'light'}`);
        }
    }
    sample.destroy();
    apply('stock');
    await expectColor(null);
    settings.set_string('color-scheme', 'default');
    await expectColor(null);

    // The "Other apps" rows: off at first, saved when used, and disabled with
    // the reason once the user's own files are in the way.
    const said = [];
    const build = () => {
        const card = otherAppsGroup({ oops: (m) => said.push(m) })._card;
        const gtk = card.get_first_child();
        return { gtk, qt: gtk.get_next_sibling().get_next_sibling() };
    };
    const expect = (ok, message) => {
        if (!ok) throw new Error(message);
    };
    let rows = build();
    expect(!rows.gtk._switch.get_active() && !rows.qt._switch.get_active(), 'Other apps must be off at first');
    expect(rows.gtk._switch.get_sensitive(), 'Style GTK apps must be usable');
    expect(!('styleGtkApps' in shellConfig()), 'Opening the page must save nothing');
    rows.gtk._switch.set_active(true);
    expect(shellConfig().styleGtkApps === true && !said.length, `Style GTK apps was not saved ${said}`);
    rows.gtk._switch.set_active(false);
    expect(shellConfig().styleGtkApps === false, 'Style GTK apps was not turned off');
    const paths = stylePaths();
    for (const [path, body] of [[paths.gtk4, 'a{}'], [paths.gtk3Ini, '[Settings]\ngtk-theme-name=Mine\n']]) {
        GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
        GLib.file_set_contents(path, body);
    }
    rows = build();
    expect(!rows.gtk._switch.get_sensitive() && rows.gtk._subtitle.get_label().includes('leaves them alone'),
        `The row must say why it is disabled: ${rows.gtk._subtitle.get_label()}`);
    print('Other apps rows passed.');
    print('Theme picker, CSS parsing and live scheme changes passed.');
} finally {
    for (const watch of watches) watch.cancel();
}
