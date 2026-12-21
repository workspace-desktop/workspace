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
    page, group, row, comboRow, switchRow, spinRow, sliderRow, dim, readFile, writeConfigPatch, mutateConfig, ROOT,
    debounce, shellConfig, patchShell, watchBlurActive, activeConfig,
} from '../lib/widgets.js';
import { bundledThemeFile } from '../../the-theme/bundled.js';
import { MAX_TRANSPARENCY, MIN_STRENGTH, MAX_STRENGTH, shellTranslucency } from '../../the-theme/translucency.js';
import { trialApply } from '../lib/trial.js';
import { resolveLink } from '../lib/snapshots.js';

/**
 * The `wallpaper.folder` value after "Choose Folder" picks `path` for both themes.
 * The slideshow settings (rotation, interval, fade) live in the same object, and
 * patchWp merges only the top level of `wallpaper`, so they have to be carried over
 * here or the pick resets them. A legacy string folder has none to keep.
 */
export function folderWithPath(current, path) {
    const keep = current && typeof current === 'object' && !Array.isArray(current) ? current : {};
    return { ...keep, light: path, dark: path };
}

const THEME_TARGET =
    GLib.getenv('THESHELL_THEME') ||
    GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'theme.css']);

/**
 * The accent palette, shared with the first-run wizard.
 *
 * Shared data rather than a list per app: the colours offered during setup and the
 * colours offered here have to be the same set, and two hand-kept arrays had already
 * drifted to six entries against nine. config/ is where the shell already keeps data
 * both apps read, presets included.
 */
const ACCENT_FALLBACK = [
    ['#3584e4', 'Blue'], ['#9141ac', 'Purple'], ['#3a944a', 'Green'], ['#ed5b00', 'Orange'],
];
function loadAccents() {
    try {
        const raw = readFile(GLib.build_filenamev([ROOT, 'config', 'palette.json']));
        const data = raw ? JSON.parse(raw) : null;
        const list = data && Array.isArray(data.accents) ? data.accents : [];
        const clean = list
            .filter((a) => a && typeof a.hex === 'string' && /^#[0-9a-fA-F]{6}$/.test(a.hex))
            .map((a) => [a.hex, typeof a.name === 'string' && a.name ? a.name : a.hex]);
        if (clean.length) return clean;
    } catch (e) {
        // Unreadable or not JSON. Fall through to the built-in list rather than
        // leaving the page with no colours at all.
    }
    return ACCENT_FALLBACK;
}

/**
 * A texture of exactly `w` x `h`, cropped from the centre of `path`.
 *
 * Scaling alone is not enough. A Gtk.Picture reports its paintable's size as its
 * NATURAL size, so an image-shaped texture makes an image-shaped request however the
 * cell around it is configured, and a flow box sizing cells from that put one square
 * thumbnail on a row of its own. Cropping to the cell's shape makes the natural size
 * the shape we actually want — and it is the same centre crop the wallpaper daemon
 * makes when it puts the picture on the screen, so the thumbnail shows the part of the
 * image that will really be visible.
 */
function croppedTexture(path, w, h) {
    // Decode INSIDE twice the target box. Bounded work whatever the source is, and
    // still more pixels than the thumbnail needs, so nothing visible is lost.
    const src = GdkPixbuf.Pixbuf.new_from_file_at_scale(path, w * 2, h * 2, true);
    const sw = Math.max(1, src.get_width());
    const sh = Math.max(1, src.get_height());
    // Scale to COVER, compositing straight into a w x h destination so the intermediate
    // can never be bigger than what we draw. Scaling to cover FIRST and cropping after
    // is the obvious order and the wrong one: covering a 444x250 box with a 10000x10
    // panorama means a 250000px-wide pixbuf on the way to a thumbnail.
    const scale = Math.max(w / sw, h / sh);
    const dest = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, true, 8, w, h);
    dest.fill(0x00000000);
    src.composite(dest, 0, 0, w, h,
                  (w - sw * scale) / 2, (h - sh * scale) / 2,   // centre the overflow
                  scale, scale, GdkPixbuf.InterpType.BILINEAR, 255);
    return Gdk.Texture.new_for_pixbuf(dest);
}

/**
 * The connectors we can set a wallpaper for, in layout order.
 *
 * From the Core's own Outputs1.GetState, the same ungated read the display page uses.
 * Mirrors are dropped: setting a wallpaper on a mirror means setting it on the screen
 * it mirrors, under a name that is not on anybody's desk.
 */
function listScreens() {
    try {
        const proxy = Gio.DBusProxy.new_for_bus_sync(
            Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
            'org.theshell.Core', '/org/theshell/Outputs', 'org.theshell.Outputs1', null);
        const state = JSON.parse(proxy.call_sync('GetState', null, Gio.DBusCallFlags.NONE, 3000, null)
            .deep_unpack()[0]);
        return (state.outputs || [])
            .filter((o) => o && o.name && o.enabled !== false && !o.mirror_of)
            .sort((a, b) => (a.x || 0) - (b.x || 0) || (a.y || 0) - (b.y || 0))
            .map((o) => ({
                name: o.name,
                label: [o.make, o.model].filter(Boolean).join(' ').trim() || o.name,
            }));
    } catch (e) {
        return [];   // no Core (nested test bus): the per-screen row simply does not appear
    }
}

/** How many workspaces exist, so the picker offers the real ones. */
function workspaceCount() {
    try {
        const r = Gio.DBus.session.call_sync(
            'org.theshell.Core', '/org/theshell/Workspaces', 'org.freedesktop.DBus.Properties',
            'Get', new GLib.Variant('(ss)', ['org.theshell.Workspaces1', 'WorkspaceCount']),
            null, Gio.DBusCallFlags.NONE, 2000, null);
        const n = r.deep_unpack()[0].deep_unpack();
        return Number.isFinite(n) && n > 0 ? Math.min(n, 32) : 0;
    } catch (e) {
        return 0;
    }
}

/**
 * The shape of the screen, as a width/height ratio.
 *
 * Wallpaper thumbnails and the preview are drawn at this ratio so they are small
 * pictures of the desktop. Showing the same image as a square in one place and a
 * sliver in another is showing two different crops and calling both the wallpaper.
 *
 * "The screen" means the one this window is on. That cannot be known until the window
 * is mapped, so the page is built against the largest monitor — the desk's main screen,
 * near enough — and re-shaped on map. Taking monitor zero instead looked right until it
 * met a three-monitor desk with a portrait panel first in the list, and shaped every
 * thumbnail 9:16.
 */
const DEFAULT_ASPECT = 16 / 9;
function monitorList() {
    try {
        const display = Gdk.Display.get_default();
        const monitors = display ? display.get_monitors() : null;
        const n = monitors ? monitors.get_n_items() : 0;
        const out = [];
        for (let i = 0; i < n; i++) {
            const geo = monitors.get_item(i).get_geometry();
            if (geo && geo.width > 0 && geo.height > 0) out.push(geo);
        }
        return out;
    } catch (e) {
        return [];   // no display, or a backend without monitor geometry
    }
}
function screenAspect() {
    let best = null;
    for (const geo of monitorList()) {
        if (!best || geo.width * geo.height > best.width * best.height) best = geo;
    }
    return best ? best.width / best.height : DEFAULT_ASPECT;
}
/** The ratio of the monitor `widget` is displayed on, or null while it is on none. */
function aspectUnder(widget) {
    try {
        const root = widget ? widget.get_root() : null;
        const surface = root ? root.get_surface() : null;
        const display = Gdk.Display.get_default();
        if (!surface || !display) return null;
        const geo = display.get_monitor_at_surface(surface)?.get_geometry();
        return geo && geo.width > 0 && geo.height > 0 ? geo.width / geo.height : null;
    } catch (e) {
        return null;
    }
}

// Shipped themes + swatch colors for the preview cards (bg, accent, text).
export const THEMES = [
    { id: 'stock', name: 'Stock', desc: 'Default theme', file: null, sw: ['#241f31', '#3584e4', '#ffffff'] },
    { id: 'nord', name: 'Nord', desc: 'Arctic blue palette', file: 'config/themes/nord.css', sw: ['#2e3440', '#88c0d0', '#eceff4'] },
    { id: 'sunset', name: 'Sunset', desc: 'Warm gradient palette', file: 'config/themes/sunset.css', sw: ['#2a1a2e', '#ff7e79', '#ffe8d6'] },
    { id: 'mono', name: 'Mono', desc: 'Flat near-black palette', file: 'config/themes/mono.css', sw: ['#101014', '#e0e0e0', '#ffffff'] },
    { id: 'example', name: 'Starter', desc: 'Documented starter file', file: 'config/theme.example.css', sw: ['#1e1e26', '#7aa2f7', '#e6e6f0'] },
    { id: 'plan9', name: 'Plan 9', desc: 'Pale yellow and grey-green', file: 'config/themes/plan9.css', sw: ['#ffffea', '#55aaaa', '#000000'] },
];
const themeSource = (t) => (t.file ? readFile(GLib.build_filenamev([ROOT, t.file])) : '');

export function currentThemeId() {
    const cur = readFile(THEME_TARGET);
    if (cur === null || cur.trim() === '') return 'stock';
    for (const t of THEMES) {
        if (t.file && themeSource(t) === cur) return t.id;
    }
    // A copy of an earlier version, which the theme loader shows as the current one.
    const file = bundledThemeFile(cur, (text) => GLib.compute_checksum_for_string(GLib.ChecksumType.SHA256, text, -1));
    return THEMES.find((t) => file && t.file === `config/${file}`)?.id ?? 'custom';
}

export function applyTheme(t) {
    try {
        // Written through a symlinked dotfile (stow, chezmoi) rather than replacing
        // the link, as a restore point does.
        const dest = resolveLink(THEME_TARGET);
        GLib.mkdir_with_parents(GLib.path_get_dirname(dest), 0o755);
        if (t.id === 'stock') {
            // An empty theme file IS stock: keeps the watch + the user's place.
            return GLib.file_set_contents(dest, '');
        }
        const src = themeSource(t);
        if (src === null) return false;
        return GLib.file_set_contents(dest, src);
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

/**
 * "Transparency and blur": config.json `shell.blur`, `shell.blurStrength` and
 * `shell.transparency`. Every shell process watches the file, so a write
 * applies live. The sliders write through a debounce: one write when the
 * value rests, not one per drag step.
 */
function translucencyGroup(ctx) {
    const current = () => shellTranslucency(shellConfig());
    const failed = 'Could not save settings. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.';
    let reverting = false;

    let blurActive = false;
    const note = dim('Blur is off right now. The compositor disables it on software rendering '
        + 'or when the GPU cannot keep up, so shell surfaces stay nearly opaque.');
    const syncNote = () => note.set_visible(current().blur && !blurActive);

    const strengthR = sliderRow('Blur strength', 'Strength of the background blur behind shell surfaces',
        current().blurStrength, (v) => { if (!reverting) strengthWrite.call(Math.round(v)); },
        { min: MIN_STRENGTH, max: MAX_STRENGTH, step: 1, snap: true });
    strengthR._scale.set_draw_value(true);
    strengthR._scale.set_value_pos(Gtk.PositionType.LEFT);
    strengthR._scale.set_format_value_func((_s, v) => `${Math.round(v)}`);
    const strengthWrite = debounce((v) => {
        if (patchShell({ blurStrength: v })) return;
        reverting = true;
        strengthR._scale.set_value(current().blurStrength);
        reverting = false;
        ctx.oops(failed);
    });

    const blurR = switchRow('Blur', 'Blur behind bars, menus, notifications, launcher, and app grid',
        current().blur, (on, sw) => {
            if (reverting) return;
            if (!patchShell({ blur: on })) {
                reverting = true;
                sw.set_active(current().blur);
                reverting = false;
                ctx.oops(failed);
            }
            strengthR.set_sensitive(current().blur);
            syncNote();
        });
    strengthR.set_sensitive(current().blur);

    const pct = (v) => Math.round(v * 100);
    const transR = sliderRow('Transparency', 'How much background shows through shell surfaces',
        pct(current().transparency), (v) => { if (!reverting) transWrite.call(Math.round(v) / 100); },
        { min: 0, max: pct(MAX_TRANSPARENCY), step: 5, snap: true });
    transR._scale.set_draw_value(true);
    transR._scale.set_value_pos(Gtk.PositionType.LEFT);
    transR._scale.set_format_value_func((_s, v) => `${Math.round(v)}%`);
    const transWrite = debounce((v) => {
        if (patchShell({ transparency: v })) return;
        reverting = true;
        transR._scale.set_value(pct(current().transparency));
        reverting = false;
        ctx.oops(failed);
    });

    const stopWatch = watchBlurActive(Gio, (v) => {
        blurActive = v;
        syncNote();
    });
    syncNote();
    ctx.onTeardown(() => {
        strengthWrite.flush();
        transWrite.flush();
        stopWatch();
    });

    const g = group('Transparency and blur', [blurR, strengthR, transR]);
    g.append(note);
    // Pages stay alive in the settings stack, and a profile or a hand edit can
    // change `shell` meanwhile: show the saved values each time the group is
    // shown again. Pending slider writes land first; the update itself writes
    // nothing (the handlers skip while `reverting` is set).
    g.connect('map', () => {
        strengthWrite.flush();
        transWrite.flush();
        // A corrupt or half-written file keeps what the controls show.
        if (activeConfig() === 'corrupt') return;
        const cur = current();
        reverting = true;
        blurR._switch.set_active(cur.blur);
        strengthR._scale.set_value(cur.blurStrength);
        transR._scale.set_value(pct(cur.transparency));
        reverting = false;
        strengthR.set_sensitive(cur.blur);
        syncNote();
    });
    return g;
}

function build(ctx) {
    const { widget, box } = page('Appearance',
        'Themes restyle every shell surface immediately using a single CSS file.');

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
                if (picked.id === currentThemeId()) return; // already on it: nothing to try
                const err = trialApply(ctx, {
                    reason: 'pre-theme',
                    what: `The ${picked.name} theme`,
                    apply: () => (applyTheme(picked) ? null
                        : `Could not write ${THEME_TARGET}. Check permissions and disk space.`),
                    onRevert: () => rebuildCards(),
                    files: ['theme.css'],
                });
                if (err) ctx.oops(err);
                else rebuildCards();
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
    // One linked pair, so the selected half reads as the choice.
    const schemeBtns = new Gtk.Box({ spacing: 0 });
    schemeBtns.add_css_class('linked');
    schemeBtns.add_css_class('settings-choice');
    schemeBtns.append(lightBtn);
    schemeBtns.append(darkBtn);
    schemeRow.append(schemeBtns);
    styleGroup.append(schemeRow);

    // --- Accent color ---
    // Stored as `shell.accent` in config.json; the bar consumes it live (active
    // dot, running-app underline, notification badge). Portal-served accent for
    // third-party apps is tracked as follow-up work.
    const ACCENTS = loadAccents();
    const shellCfg = shellConfig;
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
                if (!patchShell({ accent: hex }))
                    ctx.oops('Could not save config.json. Check permissions and disk space.');
                syncAccent();
            });
            swBtns.push([b, hex]);
            accentRow.append(b);
        });
        syncAccent();
    }
    styleGroup.append(accentRow);
    box.append(styleGroup);
    box.append(translucencyGroup(ctx));

    // --- Wallpaper ---
    const wp = () => {
        const c = activeConfig();
        const w = c && typeof c === 'object' ? c.wallpaper : null;
        return w && typeof w === 'object' ? w : {};
    };
    const patchWp = (patch) => {
        // Any change made HERE is the user's own choice, so clear the marker that says
        // the current wallpaper was supplied by a profile. Applying a shell profile
        // consults it: a profile may replace a wallpaper it (or a preset) put there,
        // and must never replace one the user picked. This is the single funnel for
        // every wallpaper edit in Settings, so clearing it here covers all of them.
        const next = { ...wp(), ...patch };
        delete next.from_profile;
        const ok = writeConfigPatch({ wallpaper: next });
        if (!ok) ctx.oops('Could not save config.json. Check permissions and disk space.');
        syncPreview();
        return ok;
    };

    // The preview is a small picture of the desktop, so it is drawn in the shape of
    // the screen and nothing else. It used to be a full-width strip 160px tall, which
    // meant its proportions came from how wide the window happened to be: 16:9 at one
    // size, a letterbox slit at another, and every one of those is a different crop of
    // the same image. Centred at a fixed height, the shape is the screen's, always.
    // Mutable: corrected on map, once there is a screen to be the shape of.
    let ASPECT = screenAspect();
    /** [frame, width, picture, path] for every cell that must stay screen-shaped. */
    const aspectCells = [];
    const PREVIEW_H = 190;
    let PREVIEW_W = Math.round(PREVIEW_H * ASPECT);
    const preview = new Gtk.Picture({ content_fit: Gtk.ContentFit.COVER });
    preview.add_css_class('theme-swatch');
    // The frame is what holds the shape. A centred Picture with a size request does
    // not: a size request is a minimum, and the picture's natural size comes from the
    // texture, so a square wallpaper produced a square preview. obey_child:false makes
    // the frame allocate its child at OUR ratio and centre it, whatever the image is.
    const previewFrame = new Gtk.AspectFrame({ ratio: ASPECT, obey_child: false, child: preview });
    previewFrame.set_size_request(-1, PREVIEW_H);
    const previewNote = dim('');
    const syncPreview = () => {
        const c = wp();
        const img = typeof c.default === 'string' ? c.default : (c.default?.dark || c.default?.light || null);
        if (c.source !== 'folder' && img && GLib.file_test(img, GLib.FileTest.EXISTS)) {
            // Decoded at preview size, not full size. set_filename() decoded the whole
            // 4K photograph on every wallpaper change, and its natural size then fought
            // the layout for how big the preview should be.
            try {
                // 3x the nominal box: the frame fills the card, so the preview is
                // drawn well above its minimum height on any normal window.
                preview.set_paintable(croppedTexture(img, PREVIEW_W * 3, PREVIEW_H * 3));
            } catch (e) {
                preview.set_filename(img);   // odd format the pixbuf loader refused
            }
            previewFrame.set_visible(true);
            previewNote.set_label(`Image: ${img}`);
        } else if (c.source === 'folder') {
            previewFrame.set_visible(false);
            const f = typeof c.folder === 'string' ? c.folder : (c.folder?.light || c.folder?.dark || '-');
            // Rotation lives INSIDE the folder object (the-wallpaper's contract).
            const rotation = (typeof c.folder === 'object' && c.folder?.rotation) || 'slideshow';
            previewNote.set_label(`Folder: ${f}   ·   ${rotation}`);
        } else {
            // Mirrors the daemon's resolveSource: explicit image mode (or any
            // configured image, incl. per-output) keeps the daemon in image
            // mode even when the global file is missing; only a truly unset
            // config falls back to the FOLDER rotation ("no wallpaper" lied).
            previewFrame.set_visible(false);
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

    const pickImage = new Gtk.Button({ label: 'Choose image…' });
    pickImage.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose wallpaper image' });
        dialog.open(ctx.getWindow(), null, (d, res) => {
            try {
                const path = d.open_finish(res)?.get_path();
                if (path) patchWp({ source: 'image', default: path });
            } catch (e) { /* dismissed */ }
        });
    });
    const pickFolder = new Gtk.Button({ label: 'Choose folder…' });
    pickFolder.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose wallpaper folder' });
        dialog.select_folder(ctx.getWindow(), null, (d, res) => {
            try {
                const path = d.select_folder_finish(res)?.get_path();
                if (path) patchWp({ source: 'folder', folder: folderWithPath(wp().folder, path) });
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
    pv.append(previewFrame);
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

    // --- WHERE a picked wallpaper lands ------------------------------------------
    //
    // The daemon already resolves a (monitor, workspace) pair through four levels:
    //   workspaces.<ws>.outputs.<connector> -> workspaces.<ws>.default
    //   -> outputs.<connector>              -> default
    // These two pickers choose which of the four a click writes to, so the UI offers
    // exactly what the config has always supported and nothing it does not.
    const screens = listScreens();
    const wsCount = workspaceCount();
    let pickScreen = 0;    // 0 = every screen
    let pickWorkspace = 0; // 0 = every workspace

    const screenR = screens.length > 1
        ? comboRow('Screen', 'Which monitor this wallpaper is for',
            ['All screens', ...screens.map((o) => o.label)], 0, (idx) => { pickScreen = idx; })
        : null;
    const workspaceR = wsCount > 1
        ? comboRow('Workspace', 'Which workspace this wallpaper is for',
            ['All workspaces', ...Array.from({ length: wsCount }, (_, i) => `Workspace ${i + 1}`)],
            0, (idx) => { pickWorkspace = idx; })
        : null;

    /** Merge `patch` into the scope the pickers name, without disturbing the others. */
    const patchScope = (patch) => {
        const root = { ...wp() };
        const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? { ...v } : {});
        if (pickWorkspace === 0 && pickScreen === 0) {
            Object.assign(root, patch);                      // the global default
        } else if (pickWorkspace === 0) {
            const outputs = obj(root.outputs);
            outputs[screens[pickScreen - 1].name] = patch.default;
            root.outputs = outputs;
        } else {
            const all = obj(root.workspaces);
            const one = obj(all[String(pickWorkspace - 1)]);
            if (pickScreen === 0) {
                one.default = patch.default;
            } else {
                const outputs = obj(one.outputs);
                outputs[screens[pickScreen - 1].name] = patch.default;
                one.outputs = outputs;
            }
            all[String(pickWorkspace - 1)] = one;
            root.workspaces = all;
        }
        // `source` is GLOBAL, so only a change to the global default may set it.
        //
        // Setting it from a scoped write turned the folder slideshow off everywhere to
        // put one image on one screen — and clearing that override afterwards left
        // folder mode off, because nothing turned it back on. A per-workspace entry
        // already overrides folder mode on its own (see CONFIG.md), so it needs no help.
        if (patch.source && pickWorkspace === 0 && pickScreen === 0) root.source = patch.source;
        return patchWp(root);
    };

    /** What the chosen scope currently holds, so light/dark edits build on it. */
    const scopeImage = () => {
        const w = wp();
        const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
        if (pickWorkspace === 0) {
            return pickScreen === 0 ? w.default : obj(w.outputs)[screens[pickScreen - 1].name];
        }
        const one = obj(obj(w.workspaces)[String(pickWorkspace - 1)]);
        return pickScreen === 0 ? one.default : obj(one.outputs)[screens[pickScreen - 1].name];
    };

    const applyWall = (path) => {
        const cur = scopeImage();
        const prev = typeof cur === 'object' && cur !== null ? cur
            : typeof cur === 'string' ? { light: cur, dark: cur } : {};
        const next = applyTarget === 0 ? { light: path, dark: path }
            : applyTarget === 1 ? { ...prev, light: path }
            : { ...prev, dark: path };
        // A per-MONITOR override does nothing while the folder slideshow is running:
        // resolveSource is global, so folder mode draws from the folder on every screen
        // and never consults `outputs`. Rather than silently do nothing — or silently
        // switch the whole desktop to image mode to make it work — say so. (A
        // per-WORKSPACE override is different: it wins over folder mode by design.)
        // The same question the daemon asks, not just the explicit setting. `source`
        // unset means "image if one is configured anywhere, otherwise the folder", so a
        // fresh config with pictures in ~/Pictures/wallpaper IS running the slideshow
        // while `source === 'folder'` is false. Checking only the explicit value let a
        // per-monitor image through — and adding one flips the global resolver to image
        // mode, stopping the slideshow on every screen and leaving the others on the
        // solid fill. Mirrors resolveSource/anyConfiguredImage in the-wallpaper.
        const resolvesToFolder = () => {
            const w = wp();
            if (w.source === 'folder') return true;
            if (w.source === 'image') return false;
            const themed = (v) => (typeof v === 'string' ? v : (v?.light || v?.dark || null));
            if (themed(w.default)) return false;
            const outs = w.outputs && typeof w.outputs === 'object' ? w.outputs : {};
            return !Object.keys(outs).some((k) => themed(outs[k]));
        };
        const folderMode = resolvesToFolder();
        if (folderMode && pickScreen !== 0 && pickWorkspace === 0) {
            ctx.oops(
                'Per-monitor wallpapers require image mode. Folder slideshow uses the '
                + 'same folder on every screen. Pick a single image first, '
                + 'or set a wallpaper for a workspace instead.');
            return;
        }
        patchScope({ source: 'image', default: next });
        refreshOverrides();
    };
    const THUMB_W = 148;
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
                    const pic = new Gtk.Picture({ content_fit: Gtk.ContentFit.COVER });
                    // 3x, not 2x: a cell is allocated the row width divided by however
                    // many fit, which on a wide window is comfortably more than THUMB_W,
                    // and a 2x texture was already being upscaled.
                    pic.set_paintable(
                        croppedTexture(p, THUMB_W * 3, Math.round((THUMB_W * 3) / ASPECT)));
                    // An AspectFrame, not a size request. A size request is only a
                    // MINIMUM, so the flow box was free to hand a cell any width it
                    // liked while the height stayed put — which is how a 16:9 wallpaper
                    // came out square in a narrow window and a sliver in a wide one.
                    // obey_child:false makes the frame allocate its CHILD at this ratio
                    // and centre it there. The frame itself still takes whatever shape
                    // the flow box hands it; the picture inside is the part that is
                    // guaranteed, and the picture is what you see.
                    const cell = new Gtk.AspectFrame({ ratio: ASPECT, obey_child: false, child: pic });
                    cell.set_size_request(THUMB_W, Math.round(THUMB_W / ASPECT));
                    aspectCells.push([cell, THUMB_W, pic, p]);
                    const btn = new Gtk.Button({ tooltip_text: p });
                    btn.add_css_class('flat');
                    btn.add_css_class('wp-thumb');
                    btn.set_child(cell);
                    btn.connect('clicked', () => applyWall(p));
                    wallFlow.append(btn);
                } catch (e) {
                    // Say so. This catch is how a decode bug that hits EVERY wallpaper
                    // looks like "no wallpapers installed" instead of a stack trace.
                    printerr(`the-settings: could not read ${p}: ${e}`);
                }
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
    // --- what is currently overridden, and how to undo it ------------------------
    //
    // An override you cannot see is a trap: the wallpaper on one screen stops matching
    // the others and nothing in the UI says why or offers to undo it. Every scope that
    // holds an image is listed here with a way to clear it.
    const overrideBox = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL, spacing: 4,
        margin_start: 10, margin_end: 10, margin_bottom: 8,
    });
    const nameOfPath = (v) => {
        const one = typeof v === 'string' ? v : (v?.dark || v?.light || null);
        return one ? GLib.path_get_basename(one) : null;
    };
    const clearScope = (wsIdx, connector) => {
        const root = { ...wp() };
        const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? { ...v } : {});
        if (wsIdx === null) {
            const outputs = obj(root.outputs);
            delete outputs[connector];
            if (Object.keys(outputs).length) root.outputs = outputs;
            else delete root.outputs;
        } else {
            const all = obj(root.workspaces);
            const one = obj(all[String(wsIdx)]);
            if (connector === null) {
                delete one.default;
            } else {
                const outputs = obj(one.outputs);
                delete outputs[connector];
                if (Object.keys(outputs).length) one.outputs = outputs;
                else delete one.outputs;
            }
            // An empty scope is removed rather than left as {}: it would resolve to
            // nothing anyway, and a config full of empty objects is a config nobody
            // wants to read.
            if (Object.keys(one).length) all[String(wsIdx)] = one;
            else delete all[String(wsIdx)];
            if (Object.keys(all).length) root.workspaces = all;
            else delete root.workspaces;
        }
        patchWp(root);
        refreshOverrides();
    };
    function refreshOverrides() {
        for (let c = overrideBox.get_first_child(); c; c = overrideBox.get_first_child()) {
            overrideBox.remove(c);
        }
        const w = wp();
        const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
        const labelFor = (conn) =>
            screens.find((o) => o.name === conn)?.label || conn;
        const entries = [];
        for (const [conn, v] of Object.entries(obj(w.outputs))) {
            const n = nameOfPath(v);
            if (n) entries.push({ text: `${labelFor(conn)}: ${n}`, ws: null, conn });
        }
        for (const [ws, scope] of Object.entries(obj(w.workspaces))) {
            const sc = obj(scope);
            const n = nameOfPath(sc.default);
            if (n) entries.push({ text: `Workspace ${Number(ws) + 1}: ${n}`, ws: Number(ws), conn: null });
            for (const [conn, v] of Object.entries(obj(sc.outputs))) {
                const m = nameOfPath(v);
                if (m) {
                    entries.push({
                        text: `Workspace ${Number(ws) + 1} · ${labelFor(conn)}: ${m}`,
                        ws: Number(ws),
                        conn,
                    });
                }
            }
        }
        if (!entries.length) {
            overrideBox.set_visible(false);
            return;
        }
        overrideBox.set_visible(true);
        overrideBox.append(dim('Overrides. These screens and workspaces ignore the wallpaper above'));
        for (const e of entries) {
            const line = new Gtk.Box({ spacing: 8 });
            const lbl = new Gtk.Label({ label: e.text, xalign: 0, hexpand: true, ellipsize: 3 });
            const clear = new Gtk.Button({ label: 'Clear' });
            clear.add_css_class('flat');
            clear.connect('clicked', () => clearScope(e.ws, e.conn));
            line.append(lbl);
            line.append(clear);
            overrideBox.append(line);
        }
    }

    const scopeRows = [targetR];
    if (screenR) scopeRows.push(screenR);
    if (workspaceR) scopeRows.push(workspaceR);
    const wg = group('Wallpapers on this system', scopeRows);
    wg._card.append(overrideBox);
    wg._card.append(wallFlow);
    box.append(wg);
    refreshOverrides();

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
    const stacksR = switchRow('Use stacks', 'Group loose desktop files into stacks by kind',
        desk().stacks === true, (on, sw) => {
            if (reverting) return;
            if (!patchDesktop({ stacks: on })) revert(sw, desk().stacks === true);
        });
    const iconsR = switchRow('Show desktop icons', 'Show files from ~/Desktop on the wallpaper',
        desk().icons === true, (on, sw) => {
            if (reverting) return;
            // Only follow through on a LANDED write — a failed one is reverted
            // so the switch never shows an unpersisted state.
            if (patchDesktop({ icons: on })) stacksR._switch.set_sensitive(on);
            else revert(sw, desk().icons === true);
        });
    stacksR._switch.set_sensitive(desk().icons === true);
    box.append(group('Desktop', [iconsR, stacksR]));

    // Windows (config `windows`): corner rounding and the open, close and move
    // animations the compositor draws. Merged inside the config write's race
    // guard, since `windows` is written as one object.
    const windowsCfg = () => {
        const c = activeConfig();
        const w = c !== 'corrupt' && c.windows && typeof c.windows === 'object' && !Array.isArray(c.windows) ? c.windows : {};
        return {
            radius: Number.isInteger(w.radius) ? Math.max(0, Math.min(64, w.radius)) : 12,
            animations: w.animations !== false,
        };
    };
    const patchWindows = (patch) => mutateConfig((cfg) => {
        const base = cfg.windows && typeof cfg.windows === 'object' && !Array.isArray(cfg.windows) ? cfg.windows : {};
        cfg.windows = { ...base, ...patch };
    });
    let revertingRadius = false;
    const radiusR = spinRow('Rounded corners', 'Corner radius of app windows in pixels. Set 0 for square corners',
        windowsCfg().radius, (v, spin) => {
            if (revertingRadius) return;
            if (patchWindows({ radius: v })) return;
            // The write did not land: the control shows what is saved, not the wish.
            revertingRadius = true;
            spin.set_value(windowsCfg().radius);
            revertingRadius = false;
            ctx.oops('Could not save settings. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');
        }, { min: 0, max: 64, step: 1 });
    const animR = switchRow('Animate windows', 'Animate windows when opening, closing, or moving',
        windowsCfg().animations, (on, sw) => {
            if (reverting) return;
            if (!patchWindows({ animations: on })) revert(sw, windowsCfg().animations);
        });
    box.append(group('Windows', [radiusR, animR]));

    box.append(dim('Per-screen and per-workspace wallpapers are saved in config.json.'));

    // Which screen this window is on is only knowable once it is on one, so the
    // screen-shaped things are built against the largest monitor and corrected here.
    // Re-run on every map, not just the first: opening this page again after dragging
    // the window to a differently shaped monitor picks up the new shape.
    widget.connect('map', () => {
        const r = aspectUnder(widget);
        if (!r || Math.abs(r - ASPECT) < 0.001) return;
        ASPECT = r;
        PREVIEW_W = Math.round(PREVIEW_H * ASPECT);
        previewFrame.set_ratio(ASPECT);
        // Re-decode: the texture was cropped to the old shape, and leaving it would
        // show a crop of a crop.
        syncPreview();
        for (const [cell, w, pic, path] of aspectCells) {
            cell.set_ratio(ASPECT);
            cell.set_size_request(w, Math.round(w / ASPECT));
            // Re-cropped, not just re-framed: the texture was cut to the shape we
            // guessed before the window had a screen, and showing it in a differently
            // shaped frame would be a crop of a crop.
            try {
                pic.set_paintable(croppedTexture(path, w * 3, Math.round((w * 3) / ASPECT)));
            } catch (e) {
                printerr(`the-settings: could not re-read ${path}: ${e}`);
            }
        }
    });

    return widget;
}

export default {
    id: 'appearance',
    title: 'Appearance',
    icon: 'applications-graphics-symbolic',
    group: 'Display & shell',
    keywords: ['theme', 'style', 'wallpaper', 'background', 'color', 'dark', 'css', 'desktop', 'icons', 'stacks',
        'blur', 'transparency', 'translucent', 'opacity', 'glass'],
    sections: [
        { title: "Theme", keywords: ["style", "dark", "css"] },
        { title: "Transparency and blur", keywords: ["blur", "transparent", "translucent", "opacity", "glass", "frosted"] },
        { title: "Wallpaper", keywords: ["background", "image"] },
        { title: "Wallpaper scaling", keywords: ["zoom", "fit", "stretch", "tile"] },
        { title: "Desktop icons", keywords: ["desktop", "icons", "stacks", "files"] },
    ],
    build,
};
