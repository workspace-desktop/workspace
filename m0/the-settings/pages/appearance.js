// Appearance — Style (theme picker with color swatches, GNOME-style cards)
// and Wallpaper (image/folder source, preview, scaling, slideshow) in one
// page, matching GNOME's merged Appearance panel. Everything writes the same
// hot-reloaded files as before: theme.css and config.json's `wallpaper` key.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import {
    page, group, row, comboRow, switchRow, dim, readFile, readConfig, writeConfigPatch, ROOT,
} from '../lib/widgets.js';

const THEME_TARGET =
    GLib.getenv('THESHELL_THEME') ||
    GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'theme.css']);

// Shipped themes + swatch colors for the preview cards (bg, accent, text).
const THEMES = [
    { id: 'stock', name: 'Stock', desc: 'The default look', file: null, sw: ['#241f31', '#3584e4', '#ffffff'] },
    { id: 'nord', name: 'Nord', desc: 'Arctic blues', file: 'config/themes/nord.css', sw: ['#2e3440', '#88c0d0', '#eceff4'] },
    { id: 'sunset', name: 'Sunset', desc: 'Warm gradients', file: 'config/themes/sunset.css', sw: ['#2a1a2e', '#ff7e79', '#ffe8d6'] },
    { id: 'mono', name: 'Mono', desc: 'Flat near-black', file: 'config/themes/mono.css', sw: ['#101014', '#e0e0e0', '#ffffff'] },
    { id: 'example', name: 'Starter', desc: 'Documented base to edit', file: 'config/theme.example.css', sw: ['#1e1e26', '#7aa2f7', '#e6e6f0'] },
];

const themeSource = (t) => (t.file ? readFile(GLib.build_filenamev([ROOT, t.file])) : '');

function currentThemeId() {
    const cur = readFile(THEME_TARGET);
    if (cur === null || cur.trim() === '') return 'stock';
    for (const t of THEMES) {
        if (t.file && themeSource(t) === cur) return t.id;
    }
    return 'custom';
}

function applyTheme(t) {
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(THEME_TARGET), 0o755);
        if (t.id === 'stock') {
            // An empty theme file IS stock: keeps the watch + the user's place.
            GLib.file_set_contents(THEME_TARGET, '');
        } else {
            const src = themeSource(t);
            if (src === null) return false;
            GLib.file_set_contents(THEME_TARGET, src);
        }
        return true;
    } catch (e) {
        logError(e, 'the-settings: could not write theme.css');
        return false;
    }
}

function themeCard(t, isCurrent, onPick) {
    const btn = new Gtk.Button();
    btn.add_css_class('flat');
    btn.add_css_class('theme-card');
    if (isCurrent) btn.add_css_class('selected');
    const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
    // Swatch: a mini "window" drawn from the theme's colors.
    const swatch = new Gtk.DrawingArea({ content_width: 120, content_height: 72 });
    swatch.add_css_class('theme-swatch');
    swatch.set_draw_func((_a, cr, w, h) => {
        const hex = (s) => [1, 3, 5].map((i) => parseInt(s.slice(i, i + 2), 16) / 255);
        const [bg, accent, fg] = t.sw.map(hex);
        cr.setSourceRGBA(...bg, 1);
        cr.rectangle(0, 0, w, h);
        cr.fill();
        cr.setSourceRGBA(...accent, 1);
        cr.rectangle(0, 0, w, 10); // the bar
        cr.fill();
        cr.setSourceRGBA(...fg, 0.9);
        cr.rectangle(10, 22, w - 50, 6);
        cr.fill();
        cr.setSourceRGBA(...fg, 0.45);
        cr.rectangle(10, 34, w - 30, 6);
        cr.fill();
        cr.setSourceRGBA(...accent, 0.8);
        cr.rectangle(10, 50, 28, 12);
        cr.fill();
    });
    v.append(swatch);
    const name = new Gtk.Label({ label: t.name });
    v.append(name);
    const d = new Gtk.Label({ label: t.desc });
    d.add_css_class('dim-label');
    d.add_css_class('settings-row-subtitle');
    v.append(d);
    btn.set_child(v);
    btn.connect('clicked', () => onPick(t));
    return btn;
}

function build(ctx) {
    const { widget, box } = page('Appearance',
        'Themes are one CSS file — picking one restyles every shell surface live (see THEMING.md).');

    // --- Style ---
    const cards = new Gtk.FlowBox({
        selection_mode: Gtk.SelectionMode.NONE,
        max_children_per_line: 5,
        min_children_per_line: 2,
        column_spacing: 8,
        row_spacing: 8,
        homogeneous: true,
    });
    const customNote = dim('A custom theme.css is active — picking a theme above replaces it.');
    const rebuildCards = () => {
        let child = cards.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            cards.remove(child);
            child = next;
        }
        const cur = currentThemeId();
        customNote.set_visible(cur === 'custom');
        for (const t of THEMES) {
            if (t.file && themeSource(t) === null) continue; // not shipped here
            cards.append(themeCard(t, t.id === cur, (picked) => {
                if (applyTheme(picked)) rebuildCards();
                else ctx.oops(`Writing ${THEME_TARGET} failed — check permissions/disk.`);
            }));
        }
    };
    rebuildCards();
    const styleGroup = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, margin_top: 8 });
    const gt = new Gtk.Label({ label: 'Style', xalign: 0 });
    gt.add_css_class('settings-group-title');
    styleGroup.append(gt);
    styleGroup.append(cards);
    styleGroup.append(customNote);
    box.append(styleGroup);

    // --- Wallpaper ---
    const wp = () => {
        const c = readConfig();
        const w = c && typeof c === 'object' ? c.wallpaper : null;
        return w && typeof w === 'object' ? w : {};
    };
    const patchWp = (patch) => {
        const ok = writeConfigPatch({ wallpaper: { ...wp(), ...patch } });
        if (!ok) ctx.oops('Writing config.json failed — check permissions/disk.');
        syncPreview();
        return ok;
    };

    const preview = new Gtk.Picture({ content_fit: Gtk.ContentFit.COVER });
    preview.set_size_request(-1, 160);
    preview.add_css_class('theme-swatch');
    const previewNote = dim('');
    const syncPreview = () => {
        const c = wp();
        const img = typeof c.default === 'string' ? c.default : (c.default?.dark || c.default?.light || null);
        if (c.source !== 'folder' && img && GLib.file_test(img, GLib.FileTest.EXISTS)) {
            preview.set_filename(img);
            preview.set_visible(true);
            previewNote.set_label(`Image: ${img}`);
        } else if (c.source === 'folder') {
            preview.set_visible(false);
            const f = typeof c.folder === 'string' ? c.folder : (c.folder?.light || c.folder?.dark || '—');
            // Rotation lives INSIDE the folder object (the-wallpaper's contract).
            const rotation = (typeof c.folder === 'object' && c.folder?.rotation) || 'slideshow';
            previewNote.set_label(`Folder: ${f}   ·   ${rotation}`);
        } else {
            preview.set_visible(false);
            previewNote.set_label('No wallpaper set.');
        }
    };

    const pickImage = new Gtk.Button({ label: 'Choose Image…' });
    pickImage.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose a wallpaper image' });
        dialog.open(ctx.getWindow(), null, (d, res) => {
            try {
                const path = d.open_finish(res)?.get_path();
                if (path) patchWp({ source: 'image', default: path });
            } catch (e) { /* dismissed */ }
        });
    });
    const pickFolder = new Gtk.Button({ label: 'Choose Folder…' });
    pickFolder.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose a wallpaper folder' });
        dialog.select_folder(ctx.getWindow(), null, (d, res) => {
            try {
                const path = d.select_folder_finish(res)?.get_path();
                if (path) patchWp({ source: 'folder', folder: { light: path, dark: path } });
            } catch (e) { /* dismissed */ }
        });
    });
    const btns = new Gtk.Box({ spacing: 8 });
    btns.append(pickImage);
    btns.append(pickFolder);

    const modes = ['cover', 'contain', 'center', 'stretch', 'tile'];
    const modeLabels = ['Zoom (cover)', 'Fit (contain)', 'Center', 'Stretch', 'Tile'];
    const g = group('Wallpaper', [
        row('Preview', null, null),
    ]);
    // Replace the placeholder row content with the preview stack.
    const card = g._card;
    let c0 = card.get_first_child();
    while (c0) { const n = c0.get_next_sibling(); card.remove(c0); c0 = n; }
    const pv = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
    pv.add_css_class('settings-row');
    pv.append(preview);
    pv.append(previewNote);
    pv.append(btns);
    card.append(pv);
    const modeR = comboRow('Scaling', 'How images fill the screen', modeLabels,
        Math.max(0, modes.indexOf(wp().mode || 'cover')),
        (idx) => patchWp({ mode: modes[idx] }));
    const sep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
    sep.add_css_class('settings-row-sep');
    card.append(sep);
    card.append(modeR);
    box.append(g);
    syncPreview();

    // --- Desktop icons ---
    // wallpaper.desktop = { icons, stacks }. Stacks depend on icons: the switch
    // greys out rather than hiding, and the STORED stacks value survives an
    // icons off/on cycle (the daemon's resolver ignores stacks without icons),
    // so toggling icons back restores the user's stacks choice.
    const desk = () => {
        const d = wp().desktop;
        return d && typeof d === 'object' ? d : {};
    };
    const patchDesktop = (patch) => patchWp({ desktop: { ...desk(), ...patch } });
    // Revert a switch to its persisted value without re-triggering onToggle.
    let reverting = false;
    const revert = (sw, value) => {
        reverting = true;
        sw.set_active(value);
        reverting = false;
    };
    const stacksR = switchRow('Use Stacks', 'macOS-style: group loose files into stacks by kind',
        desk().stacks === true, (on, sw) => {
            if (reverting) return;
            if (!patchDesktop({ stacks: on })) revert(sw, desk().stacks === true);
        });
    const iconsR = switchRow('Show desktop icons', 'The contents of ~/Desktop, on the wallpaper',
        desk().icons === true, (on, sw) => {
            if (reverting) return;
            // Only follow through on a LANDED write — a failed one is reverted
            // so the switch never shows an unpersisted state.
            if (patchDesktop({ icons: on })) stacksR._switch.set_sensitive(on);
            else revert(sw, desk().icons === true);
        });
    stacksR._switch.set_sensitive(desk().icons === true);
    box.append(group('Desktop', [iconsR, stacksR]));

    box.append(dim('Per-monitor and per-workspace wallpapers are supported in config.json (see CONFIG.md); UI for them is planned.'));
    return widget;
}

export default {
    id: 'appearance',
    title: 'Appearance',
    icon: 'applications-graphics-symbolic',
    group: 'Display & Shell',
    keywords: ['theme', 'style', 'wallpaper', 'background', 'color', 'dark', 'css', 'desktop', 'icons', 'stacks'],
    sections: [
        { title: "Theme", keywords: ["style", "dark", "css"] },
        { title: "Wallpaper", keywords: ["background", "image"] },
        { title: "Wallpaper scaling", keywords: ["zoom", "fit", "stretch", "tile"] },
        { title: "Desktop icons", keywords: ["desktop", "icons", "stacks", "files"] },
    ],
    build,
};
