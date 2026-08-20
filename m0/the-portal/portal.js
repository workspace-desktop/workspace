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
import Polkit from 'gi://Polkit';
import PolkitAgent from 'gi://PolkitAgent';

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
function controlRequest(line, beforeSend = null) {
    const run = async () => {
        // A queued authentication may have been cancelled while an earlier portal
        // transaction was still using the connection. Skip it before it reaches Core.
        if (beforeSend && beforeSend() === false) return 'OK cancel';
        controlOut.write_all(new TextEncoder().encode(`${line}\n`), null);
        return readLine(); // "OK <...>" | "ERR <reason>"
    };
    const result = controlChain.then(run, run);
    controlChain = result.catch(() => {}); // an error must not wedge the chain
    return result;
}

const b64 = (s) => GLib.base64_encode(new TextEncoder().encode(s));

// Keep title+body comfortably under Core's 4096-byte request-line cap after base64.
function capUtf8(value, maxBytes) {
    const chars = Array.from(String(value || '')).slice(0, maxBytes);
    const encoder = new TextEncoder();
    while (chars.length && encoder.encode(chars.join('')).length > maxBytes) chars.pop();
    return chars.join('');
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
// light. LIVE from the same gsettings key the quick-settings Dark Style toggle
// writes (org.gnome.desktop.interface color-scheme) — a hardcoded value meant
// the toggle never reached portal-reading apps in a real session (user report).
// Falls back to prefer-dark when the schema is absent (minimal installs).
const APPEARANCE = 'org.freedesktop.appearance';
let _ifaceSettings = null;
function ifaceSettings() {
    if (_ifaceSettings === null) {
        try {
            const src = Gio.SettingsSchemaSource.get_default();
            _ifaceSettings = src && src.lookup('org.gnome.desktop.interface', true)
                ? new Gio.Settings({ schema_id: 'org.gnome.desktop.interface' })
                : false;
        } catch (e) {
            _ifaceSettings = false;
        }
    }
    return _ifaceSettings || null;
}
function colorScheme() {
    const st = ifaceSettings();
    if (!st) return 1; // schema missing → the shell's dark default
    switch (st.get_string('color-scheme')) {
        case 'prefer-light': return 2;
        case 'default': return 0;
        default: return 1; // prefer-dark
    }
}
function appearanceDict() {
    return { [APPEARANCE]: { 'color-scheme': new GLib.Variant('u', colorScheme()) } };
}
// Wired to the exported object once it exists (see export site): broadcasts
// SettingChanged so live apps re-theme the moment the toggle flips.
function watchColorScheme(obj) {
    const st = ifaceSettings();
    if (!st) return;
    st.connect('changed::color-scheme', () => {
        try {
            obj.emit_signal('SettingChanged', new GLib.Variant('(ssv)', [
                APPEARANCE, 'color-scheme', new GLib.Variant('u', colorScheme()),
            ]));
        } catch (e) {
            logError(e, 'portal: SettingChanged emit failed');
        }
    });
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
            invocation.return_value(new GLib.Variant('(v)', [new GLib.Variant('u', colorScheme())]));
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
const FRONTEND_BIN_IDS = [
    '/usr/libexec/xdg-desktop-portal',
    '/usr/lib/xdg-desktop-portal',
    '/usr/bin/xdg-desktop-portal',
    '/usr/local/bin/xdg-desktop-portal',
].map(fileIdentity).filter(Boolean);

// The caller-supplied app_id lands on the TRUSTED consent modal, so trust it only when
// the sender is the real xdg-desktop-portal frontend (which validates caller identity,
// especially for sandboxed apps). "Real" = it currently owns org.freedesktop.portal.Desktop
// AND its /proc/<pid>/exe is the system binary by device+inode — a renamed copy of an
// attacker-controlled binary passes neither check robustly.
function isTrustedFrontend(sender) {
    const pid = senderPid(sender);
    if (!pid || pid !== senderPid('org.freedesktop.portal.Desktop')) return false;
    const id = fileIdentity(`/proc/${pid}/exe`);
    return !!id && FRONTEND_BIN_IDS.some(([d, i]) => d === id[0] && i === id[1]);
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
        const sender = invocation.get_sender();
        const routed = sender ? isTrustedFrontend(sender) : false;
        // Trusted wording only for frontend-routed requests (the frontend validates
        // the caller's identity). A direct caller gets fixed untrusted wording — no
        // attacker-chosen string ever reaches the consent modal.
        const who = routed ? sanitizeAppId(params[1]) : 'An unverified application';
        if (!routed) {
            const exe = escapeLogField(pidExeName(senderPid(sender)));
            log(`the-portal: direct Screenshot caller (exe=${exe}); consent prompt shows fixed untrusted wording`);
        }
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

// ---- polkit AuthenticationAgent (S3) ---------------------------------------------------
// polkit prompts on the SAME un-spoofable secure modal. We register on the system bus and
// drive the supported PolkitAgent.Session abstraction, which owns the privileged helper/PAM
// transport and notifies polkitd on success. We never see a privilege token; responses are
// relayed straight from the modal to libpolkit-agent and never logged.
const AGENT_PATH = '/org/theshell/PolkitAgent';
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
        controlOut.write_all(new TextEncoder().encode('CANCEL_AUTH\n'), null);
    } catch (e) {
        logError(e, 'the-portal: could not cancel the secure prompt');
    }
}

async function requestInput(record, title, prompt, echoOn) {
    try {
        const kind = echoOn ? 'AUTH_ECHO' : 'AUTH';
        const safeTitle = capUtf8(title, 256);
        const safePrompt = capUtf8(prompt, 2200);
        const reply = await controlRequest(
            `${kind} ${b64(safeTitle)} ${b64(safePrompt)}`,
            () => {
                if (record.cancelled) return false;
                record.modalPending = true;
                return true;
            },
        );
        if (record.cancelled) return null;
        const m = /^OK SECRET:(.*)$/.exec(reply.trim());
        if (!m) return null;
        return new TextDecoder().decode(GLib.base64_decode(m[1]));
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

function runAuthSession(identity, cookie, title) {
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

        const remember = (text) => {
            if (!text) return;
            record.messages.push(text.slice(0, 512));
            if (record.messages.length > 4) record.messages.shift();
        };
        session.connect('show-info', (_session, text) => remember(text));
        session.connect('show-error', (_session, text) => remember(text));
        session.connect('request', (_session, request, echoOn) => {
            if (record.cancelled || record.promptPending) {
                session.cancel();
                return;
            }
            record.promptPending = true;
            const body = [...record.messages, request].filter(Boolean).join('\n\n');
            record.messages.length = 0;
            requestInput(record, title, body, echoOn)
                .then((response) => {
                    if (record.cancelled) return;
                    if (response === null) {
                        record.userCancelled = true;
                        session.cancel();
                    } else {
                        session.response(response); // plaintext goes only to libpolkit-agent
                    }
                })
                .catch((e) => {
                    record.error = e;
                    session.cancel();
                })
                .finally(() => {
                    record.promptPending = false;
                });
        });
        session.connect('completed', (_session, gainedAuthorization) => {
            record.sessionCompleted = true;
            resolve({
                gainedAuthorization,
                cancelled: record.cancelled || record.userCancelled,
                error: record.error,
                messages: [...record.messages],
                record,
            });
        });
        session.initiate();
    });
}

const agentImpl = {
    async BeginAuthenticationAsync(params, invocation) {
        const [, message, , , cookie, identities] = params;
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
            const result = await runAuthSession(identity, cookie, title);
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
        } catch (e) {
            logError(e, 'the-portal: polkit BeginAuthentication failed');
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
        if (!record.sessionCompleted) record.session.cancel();
    },
};

// The unix-session subject this agent serves (env, else logind by pid).
function currentSessionId(bus) {
    const env = GLib.getenv('XDG_SESSION_ID');
    if (env) return env;
    try {
        const [ok, stat] = GLib.file_get_contents('/proc/self/stat');
        const pid = ok ? parseInt(new TextDecoder().decode(stat).split(' ')[0], 10) : 0;
        const r = bus.call_sync('org.freedesktop.login1', '/org/freedesktop/login1',
            'org.freedesktop.login1.Manager', 'GetSessionByPID', new GLib.Variant('(u)', [pid]),
            null, Gio.DBusCallFlags.NONE, -1, null);
        const sessionPath = r.deep_unpack()[0];
        const p = bus.call_sync('org.freedesktop.login1', sessionPath,
            'org.freedesktop.DBus.Properties', 'Get',
            new GLib.Variant('(ss)', ['org.freedesktop.login1.Session', 'Id']),
            null, Gio.DBusCallFlags.NONE, -1, null);
        return p.deep_unpack()[0].deep_unpack();
    } catch (e) {
        logError(e, 'the-portal: could not resolve the session id');
        return null;
    }
}

function setupPolkitAgent() {
    // Only become the session's polkit agent in an ACTUAL theshell session. Otherwise a
    // dev/portal smoke on a foreign desktop (e.g. a nested Core under a GNOME login) could
    // register our agent for that session and hijack its real polkit prompts.
    const desktop = (GLib.getenv('XDG_CURRENT_DESKTOP') || '')
        .split(':')
        .map((name) => name.trim().toLowerCase());
    if (!desktop.includes('workspace') && !desktop.includes('theshell')) {
        log('the-portal: not a theshell session; skipping polkit agent registration');
        return;
    }
    const bus = Gio.DBus.system;
    const sid = currentSessionId(bus);
    if (!sid) {
        logError(new Error('no session id'), 'the-portal: polkit agent NOT registered');
        return;
    }
    try {
        agentObj = Gio.DBusExportedObject.wrapJSObject(AgentIface, agentImpl);
        agentObj.export(bus, AGENT_PATH);
        const subject = ['unix-session', { 'session-id': new GLib.Variant('s', sid) }];
        bus.call_sync('org.freedesktop.PolicyKit1', '/org/freedesktop/PolicyKit1/Authority',
            'org.freedesktop.PolicyKit1.Authority', 'RegisterAuthenticationAgent',
            new GLib.Variant('((sa{sv})ss)', [subject, GLib.get_language_names()[0] || 'C', AGENT_PATH]),
            null, Gio.DBusCallFlags.NONE, -1, null);
        log(`the-portal: registered polkit authentication agent for session ${sid}`);
    } catch (e) {
        logError(e, 'the-portal: RegisterAuthenticationAgent failed');
    }
}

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
            watchColorScheme(settingsObj);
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

// The polkit agent is independent of the session-bus portal name (it lives on the system
// bus), so register it directly — the control fd is already up.
setupPolkitAgent();

loop.run();
