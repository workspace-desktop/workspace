// Shared widget toolkit for workspace-settings pages — the GNOME-settings look
// (boxed row groups, labelled control rows, placeholder banners) built from
// plain GTK4 + the app stylesheet (style.css). Every page composes these so
// the whole app reads as one design.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk?version=4.0';
import Gio from 'gi://Gio';

import { iconFileUsable } from './icon-file.js';
import { mergeShell } from '../../workspace-theme/translucency.js';
import { configCandidates, fileIdentity, settingsTarget, userConfigPath, writeSettings } from '../../workspace-theme/config-path.js';
export { watchBlurActive } from '../../workspace-theme/theme.js';

export const isPlainObject = (v) => Boolean(v && typeof v === 'object' && !Array.isArray(v));

export function disconnectAll(handlers) {
    for (const [object, id] of handlers.splice(0)) object.disconnect(id);
}

// Put plain text on the clipboard. Returns true on success.
export function copyText(text, widget = null) {
    try {
        const clipboard = widget?.get_clipboard() ?? Gdk.Display.get_default()?.get_clipboard();
        if (!clipboard) return false;
        const value = new GObject.Value();
        value.init(GObject.TYPE_STRING);
        value.set_string(`${text}`);
        return clipboard.set_content(Gdk.ContentProvider.new_for_value(value));
    } catch (e) {
        logError(e, 'workspace-settings: could not copy text to clipboard');
        return false;
    }
}

export const readFile = (path) => {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? new TextDecoder().decode(bytes) : null;
    } catch (e) {
        return null;
    }
};

// Run a command and resolve { ok, stdout, stderr }, never rejecting. It runs in the C
// locale because callers parse the output, and nmcli, bluetoothctl and localectl
// translate theirs. `timeoutMs` (0 = wait forever) kills the child and adds
// `timedOut: true`. Anything that changes the system needs it: `bluetoothctl connect`
// on a device that is off never returns, and the page would stay busy. A `cancellable`
// kills the child too. The promise resolves once the child is gone.
export const READ_TIMEOUT_MS = 8_000;
export const MUTATE_TIMEOUT_MS = 30_000;
// A polkit-gated command blocks until a HUMAN answers the authorization prompt.
// Anything shorter than this would kill a legitimate password entry mid-typing.
export const PRIVILEGED_TIMEOUT_MS = 180_000;

const execCmd = (argv, input, { timeoutMs = 0, env = null, cancellable = null } = {}) => new Promise((resolve) => {
    let done = false;
    let timer = 0;
    let stop = 0;
    const finish = (result) => {
        if (done) return;
        done = true;
        if (stop) cancellable.disconnect(stop);
        if (timer) GLib.source_remove(timer);
        timer = 0;
        resolve(result);
    };
    try {
        let flags = Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE;
        if (input !== null) flags |= Gio.SubprocessFlags.STDIN_PIPE;
        const launcher = new Gio.SubprocessLauncher({ flags });
        launcher.setenv('LC_ALL', 'C', true);
        launcher.setenv('LANGUAGE', 'C', true); // GNU gettext consults this FIRST
        // Per-call environment, for tools whose input is an env var rather than
        // an argument (workspace-resolver reads $WORKSPACE_RESOLVER_CONFIG).
        for (const [key, value] of Object.entries(env || {})) launcher.setenv(key, value, true);
        const proc = launcher.spawnv(argv);
        stop = cancellable?.connect(() => proc.force_exit()) ?? 0;
        if (timeoutMs > 0) {
            timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeoutMs, () => {
                timer = 0;
                // SIGKILL, not SIGTERM: the point is a hard deadline, and a
                // child ignoring TERM is exactly the case being defended
                // against. communicate_utf8_finish then fails and is ignored.
                try { proc.force_exit(); } catch (e) { /* already gone */ }
                finish({ ok: false, stdout: '', stderr: 'timed out', timedOut: true });
                return GLib.SOURCE_REMOVE;
            });
        }
        proc.communicate_utf8_async(input, null, (p, res) => {
            try {
                const [, stdout, stderr] = p.communicate_utf8_finish(res);
                finish({ ok: p.get_successful(), stdout: stdout || '', stderr: stderr || '' });
            } catch (e) {
                finish({ ok: false, stdout: '', stderr: `${e.message}` });
            }
        });
    } catch (e) {
        finish({ ok: false, stdout: '', stderr: `${e.message}` });
    } finally {
        // Gio keeps the input it needs while it writes to the subprocess.
        input = null;
    }
});

export const runCmd = (argv, opts = {}) => execCmd(argv, null, opts);

// `runCmd` with a body written to the child's stdin, avoiding temp files for
// configs handed to privileged helpers.
export const runCmdWithInput = (argv, input, opts = {}) => execCmd(argv, input ?? '', opts);

// --- page scaffolding -------------------------------------------------------------------

// The widest a page's content gets. Every page fills up to this, so titles and
// cards start at the same place on every page.
const PAGE_MAX_WIDTH = 680;

// Lays out a container's first child at most `max` px wide, centred in whatever
// space the container gets. GTK 4 has no max-width; libadwaita's AdwClamp does this,
// and the shell does not depend on libadwaita. A layout manager rather than a widget
// subclass: the container stays a native Gtk.Box, which frees its child in C when it
// is disposed (a JS dispose vfunc cannot run during garbage collection).
const ClampLayout = GObject.registerClass(class SettingsClampLayout extends Gtk.LayoutManager {
    _init(max) {
        super._init();
        this._max = max;
    }

    vfunc_get_request_mode(_widget) {
        return Gtk.SizeRequestMode.HEIGHT_FOR_WIDTH;
    }

    vfunc_measure(widget, orientation, forSize) {
        const child = widget.get_first_child();
        if (!child) return [0, 0, -1, -1];
        if (orientation === Gtk.Orientation.HORIZONTAL) {
            const [min, nat] = child.measure(orientation, forSize);
            return [min, Math.max(min, Math.min(nat, this._max)), -1, -1];
        }
        // Never ask the child about a width below its own minimum: allocate gives
        // it at least that much anyway, and GTK warns otherwise.
        let width = forSize;
        if (forSize >= 0) {
            const [childMin] = child.measure(Gtk.Orientation.HORIZONTAL, -1);
            width = Math.max(childMin, Math.min(forSize, this._max));
        }
        const [min, nat] = child.measure(orientation, width);
        return [min, nat, -1, -1];
    }

    vfunc_allocate(widget, width, height, baseline) {
        const child = widget.get_first_child();
        if (!child) return;
        const [childMin] = child.measure(Gtk.Orientation.HORIZONTAL, -1);
        const w = Math.max(childMin, Math.min(width, this._max));
        const x = Math.max(0, Math.floor((width - w) / 2));
        const t = new Gsk.Transform().translate(new Graphene.Point({ x, y: 0 }));
        child.allocate(w, height, baseline, t);
    }
});

// A Gtk.Box holding `child`, at most `max` px wide and centred. Its layout manager
// is not a GtkBoxLayout, so never call Box methods (set_spacing, orientation) on the
// returned holder: GTK would log invalid-cast criticals. Only append and remove.
export function clamp(child, max) {
    const holder = new Gtk.Box({ hexpand: true });
    holder.set_layout_manager(new ClampLayout(max));
    holder.append(child);
    return holder;
}

// The standard page container: title, optional subtitle, then content groups.
// Returned wrapped in a ScrolledWindow so long pages never clip; content fills
// the pane up to PAGE_MAX_WIDTH and is centred beyond that.
export function page(title, subtitle = null, { headerEnd = null } = {}) {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 14,
        margin_top: 28,
        margin_bottom: 36,
        margin_start: 32,
        margin_end: 32,
        hexpand: true,
    });
    // Keep the floor LOW: at 150% scale a small screen has ~850 logical px
    // total — a 620px page + sidebar simply didn't fit anymore.
    box.set_size_request(380, -1);
    const t = new Gtk.Label({ label: title, xalign: 0 });
    t.add_css_class('settings-page-title');
    let sub = null;
    if (headerEnd) {
        t.hexpand = true;
        headerEnd.valign = Gtk.Align.CENTER;
        const titleRow = new Gtk.Box({ spacing: 12 });
        titleRow.add_css_class('settings-page-header');
        titleRow.append(t);
        titleRow.append(headerEnd);
        if (subtitle !== null) {
            const header = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
            header.append(titleRow);
            sub = dim(subtitle);
            header.append(sub);
            box.append(header);
        } else {
            box.append(titleRow);
        }
    } else {
        box.append(t);
        if (subtitle) {
            sub = dim(subtitle);
            box.append(sub);
        }
    }

    const scroller = new Gtk.ScrolledWindow({ hexpand: true, vexpand: true });
    scroller.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    // The clamp counts the box's 32 px margins on each side, so it gets
    // PAGE_MAX_WIDTH + 64 and the content itself is up to PAGE_MAX_WIDTH wide.
    scroller.set_child(clamp(box, PAGE_MAX_WIDTH + 64));
    return { widget: scroller, box, subtitle: sub };
}

export function heading(text) {
    const l = new Gtk.Label({ label: text, xalign: 0 });
    l.add_css_class('title-2');
    return l;
}

export function dim(text) {
    const l = new Gtk.Label({ label: text, xalign: 0, wrap: true });
    l.add_css_class('dim-label');
    return l;
}

// A titled group of rows in a rounded card (the GNOME "boxed list").
export function group(title, rows = [], description = null) {
    const wrap = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, margin_top: 8 });
    let desc = null;
    if (title && description) {
        const header = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const t = new Gtk.Label({ label: title, xalign: 0 });
        t.add_css_class('settings-group-title');
        header.append(t);
        desc = dim(description);
        desc.add_css_class('settings-group-description');
        header.append(desc);
        wrap.append(header);
    } else if (title) {
        const t = new Gtk.Label({ label: title, xalign: 0 });
        t.add_css_class('settings-group-title');
        wrap.append(t);
    } else if (description) {
        desc = dim(description);
        desc.add_css_class('settings-group-description');
        wrap.append(desc);
    }
    const card = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    card.add_css_class('settings-card');
    for (const r of rows) addRow(card, r);
    wrap.append(card);
    wrap._card = card;
    wrap._description = desc;
    return wrap;
}

export function addRow(card, row) {
    if (card.get_first_child()) {
        const sep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
        sep.add_css_class('settings-row-sep');
        card.append(sep);
    }
    card.append(row);
}

// Hide a card row together with the separator above it, so a hidden row leaves
// no stray line in the card.
export function setRowVisible(r, visible) {
    r.set_visible(visible);
    const prev = r.get_prev_sibling();
    if (prev && prev.has_css_class('settings-row-sep')) prev.set_visible(visible);
}

export function clearCard(card) {
    // Step before removing: a child the card cannot remove must not loop forever.
    let child = card.get_first_child();
    while (child) {
        const next = child.get_next_sibling();
        card.remove(child);
        child = next;
    }
}

// The base row: title (+optional subtitle) on the left, a control on the right.
export function row(title, subtitle = null, control = null) {
    const h = new Gtk.Box({ spacing: 12 });
    h.add_css_class('settings-row');
    const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true, valign: Gtk.Align.CENTER });
    const t = new Gtk.Label({ label: title, xalign: 0, wrap: true });
    v.append(t);
    let s = null;
    if (subtitle) {
        s = new Gtk.Label({ label: subtitle, xalign: 0, wrap: true });
        s.add_css_class('dim-label');
        s.add_css_class('settings-row-subtitle');
        v.append(s);
    }
    h.append(v);
    if (control) {
        control.valign = Gtk.Align.CENTER;
        h.append(control);
    }
    // Handles so a page can retitle a row in place instead of walking the
    // widget tree (which breaks the moment this layout changes).
    h._title = t;
    h._subtitle = s;
    return h;
}

/**
 * The handler for a switch's `notify::active`. A page that could not save sets the
 * switch back from inside onToggle. That is no second answer, and with a file nobody
 * can write it would never end. GTK reports it only after onToggle is done, so a flag
 * around the call is not enough.
 */
export function answerOnce(sw, onToggle) {
    let answer = null;
    return () => {
        const on = sw.get_active();
        if (answer !== null && on !== answer) { answer = null; return; }
        answer = on;
        try { onToggle(on, sw); } finally { if (sw.get_active() === on) answer = null; }
    };
}

export function switchRow(title, subtitle, active, onToggle) {
    const sw = new Gtk.Switch({ active });
    sw.connect('notify::active', answerOnce(sw, onToggle));
    const r = row(title, subtitle, sw);
    r._switch = sw;
    return r;
}

export function comboRow(title, subtitle, options, selectedIdx, onPick) {
    const dd = Gtk.DropDown.new_from_strings(options);
    dd.set_selected(Math.max(0, selectedIdx));
    // GTK reports a choice that `onPick` puts back only after `onPick` is done.
    let shown = dd.get_selected();
    dd.connect('notify::selected', () => {
        const picked = dd.get_selected();
        if (picked === shown) return;
        shown = picked;
        try { onPick(picked, dd); } finally { shown = dd.get_selected(); }
    });
    const r = row(title, subtitle, dd);
    r._dropdown = dd;
    return r;
}

/**
 * Build a row of buttons where one is chosen, exposed to assistive technology as
 * a radio group with a single Tab stop (the chosen button) and arrow-key
 * navigation between them. Appearance uses it for Light / Dark and Displays
 * for Join / Mirror.
 *
 * `options` is a list of { label, value }. `onSelect(value, idx)` runs when the
 * user picks a half, not when the page calls setValue().
 */
export function segmentedControl(options, { labelWidget = null, onSelect = null } = {}) {
    const seg = new Gtk.Box({
        orientation: Gtk.Orientation.HORIZONTAL,
        spacing: 6,
        homogeneous: true,
        valign: Gtk.Align.CENTER,
        accessible_role: Gtk.AccessibleRole.RADIO_GROUP,
    });
    seg.add_css_class('settings-segmented');
    if (labelWidget) {
        // GTK wants an AccessibleList here (4.14+); a bare widget is dropped
        // with a critical. Older GTK gets a plain label instead.
        if (Gtk.AccessibleList?.new_from_list) {
            seg.update_relation([Gtk.AccessibleRelation.LABELLED_BY],
                [Gtk.AccessibleList.new_from_list([labelWidget])]);
        } else {
            seg.update_property([Gtk.AccessibleProperty.LABEL], [labelWidget.get_label()]);
        }
    }

    const buttons = [];
    const syncState = () => {
        const activeIdx = buttons.findIndex((b) => b.get_active());
        const tabIdx = activeIdx >= 0 ? activeIdx : 0;
        const focusedIdx = buttons.findIndex((b) => b.has_focus);
        buttons.forEach((btn, i) => {
            btn.set_focusable(i === tabIdx);
            btn.update_state(
                [Gtk.AccessibleState.CHECKED],
                [btn.get_active() ? Gtk.AccessibleTristate.TRUE : Gtk.AccessibleTristate.FALSE]);
        });
        // The value can change outside Settings while a half has focus. Move
        // focus to the checked half, or the control has two Tab stops again.
        if (focusedIdx >= 0 && focusedIdx !== tabIdx) buttons[tabIdx].grab_focus();
    };

    let syncing = false;
    options.forEach((opt, idx) => {
        const btn = new Gtk.ToggleButton({
            label: opt.label,
            accessible_role: Gtk.AccessibleRole.RADIO,
        });
        btn.add_css_class('settings-segment');
        if (idx > 0) btn.set_group(buttons[0]);
        btn.connect('toggled', () => {
            syncState();
            if (!syncing && btn.get_active() && onSelect) onSelect(opt.value, idx);
        });
        buttons.push(btn);
        seg.append(btn);
    });

    const moveTo = (targetIdx) => {
        const btn = buttons[targetIdx];
        if (!btn || !btn.get_sensitive()) return;
        buttons.forEach((b, i) => b.set_focusable(i === targetIdx));
        btn.set_active(true);
        btn.grab_focus();
    };

    const keyCtrl = new Gtk.EventControllerKey();
    keyCtrl.connect('key-pressed', (_ctrl, keyval) => {
        const rtl = seg.get_direction() === Gtk.TextDirection.RTL;
        let delta = 0;
        if (keyval === Gdk.KEY_Left || keyval === Gdk.KEY_KP_Left) delta = rtl ? 1 : -1;
        else if (keyval === Gdk.KEY_Right || keyval === Gdk.KEY_KP_Right) delta = rtl ? -1 : 1;
        else if (keyval === Gdk.KEY_Up || keyval === Gdk.KEY_KP_Up) delta = -1;
        else if (keyval === Gdk.KEY_Down || keyval === Gdk.KEY_KP_Down) delta = 1;
        else if (keyval === Gdk.KEY_Home || keyval === Gdk.KEY_KP_Home) {
            moveTo(0);
            return Gdk.EVENT_STOP;
        } else if (keyval === Gdk.KEY_End || keyval === Gdk.KEY_KP_End) {
            moveTo(buttons.length - 1);
            return Gdk.EVENT_STOP;
        } else {
            return Gdk.EVENT_PROPAGATE;
        }
        const focused = buttons.findIndex((b) => b.has_focus);
        const active = buttons.findIndex((b) => b.get_active());
        const cur = focused >= 0 ? focused : Math.max(0, active);
        moveTo((cur + delta + buttons.length) % buttons.length);
        return Gdk.EVENT_STOP;
    });
    seg.add_controller(keyCtrl);

    const setValue = (value) => {
        const idx = options.findIndex((o) => o.value === value);
        if (idx < 0) return;
        syncing = true;
        buttons[idx].set_active(true);
        syncing = false;
        syncState();
    };

    const setSensitive = (sensitive) => {
        seg.set_sensitive(sensitive);
        for (const btn of buttons) btn.set_sensitive(sensitive);
    };

    syncState();
    return { widget: seg, buttons, setValue, setSensitive };
}

// The nearest multiple of `step` above `min`. A click on a GtkScale trough
// lands wherever the pointer is, step or not.
export const snapToStep = (v, min, step) => min + Math.round((v - min) / step) * step;

// `snap` moves every value to the nearest step before onChange sees it.
export function sliderRow(title, subtitle, value, onChange, { min = 0, max = 100, step = 5, snap = false } = {}) {
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, min, max, step);
    scale.set_value(value);
    scale.set_size_request(200, -1);
    scale.set_draw_value(false);
    let ready = false;
    scale.connect('value-changed', () => {
        if (!ready) return;
        const v = scale.get_value();
        if (snap) {
            const s = snapToStep(v, min, step);
            // Setting the snapped value emits value-changed again, which reports it.
            if (Math.abs(s - v) > 1e-9) {
                scale.set_value(s);
                return;
            }
        }
        onChange(v, scale);
    });
    ready = true;
    const r = row(title, subtitle, scale);
    r._scale = scale;
    return r;
}

export function spinRow(title, subtitle, value, onChange, { min = 0, max = 512, step = 1 } = {}) {
    const spin = Gtk.SpinButton.new_with_range(min, max, step);
    spin.set_value(value);
    let ready = false;
    spin.connect('value-changed', () => { if (ready) onChange(spin.get_value_as_int(), spin); });
    ready = true;
    return row(title, subtitle, spin);
}

export function buttonRow(title, subtitle, buttonLabel, onClick, { suggested = false } = {}) {
    const btn = new Gtk.Button({ label: buttonLabel });
    if (suggested) btn.add_css_class('suggested-action');
    btn.connect('clicked', onClick);
    return row(title, subtitle, btn);
}

export function infoRow(title, value) {
    const l = new Gtk.Label({ label: value, xalign: 1, wrap: true, selectable: true });
    l.add_css_class('dim-label');
    const r = row(title, null, l);
    r._value = l;
    return r;
}

/** Open a web page or a file in the app for it. `fail` runs when none opens it. */
export function openLink(uri, fail) {
    try {
        const launch = new Gio.AppLaunchContext();
        // The shell preloads its layer-shell library. Other apps must not get it.
        launch.unsetenv('LD_PRELOAD');
        Gio.AppInfo.launch_default_for_uri_async(uri, launch, null, (_o, res) => {
            try { Gio.AppInfo.launch_default_for_uri_finish(res); } catch (e) { fail(e); }
        });
    } catch (e) {
        fail(e);
    }
}

// A full "this isn't available here" section: styled, not sad. Used for states
// such as no battery, no Bluetooth adapter, or no notification service.
export function placeholder(iconName, title, body) {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 10,
        margin_top: 28,
        margin_bottom: 20,
        halign: Gtk.Align.CENTER,
    });
    const icon = Gtk.Image.new_from_icon_name(iconName);
    icon.set_pixel_size(56);
    icon.add_css_class('settings-placeholder-icon');
    box.append(icon);
    const t = new Gtk.Label({ label: title });
    t.add_css_class('title-2');
    box.append(t);
    const b = new Gtk.Label({ label: body, wrap: true, justify: Gtk.Justification.CENTER, max_width_chars: 54 });
    b.add_css_class('dim-label');
    box.append(b);
    return box;
}

// --- shared config plumbing (config.json, same contract as workspace-bar) ---------------------

const CONFIG_TARGET = userConfigPath();

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
export const ROOT = GLib.getenv('WORKSPACE_ROOT') || GLib.build_filenamev([SELF_DIR, '..', '..']);

// Parsed config, or the string 'corrupt' (callers must refuse to patch over it).
export function readConfig() {
    // Missing is an empty document. Present but unreadable, unparsable, or a
    // root that is not a plain object (an array, null, a number) is corrupt:
    // a property patched onto an array would be dropped by JSON.stringify
    // while the write reported success.
    if (!GLib.file_test(CONFIG_TARGET, GLib.FileTest.EXISTS)) return {};
    return parseConfigFile(CONFIG_TARGET);
}

// The document the bar would load when the user has no config.json yet: the
// next candidate that exists (the XDG user config when $WORKSPACE_CONFIG names
// a missing file, the system-wide file, the in-tree default). Exported because a settings page
// that asks "what is on the bar right now" and only reads the (absent) user
// config gets a WRONG answer — the bar is running the defaults, which do place
// a clock.
//
// The first file that EXISTS is the one in use, as in the bar's
// resolveConfigPath. When it does not read or parse, the answer is 'corrupt'
// (like readConfig), not the next file down: the shell keeps its last good
// state from that file, so showing the in-tree defaults would be wrong, and
// mutateConfig must refuse to seed a user config over it.
export function defaultConfig() {
    const p = fallbackSource();
    return p ? parseConfigFile(p) : {};
}

// The file the shell runs on while the writable target is absent: the next
// candidate that exists, or null.
const fallbackSource = () =>
    configChain().find((c) => c !== CONFIG_TARGET && GLib.file_test(c, GLib.FileTest.EXISTS)) ?? null;

// The candidates in order (workspace-theme/config-path.js), with this tree's
// in-tree default ($WORKSPACE_ROOT aware).
const configChain = () => configCandidates(GLib.build_filenamev([ROOT, 'config', 'config.default.json']));

// A config file parsed, or 'corrupt' when it does not read or is not an object.
function parseConfigFile(p) {
    const raw = readFile(p);
    if (raw === null) return 'corrupt';
    try {
        const parsed = JSON.parse(raw);
        return isPlainObject(parsed) ? parsed : 'corrupt';
    } catch (e) {
        return 'corrupt';
    }
}

// The config.json that mutateConfig made and wrote last, as fileIdentity tells it. Null
// when there was one before, or when something else wrote to it in between.
let lastWrite = null;

/**
 * Call before a trial. `written` is for right after the trial's own writes. `made` tells
 * whether config.json is there only because of them: there was none before (`had`), and
 * nothing else wrote to it since. `takeBack` takes such a file away again.
 */
export function noteConfig() {
    const dest = settingsTarget(CONFIG_TARGET);
    const had = dest === null || fileIdentity(dest) !== null;
    let own = null;
    const made = () => own !== null && fileIdentity(dest) === own;
    lastWrite = null; // what Settings wrote before the trial is not the trial's
    return {
        had,
        made,
        written: () => { own = had ? null : lastWrite; },
        takeBack: () => {
            if (made()) GLib.unlink(dest);
        },
    };
}

// REPLACE the whole config document (profile apply): unlike writeConfigPatch,
// keys absent from the new document are gone afterwards — a profile IS the
// complete arrangement.
//
// `build(current)` is called INSIDE the same race guard mutateConfig uses and
// returns the document to write, so a replace that needs to carry anything over
// from the current config (the personal keys) reads it under the guard rather
// than before it. Refuses on a corrupt file and on a detected concurrent write,
// exactly like every other writer.
export function replaceConfig(build) {
    let next = null;
    const ok = mutateConfig((current) => {
        next = build(current);
        return next !== false && next !== null && next !== undefined;
    }, { replaceWith: () => next });
    return ok;
}

// Read-modify-write config.json under a race guard, atomically. `mutate` is
// handed the parsed document and edits it in place; returning false from it
// aborts without writing.
//
// Returns false (without writing) when the existing file is corrupt — never
// clobber the user's config — or when ANOTHER writer (the bar's in-place
// editor, a second settings instance) got in between our read and write: the
// mtime is captured before reading and checked just before writing. On a
// detected race nothing is written; the caller reports and the user retries
// against fresh state.
//
// EVERY caller that needs "read some of the config, then write it back" must go
// through here rather than reading first and calling a write helper afterwards.
// A read taken outside this window is unguarded, and the merge would silently
// drop whatever landed in between — which for a whole-subtree write like
// `bars` or `input` means losing an unrelated edit entirely.
export function mutateConfig(mutate, { replaceWith = null } = {}) {
    try {
        // The file read is the target, or (until it exists) the fallback it is
        // seeded from. Both are pinned by identity: an edit to either between
        // this read and the write below would be lost, and with a fallback
        // the new target would hide it for good.
        // The target is the end of the links: a link to a missing file has no
        // config either.
        const dest = settingsTarget(CONFIG_TARGET);
        if (dest === null) {
            log(`workspace-settings: the links at ${CONFIG_TARGET} lead nowhere. Not writing.`);
            return false;
        }
        const targetBefore = fileIdentity(dest);
        const source = targetBefore === null ? fallbackSource() : CONFIG_TARGET;
        const sourceBefore = source && source !== CONFIG_TARGET ? fileIdentity(source) : null;
        const existing = targetBefore !== null
            ? readConfig()
            : (source ? parseConfigFile(source) : {});
        if (existing === 'corrupt') return false;
        if (mutate(existing) === false) return false;
        const sourceNow = source && source !== CONFIG_TARGET ? fileIdentity(source) : null;
        if (settingsTarget(CONFIG_TARGET) !== dest || fileIdentity(dest) !== targetBefore || sourceNow !== sourceBefore
            || (targetBefore === null && fallbackSource() !== source)) {
            log('workspace-settings: config.json changed under us. Not overwriting, retrying.');
            return false;
        }
        const doc = replaceWith ? replaceWith() : existing;
        writeSettings(dest, `${JSON.stringify(doc, null, 2)}\n`);
        lastWrite = targetBefore === null || targetBefore === lastWrite ? fileIdentity(dest) : null;
        return true;
    } catch (e) {
        logError(e, 'workspace-settings: could not write config.json');
        return false;
    }
}

// Guard a config write that restores the control on failure without
// re-triggering the control's own change callback.
export function saveGuard(ctx, message = 'Could not save config.json. It may be unreadable, unwritable, or changed outside Settings.') {
    let reverting = false;
    const mute = (fn) => {
        reverting = true;
        try {
            fn();
        } finally {
            reverting = false;
        }
    };
    return {
        get reverting() { return reverting; },
        mute,
        check(ok, restore) {
            if (ok) return true;
            mute(() => {
                try {
                    restore();
                } catch (e) {
                    logError(e, 'workspace-settings: could not put a control back');
                }
            });
            if (message) ctx.oops(message);
            return false;
        },
    };
}

// Shallow top-level merge. For a patch whose value is a whole subtree built
// from a PREVIOUS read, use mutateConfig instead — see the note above.
export function writeConfigPatch(patch) {
    return mutateConfig((existing) => {
        Object.assign(existing, patch);
    });
}

// A slider fires value-changed for every step of a drag. Writing config.json
// on each one makes every shell process reload dozens of times a second, so
// slider rows hand their value to this and it calls `fn` once the value has
// rested for `ms`. flush() runs a pending call at once (window close).
export function debounce(fn, ms = 250) {
    let timer = 0;
    let pending = null;
    let has = false;
    const run = () => {
        if (!has) return;
        has = false;
        const v = pending;
        pending = null;
        fn(v);
    };
    return {
        call(v) {
            pending = v;
            has = true;
            if (timer) GLib.source_remove(timer);
            timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
                timer = 0;
                run();
                return GLib.SOURCE_REMOVE;
            });
        },
        flush() {
            if (timer) GLib.source_remove(timer);
            timer = 0;
            run();
        },
    };
}

// --- shell settings (config.json `shell`) -----------------------------------------------

// The document the shell runs on: the first config candidate that exists,
// the same file the bar and the theme read. Until the user config exists that
// is the fallback mutateConfig starts a first write from. Corrupt reads as
// 'corrupt', like readConfig.
export function activeConfig() {
    const p = configChain().find((c) => GLib.file_test(c, GLib.FileTest.EXISTS));
    if (!p) return {};
    return p === CONFIG_TARGET ? readConfig() : parseConfigFile(p);
}

// The `shell` object the session runs on ({} when absent or corrupt).
export function shellConfig() {
    const c = activeConfig();
    const s = c !== 'corrupt' ? c.shell : null;
    return isPlainObject(s) ? s : {};
}

// Merge keys into `shell` inside the race guard. `shell` also holds the accent
// and other pages' keys, so a write must never replace the whole object from
// an earlier read.
export function patchShell(patch) {
    return mutateConfig((cfg) => {
        cfg.shell = mergeShell(cfg.shell, patch);
    });
}

// --- input settings (config.json `input` and `inputDevices`) ----------------------------

// Normalize a raw `input` value into the three device classes, so callers can
// read `.touchpad.tapToClick` without guarding every level.
function normalizeInput(raw) {
    const input = isPlainObject(raw) ? raw : {};
    const cls = (name) => (isPlainObject(input[name]) ? { ...input[name] } : {});
    return { mouse: cls('mouse'), touchpad: cls('touchpad'), keyboard: cls('keyboard') };
}

// The same for `inputDevices`, what the user set for single models:
// { mouse: { 'vendor:product': { … } }, touchpad: { … } }.
function normalizeModels(raw) {
    const section = isPlainObject(raw) ? raw : {};
    const cls = (name) => Object.fromEntries(Object.entries(isPlainObject(section[name]) ? section[name] : {})
        .filter(([, own]) => isPlainObject(own)).map(([id, own]) => [id, { ...own }]));
    return { mouse: cls('mouse'), touchpad: cls('touchpad') };
}

// The `input` section of the config in use (activeConfig: the user file, or
// the system or in-tree one until it exists, as the Core reads it), and
// `inputDevices` as `models`. A corrupt file reads as empty (the caller's write
// will refuse anyway).
export function inputConfig() {
    const cfg = activeConfig();
    const from = cfg === 'corrupt' ? {} : cfg;
    return { ...normalizeInput(from.input), models: normalizeModels(from.inputDevices) };
}

// Set one key of one device class, or of one `model` in it, and tell the Core.
// The read and the write happen INSIDE mutateConfig's race guard: a section is
// written as a whole subtree, so a stale read would drop a setting another page
// (or another settings window) saved a moment earlier.
export function setInputOption(cls, key, value, model = null) {
    const ok = mutateConfig((cfg) => {
        if (model !== null) {
            const models = normalizeModels(cfg.inputDevices);
            models[cls][model] = { ...models[cls][model], [key]: value };
            cfg.inputDevices = pruneEmpty(models);
            return;
        }
        const input = normalizeInput(cfg.input);
        input[cls] = { ...input[cls], [key]: value };
        cfg.input = pruneEmpty(input);
    });
    if (ok) reloadInput();
    return ok;
}

// Forget every key of the named device classes and of the models in them, keeping
// the others ("Reset to hardware defaults", which must not touch key repeat), or
// only those of one `model`. The Core reads an absent key as "restore this device's
// own default", so removing the keys is what actually resets the hardware.
export function clearInputOptions(classes, model = null) {
    const ok = mutateConfig((cfg) => {
        const input = normalizeInput(cfg.input);
        const models = normalizeModels(cfg.inputDevices);
        for (const cls of classes) {
            if (model !== null) {
                delete models[cls][model];
            } else {
                input[cls] = {};
                models[cls] = {};
            }
        }
        cfg.input = pruneEmpty(input);
        cfg.inputDevices = pruneEmpty(models);
    });
    if (ok) reloadInput();
    return ok;
}

// Don't persist empty objects: an unset key means "this device's own default", so
// `"touchpad": {}` is pure noise in a file people hand-edit.
function pruneEmpty(section) {
    for (const [name, value] of Object.entries(section)) {
        if (isPlainObject(value) && pruneEmpty(value) === undefined) delete section[name];
    }
    return Object.keys(section).length ? section : undefined;
}

// The settings the hardware is ACTUALLY using, straight from the compositor —
// which reads them back off libinput, so they reflect each device's real
// defaults rather than a guess. Resolves null when the Core isn't reachable
// (a nested dev session, or a Core older than this method).
export function inputState() {
    return new Promise((resolve) => {
        try {
            Gio.DBus.session.call(
                'org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1',
                'GetInputState', null, new GLib.VariantType('(s)'),
                Gio.DBusCallFlags.NONE, 2000, null,
                (bus, res) => {
                    try {
                        const [json] = bus.call_finish(res).deep_unpack();
                        const parsed = JSON.parse(json);
                        // Resolve null unless BOTH device classes are present in
                        // the payload: callers read `state.mouse.present`, and a
                        // partial answer (an older Core, a state published before
                        // the first device) would fault there instead of falling
                        // back cleanly.
                        const usable = parsed && typeof parsed === 'object'
                            && parsed.mouse && typeof parsed.mouse === 'object'
                            && parsed.touchpad && typeof parsed.touchpad === 'object';
                        resolve(usable ? parsed : null);
                    } catch (e) {
                        resolve(null);
                    }
                });
        } catch (e) {
            resolve(null);
        }
    });
}

// Run `onChange` when a mouse or touchpad comes or goes. Returns the way to stop.
export function watchInputDevices(onChange) {
    try {
        const bus = Gio.DBus.session;
        const id = bus.signal_subscribe('org.workspacedesktop.Core', 'org.workspacedesktop.Core1',
            'InputDevicesChanged', '/org/workspacedesktop/Core', null, Gio.DBusSignalFlags.NONE, () => onChange());
        return () => bus.signal_unsubscribe(id);
    } catch (e) {
        return () => {}; // no bus: a nested dev session
    }
}

// Ask the compositor to re-read and re-apply the input section. Fire-and-forget:
// the file on disk is the source of truth, so a Core that isn't up yet (or a
// nested dev session) just picks the settings up at its next start.
function reloadInput() {
    try {
        Gio.DBus.session.call(
            'org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1',
            'ReloadInput', null, null, Gio.DBusCallFlags.NONE, 2000, null,
            (bus, res) => {
                try { bus.call_finish(res); } catch (e) {
                    log(`workspace-settings: Core1.ReloadInput failed (${e.message}); settings apply at next start`);
                }
            });
    } catch (e) {
        logError(e, 'workspace-settings: could not reach the compositor to reload input settings');
    }
}

// --- app icons --------------------------------------------------------------------------

const FALLBACK_APP_ICON = 'application-x-executable-symbolic';

function resolveAppGIcon(iconOrStr, img) {
    let gicon = null;
    if (typeof iconOrStr === 'string') {
        const trimmed = iconOrStr.trim();
        if (!trimmed) return null;
        if (trimmed.startsWith('/')) {
            if (!iconFileUsable(trimmed)) return null;
            return Gio.FileIcon.new(Gio.File.new_for_path(trimmed));
        }
        const base = trimmed.replace(/\.(png|svg|xpm)$/i, '');
        gicon = Gio.ThemedIcon.new_with_default_fallbacks(base);
    } else if (iconOrStr instanceof Gio.FileIcon) {
        const path = iconOrStr.get_file()?.get_path();
        return path && iconFileUsable(path) ? iconOrStr : null;
    } else if (iconOrStr instanceof Gio.Icon) {
        gicon = iconOrStr;
    } else {
        return null;
    }
    const display = img.get_display();
    const theme = display ? Gtk.IconTheme.get_for_display(display) : null;
    if (!theme) return gicon;
    if (!theme.has_gicon(gicon)) return null;
    // A name can stand for a file of the user's own theme folder. Nothing is decoded here.
    const px = img.get_pixel_size() > 0 ? img.get_pixel_size() : 32;
    const path = theme.lookup_by_gicon(gicon, px, img.get_scale_factor(), img.get_direction(), 0)?.get_file()?.get_path();
    return !path || iconFileUsable(path) ? gicon : null;
}

// Set an app icon onto a Gtk.Image from a Gio.Icon, themed icon name, or file
// path. Falls back to a generic executable icon when the icon is missing.
export function setAppIcon(img, iconOrStr) {
    const gicon = resolveAppGIcon(iconOrStr, img);
    if (gicon) img.set_from_gicon(gicon);
    else img.set_from_icon_name(FALLBACK_APP_ICON);
}
