// Privacy & Security — the shell's real security model, explained (this part
// is live TODAY and stricter than most desktops), plus the planned toggles.

import Gtk from 'gi://Gtk?version=4.0';

import { page, group, infoRow, dim, plannedRow } from '../lib/widgets.js';

function build(_ctx) {
    const { widget, box } = page('Privacy & Security');

    box.append(group('How this shell protects you (active now)', [
        infoRow('Screen capture', 'Apps cannot read the screen. Captures go through a private channel that only shell UI holds, and you confirm each one'),
        infoRow('System dialogs', 'Un-spoofable: password prompts are compositor-verified modals no app can imitate'),
        infoRow('Shell control', 'The shell verifies privileged bus calls by process identity. Sandboxed apps cannot move windows or change displays'),
    ]));

    const lockDelay = Gtk.DropDown.new_from_strings(['1 minute', '5 minutes', '15 minutes', 'Never']);
    lockDelay.set_selected(1);
    const cam = new Gtk.Switch({ active: true });
    const loc = new Gtk.Switch({ active: false });
    const history = new Gtk.Switch({ active: true });
    box.append(group('Coming soon', [
        plannedRow('Screen lock', 'Lock after inactivity (M8: lock screen)', lockDelay),
        plannedRow('Camera access', 'Per-app via the portal', cam),
        plannedRow('Location services', null, loc),
        plannedRow('File history', 'Recently-used tracking', history),
    ]));
    box.append(dim('The portal consent flow (screen sharing, screenshots) is live; per-app permission toggles land as portals grow.'));
    return widget;
}

export default {
    id: 'privacy',
    title: 'Privacy & Security',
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
