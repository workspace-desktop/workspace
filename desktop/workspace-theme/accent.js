// The text color that reads on the accent color. No gi imports: node and gjs both
// load this file.

/** GNOME's named accents (org.gnome.desktop.interface accent-color) and libadwaita's colors for them. */
export const GNOME_ACCENTS = Object.freeze({
    blue: '#3584e4',
    teal: '#2190a4',
    green: '#3a944a',
    yellow: '#c88800',
    orange: '#ed5b00',
    red: '#e62d42',
    pink: '#d56199',
    purple: '#9141ac',
    slate: '#6f8396',
});

/** The shell's accent when `shell.accent` is unset or invalid, as workspace-theme draws it. */
export const DEFAULT_ACCENT_NAME = 'green';
export const DEFAULT_ACCENT = GNOME_ACCENTS[DEFAULT_ACCENT_NAME];

/** Desktop entry key opting an app into `<Icon>-<accent>` icon variants. */
export const ACCENT_ICONS_KEY = 'X-Workspace-AccentIcons';

const HEX = /^#[0-9a-fA-F]{6}$/;
const UTF8 = new TextEncoder();

let _accentName = null;
let _configReader = null;
const _listeners = new Set();

/** `hex` trimmed and lowercased when it is #rrggbb, else null. */
export function parseHex(hex) {
    if (typeof hex !== 'string') return null;
    const t = hex.trim();
    return HEX.test(t) ? t.toLowerCase() : null;
}

function oklab(hex) {
    const lin = (i) => {
        const c = parseInt(hex.slice(i, i + 2), 16) / 255;
        return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    };
    const r = lin(1), g = lin(3), b = lin(5);
    const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
    const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
    const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
    return {
        L: 0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
        a: 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        b: 0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    };
}

// Below this OKLab chroma a color reads as grey, and grey is GNOME's slate.
const GREY_CHROMA = 0.05;

/**
 * The GNOME accent name closest to `hex`, or null for an invalid color. Greys
 * map to slate. Every other color goes to the named accent with the nearest hue,
 * so a pale or a dark blue is still blue: GNOME's names are hues, and its own
 * apps pick the lightness.
 */
export function nearestGnomeAccent(hex) {
    const h = parseHex(hex);
    if (!h) return null;
    for (const [name, value] of Object.entries(GNOME_ACCENTS)) if (value === h) return name;
    const c = oklab(h);
    if (Math.hypot(c.a, c.b) < GREY_CHROMA) return 'slate';
    const hue = Math.atan2(c.b, c.a);
    let best = null;
    let bestD = Infinity;
    for (const [name, value] of Object.entries(GNOME_ACCENTS)) {
        if (name === 'slate') continue;
        const o = oklab(value);
        let d = Math.abs(Math.atan2(o.b, o.a) - hue);
        if (d > Math.PI) d = 2 * Math.PI - d;
        if (d < bestD) {
            bestD = d;
            best = name;
        }
    }
    return best;
}

/**
 * Prepend `<base>-<accentName>` to a themed icon name list when `base` is a
 * safe icon file name and `accentName` is one of GNOME's named accents.
 */
export function accentIconNames(names, accentName) {
    if (!Array.isArray(names) || names.length === 0) return names;
    if (typeof accentName !== 'string' || !Object.hasOwn(GNOME_ACCENTS, accentName)) return names;
    const base = names[0];
    if (typeof base !== 'string' || !base || base.startsWith('.') || base.includes('..')) return names;
    if (base.includes('/') || base.includes('\0') || base.includes('\n')) return names;
    const stripped = base.replace(/\.(png|svg|xpm)$/i, '');
    if (!stripped || stripped.startsWith('.') || stripped.includes('..')) return names;
    const variant = `${stripped}-${accentName}`;
    if (UTF8.encode(variant).length > 255) return names;
    return [variant, ...names.filter((n) => n !== variant)];
}

/** Register a reader callback used by `currentAccentName()` before `setAccentHex()` runs. */
export function registerAccentReader(fn) {
    _configReader = typeof fn === 'function' ? fn : null;
}

/** The active GNOME accent name matching `shell.accent` (`DEFAULT_ACCENT_NAME` without one). */
export function currentAccentName() {
    if (_accentName === null && _configReader) _accentName = _configReader();
    return _accentName ?? DEFAULT_ACCENT_NAME;
}

/**
 * Record the current `shell.accent` hex color. Fires `onAccentChange` listeners
 * only when the resolved GNOME accent name changes after initial setup.
 */
export function setAccentHex(hex) {
    const next = nearestGnomeAccent(hex) ?? DEFAULT_ACCENT_NAME;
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
            if (typeof globalThis.logError === 'function') globalThis.logError(e, '[theme] accent icon listener failed');
            else console.error('[theme] accent icon listener failed', e);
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
 * Return a GIcon for `info` using the supplied `Gio` module, prepending
 * `<Icon>-<accentName>` when the entry sets `X-Workspace-AccentIcons=true`
 * and uses a themed icon.
 */
export function desktopAppIconWith(Gio, info, accentName = currentAccentName()) {
    const icon = info?.get_icon?.() ?? null;
    if (!icon || !Gio || !accentName || !Object.hasOwn(GNOME_ACCENTS, accentName)) return icon;
    if (!desktopWantsAccentIcons(info)) return icon;
    if (Gio.FileIcon && icon instanceof Gio.FileIcon) return icon;
    if (Gio.ThemedIcon && icon instanceof Gio.ThemedIcon) {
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

/**
 * White unless its contrast on `hex` (#rrggbb) falls below the requested ratio.
 * Controls use 3:1. Body text needs 4.5:1.
 */
export function accentForeground(hex, minimum = 3) {
    if (typeof hex !== 'string' || !/^#[0-9a-fA-F]{6}$/.test(hex)) return '#ffffff';
    const lin = (i) => {
        const c = parseInt(hex.slice(i, i + 2), 16) / 255;
        return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    };
    const l = 0.2126 * lin(1) + 0.7152 * lin(3) + 0.0722 * lin(5);
    return 1.05 / (l + 0.05) >= minimum ? '#ffffff' : '#000000';
}

/**
 * `shell.accentFromTheme`: `{ value, previous }` while `shell.accent` is `value`, the
 * color a theme brought. `previous` is the user's own accent, null for none. With any
 * other accent in place the user has picked one since, and the record means nothing.
 */
export const ACCENT_MARK = 'accentFromTheme';

/** Whether the accent in `shell` is the one a theme brought. */
export const accentIsThemes = (shell) => Boolean(shell?.accent) && shell[ACCENT_MARK]?.value === shell.accent;

/**
 * `shell` with the accent of the theme that is being chosen: `own` (#rrggbb), or null
 * for a theme without one, which gives back the user's.
 */
export function shellForTheme(shell, own) {
    const { [ACCENT_MARK]: mark, ...next } = shell && typeof shell === 'object' && !Array.isArray(shell) ? shell : {};
    const previous = (accentIsThemes(shell) ? mark.previous : next.accent) ?? null;
    if (own) return { ...next, accent: own, [ACCENT_MARK]: { value: own, previous } };
    if (previous === null) delete next.accent;
    else next.accent = previous;
    return next;
}

/** Define the accent, its foreground colors and text selection below the user theme. */
export function accentDefinitionsCss(hex) {
    const safe = typeof hex === 'string' && /^#[0-9a-fA-F]{6}$/.test(hex) ? hex : DEFAULT_ACCENT;
    return (
        `@define-color workspace_accent ${safe};` +
        `@define-color workspace_accent_fg ${accentForeground(safe)};` +
        `@define-color workspace_accent_text ${accentForeground(safe, 4.5)};` +
        'selection { background-color: alpha(@workspace_accent, 0.35); }'
    );
}

// Darker edge for a fill in the accent, and the hover and press fills. The
// hover mixes toward the text color, so it is lighter on a dark accent and
// darker on a pale one, and always visible.
const EDGE = 'shade(@workspace_accent, 0.8)';
const HOVER = 'mix(@workspace_accent, @workspace_accent_fg, 0.12)';
// The small mark on a check needs 3:1. A darker fill keeps it for a white mark,
// and a black mark only sits on accents pale enough to spare the difference.
const MARK_HOVER = 'shade(@workspace_accent, 0.92)';
const PRESS = 'shade(@workspace_accent, 0.86)';

/**
 * The parts of the stock widgets that carry no accent: boxes and rings that are
 * off, slider and switch tracks, lists and tooltips. They take the text color
 * around them. A shell window can be dark while GTK is light, and GTK's own white
 * boxes, tracks and lists are then wrong or invisible on it. Loaded with
 * ACCENT_WIDGET_CSS, before it.
 */
export const BASE_WIDGET_CSS = [
    'check, radio { background: alpha(currentColor, 0.07); border-color: alpha(currentColor, 0.62); box-shadow: none; color: inherit; }',
    'check:hover, radio:hover { background: alpha(currentColor, 0.16); }',
    'check:active, radio:active { background: alpha(currentColor, 0.26); }',
    'check:disabled, radio:disabled, switch:disabled, scale:disabled > trough { opacity: 0.5; }',
    'switch, scale > trough, progressbar > trough { background: alpha(currentColor, 0.2); border-color: alpha(currentColor, 0.16); box-shadow: none; color: inherit; }',
    'switch > slider, scale > trough > slider { background: #ffffff; border-color: alpha(#000000, 0.28); }',
    // GTK gives a slider with tick marks a pointed picture as its handle, in a
    // square box. Painting over the picture leaves the square, so every handle
    // gets the size and the shape of the plain one.
    'scale > trough > slider { min-width: 18px; min-height: 18px; margin: -9px; border-width: 1px; border-style: solid; border-radius: 99px; box-shadow: 0 1px 2px alpha(#000000, 0.14); }',
    'list, listview { background: none; color: inherit; }',
    '.boxed-list { border-color: alpha(currentColor, 0.16); }',
    'separator { background: alpha(currentColor, 0.14); }',
    // One look for every tooltip: opaque, because nothing blurs behind it.
    'tooltip.background { background: #2a2a30; color: #f5f5f7; border: 1px solid #4a4a52; border-radius: 8px; box-shadow: none; padding: 0; }',
    'tooltip.background > box { padding: 6px 10px; }',
    'tooltip.background label { color: inherit; opacity: 1; }',
    // One title bar for every window: 42 px and a line below. It is a little darker
    // than its window, unless the theme gives it a color.
    'headerbar { min-height: 42px; padding: 0 9px; background: alpha(#000000, 0.12); color: inherit; border: none; border-bottom: 1px solid alpha(currentColor, 0.08); box-shadow: none; }',
    'headerbar > windowhandle > box > box { border-spacing: 12px; }',
    'headerbar button { margin-top: 4px; margin-bottom: 4px; }',
].join('\n');

/**
 * The window buttons: a circle of 24 px with a glyph of 16 px. theme.js loads this
 * above the user theme, because a theme's rule for every button in a window would
 * change their shape. Glyph and circle have the title bar's color, or the theme's for them.
 *
 * The circle is on the image, because the button fills the height of the title bar.
 * Newer GTK gives the image a minimum size of its own, so it is set here. A button
 * with the class `window-button` looks the same, and with `close` too it turns red
 * like the close button of a window.
 */
export const WINDOW_BUTTON_CSS = [
    'windowcontrols { margin: 0; border-spacing: 12px; }',
    'windowcontrols button, button.window-button { min-width: 24px; min-height: 24px; margin: 0; padding: 0; border: none; border-radius: 99px; background: none; box-shadow: none; color: inherit; }',
    'windowcontrols button > image, button.window-button > image { -gtk-icon-size: 16px; min-width: 16px; min-height: 16px; margin: 0; padding: 4px; border: none; border-radius: 99px; background: alpha(currentColor, 0.1); box-shadow: none; }',
    'windowcontrols button:hover > image, button.window-button:hover > image { background: alpha(currentColor, 0.2); }',
    'windowcontrols button:active > image, button.window-button:active > image { background: alpha(currentColor, 0.3); }',
    'windowcontrols button.close:hover > image, button.window-button.close:hover > image { background: #d6303a; color: #ffffff; }',
    'windowcontrols button.close:active > image, button.window-button.close:active > image { background: #a8232b; color: #ffffff; }',
].join('\n');

/**
 * The stock GTK widgets in the accent: switches, checks, radios, sliders,
 * progress bars, suggested-action buttons, selected rows and focus rings.
 *
 * theme.js loads this BELOW the components' own styles and above the GTK theme.
 * GTK's built-in theme paints suggested-action buttons, checks and radios with a
 * blue background-image, so a rule that sets only background-color leaves them
 * blue. Each rule here uses the `background` shorthand, which clears the image.
 * A component that styles one of these widgets on purpose (a neutral sidebar
 * selection, a red destructive button) keeps its own look, because its style
 * sheet sits above this one. Destructive buttons are not touched.
 */
export const ACCENT_WIDGET_CSS = [
    `switch:checked { background: @workspace_accent; border-color: ${EDGE}; color: @workspace_accent_fg; }`,
    `switch:checked > slider { border-color: ${EDGE}; }`,
    'check:checked, radio:checked, check:indeterminate, radio:indeterminate {' +
        ` background: @workspace_accent; border-color: ${EDGE}; color: @workspace_accent_fg; }`,
    `check:checked:hover, radio:checked:hover, check:indeterminate:hover, radio:indeterminate:hover { background: ${MARK_HOVER}; }`,
    'button.suggested-action:not(.flat):not(:disabled) {' +
        ` background: @workspace_accent; border-color: ${EDGE}; color: @workspace_accent_fg; }`,
    `button.suggested-action:not(.flat):not(:disabled):hover { background: ${HOVER}; }`,
    'button.suggested-action:not(.flat):not(:disabled):active,' +
        ` button.suggested-action:not(.flat):not(:disabled):checked { background: ${PRESS}; }`,
    'button.suggested-action.flat { color: @workspace_accent; }',
    'scale > trough > highlight, progressbar > trough > progress { background: @workspace_accent; border-color: @workspace_accent; }',
    'row:selected, .view:selected, flowbox > flowboxchild:selected, gridview > child:selected,' +
        ' calendar > grid > label.day-number:selected { background: @workspace_accent; color: @workspace_accent_fg; }',
    // Focus rings. On a widget filled with the accent the ring takes the text
    // color, as GTK's own theme draws it white there.
    '*:focus-visible, entry:focus-within, spinbutton:focus-within, scale:focus-visible > trough { outline-color: alpha(@workspace_accent, 0.6); }',
    'button.suggested-action:focus-visible, row:selected:focus-visible, row:selected *:focus-visible,' +
        ' flowbox > flowboxchild:selected:focus-visible, gridview > child:selected:focus-visible' +
        ' { outline-color: alpha(@workspace_accent_fg, 0.8); }',
].join('\n');
