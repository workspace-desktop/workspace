// Privacy controls and the implemented shell authorization boundaries.

import Gtk from 'gi://Gtk?version=4.0';

import { page, group, infoRow, dim, plannedRow } from '../lib/widgets.js';

function build(_ctx) {
    const { widget, box } = page('Privacy & security');

    box.append(group('Active protections', [
        infoRow('Screenshots', 'The shell asks for consent before an app receives a screenshot'),
        infoRow('System dialogs', 'The compositor verifies the shell prompt process before granting modal input'),
        infoRow('Shell control', 'Privileged shell calls check process identity. Sandboxed apps cannot move windows or change displays'),
    ]));

    const lockDelay = Gtk.DropDown.new_from_strings(['1 minute', '5 minutes', '15 minutes', 'Never']);
    lockDelay.set_selected(1);
    const cam = new Gtk.Switch({ active: true });
    const loc = new Gtk.Switch({ active: false });
    const history = new Gtk.Switch({ active: true });
    box.append(group('Coming soon', [
        plannedRow('Screen lock', 'Lock after inactivity', lockDelay),
        plannedRow('Camera access', 'Control camera access per app', cam),
        plannedRow('Location services', null, loc),
        plannedRow('File history', 'Track recently used files', history),
    ]));
    box.append(dim('Camera, location, and file-history controls are not implemented yet.'));
    return widget;
}

export default {
    id: 'privacy',
    title: 'Privacy & security',
    icon: 'system-lock-screen-symbolic',
    group: 'System',
    keywords: ['privacy', 'security', 'lock', 'camera', 'permissions', 'portal', 'screen'],
    sections: [
        { title: "Screen lock", keywords: ["lock screen", "idle"] },
        { title: "Camera access", keywords: ["webcam", "permission"] },
        { title: "Location services", keywords: ["gps"] },
        { title: "Screen capture policy", keywords: ["screenshot", "recording", "consent"] },
    ],
    build,
};
