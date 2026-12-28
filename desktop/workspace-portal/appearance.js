// What workspace-portal hands apps about the shell's look: the values for the
// settings portal (org.freedesktop.appearance and the GNOME namespaces), and the
// GNOME settings keys the shell mirrors its own config into. No gi imports, so
// node can test it; portal.js does the GSettings and D-Bus work.
//
// One direction only. config.json is the source, GNOME settings are written from
// it, and nothing here ever reads GNOME settings back into the config.

import {
    ACCENT_MARK, DEFAULT_ACCENT, GNOME_ACCENTS, accentIsThemes, nearestGnomeAccent, parseHex,
} from '../workspace-theme/accent.js';

export { DEFAULT_ACCENT, GNOME_ACCENTS, nearestGnomeAccent, parseHex };

/** `hex` as the portal's accent-color triple, red, green and blue from 0 to 1. */
export function portalRgb(hex) {
    const h = parseHex(hex) || DEFAULT_ACCENT;
    return [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16) / 255);
}

const isObject = (v) => Boolean(v) && typeof v === 'object' && !Array.isArray(v);

/**
 * What the shell asks apps to look like, from a parsed config.json (or anything
 * else, which reads as the defaults): `sync` is false only when
 * `shell.applyAppearanceToApps` is exactly false, and `accent` is always a valid
 * #rrggbb, the shell's default when the config has none. `chosen` is whether the
 * user picked one: a theme can bring its own (workspace-theme/accent.js `ACCENT_MARK`).
 */
export function shellAppearance(config) {
    const shell = isObject(config) && isObject(config.shell) ? config.shell : {};
    const accent = parseHex(shell.accent);
    return {
        sync: shell.applyAppearanceToApps !== false,
        accent: accent || DEFAULT_ACCENT,
        chosen: Boolean(parseHex(accentIsThemes(shell) ? shell[ACCENT_MARK].previous : shell.accent)),
    };
}

/** The "Other apps" switches, `shell.styleGtkApps` and `shell.styleQtApps`. Off unless exactly true. */
export function appStyleSwitches(config) {
    const shell = isObject(config) && isObject(config.shell) ? config.shell : {};
    return { gtk: shell.styleGtkApps === true, qt: shell.styleQtApps === true };
}

/**
 * The org.gnome.desktop.interface writes that bring GNOME settings in line with
 * the shell: a list of [key, value] for the keys whose stored value differs.
 * `current` holds the stored values, `keys` the keys the installed schema has
 * (accent-color is new in GNOME 47). Nothing at all when the sync is off.
 */
export function gnomeWrites(appearance, current, keys) {
    if (!appearance || !appearance.sync) return [];
    const writes = [];
    const has = (k) => keys && (keys instanceof Set ? keys.has(k) : keys.includes(k));
    if (has('accent-color')) {
        const name = nearestGnomeAccent(appearance.accent);
        if (name && current['accent-color'] !== name) writes.push(['accent-color', name]);
    }
    return writes;
}

/**
 * Whether the shell's appearance changed in a way GNOME settings should hear
 * about: the first look (`prev` null, at start), the switch, or the accent's
 * GNOME name. The first look counts only when the user chose an accent, so somebody
 * who just tries Workspace, or a theme with its own accent, keeps the one they have in
 * GNOME. config.json is written
 * for many other reasons (the bar saves its layout there), and a write that leaves
 * these alone must not put the shell's accent back over one the user just set by
 * hand in GNOME settings.
 */
export function syncNeeded(prev, next) {
    if (!next) return false;
    if (!prev) return next.chosen;
    if (prev.sync !== next.sync) return true;
    if (!prev.chosen && !next.chosen) return false;
    return nearestGnomeAccent(prev.accent) !== nearestGnomeAccent(next.accent);
}

/** org.gnome.desktop.interface color-scheme as the portal's number: 0 none, 1 dark, 2 light. */
export function portalColorScheme(value) {
    switch (value) {
        case 'prefer-dark': return 1;
        case 'prefer-light': return 2;
        case 'default': return 0;
        default: return 1; // no schema: the shell is dark by default
    }
}

/**
 * The org.freedesktop.appearance namespace, as { key: [signature, value] }.
 * `gnome` holds what GNOME settings say (any field may be missing):
 * colorScheme, accentColor (a name), highContrast, enableAnimations.
 *
 * The accent is the shell's own color while the sync is on, so a toolkit that
 * can draw any color gets the shell's, not GNOME's nearest name (libadwaita
 * still picks the nearest of its own nine). With the sync off, GNOME settings are what the user manages, so the portal serves
 * their named accent instead.
 */
export function appearanceNamespace(appearance, gnome = {}) {
    const out = {
        'color-scheme': ['u', portalColorScheme(gnome.colorScheme)],
        contrast: ['u', gnome.highContrast === true ? 1 : 0],
        'reduced-motion': ['u', gnome.enableAnimations === false ? 1 : 0],
    };
    let accent = null;
    if (appearance && appearance.sync) accent = appearance.accent;
    else if (typeof gnome.accentColor === 'string' && GNOME_ACCENTS[gnome.accentColor])
        accent = GNOME_ACCENTS[gnome.accentColor];
    if (accent) out['accent-color'] = ['(ddd)', portalRgb(accent)];
    return out;
}

/**
 * The value that tells apps a setting no longer has one, for SettingChanged,
 * which must carry a value. The portal spec reads an accent-color outside 0..1
 * as unset; the other keys this backend serves never go away. Null for a key
 * with no such value.
 */
export function unsetValue(ns, key) {
    if (ns === 'org.freedesktop.appearance' && key === 'accent-color') return ['(ddd)', [-1, -1, -1]];
    return null;
}

/**
 * Whether a ReadAll request for `requested` covers namespace `ns`. An empty list
 * or an empty string means every namespace. A trailing `*` matches any namespace
 * that starts with the text before it (the portal spec's glob). Any other entry
 * matches the namespace itself and, as the backend always did, the namespaces
 * below it.
 */
export function namespaceWanted(requested, ns) {
    if (!Array.isArray(requested) || requested.length === 0) return true;
    return requested.some((r) => {
        if (typeof r !== 'string') return false;
        if (r === '' || r === '*') return true;
        if (r.endsWith('*')) return ns.startsWith(r.slice(0, -1));
        return ns === r || ns.startsWith(`${r}.`);
    });
}

/**
 * The GNOME settings the portal passes through for apps that read GNOME's own
 * keys through it (GTK in a Flatpak sandbox reads its fonts, icon and cursor
 * themes and animation switch there). Each entry has a schema id and the keys
 * to serve, or null for every key the schema has.
 */
export const GNOME_NAMESPACES = Object.freeze({
    'org.gnome.desktop.interface': null,
    'org.gnome.desktop.privacy': Object.freeze(['remember-recent-files', 'recent-files-max-age']),
    'org.gnome.desktop.a11y.interface': Object.freeze(['high-contrast', 'show-status-shapes']),
    'org.gnome.desktop.wm.preferences': Object.freeze([
        'button-layout', 'titlebar-font', 'titlebar-uses-system-font',
        'action-double-click-titlebar', 'action-middle-click-titlebar', 'action-right-click-titlebar',
    ]),
});

// Match the Core's login values, even when the session overrides GNOME's
// defaults. Leave keys without an override to the GNOME settings watcher.
export function cursorSettings(theme, size) {
    const out = {};
    if (theme && theme !== '.' && theme !== '..' && !theme.includes('/'))
        out['cursor-theme'] = ['s', theme];
    if (/^[0-9]+$/.test(size) && Number(size) >= 8 && Number(size) <= 256)
        out['cursor-size'] = ['i', Number(size)];
    return out;
}
