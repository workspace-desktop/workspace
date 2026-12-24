// What a drive says about itself, through udisks2, and whether trim reaches it.
// Reading needs no password. Self-tests and trim ask for one through polkit.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

const UDISKS = 'org.freedesktop.UDisks2';
const NVME = `${UDISKS}.NVMe.Controller`;
const ATA = `${UDISKS}.Drive.Ata`;
const SYSTEMD = 'org.freedesktop.systemd1';
const MANAGER = ['/org/freedesktop/systemd1', `${SYSTEMD}.Manager`];
const BLOCK = '/sys/class/block';

const text = (path) => {
    try { return new TextDecoder().decode(GLib.file_get_contents(path)[1]).trim(); } catch { return null; }
};
const number = (path) => { const v = text(path); return v === null ? null : Number(v); };
const link = (path) => { try { return GLib.file_read_link(path); } catch { return null; } };
function list(path) {
    const names = [];
    try {
        const dir = GLib.Dir.open(path, 0);
        for (let name; (name = dir.read_name());) names.push(name);
        dir.close();
    } catch { /* none */ }
    return names;
}
const FILES = { text, number, link, list };

// The kernel and fstab write a space in a path as \040.
const plain = (s) => s.replace(/\\([0-7]{3})/g, (_, n) => String.fromCharCode(parseInt(n, 8)));

/** The entry of /proc/self/mountinfo for `path`, or null. */
export function mountOf(path, mountinfo) {
    let found = null;
    for (const line of mountinfo.split('\n')) {
        const [left, right] = line.split(' - ');
        if (!right) continue;
        const [, , , , target, options] = left.split(' ');
        const [kind, source, more = ''] = right.split(' ');
        // The last mount on a folder is the one in use.
        if (plain(target) === path) found = { kind, source: plain(source), options: `${options},${more}`.split(',') };
    }
    return found;
}

/**
 * The drives under a mounted folder, and how trim gets there:
 * { names, mount, blocked: drive -> layer that holds trim back } or null for a network drive.
 */
export function below(path, files = FILES) {
    const mount = mountOf(path, files.text('/proc/self/mountinfo') ?? '');
    if (!mount?.source.startsWith('/dev/')) return null;
    const top = GLib.path_get_basename(files.link(mount.source) ?? mount.source);
    const passes = (name) => (files.number(`${BLOCK}/${name}/queue/discard_max_bytes`)
        ?? files.number(`${BLOCK}/${parent(name)}/queue/discard_max_bytes`) ?? 0) > 0;
    const parent = (name) => GLib.path_get_basename(GLib.path_get_dirname(files.link(`${BLOCK}/${name}`) ?? `/${name}/x`));
    let starts = [top];
    if (mount.kind === 'btrfs') {
        for (const id of files.list('/sys/fs/btrfs')) {
            const devices = files.list(`/sys/fs/btrfs/${id}/devices`);
            if (devices.includes(top)) starts = devices;
        }
    }
    const layers = new Map(); // drive -> the layer that holds trim back, or null
    const visit = (start, depth = 0, layer = null) => {
        // A partition has nothing under it. What it is on, such as a RAID, can.
        const name = files.number(`${BLOCK}/${start}/partition`) === null ? start : parent(start);
        const under = files.list(`${BLOCK}/${name}/slaves`);
        if (depth < 8 && under.length) {
            const held = !passes(name) && under.some(passes) ? name : layer;
            for (const next of under) visit(next, depth + 1, held);
        } else layers.set(name, layers.get(name) ?? layer);
    };
    for (const name of starts) visit(name);
    const about = (name) => {
        const uuid = files.text(`${BLOCK}/${name}/dm/uuid`) ?? '';
        return {
            name: files.text(`${BLOCK}/${name}/dm/name`) ?? name,
            // The setting that lets trim through is kept in the header of LUKS 2.
            encrypted: uuid.startsWith('CRYPT-'), luks2: uuid.startsWith('CRYPT-LUKS2-'),
        };
    };
    return { names: [...layers.keys()], mount, blocked: new Map([...layers].filter(([, l]) => l).map(([drive, l]) => [drive, about(l)])) };
}

/** Is this folder in the list that the weekly trim goes through? */
export function inFstab(path, fstab) {
    const lines = (fstab ?? '').split('\n').map((l) => l.trim().split(/\s+/)).filter((l) => l[1] && !l[0].startsWith('#'));
    // Without any entry, fstrim takes every mounted file system.
    if (!lines.length) return true;
    const root = path.replace(/\/+$/, '') === '';
    const entry = lines.find((l) => plain(l[1]).replace(/\/+$/, '') === path.replace(/\/+$/, ''));
    if (root && !entry) return true; // fstrim adds the root on its own.
    return !!entry && !(entry[3] ?? '').split(',').includes('X-fstrim.notrim');
}

/** What trim does for one drive: 'disk', 'never', 'blocked', 'instant', 'weekly', 'left-out' or 'off'. */
export function trimState({ rotational, supported, blocked, options, timer, listed }) {
    if (rotational) return 'disk';
    if (!supported) return 'never';
    if (blocked) return 'blocked';
    if (options.some((o) => o === 'discard' || o.startsWith('discard='))) return 'instant';
    if (!timer) return 'off';
    return listed ? 'weekly' : 'left-out';
}

const FAILED_TEST = ['fatal_error', 'unknown_seg_fail', 'known_seg_fail',
    'fatal', 'error_unknown', 'error_electrical', 'error_servo', 'error_read', 'error_handling'];

/** { level: 'good' | 'watch' | 'bad' | 'unknown', reasons } for what `read` returned. */
export function verdict(d) {
    if (!d.health) return { level: 'unknown', reasons: [] };
    const bad = [];
    const watch = [];
    const h = d.health;
    const w = new Set(h.warnings);
    if (w.has('readonly') || w.has('pmr_readonly')) bad.push('The drive can only be read. It accepts no new data.');
    if (w.has('degraded')) bad.push('The drive says it has become unreliable.');
    if (w.has('volatile_mem')) bad.push('The backup power for the drive\'s memory failed.');
    if (w.has('spare') || (h.spare !== null && h.spareLimit !== null && h.spare < h.spareLimit))
        bad.push('The drive is almost out of spare space for worn out parts.');
    if (w.has('failing')) bad.push('The drive expects to fail.');
    if (FAILED_TEST.includes(h.test)) bad.push('The last self-test found a fault.');
    if (w.has('temperature')) watch.push('The drive is too hot or too cold right now.');
    if (h.errors) watch.push(`The drive could not read or write correctly ${h.errors} ${h.errors === 1 ? 'time' : 'times'}.`);
    if (h.badSectors) watch.push(`${h.badSectors} ${h.badSectors === 1 ? 'sector is' : 'sectors are'} damaged.`);
    if (h.used !== null && h.used >= 100) watch.push('The drive is past the life its maker planned. It can still work for a long time.');
    else if (h.used !== null && h.used >= 85) watch.push('The drive has used most of the life its maker planned.');
    return { level: bad.length ? 'bad' : watch.length ? 'watch' : 'good', reasons: [...bad, ...watch] };
}

const kelvin = (k) => (k > 0 ? Math.round(k - 273.15) : null);

/** NVMe properties and attributes in the shape the page shows. */
export function fromNvme(p, a) {
    if (!p.SmartUpdated) return null;
    return {
        warnings: p.SmartCriticalWarning ?? [],
        used: a.percent_used ?? null,
        spare: a.avail_spare ?? null, spareLimit: a.spare_thresh ?? null,
        temperature: kelvin(p.SmartTemperature), hot: kelvin(a.wctemp ?? 0),
        hours: p.SmartPowerOnHours ?? null,
        written: a.total_data_written ?? null, read: a.total_data_read ?? null,
        errors: a.media_errors ?? 0, badSectors: 0,
        test: p.SmartSelftestStatus ?? '', left: p.SmartSelftestPercentRemaining ?? -1,
        values: [
            ['Spare space', a.avail_spare, '%'], ['Spare space limit', a.spare_thresh, '%'],
            ['Life used', a.percent_used, '%'],
            ['Switched on', a.power_cycles, 'times'], ['Power lost without warning', a.unsafe_shutdowns, 'times'],
            ['Read and write faults', a.media_errors, ''], ['Entries in the error log', a.num_err_log_entries, ''],
            ['Busy', a.ctrl_busy_time, 'minutes'],
            ['Time above the warning temperature', a.warning_temp_time, 'minutes'],
            ['Time above the critical temperature', a.critical_temp_time, 'minutes'],
        ].filter(([, v]) => v !== undefined).map(([name, v, unit]) => ({ name, value: `${v.toLocaleString()}${unit === '%' ? '%' : unit && ` ${v === 1 ? unit.slice(0, -1) : unit}`}` })),
    };
}

// Only names that mean the same for every maker.
const LIFE = ['ssd-life-left', 'media-wearout-indicator', 'percent-lifetime-remaining'];

/** SATA properties and the attribute table in the same shape. */
export function fromAta(p, table) {
    if (!p.SmartSupported || !p.SmartEnabled || !p.SmartUpdated) return null;
    const life = table.find(([, name, , value]) => LIFE.includes(name) && value >= 0 && value <= 100);
    // The units of libatasmart, which udisks passes on. 0 means that the number has no meaning.
    const unit = (v, kind) => [null, `${v}`,
        v >= 3600000 ? `${Math.round(v / 3600000)} hours` : v ? `${v / 1000} s` : '0',
        `${v} sectors`, `${kelvin(v / 1000)} °C`, `${v / 1000}%`, `${v}%`, `${v} MB`][kind];
    return {
        warnings: p.SmartFailing || p.SmartNumAttributesFailing > 0 ? ['failing'] : [],
        used: life ? 100 - life[3] : null,
        spare: null, spareLimit: null,
        temperature: kelvin(p.SmartTemperature ?? 0), hot: null,
        hours: p.SmartPowerOnSeconds > 0 ? Math.round(p.SmartPowerOnSeconds / 3600) : null,
        written: null, read: null,
        errors: 0, badSectors: Math.max(0, p.SmartNumBadSectors ?? 0),
        test: p.SmartSelftestStatus ?? '', left: p.SmartSelftestPercentRemaining ?? -1,
        values: table.map(([id, name, , value, worst, limit, pretty, kind]) => ({
            name: `${id} ${name.replaceAll('-', ' ')}`,
            value: unit(pretty, kind) ?? 'Not known',
            detail: value < 0 ? null : `Score ${value}, lowest ${worst}, fails at ${limit}`,
        })),
    };
}

function call(bus, name, path, iface, method, args = null, { ask = false, cancel = null, timeout = 8000 } = {}) {
    return new Promise((resolve, reject) => {
        bus.call(name, path, iface, method, args, null,
            ask ? Gio.DBusCallFlags.ALLOW_INTERACTIVE_AUTHORIZATION : Gio.DBusCallFlags.NONE,
            ask ? 180000 : timeout, cancel, (b, res) => {
                try { resolve(b.call_finish(res).recursiveUnpack()); } catch (e) { reject(e); }
            });
    });
}
const properties = async (bus, name, path, iface, options) =>
    (await call(bus, name, path, 'org.freedesktop.DBus.Properties', 'GetAll', new GLib.Variant('(s)', [iface]), options))[0];
const property = async (bus, name, path, iface, key, options) =>
    (await call(bus, name, path, 'org.freedesktop.DBus.Properties', 'Get', new GLib.Variant('(ss)', [iface, key]), options))[0];
// udisks writes every other character than letters and digits as _ and two hex digits.
const blockPath = (name) => `/org/freedesktop/UDisks2/block_devices/${name.replace(/[^A-Za-z0-9]/g, (c) => `_${c.charCodeAt(0).toString(16).padStart(2, '0')}`)}`;
const noOptions = () => new GLib.Variant('(a{sv})', [{}]);

async function timerState(bus, cancel) {
    try {
        const [unit] = await call(bus, SYSTEMD, ...MANAGER, 'LoadUnit', new GLib.Variant('(s)', ['fstrim.timer']), { cancel });
        const get = (iface, key) => property(bus, SYSTEMD, unit, `${SYSTEMD}.${iface}`, key, { cancel });
        if (await get('Unit', 'LoadState') !== 'loaded') return { exists: false, on: false, last: 0, next: 0 };
        const on = await get('Unit', 'ActiveState') === 'active';
        const [last, next] = await Promise.all(['LastTriggerUSec', 'NextElapseUSecRealtime'].map((key) => get('Timer', key)));
        return { exists: true, on, last: last / 1000, next: on ? next / 1000 : 0 };
    } catch { return { exists: false, on: false, last: 0, next: 0 }; }
}

const systemBus = () => Gio.DBus.system;

/**
 * Everything about the drives under `path`: [{ name, model, size, bus, rotational, object, kind, health, trim }].
 * `fresh` asks the drive again; otherwise udisks answers from its last look, at most ten minutes ago.
 * Pass `trim: false` when only health verdicts are needed (skips systemd fstrim.timer and fstab reads).
 */
export async function read(path, { fresh = false, cancel = null, files = FILES, trim = true, cache = null } = {}) {
    const under = below(path, files);
    if (!under) return [];
    const bus = systemBus();
    const timerPromise = trim ? timerState(bus, cancel) : Promise.resolve(null);
    const fstab = trim ? files.text('/etc/fstab') : null;
    const listed = trim ? inFstab(path, fstab) : false;

    const readOne = async (name) => {
        const block = `${BLOCK}/${name}`;
        const d = {
            name,
            model: files.text(`${block}/device/model`) ?? name,
            size: (files.number(`${block}/size`) ?? 0) * 512,
            bus: name.startsWith('nvme') ? 'nvme' : '',
            rotational: files.number(`${block}/queue/rotational`) === 1,
            object: null,
            iface: null,
            health: null,
            service: true,
        };
        try {
            const b = await properties(bus, UDISKS, blockPath(name), `${UDISKS}.Block`, { cancel });
            const info = await properties(bus, UDISKS, b.Drive, `${UDISKS}.Drive`, { cancel });
            d.object = b.Drive;
            d.model = info.Model || d.model;
            d.bus ||= info.ConnectionBus;
            const ifaces = d.bus === 'nvme' ? [NVME, ATA] : [ATA, NVME];
            for (const iface of ifaces) {
                try {
                    if (fresh) await call(bus, UDISKS, d.object, iface, 'SmartUpdate', noOptions(), { cancel, timeout: 20000 }).catch(() => {});
                    const p = await properties(bus, UDISKS, d.object, iface, { cancel });
                    const [attributes] = await call(bus, UDISKS, d.object, iface, 'SmartGetAttributes', noOptions(), { cancel });
                    d.health = iface === NVME ? fromNvme(p, attributes) : fromAta(p, attributes);
                    d.iface = iface;
                    break;
                } catch (e) {
                    if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED)) throw e;
                }
            }
        } catch (e) {
            if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED)) throw e;
            d.service = !e.matches?.(Gio.DBusError, Gio.DBusError.SERVICE_UNKNOWN);
        }
        return d;
    };

    const [timer, drives] = await Promise.all([
        timerPromise,
        Promise.all(under.names.map((name) => {
            if (!cache) return readOne(name);
            let pending = fresh ? null : cache.get(name);
            if (!pending) {
                pending = readOne(name);
                cache.set(name, pending);
                pending.catch(() => { if (cache.get(name) === pending) cache.delete(name); });
            }
            return pending;
        })),
    ]);

    return drives.map((base) => {
        const d = { ...base };
        if (trim) {
            const block = `${BLOCK}/${d.name}`;
            d.trim = {
                state: trimState({
                    rotational: d.rotational,
                    supported: (files.number(`${block}/queue/discard_max_bytes`) ?? 0) > 0,
                    blocked: under.blocked.has(d.name),
                    options: under.mount.options,
                    timer: timer.on,
                    listed,
                }),
                timer,
                layer: under.blocked.get(d.name) ?? null,
                // Sectors the kernel told the drive to forget since the computer started.
                bytes: Number((files.text(`${block}/stat`) ?? '').split(/\s+/)[13] ?? 0) * 512,
            };
        }
        return d;
    });
}

/** Start a 'short' or 'extended' self-test. Asks for the password. */
export const startTest = (d, type) => call(systemBus(), UDISKS, d.object, d.iface, 'SmartSelftestStart',
    new GLib.Variant('(sa{sv})', [type, {}]), { ask: true });
export const stopTest = (d) => call(systemBus(), UDISKS, d.object, d.iface, 'SmartSelftestAbort', noOptions(), { ask: true });

/** Trim every drive in /etc/fstab now, as the weekly run does. Resolves when it is done. */
export async function trimNow(cancel) {
    const bus = systemBus();
    await call(bus, SYSTEMD, ...MANAGER, 'StartUnit', new GLib.Variant('(ss)', ['fstrim.service', 'replace']), { ask: true });
    const [unit] = await call(bus, SYSTEMD, ...MANAGER, 'LoadUnit', new GLib.Variant('(s)', ['fstrim.service']), { cancel });
    for (;;) {
        await new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 700, () => { done(); return GLib.SOURCE_REMOVE; }));
        if (cancel?.is_cancelled()) return;
        const state = await property(bus, SYSTEMD, unit, `${SYSTEMD}.Unit`, 'ActiveState', { cancel });
        if (state === 'failed') throw new Error('The trim did not finish.');
        // A job that still waits for another unit leaves the state at inactive.
        if (state === 'inactive' && !(await property(bus, SYSTEMD, unit, `${SYSTEMD}.Unit`, 'Job', { cancel }))[0]) return;
    }
}

/** Turn the weekly trim on. Asks for the password. */
export async function trimWeekly() {
    const bus = systemBus();
    await call(bus, SYSTEMD, ...MANAGER, 'EnableUnitFiles', new GLib.Variant('(asbb)', [['fstrim.timer'], false, true]), { ask: true });
    await call(bus, SYSTEMD, ...MANAGER, 'StartUnit', new GLib.Variant('(ss)', ['fstrim.timer', 'replace']), { ask: true });
}

/** The command that lets trim through an encrypted volume, or null when its name is unusual. */
export const allowTrimCommand = (name) => (/^[A-Za-z0-9_.][A-Za-z0-9_.-]*$/.test(name)
    ? `sudo cryptsetup refresh --allow-discards --persistent ${name}` : null);
