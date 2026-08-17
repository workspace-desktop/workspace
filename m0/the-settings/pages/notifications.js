// Notifications — Do Not Disturb is LIVE (the-notifications daemon over
// org.theshell.Notifications1); per-app policies remain planned until apps
// register enough metadata to police.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, row, dim, plannedRow, placeholder } from '../lib/widgets.js';

const IFACE = `
<node>
  <interface name="org.theshell.Notifications1">
    <method name="History"><arg type="s" direction="out" name="json"/></method>
    <method name="ClearHistory"/>
    <method name="SetDnd"><arg type="b" direction="in" name="enabled"/></method>
    <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
    <signal name="Changed"/>
  </interface>
</node>`;

function build(_ctx) {
    const { widget, box } = page('Notifications');

    const holder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(holder);
    const note = dim('Connecting to the notification service…');
    holder.append(note);

    let proxy = null;
    let syncing = false;
    const dndSw = new Gtk.Switch({ valign: Gtk.Align.CENTER });
    dndSw.connect('notify::active', () => {
        if (!syncing && proxy) proxy.SetDndRemote(dndSw.get_active(), () => {});
    });
    const clearBtn = new Gtk.Button({ label: 'Clear' });
    clearBtn.connect('clicked', () => proxy?.ClearHistoryRemote(() => {}));
    const liveGroup = group(null, [
        row('Do Not Disturb', 'Banners are silenced; critical alerts break through; everything still lands in the history', dndSw),
        row('Notification history', 'Kept for this session (the bar’s bell shows it)', clearBtn),
    ]);

    const sync = () => {
        proxy?.GetDndRemote((result, err) => {
            if (err) return;
            syncing = true;
            dndSw.set_active(result[0] === true || result?.[0] === true);
            syncing = false;
        });
    };

    const showAbsent = () => {
        note.set_label('');
        holder.append(placeholder('preferences-system-notifications-symbolic',
            'Notification service not running',
            'The shell’s notification daemon serves toasts and history in a full session. Nested under another desktop, the host owns notifications.'));
    };

    try {
        const Proxy = Gio.DBusProxy.makeProxyWrapper(IFACE);
        Proxy(Gio.DBus.session, 'org.freedesktop.Notifications', '/org/freedesktop/Notifications',
            (p, err) => {
                if (err || !p.g_name_owner) {
                    showAbsent();
                    return;
                }
                // The fd.o name resolving is NOT enough: nested under a host
                // desktop, the host daemon owns it without our shell interface.
                // The first GetDnd doubles as the probe — controls appear only
                // once it answers.
                p.GetDndRemote((result, probeErr) => {
                    if (probeErr) {
                        showAbsent();
                        return;
                    }
                    proxy = p;
                    p.connectSignal('Changed', () => sync());
                    note.set_label('Served by the-notifications (freedesktop spec; toasts top-right, history in the bar’s bell).');
                    holder.append(liveGroup);
                    syncing = true;
                    dndSw.set_active(result?.[0] === true);
                    syncing = false;
                });
            });
    } catch (e) {
        note.set_label('Notification service unavailable.');
    }

    const sounds = new Gtk.Switch({ active: true });
    const lock = new Gtk.Switch({ active: true });
    box.append(group('Coming soon', [
        plannedRow('Notification sounds', 'Per the sound-name hint', sounds),
        plannedRow('Per-app policies', 'Allow/silence individual apps', lock),
    ]));
    return widget;
}

export default {
    id: 'notifications',
    title: 'Notifications',
    icon: 'preferences-system-notifications-symbolic',
    group: 'Display & Shell',
    keywords: ['notification', 'banner', 'do not disturb', 'dnd', 'alerts', 'toast'],
    sections: [
        { title: 'Do Not Disturb', keywords: ['dnd', 'silence', 'focus'] },
        { title: 'Notification history', keywords: ['clear', 'center'] },
    ],
    build,
};
