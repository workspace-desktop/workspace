// Dash opens beside the launcher button. The sheet shares the bar's background.
// Next to a bar that touches its screen edge it is glued to the bar, with square
// corners where it touches. Next to a bar that floats it is a pane of its own,
// with the bar's corner radius and the same gap. The Dash has a search field
// with "Filter results", sectioned results with "See N more results", and the
// lens bar along the bottom (home, recents, applications, files, videos, music,
// photos).
//
// Sources are all local: Gio.AppInfo for apps, Gtk.RecentManager for recent
// files, and shallow listings of the XDG folders (Documents, Videos, Music,
// Pictures). File results show their cached thumbnail, a small preview of a
// photo, or the album cover next to a song (see thumbs.js). Files open with
// their default application, and everything launches through the host.
//
// Settings (items[].settings, also on the Extensions page in Settings):
// `width` and `height`, each a number of px or a percentage such as "60%" of
// the room beside the bar on the screen the Dash opens on. Without them the
// Dash is Unity's size. See dashSize() in dash-model.js for the bounds.
// `separator`: true draws a thin line between the button and the apps before it.

import { desktopAppIcon, onAccentChange } from '../../../workspace-theme/accent-icons.js';
import { recentFiles as readRecentFiles } from '../../../workspace-theme/privacy.js';
import {
    DASH, LENS_FILTERS, appPassesFilter, dashAttach, dashGap, dashHeaderHeight, dashSize, filePassesFilter,
    filesLensItems, homeFilesItems, homeSections, isMedia, newestMatching, planSections, uniqueByUri,
} from '../../dash-model.js';
import { holdClicks } from '../../../workspace-theme/clicks.js';
import { pathTip, wrapTip } from '../../../workspace-theme/tooltip.js';
import { sizeDockButton } from '../../indicators.js';
import { schedulePopoverGc } from '../../popover.js';
import { Thumbnails } from '../../thumbs.js';

const LENSES = [
    { id: 'home', icon: 'user-home-symbolic', label: 'Home', hint: 'Search your computer' },
    { id: 'recent', icon: 'document-open-recent-symbolic', label: 'Recents', hint: 'Search recent files' },
    { id: 'apps', icon: 'view-app-grid-symbolic', label: 'Applications', hint: 'Search applications' },
    { id: 'files', icon: 'folder-documents-symbolic', label: 'Files and folders', hint: 'Search files and folders' },
    { id: 'videos', icon: 'video-x-generic-symbolic', label: 'Videos', hint: 'Search videos' },
    { id: 'music', icon: 'audio-x-generic-symbolic', label: 'Music', hint: 'Search music' },
    { id: 'photos', icon: 'image-x-generic-symbolic', label: 'Photos', hint: 'Search photos' },
];
const LENS_BY_ID = new Map(LENSES.map((l) => [l.id, l]));

const MEDIA_LENS = {
    videos: { dir: 'VIDEOS', mime: 'video/' },
    music: { dir: 'MUSIC', mime: 'audio/' },
    photos: { dir: 'PICTURES', mime: 'image/' },
};

// Most results one section builds, so a big library cannot stall the open.
const LIMIT = { apps: 400, files: 90, media: 90 };
const ICON_SIZE = 64;
const CORNER_CLASSES = ['top-left', 'top-right', 'bottom-right', 'bottom-left'].map((c) => `dash-corner-${c}`);

const CSS =
    // The popover itself draws nothing: no arrow, margin, border or shadow,
    // so the sheet inside sits exactly on the bar's edge.
    'popover.dash-panel, popover.dash-panel > contents, popover.dash-panel > arrow {'
        + ' background: none; border: none; box-shadow: none; padding: 0; margin: 0; border-radius: 0; min-width: 0; min-height: 0; }'
    // The sheet wears .bar-surface (the bar's own background in every theme)
    // and is square on the sides that touch the bar or a screen edge. The one
    // free corner is rounded, and the two free sides get a faint edge.
    + '.dash-sheet:not(.dash-floating) { border-radius: 0; }'
    + '.dash-sheet.dash-floating { border: 1px solid alpha(currentColor, 0.12); }'
    + '.dash-sheet.dash-corner-bottom-right { border-bottom-right-radius: 12px; border-right: 1px solid alpha(currentColor, 0.12); border-bottom: 1px solid alpha(currentColor, 0.12); }'
    + '.dash-sheet.dash-corner-bottom-left { border-bottom-left-radius: 12px; border-left: 1px solid alpha(currentColor, 0.12); border-bottom: 1px solid alpha(currentColor, 0.12); }'
    + '.dash-sheet.dash-corner-top-right { border-top-right-radius: 12px; border-right: 1px solid alpha(currentColor, 0.12); border-top: 1px solid alpha(currentColor, 0.12); }'
    + '.dash-sheet.dash-corner-top-left { border-top-left-radius: 12px; border-left: 1px solid alpha(currentColor, 0.12); border-top: 1px solid alpha(currentColor, 0.12); }'
    + 'separator.dash-separator { background: alpha(currentColor, 0.18); }'
    + 'separator.dash-separator.horizontal { min-width: 28px; min-height: 1px; }'
    + 'separator.dash-separator.vertical { min-width: 1px; min-height: 28px; }'
    // The launcher button stays lit while the Dash is open.
    + '.bar-surface button.dash-bfb { border-radius: 10px; padding: 0; }'
    + '.bar-surface button.dash-bfb.dash-open { background: alpha(currentColor, 0.22); }'
    // Unity's search field: a thin edge and an italic hint. The fill follows the
    // text color, so it is a light tint on a dark sheet and a dark one on a light sheet.
    + '.dash-sheet entry.dash-search { background: alpha(currentColor, 0.06); color: inherit; border: 1px solid alpha(currentColor, 0.2);'
        + ' border-radius: 9px; min-height: 38px; padding: 0 12px; font-size: 1.12em; box-shadow: none; outline: none; }'
    + '.dash-sheet entry.dash-search:focus-within { border-color: alpha(@workspace_accent, 0.8); }'
    + '.dash-sheet entry.dash-search text { color: inherit; }'
    + '.dash-sheet entry.dash-search text placeholder { color: alpha(currentColor, 0.5); font-style: italic; }'
    + '.dash-sheet entry.dash-search image { color: inherit; opacity: 0.8; }'
    + '.bar-surface .dash-sheet button.dash-link { padding: 4px 8px; border-radius: 4px; background: none; opacity: 0.85; }'
    + '.bar-surface .dash-sheet button.dash-link:hover, .bar-surface .dash-sheet button.dash-link:checked { background: alpha(currentColor, 0.10); opacity: 1; }'
    // Section headers: a small icon, the title, and "See N more results".
    + '.dash-section-head { margin-top: 4px; }'
    + '.dash-section-title { font-size: 1.05em; }'
    + '.dash-section-icon { opacity: 0.85; }'
    + '.bar-surface .dash-sheet button.dash-more { padding: 1px 6px; border-radius: 4px; font-size: 0.86em; opacity: 0.6; background: none; }'
    + '.bar-surface .dash-sheet button.dash-more:hover, .bar-surface .dash-sheet button.dash-more:focus-visible { opacity: 1; background: alpha(currentColor, 0.10); }'
    // Result tiles.
    // Unity's tiles are tall: the icon, then room for two lines of name.
    + '.dash-sheet flowboxchild.dash-cell { padding: 14px 4px 10px 4px; border-radius: 6px; background: none; color: inherit; outline: none; }'
    + '.dash-sheet flowboxchild.dash-cell:hover { background: alpha(currentColor, 0.10); }'
    + '.dash-sheet flowboxchild.dash-cell:focus-visible { background: alpha(currentColor, 0.16); box-shadow: inset 0 0 0 1px alpha(currentColor, 0.45); }'
    + '.dash-sheet flowboxchild.dash-cell label { font-size: 0.86em; min-height: 2.5em; }'
    + '.dash-sheet .dash-empty { opacity: 0.6; margin-top: 24px; }'
    // The filter column on the right.
    + '.dash-filters { border-left: 1px solid alpha(currentColor, 0.10); padding: 2px 14px 8px 14px; }'
    + '.dash-filter-title { font-weight: 700; opacity: 0.8; margin: 4px 0 6px 0; }'
    + '.bar-surface .dash-sheet button.dash-filter { padding: 5px 10px; border-radius: 4px; background: none; border: 1px solid alpha(currentColor, 0.22); }'
    + '.bar-surface .dash-sheet button.dash-filter:hover { background: alpha(currentColor, 0.08); }'
    + '.bar-surface .dash-sheet button.dash-filter:checked { background: alpha(currentColor, 0.20); border-color: alpha(currentColor, 0.5); }'
    // The lens bar: a line above it, dim icons, a small pointer over the active one.
    + '.dash-lens-bar { border-top: 1px solid alpha(currentColor, 0.1); padding: 0 0 4px 0; }'
    + '.bar-surface .dash-sheet button.dash-lens { padding: 0 16px 2px 16px; border-radius: 4px; background: none; opacity: 0.55; }'
    + '.bar-surface .dash-sheet button.dash-lens:hover, .bar-surface .dash-sheet button.dash-lens:focus-visible { opacity: 0.85; background: none; }'
    + '.bar-surface .dash-sheet button.dash-lens.active { opacity: 1; }'
    + '.dash-lens-pip { min-width: 0; min-height: 0; border-style: solid; border-width: 5px 5px 0 5px;'
        + ' border-color: currentColor transparent transparent transparent; margin-bottom: 4px; opacity: 0; }'
    + '.dash-lens.active .dash-lens-pip { opacity: 1; }';

export function enable(ctx) {
    const { Gtk, Gio, GLib, Gdk } = ctx;

    const display = Gdk.Display.get_default();
    if (display) {
        // One provider per display; the text reloads on every enable, so a
        // hot-reloaded extension updates its own styling (EXTENSIONS.md#hot-reload).
        let provider = display._workspaceDashCssProvider;
        if (!provider) {
            provider = new Gtk.CssProvider();
            display._workspaceDashCssProvider = provider;
            Gtk.StyleContext.add_provider_for_display(display, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        provider.load_from_string(CSS);
    }

    const thumbs = new Thumbnails({ log: (e, m) => ctx.logError(e, m) });

    // ---- the launcher button ------------------------------------------------------
    const btn = new Gtk.Button();
    const img = Gtk.Image.new_from_icon_name('workspace-logo-symbolic');
    btn.set_child(img);
    const size = () => {
        const side = sizeDockButton({ Gtk }, btn, ctx);
        img.set_pixel_size(Math.max(16, side - 12));
    };
    size();
    let separator = null;
    const turn = () => {
        const vertical = ctx.barEdge === 'left' || ctx.barEdge === 'right';
        widget.set_orientation(vertical ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL);
        separator.set_orientation(vertical ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL);
    };
    let widget = btn;
    if (ctx.settings?.separator === true) {
        widget = new Gtk.Box({ spacing: 6 });
        separator = new Gtk.Separator({ halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
        separator.add_css_class('dash-separator');
        widget.append(separator);
        widget.append(btn);
        turn();
    }
    ctx.onBarChanged(() => {
        size();
        if (separator) turn();
    });
    btn.add_css_class('flat');
    btn.add_css_class('taskbar-item');
    btn.add_css_class('dash-bfb');
    btn.set_tooltip_text('Dash');
    btn.update_property([Gtk.AccessibleProperty.LABEL], ['Dash']);

    // ---- data ---------------------------------------------------------------------
    let apps = []; // { info, name, lower, categories }
    const rescanApps = () => {
        apps = [];
        for (const info of Gio.AppInfo.get_all()) {
            try {
                if (!info.should_show()) continue;
                const name = info.get_display_name() || info.get_name() || '';
                if (!name) continue;
                apps.push({
                    info,
                    name,
                    lower: `${name} ${info.get_description() || ''}`.toLowerCase(),
                    categories: info.get_categories?.() || '',
                });
            } catch (e) { /* skip a broken .desktop file */ }
        }
        apps.sort((a, b) => a.name.localeCompare(b.name));
    };

    // Recent files, newest first: { uri, name, mime }
    const recentFiles = () => readRecentFiles(Gtk, { checkExists: true });

    // Shallow listing of an XDG folder: the newest `limit` entries that pass
    // `keep` (the search and type filters), so an older match is found too.
    // `mimePrefix` '' keeps every visible entry. The listing is synchronous,
    // so it stops after SCAN_MAX entries: a folder with thousands of files
    // must not stall the open.
    const SCAN_MAX = 1000;
    const xdgFiles = (which, mimePrefix, limit, keep = () => true) => {
        const out = [];
        try {
            const path = GLib.get_user_special_dir(GLib.UserDirectory[`DIRECTORY_${which}`]);
            if (!path || path === GLib.get_home_dir()) return out;
            const dir = Gio.File.new_for_path(path);
            const en = dir.enumerate_children(
                'standard::name,standard::display-name,standard::content-type,standard::is-hidden,time::modified',
                Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            try {
                let info;
                let scanned = 0;
                const rows = [];
                while (scanned++ < SCAN_MAX && (info = en.next_file(null)) !== null) {
                    if (info.get_is_hidden()) continue;
                    const mime = info.get_content_type() || '';
                    if (!mime.startsWith(mimePrefix)) continue;
                    rows.push({
                        uri: dir.get_child(info.get_name()).get_uri(),
                        name: info.get_display_name() || info.get_name(),
                        mime,
                        modified: info.get_attribute_uint64('time::modified'),
                    });
                }
                out.push(...newestMatching(rows, keep, limit));
            } finally {
                en.close(null);
            }
        } catch (e) { /* folder missing: empty lens */ }
        return out;
    };

    // ---- the sheet ----------------------------------------------------------------
    const pop = new Gtk.Popover({ has_arrow: false });
    pop.add_css_class('dash-panel');
    pop.set_parent(btn);

    const sheet = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    sheet.add_css_class('bar-surface');
    sheet.add_css_class('dash-sheet');
    sheet.set_overflow(Gtk.Overflow.HIDDEN);

    const header = new Gtk.Box({ spacing: 14, margin_start: DASH.pad, margin_end: DASH.pad - 12 });
    const search = new Gtk.SearchEntry({ hexpand: true, valign: Gtk.Align.CENTER });
    search.add_css_class('dash-search');
    header.append(search);

    const filterToggle = new Gtk.ToggleButton({ valign: Gtk.Align.CENTER, focus_on_click: false });
    filterToggle.add_css_class('dash-link');
    const filterBox = new Gtk.Box({ spacing: 4 });
    filterBox.append(new Gtk.Label({ label: 'Filter results' }));
    const filterArrow = Gtk.Image.new_from_icon_name('pan-end-symbolic');
    filterBox.append(filterArrow);
    filterToggle.set_child(filterBox);
    header.append(filterToggle);
    sheet.append(header);

    const body = new Gtk.Box({ vexpand: true });
    const content = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL, spacing: 4, margin_start: DASH.pad - 8, margin_end: DASH.pad - 8, margin_bottom: 8,
    });
    const scroll = new Gtk.ScrolledWindow({ hexpand: true, vexpand: true });
    scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    scroll.set_child(content);
    body.append(scroll);

    const filterColumn = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, width_request: 200 });
    filterColumn.add_css_class('dash-filters');
    // The filters scroll on their own, so a Dash set to a small height keeps
    // that height when a lens with many filters opens them.
    const filterScroll = new Gtk.ScrolledWindow({ vexpand: true, propagate_natural_width: true });
    filterScroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    filterScroll.set_child(filterColumn);
    const filterReveal = new Gtk.Revealer({
        transition_type: Gtk.RevealerTransitionType.SLIDE_LEFT,
        transition_duration: 160,
        reveal_child: false,
    });
    filterReveal.set_child(filterScroll);
    body.append(filterReveal);
    sheet.append(body);

    // ---- state --------------------------------------------------------------------
    let activeLens = 'home';
    let columns = DASH.columns;
    let rows = DASH.rows;
    const expanded = new Set(); // section ids the user expanded this open
    const filters = new Map(); // lens id -> Set of filter ids
    const filtersFor = (lens) => {
        if (!filters.has(lens)) filters.set(lens, new Set());
        return filters.get(lens);
    };
    // The first result, for Down and Enter in the search field: { child, open }.
    // `child` is a function, so nothing here holds on to a removed tile.
    let first = null;

    // ---- the lens bar -------------------------------------------------------------
    const lensBar = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
    const lensButtons = new Map();
    for (const lens of LENSES) {
        const lb = new Gtk.Button({ focus_on_click: false });
        lb.add_css_class('dash-lens');
        const col = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        const pip = new Gtk.Box({ halign: Gtk.Align.CENTER });
        pip.add_css_class('dash-lens-pip');
        col.append(pip);
        col.append(new Gtk.Image({ icon_name: lens.icon, pixel_size: 22 }));
        lb.set_child(col);
        lb.set_tooltip_text(lens.label);
        lb.update_property([Gtk.AccessibleProperty.LABEL], [lens.label]);
        ctx.connect(lb, 'clicked', () => setLens(lens.id));
        lensButtons.set(lens.id, lb);
        lensBar.append(lb);
    }
    const lensStrip = new Gtk.Box({ hexpand: true });
    lensStrip.add_css_class('dash-lens-bar');
    lensBar.set_hexpand(true);
    lensStrip.append(lensBar);
    sheet.append(lensStrip);
    pop.set_child(sheet);

    // ---- launching ----------------------------------------------------------------
    // Through the host's launchers, never Gio's launch(): the bar carries the
    // layer-shell preload (fatal to GTK2/3 apps that inherit it), a DBus
    // activation can land on the HOST display when nested, and apps belong in
    // app.slice so a compositor restart cannot take them down.
    const launchApp = (a) => {
        pop.popdown();
        try {
            ctx.launchApp(a.info);
        } catch (e) {
            ctx.logError(e, `dash: launch failed for ${a.name}`);
        }
    };
    const openFile = (f) => {
        pop.popdown();
        try {
            ctx.openUri(f.uri, f.mime ? { contentType: f.mime } : undefined);
        } catch (e) {
            ctx.logError(e, `dash: open failed for ${f.name}`);
        }
    };

    // ---- result tiles -------------------------------------------------------------
    // Widgets rebuilt on every search or lens change connect with plain
    // connect(), not ctx.connect(): ctx keeps every handler (and so every
    // widget) until the extension is disabled, which would keep each grid
    // ever built alive. These handlers go with their widget.
    const on = (obj, sig, cb) => obj.connect(sig, (...args) => {
        try {
            return cb(...args);
        } catch (e) {
            ctx.logError(e, `dash: ${sig} handler failed`);
            return false;
        }
    });
    const tile = (label, setIcon, tooltip) => {
        const child = new Gtk.FlowBoxChild();
        child.add_css_class('dash-cell');
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
        const icon = new Gtk.Image({ pixel_size: ICON_SIZE });
        setIcon(icon);
        v.append(icon);
        const lab = new Gtk.Label({
            label, wrap: true, max_width_chars: 14, justify: Gtk.Justification.CENTER, yalign: 0,
        });
        lab.set_wrap_mode?.(2); // PANGO_WRAP_WORD_CHAR
        lab.set_ellipsize?.(3); // PANGO_ELLIPSIZE_END
        lab.set_lines?.(2);
        v.append(lab);
        child.set_child(v);
        if (tooltip) child.set_tooltip_text(tooltip);
        child.update_property([Gtk.AccessibleProperty.LABEL], [label]);
        return child;
    };
    let openAppIcons = [];
    let stopAccent = null;
    const applyAppIcon = (icon, info) => {
        const gi = desktopAppIcon(info);
        if (gi) icon.set_from_gicon(gi);
        else icon.set_from_icon_name('application-x-executable');
    };
    const appTile = (a) =>
        tile(a.name, (icon) => {
            applyAppIcon(icon, a.info);
            openAppIcons.push({ icon, info: a.info });
        }, wrapTip(a.info.get_description() || a.name));
    const fileTip = (uri) => {
        const path = Gio.File.new_for_uri(uri).get_path();
        return path ? pathTip(path, GLib.get_home_dir()) : wrapTip(GLib.uri_unescape_string(uri, null) || uri);
    };
    const fileTile = (f) =>
        tile(f.name, (icon) => {
            // The type icon first, then the preview when it arrives.
            try {
                icon.set_from_gicon(Gio.content_type_get_icon(f.mime || 'application/octet-stream'));
            } catch (e) {
                icon.set_from_icon_name('text-x-generic');
            }
            thumbs.lookup(f.uri, f.mime, (t) => icon.set_from_paintable(t));
        }, fileTip(f.uri));

    // A click finds its item by the tile's place in the grid. Never key a map by
    // the tile: GJS drops a widget's JS object at a garbage collection and makes
    // a new one for the next signal, so the lookup would fail and the click do
    // nothing.
    const grid = (items, make, open) => {
        const fb = new Gtk.FlowBox({
            valign: Gtk.Align.START,
            max_children_per_line: columns,
            min_children_per_line: columns,
            selection_mode: Gtk.SelectionMode.NONE,
            activate_on_single_click: true,
            homogeneous: true,
            column_spacing: 0,
            row_spacing: 2,
        });
        for (const item of items) fb.append(make(item));
        const openAt = (i) => {
            if (items[i]) open(items[i]);
        };
        on(fb, 'child-activated', (_fb, child) => openAt(child.get_index()));
        holdClicks(Gtk, fb);
        // Up and Down past the grid's edge move on to the next section, the
        // way Tab does, instead of stopping with a bell.
        on(fb, 'keynav-failed', (_fb, dir) => {
            const root = fb.get_root();
            if (!root) return false;
            if (dir === Gtk.DirectionType.DOWN) return root.child_focus(Gtk.DirectionType.TAB_FORWARD);
            if (dir === Gtk.DirectionType.UP) return root.child_focus(Gtk.DirectionType.TAB_BACKWARD);
            return false;
        });
        if (!first) first = { child: () => fb.get_child_at_index(0), open: () => openAt(0) };
        return fb;
    };

    const sectionHead = (title, iconName, more, id) => {
        const h = new Gtk.Box({ spacing: 8, margin_start: 8 });
        h.add_css_class('dash-section-head');
        const ic = new Gtk.Image({ icon_name: iconName, pixel_size: 16 });
        ic.add_css_class('dash-section-icon');
        h.append(ic);
        const l = new Gtk.Label({ label: title, xalign: 0 });
        l.add_css_class('dash-section-title');
        h.append(l);
        if (more > 0) {
            const b = new Gtk.Button({ valign: Gtk.Align.CENTER, focus_on_click: false });
            b.add_css_class('dash-more');
            const bb = new Gtk.Box({ spacing: 2 });
            bb.append(new Gtk.Label({ label: `See ${more} more result${more === 1 ? '' : 's'}` }));
            bb.append(new Gtk.Image({ icon_name: 'pan-end-symbolic', pixel_size: 12 }));
            b.set_child(bb);
            on(b, 'clicked', () => {
                expanded.add(id);
                rebuild();
            });
            h.append(b);
        }
        return h;
    };
    const emptyNote = (t) => {
        const l = new Gtk.Label({ label: t });
        l.add_css_class('dash-empty');
        return l;
    };

    // ---- the filter column --------------------------------------------------------
    // Removing or hiding the focused widget makes GTK move the focus to the
    // first focusable widget of the bar, outside the sheet, where the key
    // capture no longer sees typing or Enter. Focus that was in `box` goes
    // back to the search field instead, without selecting the query.
    const keepTyping = (box, change) => {
        const had = box.get_focus_child() !== null;
        change();
        if (had && pop.get_visible()) {
            search.get_delegate()?.grab_focus_without_selecting();
            search.set_position(-1);
        }
    };

    const rebuildFilters = () => keepTyping(filterColumn, () => {
        for (let c = filterColumn.get_first_child(); c; c = filterColumn.get_first_child()) filterColumn.remove(c);
        const list = LENS_FILTERS[activeLens];
        filterToggle.set_visible(Boolean(list));
        header.set_margin_end(list ? DASH.pad - 12 : DASH.pad);
        if (!list) {
            filterToggle.set_active(false);
            return;
        }
        const t = new Gtk.Label({ label: activeLens === 'apps' ? 'Categories' : 'Type', xalign: 0 });
        t.add_css_class('dash-filter-title');
        filterColumn.append(t);
        const chosen = filtersFor(activeLens);
        for (const f of list) {
            const b = new Gtk.ToggleButton({ label: f.label, active: chosen.has(f.id), focus_on_click: false });
            b.add_css_class('dash-filter');
            b.get_child()?.set_xalign?.(0);
            on(b, 'toggled', () => {
                if (b.get_active()) chosen.add(f.id);
                else chosen.delete(f.id);
                rebuild();
            });
            filterColumn.append(b);
        }
    });
    ctx.connect(filterToggle, 'toggled', () => keepTyping(filterColumn, () => {
        const on = filterToggle.get_active();
        filterReveal.set_reveal_child(on);
        filterArrow.set_from_icon_name(on ? 'pan-down-symbolic' : 'pan-end-symbolic');
    }));

    // ---- building results ---------------------------------------------------------
    // The sections a lens shows: [{ id, title, icon, items, make, limit }]
    const sectionsFor = (lens, q) => {
        const sel = filtersFor(lens);
        const matchFile = (f) => !q || f.name.toLowerCase().includes(q);
        const appHits = () => apps.filter((a) => (!q || a.lower.includes(q)) && (lens !== 'apps' || appPassesFilter(a.categories, sel)));
        const media = (id) => {
            const { dir, mime } = MEDIA_LENS[id];
            return uniqueByUri(
                recentFiles().filter((f) => f.mime.startsWith(mime)),
                xdgFiles(dir, mime, LIMIT.media, matchFile),
            ).filter(matchFile);
        };
        const docs = () => homeFilesItems(
            recentFiles(),
            xdgFiles('DOCUMENTS', '', LIMIT.files, (f) => matchFile(f) && !isMedia(f.mime)),
        ).filter(matchFile);
        const appSection = { id: 'apps', title: 'Installed', icon: 'view-app-grid-symbolic', make: appTile, open: launchApp, limit: LIMIT.apps };
        const mediaSection = (id) => ({
            id, title: LENS_BY_ID.get(id).label, icon: LENS_BY_ID.get(id).icon, make: fileTile, open: openFile, limit: LIMIT.media, items: media(id),
        });

        if (lens === 'home') {
            return homeSections(sel).map((id) => {
                if (id === 'recent') {
                    return {
                        id, title: 'Recently used', icon: 'document-open-recent-symbolic', make: fileTile, open: openFile, limit: LIMIT.files,
                        items: recentFiles().filter(matchFile),
                    };
                }
                if (id === 'apps') return { ...appSection, items: appHits() };
                if (id === 'files') {
                    return { id, title: 'Files and folders', icon: 'folder-documents-symbolic', make: fileTile, open: openFile, limit: LIMIT.files, items: docs() };
                }
                return mediaSection(id);
            });
        }
        if (lens === 'apps') return [{ ...appSection, items: appHits() }];
        if (lens === 'recent') {
            return [{
                id: 'recent', title: 'Recently used', icon: 'document-open-recent-symbolic', make: fileTile, open: openFile, limit: LIMIT.files,
                items: recentFiles().filter((f) => matchFile(f) && filePassesFilter(f.mime, sel)),
            }];
        }
        if (lens === 'files') {
            return [{
                id: 'files', title: 'Files and folders', icon: 'folder-documents-symbolic', make: fileTile, open: openFile, limit: LIMIT.files,
                items: filesLensItems(
                    recentFiles(),
                    xdgFiles('DOCUMENTS', '', LIMIT.files, (f) => matchFile(f) && filePassesFilter(f.mime, sel)),
                    sel,
                ).filter(matchFile),
            }];
        }
        return [mediaSection(lens)];
    };

    const clearContent = () => {
        for (let c = content.get_first_child(); c; c = content.get_first_child()) content.remove(c);
        openAppIcons = [];
        first = null;
    };

    let builtQuery = null; // the query the results on screen were built for
    const rebuild = () => keepTyping(content, () => {
        clearContent();
        const q = search.get_text().trim().toLowerCase();
        builtQuery = q;
        const sections = sectionsFor(activeLens, q);
        const plan = planSections(
            sections.map((s) => ({ id: s.id, total: s.items.length, limit: s.limit })),
            { columns, rows, expanded },
        );
        const byId = new Map(sections.map((s) => [s.id, s]));
        for (const p of plan) {
            const s = byId.get(p.id);
            content.append(sectionHead(s.title, s.icon, p.more, s.id));
            content.append(grid(s.items.slice(0, p.shown), s.make, s.open));
        }
        if (!plan.length) {
            const label = LENS_BY_ID.get(activeLens).label.toLowerCase();
            content.append(emptyNote(q ? 'Nothing found' : activeLens === 'home' ? 'Nothing here yet' : `No ${label}`));
        }
    });

    const syncLenses = () => {
        for (const [id, lb] of lensButtons) {
            if (id === activeLens) lb.add_css_class('active');
            else lb.remove_css_class('active');
        }
        search.set_placeholder_text(LENS_BY_ID.get(activeLens).hint);
    };
    const setLens = (id) => {
        activeLens = id;
        expanded.clear();
        syncLenses();
        rebuildFilters();
        rebuild();
        scroll.get_vadjustment().set_value(0);
    };

    // ---- keyboard -----------------------------------------------------------------
    // search-changed comes about 150 ms after typing. Down and Enter can come
    // sooner, so they rebuild first if the results are for an older query.
    const catchUp = () => {
        // A late search-changed after close must not rebuild hidden results
        // or start preview work that the close can no longer cancel.
        if (!pop.get_visible()) return;
        if (search.get_text().trim().toLowerCase() === builtQuery) return;
        expanded.clear();
        rebuild();
        scroll.get_vadjustment().set_value(0);
    };
    // Clearing the field on open fires search-changed a moment later; the
    // results for an empty query are already there, so catchUp skips it.
    ctx.connect(search, 'search-changed', catchUp);
    ctx.connect(search, 'activate', () => {
        // The sheet sends every key to the search field, Enter included, so
        // this runs even when a result or button has the focus. Then Enter
        // activates that widget instead, unless the query changed since the
        // results were built: typing does not move the focus, so the focused
        // result may be from the old query, and the first new result opens.
        let focus = sheet;
        while (focus.get_focus_child()) focus = focus.get_focus_child();
        const current = search.get_text().trim().toLowerCase() === builtQuery;
        if (current && focus !== sheet && focus !== search && !focus.is_ancestor(search)) {
            focus.activate();
            return;
        }
        // Enter in the search field opens the first result (Unity muscle memory).
        catchUp();
        first?.open();
    });
    ctx.connect(search, 'stop-search', () => {
        // Escape clears the search first, then closes the Dash.
        if (search.get_text()) search.set_text('');
        else pop.popdown();
    });
    const keys = new Gtk.EventControllerKey();
    ctx.connect(keys, 'key-pressed', (_c, keyval) => {
        if (keyval !== Gdk.KEY_Down) return false;
        catchUp();
        return first?.child()?.grab_focus() ?? false;
    });
    search.add_controller(keys);
    // Typing anywhere in the sheet goes to the search field.
    search.set_key_capture_widget(sheet);

    // ---- placement ----------------------------------------------------------------
    const surfaceOf = (w) => {
        for (let p = w.get_parent(); p; p = p.get_parent()) {
            if (p.has_css_class('bar-surface')) return p;
        }
        return null;
    };
    const boundsIn = (w, target) => {
        try {
            const [ok, r] = w.compute_bounds(target);
            if (ok) return { x: r.get_x(), y: r.get_y(), w: r.get_width(), h: r.get_height() };
        } catch (e) { /* not in the same tree yet */ }
        return null;
    };
    const monitorSize = () => {
        try {
            const surface = btn.get_root()?.get_surface?.();
            const geo = surface ? btn.get_display()?.get_monitor_at_surface?.(surface)?.get_geometry?.() : null;
            if (geo?.width > 0) return { w: geo.width, h: geo.height };
        } catch (e) { /* not mapped yet */ }
        return { w: 1920, h: 1080 };
    };

    // Measure on every open because both the dock and the button can move.
    const place = () => {
        const edge = ['left', 'right', 'top', 'bottom'].includes(ctx.barEdge) ? ctx.barEdge : 'left';
        const surf = surfaceOf(btn);
        const b = surf ? boundsIn(surf, btn) : null; // the bar surface, in button coordinates
        const mon = monitorSize();
        const vertical = edge === 'left' || edge === 'right';
        const mine = b && vertical ? boundsIn(btn, surf) : null;
        const atBottom = mine && mine.y + mine.h / 2 > b.h / 2;
        const att = dashAttach(edge, atBottom);

        // Mirror the bar's own translucency class, so a bar with its own
        // transparency setting paints the sheet the same way.
        // Its corner radius too, when the sheet floats beside the bar.
        const gap = dashGap(ctx.barMargin, edge);
        const mirrored = gap ? /^bar-(alpha|radius)-/ : /^bar-alpha-/;
        for (const c of sheet.get_css_classes()) {
            if (/^bar-(alpha|radius)-/.test(c)) sheet.remove_css_class(c);
        }
        for (const c of surf?.get_css_classes() || []) {
            if (mirrored.test(c)) sheet.add_css_class(c);
        }
        for (const c of [...CORNER_CLASSES, 'dash-floating', 'bar-dock']) sheet.remove_css_class(c);
        if (gap) {
            sheet.add_css_class('dash-floating');
            sheet.add_css_class('bar-dock'); // the edge a theme draws around a floating bar
        } else {
            sheet.add_css_class(`dash-corner-${att.corner}`);
            // The compositor keeps popups 12 px off the screen edge, so a sheet
            // opened from the dock's lower end does not touch the bottom.
            if (atBottom) sheet.add_css_class(`dash-corner-${att.corner.replace('top', 'bottom')}`);
        }

        let availW = mon.w;
        let availH = mon.h;
        if (b) {
            // A bar that spans its edge tells the room exactly; a short one
            // (a centred dock) leaves the screen size as the best guess.
            if (vertical) {
                availW = mon.w - b.w - 3 * gap; // beside the bar, and at the far edge
                if (b.h >= DASH.height || surf instanceof Gtk.CenterBox) {
                    // GTK clips the anchor to the button. Leave the dock's
                    // bottom padding out so the sheet clears the top bar.
                    availH = Math.min(atBottom ? mine.y + mine.h : b.h, mon.h);
                }
            } else {
                availH = mon.h - b.h - 3 * gap;
            }
        }
        // ctx.settings width and height: px or a percentage of this room.
        const g = dashSize(ctx.settings, availW, availH);
        columns = g.columns;
        rows = g.rows;
        sheet.set_size_request(g.width, g.height);

        // The header row lines up with the launcher button, as in Unity.
        let headH = 56;
        if (mine && !atBottom) headH = dashHeaderHeight(mine.y + mine.h / 2, b.w);
        header.set_size_request(-1, headH);

        pop.set_position(Gtk.PositionType[att.position]);
        if (vertical) pop.set_valign(Gtk.Align[att.align]);
        else pop.set_halign(Gtk.Align[att.align]);
        if (b) {
            // GTK anchors the popover to a corner of this 1 px rectangle (north
            // east for RIGHT + START, and so on), so it sits inside the corner.
            const x0 = Math.round(b.x);
            const y0 = Math.round(b.y);
            const x1 = Math.round(b.x + b.w);
            const y1 = Math.round(b.y + b.h);
            const rect = {
                'top-right': { x: x1 - 1, y: y0 },
                'bottom-right': { x: x1 - 1, y: y1 - 1 },
                'top-left': { x: x0, y: y0 },
                'bottom-left': { x: x0, y: y1 - 1 },
            }[att.point];
            // A short dock at the top or bottom has the sheet over its middle.
            // GTK loses an anchor that lies left of the button when it places
            // the open popover again, so point at the button and shift from it.
            let along = 0;
            if (gap && !vertical && b.w < mon.w * 0.6) {
                pop.set_halign(Gtk.Align.CENTER);
                rect.x = Math.round(btn.get_width() / 2);
                along = Math.round((x0 + x1) / 2) - rect.x;
            }
            pop.set_pointing_to(new Gdk.Rectangle({ x: rect.x, y: rect.y, width: 1, height: 1 }));
            const out = att.position === 'RIGHT' || att.position === 'BOTTOM' ? gap : -gap;
            pop.set_offset(vertical ? out : along, vertical ? 0 : out);
        }
    };

    // ---- open and close -----------------------------------------------------------
    let closedAt = 0;
    const dropAccentSub = () => {
        if (stopAccent) {
            stopAccent();
            stopAccent = null;
        }
        openAppIcons = [];
    };
    ctx.connect(pop, 'closed', () => {
        closedAt = GLib.get_monotonic_time();
        btn.remove_css_class('dash-open');
        thumbs.end();
        dropAccentSub();
        // Drop the result widgets while closed; the next open builds fresh ones.
        clearContent();
        builtQuery = null;
        filterToggle.set_active(false);
        // The app list is read again on every open, so it need not stay in memory.
        apps = [];
        schedulePopoverGc();
    });
    ctx.connect(btn, 'clicked', () => {
        if (pop.get_visible()) {
            pop.popdown();
            return;
        }
        // A click on the button while the Dash is open first closes it through
        // autohide; that same click must not open it again.
        if (GLib.get_monotonic_time() - closedAt < 300 * 1000) return;
        place();
        rescanApps();
        thumbs.begin();
        filters.clear();
        expanded.clear();
        search.set_text('');
        activeLens = 'home';
        syncLenses();
        rebuildFilters();
        rebuild();
        btn.add_css_class('dash-open');
        pop.popup();
        if (!stopAccent) {
            stopAccent = onAccentChange(() => {
                const kept = [];
                for (const entry of openAppIcons) {
                    if (!entry.icon.is_ancestor(pop)) continue;
                    applyAppIcon(entry.icon, entry.info);
                    kept.push(entry);
                }
                openAppIcons = kept;
            });
        }
        search.grab_focus();
    });
    ctx.onCleanup(() => {
        dropAccentSub();
        // Popdown before unparenting: tearing a mapped popover out of the
        // widget tree is undefined behaviour in GTK4.
        pop.popdown();
        pop.unparent();
        thumbs.clear();
    });

    return {
        widget,
        contextMenu: () => [{ label: 'Open Dash', activate: () => btn.activate() }],
    };
}

export function disable() {}
