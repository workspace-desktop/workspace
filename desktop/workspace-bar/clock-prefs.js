// Settings and every clock use the same directory. One atomic write per
// switch lets two processes change different switches without a lost update.
export const CLOCK_UUID = 'clock@workspace';
const keys = ['twelveHour', 'seconds', 'weeks'];
const legacy = 'clock-prefs.json';

export function clockPrefs({ GLib, Gio }, dir) {
    GLib.mkdir_with_parents(dir, 0o700);
    const read = (name) => {
        const path = GLib.build_filenamev([dir, name]);
        if (!GLib.file_test(path, GLib.FileTest.IS_REGULAR)) return null;
        try {
            return JSON.parse(new TextDecoder().decode(GLib.file_get_contents(path)[1]));
        } catch {
            return null;
        }
    };
    return {
        load(settings = {}) {
            // Migrate on the next change to each switch. The old popover
            // also saved a copy of "date", which has no switch of its own.
            const saved = read(legacy);
            const prefs = {
                twelveHour: settings.format === '12h',
                seconds: settings.seconds === true,
                weeks: settings.weeks === true,
            };
            for (const key of keys) {
                const value = read(key);
                if (typeof value === 'boolean') prefs[key] = value;
                else if (typeof saved?.[key] === 'boolean') prefs[key] = saved[key];
            }
            return prefs;
        },
        set(key, value) {
            if (!keys.includes(key) || typeof value !== 'boolean') throw new Error('Invalid clock preference');
            GLib.file_set_contents(GLib.build_filenamev([dir, key]), `${value}\n`);
        },
        watch(onChange) {
            const monitor = Gio.File.new_for_path(dir).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
            const relevant = (file) => {
                const name = file?.get_basename();
                return name === legacy || keys.includes(name);
            };
            monitor.connect('changed', (_m, file, other, event) => {
                if (event === Gio.FileMonitorEvent.CHANGED) return;
                if (relevant(file) || relevant(other)) onChange();
            });
            return () => monitor.cancel();
        },
    };
}
