// Headless: gjs -m desktop/tools/workspace-monitor/tests/procs.test.js
import GLib from 'gi://GLib';
import System from 'system';
import {
    classify,
    expectedUsage,
    isAgentCgroup,
    parseStat,
    parseRssKbOrNull,
    parseSmapsRollup,
    parseGraphicsFdinfo,
    GraphicsMemory,
    findCompositor,
    scanShellProcesses,
    parseUnit,
    parseKernelUptimeSecs,
    initialCpuSample,
    formatRecentExit,
    cpuPercent,
    sameProcess,
    processKey,
    summarizeRecentPeak,
    summarizeMemory,
    buildSharedRow,
    Sampler,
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
check('workspace-core magic-request subreaper is excluded from compositor accounting',
    classify(['/home/test-user/.local/lib/workspace/workspace-core', '--magic-request'], 'workspace-core') === null);
const helper = classify(['/proc/self/exe', '--workspace-icon-decode'], '', { parentComm: 'workspace-core' });
check('an icon helper has its own name, under both ways to start it', helper?.name === 'icon helper' && helper.kind === 'rust'
    && classify(['/home/test-user/.local/lib/workspace/workspace-core', '--workspace-icon-decode'], 'workspace-core')?.name === 'icon helper');
check('the step that starts a file has its own name',
    classify(['/proc/1735615/exe', '--workspace-run-file', '/home/x/A.AppImage'], '')?.name === 'file starter');
check('helper flags count as the first argument only, and only for the Core',
    classify(['/usr/lib/workspace/workspace-core', '--tty', '--workspace-icon-decode'], '')?.name === 'workspace-core'
    && classify(['/proc/self/exe', '--type=renderer'], '') === null && classify(['/usr/bin/x', '--workspace-icon-decode'], '') === null);
check('a child the compositor has just forked is not a second compositor',
    classify(['/usr/lib/workspace/workspace-core', '--tty'], '', { parentComm: 'workspace-core', forked: true }) === null);
check('a compositor in a window of the first one is a compositor',
    classify(['/usr/lib/workspace/workspace-core'], '', { parentComm: 'workspace-core', forked: false })?.name === 'workspace-core');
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
check('workspace-agent CLI outside agent slice is Rust agent bridge',
    classify(['/usr/bin/workspace-agent', 'list'], 'workspace-agent', {
        cgroup: '0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-terminal.scope\n',
    })?.kind === 'rust');

// Agent slice cgroup exclusion
const validAgentCgroup = '0::/user.slice/user-1000.slice/user@1000.service/workspaceagent0123456789abcdef0123456789abcdef.slice/run-r1234.scope\n';
check('valid agent slice cgroup is detected', isAgentCgroup(validAgentCgroup) === true);
check('malformed agent slice names are not misclassified as agent slices',
    isAgentCgroup('0::/user.slice/workspaceagent123.slice/a.scope\n') === false
    && isAgentCgroup('0::/user.slice/workspaceagent0123456789abcdef0123456789abcdef.scope\n') === false
    && isAgentCgroup('0::/user.slice/workspaceagentFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF.slice/a.scope\n') === false);
check('workspace-agent --agent-web proxy inside an agent slice is excluded',
    classify(['/usr/bin/workspace-agent', '--agent-web'], 'workspace-agent', {
        unit: 'run-r1234.scope',
        cgroup: validAgentCgroup,
    }) === null);
check('workspace-agent --agent-web proxy is excluded even without cgroup context',
    classify(['/usr/bin/workspace-agent', '--agent-web'], 'workspace-agent') === null);
check('Workspace component opened inside a hidden agent screen slice is excluded',
    classify(['gjs', '-m', '/home/test-user/.local/lib/workspace/workspace-bar/bar.js'], 'gjs', {
        unit: 'run-r1234.scope',
        cgroup: validAgentCgroup,
    }) === null);
check('ordinary desktop helper outside agent slice stays classified',
    classify(['/bin/sh', '/home/test-user/.local/lib/workspace/tools/workspace-monitor/run-monitor.sh'], 'sh', {
        unit: 'workspace-bar.service',
        cgroup: '0::/user.slice/user-1000.slice/user@1000.service/app.slice/workspace-bar.service\n',
    })?.role === 'helper');

// X11 bridges: desktop session uses workspace-xwayland.service on :12;
// agent bridges are spawned directly by desktop workspace-core in workspace-compositor.service on :40..:103.
check('desktop xwayland-satellite on :12 in workspace-xwayland.service is counted',
    classify(['/usr/bin/xwayland-satellite', ':12', '-listenfd', '3', '-listenfd', '4'], 'xwayland-satell', {
        unit: 'workspace-xwayland.service',
        parentComm: 'systemd',
    })?.kind === 'x11');
check('agent xwayland-satellite sibling spawned by desktop workspace-core on :40 is excluded',
    classify(['/usr/bin/xwayland-satellite', ':40', '-listenfd', '3', '-listenfd', '4'], 'xwayland-satell', {
        parentComm: 'workspace-core',
        parentArgv: ['/usr/lib/workspace/workspace-core', '--tty'],
        unit: 'workspace-compositor.service',
    }) === null);
check('xwayland-satellite on reserved agent display :103 is excluded even in desktop unit',
    classify(['/usr/bin/xwayland-satellite', ':103', '-listenfd', '3', '-listenfd', '4'], 'xwayland-satell', {
        unit: 'workspace-xwayland.service',
    }) === null);
check('a host desktop satellite is not ours', classify(['/usr/bin/xwayland-satellite', ':1'], 'xwayland-satell', { unit: 'app-foo.scope', parentComm: 'systemd' }) === null);
check('Xwayland under our desktop satellite (minimal context, display :12)',
    classify(['/usr/bin/Xwayland', ':12', '-rootless'], 'Xwayland', { parentComm: 'xwayland-satell' })?.kind === 'x11');
check('Xwayland under desktop satellite with full ancestor context',
    classify(['/usr/bin/Xwayland', ':12', '-rootless'], 'Xwayland', {
        parentComm: 'xwayland-satell',
        parentArgv: ['/usr/bin/xwayland-satellite', ':12', '-listenfd', '3', '-listenfd', '4'],
        parentUnit: 'workspace-xwayland.service',
        unit: 'workspace-xwayland.service',
        grandparentComm: 'systemd',
        grandparentArgv: ['/usr/lib/systemd/systemd', '--user'],
    })?.kind === 'x11');
check('Xwayland under agent sibling satellite spawned by desktop workspace-core is excluded',
    classify(['/usr/bin/Xwayland', ':40', '-rootless'], 'Xwayland', {
        parentComm: 'xwayland-satell',
        parentArgv: ['/usr/bin/xwayland-satellite', ':40', '-listenfd', '3', '-listenfd', '4'],
        parentUnit: 'workspace-compositor.service',
        unit: 'workspace-compositor.service',
        grandparentComm: 'workspace-core',
        grandparentArgv: ['/usr/lib/workspace/workspace-core', '--tty'],
    }) === null);
check('Xwayland inheriting agent display from parent satellite argv is excluded',
    classify(['/usr/bin/Xwayland', '-rootless', '-listenfd', '5'], 'Xwayland', {
        parentComm: 'xwayland-satell',
        parentArgv: ['/usr/bin/xwayland-satellite', ':55', '-listenfd', '3', '-listenfd', '4'],
    }) === null);
check('Xwayland under an unrelated host satellite is excluded',
    classify(['/usr/bin/Xwayland', ':1', '-rootless'], 'Xwayland', {
        parentComm: 'xwayland-satell',
        parentArgv: ['/usr/bin/xwayland-satellite', ':1'],
        parentUnit: 'app-foo.scope',
        unit: 'app-foo.scope',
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
check('smaps_rollup without Pss gives null', parseSmapsRollup('') === null && parseSmapsRollup('Rss: 5 kB\n') === null);

const rollup = parseSmapsRollup([
    'Rss:              100000 kB',
    'Pss:               60000 kB',
    'Private_Clean:      5000 kB',
    'Private_Dirty:     35000 kB',
    'SwapPss:             512 kB',
].join('\n'));
check('smaps_rollup parses private + shared = PSS', rollup?.pssKb === 60000 && rollup.privateKb === 40000 && rollup.sharedSliceKb === 20000);
check('smaps_rollup parses the swapped part', rollup?.swapPssKb === 512);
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

// The live desktop on 2026-12-29: most of the shell's memory was in swap.
{
    const swapped = summarizeMemory([
        { kind: 'rust', cpu: 0, rssKb: 40000, pssKb: 15000, privateKb: 14000, sharedSliceKb: 1000, swapPssKb: 76000 },
        { kind: 'js', cpu: 0, rssKb: 30000, pssKb: 20000, privateKb: 18000, sharedSliceKb: 2000, swapPssKb: 120000 },
        { kind: 'js', cpu: 0, rssKb: 30000, pssKb: 10000, privateKb: 9000, sharedSliceKb: 1000, swapPssKb: 0 },
        { kind: 'rust', cpu: 0, rssKb: 4000, pssKb: null, privateKb: null, sharedSliceKb: null, swapPssKb: null },
    ]);
    check('swapped memory is summed beside PSS, in total and by kind',
        swapped.totalSwapKb === 196000 && swapped.totals.js.swapKb === 120000 && swapped.totals.rust.swapKb === 76000
        && swapped.totalPssKb === 45000);
}

// The monitor watches the shell and is not part of it
{
    const own = { pid: 9, name: 'workspace-monitor', kind: 'js', cpu: 30, rssKb: 150000, pssKb: 90000, privateKb: 80000, sharedSliceKb: 10000, swapPssKb: 500 };
    const withOwn = summarizeMemory([...sampleProcs, own]);
    check('the monitor itself is in none of the totals', JSON.stringify(withOwn) === JSON.stringify(sum));
    check('the shared row does not count the monitor', buildSharedRow([...sampleProcs, own], withOwn).unit === 'split across 2 processes');

    let ticks = 0;
    const argv = ['gjs', '-m', '/usr/lib/workspace/tools/workspace-monitor/monitor.js'];
    const sampler = new Sampler({
        scan: () => (ticks > 300 ? [] : [{
            pid: 9, argv, unit: 'app.scope', ...classify(argv, 'gjs'),
            stat: { state: 'R', ppid: 1, utime: ticks += 100, stime: 0, threads: 1, starttime: 1 },
        }]),
        readStatus: () => 'VmRSS:\t 150000 kB\n',
        readRollup: () => 'Rss: 150000 kB\nPss: 90000 kB\nPrivate_Dirty: 80000 kB\n',
        readUptime: () => '1000 0\n',
        nowFn: () => ticks / 50,
    });
    sampler.tick();
    const own2 = sampler.tick();
    check('its row stays, with its CPU, but is no peak of the shell',
        own2.procs.length === 1 && own2.procs[0].cpu > 0 && own2.summary.totalCpu === 0 && own2.recentPeak === null);
    sampler.tick();
    ticks = 1000;
    check('a closed monitor window is no exit of the shell', sampler.tick().recentExits.length === 0);
}

// The scan of /proc, on a made-up one
{
    const root = GLib.dir_make_tmp('ws-mon-proc-XXXXXX');
    const made = [];
    const proc = (pid, argv, { ppid = 1, comm = null, unit = 'app.scope', flags = 0x400000 } = {}) => {
        const dir = `${root}/${pid}`;
        GLib.mkdir_with_parents(dir, 0o700);
        const files = {
            cmdline: argv.length ? `${argv.join('\0')}\0` : '',
            stat: `${pid} (x) S ${ppid} 1 1 0 -1 ${flags} 0 0 0 0 3 4 0 0 20 0 2 0 99 0 0`,
            cgroup: `0::/user.slice/${unit}\n`,
            ...(comm === null ? {} : { comm: `${comm}\n` }),
        };
        for (const [name, text] of Object.entries(files)) {
            GLib.file_set_contents(`${dir}/${name}`, text);
            made.push(`${dir}/${name}`);
        }
        made.push(dir);
    };
    const core = '/home/x/.local/lib/workspace/workspace-core';
    proc(1, ['/usr/lib/systemd/systemd'], { comm: 'systemd' });
    proc(10, [core, '--tty'], { comm: 'workspace-core', unit: 'workspace-compositor.service' });
    proc(11, ['/proc/self/exe', '--workspace-icon-decode'], { ppid: 10, comm: 'exe' });
    proc(12, [core, '--tty'], { ppid: 10, comm: 'workspace-core', flags: 0x400040 });
    proc(14, [core], { ppid: 10, comm: 'workspace-core' });
    proc(13, [core, '--agent-worker', 'abc'], { ppid: 10, comm: 'workspace-core' });
    proc(20, ['gjs', '-m', '/home/x/.local/lib/workspace/workspace-bar/bar.js']);
    proc(30, []);
    // A path that is not ours settles it, whatever comm says.
    proc(31, ['/usr/bin/bash', './workspace-scratch-notes'], { comm: 'workspace-scrat' });
    proc(32, ['my own title'], { comm: 'workspace-scrat' });
    proc(33, ['bash'], { comm: 'bash' });
    proc(34, ['my own title', '/tmp/desktop/file'], { comm: 'workspace-scrat' });
    const found = scanShellProcesses(root).sort((a, b) => a.pid - b.pid);
    check('the scan names helpers, skips forks, and reads comm only for a title that is not a path',
        found.map((p) => `${p.pid} ${p.name}`).join(', ') === '10 workspace-core, 11 icon helper, 14 workspace-core, 20 workspace-bar, 32 workspace-scratch, 34 workspace-scratch');
    check('helpers count in the totals',
        summarizeMemory(found.map((p) => ({ ...p, cpu: 1, rssKb: 10, pssKb: 5, privateKb: 5, sharedSliceKb: 0 }))).totals.rust.n === 5);
    for (const path of made) if (GLib.file_test(path, GLib.FileTest.IS_DIR)) GLib.rmdir(path); else GLib.unlink(path);
    GLib.rmdir(root);
}

// Graphics memory
{
    const amdgpu = (client, total, shared) => `pos:\t0\ndrm-driver:\tamdgpu\ndrm-client-id:\t${client}\ndrm-pdev:\t0000:0d:00.0\n`
        + `drm-total-vram:\t${total} KiB\ndrm-shared-vram:\t${shared} KiB\ndrm-memory-vram:\t${total} KiB\n`;
    const one = parseGraphicsFdinfo(amdgpu(7, 533308, 283344));
    check('graphics memory reads the total once, not also its older drm-memory name', one?.totalKb === 533308 && one.sharedKb === 283344);
    const old = parseGraphicsFdinfo('drm-client-id:\t3\ndrm-memory-vram:\t2 MiB\n');
    check('graphics memory accepts drm-memory-vram alone and MiB', old?.totalKb === 2048);
    check('a driver that says nothing about shared memory gives none', old?.sharedKb === null);
    check('files that are not a GPU give no graphics memory',
        parseGraphicsFdinfo('pos:\t0\nflags:\t02\n') === null && parseGraphicsFdinfo(null) === null
        && parseGraphicsFdinfo('drm-client-id:\t3\ndrm-total-gtt:\t9 KiB\n') === null);

    const root = GLib.dir_make_tmp('ws-mon-fdinfo-XXXXXX');
    const dir = `${root}/42/fdinfo`;
    GLib.mkdir_with_parents(dir, 0o700);
    const files = { 0: 'pos:\t0\n', 9: amdgpu(7, 1000, 400), 10: amdgpu(7, 1000, 400), 11: amdgpu(8, 50, 0) };
    for (const [fd, text] of Object.entries(files)) GLib.file_set_contents(`${dir}/${fd}`, text);
    const reader = new GraphicsMemory(root);
    const sumOf = (r) => `${r?.totalKb}/${r?.sharedKb}`;
    check('each GPU client counts once however many files it has open', sumOf(reader.read(42)) === '1050/400');
    check('only the GPU files are read again', reader.fds.size === 2 && sumOf(reader.read(42)) === '1050/400');
    const seven = [...reader.fds].find(([, client]) => client.endsWith(' 7'))[0];
    GLib.unlink(`${dir}/${seven}`);
    check('a client whose file closed is found by its other one', sumOf(reader.read(42)) === '1050/400');
    GLib.file_set_contents(`${dir}/11`, 'drm-client-id:\t8\ndrm-memory-vram:\t50 KiB\n');
    check('shared memory is unknown when one client does not tell', sumOf(reader.read(42)) === '1050/null');
    for (const fd of [9, 10, 11]) if (String(fd) !== seven) GLib.unlink(`${dir}/${fd}`);
    GLib.file_set_contents(`${dir}/12`, amdgpu(9, 70, 0));
    check('a reopened GPU file is found again at once', sumOf(reader.read(42)) === '70/0');
    // A driver that reports nothing: the files are not all read again every time.
    GLib.file_set_contents(`${dir}/12`, 'drm-client-id:\t9\n');
    const none = new GraphicsMemory(root);
    let lists = 0;
    const list = none._list;
    none._list = () => { lists++; return list.call(none); };
    for (let i = 0; i < 12; i++) none.read(42);
    check('without graphics figures the whole list is read once in twelve', lists === 1 && none.read(42) === null && lists === 2);
    check('a process that is gone has no graphics memory', reader.read(43) === null);
    for (const f of ['42/fdinfo/0', '42/fdinfo/12']) GLib.unlink(`${root}/${f}`);
    for (const d of ['42/fdinfo', '42', '']) GLib.rmdir(`${root}/${d}`);

    const nested = { pid: 5, name: 'workspace-core', unit: 'app.scope' };
    const session = { pid: 6, name: 'workspace-core', unit: 'workspace-compositor.service' };
    check('the session compositor wins over a nested one', findCompositor([nested, session]) === session && findCompositor([nested]) === nested && findCompositor([]) === null);
}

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

// Single-observation exits and initial CPU accounting
{
    check('kernel uptime parses float seconds', Math.abs(parseKernelUptimeSecs('1234.56 5678.90\n') - 1234.56) < 1e-9);
    check('bad kernel uptime yields null', parseKernelUptimeSecs('') === null && parseKernelUptimeSecs('abc') === null);

    // Born 0.4s ago during 1s sampling with 32 ticks => 80% burst peak, 32% interval aggregate.
    const born = initialCpuSample(32, 99960, 1000.0, 1.0);
    check('process born during sampling separates lifetime peak CPU from interval aggregate CPU',
        born.measured === true && Math.abs(born.peakCpu - 80) < 1e-6 && Math.abs(born.intervalCpu - 32) < 1e-6);

    // Long-lived process (alive 500s) first seen => unmeasured (never fabricates 0% peak).
    const old = initialCpuSample(1200, 50000, 1000.0, 1.0);
    check('long-lived first observation is marked unmeasured', old.measured === false && old.peakCpu === 0 && old.intervalCpu === 0);

    // End-to-end Sampler fixture for single-observation exits.
    let nowSec = 100.0;
    let uptimeSec = 1000.0;
    let current = [];
    const sampler = new Sampler({
        scan: () => current,
        readStatus: () => 'VmRSS:\t 24000 kB\n',
        readRollup: () => 'Rss: 24000 kB\nPss: 18000 kB\nPrivate_Clean: 2000 kB\nPrivate_Dirty: 14000 kB\n',
        readUptime: () => `${uptimeSec.toFixed(2)} 0.00\n`,
        nowFn: () => nowSec,
    });

    // Tick 1 (startup): pre-existing helper alive 300s (starttime 70000 = 700s), observed once.
    current = [{
        pid: 700, comm: 'workspace-shot', argv: ['gjs', '-m', '/usr/lib/workspace/workspace-shot/shot.js'],
        unit: 'app.slice', name: 'workspace-shot', kind: 'js', role: 'component',
        stat: { state: 'S', ppid: 1, utime: 250, stime: 50, threads: 4, starttime: 70000 },
    }];
    sampler.tick();

    // Tick 2: pre-existing helper exited before a 2nd sample; a new burst process starts 0.4s ago with 40 ticks.
    nowSec = 101.0;
    uptimeSec = 1001.0;
    current = [{
        pid: 701, comm: 'workspace-scrat', argv: ['/usr/lib/workspace/workspace-scratch', 'run'],
        unit: 'workspace-scratch.service', name: 'workspace-scratch', kind: 'rust', role: 'scratch cleaner',
        stat: { state: 'R', ppid: 1, utime: 35, stime: 5, threads: 1, starttime: 100060 },
    }];
    const r2 = sampler.tick();
    const unmeasuredExit = r2.recentExits.find((e) => e.pid === 700);
    check('single-observation pre-existing exit keeps null peakCpu instead of fake 0%',
        unmeasuredExit?.peakCpu === null && formatRecentExit(unmeasuredExit).includes('CPU n/a'));
    check('single-observation process born during sampling attributes lifetime burst peak and interval aggregate CPU separately',
        r2.recentPeak?.name === 'workspace-scratch'
        && Math.abs(r2.recentPeak.cpu - 100) < 1e-6
        && Math.abs(r2.procs[0].cpu - 40) < 1e-6
        && Math.abs(r2.summary.totalCpu - 40) < 1e-6
        && Math.abs(r2.totals.rust.cpu - 40) < 1e-6);

    // Tick 3: burst process exits before a second observation.
    nowSec = 102.0;
    uptimeSec = 1002.0;
    current = [];
    const r3 = sampler.tick();
    const burstExit = r3.recentExits.find((e) => e.pid === 701);
    check('short-lived burst observed once records real peakCpu on exit',
        burstExit && Math.abs(burstExit.peakCpu - 100) < 1e-6 && formatRecentExit(burstExit).includes('peak 100% CPU'));
}

// peakPssKb stays separate from RSS when smaps_rollup becomes or stays unreadable
{
    let nowSec = 200.0;
    let uptimeSec = 2000.0;
    let current = [];
    let statusByPid = {};
    let rollupByPid = {};
    const memSampler = new Sampler({
        scan: () => current,
        readStatus: (pid) => statusByPid[pid] ?? '',
        readRollup: (pid) => rollupByPid[pid] ?? '',
        readUptime: () => `${uptimeSec.toFixed(2)} 0.00\n`,
        nowFn: () => nowSec,
    });

    current = [
        {
            pid: 800, comm: 'workspace-bar', argv: ['gjs', '-m', '/usr/lib/workspace/workspace-bar/bar.js'],
            unit: 'workspace-bar.service', name: 'workspace-bar', kind: 'js', role: 'bars',
            stat: { state: 'S', ppid: 1, utime: 100, stime: 10, threads: 3, starttime: 100000 },
        },
        {
            pid: 801, comm: 'workspace-shot', argv: ['gjs', '-m', '/usr/lib/workspace/workspace-shot/shot.js'],
            unit: 'app.slice', name: 'workspace-shot', kind: 'js', role: 'component',
            stat: { state: 'S', ppid: 1, utime: 50, stime: 5, threads: 2, starttime: 100000 },
        },
    ];
    statusByPid = {
        800: 'VmRSS:\t 24576 kB\n',
        801: 'VmRSS:\t 32768 kB\n',
    };
    rollupByPid = {
        800: 'Rss: 24576 kB\nPss: 20480 kB\nPrivate_Clean: 2048 kB\nPrivate_Dirty: 14336 kB\n',
        801: '',
    };
    memSampler.tick();

    // Tick 2: pid 800 grows RSS to 81920 kB (>1% delta forces rollup reread) and rollup becomes unreadable;
    // pid 801 remains unreadable at 32768 kB RSS.
    nowSec = 201.0;
    uptimeSec = 2001.0;
    statusByPid = {
        800: 'VmRSS:\t 81920 kB\n',
        801: 'VmRSS:\t 32768 kB\n',
    };
    rollupByPid = { 800: '', 801: '' };
    memSampler.tick();

    // Tick 3: both exit.
    nowSec = 202.0;
    uptimeSec = 2002.0;
    current = [];
    const rExit = memSampler.tick();
    const mixedExit = rExit.recentExits.find((e) => e.pid === 800);
    const rssOnlyExit = rExit.recentExits.find((e) => e.pid === 801);
    const mixedLabel = mixedExit ? formatRecentExit(mixedExit) : '';
    const rssOnlyLabel = rssOnlyExit ? formatRecentExit(rssOnlyExit) : '';
    check('unreadable smaps_rollup never mixes RSS into peakPssKb',
        mixedExit?.peakPssKb === 20480
        && mixedExit.peakRssKb === 81920
        && mixedLabel.includes('20.0 MB PSS')
        && !mixedLabel.includes('80.0'));
    check('RSS-only exit keeps peakPssKb null and labels fallback as RSS',
        rssOnlyExit?.peakPssKb === null
        && rssOnlyExit.peakRssKb === 32768
        && rssOnlyLabel.includes('32.0 MB RSS'));
}

// Missing VmRSS keeps peakRssKb null so CPU-notable exits print "mem n/a" instead of "0.0 MB RSS"
{
    check('parseRssKbOrNull returns null on missing or empty status text',
        parseRssKbOrNull('') === null
        && parseRssKbOrNull('Name: foo\n') === null
        && parseRssKbOrNull('VmRSS:\t 1234 kB\n') === 1234);

    let nowSec = 300.0;
    let uptimeSec = 3000.0;
    let current = [];
    const noMemSampler = new Sampler({
        scan: () => current,
        readStatus: () => '',
        readRollup: () => '',
        readUptime: () => `${uptimeSec.toFixed(2)} 0.00\n`,
        nowFn: () => nowSec,
    });

    noMemSampler.tick();

    // Tick 2: short-lived CPU burst (0.4s old, 40 ticks => 100%) whose memory files vanished mid-scan.
    nowSec = 301.0;
    uptimeSec = 3001.0;
    current = [{
        pid: 802, comm: 'workspace-scrat', argv: ['/usr/lib/workspace/workspace-scratch', 'run'],
        unit: 'workspace-scratch.service', name: 'workspace-scratch', kind: 'rust', role: 'scratch cleaner',
        stat: { state: 'R', ppid: 1, utime: 35, stime: 5, threads: 1, starttime: 300060 },
    }];
    noMemSampler.tick();

    // Tick 3: process exited.
    nowSec = 302.0;
    uptimeSec = 3002.0;
    current = [];
    const r3 = noMemSampler.tick();
    const burstNoMemExit = r3.recentExits.find((e) => e.pid === 802);
    const label = burstNoMemExit ? formatRecentExit(burstNoMemExit) : '';
    check('CPU burst with unreadable status and rollup keeps peakPssKb and peakRssKb null',
        burstNoMemExit
        && Math.abs(burstNoMemExit.peakCpu - 100) < 1e-6
        && burstNoMemExit.peakPssKb === null
        && burstNoMemExit.peakRssKb === null
        && label.includes('peak 100% CPU')
        && label.includes('mem n/a')
        && !label.includes('0.0 MB RSS'));
}

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all procs checks passed');
