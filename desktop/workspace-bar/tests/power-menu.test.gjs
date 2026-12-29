// The power menu of quick settings and every start menu against a pretend logind, Core
// and notification service: the notes, the grey entries, and what a click does.
// Run: python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-bar/tests/power-menu.test.gjs
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';

const check = (label, ok, detail = '') => {
    if (!ok) throw new Error(`${label} ${detail}`);
    print(`ok - ${label}`);
};
const wait = (ms) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    done();
    return GLib.SOURCE_REMOVE;
}));
const until = async (label, ready) => {
    for (let i = 0; i < 100 && !ready(); i++) await wait(20);
    check(label, ready());
};

const root = GLib.getenv('WORKSPACE_TEST_ROOT');
if (!root || !GLib.getenv('DBUS_SYSTEM_BUS_ADDRESS')?.includes(root)) throw new Error('run it through private-buses.py');

// --- the pretend services ------------------------------------------------------------
const T3 = ['sleep', 'T3 Code', 'Agents are working', 'block', 1000, 5];
const FILES = ['sleep:shutdown', '<b>Files</b>', 'Copying 3 files', 'block', 1000, 7];
const world = { rows: [], can: 'yes', canSuspend: null, delay: 0, answer: 'confirm', calls: [], reads: 0 };
const serve = (bus, name, path, xml, methods) => new Promise((done) => {
    const info = Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0];
    bus.register_object(path, info, (_c, _s, _p, _i, method, params, call) => {
        const reply = () => {
            const [sig, ...values] = methods(method, params.recursiveUnpack());
            call.return_value(sig ? new GLib.Variant(sig, values) : null);
        };
        if (world.delay && name.endsWith('login1')) GLib.timeout_add(GLib.PRIORITY_DEFAULT, world.delay, () => { reply(); return false; });
        else reply();
    }, null, null);
    Gio.bus_own_name_on_connection(bus, name, Gio.BusNameOwnerFlags.NONE, done, null);
});
const io = (name, args, out) => `<method name="${name}">${[...args].map((t) => `<arg type="${t}" direction="in"/>`).join('')}${out ? `<arg type="${out}" direction="out"/>` : ''}</method>`;
await serve(Gio.DBus.system, 'org.freedesktop.login1', '/org/freedesktop/login1',
    `<node><interface name="org.freedesktop.login1.Manager">${io('ListInhibitors', '', 'a(ssssuu)')}${io('ListSessions', '', 'a(susso)')}${
        ['Suspend', 'Reboot', 'PowerOff'].map((m) => io(`Can${m}`, '', 's') + io(m, 'b') + io(`${m}WithFlags`, 't')).join('')}</interface></node>`,
    (method, args) => {
        if (/^(Can|List)/.test(method)) world.reads++;
        if (method === 'ListInhibitors') return ['(a(ssssuu))', world.rows];
        if (method === 'ListSessions') return ['(a(susso))', []];
        if (method === 'CanSuspend') return ['(s)', world.canSuspend ?? world.can];
        if (method.startsWith('Can')) return ['(s)', world.can];
        world.calls.push(`${method} ${args}`);
        return [null];
    });
await serve(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Core',
    `<node><interface name="org.workspacedesktop.Core1">${io('Confirm', 'ss', 's')}</interface></node>`,
    (_method, [title, body]) => {
        world.calls.push(`ask ${title}: ${body}`);
        return ['(s)', world.answer];
    });
await serve(Gio.DBus.session, 'org.freedesktop.Notifications', '/org/freedesktop/Notifications',
    `<node><interface name="org.freedesktop.Notifications"><method name="Notify">${['s', 'u', 's', 's', 's', 'as', 'a{sv}', 'i'].map((t) => `<arg type="${t}" direction="in"/>`).join('')}<arg type="u" direction="out"/></method></interface></node>`,
    (_method, args) => {
        world.calls.push(`tell ${args[3]}: ${args[4]}`);
        return ['(u)', 1];
    });

// --- the menus -----------------------------------------------------------------------
Gtk.init();
const all = (w, test, found = []) => {
    if (test(w)) found.push(w);
    for (let c = w.get_first_child(); c; c = c.get_next_sibling()) all(c, test, found);
    return found;
};
const text = (w) => all(w, (l) => l instanceof Gtk.Label).map((l) => l.get_label()).join();
// The height it asks for. Without a browser this display draws no frames to measure.
const tall = (menu) => menu.get_preferred_size()[1].height;
const size = (menu) => `${menu.get_preferred_size()[1].width}x${tall(menu)}`;
function extension(settings) {
    const cleanups = [];
    return {
        Gtk, Gdk, Gio, GLib, settings,
        barEdge: 'bottom', barSize: 40, barFill: true, barMargin: {},
        core: {}, cleanups,
        connect: (obj, signal, cb) => obj.connect(signal, cb),
        timeoutAdd: (ms, cb) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, cb),
        timeoutRemove: (id) => GLib.source_remove(id),
        onBarChanged: () => {},
        onCleanup: (cb) => cleanups.push(cb),
        logError: (e, message) => { print(`FAIL - ${message}: ${e}`); throw e; },
    };
}
const window = new Gtk.Window({ default_width: 1200, default_height: 900 });
window.present();

// `opener` is the button that opens `menu`.
async function use(name, menu, opener, { sleep = 'Sleep', off = 'Shut down' } = {}) {
    const entry = (label) => all(menu, (w) => w.has_css_class('power-entry') && text(w) === label)[0];
    const notes = () => all(menu, (w) => w.has_css_class('power-note') && w.get_visible()).map((w) => w.get_label());
    const open = async () => {
        world.reads = 0;
        opener.emit('clicked');
        await until(`${name}: opens`, () => menu.get_visible());
        await wait(50);
    };
    const close = async () => {
        menu.popdown();
        await until(`${name}: closes`, () => !menu.get_visible());
    };
    const hasSleep = !!entry(sleep);

    Object.assign(world, { rows: [], can: 'yes', canSuspend: null, delay: 0, calls: [], reads: 0 });
    await wait(50);
    check(`${name}: asks nothing before it opens`, world.reads === 0);
    await open();
    check(`${name}: no note without a reason`, notes().length === 0 && world.reads > 0, notes().join('|'));
    const free = tall(menu);
    const wide = menu.get_preferred_size()[1].width;
    await close();

    Object.assign(world, { rows: [T3, FILES], can: 'inhibited' });
    opener.emit('clicked');
    await until(`${name}: opens`, () => menu.get_visible());
    const said = notes().join('\n');
    check(`${name}: the notes are there when it shows`, hasSleep
        ? said === 'T3 Code blocks sleep: "Agents are working"\n<b>Files</b> blocks sleep, restart and shutdown: "Copying 3 files"'
        : said === '<b>Files</b> blocks shutdown: "Copying 3 files"', said);
    await wait(50);
    const height = tall(menu);
    await wait(200);
    check(`${name}: and its height stays (${free} without a note, ${height} with)`, tall(menu) === height);
    if (name !== 'quick settings') check(`${name}: and it gets no wider`, menu.get_preferred_size()[1].width === wide, `${wide} ${size(menu)}`);
    check(`${name}: the entries stay clickable`, all(menu, (w) => w.has_css_class('power-entry')).every((w) => w.get_sensitive()));
    world.calls = [];
    entry(off).emit('clicked');
    await until(`${name}: ${off} asks with the name and goes on`, () => world.calls.length === 2);
    check(`${name}: in this order`, world.calls[0].includes('<b>Files</b> blocks shutdown: "Copying 3 files".\n\nShut down the computer anyway?')
        && world.calls[1] === 'PowerOffWithFlags 16', world.calls.join('|'));
    check(`${name}: a click closes the menu`, !menu.get_visible());

    if (hasSleep) {
        Object.assign(world, { rows: [T3], can: 'yes', canSuspend: 'na' });
        await open();
        check(`${name}: what cannot work is grey and says why`, !entry(sleep).get_sensitive() && entry('Restart') !== null
            && notes().join() === 'This computer cannot sleep', notes().join('|'));
        await close();
        Object.assign(world, { canSuspend: 'inhibited', answer: 'cancel', calls: [] });
        await open();
        check(`${name}: and comes back`, entry(sleep).get_sensitive());
        entry(sleep).emit('clicked');
        await until(`${name}: a blocked sleep asks`, () => world.calls.length === 1);
        await wait(50);
        check(`${name}: and a no stays a no`, world.calls.length === 1 && world.calls[0].includes('Sleep anyway?'), world.calls.join('|'));
        world.answer = 'confirm';
    }

    // logind is slow: the menu opens anyway, and the late answer moves nothing.
    Object.assign(world, { rows: [T3, FILES], can: 'inhibited', canSuspend: null, delay: 400 });
    const start = GLib.get_monotonic_time();
    opener.emit('clicked');
    opener.emit('clicked');
    await until(`${name}: opens without an answer`, () => menu.get_visible());
    const took = (GLib.get_monotonic_time() - start) / 1000;
    check(`${name}: after ${Math.round(took)} ms`, took < 300);
    await wait(50);
    const early = size(menu);
    await wait(600);
    check(`${name}: a late answer goes into the free line and keeps the size`, size(menu) === early
        && notes().join().includes('<b>Files</b> blocks') && !notes().join().includes('\n'), `${early} ${size(menu)} ${notes().join('|')}`);
    world.delay = 0;
    await close();
    Object.assign(world, { rows: [], can: 'yes' });
    await open();
    check(`${name}: the next menu has no free line`, notes().length === 0 && tall(menu) === free, `${tall(menu)} ${free}`);
    await close();
}

const startMenu = await import('../extensions/app-menu@workspace/extension.js');
for (const style of ['kickoff', 'tiles', 'centered', 'columns']) {
    const ctx = extension({ style });
    const { widget } = startMenu.enable(ctx);
    window.set_child(widget);
    const menu = all(widget, (w) => w instanceof Gtk.Popover)[0];
    await use(style, menu, widget);
    if (style === 'tiles' || style === 'centered') {
        world.delay = 0;
        widget.emit('clicked');
        await until(`${style}: opens`, () => menu.get_visible());
        await wait(50);
        const height = tall(menu);
        all(menu, (w) => w instanceof Gtk.Button && w.get_tooltip_text() === 'Power')[0].emit('clicked');
        await wait(100);
        check(`${style}: the choices keep the height`, tall(menu) === height, `${height} ${tall(menu)}`);
        menu.popdown();
    }
    for (const cleanup of ctx.cleanups) cleanup();
}

const { buildHeader } = await import('../extensions/system-control@workspace/extension.js');
const ctx = extension({});
const header = buildHeader(ctx, { onCleanup: (cb) => ctx.cleanups.push(cb), close: () => {}, closeThen: (cb) => cb(), alive: () => true });
window.set_child(header);
const power = all(header, (w) => w.get_tooltip_text() === 'Power')[0];
const menu = all(power, (w) => w instanceof Gtk.Popover)[0];
await use('quick settings', menu, power, { sleep: 'Suspend', off: 'Power off…' });
const order = () => all(menu, (w) => w.has_css_class('qs-power-row') || (w.has_css_class('power-note') && w.get_visible()))
    .map((w) => (w instanceof Gtk.Button ? text(w) : `(${w.get_label()})`)).join();
Object.assign(world, { rows: [T3], can: 'yes', canSuspend: 'inhibited' });
power.emit('clicked');
await until('quick settings: opens', () => menu.get_visible());
check('the note sits right under its entry', order() === 'Lock,Suspend,(T3 Code blocks sleep: "Agents are working"),Restart…,Power off…,Log out…', order());
menu.popdown();
for (const cleanup of ctx.cleanups) cleanup();
window.destroy();
print('power-menu: ok');
