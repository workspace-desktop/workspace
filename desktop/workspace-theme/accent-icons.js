// Live accent-aware app icon resolution for GJS shell components.
// Apps that set `X-Workspace-AccentIcons=true` in their .desktop entry get
// `<Icon>-<accent>` prepended to themed icon lookups using the nearest GNOME
// accent name for `shell.accent`. Path-based FileIcons stay untouched.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import {
    ACCENT_ICONS_KEY, DEFAULT_ACCENT, GNOME_ACCENTS, accentIconNames, nearestGnomeAccent,
} from './accent.js';
import { resolveConfigPath } from './config-path.js';

let _accentName = null;
const _listeners = new Set();

function readAccentFromConfig() {
    try {
        const active = resolveConfigPath();
        if (!active) return nearestGnomeAccent(DEFAULT_ACCENT) ?? 'blue';
        const [ok, bytes] = GLib.file_get_contents(active);
        if (!ok) return nearestGnomeAccent(DEFAULT_ACCENT) ?? 'blue';
        const cfg = JSON.parse(new TextDecoder().decode(bytes));
        const hex = cfg?.shell?.accent;
        return nearestGnomeAccent(hex) ?? 'blue';
    } catch (e) {
        return nearestGnomeAccent(DEFAULT_ACCENT) ?? 'blue';
    }
}

/** The active GNOME accent name matching `shell.accent` (default `'blue'`). */
export function currentAccentName() {
    if (_accentName === null) _accentName = readAccentFromConfig();
    return _accentName;
}

/**
 * Record the current `shell.accent` hex color. Fires `onAccentChange` listeners
 * only when the resolved GNOME accent name changes after initial setup.
 */
export function setAccentHex(hex) {
    const next = nearestGnomeAccent(hex) ?? 'blue';
    if (_accentName === null) {
        _accentName = next;
        return;
    }
    if (next === _accentName) return;
    _accentName = next;
    for (const cb of [..._listeners]) {
        try {
            cb(next);
        } catch (e) {
            logError(e, '[theme] accent icon listener failed');
        }
    }
}

/** Subscribe to changes in the active GNOME accent name. Returns an unsubscribe function. */
export function onAccentChange(cb) {
    if (typeof cb !== 'function') return () => {};
    _listeners.add(cb);
    return () => {
        _listeners.delete(cb);
    };
}

/** Whether a DesktopAppInfo opts into accent-colored icons. */
export function desktopWantsAccentIcons(info) {
    try {
        return typeof info?.get_string === 'function'
            && info.get_string(ACCENT_ICONS_KEY)?.trim() === 'true';
    } catch (e) {
        return false;
    }
}

/**
 * Return a GIcon for `info`, prepending `<Icon>-<accentName>` when the entry
 * sets `X-Workspace-AccentIcons=true` and uses a themed icon.
 */
export function desktopAppIcon(info, accentName = currentAccentName()) {
    const icon = info?.get_icon?.() ?? null;
    if (!icon || !accentName || !Object.hasOwn(GNOME_ACCENTS, accentName)) return icon;
    if (!desktopWantsAccentIcons(info)) return icon;
    if (icon instanceof Gio.FileIcon) return icon;
    if (icon instanceof Gio.ThemedIcon) {
        const names = icon.get_names();
        const next = accentIconNames(names, accentName);
        return next === names ? icon : Gio.ThemedIcon.new_from_names(next);
    }
    return icon;
}

/** Reset cached accent state and listeners (for unit tests only). */
export function resetAccentIconStateForTest() {
    _accentName = null;
    _listeners.clear();
}
