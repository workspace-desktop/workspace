// Privacy controls, the implemented shell authorization boundaries, and where
// screenshots go (config.json `screenshots`, read by workspace-shot at each capture).

import { AskDialog, confirmDialog } from '../lib/dialog.js';
import { delayControl, idleReadable, locksItself, saveIdle, UNREADABLE } from '../lib/idle.js';
import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { page, group, row, dim, addRow, clearCard, disconnectAll, activeConfig, answerOnce, mutateConfig } from '../lib/widgets.js';
import { captureIndicators } from '../../workspace-theme/privacy.js';
import { call, getBus } from '../lib/dbus.js';
import { PermissionStore, PERMISSION_STORE, PERMISSION_PATH } from '../lib/permission-store.js';
import { lockedSwitches, nextScreenshots } from '../lib/screenshots.js';
import { trashCleanupAvailable, trashCleanupEnabled } from '../lib/trash-cleanup.js';
import { defaultFolder, displayPath, folderProblem, problemText, shotOptions } from '../../workspace-shot/save.js';

function switchRow(title, subtitle, active, onToggle, on) {
    const sw = new Gtk.Switch({ active });
    on(sw, 'notify::active', answerOnce(sw, onToggle));
    const item = row(title, subtitle, sw);
    item._switch = sw;
    return item;
}

function buttonRow(title, subtitle, buttonLabel, onClick, on) {
    const btn = new Gtk.Button({ label: buttonLabel });
    on(btn, 'clicked', onClick);
    return row(title, subtitle, btn);
}

function activeBadge() {
    const badge = new Gtk.Box({ spacing: 4, valign: Gtk.Align.CENTER });
    badge.add_css_class('settings-badge-on');
    const icon = Gtk.Image.new_from_icon_name('object-select-symbolic');
    icon.set_pixel_size(12);
    badge.append(icon);
    badge.append(new Gtk.Label({ label: 'On' }));
    return badge;
}

// The Screenshots group: copy to the clipboard, save to a folder, and which
// folder. The switch that is the only one on is greyed out, so both cannot be off.
function screenshotsGroup(ctx, initialConfig, on, cancellable) {
    const current = (cfg = activeConfig()) => shotOptions(cfg === 'corrupt' ? {} : cfg);
    const write = (change) => mutateConfig((cfg) => {
        const next = nextScreenshots(cfg.screenshots, change, defaultFolder());
        if (next === null) return false;
        if (next === undefined) delete cfg.screenshots;
        else cfg.screenshots = next;
        return true;
    });
    const failed = () => ctx.oops('Could not save the screenshot setting. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');

    let syncing = false;
    const clipRow = switchRow('Copy to clipboard', 'Paste a screenshot right after taking it', true, (enabled) => {
        if (syncing) return;
        if (!write({ copyToClipboard: enabled })) failed();
        sync();
    }, on);
    const saveRow = switchRow('Save to folder', 'Keep every screenshot as a PNG file', true, (enabled) => {
        if (syncing) return;
        if (!write({ saveToFolder: enabled })) failed();
        sync();
    }, on);

    const reset = new Gtk.Button({ icon_name: 'edit-undo-symbolic', tooltip_text: 'Use the default folder' });
    reset.add_css_class('flat');
    on(reset, 'clicked', () => {
        if (!write({ folder: null })) failed();
        sync();
    });
    const choose = new Gtk.Button({ label: 'Choose…' });
    on(choose, 'clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose screenshots folder' });
        dialog.select_folder(ctx.getWindow(), cancellable, (d, res) => {
            let path = null;
            try {
                path = d.select_folder_finish(res)?.get_path() ?? null;
            } catch (e) { /* dismissed */ }
            if (!path || cancellable.is_cancelled()) return;
            const problem = folderProblem(path);
            if (problem) {
                ctx.oops(`${displayPath(path)} ${problemText(problem)}. Pick a folder you own.`);
                return;
            }
            if (!write({ folder: path })) failed();
            sync();
        });
    });
    const buttons = new Gtk.Box({ spacing: 6 });
    buttons.append(reset);
    buttons.append(choose);
    const folderRow = row('Screenshots folder', displayPath(defaultFolder()), buttons);

    const sync = (cfg) => {
        const o = current(cfg);
        const locks = lockedSwitches(o);
        syncing = true;
        clipRow._switch.set_active(o.clipboard);
        saveRow._switch.set_active(o.save);
        syncing = false;
        clipRow._switch.set_sensitive(!locks.clipboard);
        saveRow._switch.set_sensitive(!locks.save);
        folderRow.set_sensitive(o.save);
        const def = defaultFolder();
        const custom = o.folder && o.folder !== def;
        reset.set_visible(!!custom);
        const problem = custom ? folderProblem(o.folder) : null;
        folderRow._subtitle.set_label(problem
            ? `${displayPath(o.folder)} ${problemText(problem)}. Screenshots go to ${displayPath(def)} until it is fixed.`
            : displayPath(custom ? o.folder : def));
    };
    sync(initialConfig);

    return group('Screenshots', [clipRow, saveRow, folderRow],
        'The screenshot tool (Print Screen) does one or both. One of them always stays on.');
}

function indicatorsGroup(ctx, initialConfig, on) {
    const initial = captureIndicators(initialConfig);
    const current = () => captureIndicators(activeConfig());
    const option = (title, subtitle, setting, key) => {
        let syncing = false;
        return switchRow(title, subtitle, initial[setting], (enabled, control) => {
            if (syncing) return;
            if (mutateConfig((config) => {
                if (!config.privacy || typeof config.privacy !== 'object' || Array.isArray(config.privacy))
                    config.privacy = {};
                config.privacy[key] = enabled;
            })) return;
            syncing = true;
            control.set_active(current()[setting]);
            syncing = false;
            ctx.oops('Could not save the capture indicator setting. Check config.json and try again.');
        }, on);
    };
    return group('Capture indicators', [
        option('Camera indicator', 'Show an icon in the bar while an app uses the camera',
            'camera', 'cameraIndicator'),
        option('Microphone indicator', 'Show an icon in the bar while an app uses the microphone',
            'microphone', 'microphoneIndicator'),
    ]);
}

function recentFilesGroup(ctx, settings, on, cleanups) {
    const remembers = 'remember-recent-files';
    const age = 'recent-files-max-age';
    const available = !!settings?.settings_schema.has_key(remembers) && settings.settings_schema.has_key(age);
    const remember = new Gtk.Switch({ sensitive: available });
    const limit = new Gtk.DropDown({ sensitive: false });
    const retention = row('Recent file retention', 'How long GTK apps keep recent file entries', limit);
    const clear = buttonRow('Clear recent files', 'Remove recent file entries, including entries in the Dash', 'Clear…', () => {
        confirmDialog(ctx.getWindow(), {
            message: 'Clear recent files?',
            detail: 'Your files stay on disk. Apps may build a new list as you open files.',
            action: 'Clear history',
        }).then((yes) => {
            if (!yes) return;
            try { Gtk.RecentManager.get_default().purge_items(); }
            catch { ctx.oops('Could not clear the recent files list.'); }
        });
    }, on);
    if (available) {
        const durations = [7, 30, 90, -1];
        const labels = ['7 days', '30 days', '90 days', 'Forever'];
        let syncing = false;
        let values = durations;
        let lastCustom;
        const sync = () => {
            const days = settings.get_int(age);
            const custom = durations.includes(days) ? null : days;
            syncing = true;
            if (custom !== lastCustom) {
                lastCustom = custom;
                values = custom !== null ? [...durations, custom] : durations;
                const options = custom !== null ? [...labels, custom === 0 ? 'None' : `${custom} days`] : labels;
                limit.set_model(Gtk.StringList.new(options));
            }
            limit.set_selected(values.indexOf(days));
            limit.set_sensitive(remember.get_active() && settings.is_writable(age));
            syncing = false;
        };
        settings.bind(remembers, remember, 'active', Gio.SettingsBindFlags.DEFAULT);
        cleanups.push(() => Gio.Settings.unbind(remember, 'active'));
        on(remember, 'notify::active', sync);
        on(limit, 'notify::selected', () => {
            if (syncing) return;
            const days = values[limit.get_selected()];
            if (days === undefined) return;
            if (!settings.set_int(age, days)) {
                sync();
                ctx.oops('Could not save the recent file retention setting.');
                return;
            }
            if (days < 0) return;
            try {
                const recent = Gtk.RecentManager.get_default();
                if (days === 0) recent.purge_items();
                else {
                    const cutoff = Date.now() / 1000 - days * 86_400;
                    for (const item of recent.get_items()) {
                        if (item.get_modified()?.to_unix() < cutoff) recent.remove_item(item.get_uri());
                    }
                }
            } catch { ctx.oops('The retention setting was saved, but some old entries could not be removed right now.'); }
        });
        on(settings, `changed::${age}`, sync);
        on(settings, `writable-changed::${age}`, sync);
        sync();
    }
    return group('File history', [
        row('Remember recent files', available ? 'Let GTK apps keep a shared list of recently opened files'
            : 'This control needs the desktop privacy settings schema.', remember),
        retention,
        clear,
    ]);
}

function cleanupGroup(ctx, settings, initialConfig, on, cleanups, cancellable) {
    const service = 'org.gnome.SettingsDaemon.Housekeeping';
    const keys = ['remove-old-temp-files', 'old-files-age'];
    const available = keys.every((key) => settings?.settings_schema.has_key(key));
    const trash = new Gtk.Switch({ sensitive: false });
    const temporary = new Gtk.Switch({ sensitive: false });
    const adjustment = new Gtk.Adjustment({ lower: 1, upper: 365, step_increment: 1, page_increment: 7 });
    const days = new Gtk.SpinButton({ adjustment, numeric: true, sensitive: false });
    const trashRow = row('Delete old trash files', 'Checking for an automatic cleanup service…', trash);
    const tempRow = row('Delete old temporary files', 'Checking for an automatic cleanup service…', temporary);
    const cleanup = group('Automatic cleanup', [
        trashRow, tempRow, row('Days to keep files', 'Applies to automatic cleanup', days),
    ]);
    if (!available) {
        trashRow._subtitle.set_label('Automatic cleanup needs the desktop privacy settings schema.');
        tempRow._subtitle.set_text('Automatic cleanup needs the desktop privacy settings schema.');
        return cleanup;
    }

    settings.bind(keys[0], temporary, 'active', Gio.SettingsBindFlags.DEFAULT | Gio.SettingsBindFlags.NO_SENSITIVITY);
    cleanups.push(() => Gio.Settings.unbind(temporary, 'active'));
    let housekeeping = false;
    let trashTimer = false;
    let trashEnabled = trashCleanupEnabled(initialConfig);
    let syncing = false;
    const sync = () => {
        trash.set_sensitive(trashTimer);
        temporary.set_sensitive(housekeeping && settings.is_writable(keys[0]));
        days.set_sensitive((trashTimer || housekeeping) && settings.is_writable(keys[1]));
        syncing = true;
        trash.set_active(trashEnabled);
        const retention = settings.get_uint(keys[1]);
        adjustment.set_upper(Math.max(365, retention));
        adjustment.set_lower(retention === 0 ? 0 : 1);
        days.set_value(retention);
        syncing = false;
        trashRow._subtitle.set_label(trashTimer ? 'Permanently remove old files from your home Trash. Trash on other volumes stays untouched.'
            : 'Home Trash cleanup needs Python 3 and the Workspace cleanup timer.');
        tempRow._subtitle.set_label(housekeeping ? 'Remove old temporary files'
            : 'No service in this session removes old temporary files.');
    };
    on(trash, 'notify::active', answerOnce(trash, (next) => {
        if (syncing) return;
        if (mutateConfig((config) => {
            if (!config.privacy || typeof config.privacy !== 'object' || Array.isArray(config.privacy))
                config.privacy = {};
            config.privacy.deleteOldTrashFiles = next;
        })) {
            trashEnabled = next;
            return;
        }
        trashEnabled = trashCleanupEnabled(activeConfig());
        sync();
        ctx.oops('Could not save the home Trash cleanup setting. Check config.json and try again.');
    }));
    on(days, 'value-changed', () => {
        if (!syncing && !settings.set_uint(keys[1], days.get_value_as_int())) {
            sync();
            ctx.oops('Could not save the cleanup age.');
        }
    });

    const watch = Gio.bus_watch_name(Gio.BusType.SESSION, service, Gio.BusNameWatcherFlags.NONE,
        () => { housekeeping = true; sync(); }, () => { housekeeping = false; sync(); });
    cleanups.push(() => Gio.bus_unwatch_name(watch));
    const systemd = 'org.freedesktop.systemd1';
    const options = { flags: Gio.DBusCallFlags.NO_AUTO_START, cancellable };
    if (trashCleanupAvailable()) {
        void getBus(Gio.BusType.SESSION, cancellable).then(async (bus) => {
            if (cancellable.is_cancelled()) return;
            const [path] = await call(bus, systemd, '/org/freedesktop/systemd1', systemd + '.Manager',
                'GetUnit', new GLib.Variant('(s)', ['workspace-trash-cleanup.timer']), '(o)', options);
            const [state] = await call(bus, systemd, path, 'org.freedesktop.DBus.Properties',
                'Get', new GLib.Variant('(ss)', [systemd + '.Unit', 'ActiveState']), '(v)', options);
            if (cancellable.is_cancelled()) return;
            trashTimer = state === 'active';
            sync();
        }).catch(() => { /* An inactive timer leaves the switch disabled. */ });
    }
    on(settings, `changed::${keys[1]}`, sync);
    for (const key of keys) on(settings, `writable-changed::${key}`, sync);
    sync();
    return cleanup;
}

function permissionTitle({ table, id, title }) {
    if (table !== 'devices') return title;
    return { camera: 'Camera', microphone: 'Microphone', speakers: 'Speakers' }[id] || title;
}

function permissionStatus({ values }) {
    return ({
        YES: 'Allowed', NO: 'Denied', ASK: 'Ask every time',
        NONE: 'Denied', COUNTRY: 'Country', CITY: 'City', NEIGHBORHOOD: 'Neighborhood',
        STREET: 'Street', EXACT: 'Exact location',
    })[values[0].toUpperCase()] ?? 'Stored';
}

function showPermissions(ctx, dialogs) {
    const parent = ctx.getWindow();
    const window = new Gtk.Window({
        css_classes: ['workspace-settings', 'settings-dialog'],
        title: 'App permissions', transient_for: parent, modal: true, destroy_with_parent: true,
        default_width: Math.min(640, parent.get_width()), default_height: Math.min(560, parent.get_height()),
    });
    const { widget, box } = page('App permissions',
        'Remove saved portal decisions. Apps may ask again and may keep existing access until they close.');
    const reload = new Gtk.Button({ label: 'Reload', halign: Gtk.Align.START, sensitive: false });
    const status = dim('Reading saved permissions…');
    const card = group(null, []);
    card.set_visible(false);
    box.append(reload);
    box.append(status);
    box.append(card);
    window.set_child(widget);
    window.present();

    const cancellable = new Gio.Cancellable();
    const handlers = [];
    const cardHandlers = [];
    const on = (object, signal, callback) => handlers.push([object, object.connect(signal, callback)]);
    let store = null;
    let subscription = 0;
    let reading = false;
    let readAgain = false;
    let changing = false;
    let cleaned = false;

    const cleanup = () => {
        if (cleaned) return;
        cleaned = true;
        dialogs.delete(close);
        cancellable.cancel();
        if (subscription && store) {
            store.bus.signal_unsubscribe(subscription);
            subscription = 0;
        }
        disconnectAll(cardHandlers);
        disconnectAll(handlers);
        clearCard(card._card);
        window.set_child(null);
        store = null;
    };
    const close = () => {
        cleanup();
        window.destroy();
    };
    dialogs.add(close);

    on(window, 'close-request', () => {
        cleanup();
        return false;
    });
    on(window, 'destroy', cleanup);

    async function refresh() {
        readAgain = true;
        if (reading || changing) return;
        reading = true;
        reload.set_sensitive(false);
        while (readAgain && !cancellable.is_cancelled()) {
            readAgain = false;
            try {
                if (!store) {
                    const bus = await getBus(Gio.BusType.SESSION, cancellable);
                    if (cancellable.is_cancelled()) return;
                    store = new PermissionStore(bus, cancellable);
                    subscription = bus.signal_subscribe(PERMISSION_STORE, PERMISSION_STORE, 'Changed',
                        PERMISSION_PATH, null, Gio.DBusSignalFlags.NONE, () => { void refresh(); });
                }
                const { grants, version } = await store.read();
                if (cancellable.is_cancelled()) return;
                disconnectAll(cardHandlers);
                clearCard(card._card);
                for (const grant of grants) {
                    const label = `${permissionTitle(grant)} · ${permissionStatus(grant)}`;
                    const revoke = new Gtk.Button({ label: 'Revoke', sensitive: version >= 2 });
                    cardHandlers.push([revoke, revoke.connect('clicked', () => { void revokePermission(grant); })]);
                    addRow(card._card, row(grant.app, label, revoke));
                }
                card.set_visible(grants.length > 0);
                status.set_visible(grants.length === 0 || version < 2);
                status.set_label(grants.length === 0 ? 'No saved portal permissions found.'
                    : 'This version of the permission store can list decisions but cannot revoke them.');
            } catch {
                if (cancellable.is_cancelled()) return;
                card.set_visible(false);
                status.set_visible(true);
                status.set_label('Could not read the portal permission store. Check that xdg-desktop-portal is installed and try again.');
            }
        }
        reading = false;
        if (!cancellable.is_cancelled()) reload.set_sensitive(true);
    }

    async function revokePermission(grant) {
        if (changing || reading || cancellable.is_cancelled()) return;
        changing = true;
        card.set_sensitive(false);
        reload.set_sensitive(false);
        try { await store.revoke(grant); }
        catch {
            if (!cancellable.is_cancelled()) {
                new AskDialog({
                    message: 'Could not revoke the permission',
                    detail: 'The permission may have changed. Reload the list and try again.',
                }).show(window);
            }
        }
        changing = false;
        if (cancellable.is_cancelled()) return;
        await refresh();
        if (!cancellable.is_cancelled()) card.set_sensitive(true);
    }

    on(reload, 'clicked', () => { void refresh(); });
    void refresh();
}

function deviceProtectionGroup(cancellable) {
    const bolt = row('Thunderbolt protection', 'Checking for the Thunderbolt service…');
    const usb = row('USB protection', 'Checking for USBGuard…');
    const options = { flags: Gio.DBusCallFlags.NO_AUTO_START, cancellable };
    const update = (item, description) => {
        if (!cancellable.is_cancelled()) item._subtitle.set_label(description);
    };
    const readBolt = async (bus) => {
        try {
            const [props] = await call(bus, 'org.freedesktop.bolt', '/org/freedesktop/bolt',
                'org.freedesktop.DBus.Properties', 'GetAll',
                new GLib.Variant('(s)', ['org.freedesktop.bolt1.Manager']), '(a{sv})', options);
            const status = {
                none: 'Devices can connect without approval.',
                user: 'New devices require approval.',
                secure: 'New devices require approval and can use a device key.',
                dponly: 'Only DisplayPort connections are allowed.',
                usbonly: 'Only USB and DisplayPort connections are allowed.',
                nopcie: 'PCIe tunneling is disabled.',
            }[props.SecurityLevel];
            update(bolt, status ?? 'The service did not report a Thunderbolt security level.');
        } catch { update(bolt, 'The Thunderbolt service is not running or its status is unavailable.'); }
    };
    const readUsb = async (bus) => {
        try {
            const [policy] = await call(bus, 'org.usbguard1', '/org/usbguard1', 'org.usbguard1',
                'getParameter', new GLib.Variant('(s)', ['InsertedDevicePolicy']), '(s)', options);
            update(usb, ({
                'apply-policy': 'USBGuard checks new devices against its policy.',
                allow: 'USBGuard allows new devices.',
                block: 'USBGuard blocks new devices.',
                reject: 'USBGuard rejects new devices.',
            })[policy] ?? 'USBGuard is running. Its policy for new devices is unavailable.');
        } catch { update(usb, 'USBGuard is not running or its status is unavailable.'); }
    };
    void getBus(Gio.BusType.SYSTEM, cancellable).then((bus) => {
        if (cancellable.is_cancelled()) return;
        return Promise.all([readBolt(bus), readUsb(bus)]);
    }).catch(() => {
        update(bolt, 'Could not reach the system bus to check Thunderbolt protection.');
        update(usb, 'Could not reach the system bus to check USB protection.');
    });
    return group('Device protection', [bolt, usb]);
}

function build(ctx) {
    const { widget, box } = page('Privacy & security');
    const schema = Gio.SettingsSchemaSource.get_default()?.lookup('org.gnome.desktop.privacy', true);
    const settings = schema ? new Gio.Settings({ settings_schema: schema }) : null;
    const initialConfig = activeConfig();
    const cancellable = new Gio.Cancellable();
    const handlers = [];
    const cleanups = [];
    const dialogs = new Set();
    const on = (object, signal, callback) => handlers.push([object, object.connect(signal, callback)]);

    const lockRowId = 'automatic-screen-lock';
    const lock = ctx.hasRow('privacy', lockRowId)
        ? buttonRow('Screen lock', 'Choose when Workspace locks the screen.', 'Open…',
            () => ctx.openPage('privacy', lockRowId), on)
        : row('Screen lock', 'Screen lock settings are unavailable in this build.');
    box.append(group('Access', [
        lock,
        buttonRow('App permissions', 'Review and revoke decisions saved by desktop portals', 'Manage…',
            () => showPermissions(ctx, dialogs), on),
        row('Camera access', 'Use App permissions to reset a portal decision for an app. Native camera access depends on the system.'),
        row('Location services', 'Workspace has no system-wide location switch. You can revoke saved location decisions in App permissions.'),
    ]));
    box.append(indicatorsGroup(ctx, initialConfig, on));
    box.append(recentFilesGroup(ctx, settings, on, cleanups));
    box.append(cleanupGroup(ctx, settings, initialConfig, on, cleanups, cancellable));
    box.append(deviceProtectionGroup(cancellable));
    box.append(group('Active protections', [
        row('Screen capture by apps',
            'The shell asks for consent before an app receives a screenshot.',
            activeBadge()),
        row('System dialogs',
            'The compositor verifies the shell prompt process before granting modal input.',
            activeBadge()),
        row('Shell control',
            'Privileged shell calls check process identity. Sandboxed apps cannot move windows or change displays.',
            activeBadge()),
    ]));
    const lockDelay = delayControl(ctx, 'lockMinutes');
    const lockHint = 'Require your password after inactivity';
    let reverting = false;
    const automatic = switchRow('Automatic screen lock', lockHint, locksItself(), (on) => {
        if (reverting) return;
        if (saveIdle(ctx, { automaticLock: on })) lockDelay.set_sensitive(on);
        else showLock(!on);
    }, on);
    // Without an answer here, "Screen blank" on the Power page decides. While nobody can read
    // config.json the switch says what it said before.
    function showLock(before = automatic._switch.get_active()) {
        const readable = idleReadable();
        const locks = readable ? locksItself() : before;
        reverting = true;
        automatic._switch.set_active(locks);
        reverting = false;
        automatic.set_sensitive(readable);
        automatic._subtitle.set_label(readable ? lockHint : UNREADABLE);
        lockDelay.set_sensitive(readable && locks);
    }
    showLock();
    on(widget, 'map', () => showLock());
    box.append(group('Screen lock', [
        automatic,
        row('Lock after', 'Time since the last input. The screen dims ten seconds before it locks.', lockDelay),
        buttonRow('Video and sleep', 'Choose when apps can keep the screen on and what happens after locking.',
            'Power…', () => ctx.openPage('power', 'screen-blank'), on),
    ], 'Press Super+L to lock now. The screen also locks before suspend.'));

    box.append(screenshotsGroup(ctx, initialConfig, on, cancellable));
    ctx.onTeardown(() => {
        cancellable.cancel();
        for (const close of [...dialogs]) close();
        dialogs.clear();
        for (const fn of cleanups.splice(0)) fn();
        disconnectAll(handlers);
    });
    return widget;
}

export default {
    id: 'privacy',
    title: 'Privacy & security',
    icon: 'system-lock-screen-symbolic',
    group: 'System',
    keywords: ['privacy', 'security', 'lock', 'camera', 'permissions', 'portal', 'screen', 'screenshot'],
    sections: [
        { title: 'Screenshots', keywords: ['screenshot', 'clipboard', 'folder', 'save', 'print screen'] },
        { title: 'Screen lock', keywords: ['lock screen', 'idle'] },
        { title: 'App permissions', keywords: ['flatpak', 'revoke permissions', 'permission store'] },
        { title: 'Camera access', keywords: ['webcam', 'permission'] },
        { title: 'Camera indicator', keywords: ['webcam icon', 'recording indicator'] },
        { title: 'Microphone indicator', keywords: ['microphone icon', 'recording indicator'] },
        { title: 'Location services', keywords: ['gps'] },
        { title: 'File history', label: 'Remember recent files', keywords: ['recents', 'recent files'] },
        { title: 'Screen capture policy', label: 'Screen capture by apps', keywords: ['screenshot', 'recording', 'consent'] },
    ],
    build,
};
