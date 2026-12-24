import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { childEnv } from '../workspace-launcher/apps.js';

// Workspace's own alert, for an app that asks for no sound.
export const OWN_SOUND = GLib.build_filenamev([
    GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]), '..', 'workspace-theme', 'sounds', 'alert.ogg']);
const SYSTEM_SOUNDS = '/usr/share/sounds/';
const DEFAULT_THEME = 'freedesktop';
const SOUND_EXTENSIONS = ['.oga', '.ogg', '.wav'];
const SOUND_SUBDIRS = ['stereo', ''];
const COOLDOWN_US = 1_000_000;
// Names of the freedesktop list have up to five words. Any app can send a name.
const MAX_CANDIDATES = 8;
const PLAY_LIMIT_MS = 3500;
export const MAX_THEME_CACHE = 64;

function defaultSoundDirs() {
    const dirs = [];
    const add = (base) => {
        if (!base) return;
        const dir = GLib.build_filenamev([base, 'sounds']);
        if (!dirs.includes(dir)) dirs.push(dir);
    };
    add(GLib.get_user_data_dir());
    for (const dir of GLib.get_system_data_dirs()) add(dir);
    return dirs;
}

function validThemeName(theme) {
    return typeof theme === 'string' && theme.length > 0 && theme.length <= 128 &&
        /^[\w.-]+$/.test(theme) && theme !== '.' && theme !== '..';
}

function soundCandidates(name) {
    const candidates = [name];
    let current = name;
    for (let i = current.lastIndexOf('-'); i > 0 && candidates.length < MAX_CANDIDATES; i = current.lastIndexOf('-')) {
        current = current.slice(0, i);
        candidates.push(current);
    }
    return candidates;
}

// Look up a named event sound in one theme directory tree following the
// freedesktop sound theme layout. Returns a regular file path, null when the
// sound is explicitly disabled with a .disabled marker, or undefined when absent.
export function resolveThemeSound(name, { theme = DEFAULT_THEME, soundDirs = defaultSoundDirs() } = {}) {
    if (typeof name !== 'string' || !/^[a-z0-9][a-z0-9_-]{0,127}$/i.test(name)) return undefined;
    const activeTheme = validThemeName(theme) ? theme : DEFAULT_THEME;
    for (const candidate of soundCandidates(name)) {
        for (const dir of soundDirs) {
            for (const sub of SOUND_SUBDIRS) {
                const base = sub
                    ? GLib.build_filenamev([dir, activeTheme, sub, candidate])
                    : GLib.build_filenamev([dir, activeTheme, candidate]);
                if (GLib.file_test(`${base}.disabled`, GLib.FileTest.EXISTS)) return null;
                for (const ext of SOUND_EXTENSIONS) {
                    const path = `${base}${ext}`;
                    if (GLib.file_test(path, GLib.FileTest.IS_REGULAR)) return path;
                }
            }
        }
    }
    return undefined;
}

function localSound(path) {
    return typeof path === 'string' && path.length <= 1024 && path.startsWith('/') &&
        !/[\p{Cc}]/u.test(path) && /\.(?:oga|ogg|wav|flac)$/i.test(path);
}

function systemSound(path) {
    return path.startsWith(SYSTEM_SOUNDS) &&
        path.slice(SYSTEM_SOUNDS.length).split('/').every((part) =>
            /^[\w.-]+$/.test(part) && part !== '.' && part !== '..');
}

const present = (path) => GLib.file_test(path, GLib.FileTest.IS_REGULAR);

// A file that is gone never makes an alert silent.
export function soundRequest({ name, file, identity, alertSound }, exists = present) {
    // A sandbox cannot ask a host player to open files outside the system themes.
    if (localSound(file) && (identity === 'host' || systemSound(file)) && exists(file)) return { file };
    if (typeof name === 'string' && /^[a-z0-9][a-z0-9_-]{0,127}$/i.test(name)) return { name };
    if (localSound(alertSound) && exists(alertSound)) return { file: alertSound };
    return { file: OWN_SOUND };
}

export class SoundPlayer {
    #pipewire;
    #paplay;
    #canberra;
    #soundTheme;
    #soundDirs;
    #themeCache = new Map();
    #launcher = null;
    #process = null;
    #timeout = 0;
    #last = -COOLDOWN_US;

    constructor({ soundTheme = null, soundDirs = null, programs = null } = {}) {
        // Prefer pw-play or paplay over canberra-gtk-play so each notification
        // avoids starting a GTK3 process and opening a display connection.
        // canberra-gtk-play stays as a fallback for custom theme inheritance.
        if (programs) {
            this.#pipewire = programs.pipewire ?? null;
            this.#paplay = programs.paplay ?? null;
            this.#canberra = programs.canberra ?? null;
        } else {
            this.#pipewire = GLib.find_program_in_path('pw-play');
            this.#paplay = this.#pipewire ? null : GLib.find_program_in_path('paplay');
            this.#canberra = GLib.find_program_in_path('canberra-gtk-play');
        }
        this.#soundTheme = soundTheme;
        this.#soundDirs = soundDirs;
    }

    get available() {
        return !!(this.#pipewire || this.#paplay || this.#canberra);
    }

    get themeCacheSize() {
        return this.#themeCache.size;
    }

    #fileCommand(path) {
        if (this.#pipewire) return [this.#pipewire, '--media-role=Notification', '--', path];
        if (this.#paplay) return [this.#paplay, '--property=media.role=event', '--', path];
        if (this.#canberra) return [this.#canberra, `--file=${path}`];
        return null;
    }

    #resolveCached(theme, name) {
        const key = `${theme}\0${name}`;
        if (this.#themeCache.has(key)) {
            const cached = this.#themeCache.get(key);
            if (typeof cached !== 'string' || GLib.file_test(cached, GLib.FileTest.IS_REGULAR))
                return cached;
            this.#themeCache.delete(key);
        }
        const dirs = this.#soundDirs ?? (this.#soundDirs = defaultSoundDirs());
        const resolved = resolveThemeSound(name, { theme, soundDirs: dirs });
        if (this.#themeCache.size >= MAX_THEME_CACHE)
            this.#themeCache.delete(this.#themeCache.keys().next().value);
        this.#themeCache.set(key, resolved);
        return resolved;
    }

    commandFor({ file, name }) {
        if (!this.available) return null;
        if (file) {
            if (!GLib.file_test(file, GLib.FileTest.IS_REGULAR)) return null;
            return this.#fileCommand(file);
        }
        if (!name) return null;
        const rawTheme = typeof this.#soundTheme === 'function' ? this.#soundTheme() : this.#soundTheme;
        const theme = validThemeName(rawTheme) ? rawTheme : DEFAULT_THEME;
        if (this.#pipewire || this.#paplay) {
            const resolved = this.#resolveCached(theme, name);
            if (resolved === null) return null;
            if (typeof resolved === 'string') return this.#fileCommand(resolved);
            if (this.#canberra) return [this.#canberra, `--id=${name}`];
            if (theme !== DEFAULT_THEME) {
                const fallback = this.#resolveCached(DEFAULT_THEME, name);
                if (typeof fallback === 'string') return this.#fileCommand(fallback);
            }
            return null;
        }
        return [this.#canberra, `--id=${name}`];
    }

    play(request) {
        const now = GLib.get_monotonic_time();
        if (!this.available || this.#process || now - this.#last < COOLDOWN_US) return;
        // A name without a sound counts too, because the search reads the disk.
        this.#last = now;
        const argv = this.commandFor(request);
        if (!argv) return;

        let process;
        try {
            if (!this.#launcher) {
                this.#launcher = new Gio.SubprocessLauncher({
                    flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE,
                });
                this.#launcher.set_environ(childEnv());
            }
            process = this.#launcher.spawnv(argv);
        } catch (e) {
            return;
        }
        this.#process = process;
        this.#timeout = GLib.timeout_add(GLib.PRIORITY_DEFAULT, PLAY_LIMIT_MS, () => {
            this.#timeout = 0;
            this.stop();
            return GLib.SOURCE_REMOVE;
        });
        process.wait_async(null, (p, res) => {
            try {
                p.wait_finish(res);
            } catch (e) {
                // Exited or killed by timeout.
            } finally {
                if (this.#timeout) GLib.source_remove(this.#timeout);
                this.#timeout = 0;
                this.#process = null;
            }
        });
    }

    stop() {
        this.#process?.force_exit();
    }
}
