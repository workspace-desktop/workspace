// The system values a widget may ask for: battery, load, memory and what is playing.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

const read = (path) => {
    try { return new TextDecoder().decode(GLib.file_get_contents(path)[1]).trim(); } catch (e) { return ''; }
};

function battery() {
    const base = '/sys/class/power_supply';
    let list;
    try { list = GLib.Dir.open(base, 0); } catch (e) { return null; }
    for (let n = list.read_name(); n; n = list.read_name()) {
        if (read(`${base}/${n}/type`) !== 'Battery' || read(`${base}/${n}/scope`) === 'Device') continue;
        const percent = Number(read(`${base}/${n}/capacity`));
        if (Number.isFinite(percent)) return { percent, charging: ['Charging', 'Full', 'Not charging'].includes(read(`${base}/${n}/status`)) };
    }
    return null;
}

function load() {
    const cores = GLib.get_num_processors();
    return { percent: Math.min(100, Math.round((Number(read('/proc/loadavg').split(' ')[0]) / cores) * 100)), cores };
}

function memory() {
    const kb = (name) => Number(new RegExp(`^${name}:\\s+(\\d+)`, 'm').exec(read('/proc/meminfo'))?.[1] ?? 0);
    const total = kb('MemTotal');
    const used = total - kb('MemAvailable');
    const gb = (n) => Math.round((n / 1048576) * 10) / 10;
    return { percent: total ? Math.round((used / total) * 100) : 0, usedGb: gb(used), totalGb: gb(total) };
}

const call = (dest, path, iface, method, args, reply) => new Promise((resolve, reject) => {
    Gio.DBus.session.call(dest, path, iface, method, args, reply ? new GLib.VariantType(reply) : null, Gio.DBusCallFlags.NO_AUTO_START, 1000, null,
        (c, res) => { try { resolve(c.call_finish(res).recursiveUnpack()); } catch (e) { reject(e); } });
});

async function players() {
    const [names] = await call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListNames', null, '(as)');
    const all = await Promise.all(names.filter((n) => n.startsWith('org.mpris.MediaPlayer2.')).slice(0, 10).map(async (name) => {
        try {
            const [p] = await call(name, '/org/mpris/MediaPlayer2', 'org.freedesktop.DBus.Properties', 'GetAll', new GLib.Variant('(s)', ['org.mpris.MediaPlayer2.Player']), '(a{sv})');
            return { name, playing: p.PlaybackStatus === 'Playing', meta: p.Metadata ?? {} };
        } catch (e) {
            return null;
        }
    }));
    return all.filter(Boolean).sort((a, b) => b.playing - a.playing);
}

async function media() {
    try {
        const [p] = await players();
        if (!p) return null;
        const text = (v) => String(Array.isArray(v) ? v.join(', ') : v ?? '').slice(0, 300);
        return { playing: p.playing, title: text(p.meta['xesam:title']), artist: text(p.meta['xesam:artist']), album: text(p.meta['xesam:album']) };
    } catch (e) {
        return null;
    }
}

/** The values in `names`, each null when this computer does not have it. */
export async function systemValues(names) {
    const how = { battery, load, memory, media };
    return Object.fromEntries(await Promise.all(names.map(async (n) => [n, await how[n]()])));
}

/** 'play-pause', 'next' or 'previous' for the player that plays, or else the first one. */
export async function controlMedia(what) {
    const [p] = await players();
    if (!p) throw new Error('Nothing is playing');
    await call(p.name, '/org/mpris/MediaPlayer2', 'org.mpris.MediaPlayer2.Player', { 'play-pause': 'PlayPause', next: 'Next', previous: 'Previous' }[what], null, null);
}
