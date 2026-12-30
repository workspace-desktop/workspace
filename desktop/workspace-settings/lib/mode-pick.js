// The sun and the moon on a wallpaper: one picture for light mode, one for dark. And
// the desktop without a picture. Settings > Appearance and the first setup use both.

import Gtk from 'gi://Gtk?version=4.0';
import { PLAIN_CSS } from '../../workspace-theme/wallpapers.js';

export const MODES = [
    { id: 'light', name: 'light mode', icon: 'weather-clear-symbolic' },
    { id: 'dark', name: 'dark mode', icon: 'weather-clear-night-symbolic' },
];

// Over a photo, so the colours do not come from the theme. The provider sits above
// theme.css, because themes paint every button.
const CSS = `
.mode-pick { background: alpha(#000000, 0.58); border-radius: 99px; padding: 2px; }
.mode-pick button.mode-button { min-width: 24px; min-height: 24px; padding: 0; margin: 0; border: none; border-radius: 99px; background: none; box-shadow: none; color: alpha(#ffffff, 0.8); }
.mode-pick button.mode-button:hover { background: alpha(#ffffff, 0.24); color: #ffffff; }
.mode-pick button.mode-button.on { background: @workspace_accent; color: @workspace_accent_text; }
.mode-pick button.mode-button:focus-visible { outline: 2px solid #ffffff; outline-offset: 0; }
.mode-tag { background: alpha(#000000, 0.58); color: #ffffff; border-radius: 99px; padding: 3px 10px; font-weight: 600; font-size: 0.9em; }
`;

function styleOnce(display) {
    if (!display || display._workspaceModePick) return;
    display._workspaceModePick = new Gtk.CssProvider();
    display._workspaceModePick.load_from_string(CSS);
    Gtk.StyleContext.add_provider_for_display(display, display._workspaceModePick, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1);
    // Below theme.css, as on the desktop: a theme can paint that itself.
    const plain = new Gtk.CssProvider();
    plain.load_from_string(PLAIN_CSS);
    Gtk.StyleContext.add_provider_for_display(display, plain, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
}

/**
 * The picture each mode shows, from one entry of the wallpaper config: a path for
 * both, or { light, dark }. A mode without one shows the other's, as the desktop does.
 */
export function themedPair(entry) {
    if (typeof entry === 'string') return { light: entry || null, dark: entry || null };
    const path = (v) => (typeof v === 'string' && v ? v : null);
    const light = path(entry?.light);
    const dark = path(entry?.dark);
    return { light: light ?? dark, dark: dark ?? light };
}

/** `entry` after somebody picked `path` for `mode`, or for both when mode is null. */
export function withPick(entry, path, mode = null) {
    const now = mode ? themedPair(entry) : {};
    const both = { light: now.light ?? path, dark: now.dark ?? path };
    return mode ? { ...both, [mode]: path } : both;
}

/**
 * The two buttons for the picture called `name`. `onPick` gets 'light' or 'dark'.
 * `show({ light, dark })` lights the ones in use.
 */
export function modePick(name, onPick) {
    const widget = new Gtk.Box({ spacing: 2, halign: Gtk.Align.END, valign: Gtk.Align.END, margin_end: 6, margin_bottom: 6 });
    widget.add_css_class('mode-pick');
    styleOnce(widget.get_display());
    const buttons = MODES.map((mode) => {
        const btn = new Gtk.Button({
            child: new Gtk.Image({ icon_name: mode.icon, pixel_size: 14 }),
            css_classes: ['flat', 'mode-button'], accessible_role: Gtk.AccessibleRole.TOGGLE_BUTTON,
        });
        btn.connect('clicked', () => onPick(mode.id));
        widget.append(btn);
        return btn;
    });
    const show = (on) => MODES.forEach((mode, i) => {
        const used = Boolean(on[mode.id]);
        const btn = buttons[i];
        if (used) btn.add_css_class('on');
        else btn.remove_css_class('on');
        btn.set_tooltip_text(used ? `Used in ${mode.name}` : `Use in ${mode.name}`);
        btn.update_property([Gtk.AccessibleProperty.LABEL], [`${name}, ${mode.name}`]);
        btn.update_state([Gtk.AccessibleState.PRESSED], [used ? Gtk.AccessibleTristate.TRUE : Gtk.AccessibleTristate.FALSE]);
    });
    show({});
    return { widget, show };
}

/** A label for a preview: which mode the picture is for. */
export function modeTag(id) {
    const mode = MODES.find((m) => m.id === id);
    const tag = new Gtk.Box({ spacing: 6, halign: Gtk.Align.START, valign: Gtk.Align.END, margin_start: 8, margin_bottom: 8 });
    tag.add_css_class('mode-tag');
    styleOnce(tag.get_display());
    tag.append(new Gtk.Image({ icon_name: mode.icon, pixel_size: 14 }));
    tag.append(new Gtk.Label({ label: mode.name.replace(/^./, (c) => c.toUpperCase()) }));
    return tag;
}

/** The desktop without a picture, in small: the accent color, or what the theme paints. */
export function plainDesktop() {
    const desktop = new Gtk.Box({ hexpand: true, vexpand: true, css_classes: ['wp-dark', 'wp-light', 'wp-none'] });
    const label = new Gtk.Label({ label: 'No picture', halign: Gtk.Align.START, valign: Gtk.Align.END, margin_start: 6, margin_bottom: 6 });
    label.add_css_class('mode-tag');
    styleOnce(desktop.get_display());
    const over = new Gtk.Overlay({ child: desktop });
    over.add_overlay(label);
    return over;
}
