// systemd units for the Security pages: what state a unit is in, and turning one on
// or off. The system manager asks for permission through polkit, so this app never
// sees a password. Every state shown comes from systemd, never from a click.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const SYSTEMD = 'org.freedesktop.systemd1';
const MANAGER_PATH = '/org/freedesktop/systemd1';
const MANAGER = `${SYSTEMD}.Manager`;
const PROPS = 'org.freedesktop.DBus.Properties';

const READ_MS = 8_000;
// A polkit prompt waits for a person, so a change gets minutes, not seconds.
const PROMPT_MS = 300_000;

/**
 * One D-Bus call as a promise. `interactive` lets the service ask for permission.
 * `activate: false` never starts the service, which matters for USBGuard.
 */
export function call(bus, { name, path, iface, method, params = null, interactive = false, activate = true, unpack = (reply) => reply.recursiveUnpack() }) {
    let flags = Gio.DBusCallFlags.NONE;
    if (interactive) flags |= Gio.DBusCallFlags.ALLOW_INTERACTIVE_AUTHORIZATION;
    if (!activate) flags |= Gio.DBusCallFlags.NO_AUTO_START;
    return new Promise((resolve, reject) => {
        bus.call(name, path, iface, method, params, null, flags,
            interactive ? PROMPT_MS : READ_MS, null, (b, res) => {
                try { resolve(unpack(b.call_finish(res))); } catch (e) { reject(e); }
            });
    });
}

const REFUSED = /AccessDenied|InteractiveAuthorizationRequired|AuthFailed|NotAuthorized|PolicyKit1\.Error|no_permissions/;

/** The D-Bus name of an error, or ''. */
export function errorName(e) {
    try { return Gio.DBusError.get_remote_error(e) || ''; } catch (err) { return ''; }
}

/** An error as one plain sentence for the page. */
export function explainError(e) {
    if (REFUSED.test(errorName(e))) return 'Permission was not given, so nothing changed.';
    if (e?.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.TIMED_OUT) || /NoReply|Timeout/.test(errorName(e)))
        return 'The system did not answer in time. Try again.';
    let text = `${e?.message || e}`;
    try {
        const copy = e.copy();
        Gio.DBusError.strip_remote_error(copy);
        text = copy.message;
    } catch (err) { /* not a D-Bus error */ }
    // Snapper sends no text, only an error name such as error.create_snapshot_failed.
    if (/^org\.freedesktop\.DBus\.Error\.\w+$/.test(text))
        text = `The system reported an error: ${errorName(e).split('.').at(-1).replace(/_/g, ' ')}.`;
    return text.split('\n')[0].slice(0, 300);
}

export const manager = (bus, method, params, interactive = false) =>
    call(bus, { name: SYSTEMD, path: MANAGER_PATH, iface: MANAGER, method, params, interactive });

/** The object path of a unit, as systemd escapes it. */
export function unitPath(unit) {
    let out = '';
    for (const [i, byte] of new TextEncoder().encode(unit).entries()) {
        const c = String.fromCharCode(byte);
        out += /[A-Za-z]/.test(c) || (i > 0 && /[0-9]/.test(c)) ? c : `_${byte.toString(16).padStart(2, '0')}`;
    }
    return `${MANAGER_PATH}/unit/${out}`;
}

/** One word of an ExecStart line: systemd unescapes it back to exactly `arg`. */
export function execQuote(arg) {
    const escaped = arg.replace(/\\/g, '\\\\').replace(/"/g, '\\"').replace(/%/g, '%%').replace(/\$/g, '$$$$');
    return /^[A-Za-z0-9_@%+=:,./-]+$/.test(escaped) ? escaped : `"${escaped}"`;
}

// systemd sends over a hundred properties. Only the named ones become JS values, because
// GJS logs a warning for each "no limit" number among the rest.
const getSome = (bus, path, iface, names) => call(bus, {
    name: SYSTEMD, path, iface: PROPS, method: 'GetAll', params: new GLib.Variant('(s)', [iface]),
    unpack: (reply) => {
        const all = reply.get_child_value(0);
        return Object.fromEntries(names.map((n) => [n, all.lookup_value(n, null)?.recursiveUnpack()]));
    },
});

/**
 * The state of one unit: { unit, exists, active, failed, busy, startsAtBoot, type }.
 * `type` holds the properties of the Service or Timer interface.
 */
export async function readUnit(bus, unit, { details = false, calendarOnly = false } = {}) {
    const [path] = await manager(bus, 'LoadUnit', new GLib.Variant('(s)', [unit]));
    const u = await getSome(bus, path, `${SYSTEMD}.Unit`, ['LoadState', 'ActiveState', 'UnitFileState']);
    const exists = u.LoadState === 'loaded' || u.LoadState === 'masked';
    const [kind, names] = unit.endsWith('.timer')
        ? ['Timer', calendarOnly ? ['TimersCalendar'] : ['TimersCalendar', 'NextElapseUSecRealtime']] : ['Service', ['ExecStart']];
    return {
        unit,
        exists,
        masked: u.LoadState === 'masked',
        active: u.ActiveState === 'active' || u.ActiveState === 'reloading',
        failed: u.ActiveState === 'failed',
        busy: u.ActiveState === 'activating' || u.ActiveState === 'deactivating',
        startsAtBoot: /^enabled/.test(u.UnitFileState || ''),
        type: (details || calendarOnly) && exists ? await getSome(bus, path, `${SYSTEMD}.${kind}`, names) : {},
    };
}

/** The unit this distribution uses: a running candidate first, else an installed one. */
export async function pickUnit(bus, candidates, options) {
    const states = await Promise.all(candidates.map((c) => readUnit(bus, c, options)));
    const found = states.filter((s) => s.exists);
    return found.find((s) => s.active || s.busy) || found.find((s) => s.startsAtBoot) || found[0] || null;
}

/**
 * Turn a unit on (start now and at every boot) or off. `also` are units that have to
 * stop with it, such as the socket that would start it again. Rejects when refused.
 */
export async function setUnit(bus, unit, on, { also = [] } = {}) {
    // manage-unit-files comes first: its polkit rule covers the other two calls, so
    // there is one prompt for all of them.
    if (on) await manager(bus, 'EnableUnitFiles', new GLib.Variant('(asbb)', [[unit], false, false]), true);
    else await manager(bus, 'DisableUnitFiles', new GLib.Variant('(asb)', [[unit, ...also], false]), true);
    await manager(bus, 'Reload', null, true);
    if (on) {
        await manager(bus, 'StartUnit', new GLib.Variant('(ss)', [unit, 'replace']), true);
    } else {
        for (const u of [...also, unit]) {
            await manager(bus, 'StopUnit', new GLib.Variant('(ss)', [u, 'replace']), true).catch((e) => {
                if (!/NoSuchUnit/.test(errorName(e))) throw e;
            });
        }
    }
}

export const stopUnit = (bus, unit) => manager(bus, 'StopUnit', new GLib.Variant('(ss)', [unit, 'replace']), true);

/** Start a one-off background service. `props` is a list of [name, GLib.Variant]. */
export const startTransient = (bus, unit, props) => manager(bus, 'StartTransientUnit',
    new GLib.Variant('(ssa(sv)a(sa(sv)))', [unit, 'fail', props, []]));

/** Call `changed` when one of `units` changes state. Returns the function that stops it. */
export function watchUnits(bus, units, changed) {
    const none = Gio.DBusSignalFlags.NONE;
    const subs = units.map((u) => bus.signal_subscribe(
        SYSTEMD, PROPS, 'PropertiesChanged', unitPath(u), null, none, () => changed()));
    for (const signal of ['UnitFilesChanged', 'Reloading'])
        subs.push(bus.signal_subscribe(SYSTEMD, MANAGER, signal, MANAGER_PATH, null, none, () => changed()));
    // systemd sends these signals only while somebody asked for them.
    manager(bus, 'Subscribe', null).catch(() => {});
    return () => {
        for (const s of subs.splice(0)) bus.signal_unsubscribe(s);
    };
}
