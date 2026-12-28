// Headless: dbus-run-session --config-file=desktop/workspace-core/src/agent/bus.conf -- gjs -m desktop/workspace-grid/tests/inspect.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import {
    GRID_INSPECT_IFACE,
    GRID_INSPECT_PATH,
    buildGridInspection,
    exportGridInspector,
} from '../inspect.js';

let failures = 0;
const check = (name, ok) => { if (ok) print(`ok - ${name}`); else { failures++; print(`FAIL - ${name}`); } };

const prewarm = buildGridInspection({
    windowCreated: true,
    visible: false,
    shownOnce: false,
    warmPainted: true,
    gridBuilt: true,
    overviewState: 0,
    sort: 'alpha',
    appCount: 48,
    folders: {
        z: { name: 'Private Folder Name', apps: ['a', 'b', 'c'] },
        a: { name: 'Secret Stuff', apps: ['x'] },
    },
    pageCount: 2,
    currentPage: 0,
    folderOpen: false,
    searchActive: false,
    shape: { cols: 8, rows: 3, perPage: 24, iconPx: 96 },
    keepLoaded: false,
    lowMemory: false,
    idleExitScheduled: true,
});
check('pre-warmed phase reports folder counts and never leaks user folder names',
    prewarm.phase === 'pre-warmed' && prewarm.folderCount === 2 && prewarm.folderAppTotal === 4
    && !('folders' in prewarm) && !JSON.stringify(prewarm).includes('Private Folder Name'));

const openSnap = buildGridInspection({
    windowCreated: true,
    visible: true,
    shownOnce: true,
    gridBuilt: true,
    pageCount: 3,
    currentPage: 0,
    searchActive: true,
});
check('visible phase detected, currentPage is null during search, and search text not exposed',
    openSnap.phase === 'visible' && openSnap.searchActive === true
    && openSnap.currentPage === null && openSnap.pageCount === 3 && !('searchText' in openSnap));

const pagedSnap = buildGridInspection({
    windowCreated: true,
    visible: true,
    shownOnce: true,
    gridBuilt: true,
    pageCount: 3,
    currentPage: 1,
    searchActive: false,
});
check('numbered currentPage is preserved when browsing pages',
    pagedSnap.currentPage === 1 && pagedSnap.pageCount === 3 && pagedSnap.searchActive === false);

const cachedSnap = buildGridInspection({ windowCreated: true, visible: false, shownOnce: true, gridBuilt: true });
check('cached phase detected after hide', cachedSnap.phase === 'cached');

const startingSnap = buildGridInspection({ windowCreated: false, pageCount: 0, currentPage: 0 });
check('currentPage is null when pageCount is 0',
    startingSnap.pageCount === 0 && startingSnap.currentPage === null);

// Live D-Bus export + Inspect call on the private session bus
const conn = Gio.DBus.session;
const fakeApp = {
    get_dbus_connection: () => conn,
    get_dbus_object_path: () => GRID_INSPECT_PATH,
};
const unexport = exportGridInspector(fakeApp, () => prewarm);
const loop = new GLib.MainLoop(null, false);
let busReply = null;
let busErr = null;
conn.call(
    conn.get_unique_name(),
    GRID_INSPECT_PATH,
    GRID_INSPECT_IFACE,
    'Inspect',
    null,
    new GLib.VariantType('(s)'),
    Gio.DBusCallFlags.NONE,
    2000,
    null,
    (c, res) => {
        try {
            const [json] = c.call_finish(res).deepUnpack();
            busReply = JSON.parse(json);
        } catch (e) {
            busErr = e;
        }
        loop.quit();
    }
);
GLib.timeout_add(GLib.PRIORITY_DEFAULT, 2500, () => { loop.quit(); return GLib.SOURCE_REMOVE; });
loop.run();
unexport();

check('Grid1.Inspect responds over session D-Bus with valid JSON',
    !busErr && busReply?.version === 1 && busReply.phase === 'pre-warmed' && busReply.appCount === 48);

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all grid inspect checks passed');
