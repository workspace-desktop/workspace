// Shared widget toolkit for the-settings pages — the GNOME-settings look
// (boxed row groups, labelled control rows, placeholder banners) built from
// plain GTK4 + the app stylesheet (style.css). Every page composes these so
// the whole app reads as one design.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk?version=4.0';
import Gio from 'gi://Gio';

import { mergeShell } from '../../the-theme/translucency.js';
import { configCandidates, userConfigPath } from '../../the-theme/config-path.js';
export { watchBlurActive } from '../../the-theme/theme.js';

export const readFile = (path) => {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? new TextDecoder().decode(bytes) : null;
    } catch (e) {
        return null;
    }
};

// Run a command asynchronously; resolves { ok, stdout, stderr }. Never
// rejects — a missing binary resolves { ok: false } so pages degrade to
// their fallback instead of breaking.
//
// ALWAYS runs in the C locale. Every caller parses machine output —
// nmcli's `activated`, bluetoothctl's `Powered: yes`, localectl's
// `X11 Layout:` — and all of those are translated strings. Under a German
// session an active VPN read as not-connected, so its button offered to
// connect an already-connected profile.
//
// `timeoutMs` (0 = wait forever) force-kills the child and resolves
// { ok: false, timedOut: true }. Not optional for anything mutating:
// `bluetoothctl connect` on a device that is merely off never returns on its
// own, and a page that gates a `busy` flag on the result wedges permanently.
// Deadlines for the two kinds of command a settings page runs. READ is for
// status queries, which should be instant and are safe to abandon. MUTATE is for
// anything that changes the system and may legitimately take a while (a Wi-Fi
// association, a VPN handshake).
export const READ_TIMEOUT_MS = 8_000;
export const MUTATE_TIMEOUT_MS = 30_000;
// A polkit-gated command blocks until a HUMAN answers the authorization prompt.
// Anything shorter than this would kill a legitimate password entry mid-typing.
export const PRIVILEGED_TIMEOUT_MS = 180_000;

export const runCmd = (argv, { timeoutMs = 0, env = null } = {}) => new Promise((resolve) => {
    let done = false;
    let timer = 0;
    const finish = (result) => {
        if (done) return;
        done = true;
        if (timer) GLib.source_remove(timer);
        timer = 0;
        resolve(result);
    };
    try {
        const launcher = new Gio.SubprocessLauncher({
            flags: Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE,
        });
        launcher.setenv('LC_ALL', 'C', true);
        launcher.setenv('LANGUAGE', 'C', true); // GNU gettext consults this FIRST
        // Per-call environment, for tools whose input is an env var rather than
        // an argument (the-resolver reads $THESHELL_RESOLVER_CONFIG).
        for (const [key, value] of Object.entries(env || {})) launcher.setenv(key, value, true);
        const proc = launcher.spawnv(argv);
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
        proc.communicate_utf8_async(null, null, (p, res) => {
            try {
                const [, stdout, stderr] = p.communicate_utf8_finish(res);
                finish({ ok: p.get_successful(), stdout: stdout || '', stderr: stderr || '' });
            } catch (e) {
                finish({ ok: false, stdout: '', stderr: `${e.message}` });
            }
        });
    } catch (e) {
        finish({ ok: false, stdout: '', stderr: `${e.message}` });
    }
});

// `runCmd` with a body written to the child's stdin.
//
// Separate from runCmd because it needs STDIN_PIPE, and because the only caller
// is handing a privileged helper a config: passing it through the pipe rather
// than a temp file means the bytes never exist anywhere another local process
// could read or swap them between our write and the helper's read.
export const runCmdWithInput = (argv, input, { timeoutMs = 0, env = null } = {}) =>
    new Promise((resolve) => {
        let done = false;
        let timer = 0;
        const finish = (result) => {
            if (done) return;
            done = true;
            if (timer) GLib.source_remove(timer);
            timer = 0;
            resolve(result);
        };
        try {
            const launcher = new Gio.SubprocessLauncher({
                flags: Gio.SubprocessFlags.STDIN_PIPE
                    | Gio.SubprocessFlags.STDOUT_PIPE
                    | Gio.SubprocessFlags.STDERR_PIPE,
            });
            launcher.setenv('LC_ALL', 'C', true);
            launcher.setenv('LANGUAGE', 'C', true);
            for (const [key, value] of Object.entries(env || {})) launcher.setenv(key, value, true);
            const proc = launcher.spawnv(argv);
            if (timeoutMs > 0) {
                timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeoutMs, () => {
                    timer = 0;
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
        }
    });

// --- page scaffolding -------------------------------------------------------------------

// The widest a page's content gets. Every page fills up to this, so titles and
// cards start at the same place on every page.
export const PAGE_MAX_WIDTH = 680;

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
export function page(title, subtitle = null) {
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
    box.append(t);
    if (subtitle) box.append(dim(subtitle));

    const scroller = new Gtk.ScrolledWindow({ hexpand: true, vexpand: true });
    scroller.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    // The clamp counts the box's 32 px margins on each side, so it gets
    // PAGE_MAX_WIDTH + 64 and the content itself is up to PAGE_MAX_WIDTH wide.
    scroller.set_child(clamp(box, PAGE_MAX_WIDTH + 64));
    return { widget: scroller, box };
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
export function group(title, rows = []) {
    const wrap = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, margin_top: 8 });
    if (title) {
        const t = new Gtk.Label({ label: title, xalign: 0 });
        t.add_css_class('settings-group-title');
        wrap.append(t);
    }
    const card = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    card.add_css_class('settings-card');
    for (const r of rows) addRow(card, r);
    wrap.append(card);
    wrap._card = card;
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

export function clearCard(card) {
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

export function switchRow(title, subtitle, active, onToggle) {
    const sw = new Gtk.Switch({ active });
    sw.connect('notify::active', () => onToggle(sw.get_active(), sw));
    const r = row(title, subtitle, sw);
    r._switch = sw;
    return r;
}

export function comboRow(title, subtitle, options, selectedIdx, onPick) {
    const dd = Gtk.DropDown.new_from_strings(options);
    dd.set_selected(Math.max(0, selectedIdx));
    let ready = false;
    dd.connect('notify::selected', () => { if (ready) onPick(dd.get_selected(), dd); });
    ready = true;
    const r = row(title, subtitle, dd);
    r._dropdown = dd;
    return r;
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

// A "Planned" pill for controls that exist in the design but aren't wired yet.
export function plannedBadge(text = 'Planned') {
    const l = new Gtk.Label({ label: text });
    l.add_css_class('settings-badge');
    l.valign = Gtk.Align.CENTER;
    return l;
}

// A full "this isn't available here" section: styled, not sad. Used for STATES
// — no battery, no Bluetooth adapter, no notification service — so it carries
// no "Planned" badge. Nothing is coming; the hardware or service simply isn't
// there. (`plannedRow` is the one that badges a roadmap item.)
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

// A disabled preview control row: shows the intended UI, wired to nothing.
export function plannedRow(title, subtitle, control) {
    control.sensitive = false;
    // A preview switch stays off: an "on" switch for a feature that does not
    // exist yet reads as a setting that is already active.
    if (control instanceof Gtk.Switch) control.set_active(false);
    control.add_css_class('settings-planned');
    const h = row(title, subtitle, control);
    const badge = plannedBadge();
    // badge sits between the text and the disabled control
    const kids = [];
    let c = h.get_first_child();
    while (c) { kids.push(c); c = c.get_next_sibling(); }
    h.insert_child_after(badge, kids[0]);
    return h;
}

// --- shared config plumbing (config.json, same contract as the-bar) ---------------------

const CONFIG_TARGET = userConfigPath();

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
export const ROOT = GLib.getenv('THESHELL_ROOT') || GLib.build_filenamev([SELF_DIR, '..', '..']);
export const configTarget = () => CONFIG_TARGET;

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
// next candidate that exists (the XDG user config when $THESHELL_CONFIG names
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

// The candidates in order (the-theme/config-path.js), with this tree's
// in-tree default ($THESHELL_ROOT aware).
const configChain = () => configCandidates(GLib.build_filenamev([ROOT, 'config', 'config.default.json']));

// A config file parsed, or 'corrupt' when it does not read or is not an object.
function parseConfigFile(p) {
    const raw = readFile(p);
    if (raw === null) return 'corrupt';
    try {
        const parsed = JSON.parse(raw);
        return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : 'corrupt';
    } catch (e) {
        return 'corrupt';
    }
}

// Which file is there at `path` and in what state: inode, mtime and size,
// or null when it is absent. A rename over it (every atomic save) changes
// the inode even within one mtime tick.
const fileIdentity = (path) => {
    try {
        const info = Gio.File.new_for_path(path).query_info(
            'unix::inode,time::modified,time::modified-usec,standard::size', Gio.FileQueryInfoFlags.NONE, null);
        return [info.get_attribute_uint64('unix::inode'), info.get_attribute_uint64('time::modified'),
            info.get_attribute_uint32('time::modified-usec'), info.get_size()].join(':');
    } catch (e) {
        return null; // absent file
    }
};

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
        const targetBefore = fileIdentity(CONFIG_TARGET);
        const source = targetBefore === null ? fallbackSource() : CONFIG_TARGET;
        const sourceBefore = source && source !== CONFIG_TARGET ? fileIdentity(source) : null;
        const existing = targetBefore !== null
            ? readConfig()
            : (source ? parseConfigFile(source) : {});
        if (existing === 'corrupt') return false;
        if (mutate(existing) === false) return false;
        const sourceNow = source && source !== CONFIG_TARGET ? fileIdentity(source) : null;
        if (fileIdentity(CONFIG_TARGET) !== targetBefore || sourceNow !== sourceBefore
            || (targetBefore === null && fallbackSource() !== source)) {
            log('the-settings: config.json changed under us. Not overwriting, retrying.');
            return false;
        }
        const doc = replaceWith ? replaceWith() : existing;
        GLib.mkdir_with_parents(GLib.path_get_dirname(CONFIG_TARGET), 0o755);
        GLib.file_set_contents(CONFIG_TARGET, `${JSON.stringify(doc, null, 2)}\n`);
        return true;
    } catch (e) {
        logError(e, 'the-settings: could not write config.json');
        return false;
    }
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
    return s && typeof s === 'object' && !Array.isArray(s) ? s : {};
}

// Merge keys into `shell` inside the race guard. `shell` also holds the accent
// and other pages' keys, so a write must never replace the whole object from
// an earlier read.
export function patchShell(patch) {
    return mutateConfig((cfg) => {
        cfg.shell = mergeShell(cfg.shell, patch);
    });
}

// --- input settings (config.json `input`) -----------------------------------------------

// Normalize a raw `input` value into the three device classes, so callers can
// read `.touchpad.tapToClick` without guarding every level.
function normalizeInput(raw) {
    const input = (raw && typeof raw === 'object' && !Array.isArray(raw)) ? raw : {};
    const cls = (name) => (input[name] && typeof input[name] === 'object' && !Array.isArray(input[name])
        ? { ...input[name] } : {});
    return { mouse: cls('mouse'), touchpad: cls('touchpad'), keyboard: cls('keyboard') };
}

// The `input` section of the config in use (activeConfig: the user file, or
// the system or in-tree one until it exists, as the Core reads it). A
// corrupt file reads as empty (the caller's write will refuse anyway).
export function inputConfig() {
    const cfg = activeConfig();
    return normalizeInput(cfg === 'corrupt' ? {} : cfg.input);
}

// Set one key of one device class and tell the Core. The read and the write
// happen INSIDE mutateConfig's race guard: `input` is written as a whole
// subtree, so a stale read would drop a setting another page (or another
// settings window) saved a moment earlier.
export function setInputOption(cls, key, value) {
    const ok = mutateConfig((cfg) => {
        const input = normalizeInput(cfg.input);
        input[cls] = { ...input[cls], [key]: value };
        cfg.input = pruneInput(input);
    });
    if (ok) reloadInput();
    return ok;
}

// Forget every key of the named device classes, keeping the others ("Reset to
// hardware defaults", which must not touch key repeat). The Core reads an
// absent key as "restore this device's own default", so removing the keys is
// what actually resets the hardware.
export function clearInputOptions(classes) {
    const ok = mutateConfig((cfg) => {
        const input = normalizeInput(cfg.input);
        for (const cls of classes) input[cls] = {};
        cfg.input = pruneInput(input);
    });
    if (ok) reloadInput();
    return ok;
}

// Don't persist empty device classes: an unset key means "this device's own
// default", so `"touchpad": {}` is pure noise in a file people hand-edit.
function pruneInput(input) {
    for (const name of Object.keys(input)) {
        if (!Object.keys(input[name]).length) delete input[name];
    }
    return Object.keys(input).length ? input : undefined;
}

// The settings the hardware is ACTUALLY using, straight from the compositor —
// which reads them back off libinput, so they reflect each device's real
// defaults rather than a guess. Resolves null when the Core isn't reachable
// (a nested dev session, or a Core older than this method).
export function inputState() {
    return new Promise((resolve) => {
        try {
            Gio.DBus.session.call(
                'org.theshell.Core', '/org/theshell/Core', 'org.theshell.Core1',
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

// Ask the compositor to re-read and re-apply the input section. Fire-and-forget:
// the file on disk is the source of truth, so a Core that isn't up yet (or a
// nested dev session) just picks the settings up at its next start.
export function reloadInput() {
    try {
        Gio.DBus.session.call(
            'org.theshell.Core', '/org/theshell/Core', 'org.theshell.Core1',
            'ReloadInput', null, null, Gio.DBusCallFlags.NONE, 2000, null,
            (bus, res) => {
                try { bus.call_finish(res); } catch (e) {
                    log(`the-settings: Core1.ReloadInput failed (${e.message}); settings apply at next start`);
                }
            });
    } catch (e) {
        logError(e, 'the-settings: could not reach the compositor to reload input settings');
    }
}
