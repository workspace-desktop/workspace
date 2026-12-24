// extensionDirsIn, the folder list startup discovery loads from an extension root.
// A leftover `.old-<uuid>` next to the real folder has the same uuid and root rank,
// so loading it could mount the old code: it stays out. A `.old-*` that is the only
// copy of its uuid is what an interrupted install leaves, and it loads. Every other
// dot name (`.staging-*` may be half-copied), folders without a metadata.json and
// plain files stay out.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/discovery.test.gjs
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
ext('.old-77aa', 'solo@test'); // the only copy of solo@test: an interrupted install
ext('.staging-5c01', 'stage@test'); // the only copy, but possibly half-copied
ext('.old-2', 'twin@test'); // two parked copies, no real folder: the first by name
ext('.old-1', 'twin@test');
ext('.old-88cc', '../escape'); // a uuid that is not path-safe counts as none
ext('no-manifest', null);
GLib.file_set_contents(GLib.build_filenamev([root, 'loose.json']), '{}\n');

const names = extensionDirsIn(root).map((d) => GLib.path_get_basename(d)).sort();
check(JSON.stringify(names) === JSON.stringify(['.old-1', '.old-77aa', 'a@test', 'b@test']),
    `real folders and lone parked copies are listed (got ${JSON.stringify(names)})`);
check(!names.includes('.old-0f3c'), 'a parked copy next to its real folder is not');
check(!names.includes('.staging-5c01') && !names.includes('.staging-9b1e'), 'a staging copy never is');
check(!names.includes('.hidden@test'), 'another dot name never is');
check(!names.includes('.old-88cc'), 'a parked copy whose uuid is not path-safe is not (the settings rule)');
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
