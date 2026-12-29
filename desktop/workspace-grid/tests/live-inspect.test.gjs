// Starts the real app grid and reads Grid1.Inspect from it while it is prepared,
// open and closed.
//
//   python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-grid/tests/live-inspect.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { privateBuses } from '../../workspace-settings/tests/private-buses.js';

const { session } = privateBuses();
const root = GLib.getenv('WORKSPACE_TEST_ROOT');
if (GLib.get_user_data_dir() !== `${root}/xdg_data_home`) throw new Error('Expected the private test fixture');
const here = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const write = (path, text) => {
    GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
    GLib.file_set_contents(path, text);
};
for (const name of ['One', 'Two', 'Three'])
    write(`${root}/xdg_data_home/applications/test-${name.toLowerCase()}.desktop`, `[Desktop Entry]\nType=Application\nName=${name}\nExec=true\n`);

const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.NONE });
// Only the apps above, whatever this computer has.
launcher.setenv('XDG_DATA_DIRS', `${root}/no-data`, true);
const NAME = 'org.workspacedesktop.Grid';
const grid = launcher.spawnv([GLib.find_program_in_path('gjs'), '-m', `${here}/../grid.js`, '--prewarm']);
let exited = false;
grid.wait_async(null, () => { exited = true; });

const sleep = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { resolve(); return GLib.SOURCE_REMOVE; }));
const call = (path, iface, method, args, reply) => new Promise((resolve, reject) => {
    session.call(NAME, path, iface, method, args, reply && new GLib.VariantType(reply), Gio.DBusCallFlags.NO_AUTO_START, 10000, null, (c, r) => {
        try { resolve(c.call_finish(r).deepUnpack()); } catch (e) { reject(e); }
    });
});
const PATH = '/org/workspacedesktop/Grid';
/** Inspect until `ready` holds. The grid builds itself over many frames. */
async function inspect(what, ready) {
    let last = null;
    for (let i = 0; i < 300; i++) {
        if (exited) throw new Error(`The grid ended while waiting for ${what}`);
        try {
            last = JSON.parse((await call(PATH, 'org.workspacedesktop.Grid1', 'Inspect', null, '(s)'))[0]);
            if (ready(last)) return last;
        } catch (e) { last = String(e); }
        await sleep(100);
    }
    throw new Error(`No ${what}: ${JSON.stringify(last)}`);
}
const toggle = () => call(PATH, 'org.gtk.Actions', 'Activate', new GLib.Variant('(sava{sv})', ['toggle', [], {}]), null);
const expect = (ok, what, got) => { if (!ok) throw new Error(`${what}: ${JSON.stringify(got)}`); };

try {
    const warm = await inspect('prepared grid', (s) => s.phase === 'pre-warmed' && s.gridBuilt);
    expect(warm.version === 1 && warm.windowCreated && !warm.visible && !warm.shownOnce, 'prepared', warm);
    expect(warm.appCount === 3 && warm.pageCount === 1 && warm.folderCount === 0 && warm.sort === 'alpha', 'apps', warm);
    const { cols, rows, perPage, iconPx } = warm.shape;
    expect(cols > 0 && perPage === cols * rows && iconPx > 0, 'shape', warm);

    await toggle();
    const open = await inspect('open grid', (s) => s.visible);
    expect(open.phase === 'visible' && open.shownOnce && open.currentPage === 0 && !open.searchActive && !open.folderOpen && !open.idleExitScheduled, 'open', open);

    await toggle();
    const closed = await inspect('closed grid', (s) => !s.visible);
    expect(closed.phase === 'cached' && closed.windowCreated && closed.appCount === 3, 'closed', closed);
} finally {
    grid.force_exit();
}
print('all live grid inspect checks passed');
