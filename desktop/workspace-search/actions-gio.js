// The real backend for actions.js: GSettings, D-Bus and subprocesses through
// Gio. Used by the launcher and by run-action.js.

import { resolveConfigPath } from '../workspace-theme/config-path.js';
import { patchNightLight } from '../workspace-theme/night-light-io.js';
import { switchStyle } from '../workspace-theme/style-switch.js';
import { tilingModeFor } from './actions.js';

/** Longest a status or toggle command may take before it counts as failed. */
const RUN_TIMEOUT_MS = 5000;
/** Longest a D-Bus call may take. Confirm waits for the user, logind for a password when polkit asks. */
const CALL_TIMEOUT_MS = 10000;
const NO_TIMEOUT = 0x7fffffff;

export function gioBackend({ GLib, Gio }) {
    const settingsFor = (schema, key) => {
        const src = Gio.SettingsSchemaSource.get_default();
        const s = src?.lookup(schema, true);
        if (!s || !s.has_key(key)) return null;
        return new Gio.Settings({ settings_schema: s });
    };
    return {
        async gsettingsGet(schema, key) {
            const st = settingsFor(schema, key);
            return st ? st.get_value(key).recursiveUnpack() : undefined;
        },
        async setDarkStyle(on) {
            const st = settingsFor('org.gnome.desktop.interface', 'color-scheme');
            if (!st) return false;
            const want = on ? 'prefer-dark' : 'default';
            const accepted = await switchStyle({ Gio, GLib }, st, want);
            Gio.Settings.sync();
            return accepted && st.get_string('color-scheme') === want;
        },
        call(bus, name, path, iface, method, args) {
            const conn = bus === 'system' ? Gio.DBus.system : Gio.DBus.session;
            const params = args ? new GLib.Variant(args.sig, args.values) : null;
            const timeout = method === 'Confirm' || name === 'org.freedesktop.login1' ? NO_TIMEOUT : CALL_TIMEOUT_MS;
            return new Promise((resolve, reject) => {
                conn.call(name, path, iface, method, params, null, Gio.DBusCallFlags.NONE, timeout, null, (c, res) => {
                    try {
                        resolve(c.call_finish(res).recursiveUnpack());
                    } catch (e) {
                        reject(e);
                    }
                });
            });
        },
        /** Did the other side go away before it answered? */
        gone(e) {
            return e instanceof GLib.Error && (e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CLOSED)
                || e.matches(Gio.DBusError, Gio.DBusError.NO_REPLY));
        },
        run(argv) {
            return new Promise((resolve) => {
                if (!GLib.find_program_in_path(argv[0])) {
                    resolve({ ok: false, stdout: '' });
                    return;
                }
                const launcher = new Gio.SubprocessLauncher({
                    // An empty stdin: bluetoothctl waits for input when stdin stays open.
                    flags: Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE,
                });
                // The output is parsed: never a translated "aktiviert".
                launcher.setenv('LC_ALL', 'C', true);
                // The launcher's layer-shell library, which would load GTK into each of them.
                launcher.unsetenv('LD_PRELOAD');
                let proc;
                try {
                    proc = launcher.spawnv(argv);
                } catch (e) {
                    resolve({ ok: false, stdout: '' });
                    return;
                }
                let timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, RUN_TIMEOUT_MS, () => {
                    timer = 0;
                    proc.force_exit();
                    return GLib.SOURCE_REMOVE;
                });
                proc.communicate_utf8_async(null, null, (p, res) => {
                    if (timer) GLib.source_remove(timer);
                    try {
                        const [, out] = p.communicate_utf8_finish(res);
                        resolve({ ok: p.get_successful(), stdout: out ?? '' });
                    } catch (e) {
                        resolve({ ok: false, stdout: '' });
                    }
                });
            });
        },
        async backlights() {
            const base = '/sys/class/backlight';
            const read = (path) => Number.parseInt(new TextDecoder().decode(GLib.file_get_contents(path)[1]), 10);
            const out = [];
            let dir;
            try {
                dir = GLib.Dir.open(base, 0);
            } catch (e) {
                return out; // this computer has none
            }
            for (let name = dir.read_name(); name; name = dir.read_name()) {
                try {
                    const max = read(`${base}/${name}/max_brightness`);
                    const now = read(`${base}/${name}/brightness`);
                    if (max > 0 && now >= 0) out.push({ name, now, max });
                } catch (e) { /* the others may answer */ }
            }
            dir.close();
            return out;
        },
        async nightLight() {
            const path = resolveConfigPath();
            if (!path) return {};
            const [, bytes] = GLib.file_get_contents(path);
            return JSON.parse(new TextDecoder().decode(bytes))?.nightLight ?? {};
        },
        async setNightLight(patch) {
            return patchNightLight(patch);
        },
        async tilingMode() {
            try {
                const [, bytes] = GLib.file_get_contents(resolveConfigPath());
                return tilingModeFor(JSON.parse(new TextDecoder().decode(bytes))?.layout);
            } catch (e) {
                return 'chill';
            }
        },
    };
}
