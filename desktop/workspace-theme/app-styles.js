// Optional styles for other people's GTK and Qt apps ("Other apps" in Settings,
// Appearance). This file turns the shell's theme, color scheme and accent into
// the text of the files; app-styles-io.js puts them in place and takes them
// away again. No gi imports, so node can test it.

import { DEFAULT_ACCENT, accentForeground } from './accent.js';
import { translateTheme } from './contract.js';

const HEX = /^#[0-9a-f]{6}$/i;
const channels = (hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));

/** `a` moved toward `b` by `f` (0 to 1), as #rrggbb. */
export function mixHex(a, b, f) {
    const [x, y] = [channels(a), channels(b)];
    return `#${x.map((v, i) => Math.round(v + (y[i] - v) * f).toString(16).padStart(2, '0')).join('')}`;
}

function luminance(hex) {
    const [r, g, b] = channels(hex).map((v) => {
        const c = v / 255;
        return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** WCAG contrast of two #rrggbb colors, 1 to 21. */
export function contrast(a, b) {
    const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
    return (hi + 0.05) / (lo + 0.05);
}

// `color` moved toward `fg` until it reads on `bg` as text.
function readable(color, bg, fg) {
    for (let f = 0; f < 1; f += 0.1) {
        const c = mixHex(color, fg, f);
        if (contrast(c, bg) >= 4.5) return c;
    }
    return fg;
}

/**
 * The colors an app gets. A theme's own background is used only in the scheme
 * it fits: Nord is dark, so in light mode an app keeps a light background and
 * takes only the accent. Every text color is checked against its background.
 */
export function appPalette({ themeCss = '', dark = false, accent = DEFAULT_ACCENT } = {}) {
    const { css } = translateTheme(themeCss, dark);
    const token = (name, depth = 0) => {
        // GTK uses the last one when a theme sets a color twice.
        const v = [...css.matchAll(new RegExp(`@define-color workspace_${name} ([^;]+);`, 'g'))].at(-1)?.[1].trim() ?? '';
        // One token may take the color of another.
        const other = /^@workspace_(\w+)$/.exec(v)?.[1];
        if (other && depth < 8) return token(other, depth + 1);
        return HEX.test(v) ? v.toLowerCase() : null;
    };
    const tint = token('panel_tint') ?? token('surface_tint');
    const plain = dark ? '#ffffff' : '#202024';
    const fits = tint !== null && (luminance(tint) < 0.18) === dark && contrast(plain, tint) >= 7;
    const bg = fits ? tint : dark ? '#222226' : '#fafafb';
    const wanted = token('panel_fg');
    const fg = wanted && contrast(wanted, bg) >= 7 ? wanted : plain;
    const main = token('accent') ?? (HEX.test(accent) ? accent.toLowerCase() : DEFAULT_ACCENT);
    // Workspace was called Bouncepad until 2026-12-18. An unedited old copy
    // loads the new file, an edited one still starts with the old name.
    const found = /^\s*\/\*\s*(Garden|Workspace|Bouncepad)\b/.exec(themeCss)?.[1]?.toLowerCase() ?? '';
    const name = found === 'bouncepad' ? 'workspace' : found;
    return {
        dark, bg, fg,
        view: dark ? mixHex(bg, '#000000', 0.18) : mixHex(bg, '#ffffff', 0.7),
        header: mixHex(bg, fg, dark ? 0.05 : 0.04),
        sidebar: mixHex(bg, fg, dark ? 0.04 : 0.055),
        card: dark ? mixHex(bg, fg, 0.075) : mixHex(bg, '#ffffff', 0.85),
        popover: dark ? mixHex(bg, fg, 0.1) : mixHex(bg, '#ffffff', 0.85),
        button: mixHex(bg, fg, dark ? 0.15 : 0.1),
        border: mixHex(bg, fg, dark ? 0.2 : 0.18),
        muted: readable(mixHex(fg, bg, 0.45), bg, fg),
        accent: main,
        accentFg: accentForeground(main), // 3:1, as in the shell's own controls
        accentText: readable(main, bg, fg),
        radius: { garden: 18, workspace: 9 }[name] ?? null,
        glass: name === 'workspace',
    };
}

/** The colors libadwaita names, for GTK 3 themes that use the same names too. */
function adwaitaColors(p) {
    return {
        accent_bg: p.accent, accent_fg: p.accentFg, accent: p.accentText,
        window_bg: p.bg, window_fg: p.fg, view_bg: p.view, view_fg: p.fg,
        headerbar_bg: p.header, headerbar_fg: p.fg, headerbar_backdrop: p.bg,
        sidebar_bg: p.sidebar, sidebar_fg: p.fg, sidebar_backdrop: p.sidebar,
        secondary_sidebar_bg: p.sidebar, secondary_sidebar_fg: p.fg, secondary_sidebar_backdrop: p.sidebar,
        card_bg: p.card, card_fg: p.fg, dialog_bg: p.bg, dialog_fg: p.fg,
        popover_bg: p.popover, popover_fg: p.fg,
    };
}

// The shape and light of the buttons that `buttons` selects.
function shapeCss(p, buttons) {
    const rules = [];
    if (p.radius !== null) rules.push(`${buttons} { border-radius: ${p.radius}px; }`);
    if (p.glass) {
        rules.push(`${buttons} { background-image: linear-gradient(to bottom, rgba(255,255,255,0.10), rgba(255,255,255,0.01));`
            + ' box-shadow: inset 0 1px rgba(255,255,255,0.12); }');
    }
    return rules.join('\n');
}

/**
 * The style sheet libadwaita apps import. Both schemes are in it, so a running
 * app that turns dark changes its colors together with its text. GTK before
 * 4.20 does not know the scheme condition and skips the blocks, so an app there
 * keeps its own look. The rules sit under `toolbarview`, which only libadwaita
 * has, because the shell's own windows load this file too.
 */
export function libadwaitaCss(light, dark) {
    const block = (p) => {
        const vars = Object.entries(adwaitaColors(p))
            .map(([k, v]) => `--${k.replace(/_/g, '-')}-color: ${v};`).join(' ');
        const shape = shapeCss(p, 'toolbarview button.text-button:not(.flat)');
        const rim = p.glass ? '\ntoolbarview .card, toolbarview list.boxed-list { box-shadow: 0 0 0 1px'
            + ` ${p.border}, inset 0 1px rgba(255,255,255,0.14); }` : '';
        return `@media (prefers-color-scheme: ${p.dark ? 'dark' : 'light'}) {\n:root { ${vars} }\n${shape}${rim}\n}`;
    };
    return `${block(light)}\n${block(dark)}\n`;
}

/**
 * A GTK 3 theme. `base` is the theme it builds on: adw-gtk3 when that is
 * installed, else the Adwaita inside GTK 3. The first reads the named colors,
 * the second has its colors written in, so the plain parts are set for both.
 */
export function gtk3Css(p, base) {
    const colors = Object.entries(adwaitaColors(p)).map(([k, v]) => `@define-color ${k}_color ${v};`);
    const legacy = {
        theme_bg_color: p.bg, theme_fg_color: p.fg, theme_base_color: p.view, theme_text_color: p.fg,
        theme_selected_bg_color: p.accent, theme_selected_fg_color: p.accentFg, insensitive_bg_color: p.bg,
        insensitive_fg_color: p.muted, borders: p.border, theme_unfocused_bg_color: p.bg,
        theme_unfocused_fg_color: p.fg, theme_unfocused_base_color: p.view, theme_unfocused_text_color: p.fg,
        theme_unfocused_selected_bg_color: p.accent, theme_unfocused_selected_fg_color: p.accentFg,
    };
    for (const [k, v] of Object.entries(legacy)) colors.push(`@define-color ${k} ${v};`);
    const all = 'button.text-button:not(.flat)';
    const button = `${all}:not(.suggested-action):not(.destructive-action)`;
    return [
        `@import url("${base}");`,
        ...colors,
        `.background { background-color: ${p.bg}; color: ${p.fg}; }`,
        `headerbar, .titlebar { background: ${p.header}; color: ${p.fg}; border-color: ${p.border}; box-shadow: none; }`,
        `.view, textview text, iconview { background-color: ${p.view}; color: ${p.fg}; }`,
        `entry { background: ${p.view}; color: ${p.fg}; border-color: ${p.border}; }`,
        `menu, .menu, popover.background { background-color: ${p.popover}; color: ${p.fg}; }`,
        `${button} { background: ${p.button}; color: ${p.fg}; border-color: ${p.border}; text-shadow: none; box-shadow: none; }`,
        `${button}:hover { background: ${mixHex(p.button, p.fg, 0.08)}; }`,
        `${button}:active, ${button}:checked { background: ${mixHex(p.button, p.fg, 0.16)}; }`,
        `${button}:disabled { color: ${p.muted}; }`,
        `button.suggested-action, switch:checked, check:checked, radio:checked { background: ${p.accent}; color: ${p.accentFg}; border-color: ${p.accent}; }`,
        `button.suggested-action:hover { background: ${mixHex(p.accent, p.accentFg, 0.12)}; color: ${p.accentFg}; }`,
        `scale highlight, progressbar progress { background: ${p.accent}; border-color: ${p.accent}; }`,
        `selection, row:selected, row:selected label, .view:selected, treeview.view:selected { background-color: ${p.accent}; color: ${p.accentFg}; }`,
        shapeCss(p, all),
        '',
    ].join('\n');
}

/**
 * The gtk-4.0 half of the same theme: GTK's own look, unchanged. Without it GTK
 * 4 cannot tell that "Workspace-dark" is dark, and the shell, which runs on
 * GTK 4, would fall back to the light base.
 */
export const gtk4ThemeCss = (dark) =>
    `@import url("resource:///org/gtk/libgtk/theme/Default/Default-${dark ? 'dark' : 'light'}.css");\n`;

/** A color scheme file for qt6ct. The order is Qt's QPalette::ColorRole. */
export function qtColors(p) {
    const off = mixHex(p.fg, p.bg, 0.55);
    // Fusion outlines a check box only in a color darker than the window. On a
    // dark window its fill has to be the lighter part, or it cannot be seen.
    const base = p.dark ? mixHex(p.bg, p.fg, 0.14) : p.view;
    const roles = (text, highlight) => [
        text, p.button, mixHex(p.button, '#ffffff', 0.2), mixHex(p.button, '#ffffff', 0.1),
        mixHex(p.bg, '#000000', 0.35), mixHex(p.bg, '#000000', 0.2), text, '#ffffff', text,
        base, p.bg, '#000000', highlight, highlight === p.accent ? p.accentFg : p.fg,
        p.accentText, p.accentText, p.card, p.bg, p.popover, p.fg, p.muted, p.accent,
    ].map((c) => `#ff${c.slice(1)}`).join(', ');
    return `[ColorScheme]\nactive_colors=${roles(p.fg, p.accent)}\n`
        + `disabled_colors=${roles(off, p.border)}\ninactive_colors=${roles(p.fg, p.accent)}\n`;
}

/**
 * The qt6ct.conf written when the user has none. qt6ct does not read GNOME's
 * fonts and icons, so it gets them here. `font` and `fixed` are
 * { family, size }; a missing one leaves Qt's own.
 */
export function qt6ctConf(colorsPath, { font = null, fixed = null, icons = '' } = {}) {
    // Values from GNOME settings: nothing that could end the line or the quotes.
    const clean = (v) => String(v).replace(/[^\p{L}\p{N} ._+-]/gu, '');
    const fonts = Object.entries({ fixed, general: font }).filter(([, f]) => clean(f?.family ?? '') && f.size > 0)
        .map(([k, f]) => `${k}="${clean(f.family)},${f.size}"\n`).join('');
    return `[Appearance]\ncolor_scheme_path=${colorsPath}\ncustom_palette=true\n`
        + `${clean(icons) ? `icon_theme=${clean(icons)}\n` : ''}standard_dialogs=default\nstyle=Fusion\n`
        + (fonts && `\n[Fonts]\n${fonts}`);
}

/**
 * The two rows in Settings. `found` is what app-styles-io.js findConflicts()
 * returned. `blocked` disables the switch and says why; a switch that is on
 * stays usable, so the style can always be turned off.
 */
export function gtkRow(found, { highContrast = false } = {}) {
    if (found.gtk3 === 'folder')
        return { blocked: true, text: 'You already have a GTK theme called Workspace. It stays as it is.' };
    if (highContrast) return { blocked: false, text: 'High contrast is on, so apps keep their high contrast look.' };
    if (found.gtk4 && found.gtk3) {
        return { blocked: true, text: 'You already have your own GTK styles in ~/.config/gtk-4.0 and ~/.config/gtk-3.0. Workspace leaves them alone.' };
    }
    let kept = '';
    if (found.gtk4) kept = ' Your own ~/.config/gtk-4.0/gtk.css stays, so only GTK 3 apps change.';
    if (found.gtk3 === 'settings') kept = ' The theme you set in ~/.config/gtk-3.0/settings.ini stays, so GTK 3 apps do not change.';
    if (found.gtk3 === 'setting') kept = ' You picked another GTK theme since, so GTK 3 apps use that one.';
    return { blocked: false, text: `An app may look wrong. Open it again to see the change. Flatpak apps keep their own look.${kept}` };
}

export function qtRow(found) {
    const why = {
        missing: 'This needs qt6ct, which is not installed.',
        conf: 'You already have your own qt6ct settings. Workspace leaves them alone.',
        env: 'You already chose a style for Qt apps in your login settings. Workspace leaves it alone.',
        kvantum: 'You already have your own Kvantum settings. Workspace leaves them alone.',
    }[found.qt];
    if (why) return { blocked: true, text: why };
    return { blocked: false, text: 'An app may look wrong. Log in again to see the change. Flatpak apps keep their own look.' };
}
