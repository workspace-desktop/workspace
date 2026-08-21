// Appearance — Style (theme picker with color swatches, GNOME-style cards)
// and Wallpaper (image/folder source, preview, scaling, slideshow) in one
// page, matching GNOME's merged Appearance panel. Everything writes the same
// hot-reloaded files as before: theme.css and config.json's `wallpaper` key.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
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
        'A theme is one CSS file. Picking one restyles every shell surface live; see THEMING.md.');

    // --- Style ---
    const cards = new Gtk.FlowBox({
        selection_mode: Gtk.SelectionMode.NONE,
        max_children_per_line: 5,
        min_children_per_line: 2,
        column_spacing: 8,
        row_spacing: 8,
        homogeneous: true,
    });
    const customNote = dim('A custom theme.css is active. Picking a theme above replaces it.');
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
                else ctx.oops(`Writing ${THEME_TARGET} failed. Check permissions and disk space.`);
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

    // --- Color scheme (Light / Dark) ---
    // Writes the STANDARD org.gnome.desktop.interface color-scheme key: the
    // wallpaper daemon's theme:'auto' follows it, and GTK/libadwaita apps read
    // the same key (via the settings portal), so one toggle flips everything.
    const schemeRow = new Gtk.Box({ spacing: 8, margin_top: 8 });
    schemeRow.append(new Gtk.Label({ label: 'Color scheme', xalign: 0, hexpand: true }));
    let ifaceSettings = null;
    try {
        const src = Gio.SettingsSchemaSource.get_default();
        if (src && src.lookup('org.gnome.desktop.interface', true)) {
            ifaceSettings = Gio.Settings.new('org.gnome.desktop.interface');
        }
    } catch (e) { /* schema absent (bare test env) — buttons grey out below */ }
    const lightBtn = new Gtk.ToggleButton({ label: 'Light' });
    const darkBtn = new Gtk.ToggleButton({ label: 'Dark' });
    darkBtn.set_group(lightBtn);
    const syncScheme = () => {
        const dark = ifaceSettings?.get_string('color-scheme') === 'prefer-dark';
        (dark ? darkBtn : lightBtn).set_active(true);
    };
    if (ifaceSettings) {
        syncScheme();
        lightBtn.connect('toggled', () => {
            if (lightBtn.get_active() && ifaceSettings.get_string('color-scheme') !== 'default')
                ifaceSettings.set_string('color-scheme', 'default');
        });
        darkBtn.connect('toggled', () => {
            if (darkBtn.get_active() && ifaceSettings.get_string('color-scheme') !== 'prefer-dark')
                ifaceSettings.set_string('color-scheme', 'prefer-dark');
        });
        // Follow EXTERNAL flips (quick settings, gsettings) while the page is
        // open — the write guards above make the echo a no-op, not a loop.
        ifaceSettings.connect('changed::color-scheme', syncScheme);
    } else {
        lightBtn.set_sensitive(false);
        darkBtn.set_sensitive(false);
    }
    schemeRow.append(lightBtn);
    schemeRow.append(darkBtn);
    styleGroup.append(schemeRow);

    // --- Accent color ---
    // Stored as `shell.accent` in config.json; the bar consumes it live (active
    // dot, running-app underline, notification badge). Portal-served accent for
    // third-party apps is tracked as follow-up work.
    const ACCENTS = [
        ['#3584e4', 'Blue'], ['#2190a4', 'Teal'], ['#3a944a', 'Green'],
        ['#c88800', 'Yellow'], ['#ed5b00', 'Orange'], ['#e62d42', 'Red'],
        ['#d56199', 'Pink'], ['#9141ac', 'Purple'], ['#6f8396', 'Slate'],
    ];
    const shellCfg = () => {
        const c = readConfig();
        const s = c && typeof c === 'object' ? c.shell : null;
        return s && typeof s === 'object' ? s : {};
    };
    const accentRow = new Gtk.Box({ spacing: 10, margin_top: 8 });
    accentRow.append(new Gtk.Label({ label: 'Accent color', xalign: 0, hexpand: true }));
    {
        const swatchCss = new Gtk.CssProvider();
        swatchCss.load_from_string(ACCENTS.map(([hex], i) =>
            `.accent-sw-${i} { background: ${hex}; border-radius: 99px; min-width: 22px; min-height: 22px; padding: 0; border: 2px solid transparent; }
             .accent-sw-${i}.selected { border-color: #ffffff; }`).join('\n'));
        const disp = Gdk.Display.get_default();
        if (disp) Gtk.StyleContext.add_provider_for_display(disp, swatchCss, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        const swBtns = [];
        const syncAccent = () => {
            const cur = shellCfg().accent || '#3584e4';
            swBtns.forEach(([b, hex]) => {
                if (hex === cur) b.add_css_class('selected');
                else b.remove_css_class('selected');
            });
        };
        ACCENTS.forEach(([hex, name], i) => {
            const b = new Gtk.Button({ tooltip_text: name, valign: Gtk.Align.CENTER });
            b.add_css_class(`accent-sw-${i}`);
            b.add_css_class('flat');
            b.connect('clicked', () => {
                if (!writeConfigPatch({ shell: { ...shellCfg(), accent: hex } }))
                    ctx.oops('Writing config.json failed. Check permissions and disk space.');
                syncAccent();
            });
            swBtns.push([b, hex]);
            accentRow.append(b);
        });
        syncAccent();
    }
    styleGroup.append(accentRow);
    box.append(styleGroup);

    // --- Wallpaper ---
    const wp = () => {
        const c = readConfig();
        const w = c && typeof c === 'object' ? c.wallpaper : null;
        return w && typeof w === 'object' ? w : {};
    };
    const patchWp = (patch) => {
        const ok = writeConfigPatch({ wallpaper: { ...wp(), ...patch } });
        if (!ok) ctx.oops('Writing config.json failed. Check permissions and disk space.');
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
            // Mirrors the daemon's resolveSource: explicit image mode (or any
            // configured image, incl. per-output) keeps the daemon in image
            // mode even when the global file is missing; only a truly unset
            // config falls back to the FOLDER rotation ("no wallpaper" lied).
            preview.set_visible(false);
            const outputs = c.outputs && typeof c.outputs === 'object' ? c.outputs : {};
            const anyImage = !!img || Object.keys(outputs).length > 0;
            if (c.source === 'image' || anyImage) {
                previewNote.set_label(img ? `Image: ${img} (file missing)`
                    : anyImage ? 'Per-monitor images configured.'
                    : 'No wallpaper image chosen.');
            } else {
                previewNote.set_label('Rotating through your wallpaper folders (default).');
            }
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

    // --- Wallpaper browser ---
    // Thumbnails of what's ON this machine: the distro's backgrounds plus the
    // user's wallpaper folders. Click to set — the "Set for" target supports a
    // separate light-mode and dark-mode wallpaper (the daemon's default:{light,
    // dark} schema has supported it all along; this is the missing UI).
    // Folder-name variants people actually use (Wallpaper vs Wallpapers vs
    // lowercase) all count — an empty grid because of an 's' is a bug report.
    const WP_DIRS = [
        '/usr/share/backgrounds',
        ...['Wallpapers', 'Wallpaper', 'wallpapers', 'wallpaper', 'wallpaper-dark']
            .map((d) => GLib.build_filenamev([GLib.get_home_dir(), 'Pictures', d])),
    ];
    const IMG_EXTS = ['.jpg', '.jpeg', '.png', '.webp'];
    const listWallpapers = () => {
        const out = [];
        // Depth 1 recursion: distros keep images in SUBDIRS of
        // /usr/share/backgrounds (gnome/, archlinux/, …) — a flat scan finds
        // nothing on a stock install.
        const scanDir = (dir, depth) => {
            if (out.length >= 60) return; // decode budget (llvmpipe machines)
            let en = null;
            try {
                en = Gio.File.new_for_path(dir).enumerate_children(
                    'standard::name,standard::type', Gio.FileQueryInfoFlags.NONE, null);
                let info;
                while ((info = en.next_file(null)) !== null && out.length < 60) {
                    const n = info.get_name();
                    const t = info.get_file_type();
                    if (t === Gio.FileType.DIRECTORY && depth > 0) {
                        scanDir(GLib.build_filenamev([dir, n]), depth - 1);
                    } else if (t === Gio.FileType.REGULAR
                        && IMG_EXTS.some((e) => n.toLowerCase().endsWith(e))) {
                        out.push(GLib.build_filenamev([dir, n]));
                    }
                }
            } catch (e) { /* missing dir — fine */
            } finally {
                // Close even when next_file throws mid-walk, or the handle leaks.
                try { en?.close(null); } catch (e) { /* already closed */ }
            }
        };
        for (const dir of WP_DIRS) scanDir(dir, 1);
        return [...new Set(out)].slice(0, 60);
    };
    let applyTarget = 0; // 0 = both, 1 = light, 2 = dark
    const targetR = comboRow('Set wallpaper for', 'Light and dark mode can have separate wallpapers',
        ['Both modes', 'Light mode only', 'Dark mode only'], 0, (idx) => { applyTarget = idx; });
    const applyWall = (path) => {
        const cur = wp().default;
        const prev = typeof cur === 'object' && cur !== null ? cur
            : typeof cur === 'string' ? { light: cur, dark: cur } : {};
        const next = applyTarget === 0 ? { light: path, dark: path }
            : applyTarget === 1 ? { ...prev, light: path }
            : { ...prev, dark: path };
        patchWp({ source: 'image', default: next });
    };
    const wallFlow = new Gtk.FlowBox({
        selection_mode: Gtk.SelectionMode.NONE,
        max_children_per_line: 6,
        column_spacing: 6,
        row_spacing: 6,
        homogeneous: true,
        margin_top: 6,
        margin_bottom: 10,
        margin_start: 10,
        margin_end: 10,
    });
    // Decode thumbnails INCREMENTALLY (3 per idle tick): 60 full-image decodes
    // in one pass freezes the page for seconds on software-rendered machines.
    {
        const pending = listWallpapers();
        let stepId = 0;
        const step = () => {
            for (let i = 0; i < 3 && pending.length; i++) {
                const p = pending.shift();
                try {
                    // Aspect-preserving decode; the COVER picture crops it into the
                    // 16:9 cell (preserve=false squished every non-16:9 image).
                    const pb = GdkPixbuf.Pixbuf.new_from_file_at_scale(p, 288, -1, true);
                    const pic = new Gtk.Picture({ content_fit: Gtk.ContentFit.COVER, width_request: 144, height_request: 81 });
                    pic.set_paintable(Gdk.Texture.new_for_pixbuf(pb));
                    const btn = new Gtk.Button({ tooltip_text: p });
                    btn.add_css_class('flat');
                    btn.add_css_class('wp-thumb');
                    btn.set_child(pic);
                    btn.connect('clicked', () => applyWall(p));
                    wallFlow.append(btn);
                } catch (e) { /* undecodable — skip */ }
            }
            if (!pending.length) stepId = 0;
            return pending.length ? GLib.SOURCE_CONTINUE : GLib.SOURCE_REMOVE;
        };
        stepId = GLib.idle_add(GLib.PRIORITY_LOW, step);
        // Page closed mid-decode: the idle would append to finalized widgets.
        wallFlow.connect('destroy', () => {
            if (stepId) GLib.source_remove(stepId);
            stepId = 0;
            pending.length = 0;
        });
    }
    // No inner ScrolledWindow: nested scrolling squeezed the browser into a
    // ~2-row sliver (live finding). The FlowBox takes its natural height and
    // the page's own scroll does the scrolling, GNOME-style.
    const wg = group('Wallpapers on this system', [targetR]);
    wg._card.append(wallFlow);
    box.append(wg);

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
