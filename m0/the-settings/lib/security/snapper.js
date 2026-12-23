// Snapper exposes its configuration over D-Bus even when the list is private.
// Settings never needs to change the account's permissions.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { call, readUnit } from './units.js';

const NAME = 'org.opensuse.Snapper';
const PATH = '/org/opensuse/Snapper';
const TIMELINE_TIMER = 'snapper-timeline.timer';
const CLEANUP_TIMER = 'snapper-cleanup.timer';
const CRON = ['cronie.service', 'crond.service', 'cron.service'];

const snapper = (bus, method, params = null, unpack) =>
    call(bus, { name: NAME, path: PATH, iface: NAME, method, params, ...(unpack ? { unpack } : {}) });

// mountinfo writes a space as \040 and so on.
const unescapeMount = (s) => s.replace(/\\([0-7]{3})/g, (_m, o) => String.fromCharCode(parseInt(o, 8)));

/** The type of the file system that holds `path`, from /proc/self/mountinfo. */
export function fileSystemOf(path, mountinfo) {
    // The kernel resolves links in every component, including a linked parent of home.
    const fd = GLib.open(`${path}/.`, 0, 0);
    if (fd >= 0) {
        try { path = GLib.file_read_link(`/proc/self/fd/${fd}`); }
        catch (e) { return { point: '', type: null }; }
        finally { GLib.close(fd); }
    }
    let best = { point: '', type: null };
    for (const line of `${mountinfo || ''}`.split('\n')) {
        const [left, right] = line.split(' - ');
        const [root, point] = left?.split(' ').slice(3, 5) ?? [];
        if (!right || !point) continue;
        const p = unescapeMount(point);
        const holds = p === '/' || path === p || path.startsWith(`${p}/`);
        // The same folder can be mounted over: the later line is the one in use.
        if (holds && p.length >= best.point.length) best = { point: p, type: right.split(' ')[0], root, source: right.split(' ')[1] };
    }
    return { ...best, path };
}

// Snapper doubles backslashes and writes each non-ASCII byte as \xNN on D-Bus.
const encode = (s) => Array.from(new TextEncoder().encode(s), (b) =>
    b === 92 ? '\\\\' : b > 127 ? `\\x${b.toString(16)}` : String.fromCharCode(b)).join('');
const decode = (s) => s.replace(/\\\\|(?:\\x[\da-f]{2})+/gi, (part) => part === '\\\\' ? '\\'
    : new TextDecoder().decode(Uint8Array.from(part.match(/[\da-f]{2}/gi), (hex) => parseInt(hex, 16))));

const on = (v) => v === 'yes';
const limit = (v) => ((typeof v === 'string' || typeof v === 'number') && /^\d+(-\d+)?$/.test(v) ? v : null);

/** A snapper configuration as the page needs it. */
export function parseConfig([name, subvolume, raw]) {
    const values = Object.fromEntries(Object.entries(raw).map(([key, value]) => [decode(key), decode(value)]));
    return {
        name: decode(name),
        subvolume: decode(subvolume),
        timeline: on(values.TIMELINE_CREATE),
        cleanupOff: values.TIMELINE_CLEANUP === 'no' && values.NUMBER_CLEANUP === 'no',
        timelineCleanup: on(values.TIMELINE_CLEANUP),
        numberCleanup: on(values.NUMBER_CLEANUP),
        numberLimit: limit(values.NUMBER_LIMIT),
        importantLimit: limit(values.NUMBER_LIMIT_IMPORTANT),
        limits: ['hourly', 'daily', 'weekly', 'monthly', 'yearly']
            .map((unit) => [unit, limit(values[`TIMELINE_LIMIT_${unit.toUpperCase()}`])])
            .filter(([, n]) => n && n !== '0'),
    };
}

export async function listConfigs(bus) {
    const [configs] = await snapper(bus, 'ListConfigs');
    return configs.map(parseConfig);
}

const TYPES = ['single', 'before a change', 'after a change'];

/**
 * Pick the `limit` snapshots with the largest positive numbers straight from the D-Bus
 * reply without unpacking older entries or the unused userdata maps.
 */
export function unpackSnapshots(reply, limit = 10) {
    const arr = reply.get_child_value(0);
    const len = arr.n_children();
    const top = [];
    let total = 0;
    // Snapper normally returns snapshots in ascending order; scanning backwards keeps
    // the top list settled after the first `limit` entries.
    for (let i = len - 1; i >= 0; i--) {
        const num = arr.get_child_value(i).get_child_value(0).get_uint32();
        if (num <= 0) continue;
        total += 1;
        if (limit <= 0) continue;
        if (top.length === limit && num <= top[limit - 1][0]) continue;
        let at = top.length;
        while (at > 0 && num > top[at - 1][0]) at -= 1;
        top.splice(at, 0, [num, i]);
        if (top.length > limit) top.pop();
    }
    const newest = top.map(([num, idx]) => {
        const entry = arr.get_child_value(idx);
        const type = entry.get_child_value(1).get_uint16();
        return {
            num,
            type: TYPES[type] || '',
            date: Number(entry.get_child_value(3).get_int64()),
            description: decode(entry.get_child_value(5).get_string()[0]),
            cleanup: decode(entry.get_child_value(6).get_string()[0]),
        };
    });
    return { total, newest };
}

/** The newest snapshots of a configuration, newest first. Number 0 is the running system. */
export function listSnapshots(bus, config, limit = 10) {
    return snapper(bus, 'ListSnapshots', new GLib.Variant('(s)', [encode(config)]),
        (reply) => unpackSnapshots(reply, limit));
}

/** Mark the snapshot for cleanup by number. */
export async function createSnapshot(bus, config, description) {
    const [num] = await snapper(bus, 'CreateSingleSnapshot',
        new GLib.Variant('(sssa{ss})', [encode(config), encode(description), 'number', {}]));
    return num;
}

const q = GLib.shell_quote;
export const createConfigCommand = (name, path) => `sudo snapper -c ${q(name)} create-config ${q(path)}`;

export function watchSnapshots(bus, changed) {
    const sub = bus.signal_subscribe(NAME, NAME, null, PATH, null, Gio.DBusSignalFlags.NONE, () => changed());
    return () => bus.signal_unsubscribe(sub);
}

// Limit each read to a small system configuration file. Never source shell files.
const readConfig = (path) => new Promise((resolve) => {
    if (!GLib.file_test(path, GLib.FileTest.IS_REGULAR)) return resolve(null);
    Gio.File.new_for_path(path).read_async(GLib.PRIORITY_DEFAULT, null, (file, res) => {
        let stream;
        try { stream = file.read_finish(res); } catch (e) { return resolve(null); }
        stream.read_bytes_async(65537, GLib.PRIORITY_DEFAULT, null, (s, r) => {
            try {
                const bytes = s.read_bytes_finish(r);
                resolve(bytes.get_size() > 65536 ? null : new TextDecoder().decode(bytes.toArray()));
            } catch (e) { resolve(null); }
            s.close_async(GLib.PRIORITY_DEFAULT, null, null);
        });
    });
});

function configsIn(dir, suffix) {
    const files = [];
    let entries;
    try {
        entries = Gio.File.new_for_path(dir).enumerate_children('standard::name,standard::type',
            Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        for (let i = 0; i < 64; i++) {
            const info = entries.next_file(null);
            if (!info) break;
            if (info.get_file_type() === Gio.FileType.REGULAR && info.get_name().endsWith(suffix))
                files.push(`${dir}/${info.get_name()}`);
        }
    } catch (e) { /* absent or private */ }
    finally { entries?.close(null); }
    return files;
}

const yes = (value) => value === true || value === 1 || (typeof value === 'string' && /^(true|yes|on|1)$/i.test(value));
function settings(text, section = '') {
    const result = Object.create(null);
    let current = '';
    for (const line of (text || '').split('\n')) {
        const heading = line.match(/^\s*\[([^\]]+)\]/);
        if (heading) current = heading[1];
        const pair = line.match(/^\s*([\w-]+)\s*=\s*["']?([^"'#;]*)/);
        if (pair && current === section) result[pair[1].toLowerCase()] = pair[2].trim();
    }
    return result;
}

// linuxmint/timeshift, src/Core/Main.vala writes string booleans. The cron
// jobs timeshift-hourly and timeshift-boot check this schedule.
export function timeshiftConfig(text) {
    let conf;
    try { conf = JSON.parse(text); } catch (e) { return null; }
    if (!conf || yes(conf.do_first_run) || ![true, false, 'true', 'false'].includes(conf.btrfs_mode)) return null;
    const schedule = ['hourly', 'daily', 'weekly', 'monthly', 'boot']
        .filter((key) => yes(conf[`schedule_${key}`]))
        .map((key) => [key, limit(conf[`count_${key}`])]);
    return { mode: yes(conf.btrfs_mode) ? 'Btrfs' : 'rsync', schedule };
}

// Pacman lets an administrator override a packaged hook, even with /dev/null.
function pacmanHook(root, name) {
    const local = `${root}/etc/pacman.d/hooks/${name}.hook`;
    const path = GLib.file_test(local, GLib.FileTest.IS_SYMLINK) || GLib.file_test(local, GLib.FileTest.EXISTS)
        ? local : `${root}/usr/share/libalpm/hooks/${name}.hook`;
    return readConfig(path);
}

// Sources: wesbarnett/snap-pac hooks and ConfigProcessor, openSUSE/snapper
// zypp-plugin/Makefile.am, Debian debian/80snapper, dnf-plugins-extras
// doc/snapper.rst and DNF5 doc/libdnf5_plugins/actions.8.rst.
async function updateHook(root, executable) {
    const read = (path) => readConfig(root + path);
    if (executable('/usr/share/libalpm/scripts/snap-pac')) {
        const [pre, post, ini] = await Promise.all([pacmanHook(root, '05-snap-pac-pre'),
            pacmanHook(root, 'zz-snap-pac-post'), read('/etc/snap-pac.ini')]);
        if (/^Exec\s*=.*snap-pac pre\b/m.test(pre) && /^Exec\s*=.*snap-pac post\b/m.test(post)
            && yes(settings(ini, 'root').snapshot ?? 'true')) return 'snap-pac';
    }
    if (executable('/usr/lib/zypp/plugins/commit/snapper-zypp-plugin')) return 'Zypper';
    if (GLib.file_test(`${root}/etc/apt/apt.conf.d/80snapper`, GLib.FileTest.IS_REGULAR)) {
        const [apt, defaults] = await Promise.all([read('/etc/apt/apt.conf.d/80snapper'), read('/etc/default/snapper')]);
        if (/^\s*DPkg::Pre-Invoke.*snapper create/im.test(apt) && /^\s*DPkg::Post-Invoke.*snapper create/im.test(apt)
            && !yes(settings(defaults).disable_apt_snapshot)) return 'APT';
    }
    const dnf = '/etc/dnf/libdnf5-plugins';
    const files = configsIn(root + dnf + '/actions.d', '.actions');
    const plugin = await read('/etc/dnf/plugins/snapper.conf');
    if (!files.length && !plugin) return null;
    if (!yes(settings(await read('/etc/dnf/dnf.conf'), 'main').plugins ?? 'true')) return null;
    const legacy = settings(plugin, 'main');
    const dnf4 = plugin && yes(legacy.enabled) && (legacy.snapper_config ?? 'root') === 'root' ? 'DNF 4' : null;
    if (!files.length) return dnf4;
    const actions = settings(await read(`${dnf}/actions.conf`), 'main');
    if (!yes(actions.enabled)) return dnf4;
    // The two lines may stand in two files.
    const text = (await Promise.all(files.map(readConfig))).join('\n').replaceAll('\\ ', ' ');
    return /^pre_transaction:.*\bsnapper create\b/m.test(text)
        && /^post_transaction:.*\bsnapper create\b/m.test(text) ? 'DNF 5' : dnf4;
}

// Check the tools once per page visit. An installed program alone tells us
// nothing about the schedule or whether a snapshot has ever succeeded.
export async function discover(btrfs, root = '') {
    const file = (path) => GLib.file_test(root + path, GLib.FileTest.IS_REGULAR);
    const executable = (path) => file(path) && GLib.file_test(root + path, GLib.FileTest.IS_EXECUTABLE);
    const read = (path) => readConfig(root + path);
    // Installed desktop entries from btrfs-assistant, limine-snapper-sync,
    // yast/yast-snapper src/desktop and linuxmint/timeshift src.
    const app = (name, id) => {
        const path = `/usr/share/applications/${id}.desktop`;
        return file(path) ? { name, path: root + path } : null;
    };
    const ts = file('/etc/timeshift/timeshift.json') ? '/etc/timeshift/timeshift.json' : '/etc/timeshift.json';
    // Main.vala cron_job_update uses one hourly check for every interval
    // except startup. The startup job has its own file.
    // An empty file, or one with only comments, starts nothing.
    const cron = async (path) => file(path) && /^[^#\n]*\btimeshift\b/m.test(await read(path) ?? 'timeshift');
    const [hourly, boot] = await Promise.all(['/etc/cron.d/timeshift-hourly', '/etc/cron.d/timeshift-boot'].map(cron));
    const timeshift = file(ts) || hourly || boot
        ? { config: timeshiftConfig(await read(ts)), app: app('Timeshift', 'timeshift-gtk'), hourly, boot } : null;
    const snapper = btrfs && executable('/usr/bin/snapper');
    const tools = { timeshift, snapper, units: [] };
    if (timeshift?.config?.schedule.length && (hourly || boot)) tools.units.push(...CRON);
    if (!btrfs) return tools;
    if (snapper) {
        // openSUSE/snapper data/{timeline,cleanup,boot}.timer and boot.service.
        tools.units.push(TIMELINE_TIMER, CLEANUP_TIMER, 'snapper-boot.timer');
        tools.listOnce = executable('/usr/bin/pkexec');
        tools.manager = app('Btrfs Assistant', 'btrfs-assistant') || app('YaST', 'YaST2/org.opensuse.yast.Snapper')
            || app('YaST', 'org.opensuse.yast.Snapper');
        tools.restore = app('Limine Restore', 'limine-snapper-restore');
        tools.hook = await updateHook(root, executable);
        // The Limine Snapper plugin runs when its watcher service is stopped.
        if (executable('/usr/bin/limine-snapper-sync')) {
            tools.limine = executable('/usr/lib/snapper/plugins/10-limine-snapper-sync');
            if (!tools.limine) tools.units.push('limine-snapper-sync.service');
        }
        // openSUSE:Factory/grub2, 80_suse_btrfs_snapshot checks this flag.
        tools.suse = executable('/etc/grub.d/80_suse_btrfs_snapshot')
            && yes(settings(await read('/etc/default/grub')).suse_btrfs_snapshot_booting);
    }
    // hirak99/yabsnap artifacts/services and src/code/example_config.conf.
    const configs = configsIn(`${root}/etc/yabsnap/configs`, '.conf');
    if (configs.length || executable('/usr/bin/yabsnap')) {
        tools.units.push('yabsnap.timer');
        const entries = await Promise.all(configs.map(async (path) => {
            const text = await readConfig(path);
            return text === null ? null : settings(text, 'DEFAULT');
        }));
        const active = entries.filter((c) => c?.source && c.dest_prefix);
        const hook = await pacmanHook(root, '01-yabsnap-pacman-pre');
        if (active.length || entries.includes(null)) tools.yabsnap = {
            updates: /^Exec\s*=.*internal-preupdate/m.test(hook) && active.some((c) => Number(c.keep_preinstall ?? 1) > 0),
            scheduled: active.some((c) => ['hourly', 'daily', 'weekly', 'monthly', 'yearly']
                .some((key) => Number(c[`keep_${key}`] ?? (key === 'daily' ? 5 : 0)) > 0)),
        };
    }
    // Fedora's grub2.spec restricts /etc/grub.d to root. Antynea/grub-btrfs
    // also installs a public config and a systemd service.
    if (snapper || timeshift?.config?.mode === 'Btrfs' || tools.yabsnap) {
        const config = '/etc/default/grub-btrfs/config';
        if (!yes(settings(await read(config)).grub_btrfs_disable)) {
            tools.grub = file(config) || executable('/etc/grub.d/41_snapshots-btrfs');
            tools.units.push('grub-btrfsd.service');
        }
    }
    // digint/btrbk README and contrib/systemd/btrbk.timer.in.
    tools.btrbk = file('/etc/btrbk/btrbk.conf') || file('/etc/btrbk.conf');
    tools.btrbkCron = executable('/etc/cron.hourly/btrbk') || executable('/etc/cron.daily/btrbk');
    if (tools.btrbk || executable('/usr/bin/btrbk')) tools.units.push('btrbk.timer');
    return tools;
}

export async function schedules(bus, tools) {
    const states = await Promise.all((tools.units || []).map((name) =>
        readUnit(bus, name, { calendarOnly: name === TIMELINE_TIMER }).catch(() => null)));
    const units = Object.fromEntries(states.filter(Boolean).map((u) => [u.unit, u]));
    const active = (name) => !!units[name]?.active;
    const ts = tools.timeshift;
    const times = ts?.config?.schedule || [];
    const timeshift = CRON.some(active) ? times.filter(([key]) => key === 'boot' ? ts.boot : ts.hourly) : [];
    const grub = units['grub-btrfsd.service'];
    const timeline = units[TIMELINE_TIMER];
    const calendars = timeline?.type.TimersCalendar;
    return {
        timeline: timeline?.active,
        hourly: calendars?.length === 1 && /^(hourly|\*-\*-\* \*:\d\d:00)$/.test(calendars[0][1]),
        optional: timeline?.exists && !timeline.masked && !timeline.active && !timeline.startsAtBoot,
        cleanup: units[CLEANUP_TIMER]?.active,
        boot: active('snapper-boot.timer') || units['snapper-boot.timer']?.startsAtBoot,
        limine: tools.limine || active('limine-snapper-sync.service'),
        grub: grub?.active ? 'active' : tools.grub || (grub?.exists && !grub.masked) ? 'installed' : null,
        timeshift,
        yabsnap: active('yabsnap.timer'),
        btrbk: active('btrbk.timer'),
    };
}
