// Opening and closing popovers that rebuild their widgets must not grow the
// C heap linearly (issue #237).
// Run: python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-bar/tests/popover-memory.test.gjs
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import System from 'system';
import { privateBuses } from '../../workspace-settings/tests/private-buses.js';

privateBuses();
const root = GLib.getenv('WORKSPACE_TEST_ROOT');
if (!root || !GLib.get_home_dir().startsWith(root))
    throw new Error('run it through private-buses.py');

// Synthetic apps in the isolated XDG data dir so the test does not depend on
// what is installed on the host or CI runner.
const appsDir = GLib.build_filenamev([GLib.get_user_data_dir(), 'applications']);
GLib.mkdir_with_parents(appsDir, 0o700);
for (let i = 0; i < 40; i++) {
    GLib.file_set_contents(
        GLib.build_filenamev([appsDir, `mem-test-${i}.desktop`]),
        `[Desktop Entry]\nType=Application\nName=Memory Test App ${i}\nExec=true\nIcon=application-x-executable\n`,
    );
}

Gtk.init();
const wait = (ms) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    done();
    return GLib.SOURCE_REMOVE;
}));

function heapKb() {
    const [, bytes] = GLib.file_get_contents('/proc/self/smaps');
    let inHeap = false;
    let total = 0;
    for (const line of new TextDecoder().decode(bytes).split('\n')) {
        if (/^[0-9a-f]+-[0-9a-f]+ /.test(line)) {
            inHeap = line.includes('[heap]');
        } else if (inHeap && (line.startsWith('Pss:') || line.startsWith('SwapPss:'))) {
            total += parseInt(line.split(/\s+/)[1], 10) || 0;
        }
    }
    return total;
}

function makeCtx(dataDir) {
    const cleanups = [];
    const handlers = [];
    const timers = new Set();
    return {
        Gtk, Gdk, Gio, GLib,
        barEdge: 'top', barSize: 36, barFill: true, barMargin: { top: 6, left: 6, right: 6, bottom: 0 },
        settings: {}, dataDir,
        log: () => {},
        logError: (e, m) => { throw new Error(`${m}: ${e}`); },
        connect: (obj, sig, cb) => { const id = obj.connect(sig, cb); handlers.push([obj, id]); return id; },
        subscribeSignal: (proxy, sig, cb) => proxy.connectSignal(sig, cb),
        timeoutAdd: (ms, cb) => { const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, cb); timers.add(id); return id; },
        timeoutAddSeconds: (s, cb) => { const id = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, s, cb); timers.add(id); return id; },
        timeoutRemove: (id) => { if (timers.delete(id)) GLib.source_remove(id); },
        onCleanup: (fn) => cleanups.push(fn),
        onBarChanged: () => {},
        launchApp: () => {},
        openUri: () => {},
        spawnDetached: () => {},
        dispose: () => {
            for (const fn of cleanups) fn();
            for (const [obj, id] of handlers) { try { obj.disconnect(id); } catch { /* gone */ } }
            for (const id of timers) { try { GLib.source_remove(id); } catch { /* gone */ } }
        },
    };
}

function findChild(parent, pred) {
    for (let c = parent.get_first_child(); c; c = c.get_next_sibling()) {
        if (pred(c)) return c;
    }
    return null;
}

const NOTIF_XML = `<node><interface name="org.workspacedesktop.Notifications1">
    <method name="History"><arg type="s" direction="out" name="json"/></method>
    <method name="Dismiss"><arg type="u" direction="in" name="id"/></method>
    <method name="MarkRead"/><method name="ClearHistory"/>
    <method name="SetDnd"><arg type="b" direction="in" name="enabled"/></method>
    <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
    <signal name="Changed"/></interface></node>`;
const items = Array.from({ length: 30 }, (_, i) => ({
    id: i + 1, app: `App ${i % 5}`, iconName: 'dialog-information-symbolic',
    summary: `Notice ${i}`, body: `Body text for notice ${i} with enough words to wrap.`,
    when: 'now', unread: i < 5,
}));
const notifSvc = Gio.DBusExportedObject.wrapJSObject(NOTIF_XML, {
    History() { return JSON.stringify({ dnd: false, notifications: items }); },
    Dismiss() {}, MarkRead() {}, ClearHistory() {}, SetDnd() {}, GetDnd() { return false; },
});
notifSvc.export(Gio.DBus.session, '/org/workspacedesktop/Notifications');
const notifOwn = Gio.bus_own_name_on_connection(
    Gio.DBus.session, 'org.workspacedesktop.Notifications', Gio.BusNameOwnerFlags.NONE, null, null,
);
await wait(120);

const { enable: enableNotifications } = await import('../extensions/notifications@workspace/extension.js');
const { enable: enableAppMenu } = await import('../extensions/app-menu@workspace/extension.js');
const { enable: enableDash } = await import('../extensions/dash@workspace/extension.js');

const WARMUP = 5;
const MAX_GROWTH_MB = 15;
const failures = [];

async function checkCycles(name, enableExt, cycles, cooldownMs = 15) {
    const dataDir = GLib.build_filenamev([root, `data-${name}`]);
    GLib.mkdir_with_parents(dataDir, 0o700);
    const ctx = makeCtx(dataDir);
    const win = new Gtk.Window({ default_width: 800, default_height: 48 });
    const bar = new Gtk.Box();
    bar.add_css_class('bar-surface');
    win.set_child(bar);
    const out = enableExt(ctx);
    const widget = out.widget ?? out;
    bar.append(widget);
    win.present();
    await wait(200);

    const btn = widget instanceof Gtk.Button ? widget : findChild(widget, (c) => c instanceof Gtk.Button);
    let baseKb = 0;
    for (let i = 1; i <= cycles; i++) {
        btn.emit('clicked');
        await wait(25);
        const pop = findChild(btn, (c) => c instanceof Gtk.Popover) || findChild(widget, (c) => c instanceof Gtk.Popover);
        if (!pop) throw new Error(`${name}: popover did not open`);
        pop.popdown();
        await wait(cooldownMs);
        if (i === WARMUP) baseKb = heapKb();
    }
    await wait(120);
    const endKb = heapKb();
    const growthMb = (endKb - baseKb) / 1024;
    print(`${name}: heap after ${WARMUP} opens = ${(baseKb / 1024).toFixed(2)} MB, after ${cycles} opens = ${(endKb / 1024).toFixed(2)} MB (delta ${growthMb.toFixed(2)} MB)`);
    if (growthMb > MAX_GROWTH_MB) {
        failures.push(`${name}: heap grew ${growthMb.toFixed(2)} MB over ${cycles - WARMUP} opens (limit ${MAX_GROWTH_MB} MB)`);
    }
    ctx.dispose();
    win.destroy();
    System.gc();
    await wait(50);
}

await checkCycles('notifications', enableNotifications, 80, 15);
await checkCycles('app-menu', enableAppMenu, 60, 15);
await checkCycles('dash', enableDash, 25, 320);

notifSvc.unexport();
Gio.bus_unown_name(notifOwn);

if (failures.length) {
    printerr(failures.join('\n'));
    System.exit(1);
}
print('popover-memory.test.gjs: all checks passed');
System.exit(0);
