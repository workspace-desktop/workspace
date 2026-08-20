// Users — the current account (live), management planned (accountsservice +
// polkit, arrives with the S3 agent work).

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import { page, group, infoRow, dim, plannedRow, runCmd } from '../lib/widgets.js';

function build(_ctx) {
    const { widget, box } = page('Users');

    const user = GLib.get_user_name();
    const real = GLib.get_real_name();
    const display = real && real !== 'Unknown' ? real : user;

    const hero = new Gtk.Box({ spacing: 16, margin_top: 6, margin_bottom: 6 });
    const avatar = new Gtk.Label({ label: (display[0] || '?').toUpperCase() });
    avatar.add_css_class('user-avatar');
    avatar.set_size_request(64, 64);
    hero.append(avatar);
    const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, valign: Gtk.Align.CENTER });
    const name = new Gtk.Label({ label: display, xalign: 0 });
    name.add_css_class('title-2');
    v.append(name);
    const sub = new Gtk.Label({ label: user, xalign: 0 });
    sub.add_css_class('dim-label');
    v.append(sub);
    // Role from actual group membership, not an assumption.
    (async () => {
        const res = await runCmd(['id', '-Gn']);
        if (!res.ok) return;
        const groups = res.stdout.trim().split(/\s+/);
        const admin = groups.includes('wheel') || groups.includes('sudo') || groups.includes('admin');
        sub.set_label(`${user} · ${admin ? 'Administrator' : 'Standard user'}`);
    })();
    hero.append(v);
    box.append(hero);

    box.append(group('This Computer', [
        infoRow('Hostname', GLib.get_host_name()),
        infoRow('Home', GLib.get_home_dir()),
    ]));

    const pw = new Gtk.Button({ label: 'Change…' });
    const addUser = new Gtk.Button({ label: 'Add User…' });
    const auto = new Gtk.Switch({ active: false });
    box.append(group('Coming soon', [
        plannedRow('Password', 'Via accountsservice + the polkit agent (S3)', pw),
        plannedRow('Other users', 'Create and manage accounts', addUser),
        plannedRow('Automatic login', null, auto),
    ]));
    box.append(dim("User management needs privileged operations, which wait on the shell's polkit agent integration."));
    return widget;
}

export default {
    id: 'users',
    title: 'Users',
    icon: 'system-users-symbolic',
    group: 'System',
    keywords: ['user', 'account', 'password', 'login', 'avatar'],
    sections: [
        { title: "Password", keywords: ["change password"] },
        { title: "Automatic login", keywords: ["autologin"] },
        { title: "Hostname", keywords: ["computer name"] },
    ],
    build,
};
