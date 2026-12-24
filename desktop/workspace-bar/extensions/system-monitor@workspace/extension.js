import { barPopover } from '../../popover.js';

// System Monitor — the Vitals/Netspeed/Thermal-Monitor cluster (the largest
// widget category in both the GNOME and Plasma ecosystems) as one widget:
// CPU %, memory %, and network ↓/↑ rates straight from /proc, plus the
// hottest hwmon temperature, with per-sensor visibility persisted in dataDir.
// The /proc files are read synchronously on a 2s tick (sub-millisecond, procfs
// answers from memory). The hwmon temperatures are read asynchronously, every
// TEMP_SECONDS and only while the temperature is shown. A drivetemp or NVMe
// sensor read goes to the device and can block for as long as the device takes.

const TICK_SECONDS = 2;
const TEMP_SECONDS = 10;
const HWMON = '/sys/class/hwmon';

const rate = (bytesPerSec) => {
    if (bytesPerSec >= 1024 * 1024) return `${(bytesPerSec / (1024 * 1024)).toFixed(1)}M`;
    if (bytesPerSec >= 1024) return `${Math.round(bytesPerSec / 1024)}K`;
    return `${Math.round(bytesPerSec)}B`;
};

export function enable(ctx) {
    const { Gtk, GLib, Gio } = ctx;

    const readFile = (path) => {
        try {
            const [ok, bytes] = GLib.file_get_contents(path);
            return ok ? new TextDecoder().decode(bytes) : null;
        } catch (e) {
            return null;
        }
    };

    const cpuTimes = () => {
        const line = (readFile('/proc/stat') || '').split('\n')[0] || '';
        const f = line.trim().split(/\s+/).slice(1).map(Number);
        if (f.length < 4 || f.slice(0, 4).some(Number.isNaN)) return null;
        const idle = f[3] + (f[4] || 0);
        // Fields 8/9 (guest, guest_nice) are ALREADY included in user/nice —
        // summing them double-counts VM guest time.
        const total = f.slice(0, 8).reduce((a, b) => a + (b || 0), 0);
        return { idle, total };
    };

    const memPercent = () => {
        const info = readFile('/proc/meminfo') || '';
        const total = parseInt((info.match(/MemTotal:\s*(\d+)/) || [])[1] || 0, 10);
        const avail = parseInt((info.match(/MemAvailable:\s*(\d+)/) || [])[1] || 0, 10);
        if (!total) return null;
        return Math.round(((total - avail) / total) * 100);
    };

    const netTotals = () => {
        const out = readFile('/proc/net/dev') || '';
        let rx = 0, tx = 0;
        for (const line of out.split('\n').slice(2)) {
            const m = line.match(/^\s*([^:]+):\s*(\d+)(?:\s+\d+){7}\s+(\d+)/);
            if (!m || m[1].trim() === 'lo') continue;
            rx += parseInt(m[2], 10);
            tx += parseInt(m[3], 10);
        }
        return { rx, tx };
    };

    // The hottest hwmon temperature in degrees C (null when there is none), handed
    // to `done` once every sensor has answered. Async throughout, so a slow sensor
    // never holds the bar's main loop. One walk runs at a time. A sensor that hangs
    // keeps its walk open, and the next tick skips instead of stacking another.
    let walking = false;
    const cancel = new Gio.Cancellable();
    ctx.onCleanup(() => cancel.cancel());
    const hottest = (done) => {
        if (walking) return;
        walking = true;
        let best = null;
        let pending = 1; // the enumeration itself
        const finish = () => {
            if (--pending > 0) return;
            walking = false;
            if (!cancel.is_cancelled()) done(best);
        };
        const readSensor = (path) => {
            pending++;
            Gio.File.new_for_path(path).load_contents_async(cancel, (f, res) => {
                try {
                    const [ok, bytes] = f.load_contents_finish(res);
                    const c = ok ? parseInt(new TextDecoder().decode(bytes), 10) / 1000 : NaN;
                    if (Number.isFinite(c) && c > 1 && c < 130 && (best === null || c > best)) best = c;
                } catch (e) { /* no such sensor, or it failed to read */ }
                finish();
            });
        };
        const nextBatch = (en) => en.next_files_async(16, GLib.PRIORITY_DEFAULT, cancel, (e2, r2) => {
            // Whatever throws here, the walk must end with finish(), or `walking`
            // stays true and the temperature is never read again.
            let more = false;
            try {
                const infos = e2.next_files_finish(r2) || []; // an empty list may come back as null
                for (const info of infos) {
                    const base = GLib.build_filenamev([HWMON, info.get_name()]);
                    for (let i = 1; i <= 4; i++) readSensor(`${base}/temp${i}_input`);
                }
                if (infos.length) {
                    nextBatch(en);
                    more = true;
                }
            } catch (e) {
                more = false; // cancelled or unreadable: end the walk with what was read
            }
            if (more) return;
            try {
                en.close_async(GLib.PRIORITY_DEFAULT, null, null);
            } catch (e) { /* some GJS versions reject a null callback; the enumerator closes when freed */ }
            finish();
        });
        Gio.File.new_for_path(HWMON).enumerate_children_async('standard::name', Gio.FileQueryInfoFlags.NONE,
            GLib.PRIORITY_DEFAULT, cancel, (d, res) => {
                let en;
                try {
                    en = d.enumerate_children_finish(res);
                } catch (e) {
                    finish(); // no hwmon
                    return;
                }
                nextBatch(en);
            });
    };

    // Persisted sensor toggles.
    const cfgPath = GLib.build_filenamev([ctx.dataDir, 'sensors.json']);
    let shown = { cpu: true, mem: true, net: true, temp: false };
    try {
        const saved = JSON.parse(readFile(cfgPath) || '');
        if (saved && typeof saved === 'object') shown = { ...shown, ...saved };
    } catch (e) { /* defaults */ }
    const persist = () => {
        try {
            GLib.file_set_contents(cfgPath, JSON.stringify(shown));
        } catch (e) { /* non-fatal */ }
    };

    const label = new Gtk.Label({ label: '…' });
    const button = new Gtk.Button({ child: label });
    button.add_css_class('flat');

    let prevCpu = cpuTimes();
    let prevNet = netTotals();
    const last = { cpu: 0, mem: 0, down: 0, up: 0, temp: null };

    const tick = () => {
        const cur = cpuTimes();
        if (cur && prevCpu && cur.total > prevCpu.total) {
            const dTotal = cur.total - prevCpu.total;
            const dIdle = cur.idle - prevCpu.idle;
            last.cpu = Math.max(0, Math.min(100, Math.round(((dTotal - dIdle) / dTotal) * 100)));
        }
        prevCpu = cur || prevCpu;
        last.mem = memPercent() ?? last.mem;
        const net = netTotals();
        last.down = Math.max(0, (net.rx - prevNet.rx) / TICK_SECONDS);
        last.up = Math.max(0, (net.tx - prevNet.tx) / TICK_SECONDS);
        prevNet = net;
        render();
        return GLib.SOURCE_CONTINUE;
    };
    const render = () => {
        const parts = [];
        if (shown.cpu) parts.push(`■ ${last.cpu}%`);
        if (shown.mem) parts.push(`▣ ${last.mem}%`);
        if (shown.net) parts.push(`↓${rate(last.down)} ↑${rate(last.up)}`);
        if (shown.temp && last.temp) parts.push(`${Math.round(last.temp)}°`);
        label.set_label(parts.join('  ') || 'Monitor');
    };
    const readTemp = () => {
        hottest((t) => {
            last.temp = t;
            if (shown.temp) render();
        });
    };
    tick();
    ctx.timeoutAddSeconds(TICK_SECONDS, tick);
    if (shown.temp) readTemp();
    ctx.timeoutAddSeconds(TEMP_SECONDS, () => {
        if (shown.temp) readTemp();
        return GLib.SOURCE_CONTINUE;
    });

    // One reusable popover (a fresh one per click would pile up as hidden
    // children); content rebuilt per open from CACHED values only — the click
    // handler must not synchronously walk hwmon.
    let popover = null;
    ctx.connect(button, 'clicked', () => {
        if (!popover) {
            popover = barPopover(Gtk);
            popover.add_css_class('workspace-menu');
            popover.set_parent(button);
        }
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
        const row = (t) => v.append(new Gtk.Label({ label: t, xalign: 0 }));
        row(`CPU: ${last.cpu}%`);
        row(`Memory: ${last.mem}%`);
        row(`Network: down ${rate(last.down)}/s, up ${rate(last.up)}/s`);
        if (shown.temp && last.temp) row(`Hottest sensor: ${Math.round(last.temp)}°C`);
        popover.set_child(v);
        popover.popup();
    });
    const toggle = (key, name) => ({
        label: `${shown[key] ? 'Hide' : 'Show'} ${name}`,
        activate: () => {
            shown[key] = !shown[key];
            persist();
            if (key === 'temp') {
                last.temp = null; // a reading from before it was hidden is stale
                if (shown.temp) readTemp();
            }
            render();
        },
    });

    return {
        widget: button,
        contextMenu: () => [
            toggle('cpu', 'CPU'),
            toggle('mem', 'memory'),
            toggle('net', 'network'),
            toggle('temp', 'temperature'),
        ],
    };
}

export function disable() {}
