import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';

import { page, group, row, dim, switchRow, comboRow, activeConfig, mutateConfig } from '../lib/widgets.js';
import {
    appKeyValid, DEFAULT_RULE, ruleFor, showsOverFullscreen, soundsEnabled,
} from '../../workspace-notifications/rules.js';

const NAME = 'org.workspacedesktop.Notifications';
const PATH = '/org/workspacedesktop/Notifications';
const IFACE = 'org.workspacedesktop.Notifications1';
const record = (value) => value && typeof value === 'object' && !Array.isArray(value) ? value : {};

function build(ctx) {
    const { widget, box } = page('Notifications');
    const status = dim('Connecting to the notification service…');
    box.append(status);

    const cancel = new Gio.Cancellable();
    let proxy = null;
    let owner = null;
    let ready = false;
    let syncing = false;
    let apps = [];
    let request = 0;
    let lastConfig = {};

    function call(method, args, done) {
        const target = owner;
        proxy.call(method, args, Gio.DBusCallFlags.NO_AUTO_START, 3000, cancel, (p, res) => {
            if (cancel.is_cancelled() || target !== owner) return;
            let result;
            try {
                result = p.call_finish(res).deep_unpack();
            } catch (e) {
                done(null);
                return;
            }
            done(result);
        });
    }

    function save(change) {
        let saved = null;
        if (!mutateConfig((doc) => {
            doc.notifications = record(doc.notifications);
            change(doc.notifications);
            saved = doc;
        })) {
            ctx.oops('Could not save notification settings. Check config.json and try again.');
            reloadPreferences();
            return;
        }
        if (saved) lastConfig = saved;
        applyPreferences();
    }

    function setRule(field, value) {
        const key = apps[picker.get_selected()]?.key;
        if (syncing || !key) return;
        save((config) => {
            const rules = record(config.apps);
            const rule = { ...record(rules[key]) };
            if (value === DEFAULT_RULE[field]) delete rule[field];
            else rule[field] = value;
            if (Object.keys(rule).length) rules[key] = rule;
            else delete rules[key];
            config.apps = rules;
        });
    }

    const dnd = switchRow('Do not disturb',
        'Silence sounds and banners. Urgent banners still appear.', false, (enabled) => {
            if (syncing || !ready) return;
            call('SetDnd', new GLib.Variant('(b)', [enabled]), (result) => {
                if (!result) {
                    ctx.oops('Could not change Do not disturb.');
                    readDnd();
                }
            });
        });
    const sounds = switchRow('Notification sounds', 'Play sounds for apps that allow them', true, (enabled) => {
        if (!syncing) save((config) => { config.sounds = enabled; });
    });
    const fullscreen = switchRow('Show over fullscreen apps',
        'Urgent notifications always show', true, (enabled) => {
            if (!syncing) save((config) => { config.overFullscreen = enabled; });
        });
    const memory = switchRow('Warn me when memory is almost full', null, true, (enabled) => {
        if (!syncing) save((config) => { config.memoryWarning = enabled; });
    });
    const clear = new Gtk.Button({ label: 'Clear' });
    clear.connect('clicked', () => call('ClearHistory', null, (result) => {
        if (!result) ctx.oops('Could not clear notification history.');
    }));

    const settings = group(null, [
        dnd, fullscreen, sounds, memory,
        row('Notification history', 'Kept for this session and shown in the bar bell menu', clear),
    ]);
    box.append(settings);

    const picker = Gtk.DropDown.new_from_strings([]);
    picker.set_enable_search(true);
    picker.set_size_request(155, -1);
    const factory = new Gtk.SignalListItemFactory();
    factory.connect('setup', (_factory, item) => item.set_child(new Gtk.Label({
        xalign: 0, max_width_chars: 28, ellipsize: Pango.EllipsizeMode.END,
    })));
    factory.connect('bind', (_factory, item) => {
        const label = item.get_child();
        const text = item.get_item().get_string();
        label.set_label(text);
        label.set_tooltip_text(text);
    });
    picker.set_factory(factory);
    const pickerRow = row('Per-app rules', 'Apps appear here after sending a notification.', picker);
    box.append(group(null, [pickerRow]));

    const allow = switchRow('Allow notifications', null, true, (on) => setRule('allow', on));
    const banners = switchRow('Show banners', null, true, (on) => setRule('banners', on));
    const appSounds = switchRow('Play sounds', null, true, (on) => setRule('sounds', on));
    const lockScreen = switchRow('Show on lock screen', 'Applies when the lock screen supports notifications', true, (on) => setRule('lockScreen', on));
    const priority = comboRow('Priority', 'Urgent banners can appear during Do not disturb',
        ['Normal', 'Urgent'], 0, (index) => setRule('priority', index === 1 ? 'urgent' : 'normal'));
    const ruleRows = group(null, [allow, banners, appSounds, lockScreen, priority]);
    ruleRows.set_visible(false);
    box.append(ruleRows);

    function applyPreferences() {
        const doc = lastConfig;
        const key = apps[picker.get_selected()]?.key;
        const rule = ruleFor(doc.notifications, key);
        syncing = true;
        fullscreen._switch.set_active(showsOverFullscreen(doc.notifications));
        memory._switch.set_active(doc.notifications?.memoryWarning !== false);
        sounds._switch.set_active(soundsEnabled(doc.notifications, doc.shell?.alertSound));
        allow._switch.set_active(rule.allow);
        banners._switch.set_active(rule.banners);
        appSounds._switch.set_active(rule.sounds);
        lockScreen._switch.set_active(rule.lockScreen);
        priority._dropdown.set_selected(rule.priority === 'urgent' ? 1 : 0);
        for (const control of [banners, appSounds, lockScreen, priority]) control.set_sensitive(rule.allow);
        syncing = false;
        ruleRows.set_visible(!!key);
    }

    function reloadPreferences() {
        const latest = activeConfig();
        if (latest !== 'corrupt') lastConfig = latest;
        applyPreferences();
    }

    function showApps(next, message) {
        const key = apps[picker.get_selected()]?.key;
        apps = next;
        syncing = true;
        const names = new Map();
        for (const { name } of apps) names.set(name, (names.get(name) ?? 0) + 1);
        picker.set_model(Gtk.StringList.new(apps.map((app) =>
            names.get(app.name) > 1 ? `${app.name} (${app.key})` : app.name)));
        picker.set_selected(Math.max(0, apps.findIndex((app) => app.key === key)));
        picker.set_visible(apps.length > 0);
        pickerRow._subtitle.set_label(message);
        syncing = false;
        applyPreferences();
    }

    picker.connect('notify::selected', () => {
        if (!syncing) applyPreferences();
    });

    function readApps() {
        const serial = ++request;
        call('GetApps', null, (result) => {
            if (serial !== request) return;
            try {
                const list = JSON.parse(result?.[0] ?? 'null');
                if (!Array.isArray(list)) throw new Error('Invalid app list');
                const next = list.filter((app) => appKeyValid(app?.key) && typeof app.name === 'string');
                next.sort((a, b) => a.name.localeCompare(b.name) || a.key.localeCompare(b.key));
                showApps(next, next.length ? 'Choose an app to change its notification settings.' :
                    'Apps appear here after sending a notification.');
            } catch (e) {
                showApps([], 'Could not load the app list.');
            }
        });
    }

    // The first read can fail while the service is busy. After five more tries it
    // is asked again when the page is opened.
    let retry = 0;
    let tries = 5;
    widget.connect('map', () => {
        tries = 5;
        if (owner && !ready && !retry) readDnd();
    });
    function readDnd() {
        if (retry) GLib.source_remove(retry);
        retry = 0;
        call('GetDnd', null, (result) => {
            if (!result) {
                if (ready || cancel.is_cancelled() || retry) return;
                status.set_label('The notification service does not answer.');
                if (!tries) return;
                tries--;
                retry = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 5, () => {
                    retry = 0;
                    if (owner && !ready) readDnd();
                    return GLib.SOURCE_REMOVE;
                });
                return;
            }
            syncing = true;
            dnd._switch.set_active(result[0]);
            syncing = false;
            if (ready) return;
            ready = true;
            status.set_visible(false);
            dnd.set_sensitive(true);
            clear.set_sensitive(true);
            readApps();
        });
    }

    function connectOwner() {
        owner = proxy.g_name_owner;
        ready = false;
        dnd.set_sensitive(false);
        clear.set_sensitive(false);
        status.set_label(owner ? 'Connecting to the notification service…' :
            'The Workspace notification service is not running.');
        status.set_visible(true);
        if (apps.length) showApps([], 'Apps appear here after sending a notification.');
        else pickerRow._subtitle.set_label('Apps appear here after sending a notification.');
        if (owner) readDnd();
    }

    dnd.set_sensitive(false);
    clear.set_sensitive(false);
    picker.set_visible(false);
    reloadPreferences();

    Gio.DBusProxy.new_for_bus(Gio.BusType.SESSION, Gio.DBusProxyFlags.DO_NOT_AUTO_START,
        null, NAME, PATH, IFACE, cancel, (_src, res) => {
            try {
                proxy = Gio.DBusProxy.new_for_bus_finish(res);
            } catch (e) {
                if (!cancel.is_cancelled()) status.set_label('Could not connect to the notification service.');
                return;
            }
            if (cancel.is_cancelled()) return;
            const ownerSignal = proxy.connect('notify::g-name-owner', connectOwner);
            const changeSignal = proxy.connect('g-signal', (_p, sender, name) => {
                if (sender !== owner) return;
                if (name === 'DndChanged' || (name === 'Changed' && !ready)) readDnd();
                else if (name === 'AppsChanged' && ready) readApps();
                else if (name === 'PreferencesChanged') reloadPreferences();
            });
            ctx.onTeardown(() => {
                proxy.disconnect(ownerSignal);
                proxy.disconnect(changeSignal);
            });
            connectOwner();
        });
    ctx.onTeardown(() => {
        cancel.cancel();
        if (retry) GLib.source_remove(retry);
        retry = 0;
    });

    return widget;
}

export default {
    id: 'notifications',
    title: 'Notifications',
    icon: 'preferences-system-notifications-symbolic',
    group: 'Display & shell',
    keywords: ['notification', 'banner', 'do not disturb', 'dnd', 'alerts', 'toast'],
    sections: [
        { title: 'Do not disturb', keywords: ['dnd', 'silence', 'focus'] },
        { title: 'Show over fullscreen apps', keywords: ['full screen', 'game', 'film', 'video'] },
        { title: 'Warn me when memory is almost full', keywords: ['RAM', 'graphics memory', 'VRAM'] },
        { title: 'Notification history', keywords: ['clear', 'center'] },
        { title: 'Notification sounds', keywords: ['alert sound', 'mute', 'audio'] },
        { title: 'Per-app rules', keywords: ['application', 'silence', 'block'] },
    ],
    build,
};
