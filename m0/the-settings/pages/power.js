// Power — live battery readout via UPower's D-Bus DisplayDevice (system bus,
// read-only, no auth needed); power profiles and screen blanking are planned
// (blanking needs compositor DPMS support first).

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, infoRow, dim, placeholder, plannedRow } from '../lib/widgets.js';

const STATES = ['Unknown', 'Charging', 'Discharging', 'Empty', 'Fully charged', 'Pending charge', 'Pending discharge'];

function build(_ctx) {
    const { widget, box } = page('Power');

    const holder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(holder);
    const note = dim('Reading power status…');
    holder.append(note);

    Gio.DBusProxy.new_for_bus(
        Gio.BusType.SYSTEM, Gio.DBusProxyFlags.NONE, null,
        'org.freedesktop.UPower',
        '/org/freedesktop/UPower/devices/DisplayDevice',
        'org.freedesktop.UPower.Device', null,
        (_s, res) => {
            try {
                const proxy = Gio.DBusProxy.new_for_bus_finish(res);
                const get = (name) => {
                    const v = proxy.get_cached_property(name);
                    return v ? v.deep_unpack() : null;
                };
                const present = get('IsPresent');
                if (!present) {
                    note.set_label('');
                    holder.append(placeholder('battery-full-symbolic', 'No battery',
                        'This looks like a desktop. Battery status appears automatically on portable hardware.'));
                } else {
                    note.set_label('Live status from UPower.');
                    const bar = new Gtk.LevelBar({ min_value: 0, max_value: 100 });
                    bar.set_size_request(180, -1);
                    const batRow = infoRow('Battery', '…');
                    holder.append(group('Battery', [batRow]));
                    holder.append(bar);
                    const sync = () => {
                        const pct = get('Percentage');
                        const state = STATES[get('State') ?? 0] || 'Unknown';
                        bar.set_value(pct ?? 0);
                        batRow._value.set_label(`${Math.round(pct ?? 0)}% — ${state}`);
                    };
                    sync();
                    // Track charge/discharge live for the page's lifetime.
                    const sig = proxy.connect('g-properties-changed', sync);
                    widget.connect('destroy', () => proxy.disconnect(sig));
                }
            } catch (e) {
                note.set_label('');
                holder.append(placeholder('battery-full-symbolic', 'Power service unavailable',
                    'UPower is not reachable from this session.'));
            }
            const blank = Gtk.DropDown.new_from_strings(['5 minutes', '10 minutes', '15 minutes', 'Never']);
            const profile = Gtk.DropDown.new_from_strings(['Power Saver', 'Balanced', 'Performance']);
            profile.set_selected(1);
            holder.append(group('Coming soon', [
                plannedRow('Screen blank', 'Turn displays off when idle (needs compositor DPMS)', blank),
                plannedRow('Power mode', 'Via power-profiles-daemon', profile),
            ]));
        });

    return widget;
}

export default {
    id: 'power',
    title: 'Power',
    icon: 'battery-full-symbolic',
    group: 'Hardware',
    keywords: ['battery', 'suspend', 'power', 'energy', 'blank', 'profile'],
    sections: [
        { title: "Battery", keywords: ["charge", "percentage"] },
        { title: "Screen blank", keywords: ["idle", "dpms", "timeout"] },
        { title: "Power mode", keywords: ["performance", "power saver", "profile"] },
    ],
    build,
};
