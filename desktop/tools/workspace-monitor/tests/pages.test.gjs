// The Processes and State pages in a real window, on private buses and a private
// Broadway display, with made-up processes and a made-up Core:
// python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/tools/workspace-monitor/tests/pages.test.gjs
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import System from 'system';

import { Sampler } from '../lib/procs.js';
import { ProcessesPage } from '../lib/processes.js';
import { StateView } from '../lib/state.js';
import { serveCore } from './fake-core.js';

if (GLib.getenv('GDK_BACKEND') !== 'broadway') throw new Error('run this through private-buses.py --broadway');
Gtk.init();

let failures = 0;
const check = (name, ok) => { if (ok) print(`ok - ${name}`); else { failures++; print(`FAIL - ${name}`); } };
/** Until the window's next frame, layout included. Without a browser Broadway draws one frame a second. */
const painted = (win) => new Promise((resolve) => {
    const clock = win.get_frame_clock();
    const id = clock.connect('after-paint', () => { clock.disconnect(id); resolve(); });
    win.child.queue_resize();
});
const windows = []; // kept, so that no window is collected while its rows still have handlers
const show = async (child) => {
    const win = new Gtk.Window({ default_width: 1000, default_height: 600, child });
    windows.push(win);
    win.present();
    await painted(win);
    await painted(win);
    return win;
};

// The process table: every tick another process is the busiest
{
    let now = 0;
    const work = new Map();
    const sampler = new Sampler({
        scan: () => Array.from({ length: 30 }, (_, i) => {
            work.set(i, (work.get(i) ?? 0) + (i * 7 + now * 11) % 30);
            return {
                pid: 1000 + i, argv: ['x'], unit: 'app.scope', name: `part-${i}`, kind: i % 2 ? 'js' : 'rust', role: 'component',
                stat: { state: 'S', ppid: 1, utime: work.get(i), stime: 0, threads: 1, starttime: 5 },
            };
        }),
        readStatus: () => 'VmRSS:\t 20000 kB\n',
        readRollup: () => 'Rss: 20000 kB\nPss: 9000 kB\nPrivate_Dirty: 8000 kB\nSwapPss: 2048 kB\n',
        readUptime: () => '1000 0\n',
        nowFn: () => now,
    });
    const page = new ProcessesPage(sampler);
    const win = await show(page.widget);
    const top = () => page.scroller.get_vadjustment().get_value();
    const ticks = async (n) => {
        for (let i = 0; i < n; i++) {
            now += 1;
            page.render(sampler.tick());
            await painted(win);
        }
    };
    await ticks(5);
    const adj = page.scroller.get_vadjustment();
    check('the table is long enough to scroll', adj.get_upper() - adj.get_page_size() > 100);
    check('the table stays at the top while the order changes', top() === 0);
    check('the page fits a window 960 pixels wide', page.widget.measure(Gtk.Orientation.HORIZONTAL, -1)[0] <= 960);
    check('the RAM tile names the swapped part', page.tMem.sub.get_label() === 'Shell RAM + 60.0 MB swapped');
    check('the tooltip compares RAM and swap together with 1 GB', page.tMem.get_tooltip_text().startsWith('323.7 MB in RAM and swap together.'));

    const columns = page.view.get_columns();
    for (const i of [6, 0]) {
        page.view.sort_by_column(columns.get_item(i), Gtk.SortType.DESCENDING);
        await painted(win);
        await ticks(1);
        check(`the table stays at the top after a click on ${columns.get_item(i).get_title()}`, top() === 0);
    }
    page.view.sort_by_column(columns.get_item(3), Gtk.SortType.DESCENDING);
    adj.set_value(90);
    await painted(win);
    await ticks(2);
    check('a table the user has scrolled stays scrolled', top() > 30);
    adj.set_value(0);
    await painted(win);
    await ticks(2);
    check('scrolled back to the top, it stays there again', top() === 0);
    win.set_visible(false);
}

// The State page: polls must not take away what the user has selected
{
    const core = {
        stats: { backend: 'drm', fps: 59.94, frame_ms_avg: 2, frame_ms_max: 5, frames_total: 100, damage_skips: 4, blur_redraws: 1234, blur_kib: 2048, backdrop_blurs: 3 },
        outputs: { backend: 'drm', outputs: [{ name: 'DP-1', make: 'Example', model: 'Screen', width: 1280, height: 1440, x: 0, y: 0, orientation: 'normal', scale: 1, primary: true }] },
        windows: [{ app: 'org.example.Notes', title: 'Shopping list', focused: true }],
    };
    await serveCore(core);
    const page = new StateView();
    const win = await show(page);
    const refresh = async () => {
        page.lastSnapshot = null;
        page.refresh();
        while (!page.lastSnapshot) await painted(win);
    };
    const label = (text, from = page) => {
        for (let w = from.get_first_child(); w; w = w.get_next_sibling()) {
            if (w instanceof Gtk.Label && w.get_label().includes(text)) return w;
            const found = label(text, w);
            if (found) return found;
        }
        return null;
    };
    page.setActive(true);
    await refresh();
    check('the blur figure is the number of blur runs', label('1234 passes · 2.0 MB') !== null);
    check('the page shows a frame rate while the Core draws', label('drm · 59.9 fps') !== null);

    const title = label('Shopping list');
    const overview = label('Hidden');
    const screen = label('Example Screen');
    const selected = (l) => l.get_root() === win && l.get_selection_bounds()[0];
    const expander = page.jsonExpanders.get('windows-json').exp;
    expander.grab_focus();
    core.stats = { ...core.stats, frames_total: 400 };
    await refresh();
    check('a poll writes the new counters', label('400 / 4 skipped') !== null);
    check('a poll keeps the focus', win.get_focus() === expander);
    // GTK holds one selection at a time.
    title.select_region(0, 8);
    core.windows = core.windows.map((w) => Object.fromEntries(Object.entries(w).reverse())); // a dictionary has no order
    core.stats = { ...core.stats, frames_total: 500 };
    await refresh();
    check('a poll keeps selected text in a card without changes', selected(title));
    overview.select_region(0, 6);
    core.stats = { ...core.stats, frames_total: 600 };
    await refresh();
    check('a poll keeps selected text beside changing counters', selected(overview) && label('600 / 4 skipped') !== null);

    core.windows = [...core.windows, { app: 'org.example.Mail', title: 'Inbox' }];
    await refresh();
    check('a new window shows up', label('Inbox') !== null && label('2 open') !== null);
    check('the other cards stay when the windows change', screen.get_root() === win && selected(overview));

    await new Promise((resolve) => {
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1100, () => { resolve(); return GLib.SOURCE_REMOVE; });
    });
    await refresh();
    check('a still screen reads idle', label('drm · idle') !== null);
    page.teardown();
    win.set_visible(false);
}

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all page checks passed');
System.exit(0);
