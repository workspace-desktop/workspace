// Headless: gjs -m desktop/tools/workspace-monitor/tests/state-data.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';
import {
    buildBarFallback,
    buildComponentInventory,
    buildGridFallback,
    overviewStageName,
    parseAgentListText,
    readDesktopWidgets,
    utf16ToCharMapper,
} from '../lib/state-data.js';

let failures = 0;
const check = (name, ok) => { if (ok) print(`ok - ${name}`); else { failures++; print(`FAIL - ${name}`); } };

// Component inventory
const inv = buildComponentInventory(
    [
        { pid: 100, name: 'workspace-core', kind: 'rust', role: 'compositor', pssKb: 50000, privateKb: 30000, rssKb: 90000, unit: 'workspace-compositor.service', stale: false },
        { pid: 101, name: 'workspace-grid', kind: 'js', role: 'pre-warmed', pssKb: 12000, privateKb: 8000, rssKb: 30000, unit: 'workspace-compositor.service', stale: false },
        { pid: 102, name: 'workspace-settings', kind: 'js', role: 'component', pssKb: 40000, privateKb: 35000, rssKb: 70000, unit: 'app.scope', stale: false },
        { pid: -1, isShared: true, name: 'Shared runtimes & libraries', kind: 'shared', privateKb: 24000 },
    ],
    ['org.workspacedesktop.Core', 'org.workspacedesktop.Grid']
);
const coreRow = inv.find((r) => r.name === 'workspace-core');
const gridRow = inv.find((r) => r.name === 'workspace-grid');
const barRow = inv.find((r) => r.name === 'workspace-bar');
const settingsRow = inv.find((r) => r.name === 'workspace-settings');
check('core is loaded with busOwned true', coreRow?.status === 'loaded' && coreRow.busOwned === true && coreRow.pssKb === 50000);
check('grid is flagged pre-warmed without live Grid1', gridRow?.status === 'pre-warmed' && gridRow.busOwned === true);
check('stopped bar is marked stopped', barRow?.status === 'stopped' && barRow.busOwned === false);
check('extra running component is appended', settingsRow?.status === 'loaded' && settingsRow.pids[0] === 102);
check('synthetic shared row is excluded from component inventory', !inv.some((r) => r.name.includes('Shared')));

// Live Grid1 overrides stale --prewarm launch role once opened
const invLiveGrid = buildComponentInventory(
    [{ pid: 101, name: 'workspace-grid', kind: 'js', role: 'pre-warmed', pssKb: 12000, privateKb: 8000, rssKb: 30000, unit: 'workspace-compositor.service', stale: false }],
    ['org.workspacedesktop.Grid'],
    { gridData: { source: 'live', phase: 'visible' } }
);
check('live visible Grid1 promotes pre-warmed grid to loaded', invLiveGrid.find((r) => r.name === 'workspace-grid')?.status === 'loaded');

// Bar config fallback
const barCfgFixture = {
    bars: [
        {
            id: 'top',
            enabled: true,
            edge: 'top',
            mode: 'bar',
            length: 'fill',
            reveal: 'always',
            size: 32,
            margin: { top: 4, right: 8, bottom: 4, left: 8 },
            items: [
                { type: 'extension', uuid: 'clock@workspace', slot: 'center', order: 0, enabled: true },
                { type: 'spacer' },
                { type: 'extension', uuid: 'broken@user', slot: 'end', order: 1, enabled: true },
                { type: 'extension', uuid: 'slow@user', slot: 'end', order: 2, enabled: true },
                { type: 'extension', uuid: 'media@workspace', slot: 'end', order: 3, enabled: false },
            ],
        },
        { id: 'dock', enabled: true, mode: 'dock', edge: 'bottom' },
        { id: 'disabled-dock', enabled: false, edge: 'bottom', items: [] },
    ],
};
const faultsFixture = {
    ext: {
        'broken@user': { hard: 3, soft: 1, quarantined: true, lastReason: 'crashed at /home/secret/path' },
        'slow@user': { hard: 0, soft: 12, quarantined: true, lastReason: 'callback held the bar 451ms' },
    },
};
const barFallback = buildBarFallback(barCfgFixture, faultsFixture, true);
const topBar = barFallback.bars.find((b) => b.id === 'top');
const dockBar = barFallback.bars.find((b) => b.id === 'dock');
check('bar fallback resolves presets (dock -> fit + 8px margin) and preserves explicit margin',
    barFallback.source === 'config-fallback' && barFallback.barCount === 2
    && topBar?.margin.top === 4 && topBar.margin.right === 8
    && dockBar?.length === 'fit' && dockBar.margin.top === 8 && dockBar.margin.bottom === 8);
check('bar fallback counts spacers, maps real slow-callback reason, and keeps mountedCount 0',
    topBar.spacers === 1
    && topBar.mountedCount === 0
    && topBar.configuredCount === 1
    && topBar.extensions.find((e) => e.uuid === 'broken@user')?.quarantineCode === 'crashed'
    && topBar.extensions.find((e) => e.uuid === 'slow@user')?.quarantineCode === 'slow'
    && topBar.extensions.find((e) => e.uuid === 'media@workspace')?.state === 'disabled'
    && barFallback.quarantined.length === 2);

const barStopped = buildBarFallback(barCfgFixture, faultsFixture, false);
check('stopped bar reports mountedCount 0 and stopped state',
    barStopped.source === 'stopped' && barStopped.bars[0].mountedCount === 0
    && barStopped.bars[0].extensions.find((e) => e.uuid === 'clock@workspace')?.state === 'stopped');

// UTF-16 to Unicode code-point mapper for GTK TextBuffer highlighting after emoji
const emojiText = '{\n  "icon": "📁",\n  "name": "work"\n}';
const toChar = utf16ToCharMapper(emojiText);
const utf16Work = emojiText.indexOf('work');
const expectedCharWork = [...emojiText.slice(0, utf16Work)].length;
check('utf16ToCharMapper converts UTF-16 offset after surrogate emoji to exact code-point offset',
    utf16Work !== expectedCharWork && toChar(utf16Work) === expectedCharWork && toChar(utf16Work + 4) === expectedCharWork + 4);

// Grid fallback
const gridFb = buildGridFallback(
    { sort: 'custom', folders: { f2: { name: 'Work', apps: ['a', 'b'] }, f1: { name: 'Games', apps: ['c'] } } },
    { role: 'pre-warmed' },
    true
);
check('grid fallback reports pre-warmed, folder counts, and no folder names',
    gridFb.loaded === true && gridFb.phase === 'pre-warmed' && gridFb.sort === 'custom'
    && gridFb.folderCount === 2 && gridFb.folderAppTotal === 3 && !('folders' in gridFb));

const gridStopped = buildGridFallback(null, null, false);
check('grid fallback handles stopped grid', gridStopped.loaded === false && gridStopped.phase === 'not-loaded');

// Agent list parser
const agents = parseAgentListText('abc123\t1920x1080\tlive\n\ndef456\t1280x720\tstarting\n');
check('agent list parses TSV lines', agents.length === 2 && agents[0].id === 'abc123' && agents[0].size === '1920x1080' && agents[1].state === 'starting');
check('agent list empty text returns []', parseAgentListText('').length === 0);

// Overview stages
check('overview stages map cleanly', overviewStageName(0) === 'Hidden' && overviewStageName(1) === 'Window Picker' && overviewStageName(2) === 'App Grid');

// Desktop widgets reader using real workspace-widgets placement schema (column, row, columns, rows)
const tmpRoot = GLib.dir_make_tmp('ws-mon-widgets-XXXXXX');
try {
    const cfgDir = GLib.build_filenamev([tmpRoot, 'cfg']);
    const dataDir = GLib.build_filenamev([tmpRoot, 'data']);
    GLib.mkdir_with_parents(GLib.build_filenamev([cfgDir, 'desktop']), 0o700);
    GLib.mkdir_with_parents(GLib.build_filenamev([dataDir, 'weather']), 0o700);
    GLib.file_set_contents(
        GLib.build_filenamev([cfgDir, 'desktop', 'weather.json']),
        JSON.stringify({ output: 'DP-1', monitor: 'LG UltraGear', column: 8, row: 4, columns: 3, rows: 2 })
    );
    GLib.file_set_contents(
        GLib.build_filenamev([dataDir, 'weather', 'widget.json']),
        JSON.stringify({ name: 'Weather Forecast' })
    );
    const widgets = readDesktopWidgets(cfgDir, dataDir, null);
    check('readDesktopWidgets parses real grid placement schema and manifest',
        widgets.length === 1 && widgets[0].name === 'Weather Forecast' && widgets[0].output === 'DP-1'
        && widgets[0].column === 8 && widgets[0].row === 4 && widgets[0].columns === 3 && widgets[0].rows === 2);
} finally {
    const rmTree = (path) => {
        const f = Gio.File.new_for_path(path);
        const info = f.query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() === Gio.FileType.DIRECTORY) {
            const en = f.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            for (let child = en.next_file(null); child; child = en.next_file(null)) {
                rmTree(GLib.build_filenamev([path, child.get_name()]));
            }
            en.close(null);
        }
        f.delete(null);
    };
    try { rmTree(tmpRoot); } catch (_) { /* best effort */ }
}

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all state-data checks passed');
