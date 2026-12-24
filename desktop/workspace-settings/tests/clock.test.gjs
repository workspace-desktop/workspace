// Run with tests/private-buses.py --broadway gjs -m tests/clock.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gtk from 'gi://Gtk?version=4.0';
import System from 'system';
import { privateBuses } from './private-buses.js';
import datetime from '../pages/datetime.js';
import { CLOCK_UUID, clockPrefs } from '../../workspace-bar/clock-prefs.js';
import { enable } from '../../workspace-bar/extensions/clock@workspace/extension.js';

privateBuses();
const dir = GLib.get_user_state_dir() + '/workspace/bar/' + CLOCK_UUID;
const config = GLib.get_user_config_dir() + '/workspace/config.json';
const store = clockPrefs({ GLib, Gio }, dir);
const check = (ok, message) => { if (!ok) throw new Error(message); };
const wait = (ms) => new Promise(resolve => GLib.timeout_add(0, ms, () => { resolve(); return false; }));
async function until(test, message) {
    for (let i = 0; i < 100; i++) {
        if (test()) return;
        await wait(20);
    }
    throw new Error(message);
}
function find(widget, predicate) {
    if (predicate(widget)) return widget;
    for (let child = widget.get_first_child(); child; child = child.get_next_sibling()) {
        const match = find(child, predicate);
        if (match) return match;
    }
    return null;
}

if (ARGV[0] === 'writer') {
    // Race a second clock with the open page and an unrelated config edit.
    const Input = (await import('gi://GioUnix').catch(() => null))?.default.InputStream ?? Gio.UnixInputStream;
    const input = Input.new(0, false);
    GLib.file_set_contents(dir + '/ready', '');
    check(input.read_bytes(1, null).get_size() === 1, 'Expected a start signal');
    store.set('weeks', false);
    System.exit(0);
}
Gtk.init();
const item = { uuid: CLOCK_UUID, settings: { format: '12h', seconds: true, date: false } };
const bars = [{ id: 'one', items: [item] }, { id: 'two' }];
GLib.mkdir_with_parents(GLib.path_get_dirname(config), 0o700);
GLib.file_set_contents(config, JSON.stringify({ bars }));
check(store.load(item.settings).seconds && !store.load().seconds, 'Missing file uses each placement');
const legacy = dir + '/clock-prefs.json';
GLib.file_set_contents(legacy, '{');
check(store.load(item.settings).twelveHour, 'Broken JSON uses the placement');
GLib.file_set_contents(legacy, '{"seconds":"no","weeks":1}');
check(store.load(item.settings).seconds && !store.load().weeks, 'Only booleans override defaults');
GLib.file_set_contents(legacy, '{"twelveHour":false,"seconds":false,"weeks":true,"date":true}');

const cleanups = [];
const errors = [];
const page = datetime.build({ onTeardown: f => cleanups.push(f), oops: msg => errors.push(msg) });
const win = new Gtk.Window({ child: page, default_width: 640, default_height: 680 });
win.present();
const setting = title => find(page, w => w._title?.label === title)._switch;
const seconds = setting('Show seconds');
const format = setting('12-hour clock');
const weeks = setting('Week numbers');
check(!seconds.active && !format.active && weeks.active, 'Settings reads legacy choices');

async function mount(settings) {
    const timers = new Map();
    let serial = 0;
    const add = unit => (delay) => {
        timers.set(++serial, { unit, delay });
        return serial;
    };
    const outer = enable({
        Gtk, GLib, Gio, dataDir: dir, settings,
        connect: (obj, sig, cb) => obj.connect(sig, cb),
        timeoutAdd: add('ms'), timeoutAddSeconds: add('s'), timeoutRemove: id => timers.delete(id),
        onCleanup: f => cleanups.push(f), logError: e => errors.push(e),
    });
    // The clock comes in a box after Voice's sign.
    const button = outer.get_last_child();
    const window = new Gtk.Window({ child: outer });
    window.present();
    await wait(50);
    button.emit('clicked');
    const pop = find(button, w => w instanceof Gtk.Popover);
    find(pop, w => w.has_css_class('cal-settings-head')).emit('clicked');
    const toggle = title => find(pop, w => w instanceof Gtk.Button && w.child?.get_first_child()?.label === title);
    const active = title => toggle(title).child.get_last_child().active;
    const calendar = find(pop, w => w instanceof Gtk.Calendar);
    const ticking = unit => timers.size === 1 && [...timers.values()][0].unit === unit;
    cleanups.push(() => { pop.popdown(); pop.unparent(); window.destroy(); });
    return { toggle, active, calendar, ticking, label: button.child.get_last_child() };
}
const a = await mount(item.settings);
const b = await mount({});
const both = test => [a, b].every(test);
check(both(c => c.calendar.show_week_numbers && c.ticking('ms')), 'Legacy choices reach both clocks');
check(/^\d+:\d+$/.test(a.label.label), 'The date stays local to the placement');
a.toggle('Show seconds').emit('clicked');
await until(() => seconds.active && both(c => c.active('Show seconds') && c.ticking('s')), 'Popover to Settings and second clock');
format.active = true;
await until(() => both(c => c.active('12-hour clock') && /\d+:\d+:\d+/.test(c.label.label)), 'Settings to both open popovers');
const now = find(page, w => w._title?.label === 'Current time')._value;
check(/^\d{1,2}:\d\d:\d\d \D/.test(now.label), 'Current time follows the 12-hour clock at once');
b.toggle('Week numbers').emit('clicked');
await until(() => !weeks.active && both(c => !c.calendar.show_week_numbers), 'Week numbers turn off live');
weeks.active = true;
await until(() => both(c => c.calendar.show_week_numbers), 'Week numbers turn on live');

const writer = Gio.Subprocess.new(['gjs', '-m', GLib.filename_from_uri(import.meta.url)[0], 'writer'],
    Gio.SubprocessFlags.STDIN_PIPE);
await until(() => GLib.file_test(dir + '/ready', GLib.FileTest.EXISTS), 'Other writer started');
const edited = JSON.stringify({ bars, shell: { accent: '#aabbcc' } });
writer.get_stdin_pipe().write_all(new Uint8Array([1]), null);
GLib.file_set_contents(config, edited);
seconds.active = false;
writer.wait_check(null);
await until(() => !weeks.active && !seconds.active && both(c => !c.calendar.show_week_numbers && c.ticking('ms')),
    'Independent writes survive and only the minute timer remains');
check(new TextDecoder().decode(GLib.file_get_contents(config)[1]) === edited, 'Config edit preserved byte for byte');
check(store.load().twelveHour, 'Untouched choice survived');
GLib.file_set_contents(config, JSON.stringify({ bars: [
    { id: 'off', enabled: false }, { id: 'dock', autoMount: false },
    { id: 'hidden', items: [{ uuid: CLOCK_UUID, enabled: false }] },
] }));
await until(() => !seconds.sensitive && !format.sensitive && !weeks.sensitive, 'No active clock');
check(find(page, w => w instanceof Gtk.Label && w.label === 'No bar has a clock.')?.visible, 'Disabled rows say why');
GLib.file_set_contents(config, JSON.stringify({ bars: [{ id: 'auto' }] }));
await until(() => seconds.sensitive, 'Auto-mounted clock re-enables settings');
page.visible = false;
store.set('seconds', true);
await until(() => both(c => c.ticking('s')), 'Clocks update while Settings is hidden');
check(!seconds.active, 'Hidden page stopped watching');
page.visible = true;
check(seconds.active, 'Page reads the latest value on return');
GLib.file_set_contents(dir + '/seconds', '{');
await until(() => !seconds.active && both(c => c.ticking('ms')), 'Broken switch falls back to legacy state');
check(!errors.length, String(errors));
Gio.File.new_for_path(dir + '/seconds').set_display_name('broken-seconds', null);
GLib.mkdir_with_parents(dir + '/seconds', 0o700);
seconds.active = true;
check(!seconds.active && errors.length === 1, 'Save failure restores the switch and reports one error');
for (const close of cleanups) close();
win.destroy();
print('ok - shared clock settings, two bars, legacy state, simultaneous writes, minute timer and absent clocks');
