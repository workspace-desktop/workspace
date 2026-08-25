// Power — live battery readout via UPower's D-Bus DisplayDevice (system bus,
// read-only, no auth needed) plus live power-profile switching through
// power-profiles-daemon. Screen blanking still needs compositor DPMS.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, row, infoRow, dim, placeholder, plannedRow } from '../lib/widgets.js';

const STATES = ['Unknown', 'Charging', 'Discharging', 'Empty', 'Fully charged', 'Pending charge', 'Pending discharge'];

// power-profiles-daemon renamed itself into the UPower namespace in 0.20 but
// still answers on the old name. Try the new one, fall back to the old, so the
// page works on both current and older distros.
const PPD_BUSES = [
    ['org.freedesktop.UPower.PowerProfiles', '/org/freedesktop/UPower/PowerProfiles'],
    ['net.hadess.PowerProfiles', '/net/hadess/PowerProfiles'],
];

const PROFILE_LABELS = {
    'power-saver': 'Power Saver',
    balanced: 'Balanced',
    performance: 'Performance',
};
const PROFILE_SUBTITLES = {
    'power-saver': 'Longest battery life, lowest clocks',
    balanced: 'The default: performance that scales with demand',
    performance: 'Highest clocks; more heat and fan noise',
};

// Build a proxy for whichever ppd name is on the bus; calls `done(proxy, name)`
// with a null proxy when the daemon isn't installed at all.
function connectPpd(done) {
    const attempt = (i) => {
        if (i >= PPD_BUSES.length) {
            done(null, null);
            return;
        }
        const [name, path] = PPD_BUSES[i];
        Gio.DBusProxy.new_for_bus(
            Gio.BusType.SYSTEM,
            // Auto-start deliberately ALLOWED: power-profiles-daemon is usually
            // D-Bus-activated, so refusing to start it would report "not
            // installed" on a machine where it is merely idle. A name that
            // isn't there at all fails fast with ServiceUnknown and we fall
            // through to the next candidate.
            Gio.DBusProxyFlags.NONE, null,
            name, path, name, null,
            (_s, res) => {
                let proxy = null;
                try { proxy = Gio.DBusProxy.new_for_bus_finish(res); } catch (e) { proxy = null; }
                // A proxy for an absent name still constructs; the giveaway is
                // that it cached no properties.
                const profiles = proxy?.get_cached_property('Profiles');
                if (proxy && profiles) done(proxy, name);
                else attempt(i + 1);
            });
    };
    attempt(0);
}

// The profile group: one radio per profile the daemon actually offers, kept in
// sync with the daemon (the battery-saver applet or a lid event can change it
// behind our back).
// Shown when there is no usable profile list — a missing daemon, or one that
// reports an empty `Profiles`. Either way the page must still have the Power
// Mode section its search metadata advertises.
function unavailableProfiles(holder, why) {
    holder.append(group('Power Mode', [row('Power mode', why, dim('Unavailable'))]));
}

// Returns false when the daemon offered nothing to show.
function powerProfiles(proxy, busName, holder, onTeardown, onError) {
    const read = (name) => {
        const v = proxy.get_cached_property(name);
        return v ? v.deep_unpack() : null;
    };
    const available = (read('Profiles') || [])
        .map((p) => (p.Profile ? p.Profile.deep_unpack() : null))
        .filter(Boolean);
    if (!available.length) return false;

    const buttons = new Map();
    let syncing = false;
    let first = null;
    const rows = available.map((id) => {
        const radio = new Gtk.CheckButton();
        if (first) radio.set_group(first); else first = radio;
        buttons.set(id, radio);
        radio.connect('toggled', () => {
            if (syncing || !radio.get_active()) return;
            // ActiveProfile is a plain writable property; ppd's polkit rule
            // grants it to the active local session without a prompt.
            Gio.DBus.system.call(
                busName, proxy.get_object_path(), 'org.freedesktop.DBus.Properties', 'Set',
                new GLib.Variant('(ssv)', [busName, 'ActiveProfile', new GLib.Variant('s', id)]),
                null, Gio.DBusCallFlags.NONE, 5000, null,
                (bus, res) => {
                    try {
                        bus.call_finish(res);
                    } catch (e) {
                        onError(`Could not switch to ${PROFILE_LABELS[id] || id}: ${e.message}`);
                        // A refused Set need not emit g-properties-changed, so
                        // nothing else would put the radio back — and it would
                        // sit there claiming a profile the daemon never entered.
                        sync();
                    }
                });
        });
        return row(PROFILE_LABELS[id] || id, PROFILE_SUBTITLES[id] || null, radio);
    });

    const degraded = dim('');
    const sync = () => {
        syncing = true;
        const active = read('ActiveProfile');
        for (const [id, btn] of buttons) btn.set_active(id === active);
        syncing = false;
        // ppd reports thermal/lap-detect throttling here; showing it explains
        // why "Performance" isn't performing.
        const why = read('PerformanceDegraded');
        degraded.set_label(why ? `Performance is currently limited by the hardware (${why}).` : '');
        degraded.set_visible(!!why);
    };
    sync();
    const sig = proxy.connect('g-properties-changed', sync);
    onTeardown(() => proxy.disconnect(sig));

    holder.append(group('Power Mode', rows));
    holder.append(degraded);
    return true;
}

function build(ctx) {
    const { widget, box } = page('Power');

    const holder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(holder);
    const note = dim('Reading power status…');
    holder.append(note);

    // Both proxies resolve asynchronously and can land after the page is gone;
    // building UI into a destroyed page (and leaving a property-changed handler
    // behind on a system-bus proxy) is a leak with visible side effects.
    let destroyed = false;
    ctx.onTeardown(() => { destroyed = true; });

    Gio.DBusProxy.new_for_bus(
        Gio.BusType.SYSTEM, Gio.DBusProxyFlags.NONE, null,
        'org.freedesktop.UPower',
        '/org/freedesktop/UPower/devices/DisplayDevice',
        'org.freedesktop.UPower.Device', null,
        (_s, res) => {
            if (destroyed) return;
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
                        batRow._value.set_label(`${Math.round(pct ?? 0)}% · ${state}`);
                    };
                    sync();
                    // Track charge/discharge live for the page's lifetime.
                    const sig = proxy.connect('g-properties-changed', sync);
                    ctx.onTeardown(() => proxy.disconnect(sig));
                }
            } catch (e) {
                note.set_label('');
                holder.append(placeholder('battery-full-symbolic', 'Power service unavailable',
                    'UPower is not reachable from this session.'));
            }

            connectPpd((ppd, busName) => {
                if (destroyed) return;
                const shown = ppd
                    && powerProfiles(ppd, busName, holder, ctx.onTeardown, (msg) => ctx.oops(msg));
                if (!shown) {
                    unavailableProfiles(holder, ppd
                        ? 'power-profiles-daemon offers no profiles on this hardware'
                        : 'power-profiles-daemon is not running on this system');
                }
                const blank = Gtk.DropDown.new_from_strings(['5 minutes', '10 minutes', '15 minutes', 'Never']);
                holder.append(group('Coming soon', [
                    plannedRow('Screen blank', 'Turn displays off when idle (needs compositor DPMS)', blank),
                ]));
            });
        });

    return widget;
}

export default {
    id: 'power',
    title: 'Power',
    icon: 'battery-full-symbolic',
    group: 'Hardware',
    keywords: ['battery', 'suspend', 'power', 'energy', 'blank', 'profile', 'performance'],
    sections: [
        { title: "Battery", keywords: ["charge", "percentage"] },
        { title: "Power Mode", keywords: ["performance", "power saver", "profile", "balanced"] },
        { title: "Screen blank", keywords: ["idle", "dpms", "timeout"] },
    ],
    build,
};
