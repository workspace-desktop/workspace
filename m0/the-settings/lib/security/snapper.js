// Btrfs snapshots through snapper's D-Bus service. Snapper does not use polkit: it
// lets in root and the users its configuration names, and only root may change that
// configuration. So the page can create snapshots once the user is on that list, and
// shows a command for everything else.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { call } from './units.js';

const NAME = 'org.opensuse.Snapper';
const PATH = '/org/opensuse/Snapper';
export const TIMELINE_TIMER = 'snapper-timeline.timer';
export const CLEANUP_TIMER = 'snapper-cleanup.timer';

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
const limit = (v) => (/^\d+(-\d+)?$/.test(v || '') ? v : null);

/** A snapper configuration as the page needs it. */
export function parseConfig([name, subvolume, raw]) {
    const values = Object.fromEntries(Object.entries(raw).map(([key, value]) => [decode(key), decode(value)]));
    return {
        name: decode(name),
        subvolume: decode(subvolume),
        users: (values.ALLOW_USERS || '').split(/\s+/).filter(Boolean),
        timeline: on(values.TIMELINE_CREATE),
        cleanupOff: values.TIMELINE_CLEANUP === 'no' && values.NUMBER_CLEANUP === 'no',
        timelineCleanup: on(values.TIMELINE_CLEANUP),
        numberCleanup: on(values.NUMBER_CLEANUP),
        numberLimit: limit(values.NUMBER_LIMIT),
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
export const timelineCommand = (config) => `sudo snapper -c ${q(config.name)} set-config TIMELINE_CREATE=yes`;
/** Keeps the users who already have access. */
export function accessCommand(config, user) {
    const users = [...new Set([...config.users, user])];
    if (users.some((name) => /[\s\\]/.test(name))) return null;
    return `sudo snapper -c ${q(config.name)} set-config ${q(`ALLOW_USERS=${users.join(' ')}`)} SYNC_ACL=yes`;
}

export function watchSnapshots(bus, changed) {
    const sub = bus.signal_subscribe(NAME, NAME, null, PATH, null, Gio.DBusSignalFlags.NONE, () => changed());
    return () => bus.signal_unsubscribe(sub);
}
