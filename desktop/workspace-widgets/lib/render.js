// Starts render.js on a display that only exists for it: GTK's browser backend
// with two sockets in a private folder. No window reaches the desktop, and no
// network port opens.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { KIT_DIR } from './store.js';

const PIPE = Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE;
const sleep = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { resolve(); return GLib.SOURCE_REMOVE; }));

function desktopSettings() {
    try {
        const schema = Gio.SettingsSchemaSource.get_default()?.lookup('org.gnome.desktop.interface', true);
        if (!schema) return {};
        const s = Gio.Settings.new('org.gnome.desktop.interface');
        return { font: s.get_string('font-name'), icons: s.get_string('icon-theme'), dark: s.get_string('color-scheme') === 'prefer-dark', textSize: s.get_double('text-scaling-factor') };
    } catch (e) {
        return {};
    }
}

/**
 * Draw `jobs` ([{ tree, size, out }]). `look` is { dark, theme, textSize }, each
 * the user's own when it is missing. `theme` is a file, or "none". `live` is
 * for a widget the user allowed: only then its pictures may come from the local
 * network. Returns the
 * answer for each job. Throws when this computer cannot draw.
 */
export async function render(widget, settings, jobs, look = {}) {
    const broadway = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadway) throw new Error('Pictures need the program gtk4-broadwayd, which comes with GTK 4');
    const dir = GLib.Dir.make_tmp('widget-picture-XXXXXX');
    const own = desktopSettings();
    const spec = {
        id: widget.id, dir: widget.dir, live: look.live === true, settings, jobs, font: own.font, icons: own.icons,
        scheme: (look.dark ?? own.dark ?? false) ? 'dark' : 'light', textSize: look.textSize ?? own.textSize ?? 1,
    };
    const launcher = new Gio.SubprocessLauncher({ flags: PIPE });
    for (const n of ['LD_PRELOAD', 'WAYLAND_DISPLAY', 'DISPLAY', 'GSK_RENDERER', 'GTK_THEME']) launcher.unsetenv(n);
    for (const [k, v] of Object.entries({
        XDG_RUNTIME_DIR: dir, GDK_BACKEND: 'broadway', BROADWAY_DISPLAY: ':7', GSETTINGS_BACKEND: 'memory', GTK_A11Y: 'none', GDK_DEBUG: 'no-portals', GIO_USE_VFS: 'local',
        DBUS_SESSION_BUS_ADDRESS: `unix:path=${dir}/none`, DBUS_SYSTEM_BUS_ADDRESS: `unix:path=${dir}/none`,
        // Themes and the accent come from files, so they are the user's own.
        XDG_CONFIG_HOME: GLib.get_user_config_dir(), XDG_DATA_HOME: GLib.get_user_data_dir(),
        ...(look.theme ? { WORKSPACE_THEME: look.theme === 'none' ? `${dir}/none` : look.theme } : {}),
    })) launcher.setenv(k, v, true);
    const server = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE });
    server.setenv('XDG_RUNTIME_DIR', dir, true);
    const daemon = server.spawnv([broadway, '--unixsocket', `${dir}/page`, ':7']);
    let timer = 0;
    try {
        for (let i = 0; i < 100 && !GLib.file_test(`${dir}/broadway8.socket`, GLib.FileTest.EXISTS); i++) await sleep(20);
        const proc = launcher.spawnv(['gjs', '-m', GLib.build_filenamev([KIT_DIR, 'render.js'])]);
        timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 60, () => { timer = 0; proc.force_exit(); return GLib.SOURCE_REMOVE; });
        const [out, err] = await new Promise((resolve, reject) => proc.communicate_utf8_async(JSON.stringify(spec), null, (p, res) => {
            try { const [, o, e] = p.communicate_utf8_finish(res); resolve([o, e]); } catch (e) { reject(e); }
        }));
        const answers = out.split('\n').filter((l) => l.startsWith('{')).map((l) => JSON.parse(l));
        if (answers.length !== jobs.length) throw new Error(`The picture could not be drawn. ${err.trim().split('\n').filter((l) => l.trim()).pop() ?? ''}`.trim());
        return answers;
    } finally {
        if (timer) GLib.source_remove(timer);
        daemon.force_exit();
        await sleep(30);
        for (const n of GLib.file_test(dir, GLib.FileTest.IS_DIR) ? [...listed(dir)] : []) GLib.unlink(`${dir}/${n}`);
        GLib.rmdir(dir);
    }
}

function* listed(dir) {
    const d = GLib.Dir.open(dir, 0);
    for (let n = d.read_name(); n; n = d.read_name()) yield n;
}
