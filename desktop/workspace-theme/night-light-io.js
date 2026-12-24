// Night light's config writes and the Core's night light state over the
// session bus, for the search actions and the Settings app. Quick settings
// keeps its own synchronous writer so its module stays free of top-level gi imports.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { configCandidates, userConfigPath } from './config-path.js';
import { mergeNightLight, parseState } from './night-light.js';

const CORE = ['org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1'];
const DECODER = new TextDecoder();

function mtime(path) {
    try {
        const info = Gio.File.new_for_path(path).query_info(
            'unix::inode,time::modified,time::modified-usec,standard::size', Gio.FileQueryInfoFlags.NONE, null);
        return [info.get_attribute_uint64('unix::inode'), info.get_attribute_uint64('time::modified'),
            info.get_attribute_uint32('time::modified-usec'), info.get_size()].join(':');
    } catch (e) {
        return null;
    }
}

function readJson(path) {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) return 'corrupt';
        const doc = JSON.parse(DECODER.decode(bytes));
        return doc && typeof doc === 'object' && !Array.isArray(doc) ? doc : 'corrupt';
    } catch (e) {
        return 'corrupt';
    }
}

/**
 * Merge `patch` into `nightLight` of the user's config.json. Until that file
 * exists it starts from the config the shell runs on. Refuses (returns
 * false) when the file does not parse, or when another writer changed it
 * between the read and the write.
 */
export function patchNightLight(patch) {
    const target = userConfigPath();
    const before = mtime(target);
    let doc;
    if (before !== null) {
        doc = readJson(target);
    } else {
        const seed = configCandidates().find((p) => p !== target && GLib.file_test(p, GLib.FileTest.EXISTS));
        doc = seed ? readJson(seed) : {};
    }
    if (doc === 'corrupt') return false;
    doc.nightLight = mergeNightLight(doc.nightLight, patch);
    if (mtime(target) !== before) return false;
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(target), 0o755);
        return GLib.file_set_contents(target, `${JSON.stringify(doc, null, 2)}\n`);
    } catch (e) {
        logError(e, 'night light: could not write config.json');
        return false;
    }
}

/** Read the Core's `NightLight` state. Resolves to the parsed state or null. */
export function readState(cancellable = null) {
    return new Promise((resolve) => {
        Gio.DBus.session.call(CORE[0], CORE[1], 'org.freedesktop.DBus.Properties', 'Get',
            new GLib.Variant('(ss)', [CORE[2], 'NightLight']), new GLib.VariantType('(v)'),
            Gio.DBusCallFlags.NONE, 2000, cancellable, (c, res) => {
                try {
                    const [v] = c.call_finish(res).deepUnpack();
                    resolve(parseState(v.deepUnpack()));
                } catch (e) {
                    resolve(null);
                }
            });
    });
}

/** Call `cb(state)` whenever the Core's night light state changes. Returns an unsubscribe function. */
export function watchState(cb) {
    const conn = Gio.DBus.session;
    let subId = conn.signal_subscribe(CORE[0], 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
        CORE[1], CORE[2], Gio.DBusSignalFlags.NONE, (_c, _s, _p, _i, _m, params) => {
            try {
                const [, changed] = params.deepUnpack();
                if (changed.NightLight) cb(parseState(changed.NightLight.deepUnpack()));
            } catch (e) {
                logError(e, 'night light: state signal');
            }
        });
    return () => {
        if (!subId) return;
        const id = subId;
        subId = 0;
        conn.signal_unsubscribe(id);
    };
}

/** Show `kelvin` on the screens now (0 ends it). Shell components only. */
export function preview(kelvin) {
    Gio.DBus.session.call(CORE[0], CORE[1], CORE[2], 'PreviewNightLight',
        new GLib.Variant('(u)', [Math.max(0, Math.round(kelvin))]), null,
        Gio.DBusCallFlags.NONE, 1000, null, (c, res) => {
            try {
                c.call_finish(res);
            } catch (e) { /* the Core restarting, or a nested session without it */ }
        });
}
