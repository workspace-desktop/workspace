// What the bar's tray of parts shows for each extension: a short name and a
// small picture. A part that is not on the bar has no widget to show, so the
// pictures are drawn here from icons and a few boxes (`.part-*` in tray.js).

import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { desktopAppIcon } from '../workspace-theme/accent-icons.js';
import { pinsPath, readPins } from './pins.js';

export const SPACER = 'spacer';
const APPS = 5;
const APP_SIZE = 27;
// What a dock without any pins starts with, as far as it is installed.
const FIRST_PINS = ['firefox', 'firefox_firefox', 'org.mozilla.firefox', 'org.gnome.Nautilus', 'org.gnome.Console',
    'org.gnome.Calculator', 'org.gnome.TextEditor'];

const icon = (name, size = 30) => new Gtk.Image({ icon_name: name, pixel_size: size });
const dot = (cls) => {
    const b = new Gtk.Box({ valign: Gtk.Align.CENTER });
    b.add_css_class(cls);
    return b;
};
const row = (spacing, kids) => {
    const box = new Gtk.Box({ spacing });
    for (const k of kids) box.append(k);
    return box;
};
const text = (label, cls) => {
    const l = new Gtk.Label({ label });
    l.add_css_class(cls);
    return l;
};

const appEntry = (id) => {
    try {
        const info = Gio.DesktopAppInfo.new(id.endsWith('.desktop') ? id : `${id}.desktop`);
        const gicon = desktopAppIcon(info);
        return info && gicon ? { info, gicon } : null;
    } catch (e) {
        return null; // not installed
    }
};

function pinnedEntries() {
    const pins = readPins(pinsPath()).filter((p) => p.kind === 'app').map((p) => p.app);
    return (pins.length ? pins : FIRST_PINS).map(appEntry).filter(Boolean).slice(0, APPS);
}

/**
 * The settings a part starts with when it was never on this bar, or null. A
 * dock without pins would come up empty, so it gets the apps its tile shows.
 */
export const firstSettings = (id) => (id === 'pinned-dock@workspace' ? { defaults: FIRST_PINS } : null);

// Three icons above two, or two above two, and each of them flies on its own.
function apps() {
    const entries = pinnedEntries().map(({ info, gicon }) => ({
        info,
        image: new Gtk.Image({ gicon, pixel_size: APP_SIZE }),
    }));
    if (!entries.length) return { widget: icon('application-x-executable-symbolic') };
    const icons = entries.map((e) => e.image);
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 3 });
    const top = icons.length === 4 ? 2 : 3;
    for (const part of [icons.slice(0, top), icons.slice(top)]) {
        if (!part.length) continue;
        const line = row(4, part);
        line.set_halign(Gtk.Align.CENTER);
        box.append(line);
    }
    return {
        widget: box,
        pieces: icons,
        refreshAccent: () => {
            for (const { info, image } of entries) {
                const gicon = desktopAppIcon(info);
                if (gicon) image.set_from_gicon(gicon);
            }
        },
    };
}

const levels = () => {
    const box = new Gtk.Box({ spacing: 3 });
    for (const h of [13, 19, 16, 27, 22, 34, 25, 30]) {
        const b = dot('part-level');
        b.set_valign(Gtk.Align.END);
        b.set_size_request(6, h);
        box.append(b);
    }
    return box;
};

const time = () => text(GLib.DateTime.new_now_local().format('%H:%M'), 'part-clock');

// In the order of the tray: what most bars have comes first.
const PARTS = new Map(Object.entries({
    'app-menu@workspace': ['Start menu', () => icon('workspace-logo-symbolic', 38)],
    'workspace-switcher@workspace': ['Workspaces', () => row(7, ['part-dash', 'part-dot', 'part-dot', 'part-dot'].map(dot))],
    'pinned-dock@workspace': ['Pinned apps', apps],
    'media@workspace': ['Media', () => {
        const cover = new Gtk.CenterBox({ center_widget: icon('audio-x-generic-symbolic', 22) });
        cover.add_css_class('part-cover');
        return cover;
    }],
    'system-monitor@workspace': ['System monitor', levels],
    'notifications@workspace': ['Notifications', () => icon('preferences-system-notifications-symbolic')],
    'system-control@workspace': ['Quick settings', () => row(8,
        ['network-wired-symbolic', 'audio-volume-high-symbolic', 'system-shutdown-symbolic'].map((n) => icon(n, 20)))],
    'clock@workspace': ['Clock', time],
    'taskbar@workspace': ['Open apps', () => icon('view-paged-symbolic')],
    'window-title@workspace': ['Window title', () => text('Title', 'part-title')],
    'app-grid@workspace': ['App grid', () => icon('view-app-grid-symbolic')],
    'overview@workspace': ['Overview', () => icon('view-restore-symbolic')],
    'tray@workspace': ['System tray', () => row(8,
        ['mail-unread-symbolic', 'weather-few-clouds-symbolic', 'pan-down-symbolic'].map((n) => icon(n, 18)))],
    'dash@workspace': ['Dash', () => icon('user-trash-symbolic')],
    [SPACER]: ['Space', () => icon('object-flip-horizontal-symbolic')],
    'agent-workspaces@workspace': ['AI workspaces', () => icon('computer-symbolic')],
    'settings-gear@workspace': ['Windowing mode', () => icon('preferences-system-symbolic')],
    'force-close@workspace': ['Force close', () => icon('workspace-force-close-symbolic')],
    'script-widget@workspace': ['Script', () => icon('utilities-terminal-symbolic')],
    'github-runners@workspace': ['GitHub runners', () => icon('network-server-symbolic')],
}));

/**
 * The tray's tiles for the extensions the bar knows (host.listExtensions()):
 * `{ id, label, used, held }`. `held` is an extension the bar turned off after
 * faults. Extensions from elsewhere come last, by name.
 */
export function partList(extensions) {
    const order = [...PARTS.keys()];
    const rank = (id) => (PARTS.has(id) ? order.indexOf(id) : order.length);
    const list = extensions.map((e) => ({
        id: e.uuid,
        label: PARTS.get(e.uuid)?.[0] ?? e.name,
        used: !!e.enabled,
        held: !!e.quarantined,
    }));
    list.push({ id: SPACER, label: PARTS.get(SPACER)[0], used: false, held: false });
    return list.sort((a, b) => rank(a.id) - rank(b.id) || a.label.localeCompare(b.label));
}

/** The picture of a part: `{ widget, pieces, refreshAccent }`. The pieces fly one by one. */
export function partPicture(id) {
    const made = PARTS.get(id)?.[1]() ?? icon('application-x-addon-symbolic');
    const { widget, pieces, refreshAccent } = made instanceof Gtk.Widget ? { widget: made } : made;
    widget.set_halign(Gtk.Align.CENTER);
    widget.set_valign(Gtk.Align.CENTER);
    return { widget, pieces: pieces ?? [widget], refreshAccent: refreshAccent ?? null };
}
