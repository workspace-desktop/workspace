// The desktop as the lessons see it: one plain state object, kept up to date by
// the Core's signals while a lesson runs. Nothing here polls, and stop() ends
// every subscription.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { ACCENT_MARK, accentIsThemes, shellForTheme } from '../workspace-theme/accent.js';
import { bundledThemeFile, THEME_ACCENTS } from '../workspace-theme/bundled.js';
import { modeOf, resolveConfigPath, settingsTarget, watchConfig, watchPaths } from '../workspace-theme/config-path.js';
import { patchNightLight } from '../workspace-theme/night-light-io.js';
import { parseState as parseNightLight } from '../workspace-theme/night-light.js';
import { noted, owed } from './state.js';

const CORE = 'org.workspacedesktop.Core';
const PROPS = 'org.freedesktop.DBus.Properties';
const NOTIFY = ['org.freedesktop.Notifications', '/org/freedesktop/Notifications', 'org.freedesktop.Notifications'];
const ROOT = GLib.getenv('WORKSPACE_ROOT') ||
    GLib.build_filenamev([GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path()), '..']);
const THEME = GLib.getenv('WORKSPACE_THEME') || GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'theme.css']);
const PID = Number(GLib.path_get_basename(GLib.file_read_link('/proc/self')));
const path = (name) => `/org/workspacedesktop/${name}`;

const readText = (p) => {
    try {
        return new TextDecoder().decode(GLib.file_get_contents(p)[1]);
    } catch (e) {
        return null;
    }
};

/**
 * The accent in `shell` as the tour notes it, null for none. A color that a theme brought
 * is a list with the user's own color as the second part (see accent.js).
 */
export const accentNote = (shell) => (accentIsThemes(shell)
    ? JSON.stringify([shell.accent, shell[ACCENT_MARK].previous || null]) : shell?.accent ?? null);

/** `shell` with the accent of such a note, or null for a damaged note. */
export function withAccent(shell, note, back = false) {
    const { accent, [ACCENT_MARK]: mark, ...rest } = shell ?? {};
    if (note == null) return rest;
    if (typeof note !== 'string') return null;
    // Older tours replaced just the color. Undoing their temporary pick
    // can restore the theme record they left behind.
    if (!note.startsWith('[')) {
        if (back && mark?.value === note && accent !== note) return { ...shell, accent: note };
        return { ...rest, accent: note };
    }
    let pair;
    try { pair = JSON.parse(note); } catch { return null; }
    if (!Array.isArray(pair) || pair.length !== 2) return null;
    const [value, previous] = pair;
    if (typeof value !== 'string' || !value || (previous !== null && (typeof previous !== 'string' || !previous))) return null;
    return { ...rest, accent: value, [ACCENT_MARK]: { value, previous } };
}

export function readConfig() {
    const p = resolveConfigPath();
    try {
        const doc = JSON.parse(p ? readText(p) : '{}');
        return doc && typeof doc === 'object' && !Array.isArray(doc) ? doc : {};
    } catch (e) {
        return {};
    }
}

export function call(name, method, args = null, dest = CORE) {
    return new Promise((resolve, reject) => {
        Gio.DBus.session.call(dest, path(name), `org.workspacedesktop.${name}1`, method, args, null,
            Gio.DBusCallFlags.NO_AUTO_START, 4000, null, (c, res) => {
                try {
                    resolve(c.call_finish(res));
                } catch (e) {
                    reject(e);
                }
            });
    });
}

function get(name, prop) {
    return new Promise((resolve) => {
        Gio.DBus.session.call(CORE, path(name), PROPS, 'Get', new GLib.Variant('(ss)', [`org.workspacedesktop.${name}1`, prop]), null,
            Gio.DBusCallFlags.NO_AUTO_START, 4000, null, (c, res) => {
                try {
                    resolve(c.call_finish(res).recursiveUnpack()[0]);
                } catch (e) {
                    resolve(null);
                }
            });
    });
}

/**
 * Replace a small file in one step. It is not flushed to the disk: a busy one
 * holds that up for seconds, and the screen with it. A crash of the tour loses
 * nothing that way. Without a `mode` the file keeps the one it has.
 */
export function writeText(path, text, mode = null) {
    const next = `${path}.tour-next`;
    const keep = mode ?? modeOf(path);
    GLib.file_set_contents_full(next, text, GLib.FileSetContentsFlags.NONE, keep ?? 0o644);
    if (keep !== null) GLib.chmod(next, keep); // the umask may have taken bits off
    if (GLib.rename(next, path) !== 0) throw new Error(`${path} could not be replaced`);
    return true;
}

export class World {
    constructor(onChange, onFlag) {
        // note(key, value) hears of a setting before it changes. False keeps it as it is.
        Object.assign(this, { onChange, onFlag, note: null, subs: [], watches: [], running: false, turn: 0, letterId: 0, reading: null, again: false });
        this.iface = null;
        try {
            this.iface = new Gio.Settings({ schema_id: 'org.gnome.desktop.interface' });
        } catch (e) { /* no schema: light and dark stay as they are */ }
        this.state = {
            overview: 0, active: 0, count: 1, layouts: [], windows: [], panels: [], nightLight: {},
            accent: null, theme: '', dark: false, config: {}, lastSample: null,
        };
        this.readLook();
    }

    readLook() {
        const config = readConfig();
        this.patch({ config, accent: config.shell?.accent ?? null, theme: readText(THEME) ?? '', dark: this.iface?.get_string('color-scheme') === 'prefer-dark' });
    }

    patch(next) {
        this.state = { ...this.state, ...next };
        if (this.running) this.onChange(this.state);
    }

    sub(dest, iface, member, objPath, fn) {
        this.subs.push(Gio.DBus.session.signal_subscribe(dest, iface, member, objPath, null, Gio.DBusSignalFlags.NONE,
            (_c, _s, _p, _i, _m, params) => {
                try {
                    fn(params.recursiveUnpack());
                } catch (e) {
                    logError(e, `tour: ${member}`);
                }
            }));
    }

    /** Follow the desktop. Resolves once the first state is complete. */
    async start() {
        this.stop();
        const { turn } = this;
        this.sub(CORE, 'org.workspacedesktop.Overview1', 'StateChanged', path('Overview'), ([overview]) => this.patch({ overview }));
        this.sub(CORE, 'org.workspacedesktop.Workspaces1', 'ActiveChanged', path('Workspaces'), ([active]) => { this.patch({ active }); this.windows(); });
        this.sub(CORE, 'org.workspacedesktop.Workspaces1', 'WorkspacesChanged', path('Workspaces'), ([count]) => this.patch({ count }));
        this.sub(CORE, 'org.workspacedesktop.Workspaces1', 'LayoutsChanged', path('Workspaces'), ([json]) => this.patch({ layouts: list(json) }));
        this.sub(CORE, 'org.workspacedesktop.Windows1', null, path('Windows'), () => this.windows());
        this.sub(CORE, PROPS, 'PropertiesChanged', path('Core'), ([, changed]) => {
            if (changed.Panels) this.patch({ panels: changed.Panels });
            if (changed.NightLight) this.patch({ nightLight: parseNightLight(changed.NightLight) ?? {} });
        });
        this.sub(NOTIFY[0], NOTIFY[2], 'ActionInvoked', NOTIFY[1], ([id]) => this.letter(id, true));
        this.sub(NOTIFY[0], NOTIFY[2], 'NotificationClosed', NOTIFY[1], ([id]) => this.letter(id, false));
        this.watches = [watchConfig(() => this.readLook()), watchPaths(() => [THEME], () => this.readLook())];
        if (this.iface) this.schemeSub = this.iface.connect('changed::color-scheme', () => this.readLook());
        const [overview, active, count, layouts, panels, night] = await Promise.all([
            get('Overview', 'State'), get('Workspaces', 'ActiveWorkspace'), get('Workspaces', 'WorkspaceCount'),
            get('Workspaces', 'Layouts'), get('Core', 'Panels'), get('Core', 'NightLight')]);
        await this.windows();
        if (turn !== this.turn) return false;
        this.readLook();
        this.patch({ overview: overview ?? 0, active: active ?? 0, count: count ?? 1, layouts: list(layouts), panels: panels ?? [], nightLight: parseNightLight(night) ?? {} });
        this.running = true;
        return active !== null;
    }

    stop() {
        this.running = false;
        this.turn++;
        for (const id of this.subs.splice(0)) Gio.DBus.session.signal_unsubscribe(id);
        for (const w of this.watches.splice(0)) w.cancel();
        if (this.schemeSub) this.iface.disconnect(this.schemeSub);
        this.schemeSub = 0;
        this.shots?.cancel();
        this.shots = null;
        this.closeLetter();
    }

    /** The layouts and the windows, also before start(). Null when the Core does not answer. */
    async workspaces() {
        const [layouts, all] = await Promise.all([get('Workspaces', 'Layouts'), get('Windows', 'Windows')]);
        return layouts === null || !all ? null : { layouts: list(layouts), windows: all };
    }

    /**
     * Wait until workspace `ws` has the layout `mode`: the Core answers before it has done
     * it. False when it does not answer any more, or after a second.
     */
    async arranged(ws, mode) {
        for (let i = 0; ; i++) {
            const now = await this.workspaces();
            if (now?.layouts[ws] === mode) return true;
            if (!now || i === 20) return false;
            await new Promise((done) => { GLib.timeout_add(GLib.PRIORITY_DEFAULT, 50, () => { done(); return GLib.SOURCE_REMOVE; }); });
        }
    }

    /** Read the list again. Signals that arrive meanwhile lead to one more read, and everybody waits for that. */
    windows() {
        this.again = true;
        this.reading ??= this.readWindows();
        return this.reading;
    }

    async readWindows() {
        try {
            do {
                this.again = false;
                const all = await get('Windows', 'Windows');
                if (!all) break;
                const windows = all.map((w) => {
                    const [x, y, width, height] = w.geometry ?? [0, 0, 0, 0];
                    return { ...w, sample: w.pid === PID, states: w.states ?? [], geometry: { x, y, width, height } };
                });
                const front = windows.find((w) => w.sample && w.focused);
                this.patch({ windows, lastSample: front?.title ?? this.state.lastSample });
            } while (this.again);
        } finally {
            this.reading = null;
        }
    }

    find(title) {
        return this.state.windows.find((w) => w.sample && w.title === title) ?? null;
    }

    /** An empty workspace to practise on: this one, or the nearest free one. Null when all are in use. */
    emptyWorkspace() {
        const { active, count, windows } = this.state;
        const used = new Set(windows.filter((w) => !w.states.includes('minimized')).map((w) => w.workspace));
        const all = Array.from({ length: count }, (_, i) => i).filter((i) => !used.has(i));
        return all.sort((a, b) => Math.abs(a - active) - Math.abs(b - active))[0] ?? null;
    }

    activate(ws) { return call('Workspaces', 'Activate', new GLib.Variant('(u)', [ws])); }

    setLayout(ws, mode) { return call('Workspaces', 'SetLayout', new GLib.Variant('(us)', [ws, mode])); }

    overview(state) { return call('Overview', 'SetState', new GLib.Variant('(ub)', [state, true])); }

    /** Open the tour's windows on `output`. */
    noteLaunch(output) { return call('Core', 'NoteLaunch', new GLib.Variant('(us)', [PID, output])); }

    async setState(title, state, on) {
        const w = this.find(title);
        if (w) await call('Windows', 'SetState', new GLib.Variant('(usb)', [w.id, state, on]));
    }

    async focus(title) {
        const w = this.find(title);
        if (!w) return;
        if (this.state.overview) await this.overview(0);
        await call('Windows', 'Activate', new GLib.Variant('(uu)', [w.id, 0]));
    }

    /** What "Show me" does, see lessons.js. */
    async show([what, ...a]) {
        const s = this.state;
        switch (what) {
        case 'overview': return this.overview(a[0]);
        case 'focus': return this.focus(a[0]);
        case 'state': return this.setState(...a);
        case 'layout': {
            // Only where nothing but the practice windows is, wherever the person is now.
            const fit = s.windows.filter((w) => w.sample && s.windows.every((o) => o.sample || o.workspace !== w.workspace));
            // The person may have moved one of them. The workspace of the note counts as long as one is there.
            const home = s.windows.find((w) => w.sample && w.workspace === this.practice?.());
            const at = home ? fit.find((w) => w.workspace === home.workspace) : fit[0];
            if (!at) throw new Error('no workspace with only practice windows');
            if (this.noteLayout?.(at.workspace, a[0]) === false) throw new Error('the layout could not be noted');
            // Leaving an empty workspace gives those after it new numbers, so arrange before going there.
            const done = await this.setLayout(at.workspace, a[0]);
            if (at.workspace !== s.active) await this.activate(at.workspace);
            return done;
        }
        case 'screenshot': return call('Core', 'OpenScreenshotUI');
        case 'nightLight': return this.change('nightLight', !s.nightLight.enabled);
        case 'other': return this.focus(s.windows.find((w) => w.sample && w.title !== s.lastSample)?.title);
        case 'full': return this.setState(s.lastSample ?? 'Notes', 'fullscreen', a[0]);
        case 'send': {
            const w = this.find(a[0]);
            return w && call('Windows', 'MoveToWorkspace', new GLib.Variant('(uu)', [w.id, w.workspace + a[1]]));
        }
        case 'letter': return this.letter(this.letterId, true);
        default: return null;
        }
    }

    // --- settings the person changes from the card ------------------------------

    /** The value of `key` now, as change() takes it. */
    value(key) {
        const c = readConfig();
        return {
            accent: () => accentNote(c.shell),
            nightLight: () => c.nightLight?.enabled === true,
            theme: () => readText(THEME) ?? '',
            scheme: () => this.iface?.get_string('color-scheme') ?? 'default',
        }[key]();
    }

    /** Save both colors before another preview can replace an older tour's theme record. */
    notes(undo, keys) {
        const shell = keys.includes('accent') ? readConfig().shell : null;
        const next = noted(undo, keys, k => k === 'accent' ? accentNote(shell) : this.value(k));
        if (shell && next.accent?.left) {
            const original = withAccent(shell, next.accent.was, true);
            if (original) next.accent.was = accentNote(original);
        }
        return next;
    }

    /** `back` puts a noted value back. A theme then leaves the accent alone, which has its own note. */
    async change(key, value, { back = false, accentUndo = null } = {}) {
        if (key === 'theme' && typeof value !== 'string') return false;
        if (key === 'accent' && !withAccent(null, value)) return false;
        if (this.note?.(key, value) === false) return false;
        if (key === 'nightLight') return patchNightLight({ enabled: value });
        if (key === 'scheme') {
            const ok = this.iface?.set_string('color-scheme', value) ?? false;
            // The tour may end right after this, and the write is still on its way.
            Gio.Settings.sync();
            return ok;
        }
        if (key === 'theme') {
            const writeTheme = () => {
                const dest = settingsTarget(THEME);
                if (dest === null) throw new Error(`the links at ${THEME} lead nowhere`);
                GLib.mkdir_with_parents(GLib.path_get_dirname(dest), 0o755);
                return writeText(dest, value);
            };
            if (back) return writeTheme();
            // The accent comes with the theme, as in Settings > Appearance.
            const { shell } = readConfig();
            const before = accentNote(shell);
            // A failed undo can leave a preview color on screen. Remember the
            // person's own color, but still compare writes with the live one.
            const pending = accentUndo?.left && owed(accentUndo, before, false);
            const original = pending ? withAccent(shell, accentUndo.was, true) : shell;
            if (pending && !original) return false;
            const file = bundledThemeFile(value, (t) => GLib.compute_checksum_for_string(GLib.ChecksumType.SHA256, t, -1));
            const after = accentNote(shellForTheme(original, THEME_ACCENTS[file] ?? null));
            if ((after !== before || pending) && this.note?.('accent', after) === false) return false;
            const { mutateConfig } = await import('../workspace-settings/lib/widgets.js');
            // Somebody may pick another color in the meantime. That one stays.
            const swap = (from, to) => from === to || mutateConfig((cfg) => {
                if (accentNote(cfg.shell) !== from) return false;
                const next = withAccent(cfg.shell, to);
                if (!next) return false;
                // A failed theme write must also put back an older tour's stale record.
                if (to === before && shell?.[ACCENT_MARK]) next[ACCENT_MARK] = shell[ACCENT_MARK];
                cfg.shell = next;
                return true;
            });
            if (!swap(before, after)) return false;
            try {
                return writeTheme();
            } catch (e) {
                swap(after, before);
                throw e;
            }
        }
        const { mutateConfig } = await import('../workspace-settings/lib/widgets.js');
        return mutateConfig((cfg) => {
            const next = withAccent(cfg.shell, value, back);
            if (!next) return false;
            cfg.shell = next;
            return true;
        });
    }

    /** True when the Core draws without a real graphics card and wants little motion. */
    async slowGraphics() { return await get('Core', 'ReducedAnimations') === true; }

    themeSource(file) { return file ? readText(GLib.build_filenamev([ROOT, file])) : ''; }

    // --- the letter --------------------------------------------------------------

    sendLetter(summary, body, action) {
        const { turn } = this;
        Gio.DBus.session.call(...NOTIFY, 'Notify',
            new GLib.Variant('(susssasa{sv}i)', ['Workspace tour', 0, 'mail-unread-symbolic', summary, body, ['default', action, 'open', action], {}, 20000]),
            null, Gio.DBusCallFlags.NONE, 4000, null, (c, res) => {
                try {
                    const [id] = c.call_finish(res).recursiveUnpack();
                    // The person has left the room in the meantime, and may be in the next one.
                    if (turn !== this.turn) this.closeLetter(id);
                    else this.letterId = id;
                } catch (e) {
                    if (turn !== this.turn) return;
                    this.letterId = 0;
                    this.onFlag('letter-lost');
                }
            });
    }

    letter(id, opened) {
        if (!id || id !== this.letterId) return;
        if (opened) {
            this.onFlag('letter-opened');
            this.closeLetter();
        } else {
            this.letterId = 0;
            this.onFlag('letter-lost');
        }
    }

    closeLetter(id = this.letterId) {
        if (id === this.letterId) this.letterId = 0;
        if (id) Gio.DBus.session.call(...NOTIFY, 'CloseNotification', new GLib.Variant('(u)', [id]), null, Gio.DBusCallFlags.NONE, 1000, null, null);
    }

    // --- the first new picture ----------------------------------------------------

    async watchShots() {
        const { defaultFolder, readShotOptions } = await import('../workspace-shot/save.js');
        if (!this.running) return;
        const dir = Gio.File.new_for_path(readShotOptions().folder ?? defaultFolder());
        const from = Date.now() / 1000 - 1;
        const fresh = (f) => {
            if (!/\.(png|jpe?g|webp)$/i.test(f.get_basename() ?? '')) return;
            try {
                const info = f.query_info('time::modified', Gio.FileQueryInfoFlags.NONE, null);
                if (info.get_attribute_uint64('time::modified') < from) return;
            } catch (e) {
                return;
            }
            this.shot = f;
            this.onFlag('shot-saved');
        };
        this.watchFolder(dir, fresh);
    }

    /** The folder comes with the first screenshot ever, so until then watch the nearest one that is there. */
    watchFolder(dir, fresh, late = false) {
        let at = dir;
        while (!at.query_exists(null) && at.get_parent()) at = at.get_parent();
        this.shots?.cancel();
        this.shots = at.monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
        if (!at.equal(dir)) {
            const next = dir.get_path().slice(at.get_path().length).split('/').filter(Boolean)[0];
            this.shots.connect('changed', () => {
                if (at.get_child(next).query_exists(null)) this.watchFolder(dir, fresh, true);
            });
            return;
        }
        this.shots.connect('changed', (_m, file, other) => fresh(other ?? file));
        if (!late) return;
        // The picture can be in the folder before the watch is.
        const files = dir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
        for (let i; (i = files.next_file(null));) fresh(files.get_child(i));
        files.close(null);
    }
}

function list(json) {
    try {
        const v = JSON.parse(json);
        return Array.isArray(v) ? v : [];
    } catch (e) {
        return [];
    }
}
