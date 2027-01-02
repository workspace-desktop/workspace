// Popovers that rebuild or dispose their widgets must not grow the C heap
// linearly or leak menus/rows across repeated use.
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

const CASES = ['notifications', 'app-menu', 'dash', 'app-menu-tiles', 'context-menu'];

// Run each case in its own process so one case's heap growth cannot leave
// pre-allocated holes for the next case to hide in.
const caseIdx = ARGV.indexOf('--case');
if (caseIdx < 0) {
    const selfPath = Gio.File.new_for_uri(import.meta.url).get_path();
    const failures = [];
    for (const name of CASES) {
        const proc = Gio.Subprocess.new(
            ['gjs', '-m', selfPath, '--case', name],
            Gio.SubprocessFlags.NONE,
        );
        proc.wait(null);
        if (!proc.get_successful()) failures.push(name);
    }
    if (failures.length) {
        printerr(`popover-memory.test.gjs: failed cases: ${failures.join(', ')}`);
        System.exit(1);
    }
    print('popover-memory.test.gjs: all checks passed');
    System.exit(0);
}

const activeCase = ARGV[caseIdx + 1];

// Synthetic apps in the isolated XDG data dir so the test does not depend on
// what is installed on the host or CI runner.
const appsDir = GLib.build_filenamev([GLib.get_user_data_dir(), 'applications']);
GLib.mkdir_with_parents(appsDir, 0o700);
for (let i = 0; i < 40; i++) {
    const file = GLib.build_filenamev([appsDir, `mem-test-${i}.desktop`]);
    if (!GLib.file_test(file, GLib.FileTest.EXISTS)) {
        GLib.file_set_contents(
            file,
            `[Desktop Entry]\nType=Application\nName=Memory Test App ${i}\nExec=true\nIcon=application-x-executable\n`,
        );
    }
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

function makeCtx(dataDir, settings = {}) {
    const cleanups = [];
    const handlers = [];
    const timers = new Set();
    return {
        Gtk, Gdk, Gio, GLib,
        barEdge: 'top', barSize: 36, barFill: true, barMargin: { top: 6, left: 6, right: 6, bottom: 0 },
        settings, dataDir,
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
        // Match extensions.js _dispose: timers and signal handlers first, then cleanups.
        dispose: () => {
            for (const id of timers) { try { GLib.source_remove(id); } catch { /* gone */ } }
            timers.clear();
            for (const [obj, id] of handlers) { try { obj.disconnect(id); } catch { /* gone */ } }
            handlers.length = 0;
            for (let i = cleanups.length - 1; i >= 0; i--) cleanups[i]();
            cleanups.length = 0;
        },
    };
}

function findChild(parent, pred) {
    for (let c = parent.get_first_child(); c; c = c.get_next_sibling()) {
        if (pred(c)) return c;
    }
    return null;
}

// Walk the tree without entering GtkListView rows (wrapping internal
// GtkListItemWidgets in JS would keep them alive until GC).
function findDescendant(parent, pred) {
    if (pred(parent)) return parent;
    if (parent instanceof Gtk.ListView) return null;
    for (let c = parent.get_first_child(); c; c = c.get_next_sibling()) {
        const hit = findDescendant(c, pred);
        if (hit) return hit;
    }
    return null;
}

// The fixed bar grows by up to 12 MB here, without the fix it grows by 30 MB or more.
const MAX_GROWTH_MB = 20;
// Past popover.js's 500 ms low-priority collection delay, with headroom for GTK frames.
const GC_WAIT_MS = 650;

async function checkHeapCycles(name, enableExt, { cycles, warmup = 5, pauseEvery = 5, cooldownMs = 20 }) {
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
        await wait(i % pauseEvery === 0 ? GC_WAIT_MS : cooldownMs);
        if (i === warmup) baseKb = heapKb();
    }
    await wait(GC_WAIT_MS);
    const endKb = heapKb();
    const growthMb = (endKb - baseKb) / 1024;
    print(`${name}: heap after ${warmup} opens = ${(baseKb / 1024).toFixed(2)} MB, after ${cycles} opens = ${(endKb / 1024).toFixed(2)} MB (delta ${growthMb.toFixed(2)} MB)`);
    ctx.dispose();
    win.destroy();
    if (growthMb > MAX_GROWTH_MB) {
        printerr(`${name}: heap grew ${growthMb.toFixed(2)} MB over ${cycles - warmup} opens (limit ${MAX_GROWTH_MB} MB)`);
        System.exit(1);
    }
}

async function runNotifications() {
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
    const svc = Gio.DBusExportedObject.wrapJSObject(NOTIF_XML, {
        History() { return JSON.stringify({ dnd: false, notifications: items }); },
        Dismiss() {}, MarkRead() {}, ClearHistory() {}, SetDnd() {}, GetDnd() { return false; },
    });
    svc.export(Gio.DBus.session, '/org/workspacedesktop/Notifications');
    const own = Gio.bus_own_name_on_connection(
        Gio.DBus.session, 'org.workspacedesktop.Notifications', Gio.BusNameOwnerFlags.NONE, null, null,
    );
    await wait(120);
    const { enable } = await import('../extensions/notifications@workspace/extension.js');
    try {
        await checkHeapCycles('notifications', enable, { cycles: 60, warmup: 5, pauseEvery: 5, cooldownMs: 20 });
    } finally {
        svc.unexport();
        Gio.bus_unown_name(own);
    }
}

async function runAppMenu() {
    const { enable } = await import('../extensions/app-menu@workspace/extension.js');
    await checkHeapCycles('app-menu', enable, { cycles: 60, warmup: 5, pauseEvery: 5, cooldownMs: 20 });
}

async function runDash() {
    const { enable } = await import('../extensions/dash@workspace/extension.js');
    await checkHeapCycles('dash', enable, { cycles: 25, warmup: 5, pauseEvery: 1, cooldownMs: GC_WAIT_MS });
}

async function runAppMenuTiles() {
    const { enable } = await import('../extensions/app-menu@workspace/extension.js');
    const dataDir = GLib.build_filenamev([root, 'data-app-menu-tiles']);
    GLib.mkdir_with_parents(dataDir, 0o700);
    const ctx = makeCtx(dataDir, { style: 'tiles' });
    const win = new Gtk.Window({ default_width: 800, default_height: 48 });
    const bar = new Gtk.Box();
    bar.add_css_class('bar-surface');
    win.set_child(bar);
    const { widget: btn } = enable(ctx);
    bar.append(btn);
    win.present();
    await wait(150);

    btn.emit('clicked');
    await wait(150);
    const pop = findChild(btn, (c) => c instanceof Gtk.Popover);
    const search = pop && findDescendant(pop, (c) => c instanceof Gtk.SearchEntry);
    const listView = pop && findDescendant(pop, (c) => c instanceof Gtk.ListView);
    if (!pop?.get_visible() || !search || !listView) {
        throw new Error('app-menu-tiles: popover or list did not open');
    }

    const seen = new WeakSet();
    const refs = [];
    const factory = listView.get_factory();
    const bindId = factory.connect('bind', (_f, item) => {
        if (!seen.has(item)) {
            seen.add(item);
            refs.push(new WeakRef(item));
        }
    });

    for (let i = 0; i < 10; i++) {
        search.set_text(`App ${i % 5}`);
        search.emit('search-changed');
        await wait(25);
        search.set_text('');
        search.emit('search-changed');
        await wait(25);
    }
    const shownCount = listView.get_model().get_n_items();
    System.gc();
    await wait(20);
    System.gc();
    const liveCleared = refs.filter((r) => r.deref()).length;

    search.set_text('zzzz-no-match');
    search.emit('search-changed');
    await wait(40);
    System.gc();
    await wait(20);
    System.gc();
    const liveEmpty = refs.filter((r) => r.deref()).length;

    print(`app-menu-tiles: totalBound=${refs.length}, liveAfterClear=${liveCleared} (model=${shownCount}), liveAfterEmpty=${liveEmpty}`);
    factory.disconnect(bindId);
    ctx.dispose();
    win.destroy();

    if (liveCleared > shownCount || liveEmpty > 0) {
        printerr(`app-menu-tiles: retained unbound rows (liveCleared=${liveCleared}, model=${shownCount}, liveEmpty=${liveEmpty})`);
        System.exit(1);
    }
}

async function runContextMenu() {
    const { attachInbar } = await import('../inbar.js');
    const win = new Gtk.Window({ default_width: 800, default_height: 48 });
    const row = new Gtk.Box();
    row.add_css_class('bar-surface');
    const slots = { start: new Gtk.Box(), center: new Gtk.Box(), end: new Gtk.Box() };
    for (const s of Object.values(slots)) row.append(s);
    const extBtn = new Gtk.Button({ label: 'Ext', width_request: 100, height_request: 36 });
    slots.start.append(extBtn);
    const overlay = new Gtk.Overlay({ child: row });
    win.set_child(overlay);

    let activated = 0;
    const uuid = 'test@workspace';
    const host = {
        identify: (w) => (w === extBtn || w?.is_ancestor?.(extBtn) ? { kind: 'extension', uuid } : null),
        extensionWidget: (id) => (id === uuid ? extBtn : null),
        listExtensions: () => [{ uuid, name: 'Test', enabled: true, currentSlot: 'start' }],
        slotSequence: () => [{ kind: 'extension', uuid }],
        contextMenuFor: (id) => (id === uuid ? [{ label: 'Run after close', activate: () => { activated++; } }] : []),
    };
    const editor = { isOpen: () => false, open: () => {}, current: () => ({ edge: 'top', items: [] }), setItems: () => {} };
    const inbar = attachInbar({
        overlay, slots, host, editor,
        getBarCfg: () => ({ edge: 'top', items: [] }),
        commitItems: () => true,
        still: true,
    });
    win.present();
    await wait(150);

    const ctrls = overlay.observe_controllers();
    let rclick = null;
    for (let i = 0; i < ctrls.get_n_items(); i++) {
        const c = ctrls.get_item(i);
        if (c instanceof Gtk.GestureClick && c.get_button() === 3) { rclick = c; break; }
    }
    if (!rclick) throw new Error('context-menu: right-click controller not found');

    // First verify an entry that calls close() still finishes its handler.
    {
        rclick.emit('pressed', 1, 20, 20);
        await wait(25);
        const pop = findChild(overlay, (c) => c instanceof Gtk.Popover);
        if (!pop) throw new Error('context-menu: item menu did not open');
        const entryBtn = findDescendant(pop, (c) => c instanceof Gtk.Button
            && !!findDescendant(c, (l) => l instanceof Gtk.Label && l.get_label() === 'Run after close'));
        if (!entryBtn) throw new Error('context-menu: custom entry not found');
        entryBtn.emit('clicked');
        await wait(25);
        if (pop.get_visible() || activated !== 1) {
            throw new Error(`context-menu: entry handler failed after close (visible=${pop.get_visible()}, activated=${activated})`);
        }
    }

    // Open and close 50 right-click menus (alternating item and background) and
    // verify via WeakRef that none stay alive once the delayed GC runs.
    const refs = [];
    const CYCLES = 50;
    const openAndClose = async (x, index) => {
        rclick.emit('pressed', 1, x, 20);
        await wait(15);
        const pop = findChild(overlay, (c) => c instanceof Gtk.Popover);
        if (!pop) throw new Error(`context-menu: menu ${index} did not open`);
        refs.push(new WeakRef(pop));
        pop.popdown();
        await wait(15);
    };
    for (let i = 0; i < CYCLES; i++) await openAndClose(i % 2 === 0 ? 20 : 400, i + 1);

    // Wait for the 500 ms debounced collection to run on its own.
    await wait(GC_WAIT_MS + 100);
    const live = refs.filter((r) => r.deref()).length;
    print(`context-menu: opened=${CYCLES}, liveAfterClose=${live}, activatedAfterClose=${activated}`);
    inbar.destroy();
    win.destroy();

    // GTK can keep the focus widget of the single most recently opened popover
    // until another takes focus, so at most 1 of 50 may remain.
    if (live > 1) {
        printerr(`context-menu: ${live} of ${CYCLES} right-click menus stayed alive`);
        System.exit(1);
    }
}

switch (activeCase) {
case 'notifications': await runNotifications(); break;
case 'app-menu': await runAppMenu(); break;
case 'dash': await runDash(); break;
case 'app-menu-tiles': await runAppMenuTiles(); break;
case 'context-menu': await runContextMenu(); break;
default:
    throw new Error(`unknown case: ${activeCase}`);
}
System.exit(0);
