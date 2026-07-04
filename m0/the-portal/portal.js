#!/usr/bin/env -S gjs -m
//
// the-portal — the shell's xdg-desktop-portal backend (S3, consent portal).
//
// This is the trusted broker between untrusted apps and the compositor's privileged
// capabilities. xdg-desktop-portal routes an app's `org.freedesktop.portal.Screenshot`
// request to THIS backend (org.freedesktop.impl.portal.desktop.theshell). We then:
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

const BUS_NAME = 'org.freedesktop.impl.portal.desktop.theshell';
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
    const fdStr = GLib.getenv('THESHELL_CONTROL_FD');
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
        logError(e, 'the-portal: control channel unavailable');
        return false;
    }
}

// One control transaction at a time: the Core's per-connection serve thread reads one line,
// replies, then reads the next, and `CONFIRM` BLOCKS it until the user decides. Serializing
// here (a promise chain) keeps request/reply lines paired and never interleaves two reads on
// the same stream.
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
function controlRequest(line) {
    const run = async () => {
        controlOut.write_all(new TextEncoder().encode(`${line}\n`), null);
        return readLine(); // "OK <...>" | "ERR <reason>"
    };
    const result = controlChain.then(run, run);
    controlChain = result.catch(() => {}); // an error must not wedge the chain
    return result;
}

const b64 = (s) => GLib.base64_encode(new TextEncoder().encode(s));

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
// `default=theshell` portal config, every app hangs waiting on it. We serve the shell's own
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

// org.freedesktop.appearance/color-scheme: 0 = no preference, 1 = prefer dark, 2 = prefer
// light. The shell is dark by default. TODO: track the Core's live theme (ThemeDetected).
const COLOR_SCHEME = 1;
const APPEARANCE = 'org.freedesktop.appearance';
function appearanceDict() {
    return { [APPEARANCE]: { 'color-scheme': new GLib.Variant('u', COLOR_SCHEME) } };
}
const settingsImpl = {
    ReadAllAsync(params, invocation) {
        // Only return the appearance namespace if it was actually requested (empty list =
        // everything). xdg matches by prefix, so a requested `org.freedesktop` matches too.
        const [namespaces] = params;
        const wants = !namespaces || namespaces.length === 0
            || namespaces.some((n) => n === '' || APPEARANCE === n || APPEARANCE.startsWith(`${n}.`));
        const dict = wants ? appearanceDict() : {};
        invocation.return_value(new GLib.Variant('(a{sa{sv}})', [dict]));
    },
    ReadAsync(params, invocation) {
        const [ns, key] = params;
        if (ns === APPEARANCE && key === 'color-scheme') {
            invocation.return_value(new GLib.Variant('(v)', [new GLib.Variant('u', COLOR_SCHEME)]));
            return;
        }
        // Unknown key: the documented not-found error so the caller falls back to its default.
        invocation.return_dbus_error('org.freedesktop.portal.Settings.Error.NotFound', `no such setting ${ns}/${key}`);
    },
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

const impl = {
    // GJS calls `<Method>Async(params, invocation)` for async completion — we return the
    // result only after the user has decided and (maybe) the capture has landed.
    async ScreenshotAsync(params, invocation) {
        // GJS hands async D-Bus methods the parameters already unpacked into an array:
        // [handle(o), app_id(s), parent_window(s), options(a{sv})].
        const who = sanitizeAppId(params[1]);
        const body = `${who} wants to take a screenshot of the whole screen.`;
        try {
            log(`the-portal: Screenshot request from "${who}"; asking consent`);
            const consent = await controlRequest(`CONFIRM ${b64('Allow screenshot?')} ${b64(body)}`);
            if (consent.trim() !== 'OK confirm') {
                invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_CANCELLED, {}]));
                return;
            }
            const cap = await controlRequest(`FULL ${nextCaptureName()}`);
            if (!cap.startsWith('OK ')) {
                logError(new Error(cap), 'the-portal: capture request rejected');
                invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_OTHER, {}]));
                return;
            }
            const path = cap.slice(3).trim();
            // Confirm the file actually landed before reporting success (~2s budget).
            if (!(await waitForFile(path, 20))) {
                logError(new Error(path), 'the-portal: capture never appeared');
                invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_OTHER, {}]));
                return;
            }
            const results = { uri: new GLib.Variant('s', GLib.filename_to_uri(path, null)) };
            invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_SUCCESS, results]));
        } catch (e) {
            logError(e, 'the-portal: screenshot request failed');
            invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_OTHER, {}]));
        }
    },

    // Colour picking needs interactive pixel selection we don't have yet — decline cleanly
    // rather than hand back a bogus colour.
    PickColorAsync(_params, invocation) {
        invocation.return_value(new GLib.Variant('(ua{sv})', [RESPONSE_CANCELLED, {}]));
    },
};

const loop = new GLib.MainLoop(null, false);

if (!initControl()) {
    logError(new Error('no control channel'), 'the-portal: refusing to start without the private fd');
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
            // Two interfaces at the one portal object path.
            screenshotObj = Gio.DBusExportedObject.wrapJSObject(ScreenshotIface, impl);
            screenshotObj.export(connection, OBJECT_PATH);
            settingsObj = Gio.DBusExportedObject.wrapJSObject(SettingsIface, settingsImpl);
            settingsObj.export(connection, OBJECT_PATH);
            log(`the-portal: exported Screenshot + Settings on ${BUS_NAME} at ${OBJECT_PATH}`);
        } catch (e) {
            logError(e, 'the-portal: failed to export portal interfaces');
            loop.quit();
        }
    },
    null,
    () => {
        // Another backend already owns the name, or it was lost — nothing to do but exit.
        logError(new Error('name lost'), `the-portal: could not own ${BUS_NAME}`);
        loop.quit();
    },
);

loop.run();
