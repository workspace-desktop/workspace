// Live accent-aware app icon resolution for GJS shell components.
// Apps that set `X-Workspace-AccentIcons=true` in their .desktop entry get
// `<Icon>-<accent>` prepended to themed icon lookups using the nearest GNOME
// accent name for `shell.accent`. Path-based FileIcons stay untouched.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import {
    DEFAULT_ACCENT,
    currentAccentName,
    desktopAppIconWith,
    desktopWantsAccentIcons,
    nearestGnomeAccent,
    onAccentChange,
    registerAccentReader,
    resetAccentIconStateForTest,
    setAccentHex,
} from './accent.js';
import { resolveConfigPath } from './config-path.js';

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

registerAccentReader(readAccentFromConfig);

export {
    currentAccentName,
    desktopWantsAccentIcons,
    onAccentChange,
    resetAccentIconStateForTest,
    setAccentHex,
};

/**
 * Return a GIcon for `info`, prepending `<Icon>-<accentName>` when the entry
 * sets `X-Workspace-AccentIcons=true` and uses a themed icon.
 */
export function desktopAppIcon(info, accentName = currentAccentName()) {
    return desktopAppIconWith(Gio, info, accentName);
}
