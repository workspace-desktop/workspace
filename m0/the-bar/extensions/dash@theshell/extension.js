// Dash — the Unity 7 Dash as a bar extension: a large translucent panel off
// the launcher's top button with a search bar, sectioned results ("Recently
// used", "Installed"), and the LENS BAR along the bottom — home, recents,
// applications, files, videos, music, photos — exactly the toggleable
// categories Unity shipped.
//
// Sources are all local and safe: Gio.AppInfo for apps, Gtk.RecentManager for
// recently-used files, and shallow XDG dir listings (Videos/Music/Pictures)
// for the media lenses. Files open with their default application; everything
// launches inside the shell (the bar's env points at the Core).

const LENSES = [
    { id: 'home', icon: 'user-home-symbolic', label: 'Home' },
    { id: 'recent', icon: 'document-open-recent-symbolic', label: 'Recents' },
    { id: 'apps', icon: 'view-grid-symbolic', label: 'Applications' },
    { id: 'files', icon: 'folder-documents-symbolic', label: 'Files and folders' },
    { id: 'videos', icon: 'video-x-generic-symbolic', label: 'Videos' },
    { id: 'music', icon: 'audio-x-generic-symbolic', label: 'Music' },
    { id: 'photos', icon: 'image-x-generic-symbolic', label: 'Photos' },
];

const MEDIA_LENS = {
    videos: { dir: 'VIDEOS', mime: 'video/' },
    music: { dir: 'MUSIC', mime: 'audio/' },
    photos: { dir: 'PICTURES', mime: 'image/' },
};

export function enable(ctx) {
    const { Gtk, Gio, GLib, Gdk } = ctx;

    const display = Gdk.Display.get_default();
    if (display) {
        // ONE provider per display, but the TEXT reloads on every enable — a
        // hot-reloaded extension must be able to update its own styling
        // (EXTENSIONS.md#hot-reload), not serve the old sheet until restart.
        let provider = display._theshellDashCssProvider;
        if (!provider) {
            provider = new Gtk.CssProvider();
            display._theshellDashCssProvider = provider;
            Gtk.StyleContext.add_provider_for_display(display, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        provider.load_from_string(
            // Unity 7's Dash: a big aubergine-translucent sheet, light text.
            'popover.dash-panel > contents { background: rgba(34, 12, 30, 0.96); color: #e8e2ea; border-radius: 10px; border: 1px solid rgba(255,255,255,0.08); }' +
            '.dash-search { background: rgba(255,255,255,0.10); color: #f2edf5; border: 1px solid rgba(255,255,255,0.16); border-radius: 7px; min-height: 34px; }' +
            '.dash-search image, .dash-search text { color: #f2edf5; }' +
            '.dash-section-title { color: #ffffff; font-size: 1.0em; margin-top: 10px; opacity: 0.95; }' +
            '.dash-section-more { color: rgba(255,255,255,0.55); font-size: 0.85em; }' +
            '.dash-cell { border-radius: 8px; padding: 10px 4px; background: transparent; border: none; color: #e8e2ea; }' +
            '.dash-cell:hover { background: rgba(255,255,255,0.10); }' +
            '.dash-cell label { font-size: 0.82em; color: #e8e2ea; }' +
            '.dash-lens-bar { background: rgba(0,0,0,0.35); border-top: 1px solid rgba(255,255,255,0.10); border-radius: 0 0 9px 9px; padding: 4px 2px; }' +
            '.dash-lens { border-radius: 6px; padding: 6px 18px; background: transparent; border: none; color: rgba(255,255,255,0.75); }' +
            '.dash-lens:hover { background: rgba(255,255,255,0.10); }' +
            '.dash-lens.active { background: rgba(255,255,255,0.16); color: #ffffff; }');
    }

    const btn = new Gtk.Button({ halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
    const img = Gtk.Image.new_from_icon_name('start-here-symbolic');
    btn.set_child(img);
    const size = () => {
        const side = Math.max(20, (ctx.barSize > 0 ? ctx.barSize : 48) - 6);
        img.set_pixel_size(Math.max(16, side - 12));
        btn.set_size_request(side, side);
    };
    size();
    ctx.onBarChanged(() => size());
    btn.add_css_class('flat');
    btn.add_css_class('taskbar-item');
    btn.set_tooltip_text('Dash');
    btn.update_property([Gtk.AccessibleProperty.LABEL], ['Dash']);

    // ---- data ----------------------------------------------------------------------
    let apps = []; // { info, name, lower }
    const rescanApps = () => {
        apps = [];
        for (const info of Gio.AppInfo.get_all()) {
            try {
                if (!info.should_show()) continue;
                const name = info.get_display_name() || info.get_name() || '';
                if (!name) continue;
                apps.push({ info, name, lower: `${name} ${info.get_description() || ''}`.toLowerCase() });
            } catch (e) { /* skip broken .desktop */ }
        }
        apps.sort((a, b) => a.name.localeCompare(b.name));
    };

    // Recent files, newest first: { uri, name, mime, exists }
    const recentFiles = () => {
        // Per-item guards: one malformed recent entry must not empty every
        // lens. get_modified() returns a GLib.DateTime in GTK4 — compare unix
        // seconds, not wrapper objects (object subtraction is NaN). Private
        // entries are the registering app's business, not the shell-wide Dash.
        const ts = (it) => {
            try {
                const m = it.get_modified();
                return typeof m === 'number' ? m : (m?.to_unix?.() ?? 0);
            } catch (e) {
                return 0;
            }
        };
        try {
            return Gtk.RecentManager.get_default()
                .get_items()
                .filter((it) => {
                    try {
                        return it.exists() && !it.get_private_hint();
                    } catch (e) {
                        return false;
                    }
                })
                .sort((a, b) => ts(b) - ts(a))
                .map((it) => ({
                    uri: it.get_uri(),
                    name: it.get_display_name() || it.get_short_name(),
                    mime: it.get_mime_type() || '',
                }));
        } catch (e) {
            return [];
        }
    };

    // Shallow listing of an XDG special dir (Videos/Music/Pictures), newest first.
    const xdgFiles = (which, mimePrefix, limit) => {
        const out = [];
        try {
            const path = GLib.get_user_special_dir(GLib.UserDirectory[`DIRECTORY_${which}`]);
            if (!path) return out;
            const dir = Gio.File.new_for_path(path);
            const en = dir.enumerate_children(
                'standard::name,standard::display-name,standard::content-type,standard::is-hidden,time::modified',
                Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            try {
                let info;
                const rows = [];
                while ((info = en.next_file(null)) !== null) {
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
                rows.sort((a, b) => b.modified - a.modified);
                out.push(...rows.slice(0, limit));
            } finally {
                en.close(null);
            }
        } catch (e) { /* dir missing: empty lens */ }
        return out;
    };

    // ---- panel ---------------------------------------------------------------------
    const pop = new Gtk.Popover();
    pop.add_css_class('theshell-menu');
    pop.add_css_class('dash-panel');
    pop.set_parent(btn);

    const outer = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    const v = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 10,
        vexpand: true,
        margin_top: 14,
        margin_bottom: 10,
        margin_start: 16,
        margin_end: 16,
    });
    // Unity's Dash takes a big slice of the screen — size to the monitor
    // (re-measured on every open; falls back before first map).
    const sizeToMonitor = () => {
        let w = 780;
        let h = 560;
        try {
            const surface = btn.get_root()?.get_surface?.();
            const mon = surface
                ? btn.get_display()?.get_monitor_at_surface?.(surface)
                : null;
            const geo = mon?.get_geometry?.();
            if (geo?.width > 0) {
                w = Math.max(520, Math.min(940, Math.round(geo.width * 0.62)));
                h = Math.max(420, Math.min(700, Math.round(geo.height * 0.72)));
            }
        } catch (e) { /* not mapped yet */ }
        outer.set_size_request(w, h);
    };
    sizeToMonitor();

    const search = new Gtk.SearchEntry({ placeholder_text: 'Search apps and files' });
    search.add_css_class('dash-search');
    v.append(search);

    const content = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8, vexpand: true });
    const scroll = new Gtk.ScrolledWindow({ vexpand: true });
    scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    scroll.set_child(content);
    v.append(scroll);

    // Bottom lens bar.
    const lensBar = new Gtk.Box({ spacing: 2, halign: Gtk.Align.CENTER });
    let activeLens = 'home';
    const lensButtons = new Map();
    for (const lens of LENSES) {
        const lb = new Gtk.Button({ icon_name: lens.icon });
        lb.add_css_class('dash-lens');
        lb.set_tooltip_text(lens.label);
        lb.update_property([Gtk.AccessibleProperty.LABEL], [lens.label]);
        ctx.connect(lb, 'clicked', () => {
            activeLens = lens.id;
            syncLenses();
            rebuild();
        });
        lensButtons.set(lens.id, lb);
        lensBar.append(lb);
    }
    const syncLenses = () => {
        for (const [id, lb] of lensButtons) {
            if (id === activeLens) lb.add_css_class('active');
            else lb.remove_css_class('active');
        }
    };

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
            ctx.openUri(f.uri);
        } catch (e) {
            ctx.logError(e, `dash: open failed for ${f.name}`);
        }
    };

    const fileIconName = (mime) =>
        mime.startsWith('image/') ? 'image-x-generic-symbolic'
        : mime.startsWith('video/') ? 'video-x-generic-symbolic'
        : mime.startsWith('audio/') ? 'audio-x-generic-symbolic'
        : mime.includes('directory') ? 'folder-symbolic'
        : 'text-x-generic-symbolic';

    const cell = (label, iconSetter, onClick, tooltip) => {
        const c = new Gtk.Button();
        c.add_css_class('dash-cell');
        const cv = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
        const icon = new Gtk.Image({ pixel_size: 40 });
        iconSetter(icon);
        cv.append(icon);
        const lab = new Gtk.Label({
            label, wrap: true, max_width_chars: 11, justify: Gtk.Justification.CENTER,
        });
        lab.set_wrap_mode?.(2);
        lab.set_ellipsize?.(3);
        lab.set_lines?.(2);
        cv.append(lab);
        c.set_child(cv);
        if (tooltip) c.set_tooltip_text(tooltip);
        ctx.connect(c, 'clicked', onClick);
        return c;
    };
    const appCell = (a) =>
        cell(a.name, (icon) => {
            const gi = a.info.get_icon?.();
            if (gi) icon.set_from_gicon(gi);
            else icon.set_from_icon_name('application-x-executable');
        }, () => launchApp(a), a.info.get_description() || a.name);
    const fileCell = (f) =>
        cell(f.name, (icon) => icon.set_from_icon_name(fileIconName(f.mime)), () => openFile(f), f.uri);

    const grid = (cells) => {
        const fb = new Gtk.FlowBox({
            valign: Gtk.Align.START,
            max_children_per_line: 6,
            min_children_per_line: 6,
            selection_mode: Gtk.SelectionMode.NONE,
            homogeneous: true,
            column_spacing: 2,
            row_spacing: 2,
        });
        for (const c of cells) fb.append(c);
        return fb;
    };
    const sectionTitle = (t, more) => {
        const h = new Gtk.Box({ spacing: 10 });
        const l = new Gtk.Label({ label: t, xalign: 0 });
        l.add_css_class('dash-section-title');
        h.append(l);
        if (more > 0) {
            const m = new Gtk.Label({ label: `See ${more} more result${more === 1 ? '' : 's'}`, xalign: 0, valign: Gtk.Align.END });
            m.add_css_class('dash-section-more');
            h.append(m);
        }
        return h;
    };
    const emptyNote = (t) => {
        const l = new Gtk.Label({ label: t, margin_top: 20 });
        l.add_css_class('dim-label');
        return l;
    };

    const rebuild = () => {
        for (let c = content.get_first_child(); c; c = content.get_first_child()) content.remove(c);
        const q = search.get_text().trim().toLowerCase();
        const match = (name) => !q || name.toLowerCase().includes(q);

        const appMatches = () => (q ? apps.filter((a) => a.lower.includes(q)) : apps);
        const fileMatches = (list) => list.filter((f) => match(f.name));

        if (activeLens === 'home') {
            const allRecent = fileMatches(recentFiles());
            const recent = allRecent.slice(0, 6);
            if (recent.length) {
                content.append(sectionTitle('Recently used', allRecent.length - recent.length));
                content.append(grid(recent.map(fileCell)));
            }
            const list = appMatches();
            const shown = list.slice(0, 12);
            content.append(sectionTitle('Installed', list.length - shown.length));
            content.append(grid(shown.map(appCell)));
            if (!recent.length && !list.length) content.append(emptyNote('Nothing found'));
        } else if (activeLens === 'apps') {
            const list = appMatches();
            content.append(grid(list.slice(0, 90).map(appCell)));
            if (!list.length) content.append(emptyNote('No applications'));
        } else if (activeLens === 'recent' || activeLens === 'files') {
            const list = fileMatches(recentFiles()).slice(0, 60);
            content.append(grid(list.map(fileCell)));
            if (!list.length) content.append(emptyNote('No recent files'));
        } else if (MEDIA_LENS[activeLens]) {
            const { dir, mime } = MEDIA_LENS[activeLens];
            const seen = new Set();
            const list = [];
            for (const f of fileMatches(recentFiles()).filter((f) => f.mime.startsWith(mime))) {
                if (!seen.has(f.uri)) { seen.add(f.uri); list.push(f); }
            }
            for (const f of fileMatches(xdgFiles(dir, mime, 48))) {
                if (!seen.has(f.uri)) { seen.add(f.uri); list.push(f); }
            }
            content.append(grid(list.slice(0, 60).map(fileCell)));
            if (!list.length) content.append(emptyNote(`No ${activeLens}`));
        }
    };

    ctx.connect(search, 'search-changed', () => rebuild());
    ctx.connect(search, 'activate', () => {
        // Enter launches the first app hit (Unity muscle memory).
        const q = search.get_text().trim().toLowerCase();
        const hit = q ? apps.find((a) => a.lower.includes(q)) : null;
        if (hit) launchApp(hit);
    });

    outer.append(v);
    const lensCenter = new Gtk.Box({ halign: Gtk.Align.CENTER, hexpand: true });
    // Re-home the lens buttons into a centered row inside the full-width bar.
    lensCenter.append(lensBar);
    const lensStrip = new Gtk.Box({ hexpand: true });
    lensStrip.add_css_class('dash-lens-bar');
    lensStrip.append(lensCenter);
    outer.append(lensStrip);
    pop.set_child(outer);
    ctx.connect(btn, 'clicked', () => {
        if (pop.get_visible()) {
            pop.popdown();
            return;
        }
        sizeToMonitor();
        rescanApps();
        search.set_text('');
        activeLens = 'home';
        syncLenses();
        rebuild();
        pop.popup();
        search.grab_focus();
    });
    ctx.onCleanup(() => {
        // Popdown BEFORE unparenting: tearing a mapped popover out of the
        // widget tree mid-display is undefined-behavior territory in GTK4.
        pop.popdown();
        pop.unparent();
    });

    return {
        widget: btn,
        contextMenu: () => [{ label: 'Open Dash', activate: () => btn.activate() }],
    };
}

export function disable() {}
