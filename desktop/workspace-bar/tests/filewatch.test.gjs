// touchedNames against a real WATCH_MOVES directory monitor on a temp directory.
// Each case writes the way a real writer does and checks that the filter the dock
// and the taskbar use reports pins.json, and that a file-only check would not have.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/filewatch.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { touchedNames } from '../filewatch.js';

const check = (c, m) => {
    if (!c) {
        printerr(`FAIL ${m}`);
        imports.system.exit(1);
    }
    print(`ok ${m}`);
};
const waitFor = (pred, ms = 3000) => {
    const end = Date.now() + ms;
    while (!pred() && Date.now() < end) GLib.MainContext.default().iteration(false);
    return pred();
};
const settle = (ms) => {
    const end = Date.now() + ms;
    while (Date.now() < end) GLib.MainContext.default().iteration(false);
};

const dir = GLib.dir_make_tmp('ws-filewatch-XXXXXX');
const outside = GLib.dir_make_tmp('ws-filewatch-out-XXXXXX');
const pins = GLib.build_filenamev([dir, 'pins.json']);

const monitor = Gio.File.new_for_path(dir).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
// Every event the filter let through, and every event whose `file` alone was
// pins.json (what the old filter looked at).
let hits = [];
let fileOnly = 0;
monitor.connect('changed', (_m, file, other, event) => {
    for (const n of touchedNames(['pins.json', 'settings.json'], file, other, event)) hits.push(n);
    if (file && file.get_basename() === 'pins.json') fileOnly += 1;
});
const reset = () => {
    settle(150); // drain events left over from the previous case
    hits = [];
    fileOnly = 0;
};
const sawPins = () => waitFor(() => hits.includes('pins.json'));

// The taskbar's writePins: a temp file in the same directory, renamed onto pins.json.
reset();
GLib.file_set_contents(`${pins}.tmp-1`, '[{"kind":"app","app":"a"}]\n');
settle(150);
reset();
GLib.rename(`${pins}.tmp-1`, pins);
check(sawPins(), 'a temp file renamed onto pins.json is a pins.json event');
check(fileOnly === 0, 'a check on `file` alone misses that rename');

// The dock's writePins: GLib.file_set_contents, which renames a temp file too.
reset();
GLib.file_set_contents(pins, '[{"kind":"app","app":"b"}]\n');
check(sawPins(), 'GLib.file_set_contents onto pins.json is a pins.json event');
check(fileOnly === 0, 'a check on `file` alone misses file_set_contents');

// A hand edit that writes in place ends with CHANGES_DONE_HINT.
reset();
const out = Gio.File.new_for_path(pins).append_to(Gio.FileCreateFlags.NONE, null);
out.write_all(new TextEncoder().encode(' '), null);
out.close(null);
check(sawPins(), 'an in-place write to pins.json is a pins.json event');

// A file moved in from another directory arrives as MOVED_IN.
reset();
const elsewhere = GLib.build_filenamev([outside, 'pins.json']);
GLib.file_set_contents(elsewhere, '[]\n');
GLib.rename(elsewhere, GLib.build_filenamev([dir, 'settings.json']));
check(waitFor(() => hits.includes('settings.json')), 'settings.json moved in from outside is an event');

// pins.json renamed away inside the directory is gone, so the dock must reload.
reset();
GLib.rename(pins, `${pins}.bak`);
check(sawPins(), 'pins.json renamed away is a pins.json event');
GLib.rename(`${pins}.bak`, pins);

// A delete.
reset();
GLib.unlink(pins);
check(sawPins(), 'deleting pins.json is a pins.json event');

// Other files in the directory stay quiet.
reset();
GLib.file_set_contents(GLib.build_filenamev([dir, 'other.json']), '{}\n');
settle(400);
check(hits.length === 0, 'writing another file in the directory is not an event');

// CHANGED fires mid-write and is ignored; ATTRIBUTE_CHANGED is ignored too.
const f = Gio.File.new_for_path(pins);
check(touchedNames(['pins.json'], f, null, Gio.FileMonitorEvent.CHANGED).length === 0,
    'CHANGED alone is ignored');
check(touchedNames(['pins.json'], f, null, Gio.FileMonitorEvent.ATTRIBUTE_CHANGED).length === 0,
    'ATTRIBUTE_CHANGED is ignored');
check(touchedNames(['pins.json'], f, f, Gio.FileMonitorEvent.RENAMED).length === 1,
    'a name on both sides is reported once');

monitor.cancel();
for (const d of [dir, outside]) {
    const en = Gio.File.new_for_path(d).enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
    let info;
    while ((info = en.next_file(null)) !== null) GLib.unlink(GLib.build_filenamev([d, info.get_name()]));
    en.close(null);
    GLib.rmdir(d);
}
print('filewatch: all passed');
