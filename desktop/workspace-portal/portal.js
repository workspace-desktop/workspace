#!/usr/bin/env -S gjs -m
//
// workspace-portal — the shell's xdg-desktop-portal backend (S3, consent portal).
//
// This is the trusted broker between untrusted apps and the compositor's privileged
// capabilities. xdg-desktop-portal routes an app's `org.freedesktop.portal.Screenshot`
// request to THIS backend (org.freedesktop.impl.portal.desktop.workspace). We then:
//   1. ask the user for consent on the SECURE, un-spoofable system modal (S2), via a
//      `CONFIRM` over the PRIVATE control fd the Core handed us at spawn (S1); and
//   2. only if they allow, capture the screen — also over the private fd (`FULL`) — and
//      return the file URI.
//
// The security rests on the control fd: possession of it is the capability. A random app
// can never send `CONFIRM`/`FULL`, so it can never raise a trusted prompt or grab pixels;
// it can only ASK the portal, which always gates on the user's explicit consent.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Polkit from 'gi://Polkit';
import PolkitAgent from 'gi://PolkitAgent';
import { exportFileChooser, viewFile } from './file-chooser.js';
import { NAME as FILE_MANAGER, exportFileManager } from './file-manager.js';
import { exportInhibitors } from './inhibit.js';

import { resolveConfigPath, watchConfig, watchPaths } from '../workspace-theme/config-path.js';
import {
    GNOME_NAMESPACES, appStyleSwitches, appearanceNamespace, cursorSettings, gnomeWrites, namespaceWanted, shellAppearance, syncNeeded,
    unsetValue,
} from './appearance.js';

const BUS_NAME = 'org.freedesktop.impl.portal.desktop.workspace';
const OBJECT_PATH = '/org/freedesktop/portal/desktop';

// Portal response codes (xdg-desktop-portal impl contract).
const RESPONSE_SUCCESS = 0;
const RESPONSE_CANCELLED = 1;
const RESPONSE_OTHER = 2;

// ---- private control channel (fd 3) ----------------------------------------------------
let controlConn = null; // keep the connection alive — GCing it closes the streams
let controlOut = null;
let controlIn = null;
function initControl() {
    const fdStr = GLib.getenv('WORKSPACE_CONTROL_FD');
    if (!fdStr) return false;
    const fd = parseInt(fdStr, 10);
    if (!Number.isInteger(fd) || fd < 3) return false;
    try {
        const sock = Gio.Socket.new_from_fd(fd);
        controlConn = sock.connection_factory_create_connection();
        controlOut = controlConn.get_output_stream();
        controlIn = new Gio.DataInputStream({ base_stream: controlConn.get_input_stream() });
        return true;
    } catch (e) {
        logError(e, 'workspace-portal: control channel unavailable');
        return false;
    }
}

// Only requests that expect a reply share the queue. Core keeps reading
// IDLE, ICON_THEME and CANCEL_AUTH while a prompt is open.
let controlChain = Promise.resolve();
function readLine() {
    return new Promise((resolve, reject) => {
        controlIn.read_line_async(GLib.PRIORITY_DEFAULT, null, (src, res) => {
            try {
                const [line] = src.read_line_finish_utf8(res);
                if (line === null) reject(new Error('control channel closed'));
                else resolve(line);
            } catch (e) {
                reject(e);
            }
        });
    });
}
const utf8Encoder = new TextEncoder();
const utf8Decoder = new TextDecoder();

function writeControl(line) {
    controlOut.write_all(utf8Encoder.encode(`${line}\n`), null);
}

let dialogs = 0;
/** Tell the Core whose window a portal opens. Returns what takes it back. */
function tellOfDialog({ window, modal, asker, title }) {
    const id = ++dialogs;
    // As many characters as the Core compares.
    const named = title === undefined ? '' : ` title:${b64([...title.slice(0, 400)].slice(0, 200).join(''))}`;
    writeControl(`DIALOG ${id} ${window} ${Number(modal)} ${asker}${named}`);
    return () => {
        try {
            writeControl(`DIALOG_GONE ${id}`);
        } catch (e) {
            logError(e, 'workspace-portal: Core does not know that a dialog is over');
        }
    };
}

function controlRequest(line, beforeSend = null) {
    const run = async () => {
        // A queued authentication may have been cancelled while an earlier portal
        // transaction was still using the connection. Skip it before it reaches Core.
        if (beforeSend && beforeSend() === false) return 'OK cancel';
        writeControl(line);
        return readLine(); // "OK <...>" | "ERR <reason>"
    };
    const result = controlChain.then(run, run);
    controlChain = result.catch(() => {}); // an error must not wedge the chain
    return result;
}

const b64 = (s) => GLib.base64_encode(utf8Encoder.encode(s));

// Keep title+body comfortably under Core's 4096-byte request-line cap after base64.
function capUtf8(value, maxBytes) {
    const str = String(value || '');
    let bytes = 0;
    let end = 0;
    for (const ch of str) {
        const cp = ch.codePointAt(0);
        const len = cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4;
        if (bytes + len > maxBytes) return str.slice(0, end);
        bytes += len;
        end += ch.length;
    }
    return str;
}

// ---- the Screenshot impl interface -----------------------------------------------------
const ScreenshotIface = `
<node>
  <interface name="org.freedesktop.impl.portal.Screenshot">
    <method name="Screenshot">
      <arg type="o" name="handle" direction="in"/>
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="parent_window" direction="in"/>
      <arg type="a{sv}" name="options" direction="in"/>
      <arg type="u" name="response" direction="out"/>
      <arg type="a{sv}" name="results" direction="out"/>
    </method>
    <method name="PickColor">
      <arg type="o" name="handle" direction="in"/>
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="parent_window" direction="in"/>
      <arg type="a{sv}" name="options" direction="in"/>
      <arg type="u" name="response" direction="out"/>
      <arg type="a{sv}" name="results" direction="out"/>
    </method>
    <property name="version" type="u" access="read"/>
  </interface>
</node>`;

// ---- the Settings impl interface -------------------------------------------------------
// GTK/Qt apps query this at startup for the color scheme. We MUST answer (fast) or, in a
// `default=workspace` portal config, every app hangs waiting on it. We serve the shell's own
// appearance so launched apps match the dark shell without depending on a gnome/gtk backend.
const SettingsIface = `
<node>
  <interface name="org.freedesktop.impl.portal.Settings">
    <method name="ReadAll">
      <arg type="as" name="namespaces" direction="in"/>
      <arg type="a{sa{sv}}" name="value" direction="out"/>
    </method>
    <method name="Read">
      <arg type="s" name="namespace" direction="in"/>
      <arg type="s" name="key" direction="in"/>
      <arg type="v" name="value" direction="out"/>
    </method>
    <signal name="SettingChanged">
      <arg type="s" name="namespace"/>
      <arg type="s" name="key"/>
      <arg type="v" name="value"/>
    </signal>
    <property name="version" type="u" access="read"/>
  </interface>
</node>`;

// What the Settings backend serves (appearance.js has the rules):
//   org.freedesktop.appearance: color-scheme, accent-color, contrast and
//     reduced-motion. libadwaita reads all four. Qt 6 (with the
//     xdgdesktopportal platform theme the session sets), Chromium, Electron and
//     Firefox read color-scheme.
//   Selected GNOME settings: passed through for
//     apps that read GNOME's keys through the portal, which GTK does in a Flatpak
//     sandbox (appearance and recent file history).
// Dark or light lives in GNOME settings, where the Settings app and the quick
// settings toggle write it. The accent lives in config.json (`shell.accent`), and
// while `shell.applyAppearanceToApps` is on (the default) it is served as the
// exact color, and a picked one goes into GNOME's accent-color key. Each change
// goes out as SettingChanged, only for the keys whose value really changed.
const APPEARANCE = 'org.freedesktop.appearance';
const IFACE_SCHEMA = 'org.gnome.desktop.interface';

// schema id -> { settings, keys }, for the GNOME schemas this system has.
let gnomeSchemas = null;
function loadGnomeSchemas() {
    if (gnomeSchemas) return gnomeSchemas;
    gnomeSchemas = new Map();
    let src = null;
    try {
        src = Gio.SettingsSchemaSource.get_default();
    } catch (e) {
        src = null;
    }
    for (const [id, wanted] of Object.entries(GNOME_NAMESPACES)) {
        try {
            const schema = src && src.lookup(id, true);
            if (!schema) continue;
            const all = schema.list_keys();
            const keys = wanted ? wanted.filter((k) => all.includes(k)) : all;
            gnomeSchemas.set(id, { settings: new Gio.Settings({ schema_id: id }), keys });
        } catch (e) {
            logError(e, `workspace-portal: GNOME settings ${id} unavailable`);
        }
    }
    return gnomeSchemas;
}
function gnomeValue(id, key, read) {
    const s = loadGnomeSchemas().get(id);
    if (!s || !s.keys.includes(key)) return undefined;
    try {
        return read(s.settings, key);
    } catch (e) {
        return undefined;
    }
}
const gnomeString = (id, key) => gnomeValue(id, key, (st, k) => st.get_string(k));
const gnomeBool = (id, key) => gnomeValue(id, key, (st, k) => st.get_boolean(k));

// The shell's appearance from config.json. A file that does not parse (an editor
// mid-save) or that is gone for a moment keeps the last one that did, so apps never
// flash to the defaults.
let shellLook = shellAppearance(null);
let appStyles = appStyleSwitches(null);
let configParsedOnce = false;
function readShellLook() {
    const path = resolveConfigPath();
    if (!path) return; // the values before, at first the defaults
    let cfg;
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        cfg = ok ? JSON.parse(utf8Decoder.decode(bytes)) : undefined;
    } catch (e) {
        cfg = undefined;
    }
    if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) {
        if (!configParsedOnce) shellLook = shellAppearance(null);
        return;
    }
    configParsedOnce = true;
    shellLook = shellAppearance(cfg);
    appStyles = appStyleSwitches(cfg);
}

// Mirror the shell's settings into GNOME's keys. Runs at start if the user has
// picked an accent, and then when the accent or the switch changes (syncNeeded),
// never on a GNOME settings change. So it cannot loop, an unrelated config.json
// save does not undo a hand-set GNOME accent, and only a key whose value differs
// is written.
let lastSyncedLook = null;
function syncGnomeSettings() {
    if (!syncNeeded(lastSyncedLook, shellLook)) return;
    lastSyncedLook = shellLook;
    const iface = loadGnomeSchemas().get(IFACE_SCHEMA);
    if (!iface) return;
    const current = {};
    for (const k of iface.keys) {
        if (k === 'accent-color') current[k] = gnomeString(IFACE_SCHEMA, k);
    }
    for (const [key, value] of gnomeWrites(shellLook, current, iface.keys)) {
        try {
            if (!iface.settings.is_writable(key)) continue; // locked by the administrator
            if (iface.settings.set_string(key, value)) log(`workspace-portal: set ${IFACE_SCHEMA} ${key} to ${value}`);
        } catch (e) {
            logError(e, `workspace-portal: could not write ${IFACE_SCHEMA} ${key}`);
        }
    }
}

// The optional styles for other GTK and Qt apps. The module loads only once a
// switch is on or an earlier run left files to take away, so a session without
// them pays for one file check. theme.css is watched only while one is on.
const THEME_CSS = GLib.getenv('WORKSPACE_THEME')
    || GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'theme.css']);
const APP_STYLES_RECORD = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'app-styles.json']);
const STYLE_KEYS = ['color-scheme', 'high-contrast', 'font-name', 'monospace-font-name', 'icon-theme'];
async function readThemeCss() {
    try {
        const { currentTheme } = await import('../workspace-theme/bundled.js');
        return currentTheme(GLib, utf8Decoder.decode(GLib.file_get_contents(THEME_CSS)[1]));
    } catch (e) {
        return ''; // no theme file: the stock look
    }
}
let appStylesIo = null;
let appStylesLast = '';
let themeWatch = null;
async function syncStyles() {
    if (!appStyles.gtk && !appStyles.qt && !GLib.file_test(APP_STYLES_RECORD, GLib.FileTest.EXISTS)) return;
    appStylesIo ??= await import('../workspace-theme/app-styles-io.js');
    const on = appStyles.gtk || appStyles.qt; // after the wait: the switches may have changed
    if (on && !themeWatch) themeWatch = watchPaths(() => [THEME_CSS], runStyles);
    else if (!on) {
        themeWatch?.cancel();
        themeWatch = null;
    }
    const themeCss = await readThemeCss();
    const iface = loadGnomeSchemas().get(IFACE_SCHEMA);
    const want = {
        // GTK has a high contrast look of its own, and ours would hide it.
        gtk: appStyles.gtk && !gnomeBool('org.gnome.desktop.a11y.interface', 'high-contrast'),
        qt: appStyles.qt,
        themeCss, accent: shellLook.accent,
        dark: gnomeString(IFACE_SCHEMA, 'color-scheme') === 'prefer-dark',
        // Not used by name: a change here only has to write the Qt file again.
        fonts: appStyles.qt && ['font-name', 'monospace-font-name', 'icon-theme'].map((k) => gnomeString(IFACE_SCHEMA, k)),
    };
    const key = JSON.stringify(want);
    if (key === appStylesLast) return; // config.json is saved for many other reasons
    // A style that could not be written is tried again at the next change of any setting.
    const written = appStylesIo.syncAppStyles({ ...want, settings: iface?.settings ?? null });
    appStylesLast = written ? key : '';
    // What sandboxed apps hear about the theme needs this module (computeServed).
    refreshServed(settingsObj);
}
const runStyles = () => syncStyles().catch((e) => logError(e, 'workspace-portal: app styles failed'));

// namespace -> key -> GLib.Variant, as last served.
let served = new Map();
function computeServed() {
    const out = new Map();
    const look = appearanceNamespace(shellLook, {
        colorScheme: gnomeString(IFACE_SCHEMA, 'color-scheme'),
        accentColor: gnomeString(IFACE_SCHEMA, 'accent-color'),
        enableAnimations: gnomeBool(IFACE_SCHEMA, 'enable-animations'),
        highContrast: gnomeBool('org.gnome.desktop.a11y.interface', 'high-contrast'),
    });
    const app = new Map();
    for (const [key, [sig, value]] of Object.entries(look)) app.set(key, new GLib.Variant(sig, value));
    out.set(APPEARANCE, app);
    for (const [id, { settings, keys }] of loadGnomeSchemas()) {
        const ns = new Map();
        for (const k of keys) {
            try {
                ns.set(k, settings.get_value(k));
            } catch (e) { /* a key the schema lists but cannot read: leave it out */ }
        }
        out.set(id, ns);
    }
    const cursor = cursorSettings(GLib.getenv('XCURSOR_THEME'), GLib.getenv('XCURSOR_SIZE'));
    const iface = out.get(IFACE_SCHEMA) ?? new Map();
    for (const [key, [sig, value]] of Object.entries(cursor))
        iface.set(key, new GLib.Variant(sig, value));
    // A sandboxed app cannot see the theme files in the home folder. It keeps
    // hearing about the theme it had before.
    if (appStylesIo && iface.has('gtk-theme')) {
        const name = iface.get('gtk-theme').unpack();
        const before = appStylesIo.sandboxGtkTheme(name);
        if (before !== null) iface.set('gtk-theme', new GLib.Variant('s', before));
        else iface.delete('gtk-theme');
    }
    if (iface.size) out.set(IFACE_SCHEMA, iface);
    return out;
}

function emitChanged(obj, ns, key, value) {
    try {
        obj.emit_signal('SettingChanged', new GLib.Variant('(ssv)', [ns, key, value]));
    } catch (e) {
        logError(e, 'workspace-portal: SettingChanged emit failed');
    }
}

// Recompute and tell the apps about each key whose value changed.
function refreshServed(obj) {
    const next = computeServed();
    if (obj) {
        for (const [ns, keys] of next) {
            const before = served.get(ns);
            for (const [key, value] of keys) {
                const old = before?.get(key);
                if (old && old.print(true) === value.print(true)) continue;
                if (!old && !before) continue; // a namespace that just appeared: nothing to compare
                emitChanged(obj, ns, key, value);
            }
            // A key that went away (the accent, when the switch goes off and GNOME
            // has none): tell running apps, or they keep the old value.
            for (const key of before?.keys() ?? []) {
                if (keys.has(key)) continue;
                const unset = unsetValue(ns, key);
                if (unset) emitChanged(obj, ns, key, new GLib.Variant(unset[0], unset[1]));
            }
        }
    }
    served = next;
}

// Core draws the icons of the overview and the tab bars and cannot read GNOME's
// settings. Any app of the user can write them, so the name goes as base64: a line
// break in it must not start a line of its own on this channel. No name at all tells
// Core to look in GTK's settings.ini.
let iconThemeTold = null;
function tellIconTheme() {
    if (GLib.getenv('WORKSPACE_TAKES_ICON_THEME') !== '1') return; // Core is older than this file
    const name = gnomeString(IFACE_SCHEMA, 'icon-theme') ?? '';
    // Core takes the name of a folder, which has at most 255 bytes.
    const line = `ICON_THEME ${utf8Encoder.encode(name).length <= 255 ? b64(name) : ''}`.trim();
    if (line === iconThemeTold) return;
    try {
        writeControl(line);
        iconThemeTold = line;
    } catch (e) {
        logError(e, 'workspace-portal: could not tell Core the icon theme');
    }
}

// Follow config.json and the GNOME schemas, from when the portal name is ours.
// A copy that could not own the name (a second Core on the same bus) never gets
// here, so it never writes GNOME settings.
let appearanceWatches = [];
function startAppearance(obj) {
    tellIconTheme();
    syncGnomeSettings();
    refreshServed(obj);
    runStyles();
    for (const { settings } of loadGnomeSchemas().values()) {
        appearanceWatches.push(settings.connect('changed', (_s, key) => {
            if (key === 'icon-theme') tellIconTheme();
            if (STYLE_KEYS.includes(key)) runStyles();
            refreshServed(obj);
        }));
    }
    appearanceWatches.push(watchConfig(() => {
        try {
            readShellLook();
            syncGnomeSettings();
            runStyles();
            refreshServed(obj);
        } catch (e) {
            logError(e, 'workspace-portal: appearance update failed');
        }
    }));
}

const settingsImpl = {
    ReadAllAsync(params, invocation) {
        const [namespaces] = params;
        const dict = {};
        for (const [ns, keys] of served) {
            if (!namespaceWanted(namespaces, ns) || keys.size === 0) continue;
            dict[ns] = Object.fromEntries(keys);
        }
        invocation.return_value(new GLib.Variant('(a{sa{sv}})', [dict]));
    },
    ReadAsync(params, invocation) {
        const [ns, key] = params;
        const value = served.get(ns)?.get(key);
        if (value) {
            invocation.return_value(new GLib.Variant('(v)', [value]));
            return;
        }
        // Unknown key: the documented not-found error so the caller falls back to its default.
        invocation.return_dbus_error('org.freedesktop.portal.Settings.Error.NotFound', `no such setting ${ns}/${key}`);
    },
};

// ---- files -----------------------------------------------------------------------------
// The colors and the font for the window that chooses files. It has those of the GTK and Qt
// apps, and the module loads with the first call.
async function pickerLook() {
    const { appPalette } = await import('../workspace-theme/app-styles.js');
    const { LAYOUT_KEY, layoutChoice } = await import('../workspace-theme/window-buttons.js');
    const dark = gnomeString(IFACE_SCHEMA, 'color-scheme') === 'prefer-dark';
    return {
        ...appPalette({ themeCss: await readThemeCss(), dark, accent: shellLook.accent }),
        font: gnomeString(IFACE_SCHEMA, 'font-name') ?? '',
        close_left: layoutChoice(gnomeString('org.gnome.desktop.wm.preferences', LAYOUT_KEY) ?? '').side === 'left',
        text_scale: gnomeValue(IFACE_SCHEMA, 'text-scaling-factor', (st, k) => st.get_double(k)) ?? 1,
    };
}

// The picker of Workspace says nothing to a screen reader yet. That of GTK does.
function screenReaderOn() {
    const schema = Gio.SettingsSchemaSource.get_default()?.lookup('org.gnome.desktop.a11y.applications', true);
    return Boolean(schema?.has_key('screen-reader-enabled'))
        && new Gio.Settings({ settings_schema: schema }).get_boolean('screen-reader-enabled');
}

// Start a file manager as the launcher starts apps, outside of the portal.
const outside = async (start, token) => {
    // The number of the portal's own connection to Core means nothing to it.
    const env = [`WAYLAND_DISPLAY=${GLib.getenv('CORE_WAYLAND_DISPLAY') ?? GLib.getenv('WAYLAND_DISPLAY') ?? ''}`, 'WORKSPACE_CONTROL_FD='];
    if (token) env.push(`XDG_ACTIVATION_TOKEN=${token}`);
    try {
        start(await import('../workspace-launcher/apps.js'), env);
    } catch (e) {
        logError(e, 'workspace-portal: the file manager did not start');
    }
};
const fileManager = {
    launch: (app, uris, token) => outside((apps, env) => {
        // A folder of this computer goes as a path, which every program takes.
        const paths = uris.map((uri) => {
            try {
                return Gio.File.new_for_uri(uri).get_path();
            } catch (e) {
                return null; // a name that is not text, which only an address can say here
            }
        });
        if (paths.every(Boolean)) apps.spawnOnCore(app, paths, [], env);
        else apps.spawnOnCore(app, [], uris, env);
    }, token),
    run: (argv, app, token) => outside((apps, env) => apps.spawnArgvOnCore(argv, app.get_id(), null, env, app.get_name()), token),
    view: (uri, inside) => viewFile(uri, inside, pickerLook).catch((e) => logError(e, 'workspace-portal: the file could not be shown')),
};

// A stable, framing-safe capture name (bare filename: no '/', '..', whitespace).
let captureSeq = 0;
function nextCaptureName() {
    captureSeq += 1;
    return `portal-shot-${GLib.get_monotonic_time()}-${captureSeq}`;
}

// `app_id` is caller-supplied and shown on the TRUSTED modal, so a direct caller could pass
// control/bidi characters to spoof the prompt text. Strip those, cap the length, and fall
// back to a generic label. (The action — a screenshot — is stated regardless of the name.)
function sanitizeAppId(id) {
    if (!id) return 'An app';
    // Drop C0/C1 controls, DEL, and zero-width / bidi-override format chars that could
    // reshape the trusted prompt text, then cap the length.
    const clean = id.replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069]/g, '').trim();
    if (!clean) return 'An app';
    return clean.length > 64 ? `${clean.slice(0, 63)}\u2026` : clean;
}

// The capture is fire-and-forget on the compositor thread: `FULL` replying `OK <path>` only
// means it was QUEUED (it can still be dropped, e.g. rate-limited). Poll for the file so we
// never hand a caller a success + URI for a screenshot that was never written.
function waitForFile(path, tries) {
    const file = Gio.File.new_for_path(path);
    if (file.query_exists(null)) return Promise.resolve(true);
    return new Promise((resolve) => {
        let n = 0;
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 100, () => {
            if (file.query_exists(null)) {
                resolve(true);
                return GLib.SOURCE_REMOVE;
            }
            if (++n >= tries) {
                resolve(false);
                return GLib.SOURCE_REMOVE;
            }
            return GLib.SOURCE_CONTINUE;
        });
    });
}

// Resolve a D-Bus sender (unique name) to its host PID via the daemon.
function senderPid(sender) {
    try {
        const reply = Gio.DBus.session.call_sync(
            'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
            'GetConnectionUnixProcessID', new GLib.Variant('(s)', [sender]), null,
            Gio.DBusCallFlags.NONE, -1, null);
        return reply.deep_unpack()[0];
    } catch (e) {
        return null;
    }
}

// [device, inode] of a file — identity a renamed copy cannot fake (unlike a basename).
function fileIdentity(path) {
    try {
        const info = Gio.File.new_for_path(path)
            .query_info('unix::device,unix::inode', Gio.FileQueryInfoFlags.NONE, null);
        return [info.get_attribute_uint32('unix::device'), info.get_attribute_uint64('unix::inode')];
    } catch (e) {
        return null;
    }
}

// Candidate locations of the REAL xdg-desktop-portal frontend binary (distro variance).
// On an exotic layout none matches: the frontend then displays by its exe name instead
// of the app_id — degraded, but never spoofable.
const frontendBinIds = () => [
    '/usr/libexec/xdg-desktop-portal',
    '/usr/lib/xdg-desktop-portal',
    '/usr/bin/xdg-desktop-portal',
    '/usr/local/bin/xdg-desktop-portal',
].map(fileIdentity).filter(Boolean);
const FRONTEND_BIN_IDS = frontendBinIds();

// The caller-supplied app_id lands on the TRUSTED consent modal, so trust it only when
// the sender is the real xdg-desktop-portal frontend (which validates caller identity,
// especially for sandboxed apps). "Real" = it currently owns org.freedesktop.portal.Desktop
// AND its /proc/<pid>/exe is the system binary by device+inode — a renamed copy of an
// attacker-controlled binary passes neither check robustly.
function isTrustedFrontend(sender) {
    const pid = senderPid(sender);
    if (!pid || pid !== senderPid('org.freedesktop.portal.Desktop')) return false;
    const id = fileIdentity(`/proc/${pid}/exe`);
    // Now, too: a system update puts a new file there, and the frontend starts again.
    return !!id && [...FRONTEND_BIN_IDS, ...frontendBinIds()].some(([d, i]) => d === id[0] && i === id[1]);
}

// Display name for a DIRECT caller (not routed through the frontend): NONE — an
// unsandboxed process controls its own binary's name (copy it to "firefox" and the
// basename lies), so the trusted modal shows FIXED untrusted wording. The real exe
// goes to the log for forensics, never to the prompt.
function pidExeName(pid) {
    try {
        return GLib.path_get_basename(GLib.file_read_link(`/proc/${pid}/exe`));
    } catch (e) {
        return null;
    }
}

// Attacker-controlled strings must not forge or obscure log records: JSON.stringify
// quotes + escapes controls, and bidi/zero-width format chars are neutralized.
function escapeLogField(value) {
    return JSON.stringify(value ?? '?')
        .replace(/[\u200b-\u200f\u2028-\u2029\u202a-\u202e\u2066-\u2069]/g, '?');
}

// One question at a time. Password prompts wait in the same queue, so an app that
// asks again and again must not put a row of questions in front of them.
let askingForScreenshot = false;

const impl = {
    // GJS calls `<Method>Async(params, invocation)` for async completion — we return the
    // result only after the user has decided and (maybe) the capture has landed.
    async ScreenshotAsync(params, invocation) {
        // GJS hands async D-Bus methods the parameters already unpacked into an array:
        // [handle(o), app_id(s), parent_window(s), options(a{sv})].
        //
        // The app_id goes on the TRUSTED consent modal, so it must be trustworthy.
        // Routed through xdg-desktop-portal it arrives validated (the front portal
        // resolves the real app identity for sandboxed callers). Any OTHER caller
        // reached this impl directly and self-declared its app_id — display the
        // sender's VERIFIED process identity instead.
        if (askingForScreenshot) {
            invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_OTHER, {}]));
            return;
        }
        const sender = invocation.get_sender();
        const routed = sender ? isTrustedFrontend(sender) : false;
        // Trusted wording only for frontend-routed requests (the frontend validates
        // the caller's identity). A direct caller gets fixed untrusted wording — no
        // attacker-chosen string ever reaches the consent modal.
        const who = routed ? sanitizeAppId(params[1]) : 'An unverified application';
        if (!routed) {
            const exe = escapeLogField(pidExeName(senderPid(sender)));
            log(`workspace-portal: direct Screenshot caller (exe=${exe}); consent prompt shows fixed untrusted wording`);
        }
        const body = `${who} wants to take a screenshot of the whole screen.`;
        try {
            askingForScreenshot = true;
            log(`workspace-portal: Screenshot request from "${who}"; asking consent`);
            const consent = await controlRequest(`CONFIRM ${b64('Allow screenshot?')} ${b64(body)}`);
            if (consent.trim() !== 'OK confirm') {
                invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_CANCELLED, {}]));
                return;
            }
            const cap = await controlRequest(`FULL ${nextCaptureName()}`);
            if (!cap.startsWith('OK /')) {
                // Any other OK is the answer to another request and can hold a password.
                const why = cap.startsWith('ERR ') ? cap : 'unexpected answer';
                logError(new Error(why), 'workspace-portal: capture request rejected');
                invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_OTHER, {}]));
                return;
            }
            const path = cap.slice(3).trim();
            // Confirm the file actually landed before reporting success (~2s budget).
            if (!(await waitForFile(path, 20))) {
                logError(new Error(path), 'workspace-portal: capture never appeared');
                invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_OTHER, {}]));
                return;
            }
            const results = { uri: new GLib.Variant('s', GLib.filename_to_uri(path, null)) };
            invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_SUCCESS, results]));
        } catch (e) {
            logError(e, 'workspace-portal: screenshot request failed');
            invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_OTHER, {}]));
        } finally {
            askingForScreenshot = false;
        }
    },

    // Colour picking needs interactive pixel selection we don't have yet — decline cleanly
    // rather than hand back a bogus colour.
    PickColorAsync(_params, invocation) {
        invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_CANCELLED, {}]));
    },
};

// ---- polkit AuthenticationAgent (S3) ---------------------------------------------------
// polkit prompts on the SAME un-spoofable secure modal. We register on the system bus and
// drive the supported PolkitAgent.Session abstraction, which owns the privileged helper/PAM
// transport and notifies polkitd on success. We never see a privilege token; responses are
// relayed straight from the modal to libpolkit-agent and never logged.
const AGENT_PATH = '/org/workspacedesktop/PolkitAgent';
const AgentIface = `
<node>
  <interface name="org.freedesktop.PolicyKit1.AuthenticationAgent">
    <method name="BeginAuthentication">
      <arg type="s" name="action_id" direction="in"/>
      <arg type="s" name="message" direction="in"/>
      <arg type="s" name="icon_name" direction="in"/>
      <arg type="a{ss}" name="details" direction="in"/>
      <arg type="s" name="cookie" direction="in"/>
      <arg type="a(sa{sv})" name="identities" direction="in"/>
    </method>
    <method name="CancelAuthentication"><arg type="s" name="cookie" direction="in"/></method>
  </interface>
</node>`;

// One live PolkitAgent.Session per authority cookie. The library owns the privileged helper
// transport (including newer helper sockets), PAM escaping, and conversation framing.
const inFlight = new Map();
let agentObj = null; // keep the exported system-bus object alive

function cancelControlPrompt() {
    try {
        // No standalone reply: the Core resolves the outstanding AUTH request as `OK cancel`.
        writeControl('CANCEL_AUTH');
    } catch (e) {
        logError(e, 'workspace-portal: could not cancel the secure prompt');
    }
}

async function requestInput(record, title, prompt, echoOn, asker) {
    try {
        const kind = echoOn ? 'AUTH_ECHO' : 'AUTH';
        const safeTitle = capUtf8(title, 256);
        const safePrompt = capUtf8(prompt, PROMPT_BYTES);
        const reply = await controlRequest(
            `${kind} ${b64(safeTitle)} ${b64(safePrompt)}${asker && ` ${asker}`}`,
            () => {
                if (record.cancelled) return false;
                record.modalPending = true;
                return true;
            },
        );
        if (record.cancelled) return null;
        const m = /^OK SECRET:(.*)$/.exec(reply.trim());
        if (!m) return null;
        return utf8Decoder.decode(GLib.base64_decode(m[1]));
    } finally {
        record.modalPending = false;
    }
}

async function showAuthenticationFailure(record, title, messages) {
    const body = messages.length ? messages.join('\n\n') : 'Authentication failed.';
    // Let the response prompt finish MODAL_OFF + process teardown before asking Core for
    // the informational follow-up; the Core intentionally permits only one modal at a time.
    await new Promise((resolve) => {
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 150, () => {
            resolve();
            return GLib.SOURCE_REMOVE;
        });
    });
    try {
        await controlRequest(
            `INFO ${b64(capUtf8(title, 256))} ${b64(capUtf8(body, 2200))}`,
            () => {
                if (record.cancelled) return false;
                record.modalPending = true;
                return true;
            },
        );
    } finally {
        record.modalPending = false;
    }
}

// Choose whom to authenticate as: prefer the current user (auth_self), else the first
// resolvable unix-user identity (auth_admin). Polkit performs NSS resolution itself.
function pickIdentity(identities) {
    const myName = GLib.get_user_name();
    let fallback = null;
    for (const [kind, dict] of identities) {
        if (kind !== 'unix-user' || !dict.uid) continue;
        const uid = dict.uid.deep_unpack();
        const identity = Polkit.UnixUser.new(uid);
        if (identity.get_name() === myName) return identity;
        if (!fallback && identity.get_name()) fallback = identity;
    }
    return fallback;
}

// pkexec supplies the program path. Other callers may omit it. Never
// substitute the command line, which can contain secrets in its arguments.
function authenticationContext(action, details, identity) {
    // Keep a long path from pushing the account and PAM question out of the dialog.
    const field = (value) => {
        const clean = value.replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, '?');
        const prefix = capUtf8(clean, 180);
        return prefix === clean ? clean : prefix + '...';
    };
    const program = details.program || 'Not provided';
    return [
        `Action: ${field(action)}`,
        `Program: ${field(program)}`,
        `Authenticate as: ${field(identity.get_name())}`,
    ].join('\n');
}

// What the dialog says. The question comes last, so what PAM said before it gets only
// the room that is left.
const PROMPT_BYTES = 2200;
const bytesOf = (text) => new TextEncoder().encode(text).length;
function promptBody(context, messages, request) {
    const question = capUtf8(request, 512);
    const room = PROMPT_BYTES - bytesOf(context) - bytesOf(question) - 4;
    return [context, capUtf8(messages.join('\n\n'), room), question].filter(Boolean).join('\n\n');
}

function runAuthSession(identity, cookie, title, context, asker) {
    return new Promise((resolve) => {
        const session = PolkitAgent.Session.new(identity, cookie);
        const record = {
            session,
            cancelled: false,
            userCancelled: false,
            modalPending: false,
            promptPending: false,
            sessionCompleted: false,
            error: null,
            messages: [],
        };
        inFlight.set(cookie, record);

        const handlerIds = [];
        const detachSession = () => {
            for (const id of handlerIds) {
                if (id) session.disconnect?.(id);
            }
            handlerIds.length = 0;
            record.session = null;
        };

        const remember = (text) => {
            if (!text) return;
            record.messages.push(text.slice(0, 512));
            if (record.messages.length > 4) record.messages.shift();
        };
        handlerIds.push(session.connect('show-info', (_session, text) => remember(text)));
        handlerIds.push(session.connect('show-error', (_session, text) => remember(text)));
        handlerIds.push(session.connect('request', (_session, request, echoOn) => {
            if (record.cancelled || record.promptPending) {
                record.session?.cancel();
                return;
            }
            record.promptPending = true;
            const body = promptBody(context, record.messages, request);
            record.messages.length = 0;
            requestInput(record, title, body, echoOn, asker)
                .then((response) => {
                    const live = record.session;
                    if (!live || record.cancelled || record.sessionCompleted) return;
                    if (response === null) {
                        record.userCancelled = true;
                        live.cancel();
                    } else {
                        live.response(response); // plaintext goes only to libpolkit-agent
                    }
                })
                .catch((e) => {
                    record.error = e;
                    if (!record.sessionCompleted) record.session?.cancel();
                })
                .finally(() => {
                    record.promptPending = false;
                });
        }));
        handlerIds.push(session.connect('completed', (_session, gainedAuthorization) => {
            record.sessionCompleted = true;
            detachSession();
            resolve({
                gainedAuthorization,
                cancelled: record.cancelled || record.userCancelled,
                error: record.error,
                messages: [...record.messages],
                record,
            });
        }));
        try {
            session.initiate();
        } catch (e) {
            detachSession();
            throw e;
        }
    });
}

const agentImpl = {
    async BeginAuthenticationAsync(params, invocation) {
        const [action, message, , details, cookie, identities] = params;
        const identity = pickIdentity(identities);
        if (!identity) {
            invocation.return_dbus_error('org.freedesktop.PolicyKit1.Error.Failed', 'no usable identity');
            return;
        }
        const title = message && message.length ? message : 'Authentication required';
        if (inFlight.size !== 0) {
            invocation.return_dbus_error(
                'org.freedesktop.PolicyKit1.Error.Failed',
                'another authentication is already active',
            );
            return;
        }
        let started = false;
        try {
            started = true;
            const context = authenticationContext(action, details, identity);
            // polkit writes this one itself. The Core knows its own request by it.
            const asker = /^\d{1,10}$/.exec(details['polkit.caller-pid'] ?? '')?.[0] ?? '';
            const result = await runAuthSession(identity, cookie, title, context, asker);
            if (result.error) throw result.error;
            if (result.cancelled) {
                invocation.return_dbus_error('org.freedesktop.PolicyKit1.Error.Cancelled', 'authentication cancelled');
                return;
            }
            if (!result.gainedAuthorization) {
                await showAuthenticationFailure(result.record, 'Authentication failed', result.messages);
                if (result.record.cancelled) {
                    invocation.return_dbus_error('org.freedesktop.PolicyKit1.Error.Cancelled', 'authentication cancelled');
                    return;
                }
            }
            // Completion means the conversation ended; the session itself has already told
            // polkitd whether authorization was gained. Failed credentials are not a D-Bus
            // transport error, matching PolkitAgentSession's contract.
            invocation.return_value(new GLib.Variant('()', []));
        } catch {
            // A conversation error may include the response.
            log('workspace-portal: polkit BeginAuthentication failed');
            invocation.return_dbus_error('org.freedesktop.PolicyKit1.Error.Failed', 'internal error');
        } finally {
            if (started) inFlight.delete(cookie);
        }
    },
    CancelAuthentication(cookie) {
        const record = inFlight.get(cookie);
        if (!record) return;
        record.cancelled = true;
        if (record.modalPending) cancelControlPrompt();
        if (!record.sessionCompleted) record.session?.cancel();
    },
};

// GNOME Shell uses this lookup in src/shell-polkit-authentication-agent.c.
// On systemd, libpolkit checks the PID's session, then the owner's display
// session for processes in user units. See polkitunixsession-systemd.c.
function currentSessionId() {
    const pid = new Gio.Credentials().get_unix_pid();
    return Polkit.UnixSession.new_for_process_sync(pid, null).get_session_id();
}

// Whether this is an actual Workspace session, and not a test inside another desktop.
const inWorkspace = (GLib.getenv('XDG_CURRENT_DESKTOP') || '')
    .split(':')
    .some((name) => name.trim().toLowerCase() === 'workspace');

function setupPolkitAgent() {
    // Only become the session's polkit agent in an ACTUAL workspace session. Otherwise a
    // dev/portal smoke on a foreign desktop (e.g. a nested Core under a GNOME login) could
    // register our agent for that session and hijack its real polkit prompts.
    if (!inWorkspace) {
        log('workspace-portal: not a workspace session; skipping polkit agent registration');
        return;
    }
    let sid;
    try {
        sid = currentSessionId();
        if (!sid) throw new Error('No login session found');
    } catch (e) {
        logError(e, 'workspace-portal: RegisterAuthenticationAgent failed');
        return;
    }
    const authority = 'org.freedesktop.PolicyKit1';
    let running = null;
    const leave = () => {
        running = null;
        for (const cookie of inFlight.keys()) agentImpl.CancelAuthentication(cookie);
        agentObj?.unexport();
        agentObj = null;
    };
    // Register asynchronously so a slow polkitd start never blocks loop.run() or the
    // session-bus Settings and Screenshot portals. polkitd forgets its agents when it
    // restarts, which updates do in the middle of a session, so every new one gets ours.
    Gio.bus_watch_name(Gio.BusType.SYSTEM, authority, Gio.BusNameWatcherFlags.AUTO_START, (bus, _name, owner) => {
        running = owner;
        try {
            agentObj = Gio.DBusExportedObject.wrapJSObject(AgentIface, agentImpl);
            agentObj.export(bus, AGENT_PATH);
        } catch (e) {
            leave();
            logError(e, 'workspace-portal: RegisterAuthenticationAgent failed');
            return;
        }
        const subject = ['unix-session', { 'session-id': new GLib.Variant('s', sid) }];
        bus.call(
            owner,
            '/org/freedesktop/PolicyKit1/Authority',
            'org.freedesktop.PolicyKit1.Authority',
            'RegisterAuthenticationAgent',
            new GLib.Variant('((sa{sv})ss)', [subject, GLib.get_language_names()[0] || 'C', AGENT_PATH]),
            null,
            Gio.DBusCallFlags.NONE,
            -1,
            null,
            (conn, res) => {
                try {
                    conn.call_finish(res);
                    log(`workspace-portal: registered polkit authentication agent for session ${sid}`);
                } catch (e) {
                    if (running === owner) leave();
                    logError(e, 'workspace-portal: RegisterAuthenticationAgent failed');
                }
            },
        );
    }, leave);
}

const loop = new GLib.MainLoop(null, false);

if (!initControl()) {
    logError(new Error('no control channel'), 'workspace-portal: refusing to start without the private fd');
    // Without the fd we can neither ask consent nor capture — a portal that silently fails
    // every request is worse than absent, so exit and let xdg-desktop-portal fall back.
    imports.system.exit(1);
}

let screenshotObj = null;
let settingsObj = null;
Gio.bus_own_name(
    Gio.BusType.SESSION,
    BUS_NAME,
    Gio.BusNameOwnerFlags.NONE,
    (connection) => {
        try {
            exportInhibitors(connection, isTrustedFrontend, writeControl);
            screenshotObj = Gio.DBusExportedObject.wrapJSObject(ScreenshotIface, impl);
            screenshotObj.export(connection, OBJECT_PATH);
            settingsObj = Gio.DBusExportedObject.wrapJSObject(SettingsIface, settingsImpl);
            // Appearance trouble must not cost the consent portal.
            try {
                readShellLook();
            } catch (e) {
                logError(e, 'workspace-portal: appearance settings unavailable');
            }
            // Serve what can still be read, so apps at least get the color scheme.
            try {
                refreshServed(null);
            } catch (e) { /* nothing to serve: apps fall back to their defaults */ }
            settingsObj.export(connection, OBJECT_PATH);
            exportFileChooser(connection, {
                trusted: isTrustedFrontend,
                look: pickerLook,
                useGtk: screenReaderOn,
                opens: tellOfDialog,
            });
            log(`workspace-portal: exported Screenshot, Settings, Inhibit and FileChooser on ${BUS_NAME} at ${OBJECT_PATH}`);
        } catch (e) {
            logError(e, 'workspace-portal: failed to export portal interfaces');
            loop.quit();
        }
    },
    () => {
        // In another desktop, "show in files" is not ours to answer.
        if (inWorkspace) {
            Gio.bus_own_name(Gio.BusType.SESSION, FILE_MANAGER, Gio.BusNameOwnerFlags.NONE,
                (connection) => exportFileManager(connection, fileManager), null, null);
        }
        try {
            startAppearance(settingsObj);
        } catch (e) {
            logError(e, 'workspace-portal: appearance settings unavailable');
        }
    },
    () => {
        // Another backend already owns the name, or it was lost — nothing to do but exit.
        logError(new Error('name lost'), `workspace-portal: could not own ${BUS_NAME}`);
        loop.quit();
    },
);

// The polkit agent is independent of the session-bus portal name (it lives on the system
// bus), so register it directly — the control fd is already up.
setupPolkitAgent();

loop.run();
