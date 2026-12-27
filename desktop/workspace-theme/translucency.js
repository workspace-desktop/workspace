// Translucent shell surfaces: the pure rules, no GTK. theme.js turns them into
// one CSS provider; workspace-bar uses them for per-bar overrides; workspace-settings uses
// them to read and write the `shell` config object. Node and gjs both load
// this file, so it must not import gi:// modules.
//
// config.json:
//   "shell": { "blur": true, "blurStrength": 5, "transparency": 0.25 }
//   "bars": [ { ..., "transparency": 0.4, "blur": false } ]   (absent or null = inherit)
//
// A surface background gets alpha = 1 - transparency. Without blur behind it
// (Core1.BlurActive false or absent, or a bar that turned blur off) the alpha
// never drops below UNBLURRED_MIN_ALPHA, so text over a busy window stays
// readable.

import { ACCENT_MARK, accentIsThemes, shellForTheme } from './accent.js';

export const DEFAULTS = Object.freeze({ blur: true, blurStrength: 5, transparency: 0.25 });
export const MAX_TRANSPARENCY = 0.8;
export const MIN_STRENGTH = 1;
export const MAX_STRENGTH = 10;
export const UNBLURRED_MIN_ALPHA = 0.92;
// A sheet people read and type in (the Magic Cursor) stays at least this solid
// over blur. With it, body text keeps a contrast of 4.5 to 1 over plain black
// and plain white in both schemes.
export const READING_MIN_ALPHA = 0.78;

const isObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);

/** A transparency value clamped to 0..MAX_TRANSPARENCY, or null when it is not a number. */
export function clampTransparency(v) {
    if (typeof v !== 'number' || !Number.isFinite(v)) return null;
    return Math.min(MAX_TRANSPARENCY, Math.max(0, v));
}

/** `shell` from config.json with every translucency key valid. Wrong types fall back to the defaults. */
export function shellTranslucency(shell) {
    const s = isObject(shell) ? shell : {};
    const t = clampTransparency(s.transparency);
    const k = s.blurStrength;
    return {
        blur: typeof s.blur === 'boolean' ? s.blur : DEFAULTS.blur,
        blurStrength: typeof k === 'number' && Number.isFinite(k)
            ? Math.min(MAX_STRENGTH, Math.max(MIN_STRENGTH, Math.round(k)))
            : DEFAULTS.blurStrength,
        transparency: t === null ? DEFAULTS.transparency : t,
    };
}

/** A bar's own overrides. null means the bar inherits the `shell` value. */
export function barTranslucency(bar) {
    const b = isObject(bar) ? bar : {};
    return {
        transparency: clampTransparency(b.transparency),
        blur: typeof b.blur === 'boolean' ? b.blur : null,
    };
}

/**
 * Background alpha for a surface, rounded to whole percent so equal settings
 * produce equal CSS. `blurred` says whether the compositor blurs behind it.
 */
export function surfaceAlpha(transparency, blurred) {
    const t = clampTransparency(transparency) ?? DEFAULTS.transparency;
    let a = 1 - t;
    if (!blurred) a = Math.max(a, UNBLURRED_MIN_ALPHA);
    return Math.round(a * 100) / 100;
}

/**
 * Alpha for the shared surfaces (popovers, notifications, launcher, app grid,
 * bars without overrides). `blurActive` is Core1.BlurActive, which already
 * includes the global switch. `minAlpha` is the least this process may have.
 */
export function sharedAlpha(shell, blurActive, minAlpha = 0) {
    return Math.max(minAlpha, surfaceAlpha(shellTranslucency(shell).transparency, blurActive === true));
}

/**
 * Alpha for the `_glass` tokens: a surface at `alpha`, made clearer while the
 * compositor blurs behind it so the color underneath shows. Opaque stays
 * opaque, and a surface the user already made half clear or clearer is left as
 * it is. Without blur it is `alpha`, so the readability floor holds.
 */
export function glassAlpha(alpha, blurred, minAlpha = 0) {
    if (!blurred) return alpha;
    return Math.max(minAlpha, Math.round(Math.max(alpha ** 1.75, Math.min(alpha, 0.5)) * 100) / 100);
}

/**
 * Alpha for one bar. A bar that turns blur off is capped like an unblurred
 * surface. A bar that turns blur on while the global switch is off is capped
 * too: BlurActive is false then, so this process cannot tell whether the
 * renderer could blur it.
 */
export function barAlpha(shell, bar, blurActive) {
    const s = shellTranslucency(shell);
    const o = barTranslucency(bar);
    const blur = (o.blur ?? s.blur) && !onUnblurredLayer(bar);
    const t = o.transparency ?? s.transparency;
    return surfaceAlpha(t, blur && blurActive === true);
}

/**
 * The compositor blurs bars on the top and overlay layers only. A bar on the
 * bottom or background layer, and its popovers, get nothing blurred behind
 * them, so they are capped like a bar with blur off.
 */
function onUnblurredLayer(bar) {
    return isObject(bar) && (bar.layer === 'bottom' || bar.layer === 'background');
}

/** True when a bar needs its own CSS class: an override, or a layer without blur. */
export function barHasOverride(bar) {
    const o = barTranslucency(bar);
    return o.transparency !== null || o.blur !== null || onUnblurredLayer(bar);
}

/**
 * The generated named colors. Three tints, each with a matching `_bg` that
 * carries the alpha:
 *   workspace_surface_tint   bars and the launcher; follows the GTK theme (light or dark)
 *   workspace_panel_tint     popovers, quick settings, notification toasts (dark panels);
 *                           workspace_panel_fg is the text on them, so a theme with a
 *                           light panel tint sets a dark one
 *   workspace_backdrop_tint  free for themes: the app grid sits over the overview's own
 *                           dimmed backdrop, so nothing of the shell's paints with it
 * A theme.css (USER priority, above this provider) may redefine any tint to
 * recolor the surface and keep the transparency, or redefine a `_bg` to pin
 * its own alpha. Each tint also has a `_glass` at `glass` (see glassAlpha), for
 * themes that let more of the blurred background through.
 */
export function tintCss(alpha, glass = alpha) {
    const unit = (v) => (Number.isFinite(v) ? Math.min(1, Math.max(0, v)) : 1);
    const a = unit(alpha);
    const g = unit(glass);
    return (
        '@define-color workspace_surface_tint @theme_bg_color;\n' +
        '@define-color workspace_panel_tint #1c1c22;\n' +
        '@define-color workspace_panel_fg #eceaf0;\n' +
        '@define-color workspace_backdrop_tint #101216;\n' +
        `@define-color workspace_surface_bg alpha(@workspace_surface_tint, ${a});\n` +
        `@define-color workspace_panel_bg alpha(@workspace_panel_tint, ${a});\n` +
        `@define-color workspace_backdrop_bg alpha(@workspace_backdrop_tint, ${a});\n` +
        `@define-color workspace_surface_glass alpha(@workspace_surface_tint, ${g});\n` +
        `@define-color workspace_panel_glass alpha(@workspace_panel_tint, ${g});\n` +
        '@define-color workspace_arrow_bg @workspace_panel_bg;\n'
    );
}

/** CSS class name for a bar alpha (0..1), e.g. 0.75 -> "bar-alpha-75". */
export function barAlphaClass(alpha) {
    return `bar-alpha-${Math.round(Math.min(1, Math.max(0, alpha)) * 100)}`;
}

/**
 * The `shell` object after a settings write: the old keys kept as they are,
 * `patch` merged in with its translucency keys clamped (an invalid one is
 * dropped, so the shell falls back to the default). A non-object `shell`
 * (corrupt or hand-edited) is replaced. Returns a new object; `current` is
 * not touched.
 */
export function mergeShell(current, patch) {
    const next = isObject(current) ? { ...current } : {};
    const p = isObject(patch) ? patch : {};
    for (const [key, value] of Object.entries(p)) {
        if (key === TRANSPARENCY_MARK) {
            if (isObject(value)) next[key] = value;
            else delete next[key];
        } else if (key === 'transparency') {
            const t = clampTransparency(value);
            if (t === null) delete next.transparency;
            else next.transparency = Math.round(t * 100) / 100;
        } else if (key === 'blurStrength') {
            next.blurStrength = shellTranslucency({ blurStrength: value }).blurStrength;
        } else if (key === 'blur') {
            if (typeof value === 'boolean') next.blur = value;
            else delete next.blur;
        } else {
            next[key] = value;
        }
    }
    // A transparency set without a marker is the user's own choice: the value
    // a profile put there (and the one it replaced) no longer matters.
    if ('transparency' in p && !(TRANSPARENCY_MARK in p)) delete next[TRANSPARENCY_MARK];
    if ('accent' in p && !(ACCENT_MARK in p)) delete next[ACCENT_MARK]; // the same
    return next;
}

/**
 * `shell.transparencyFromProfile`: present while `shell.transparency` is a
 * value a profile or the River look set rather than the user. It holds
 * `{ name, previous }`, where `previous` is the user's own value (null for
 * none), so a later profile without a transparency of its own gives it back.
 */
export const TRANSPARENCY_MARK = 'transparencyFromProfile';

/** The user's own transparency behind `shell`: the remembered one while a profile's value is in place. */
export function userTransparency(shell) {
    const s = isObject(shell) ? shell : {};
    const mark = isObject(s[TRANSPARENCY_MARK]) ? s[TRANSPARENCY_MARK] : null;
    if (mark) return clampTransparency(mark.previous);
    return clampTransparency(s.transparency);
}

/**
 * The `shell` a profile apply writes. Keys merge (the user's accent stays);
 * a profile that carries `transparency` sets it and remembers the user's own
 * value; a profile without one gives back the value a previous profile
 * replaced. A transparency the user set themselves is left alone. The accent of
 * the profile's theme goes in and out the same way (accent.js). `keepsTheme` is a
 * profile without a theme file: the theme in place stays, and its accent with it. The
 * accent of a theme the profile was saved with, but does not have, is not used.
 */
export function shellForProfile(current, incoming, profileName, { keepsTheme = false } = {}) {
    const cur = keepsTheme && isObject(current) ? current : shellForTheme(current, null);
    const inc = isObject(incoming) ? { ...incoming } : {};
    const themes = accentIsThemes(inc) ? inc.accent : null;
    if (themes) delete inc.accent;
    const own = 'accent' in inc;
    delete inc[ACCENT_MARK];
    delete inc[TRANSPARENCY_MARK]; // a saved profile's marker describes another machine's past
    const mark = isObject(cur[TRANSPARENCY_MARK]) ? cur[TRANSPARENCY_MARK] : null;
    const next = { ...cur, ...inc };
    if (own) delete next[ACCENT_MARK];
    delete next[TRANSPARENCY_MARK];
    if ('transparency' in inc) {
        next[TRANSPARENCY_MARK] = { name: profileName ?? null, previous: userTransparency(cur) };
    } else if (mark) {
        const prev = clampTransparency(mark.previous);
        if (prev === null) delete next.transparency;
        else next.transparency = prev;
    }
    return themes && !keepsTheme ? shellForTheme(next, themes) : next;
}

/**
 * A bar entry after a per-bar translucency write. `null` in the patch removes
 * the key (back to inherit); other bar fields are kept as they are.
 */
export function mergeBarTranslucency(bar, patch) {
    const next = isObject(bar) ? { ...bar } : {};
    const p = isObject(patch) ? patch : {};
    if ('transparency' in p) {
        const t = clampTransparency(p.transparency);
        if (t === null) delete next.transparency;
        else next.transparency = Math.round(t * 100) / 100;
    }
    if ('blur' in p) {
        if (typeof p.blur === 'boolean') next.blur = p.blur;
        else delete next.blur;
    }
    return next;
}
