import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { appKeyValid, MAX_APPS } from './rules.js';
import { MAX_APP_NAME, clampText } from './limits.js';

const MAX_STATE_BYTES = 192 * 1024;
const decoder = new TextDecoder();
const encoder = new TextEncoder();

function seenAppsFile() {
    return Gio.File.new_for_path(GLib.build_filenamev([
        GLib.get_user_state_dir(), 'workspace', 'notification-apps.json',
    ]));
}

export class SeenApps {
    #entries = new Map();
    #timer = 0;
    #writing = false;
    #dirty = false;
    #file;

    constructor(file = seenAppsFile()) {
        this.#file = file;
        try {
            const info = file.query_info('standard::type,standard::size', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > MAX_STATE_BYTES) return;
            const [, bytes] = file.load_contents(null);
            if (bytes.length > MAX_STATE_BYTES) return;
            const apps = JSON.parse(decoder.decode(bytes));
            if (!Array.isArray(apps)) return;
            for (const app of apps.slice(0, MAX_APPS)) {
                if (appKeyValid(app?.key) && typeof app.name === 'string' && app.name) {
                    this.#entries.set(app.key, {
                        key: app.key, name: clampText(app.name, MAX_APP_NAME),
                        ...(app.fromDesktop === true && { fromDesktop: true }),
                    });
                }
            }
        } catch (e) {
            if (!(e instanceof SyntaxError) && !e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND))
                logError(e, 'workspace-notifications: could not read remembered apps');
        }
    }

    list() {
        return [...this.#entries.values()];
    }

    remember({ key, name, fromDesktop, otherApp }, hasRule) {
        const known = this.#entries.get(key);
        if (known) {
            // The desktop file's name replaces an older one. A sent name only replaces a bare
            // ID. The other apps of a snap don't replace a desktop file's name, or the list
            // would change with each of them.
            const bareId = !/^(?:reported-)?name:/.test(key) && known.name === key.slice(key.indexOf(':') + 1);
            const replaces = fromDesktop ? !(otherApp && known.fromDesktop) : bareId;
            // The same name can turn out to be a desktop file's: saved, nothing to show.
            if (name === known.name) {
                if (fromDesktop && !known.fromDesktop) this.#set({ ...known, fromDesktop });
                return false;
            }
            if (!replaces) return false;
        } else if (this.#entries.size >= MAX_APPS) {
            // Keep apps with user choices on the list if possible. Config holds
            // the rules separately, so evicting an app never resets its rule.
            let oldest;
            for (const other of this.#entries.keys()) {
                if (!hasRule(other)) { oldest = other; break; }
            }
            this.#entries.delete(oldest ?? this.#entries.keys().next().value);
        }
        this.#set({ key, name, ...(fromDesktop && { fromDesktop }) });
        return true;
    }

    #set(entry) {
        this.#entries.set(entry.key, entry);
        this.#dirty = true;
        this.#scheduleSave();
    }

    #scheduleSave() {
        if (this.#timer || this.#writing) return;
        this.#timer = GLib.timeout_add(GLib.PRIORITY_LOW, 500, () => {
            this.#timer = 0;
            this.#save();
            return GLib.SOURCE_REMOVE;
        });
    }

    #save() {
        this.#dirty = false;
        const dir = this.#file.get_parent().get_path();
        if (GLib.mkdir_with_parents(dir, 0o700) < 0) {
            log('workspace-notifications: could not create the state directory');
            return;
        }
        this.#writing = true;
        const json = new GLib.Bytes(encoder.encode(JSON.stringify(this.list()) + '\n'));
        this.#file.replace_contents_bytes_async(json, null, false,
            Gio.FileCreateFlags.PRIVATE | Gio.FileCreateFlags.REPLACE_DESTINATION, null, (file, res) => {
                try {
                    file.replace_contents_finish(res);
                } catch (e) {
                    logError(e, 'workspace-notifications: could not save remembered apps');
                } finally {
                    this.#writing = false;
                    if (this.#dirty) this.#scheduleSave();
                }
            });
    }
}
