// extensionDirsIn, the folder list startup discovery loads from an extension root.
// A leftover `.old-<uuid>` from an interrupted install has the same uuid and the
// same root rank as the real folder, so loading it could mount the old code. Dot
// names, folders without a metadata.json and plain files must all stay out.
// Run: dbus-run-session -- gjs -m m0/the-bar/tests/discovery.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { extensionDirsIn } from '../extensions.js';

const check = (c, m) => {
    if (!c) {
        printerr(`FAIL ${m}`);
        imports.system.exit(1);
    }
    print(`ok ${m}`);
};

const root = GLib.dir_make_tmp('ws-discovery-XXXXXX');
const ext = (name, uuid) => {
    const d = GLib.build_filenamev([root, name]);
    GLib.mkdir_with_parents(d, 0o755);
    if (uuid) {
        GLib.file_set_contents(GLib.build_filenamev([d, 'metadata.json']),
            JSON.stringify({ uuid, name: 'Discovery test', position: 'end', 'api-version': 1 }));
    }
    GLib.file_set_contents(GLib.build_filenamev([d, 'extension.js']), 'export function enable() {}\n');
};
ext('a@test', 'a@test');
ext('.old-0f3c', 'a@test'); // the parked copy placeInUserDir deletes last
ext('.staging-9b1e', 'a@test'); // a copy that never got renamed into place
ext('.hidden@test', 'hidden@test'); // any dot name, not only the installer's
ext('b@test', 'b@test');
ext('no-manifest', null);
GLib.file_set_contents(GLib.build_filenamev([root, 'loose.json']), '{}\n');

const names = extensionDirsIn(root).map((d) => GLib.path_get_basename(d)).sort();
check(JSON.stringify(names) === JSON.stringify(['a@test', 'b@test']),
    `only the real extension folders are listed (got ${JSON.stringify(names)})`);
check(extensionDirsIn(root).every((d) => d.startsWith(`${root}/`)), 'paths are under the root');
check(extensionDirsIn(GLib.build_filenamev([root, 'missing'])).length === 0, 'a missing root lists nothing');

// Clean up the temp tree.
const rm = (path) => {
    const f = Gio.File.new_for_path(path);
    if (f.query_file_type(Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null) === Gio.FileType.DIRECTORY) {
        const en = f.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        let info;
        while ((info = en.next_file(null)) !== null) rm(GLib.build_filenamev([path, info.get_name()]));
        en.close(null);
    }
    f.delete(null);
};
rm(root);
print('discovery: all passed');
