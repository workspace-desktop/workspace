// Notifications — the shell has no notification daemon yet (M7); this page is
// the designed front for it, honestly disabled until the daemon lands.

import Gtk from 'gi://Gtk?version=4.0';

import { page, group, dim, plannedRow, placeholder } from '../lib/widgets.js';

function build(_ctx) {
    const { widget, box } = page('Notifications');

    box.append(placeholder('preferences-system-notifications-symbolic', 'Notifications are coming',
        'The shell notification daemon (banners, notification center, do-not-disturb) is milestone M7. These controls go live with it.'));

    const dnd = new Gtk.Switch({ active: false });
    const lock = new Gtk.Switch({ active: true });
    const sounds = new Gtk.Switch({ active: true });
    box.append(group('Planned controls', [
        plannedRow('Do Not Disturb', 'Silence banners; keep them in the center', dnd),
        plannedRow('Lock screen notifications', null, lock),
        plannedRow('Notification sounds', null, sounds),
    ]));
    box.append(dim('Per-app notification policies follow once apps register with the daemon.'));
    return widget;
}

export default {
    id: 'notifications',
    title: 'Notifications',
    icon: 'preferences-system-notifications-symbolic',
    group: 'Display & Shell',
    keywords: ['notification', 'banner', 'do not disturb', 'dnd', 'alerts'],
    sections: [
        { title: "Do Not Disturb", keywords: ["dnd", "silence", "focus"] },
        { title: "Notification sounds", keywords: ["alerts"] },
    ],
    build,
};
