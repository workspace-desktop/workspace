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
    { id: 'files', icon: 'folder-documents-symbolic', label: 'Files & Folders' },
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
    if (display && !display._theshellDashCssInstalled) {
        display._theshellDashCssInstalled = true;
        const css = new Gtk.CssProvider();
        css.load_from_string(
            '.dash-section-title { opacity: 0.7; font-size: 0.9em; margin-top: 6px; }' +
            '.dash-cell { border-radius: 10px; padding: 8px 4px; background: transparent; border: none; }' +
            '.dash-cell:hover { background: alpha(currentColor, 0.09); }' +
            '.dash-cell label { font-size: 0.82em; }' +
            '.dash-lens-bar { background: rgba(0,0,0,0.25); border-radius: 10px; padding: 2px; }' +
            '.dash-lens { border-radius: 8px; padding: 6px 14px; background: transparent; border: none; }' +
            '.dash-lens:hover { background: alpha(currentColor, 0.10); }' +
            '.dash-lens.active { background: alpha(currentColor, 0.18); }');
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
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
    pop.set_parent(btn);

    const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    v.set_size_request(700, 540);

    const search = new Gtk.SearchEntry({ placeholder_text: 'Search…' });
    v.append(search);

    const content = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8, vexpand: true });
    const scroll = new Gtk.ScrolledWindow({ vexpand: true });
    scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    scroll.set_child(content);
    v.append(scroll);

    // Bottom lens bar.
    const lensBar = new Gtk.Box({ spacing: 2, halign: Gtk.Align.CENTER });
    lensBar.add_css_class('dash-lens-bar');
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
    v.append(lensBar);

    const launchApp = (a) => {
        pop.popdown();
        try {
            a.info.launch([], null);
        } catch (e) {
            ctx.logError(e, `dash: launch failed for ${a.name}`);
        }
    };
    const openFile = (f) => {
        pop.popdown();
        try {
            Gio.AppInfo.launch_default_for_uri(f.uri, null);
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
    const sectionTitle = (t) => {
        const l = new Gtk.Label({ label: t, xalign: 0 });
        l.add_css_class('dash-section-title');
        return l;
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
            const recent = fileMatches(recentFiles()).slice(0, 6);
            if (recent.length) {
                content.append(sectionTitle('Recently used'));
                content.append(grid(recent.map(fileCell)));
            }
            const list = appMatches();
            content.append(sectionTitle('Installed'));
            content.append(grid(list.slice(0, 18).map(appCell)));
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

    pop.set_child(v);
    ctx.connect(btn, 'clicked', () => {
        if (pop.get_visible()) {
            pop.popdown();
            return;
        }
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
