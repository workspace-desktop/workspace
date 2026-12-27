// Power reads the battery status from UPower and switches profiles through
// power-profiles-daemon. The compositor reads the idle delay from config.json.

import { delayControl, idleOptions, idleReadable, locksItself, saveIdle, UNREADABLE, watchIdle } from '../lib/idle.js';
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import {
    page, group, row, infoRow, dim, placeholder, switchRow, shellConfig, patchShell, comboRow, setRowVisible,
} from '../lib/widgets.js';
import {
    DAEMON_MISSING, availablePowerProfiles, readPowerProfileProperty, setPowerProfile, watchPowerProfiles,
} from '../lib/power-profiles.js';

const STATES = ['Unknown', 'Charging', 'Discharging', 'Empty', 'Fully charged', 'Pending charge', 'Pending discharge'];
const DBUS = { Gio, GLib };

const PROFILE_LABELS = {
    'power-saver': 'Power saver',
    balanced: 'Balanced',
    performance: 'Performance',
};
const PROFILE_SUBTITLES = {
    'power-saver': 'Save battery with lower performance',
    balanced: 'Balance battery life and performance',
    performance: 'Maximum performance, with more heat and fan noise',
};

// The profile group: one radio per profile the daemon actually offers, kept in
// sync with the daemon (the battery-saver applet or a lid event can change it
// behind our back).
// Shown when there is no usable profile list — a missing daemon, or one that
// reports an empty `Profiles`. Either way the page must still have the Power
// Mode section its search metadata advertises.
function unavailableProfiles(holder, why) {
    holder.append(group('Power mode', [row('Power mode', why, dim('Unavailable'))]));
}

// Returns a sync callback when the daemon offered profiles to show, or null.
function powerProfiles(client, holder, cancellable, onTeardown, onError) {
    const read = (name) => readPowerProfileProperty(client, name);
    const available = availablePowerProfiles(client);
    if (!available.length) return null;

    const buttons = new Map();
    let syncing = false;
    let switching = false;
    let first = null;
    const rows = available.map((id) => {
        const radio = new Gtk.CheckButton();
        if (first) radio.set_group(first); else first = radio;
        buttons.set(id, radio);
        radio.connect('toggled', () => {
            if (syncing || switching || !radio.get_active()) return;
            switching = true;
            for (const button of buttons.values()) button.set_sensitive(false);
            setPowerProfile(DBUS, client, id, cancellable, (error) => {
                switching = false;
                for (const button of buttons.values()) button.set_sensitive(true);
                if (error) {
                    sync();
                    onError(error);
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
        degraded.set_label(why ? `Performance is currently limited by hardware: ${why}.` : '');
        degraded.set_visible(!!why);
    };
    sync();
    onTeardown(() => client.close());

    holder.append(group('Power mode', rows));
    holder.append(degraded);
    return sync;
}

// Low memory mode: the launcher and the app grid exit sooner after use
// (workspace-theme/idle-exit.js). Keep the app grid loaded: the grid never exits
// (`shell.keepGridLoaded`). Both follow config.json, so no restart is needed.
function memoryGroup(ctx) {
    const flagRow = (key, title, subtitle, what) => {
        const current = () => shellConfig()[key] === true;
        let reverting = false;
        return switchRow(title, subtitle, current(), (on, sw) => {
            if (reverting || patchShell({ [key]: on })) return;
            // Show what the session runs on, without writing again.
            reverting = true;
            sw.set_active(current());
            reverting = false;
            ctx.oops(`Could not save ${what}. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.`);
        });
    };
    return group('Memory', [
        flagRow('lowMemory', 'Low memory mode',
            'The launcher and the app grid exit a minute after you close them, and the app grid does not start before you open it. Opening them again takes slightly longer.',
            'low memory mode'),
        flagRow('keepGridLoaded', 'Keep the app grid loaded',
            'The app grid opens at once every time, at the cost of about 90 MB of memory while it is closed. Off, it exits 5 minutes after you close it and starts again when the overview or the dock button suggests you will open it.',
            'the app grid setting'),
    ]);
}

export function displayGroup(ctx) {
    const opts = idleOptions();
    const hint = 'Visible apps can pause screen blanking and automatic locking.';
    let reverting = false;
    const video = switchRow('Keep the screen on while a video plays', hint,
        opts.keepScreenOn !== false, (on, sw) => {
            if (reverting || saveIdle(ctx, { keepScreenOn: on })) return;
            reverting = true;
            sw.set_active(!on);
            reverting = false;
        });
    const delay = row('Sleep after', 'Time since the screen locked or turned off, whichever came first.');
    let delayMenu = null;
    const action = comboRow('When the screen locks or goes blank', 'Checking whether this computer can sleep…',
        ['Keep programs running', 'Go to sleep'], opts.sleep === true ? 1 : 0, (index, menu) => {
            if (reverting) return;
            if (!saveIdle(ctx, { sleep: index === 1 })) {
                reverting = true;
                menu.set_selected(1 - index);
                reverting = false;
            }
            sync();
        });
    const blankMenu = delayControl(ctx, 'blankMinutes', opts);
    const blank = row('Screen blank', 'Dim the screen ten seconds before turning it off after inactivity',
        blankMenu);
    const blankHint = blank._subtitle.label;
    const card = group('Display', [blank, video, action, delay]);
    action._dropdown.set_sensitive(false);
    setRowVisible(delay, false);
    let supported = false;
    let blocker = '';
    function syncBlank() {
        blank._subtitle.set_label(!idleReadable() ? UNREADABLE
            : idleOptions().blankMinutes !== 0 ? blankHint
            : locksItself() ? 'The screen stays on. It still locks after inactivity, as set in Privacy & security.'
            : 'The screen stays on and does not lock by itself.');
    }
    function sync() {
        syncBlank();
        const sleep = action._dropdown.get_selected() === 1;
        const showDelay = sleep && supported;
        if (showDelay && !delayMenu) {
            delayMenu = delayControl(ctx, 'sleepMinutes');
            delayMenu.valign = Gtk.Align.CENTER;
            delay.append(delayMenu);
        }
        setRowVisible(delay, showDelay);
        action._dropdown.set_sensitive(supported);
        action._subtitle.set_label(!supported ? 'Automatic sleep is unavailable on this computer.'
            : !sleep ? 'Programs can keep working while you are away.'
            : blocker || 'Workspace locks the screen before sleep. Programs resume when you wake the computer.');
    }
    blankMenu.connect('notify::selected', syncBlank);
    syncBlank();
    watchIdle(ctx, card, (app, canSleep, waiting) => {
        video._subtitle.set_label(app ? `${app} is keeping the screen on.` : hint);
        supported = !!canSleep;
        blocker = waiting;
        sync();
    });
    return card;
}

function build(ctx) {
    const { widget, box } = page('Power');

    const holder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(holder);
    const note = dim('Reading power status…');
    holder.append(note);
    box.append(displayGroup(ctx));
    box.append(memoryGroup(ctx));

    // Both proxies resolve asynchronously and can land after the page is gone;
    // building UI into a destroyed page (and leaving a property-changed handler
    // behind on a system-bus proxy) is a leak with visible side effects.
    let destroyed = false;
    const cancellable = new Gio.Cancellable();
    ctx.onTeardown(() => {
        destroyed = true;
        cancellable.cancel();
    });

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

            let syncProfiles = null;
            watchPowerProfiles(DBUS, cancellable, {
                onChanged: (keys) => {
                    if (!syncProfiles || destroyed) return;
                    if (keys && !keys.has('ActiveProfile') && !keys.has('PerformanceDegraded')) return;
                    syncProfiles();
                },
                onOwnerChanged: () => {
                    if (!syncProfiles || destroyed) return;
                    syncProfiles();
                },
            }, (ppd) => {
                if (destroyed) {
                    ppd?.close();
                    return;
                }
                syncProfiles = ppd
                    ? powerProfiles(ppd, holder, cancellable, ctx.onTeardown,
                        (msg) => ctx.oops(msg, 'Could not switch power profile'))
                    : null;
                if (!syncProfiles) {
                    ppd?.close();
                    unavailableProfiles(holder, ppd
                        ? 'No power profiles are available on this hardware'
                        : DAEMON_MISSING);
                }
            });
        });

    return widget;
}

export default {
    id: 'power',
    title: 'Power',
    icon: 'battery-full-symbolic',
    group: 'Hardware',
    keywords: ['battery', 'suspend', 'power', 'energy', 'blank', 'profile', 'performance', 'memory', 'ram'],
    sections: [
        { title: "Battery", keywords: ["charge", "percentage"] },
        { title: "Power mode", keywords: ["performance", "power saver", "profile", "balanced"] },
        { title: "Screen blank", keywords: ["idle", "dpms", "timeout"] },
        { title: 'Keep the screen on while a video plays', keywords: ['video', 'movie', 'lock', 'idle'] },
        { title: 'When the screen locks or goes blank', keywords: ['sleep', 'suspend', 'keep programs running'] },
        { title: "Memory", keywords: ["low memory", "ram", "launcher", "app grid"] },
    ],
    build,
};
