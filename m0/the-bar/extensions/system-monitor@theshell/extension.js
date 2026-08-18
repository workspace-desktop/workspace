// System Monitor — the Vitals/Netspeed/Thermal-Monitor cluster (the largest
// widget category in both the GNOME and Plasma ecosystems) as one widget:
// CPU %, memory %, and network ↓/↑ rates straight from /proc, plus the
// hottest hwmon temperature, with per-sensor visibility persisted in dataDir.
// Everything is read with cheap synchronous file reads (sub-millisecond on
// procfs) on a 2s tick.

const TICK_SECONDS = 2;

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

    const hottest = () => {
        let best = null;
        let en = null;
        try {
            const dir = Gio.File.new_for_path('/sys/class/hwmon');
            en = dir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
            let info;
            while ((info = en.next_file(null))) {
                const base = GLib.build_filenamev(['/sys/class/hwmon', info.get_name()]);
                for (let i = 1; i <= 4; i++) {
                    const raw = readFile(`${base}/temp${i}_input`);
                    if (!raw) continue;
                    const c = parseInt(raw, 10) / 1000;
                    if (Number.isFinite(c) && c > 1 && c < 130 && (!best || c > best)) best = c;
                }
            }
        } catch (e) { /* no hwmon */
        } finally {
            try { en?.close(null); } catch (e) { /* already closed */ }
        }
        return best;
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
        if (shown.temp) last.temp = hottest();

        const parts = [];
        if (shown.cpu) parts.push(`■ ${last.cpu}%`);
        if (shown.mem) parts.push(`▣ ${last.mem}%`);
        if (shown.net) parts.push(`↓${rate(last.down)} ↑${rate(last.up)}`);
        if (shown.temp && last.temp) parts.push(`${Math.round(last.temp)}°`);
        label.set_label(parts.join('  ') || 'sysmon');
        return GLib.SOURCE_CONTINUE;
    };
    tick();
    ctx.timeoutAddSeconds(TICK_SECONDS, tick);

    // One reusable popover (a fresh one per click would pile up as hidden
    // children); content rebuilt per open from CACHED values only — the click
    // handler must not synchronously walk hwmon.
    let popover = null;
    ctx.connect(button, 'clicked', () => {
        if (!popover) {
            popover = new Gtk.Popover();
            popover.add_css_class('theshell-menu');
            popover.set_parent(button);
        }
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
        const row = (t) => v.append(new Gtk.Label({ label: t, xalign: 0 }));
        row(`CPU: ${last.cpu}%`);
        row(`Memory: ${last.mem}%`);
        row(`Network: ↓${rate(last.down)}/s  ↑${rate(last.up)}/s`);
        if (last.temp) row(`Hottest sensor: ${Math.round(last.temp)}°C`);
        popover.set_child(v);
        popover.popup();
    });
    // Keep a temperature reading cached for the popover even when the bar
    // label hides it (one hwmon walk per tick is already paid when shown).
    ctx.timeoutAddSeconds(10, () => {
        if (!shown.temp) last.temp = hottest();
        return GLib.SOURCE_CONTINUE;
    });

    const toggle = (key, name) => ({
        label: `${shown[key] ? 'Hide' : 'Show'} ${name}`,
        activate: () => {
            shown[key] = !shown[key];
            persist();
            tick();
        },
    });

    return {
        widget: button,
        contextMenu: () => [
            toggle('cpu', 'CPU'),
            toggle('mem', 'Memory'),
            toggle('net', 'Network'),
            toggle('temp', 'Temperature'),
        ],
    };
}

export function disable() {}
