// Default Apps — real: reads and sets the system default handler per content
// type through Gio.AppInfo (the same xdg mime machinery GNOME Settings uses).

import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';

import { page, group, row, dim } from '../lib/widgets.js';

// Category → the content types the picked app becomes default for. The first
// type is the one we read the current default from.
const CATEGORIES = [
    ['Web', ['x-scheme-handler/http', 'x-scheme-handler/https', 'text/html']],
    ['Mail', ['x-scheme-handler/mailto']],
    ['Files', ['inode/directory']],
    ['Text', ['text/plain']],
    ['Images', ['image/png', 'image/jpeg', 'image/webp']],
    ['Music', ['audio/mpeg', 'audio/flac', 'audio/ogg']],
    ['Video', ['video/mp4', 'video/x-matroska', 'video/webm']],
    ['PDF', ['application/pdf']],
];

function appRow(label, types, onError) {
    const primary = types[0];
    let apps = [];
    try {
        apps = Gio.AppInfo.get_all_for_type(primary) || [];
    } catch (e) {
        apps = [];
    }
    if (!apps.length) {
        const none = new Gtk.Label({ label: 'No app installed' });
        none.add_css_class('dim-label');
        return row(label, null, none);
    }
    let current = null;
    try {
        current = Gio.AppInfo.get_default_for_type(primary, false);
    } catch (e) { /* keep null */ }
    const curIdx = current ? apps.findIndex((a) => a.equal(current)) : -1;
    // No configured default: represent that honestly with a leading "(none)"
    // entry instead of pretending the first app is the default — and so
    // picking the first app is still a real change.
    const unset = curIdx < 0;
    const names = apps.map((a) => a.get_display_name());
    const options = unset ? ['(none set)', ...names] : names;
    const dd = Gtk.DropDown.new_from_strings(options);
    dd.set_selected(unset ? 0 : curIdx);
    let ready = false;
    dd.connect('notify::selected', () => {
        if (!ready) return;
        const idx = dd.get_selected() - (unset ? 1 : 0);
        const app = apps[idx];
        if (!app) return; // "(none set)" re-selected
        for (const t of types) {
            try {
                app.set_as_default_for_type(t);
            } catch (e) {
                onError(`Could not set ${app.get_display_name()} for ${t}: ${e.message}`);
                return;
            }
        }
    });
    ready = true;
    return row(label, null, dd);
}

function build(ctx) {
    const { widget, box } = page('Default Apps',
        'Which application opens each kind of content. Applied system-wide (XDG mime defaults).');

    const rows = CATEGORIES.map(([label, types]) => appRow(label, types, (msg) => ctx.oops(msg)));
    box.append(group(null, rows));
    box.append(dim('Startup applications have their own page (System → Startup Apps). Per-app permissions arrive with the portal permission store.'));
    return widget;
}

export default {
    id: 'apps',
    title: 'Default Apps',
    icon: 'application-x-executable-symbolic',
    group: 'System',
    keywords: ['default', 'browser', 'mime', 'handler', 'open with', 'mail', 'files'],
    sections: [
        { title: "Default web browser", keywords: ["http", "firefox", "chrome"] },
        { title: "Default mail app", keywords: ["mailto", "email"] },
        { title: "Default file manager", keywords: ["files", "directory"] },
        { title: "Default app for images", keywords: ["viewer", "photos"] },
        { title: "Default app for music", keywords: ["audio player"] },
        { title: "Default app for video", keywords: ["media player"] },
        { title: "Default PDF app", keywords: ["documents"] },
    ],
    build,
};
