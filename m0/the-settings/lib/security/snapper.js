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

const snapper = (bus, method, params = null) => call(bus, { name: NAME, path: PATH, iface: NAME, method, params });

// mountinfo writes a space as \040 and so on.
const unescapeMount = (s) => s.replace(/\\([0-7]{3})/g, (_m, o) => String.fromCharCode(parseInt(o, 8)));

/** The type of the file system that holds `path`, from /proc/self/mountinfo. */
export function fileSystemOf(path, mountinfo) {
    let best = { point: '', type: null };
    for (const line of `${mountinfo || ''}`.split('\n')) {
        const [left, right] = line.split(' - ');
        const point = left?.split(' ')[4];
        if (!right || !point) continue;
        const p = unescapeMount(point);
        const holds = p === '/' || path === p || path.startsWith(`${p}/`);
        // The same folder can be mounted over: the later line is the one in use.
        if (holds && p.length >= best.point.length) best = { point: p, type: right.split(' ')[0] };
    }
    return best;
}

const on = (v) => v === 'yes';
const number = (v) => (/^\d+(-\d+)?$/.test(v || '') ? Number(v.split('-').at(-1)) : 0);

/** A snapper configuration as the page needs it. */
export function parseConfig([name, subvolume, values]) {
    return {
        name,
        subvolume,
        users: `${values.ALLOW_USERS || ''}`.split(/\s+/).filter(Boolean),
        timeline: on(values.TIMELINE_CREATE),
        timelineCleanup: on(values.TIMELINE_CLEANUP),
        numberCleanup: on(values.NUMBER_CLEANUP),
        numberLimit: number(values.NUMBER_LIMIT),
        limits: ['hourly', 'daily', 'weekly', 'monthly', 'yearly']
            .map((unit) => [unit, number(values[`TIMELINE_LIMIT_${unit.toUpperCase()}`])])
            .filter(([, n]) => n > 0),
    };
}

export async function listConfigs(bus) {
    const [configs] = await snapper(bus, 'ListConfigs');
    return configs.map(parseConfig);
}

const TYPES = ['single', 'before a change', 'after a change'];

/** The newest snapshots of a configuration, newest first. Number 0 is the running system. */
export async function listSnapshots(bus, config, limit = 10) {
    const [rows] = await snapper(bus, 'ListSnapshots', new GLib.Variant('(s)', [config]));
    const all = rows.filter(([num]) => num > 0).map(([num, type, , date, , description, cleanup]) => ({
        num, type: TYPES[type] || '', date: Number(date), description: `${description}`, cleanup,
    })).sort((a, b) => b.num - a.num);
    return { total: all.length, newest: all.slice(0, limit) };
}

/** Create a snapshot that the clean-up by number removes when enough newer ones exist. */
export async function createSnapshot(bus, config, description) {
    const [num] = await snapper(bus, 'CreateSingleSnapshot',
        new GLib.Variant('(sssa{ss})', [config, description, 'number', {}]));
    return num;
}

const q = GLib.shell_quote;
export const createConfigCommand = (name, path) => `sudo snapper -c ${q(name)} create-config ${q(path)}`;
export const timelineCommand = (config) => `sudo snapper -c ${q(config.name)} set-config TIMELINE_CREATE=yes`;
/** Keeps the users who already have access. */
export const accessCommand = (config, user) => `sudo snapper -c ${q(config.name)} set-config `
    + `${q(`ALLOW_USERS=${[...new Set([...config.users, user])].join(' ')}`)} SYNC_ACL=yes`;

export function watchSnapshots(bus, changed) {
    const sub = bus.signal_subscribe(NAME, NAME, null, PATH, null, Gio.DBusSignalFlags.NONE, () => changed());
    return () => bus.signal_unsubscribe(sub);
}
