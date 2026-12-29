// Headless: gjs -m desktop/tools/workspace-monitor/tests/state-data.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';
import {
    buildBarFallback,
    buildComponentInventory,
    buildGridFallback,
    createFrameRate,
    createRefreshCoalescer,
    formatIdleStatus,
    formatStrikes,
    isWidgetHostRunning,
    overviewStageName,
    parseAgentListText,
    parseBarInspectReply,
    parseGridInspectReply,
    prepareConfigDocument,
    readDesktopWidgets,
    sameText,
    summarizeAgentWorkspaces,
    utf16ToCharMapper,
    workspaceFileEntries,
} from '../lib/state-data.js';
import { watchPaths } from '../../../workspace-theme/config-path.js';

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
check('the order of keys does not count, that of lists does',
    sameText([{ id: 1, at: { x: 1, y: 2 } }]) === sameText([{ at: { y: 2, x: 1 }, id: 1 }]) && sameText([1, 2]) !== sameText([2, 1]) && sameText({ a: null }) !== sameText({}));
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

// Bar fallback preserves omitted/invalid placement instead of assuming start/0
const omittedFallback = buildBarFallback({
    bars: [{
        id: 'top',
        enabled: true,
        items: [
            { type: 'extension', uuid: 'clock@workspace' },
            { type: 'extension', uuid: 'bad@user', slot: '__proto__', order: 2 },
        ],
    }],
}, {}, true);
const omittedClock = omittedFallback.bars[0].extensions.find((e) => e.uuid === 'clock@workspace');
const invalidSlotExt = omittedFallback.bars[0].extensions.find((e) => e.uuid === 'bad@user');
check('bar fallback leaves omitted and invalid slots null and omitted order null',
    omittedClock?.slot === null && omittedClock.order === null
    && invalidSlotExt?.slot === null && invalidSlotExt.order === 2);

// Raw JSON copy preserves exact integers and duplicate keys while displayText formats
const trickyJson = '{"id":9007199254740993,"k":1,"k":2}\n';
const preparedJson = prepareConfigDocument(trickyJson, 'json');
check('prepareConfigDocument keeps raw JSON bytes for copy while formatting displayText',
    preparedJson.ok === true
    && preparedJson.copyText === trickyJson
    && preparedJson.displayText.includes('\n  "id": ')
    && preparedJson.displayText !== trickyJson);

// IdleStatus formatting covers screen-wake app and sleep blocker
check('formatIdleStatus combines screen-wake app and sleep blocker',
    formatIdleStatus(['firefox', true, '', false]) === 'Screen awake (firefox)'
    && formatIdleStatus(['', true, 'Updating', false]) === 'Updating'
    && formatIdleStatus(['firefox', true, 'Updating', false]) === 'Screen awake (firefox) · Updating'
    && formatIdleStatus(['', true, '', false]) === 'No wake blocker');

check('formatStrikes writes crashes and slow callbacks in words',
    formatStrikes(1, 2) === '1 crash, 2 slow' && formatStrikes(3, 0) === '3 crashes'
    && formatStrikes(0, 1) === '1 slow' && formatStrikes(0, 0) === '');

// The frame rate goes idle when the Core has drawn nothing since the last poll
{
    let now = 100;
    const rate = createFrameRate(() => now);
    const seen = [];
    for (const [at, frames_total] of [[100, 10], [105, 90], [105.3, 90], [110, 90], [115, 90], [120, 91]]) {
        now = at;
        seen.push(rate({ fps: 59.94, frames_total }));
    }
    check('frame rate reads idle while frames_total stands still',
        seen.join() === '59.9 fps,59.9 fps,59.9 fps,idle,idle,59.9 fps');
}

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

// Inspector error payloads are rejected instead of treated as live snapshots
{
    let barRejected = false;
    try {
        parseBarInspectReply(JSON.stringify({ version: 1, error: 'inspect failed', barCount: 0, bars: [], quarantined: [] }));
    } catch (e) {
        barRejected = e.message.includes('inspect failed');
    }
    check('Bar1.Inspect error payload is rejected before source=live', barRejected);

    const barLive = parseBarInspectReply(JSON.stringify({ version: 1, barCount: 1, bars: [{ id: 'top' }], quarantined: [] }));
    check('valid Bar1.Inspect reply is accepted as live', barLive.source === 'live' && barLive.barCount === 1);

    let gridRejected = false;
    try {
        parseGridInspectReply(JSON.stringify({ version: 1, loaded: true, error: 'inspect failed' }));
    } catch (e) {
        gridRejected = e.message.includes('inspect failed');
    }
    check('Grid1.Inspect error payload is rejected before source=live', gridRejected);

    const gridLive = parseGridInspectReply(JSON.stringify({ version: 1, loaded: true, phase: 'visible' }));
    check('valid Grid1.Inspect reply is accepted as live', gridLive.source === 'live' && gridLive.phase === 'visible');
}

// Agent workspaces preserve unavailable run list when only lock-state succeeds
{
    const unavailable = summarizeAgentWorkspaces({ runs: null, lockState: { locked: true }, listError: 'timeout' });
    check('agent summary keeps unavailable list distinct from zero runs when locked',
        unavailable.hasRuns === false && unavailable.locked === true
        && unavailable.badgeText === 'Locked · list unavailable'
        && unavailable.emptyText.includes('timeout'));

    const empty = summarizeAgentWorkspaces({ runs: [], lockState: { locked: false }, listError: null });
    check('agent summary shows 0 live runs only when list actually succeeded',
        empty.hasRuns === true && empty.liveCount === 0 && empty.badgeText === '0 live runs');

    const failedOnly = summarizeAgentWorkspaces({
        runs: [{ id: 'run-fail', size: '1280x720', state: 'cleanup-failed' }],
        lockState: { locked: false },
        listError: null,
    });
    check('agent summary does not count cleanup-failed runs as live',
        failedOnly.liveCount === 0 && failedOnly.totalCount === 1
        && failedOnly.badgeText === '1 run (0 live)' && failedOnly.tone === 'warn');

    const mixed = summarizeAgentWorkspaces({
        runs: [
            { id: 'run-1', size: '1280x720', state: 'live' },
            { id: 'run-2', size: '1280x720', state: 'starting' },
        ],
        lockState: { locked: false },
        listError: null,
    });
    check('agent summary separates live count from non-live runs',
        mixed.liveCount === 1 && mixed.totalCount === 2 && mixed.badgeText === '1 live · 2 runs');

    const oneLive = summarizeAgentWorkspaces({
        runs: [{ id: 'run-1', size: '1280x720', state: 'live' }],
        lockState: { locked: false },
        listError: null,
    });
    check('agent summary labels all-live runs as live runs',
        oneLive.liveCount === 1 && oneLive.badgeText === '1 live run' && oneLive.tone === 'info');
}

// Environment overrides for config/state file paths
{
    const env = {
        WORKSPACE_CONFIG: '/custom/cfg.json',
        WORKSPACE_THEME: '/custom/my.css',
        WORKSPACE_DISPLAYS: '/custom/disp.json',
        WORKSPACE_WORKSPACES: '/custom/ws.json',
    };
    const entries = workspaceFileEntries({
        getenv: (k) => env[k] ?? null,
        configDir: '/xdg/cfg/workspace',
        stateDir: '/xdg/state/workspace',
        resolveConfig: () => env.WORKSPACE_CONFIG,
        fallbackConfig: () => env.WORKSPACE_CONFIG,
    });
    const byId = Object.fromEntries(entries.map((e) => [e.id, e.path]));
    check('workspaceFileEntries honors WORKSPACE_CONFIG/THEME/DISPLAYS/WORKSPACES overrides',
        byId.config === '/custom/cfg.json'
        && byId.theme === '/custom/my.css'
        && byId.displays === '/custom/disp.json'
        && byId.workspaces === '/custom/ws.json'
        && byId['bar-faults'] === '/xdg/state/workspace/bar/faults.json');
}

// Refresh coalescer: never starves under burst triggers while slow refresh is in flight
{
    let starts = 0;
    let applied = 0;
    let followUps = 0;
    let resolveSlow = null;
    const coalescer = createRefreshCoalescer(
        (isCurrent) => new Promise((resolve) => {
            starts += 1;
            resolveSlow = () => {
                if (isCurrent()) applied += 1;
                resolve();
            };
        }),
        () => { followUps += 1; }
    );
    coalescer.trigger();
    coalescer.trigger();
    coalescer.trigger();
    check('refresh coalescer keeps one run in flight and queues follow-up on burst',
        starts === 1 && coalescer.isInFlight() && coalescer.hasQueued());
    resolveSlow();
    const spin = (ms) => {
        const end = Date.now() + ms;
        while (Date.now() < end) GLib.MainContext.default().iteration(false);
    };
    spin(20);
    check('in-flight refresh completes and schedules exactly one coalesced follow-up',
        applied === 1 && followUps === 1 && !coalescer.isInFlight() && !coalescer.hasQueued());

    // Cancel discards stale hidden run and lets immediate reactivation start cleanly
    coalescer.trigger();
    const staleResolve = resolveSlow;
    coalescer.cancel();
    coalescer.trigger();
    const freshResolve = resolveSlow;
    staleResolve();
    freshResolve();
    spin(20);
    check('cancelled in-flight refresh is discarded while reactivated refresh applies',
        starts === 3 && applied === 2 && followUps === 1);
}

// watchPaths catches edits to symlink targets outside the config directory
{
    const symRoot = GLib.dir_make_tmp('ws-mon-watch-XXXXXX');
    let watcher = null;
    try {
        const cfgDir = GLib.build_filenamev([symRoot, 'cfg']);
        const targetDir = GLib.build_filenamev([symRoot, 'dotfiles']);
        GLib.mkdir_with_parents(cfgDir, 0o700);
        GLib.mkdir_with_parents(targetDir, 0o700);
        const realFile = GLib.build_filenamev([targetDir, 'config.json']);
        const linkFile = GLib.build_filenamev([cfgDir, 'config.json']);
        GLib.file_set_contents(realFile, '{"a":1}\n');
        Gio.File.new_for_path(linkFile).make_symbolic_link(realFile, null);
        let hits = 0;
        watcher = watchPaths(() => [linkFile], () => { hits += 1; }, { delayMs: 40 });
        GLib.file_set_contents(realFile, '{"a":2}\n');
        const deadline = Date.now() + 1000;
        while (hits === 0 && Date.now() < deadline) {
            GLib.MainContext.default().iteration(false);
            GLib.usleep(10000);
        }
        check('watchPaths triggers reload when a symlinked config target changes', hits >= 1);
    } finally {
        try { watcher?.cancel(); } catch (_) { /* ignore */ }
        const rmSym = (path) => {
            const f = Gio.File.new_for_path(path);
            const info = f.query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            if (info.get_file_type() === Gio.FileType.DIRECTORY) {
                const en = f.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
                for (let child = en.next_file(null); child; child = en.next_file(null)) {
                    rmSym(GLib.build_filenamev([path, child.get_name()]));
                }
                en.close(null);
            }
            f.delete(null);
        };
        try { rmSym(symRoot); } catch (_) { /* best effort */ }
    }
}

// Widget host check ignores independent preview render.js and cli.js processes
{
    const previewOnly = [{
        pid: 900,
        name: 'workspace-widgets',
        kind: 'js',
        role: 'component',
        argv: ['gjs', '-m', '/home/user/.local/lib/workspace/workspace-widgets/render.js'],
        pssKb: 12000,
        privateKb: 8000,
    }];
    const cliOnly = [{
        pid: 901,
        name: 'workspace-widgets',
        kind: 'js',
        role: 'component',
        argv: ['gjs', '-m', '/home/user/.local/lib/workspace/workspace-widgets/cli.js', 'list'],
        pssKb: 10000,
        privateKb: 6000,
    }];
    const realHost = [{
        pid: 902,
        name: 'workspace-widgets',
        kind: 'js',
        role: 'component',
        argv: ['gjs', '-m', '/home/user/.local/lib/workspace/workspace-widgets/widgets.js'],
        pssKb: 20000,
        privateKb: 14000,
    }];
    check('widget preview render.js and cli.js do not mark widget host as running',
        isWidgetHostRunning(previewOnly) === false
        && isWidgetHostRunning(cliOnly) === false
        && buildComponentInventory(previewOnly, []).find((r) => r.name === 'workspace-widgets')?.status === 'stopped');
    check('widgets.js host marks widget host as running',
        isWidgetHostRunning(realHost) === true
        && buildComponentInventory(realHost, []).find((r) => r.name === 'workspace-widgets')?.status === 'loaded');
}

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
