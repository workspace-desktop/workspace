// The overview's search field look, shared with the Core.
//
// search-field.json next to this file holds the sizes and colours. The Core
// compiles the same file into its window picker field (searchfield.rs), and the
// app grid turns it into CSS here, so both fields come out the same. Node and
// gjs both load this file, so it must not import gi:// modules.

// What the grid uses when the file is missing or a value in it is broken. The
// same numbers as search-field.json: the top-level colours are the dark set,
// `light` the colours for the light overview.
export const SEARCH_FIELD_DEFAULTS = Object.freeze({
    height: 36,
    radius: 18,
    paddingX: 12,
    iconSize: 16,
    iconGap: 8,
    fontPx: 15,
    borderWidth: 1,
    ringWidth: 2,
    fill: Object.freeze([255, 255, 255, 0.10]),
    border: Object.freeze([255, 255, 255, 0.08]),
    text: Object.freeze([230, 232, 238]),
    placeholder: Object.freeze([154, 160, 171]),
    icon: Object.freeze([170, 176, 187]),
    light: Object.freeze({
        fill: Object.freeze([255, 255, 255, 0.70]),
        border: Object.freeze([0, 0, 0, 0.12]),
        text: Object.freeze([28, 30, 34]),
        placeholder: Object.freeze([84, 88, 96]),
        icon: Object.freeze([72, 76, 84]),
    }),
});

const SIZE_KEYS = ['height', 'radius', 'paddingX', 'iconSize', 'iconGap', 'fontPx', 'borderWidth', 'ringWidth'];
const COLOR_KEYS = ['fill', 'border', 'text', 'placeholder', 'icon'];

const sizeOk = (v) => typeof v === 'number' && Number.isFinite(v) && v >= 0 && v <= 200;
const channelOk = (v) => typeof v === 'number' && Number.isFinite(v) && v >= 0 && v <= 255;
const alphaOk = (v) => typeof v === 'number' && Number.isFinite(v) && v >= 0 && v <= 1;

function colorOk(v) {
    if (!Array.isArray(v) || (v.length !== 3 && v.length !== 4)) return false;
    return channelOk(v[0]) && channelOk(v[1]) && channelOk(v[2]) && (v.length === 3 || alphaOk(v[3]));
}

const isObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);

/**
 * The tokens from a parsed search-field.json for the dark or the light
 * overview. Both share the sizes; light mode takes its colours from `light`.
 * A missing or invalid value takes its default.
 */
export function searchFieldTokens(raw, dark = true) {
    const r = isObject(raw) ? raw : {};
    const colors = dark ? r : (isObject(r.light) ? r.light : {});
    const colorDefaults = dark ? SEARCH_FIELD_DEFAULTS : SEARCH_FIELD_DEFAULTS.light;
    const out = {};
    for (const k of SIZE_KEYS) out[k] = sizeOk(r[k]) ? r[k] : SEARCH_FIELD_DEFAULTS[k];
    for (const k of COLOR_KEYS) out[k] = colorOk(colors[k]) ? [...colors[k]] : [...colorDefaults[k]];
    // The border and the ring sit inside the field's height.
    out.borderWidth = Math.min(out.borderWidth, out.height / 2);
    out.ringWidth = Math.min(out.ringWidth, out.height / 2);
    return out;
}

function rgba(c) {
    const [r, g, b] = c.map((v) => Math.round(v));
    const a = c.length === 4 ? Math.round(c[3] * 1000) / 1000 : 1;
    return `rgba(${r}, ${g}, ${b}, ${a})`;
}

/**
 * CSS for a Gtk.SearchEntry with class `cls` that looks like the Core's field.
 * `tokens` is one mode's set from searchFieldTokens.
 * The class `has-query` on the entry draws the accent ring, as the Core does
 * while the field holds text. `@workspace_accent` comes from workspace-theme's accent
 * provider. The stock focus outline is off: the field always takes the typing,
 * so the ring marks an active search instead.
 */
export function searchFieldCss(tokens, cls = 'grid-search') {
    const t = searchFieldTokens(tokens);
    const sel = `entry.${cls}`;
    const bw = t.borderWidth;
    // GTK draws an inset shadow inside the border: border plus shadow make the ring.
    const inset = Math.max(0, t.ringWidth - bw);
    return [
        `${sel} { min-height: ${t.height - 2 * bw}px; padding: 0 ${Math.max(0, t.paddingX - bw)}px;`,
        `  border: ${bw}px solid ${rgba(t.border)}; border-radius: ${t.radius}px;`,
        `  background: ${rgba(t.fill)}; color: ${rgba(t.text)}; caret-color: ${rgba(t.text)};`,
        `  font-size: ${t.fontPx}px; font-weight: 400; border-spacing: ${t.iconGap}px;`,
        '  box-shadow: none; outline: none; }',
        `${sel}:focus, ${sel}:focus-within { outline: none; box-shadow: none; border-color: ${rgba(t.border)}; }`,
        `${sel}.has-query, ${sel}.has-query:focus-within { border-color: @workspace_accent;`,
        `  box-shadow: ${inset > 0 ? `inset 0 0 0 ${inset}px @workspace_accent` : 'none'}; }`,
        `${sel} > image { color: ${rgba(t.icon)}; -gtk-icon-size: ${t.iconSize}px;`,
        `  min-width: ${t.iconSize}px; min-height: ${t.iconSize}px; margin: 0; padding: 0; opacity: 1; }`,
        `${sel} > text { margin: 0; padding: 0; }`,
        `${sel} placeholder { color: ${rgba(t.placeholder)}; opacity: 1; }`,
    ].join('\n');
}

/** search-field.json next to this module. gjs has no URL class, so GLib builds the path. */
export function searchFieldPath(GLib) {
    const dir = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
    return GLib.build_filenamev([dir, 'search-field.json']);
}

/**
 * search-field.json as tokens for the dark or the light overview. `GLib` is
 * passed in so this module stays free of gi imports. `path` is for tests. A
 * missing or unreadable file gives the defaults.
 */
export function readSearchField(GLib, dark = true, path = null) {
    try {
        const [ok, bytes] = GLib.file_get_contents(path ?? searchFieldPath(GLib));
        return searchFieldTokens(ok ? JSON.parse(new TextDecoder().decode(bytes)) : null, dark);
    } catch (e) {
        return searchFieldTokens(null, dark);
    }
}
