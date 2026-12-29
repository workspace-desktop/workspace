// Night light's config writes and the Core's night light state over the
// session bus, for the search actions, the tour, quick settings and the Settings app.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { configCandidates, fileIdentity, settingsTarget, userConfigPath, writeSettings } from './config-path.js';
import { mergeNightLight, parseState } from './night-light.js';

const CORE = ['org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1'];
const DECODER = new TextDecoder();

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
    // A link to a missing file has no config yet, and one that leads nowhere gets none.
    const target = settingsTarget(userConfigPath());
    if (target === null) return false;
    const before = fileIdentity(target);
    let doc;
    if (before !== null) {
        doc = readJson(target);
    } else {
        const seed = configCandidates().find((p) => p !== target && GLib.file_test(p, GLib.FileTest.EXISTS));
        doc = seed ? readJson(seed) : {};
    }
    if (doc === 'corrupt') return false;
    doc.nightLight = mergeNightLight(doc.nightLight, patch);
    if (settingsTarget(userConfigPath()) !== target || fileIdentity(target) !== before) return false;
    try {
        return writeSettings(target, `${JSON.stringify(doc, null, 2)}\n`);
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
