// Headless: gjs -m desktop/tools/workspace-monitor/tests/procs.test.js
import System from 'system';
import {
    classify,
    expectedUsage,
    parseStat,
    parseRssKb,
    parsePssKb,
    parseSmapsRollup,
    parseUnit,
    cpuPercent,
    sameProcess,
    processKey,
    summarizeRecentPeak,
    summarizeMemory,
    buildSharedRow,
    CLK_TCK,
} from '../lib/procs.js';

let failures = 0;
const check = (name, ok) => { if (ok) print(`ok - ${name}`); else { failures++; print(`FAIL - ${name}`); } };

// Process classification
check('workspace-core is Rust', classify(['/home/test-user/.local/lib/workspace/workspace-core', '--tty'], 'workspace-core')?.kind === 'rust');
check('workspace-core agent worker is excluded from shell accounting',
    classify(['/home/test-user/.local/lib/workspace/workspace-core', '--agent-worker', 'run-123'], 'workspace-core') === null);
check('workspace-core agent worker with equals form is excluded',
    classify(['/home/test-user/.local/lib/workspace/workspace-core', '--agent-worker=run-123'], 'workspace-core') === null);
const bar = classify(['gjs', '-m', '/home/test-user/.local/lib/workspace/workspace-bar/bar.js'], 'gjs');
check('the bar is JS, named by component dir', bar?.kind === 'js' && bar.name === 'workspace-bar' && bar.role === 'component');
const grid = classify(['gjs', '-m', '/home/test-user/.local/lib/workspace/workspace-grid/grid.js', '--start-hidden'], 'gjs');
check('a pre-warmed grid is flagged', grid?.name === 'workspace-grid' && grid.role === 'pre-warmed');
const prewarmed = classify(['gjs', '-m', '/home/test-user/.local/lib/workspace/workspace-grid/grid.js', '--prewarm'], 'gjs');
check('a grid started with --prewarm is flagged', prewarmed?.role === 'pre-warmed');
const mon = classify(['gjs', '-m', '/home/test-user/.local/lib/workspace/tools/workspace-monitor/monitor.js'], 'gjs');
check('workspace-monitor classifies as JS monitor', mon?.name === 'workspace-monitor' && mon.kind === 'js' && mon.role === 'monitor');
check('workspace-scratch is Rust scratch cleaner', classify(['/home/test-user/.local/lib/workspace/workspace-scratch', 'run', 'abc'], 'workspace-scrat')?.kind === 'rust');
check('workspace-xsettings is Rust XSettings', classify(['/home/test-user/.local/lib/workspace/workspace-xsettings'], 'workspace-xsett')?.kind === 'rust');
check('workspace-agent is Rust agent bridge', classify(['/usr/bin/workspace-agent', 'list'], 'workspace-agent')?.kind === 'rust');
check('xwayland-satellite by truncated comm, in our unit', classify(['/usr/bin/xwayland-satellite', ':12'], 'xwayland-satell', { unit: 'workspace-xwayland.service' })?.kind === 'x11');
check('xwayland-satellite as the Core child', classify(['/usr/bin/xwayland-satellite', ':12'], 'xwayland-satell', { parentComm: 'workspace-core', parentArgv: ['/usr/lib/workspace/workspace-core', '--tty'] })?.kind === 'x11');
check('xwayland-satellite under an agent worker is excluded',
    classify(['/usr/bin/xwayland-satellite', ':40', '-listenfd', '3', '-listenfd', '4'], 'xwayland-satell', {
        parentComm: 'workspace-core',
        parentArgv: ['/usr/lib/workspace/workspace-core', '--agent-worker', 'run-123'],
        unit: 'workspace-compositor.service',
    }) === null);
check('a host desktop satellite is not ours', classify(['/usr/bin/xwayland-satellite', ':1'], 'xwayland-satell', { unit: 'app-foo.scope', parentComm: 'systemd' }) === null);
check('Xwayland under our satellite', classify(['/usr/bin/Xwayland', ':12', '-rootless'], 'Xwayland', { parentComm: 'xwayland-satell' })?.kind === 'x11');
check('Xwayland under desktop satellite with full ancestor context',
    classify(['/usr/bin/Xwayland', ':12', '-rootless'], 'Xwayland', {
        parentComm: 'xwayland-satell',
        parentUnit: 'workspace-xwayland.service',
        grandparentComm: 'systemd',
        grandparentArgv: ['/usr/lib/systemd/systemd', '--user'],
    })?.kind === 'x11');
check('Xwayland under an agent worker satellite is excluded',
    classify(['/usr/bin/Xwayland', ':40', '-rootless'], 'Xwayland', {
        parentComm: 'xwayland-satell',
        parentUnit: 'workspace-compositor.service',
        grandparentComm: 'workspace-core',
        grandparentArgv: ['/usr/lib/workspace/workspace-core', '--agent-worker', 'run-123'],
    }) === null);
check('Xwayland under an unrelated host satellite is excluded',
    classify(['/usr/bin/Xwayland', ':1', '-rootless'], 'Xwayland', {
        parentComm: 'xwayland-satell',
        parentUnit: 'app-foo.scope',
        grandparentComm: 'systemd',
        grandparentArgv: ['/usr/lib/systemd/systemd', '--user'],
    }) === null);
check('a host GNOME Xwayland is not ours', classify(['/usr/bin/Xwayland', ':0'], 'Xwayland', { parentComm: 'gnome-shell' }) === null);
check('a dev checkout path classifies too', classify(['gjs', '-m', '/home/x/Projects/Workspace/desktop/workspace-shot/shot.js'], 'gjs')?.name === 'workspace-shot');
check('an unrelated gjs is not ours', classify(['gjs', '-m', '/usr/share/gnome-shell/foo.js'], 'gjs') === null);
check('a shell is not ours', classify(['/usr/bin/zsh', '-c', 'x'], 'zsh') === null);
check('an editor opened on a payload file is not ours', classify(['/usr/bin/vim', '/home/test-user/.local/lib/workspace/workspace-bar/bar.js'], 'vim') === null);
check('a build script mentioning the payload is not ours', classify(['/usr/bin/python3', '-c', 'open("/home/x/.local/lib/workspace/workspace-core")'], 'python3') === null);
check('a payload script run by sh is a helper', classify(['/bin/sh', '/home/test-user/.local/lib/workspace/tools/workspace-monitor/run-monitor.sh'], 'sh')?.role === 'helper');
check('a payload binary is a helper named by its directory', classify(['/home/test-user/.local/lib/workspace/tools/foo', '--x'], 'foo')?.name === 'tools');
check('workspace-resolver is Rust', classify(['/usr/lib/workspace/workspace-resolver'], 'workspace-resolver')?.kind === 'rust');

// Expected usage profiles
check('workspace-bar expects low CPU', expectedUsage('workspace-bar').level === 'low' && expectedUsage('workspace-bar').warnCpu === 15);
check('workspace-core expects medium CPU', expectedUsage('workspace-core').level === 'medium');
check('workspace-scratch expects burst CPU', expectedUsage('workspace-scratch').level === 'burst');
check('workspace-grid keeps medium threshold regardless of launch argv', expectedUsage('workspace-grid').level === 'medium' && expectedUsage('workspace-grid').warnCpu === 40);

// /proc/<pid>/stat parsing
const stat = '4242 (my (odd) name) S 1 4242 4242 0 -1 4194560 100 0 0 0 350 120 0 0 20 0 18 0 123456 400000000 36953 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0';
const p = parseStat(stat);
check('stat: state', p?.state === 'S');
check('stat: ppid', p?.ppid === 1);
check('stat: utime/stime', p?.utime === 350 && p?.stime === 120);
check('stat: threads', p?.threads === 18);
check('stat: starttime', p?.starttime === 123456);
check('stat: garbage gives null', parseStat('nonsense') === null);
check('stat: too few fields gives null', parseStat('1 (x) S 1') === null);
check('CLK_TCK is Linux USER_HZ', CLK_TCK === 100);

// Memory parsing
check('VmRSS parses', parseRssKb('Name:\tworkspace-core\nVmRSS:\t  147812 kB\nThreads:\t18\n') === 147812);
check('VmRSS absent gives 0', parseRssKb('Name:\tx\n') === 0);
check('Pss parses', parsePssKb('Rss:   147812 kB\nPss:    67939 kB\n') === 67939);
check('Pss absent gives null', parsePssKb('') === null);

const rollup = parseSmapsRollup([
    'Rss:              100000 kB',
    'Pss:               60000 kB',
    'Pss_Anon:          35000 kB',
    'Pss_File:          15000 kB',
    'Pss_Shmem:         10000 kB',
    'Shared_Clean:      45000 kB',
    'Shared_Dirty:      15000 kB',
    'Private_Clean:      5000 kB',
    'Private_Dirty:     35000 kB',
    'SwapPss:             512 kB',
].join('\n'));
check('smaps_rollup parses private + shared = PSS', rollup?.pssKb === 60000 && rollup.privateKb === 40000 && rollup.sharedSliceKb === 20000);
check('smaps_rollup parses file and shmem', rollup?.pssFileKb === 15000 && rollup.pssShmemKb === 10000 && rollup.swapPssKb === 512);
const clamped = parseSmapsRollup('Rss: 1000 kB\nPss: 500 kB\nPrivate_Clean: 400 kB\nPrivate_Dirty: 200 kB\n');
check('smaps_rollup clamps private to PSS on kernel rounding jitter', clamped?.privateKb === 500 && clamped.sharedSliceKb === 0);

// Memory aggregation & Shared row arithmetic
const sampleProcs = [
    { pid: 1, name: 'workspace-core', kind: 'rust', cpu: 4.0, rssKb: 100000, pssKb: 60000, privateKb: 30000, sharedSliceKb: 30000 },
    { pid: 2, name: 'workspace-bar', kind: 'js', cpu: 0.5, rssKb: 80000, pssKb: 40000, privateKb: 32000, sharedSliceKb: 8000 },
    { pid: 3, name: 'workspace-resolver', kind: 'rust', cpu: 0.0, rssKb: 4000, pssKb: null, privateKb: null, sharedSliceKb: null },
];
const sum = summarizeMemory(sampleProcs);
check('Private + Shared equals total PSS', sum.totalPrivateKb + sum.totalSharedKb === sum.totalPssKb);
check('unreadable smaps_rollup never inflates PSS or Private totals',
    sum.totalPssKb === 100000 && sum.totalPrivateKb === 62000 && sum.unreadableCount === 1 && sum.unreadableRssKb === 4000 && sum.totalRssKb === 184000);
check('total Shared sums shared slices cleanly', sum.totalSharedKb === 38000 && sum.readableCount === 2);
check('totals by kind carry private and pss', sum.totals.js.privateKb === 32000 && sum.totals.js.pssKb === 40000 && sum.totals.rust.sharedKb === 30000);

const sharedRow = buildSharedRow(sampleProcs, sum);
check('shared row carries exact totalSharedKb and null PSS/RSS', sharedRow.isShared === true && sharedRow.pid === -1 && sharedRow.privateKb === 38000 && sharedRow.pssKb === null && sharedRow.rssKb === null);
check('shared row names language breakdown and readable process count without inventing libs/buffers',
    sharedRow.role.includes('Rust') && sharedRow.role.includes('JS') && sharedRow.unit === 'split across 2 processes');

check('unit from cgroup', parseUnit('0::/user.slice/user-1000.slice/user@1000.service/app.slice/workspace-bar.service\n') === 'workspace-bar.service');
check('unit: compositor in session.slice', parseUnit('0::/user.slice/user-1000.slice/user@1000.service/session.slice/workspace-compositor.service') === 'workspace-compositor.service');

// CPU arithmetic
check('cpu: first sample is 0', cpuPercent(undefined, 500, 10.0) === 0);
check('cpu: 50 ticks over 1s is 50%', Math.abs(cpuPercent({ ticks: 100, at: 9.0 }, 150, 10.0) - 50) < 1e-9);
check('cpu: 100 ticks over 2s is 50%', Math.abs(cpuPercent({ ticks: 0, at: 8.0 }, 100, 10.0) - 50) < 1e-9);
check('cpu: tick regression clamps to 0', cpuPercent({ ticks: 200, at: 9.0 }, 150, 10.0) === 0);
check('cpu: zero elapsed time is 0', cpuPercent({ ticks: 100, at: 10.0 }, 150, 10.0) === 0);
check('same process while starttime matches', sameProcess({ starttime: 4242 }, { starttime: 4242 }) === true);
check('recycled pid is different process', sameProcess({ starttime: 4242 }, { starttime: 9000 }) === false);
check('no previous sample is not same process', sameProcess(undefined, { starttime: 1 }) === false);

// Recent CPU peak vs exit age and recycled-PID identity
{
    const evs = [
        { at: 10, pid: 500, starttime: 1111, name: 'workspace-scratch', kind: 'rust', cpu: 88 },
        { at: 80, pid: 600, starttime: 2222, name: 'workspace-bar', kind: 'js', cpu: 12 },
    ];
    const exits = new Map([[processKey(500, 1111), 95]]);
    // Peaked 90s ago, exited 5s ago; PID 500 was even recycled by another process (starttime 9999).
    const seen = new Map([[500, 9999], [600, 2222]]);
    const peak = summarizeRecentPeak(evs, seen, exits, 100);
    check('recent peak preserves peak age separately from exit age and ignores recycled PID',
        peak?.name === 'workspace-scratch' && peak.ageSecs === 90 && peak.exitAgeSecs === 5 && peak.alive === false);

    // Same PID + same starttime still alive reports alive: true and exitAgeSecs: null.
    const seenAlive = new Map([[500, 1111], [600, 2222]]);
    const livePeak = summarizeRecentPeak(evs, seenAlive, exits, 100);
    check('recent peak with matching PID and starttime is reported alive',
        livePeak?.alive === true && livePeak.ageSecs === 90 && livePeak.exitAgeSecs === null);
}

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all procs checks passed');
