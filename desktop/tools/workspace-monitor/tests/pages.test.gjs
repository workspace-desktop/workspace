// The Processes and State pages in a real window, on private buses and a private
// Broadway display, with made-up processes and a made-up Core:
// python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/tools/workspace-monitor/tests/pages.test.gjs
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import System from 'system';

import { Sampler } from '../lib/procs.js';
import { ProcessesPage } from '../lib/processes.js';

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
    check('the RAM tile names the swapped part', page.tMem.sub.get_label() === 'Shell RAM (PSS) + 60.0 MB swapped');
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

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all page checks passed');
System.exit(0);
