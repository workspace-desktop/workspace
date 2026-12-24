#!/usr/bin/env -S gjs -m
//
// workspace-prompt — the SECURE SYSTEM MODAL (S2).
//
// A privileged dialog the user can trust and no app can spoof, cover, or snoop. Consent
// prompts, polkit password prompts and destructive confirms all ride this one surface.
//
// The security rests on a compositor-granted ROLE: workspace-prompt maps a full-screen OVERLAY
// layer surface, then over the PRIVATE control channel (a socket the Core hands it at
// spawn, by fd inheritance) sends `MODAL <namespace>` — the Core then routes ALL pointer
// and keyboard input to this surface and nothing else, and refuses that role to any
// client not on the private channel. An app can draw a look-alike window, but it can't
// get the input grab or the top-most treatment, so the real prompt is unmistakable.
//
// This first consumer is a plain confirm (title + body + Cancel/Confirm). The Core spawns
// it via Core1.Confirm; the title/body arrive by env, the chosen action is printed (result
// routing back to a caller is a later addition). polkit auth + portal consent reuse this.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';
import { installUserTheme } from '../workspace-theme/theme.js';

const LayerShell = await import('gi://Gtk4LayerShell')
    .then((m) => m.default)
    .catch(() => null);

const TITLE = GLib.getenv('WORKSPACE_PROMPT_TITLE') || 'Confirm';
const BODY = GLib.getenv('WORKSPACE_PROMPT_BODY') || 'Are you sure?';
// 'confirm' (Cancel/Confirm), 'info' (Dismiss), 'password' (masked PAM response), or
// 'text' (PAM echo-on response). Input leaves only over the private control fd.
const requestedMode = GLib.getenv('WORKSPACE_PROMPT_MODE');
const MODE = ['info', 'password', 'text', 'voice', 'memory'].includes(requestedMode) ? requestedMode : 'confirm';

// ---- private control channel (same fd-passing as workspace-shot) ----------------------------
// The Core hands us a SECRET, per-spawn layer-surface namespace over this fd as its first
// line (`NS <token>`). We map our surface with it and echo it back (`MODAL <token>`); the
// Core blesses only that namespace. Because the token never touches env (/proc-readable)
// and only the fd holder learns it, no other client can create a surface that matches and
// steal the modal role. Returns the namespace, or null if no usable channel.
let controlOut = null;
// The theme's FileMonitor: held for the prompt's lifetime so hot reload keeps
// working while a password prompt sits open.
let themeMonitor = null;
let controlConn = null;
let controlIn = null;
function initControl() {
    const fdStr = GLib.getenv('WORKSPACE_CONTROL_FD');
    if (!fdStr) return null;
    const fd = parseInt(fdStr, 10);
    if (!Number.isInteger(fd) || fd < 3) return null;
    try {
        const sock = Gio.Socket.new_from_fd(fd);
        // Bound the synchronous handshake read: the Core writes `NS <token>` right after
        // spawn, so if it hasn't arrived in a few seconds something is wrong — fail through
        // the catch below rather than block the main thread forever (the 120s watchdog
        // isn't armed yet at this point).
        sock.set_timeout(5);
        controlConn = sock.connection_factory_create_connection();
        controlOut = controlConn.get_output_stream();
        controlIn = new Gio.DataInputStream({ base_stream: controlConn.get_input_stream() });
        const [line] = controlIn.read_line_utf8(null);
        if (!line || !line.startsWith('NS ')) {
            logError(new Error(`unexpected control handshake: ${line}`), 'workspace-prompt');
            return null;
        }
        sock.set_timeout(0);
        const ns = line.slice(3).trim();
        return ns.length ? ns : null;
    } catch (e) {
        logError(e, 'workspace-prompt: control channel unavailable');
        return null;
    }
}
// Fire-and-forget control writes (bless / clear the modal). The reply is not needed —
// set_modal is idempotent and the Core owns the outcome.
function controlSend(line) {
    if (!controlOut) return;
    try {
        controlOut.write_all(new TextEncoder().encode(`${line}\n`), null);
    } catch (e) {
        logError(e, 'workspace-prompt: control write failed');
    }
}

const memory = MODE === 'memory' ? await import('./memory.js') : null;
const app = new Gtk.Application({
    application_id: 'org.workspacedesktop.Prompt',
    flags: memory ? Gio.ApplicationFlags.NON_UNIQUE : Gio.ApplicationFlags.DEFAULT_FLAGS,
});
let win = null;
let decided = false;
let modalNs = null; // the secret namespace the Core assigned; MODAL_OFF must echo it back

function finish(choice) {
    if (decided) return;
    decided = true;
    // Report the decision to the Core (routed to the awaiting Confirm caller), THEN release
    // the input grab, THEN go. Order matters: RESULT before MODAL_OFF so the caller has its
    // answer before the modal tears down. The namespace tags the decision to THIS prompt so
    // a stale/superseded RESULT can't resolve another prompt's request.
    if (modalNs) {
        controlSend(`RESULT ${choice} ${modalNs}`);
        controlSend(`MODAL_OFF ${modalNs}`);
    }
    print(`workspace-prompt: ${choice}`);
    if (win) win.set_visible(false);
    app.quit();
}

// Input mode: hand the response to the Core over the private fd as `SECRET <base64>`, then
// release the grab and go. The response is base64'd (framing-safe) and NEVER printed,
// logged, or put in argv/env — the control fd is its only exit.
function submitSecret(text) {
    if (decided) return;
    decided = true;
    if (modalNs) {
        // namespace first, secret last: an empty password base64-encodes to nothing and its
        // trailing field vanishes under whitespace framing, which the Core reads as empty.
        controlSend(`SECRET ${modalNs} ${GLib.base64_encode(new TextEncoder().encode(text || ''))}`);
        controlSend(`MODAL_OFF ${modalNs}`);
    }
    print('workspace-prompt: secret submitted');
    if (win) win.set_visible(false);
    app.quit();
}

app.connect('activate', () => {
    if (win) {
        win.present();
        return;
    }
    app.hold();
    // The accent (`shell.accent`) and the user's theme.css, like every other shell
    // surface. This was the one GTK component that never asked for them, so the
    // confirm button stayed GTK's blue whatever accent the user had picked. The
    // built-in look below is APPLICATION priority; the accent sits above it and the
    // theme above that, as documented in THEMING.md. The modal role — the part that
    // makes this dialog un-spoofable — is the compositor's grant, not the styling.
    themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });
    const ns = initControl();
    // A system-security dialog without the compositor-granted modal role is spoofable —
    // any app could cover or impersonate it. A missing control channel OR missing
    // layer-shell both mean we can't get the role, so refuse to present rather than show a
    // plain, coverable window that only LOOKS trusted.
    if (!ns || !LayerShell || !LayerShell.is_supported()) {
        logError(
            new Error('no modal role available (control channel or layer-shell missing)'),
            'workspace-prompt: refusing to show a spoofable dialog',
        );
        app.quit();
        return;
    }
    modalNs = ns; // so finish() can clear the role with the matching token

    // Default look (a user theme can restyle .workspace-prompt / .prompt-card via
    // THEMING.md). The window itself is transparent; the scrim paints the dim.
    const css = new Gtk.CssProvider();
    css.load_from_string(`
        window.workspace-prompt { background: transparent; }
        .scrim { background: rgba(8, 9, 12, 0.55); }
        .prompt-card {
            background: #1c1f27; border: 1px solid rgba(255,255,255,0.08);
            border-radius: 16px; padding: 22px 24px; min-width: 320px;
            box-shadow: 0 18px 50px rgba(0,0,0,0.5);
        }
        .prompt-title { font-size: 1.15rem; font-weight: 700; color: #f0f1f5; }
        .prompt-body { color: #b9bdca; }
        .prompt-card button { border-radius: 999px; padding: 4px 18px; }
    `);
    const display = Gdk.Display.get_default();
    if (display) {
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    win = new Gtk.ApplicationWindow({ application: app, title: 'System dialog' });
    win.add_css_class('workspace-prompt');
    // Guaranteed present by the guard above; map with the Core-assigned secret namespace.
    LayerShell.init_for_window(win);
    LayerShell.set_namespace(win, ns);
    LayerShell.set_layer(win, LayerShell.Layer.OVERLAY);
    for (const e of memory ? [] : ['TOP', 'BOTTOM', 'LEFT', 'RIGHT']) {
        LayerShell.set_anchor(win, LayerShell.Edge[e], true);
    }
    LayerShell.set_keyboard_mode(win, LayerShell.KeyboardMode.EXCLUSIVE);
    LayerShell.set_exclusive_zone(win, -1);

    if (memory) {
        memory.show(win, controlIn, controlSend, (keep) => finish(keep ? 'cancel' : 'timeout'), ns);
        return;
    }

    // Full-screen dimmed scrim (the CSS paints it) with a centered card.
    const scrim = new Gtk.Box({
        halign: Gtk.Align.FILL,
        valign: Gtk.Align.FILL,
        hexpand: true,
        vexpand: true,
    });
    scrim.add_css_class('scrim');
    const card = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 14,
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.CENTER,
        margin_top: 24,
        margin_bottom: 24,
        margin_start: 28,
        margin_end: 28,
    });
    card.add_css_class('prompt-card');
    const title = new Gtk.Label({ label: TITLE, xalign: 0, wrap: true, max_width_chars: 40 });
    title.add_css_class('prompt-title');
    const body = new Gtk.Label({
        label: BODY, xalign: 0, wrap: true, max_width_chars: 44,
        wrap_mode: Pango.WrapMode.WORD_CHAR,
    });
    body.add_css_class('prompt-body');
    card.append(title);
    card.append(body);

    // PAM input modes add an entry; echo-off uses PasswordEntry and echo-on uses Entry.
    // Neither appears in fire-and-forget confirm mode.
    let inputEntry = null;
    const buttons = new Gtk.Box({ spacing: 10, halign: Gtk.Align.END, homogeneous: true, margin_top: 6 });
    const cancel = new Gtk.Button({ label: 'Cancel' });
    cancel.connect('clicked', () => finish('cancel'));
    if (MODE === 'password' || MODE === 'text') {
        inputEntry = MODE === 'password'
            ? new Gtk.PasswordEntry({ show_peek_icon: true, hexpand: true, margin_top: 4 })
            : new Gtk.Entry({ hexpand: true, margin_top: 4 });
        inputEntry.set_property('placeholder-text', MODE === 'password' ? 'Password' : 'Response');
        // 512 Unicode characters remain below the control protocol's 4096-byte line cap
        // even at four UTF-8 bytes per character plus base64 expansion.
        const text = MODE === 'password' ? inputEntry.get_delegate() : inputEntry;
        text.set_max_length(512);
        inputEntry.connect('activate', () => submitSecret(inputEntry.get_text()));
        card.append(inputEntry);
        const authBtn = new Gtk.Button({ label: 'Authenticate' });
        authBtn.add_css_class('suggested-action');
        authBtn.connect('clicked', () => submitSecret(inputEntry.get_text()));
        buttons.append(cancel);
        buttons.append(authBtn);
    } else if (MODE === 'info') {
        const dismiss = new Gtk.Button({ label: 'Dismiss' });
        dismiss.add_css_class('suggested-action');
        dismiss.connect('clicked', () => finish('confirm'));
        buttons.append(dismiss);
    } else {
        const confirm = new Gtk.Button({ label: 'Confirm' });
        confirm.add_css_class('suggested-action');
        confirm.connect('clicked', () => finish('confirm'));
        buttons.append(cancel);
        buttons.append(confirm);
    }
    card.append(buttons);

    const overlay = new Gtk.Overlay();
    overlay.set_child(scrim);
    overlay.add_overlay(card);
    win.set_child(overlay);

    // Esc always cancels. Enter confirms (confirm mode) or submits the secret (password mode,
    // though the entry's own `activate` usually fires first).
    const keys = new Gtk.EventControllerKey();
    keys.connect('key-pressed', (_c, keyval) => {
        if (keyval === Gdk.KEY_Escape) return finish('cancel'), true;
        if (keyval === Gdk.KEY_Return || keyval === Gdk.KEY_KP_Enter) {
            if (MODE === 'password' || MODE === 'text') return submitSecret(inputEntry.get_text()), true;
            // A voice prompt may appear while the user is still typing.
            // Let GTK activate only the button the user selected.
            if (MODE === 'voice') return false;
            return finish('confirm'), true;
        }
        return false;
    });
    win.add_controller(keys);
    if (inputEntry) inputEntry.grab_focus();
    if (MODE === 'voice') cancel.grab_focus();

    // Claim the modal role AFTER the surface maps, so the Core can find it by namespace.
    win.connect('realize', () => {
        GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            controlSend(`MODAL ${ns}`);
            // Test hook: auto-decide a short beat after claiming, so the confirm/cancel
            // paths can be exercised without injecting a click. This bypasses consent, so the
            // Core STRIPS WORKSPACE_PROMPT_AUTO from our env unless it was itself launched with
            // WORKSPACE_DEV_PROMPT_AUTO — an ambient value can never reach us in production.
            const auto = GLib.getenv('WORKSPACE_PROMPT_AUTO');
            if ((MODE === 'password' || MODE === 'text') && auto && auto.startsWith('secret:')) {
                const s = auto.slice(7);
                GLib.timeout_add(GLib.PRIORITY_DEFAULT, 400, () => (submitSecret(s), GLib.SOURCE_REMOVE));
            } else if (auto === 'confirm' || auto === 'cancel') {
                GLib.timeout_add(GLib.PRIORITY_DEFAULT, 400, () => (finish(auto), GLib.SOURCE_REMOVE));
            }
            return GLib.SOURCE_REMOVE;
        });
    });
    win.present();

    // Safety: if we somehow never get input (e.g. no control channel), don't leave a dead
    // modal grabbing the compositor — auto-cancel after a timeout. A caller can shorten it
    // (a consent prompt that should lapse quickly) via WORKSPACE_PROMPT_TIMEOUT (seconds);
    // default 120, floored at 1.
    const timeoutSecs = Math.max(1, parseInt(GLib.getenv('WORKSPACE_PROMPT_TIMEOUT'), 10) || 120);
    GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, timeoutSecs, () => {
        finish('timeout');
        return GLib.SOURCE_REMOVE;
    });
});

await app.runAsync([]);
