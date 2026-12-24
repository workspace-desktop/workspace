// The screencast indicator against a fake Core on a private bus: watchScreencast
// follows Core1.ScreencastActive through PropertiesChanged, reads false when the
// Core goes away, and the clock shows its recording dot only while it is true.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/screencast.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { SCREENCAST_TOOLTIP, VOICE_TOOLTIP, watchScreencast } from '../screencast.js';
import * as clock from '../extensions/clock@workspace/extension.js';

const spin = (ms) => {
    const end = Date.now() + ms;
    while (Date.now() < end) GLib.MainContext.default().iteration(false);
};
const check = (c, m) => {
    if (!c) {
        printerr(`FAIL ${m}`);
        imports.system.exit(1);
    }
    print(`ok ${m}`);
};
const waitFor = (pred, ms = 2000) => {
    const end = Date.now() + ms;
    while (!pred() && Date.now() < end) GLib.MainContext.default().iteration(false);
    return pred();
};

// The fake Core: Core1 with only the property, on its own connection.
const xml = `<node><interface name="org.workspacedesktop.Core1">
  <property name="ScreencastActive" type="b" access="read"/>
  <property name="VoiceLooking" type="b" access="read"/>
  <method name="StopVoiceWork"/>
</interface></node>`;
const iface = Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0];
const core = Gio.DBusConnection.new_for_address_sync(GLib.getenv('DBUS_SESSION_BUS_ADDRESS'),
    Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, null, null);
let active = false;
let looking = false;
let stops = 0;
let reg = core.register_object('/org/workspacedesktop/Core', iface, (_c, _s, _p, _i, _m, _a, inv) => {
    stops += 1;
    inv.return_value(null);
}, (_c, _s, _p, _i, name) => new GLib.Variant('b', name === 'VoiceLooking' ? looking : active), null);
const busCall = (method, params) => core.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
    'org.freedesktop.DBus', method, params, null, 0, -1, null);
const own = () => busCall('RequestName', new GLib.Variant('(su)', ['org.workspacedesktop.Core', 4]));
const release = () => busCall('ReleaseName', new GLib.Variant('(s)', ['org.workspacedesktop.Core']));
const flip = (v) => {
    active = v;
    core.emit_signal(null, '/org/workspacedesktop/Core', 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
        new GLib.Variant('(sa{sv}as)', ['org.workspacedesktop.Core1', { ScreencastActive: new GLib.Variant('b', v) }, []]));
};
const look = (v) => {
    looking = v;
    core.emit_signal(null, '/org/workspacedesktop/Core', 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
        new GLib.Variant('(sa{sv}as)', ['org.workspacedesktop.Core1', { VoiceLooking: new GLib.Variant('b', v) }, []]));
};

// No Core yet: the watcher says false and nothing else.
{
    const seen = [];
    const stop = watchScreencast(Gio, (v) => seen.push(v));
    check(waitFor(() => seen.length > 0), 'no Core reports once');
    spin(100);
    check(JSON.stringify(seen) === '[false]', `no Core reads false: ${JSON.stringify(seen)}`);
    stop();
}

own();
spin(100);

{
    const seen = [];
    const stop = watchScreencast(Gio, (v) => seen.push(v));
    check(waitFor(() => seen.length === 1), 'first read');
    check(seen[0] === false, 'starts false');
    flip(true);
    check(waitFor(() => seen.length === 2), 'PropertiesChanged to true arrives');
    check(seen[1] === true, 'follows the start of a screencast');
    // The same value again changes nothing for the caller.
    flip(true);
    spin(150);
    check(seen.length === 2, 'a repeated value is not reported twice');
    flip(false);
    check(waitFor(() => seen.length === 3) && seen[2] === false, 'follows the end of a screencast');

    // The Core goes away while a screencast runs: the indicator must not stay on
    // for a Core that can no longer clear it, and a restarted Core is read again.
    flip(true);
    check(waitFor(() => seen.length === 4) && seen[3] === true, 'on again');
    release();
    check(waitFor(() => seen.length === 5) && seen[4] === false, 'a vanished Core reads false');
    own();
    check(waitFor(() => seen.length === 6) && seen[5] === true, 'a restarted Core is read again');

    // After stop, nothing reaches the caller.
    stop();
    flip(false);
    spin(150);
    check(seen.length === 6, 'stop disconnects');
}

// A throwing callback goes to onError and no further.
{
    const errors = [];
    const stop = watchScreencast(Gio, () => {
        throw new Error('boom');
    }, (e) => errors.push(e));
    check(waitFor(() => errors.length === 1), 'a throw reaches onError');
    stop();
}

// The clock, with just enough of Gtk that no display is needed.
{
    flip(false);
    spin(100);
    class W {
        constructor(o = {}) {
            Object.assign(this, o);
            this.visible = o.visible ?? true;
            this.children = [];
            this.classes = [];
        }
        append(c) { this.children.push(c); }
        add_css_class(c) { this.classes.push(c); }
        set_visible(v) { this.visible = v; }
        get_visible() { return this.visible; }
        set_label(l) { this.label = l; }
        set_tooltip_text(t) { this.tooltip = t; }
        update_property(_k, v) { this.a11y = v[0]; }
    }
    const images = [];
    class Image extends W {
        constructor(o) {
            super(o);
            images.push(this);
        }
    }
    const Gtk = { Box: W, Button: W, Label: W, Image, AccessibleProperty: { LABEL: 0 } };
    const cleanups = [];
    const ctx = {
        Gtk,
        GLib,
        Gio,
        dataDir: GLib.dir_make_tmp('screencast-test-XXXXXX'),
        settings: {},
        connect: (w, sig, f) => {
            w.handlers = { ...w.handlers, [sig]: f };
            return 0;
        },
        onCleanup: (f) => cleanups.push(f),
        logError: (e, m) => printerr(`${m} ${e}`),
        timeoutAdd: () => 0,
        timeoutAddSeconds: () => 0,
    };
    const outer = clock.enable(ctx);
    const [voice, button] = outer.children;
    check(voice.classes.includes('voice-indicator') && voice.visible === false, 'Voice has its own sign, hidden at first');
    check(voice.tooltip === VOICE_TOOLTIP && voice.a11y === VOICE_TOOLTIP, 'the Voice sign says what a click does');
    const dot = images.find((i) => i.classes.includes('screencast-indicator') && i.visible === false);
    check(!!dot, 'the clock has a screencast indicator');
    check(button.child.children[0] === dot, 'the indicator sits left of the time');
    check(dot.tooltip === SCREENCAST_TOOLTIP && dot.a11y === SCREENCAST_TOOLTIP, 'tooltip and accessible label');
    const time = button.child.children[1].label;
    check(!!time && button.a11y === time, 'the button is named by the time');
    spin(200);
    check(dot.visible === false, 'hidden while nothing is shared');
    flip(true);
    check(waitFor(() => dot.visible === true), 'shown while a screencast runs');
    check(button.a11y === `${time}. ${SCREENCAST_TOOLTIP}` && button.tooltip === SCREENCAST_TOOLTIP,
        'the button says the screen is being shared');
    flip(false);
    check(waitFor(() => dot.visible === false), 'hidden again when it stops');
    check(button.a11y === time && button.tooltip === null, 'the button drops the sharing note');
    look(true);
    check(waitFor(() => voice.visible === true), 'the Voice sign shows while Voice looks');
    check(dot.visible === false, 'the screencast dot stays off for Voice');
    voice.handlers.clicked();
    check(waitFor(() => stops === 1), 'a click on the Voice sign calls StopVoiceWork');
    look(false);
    check(waitFor(() => voice.visible === false), 'the Voice sign goes when Voice stops looking');
    for (const f of cleanups) f();
    flip(true);
    spin(150);
    check(dot.visible === false, 'a disabled clock no longer follows the Core');
}

core.unregister_object(reg);
reg = 0;
print('all screencast indicator checks passed');
