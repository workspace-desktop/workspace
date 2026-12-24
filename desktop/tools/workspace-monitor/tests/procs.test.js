// Headless: gjs -m tools/workspace-monitor/tests/procs.test.js
import System from 'system';
import { classify, parseStat, parseRssKb, parsePssKb, parseUnit, cpuPercent, sameProcess, CLK_TCK } from '../lib/procs.js';

let failures = 0;
const check = (name, ok) => { if (ok) print(`ok - ${name}`); else { failures++; print(`FAIL - ${name}`); } };

// Captured from a live session (2026-08-30).
check('workspace-core is Rust', classify(['/home/test-user/.local/lib/workspace/workspace-core', '--tty'], 'workspace-core')?.kind === 'rust');
const bar = classify(['gjs', '-m', '/home/test-user/.local/lib/workspace/workspace-bar/bar.js'], 'gjs');
check('the bar is JS, named by component dir', bar?.kind === 'js' && bar.name === 'workspace-bar' && bar.role === 'component');
const grid = classify(['gjs', '-m', '/home/test-user/.local/lib/workspace/workspace-grid/grid.js', '--start-hidden'], 'gjs');
check('a pre-warmed grid is flagged', grid?.name === 'workspace-grid' && grid.role === 'pre-warmed');
const prewarmed = classify(['gjs', '-m', '/home/test-user/.local/lib/workspace/workspace-grid/grid.js', '--prewarm'], 'gjs');
check('a grid the overview started with --prewarm is flagged', prewarmed?.role === 'pre-warmed');
check('xwayland-satellite by truncated comm, in our unit', classify(['/usr/bin/xwayland-satellite', ':12'], 'xwayland-satell', { unit: 'workspace-xwayland.service' })?.kind === 'x11');
check('xwayland-satellite as the Core\'s child (dev supervisor)', classify(['/usr/bin/xwayland-satellite', ':12'], 'xwayland-satell', { parentComm: 'workspace-core' })?.kind === 'x11');
check('a host desktop\'s satellite is not ours', classify(['/usr/bin/xwayland-satellite', ':1'], 'xwayland-satell', { unit: 'app-foo.scope', parentComm: 'systemd' }) === null);
check('Xwayland under our satellite', classify(['/usr/bin/Xwayland', ':12', '-rootless'], 'Xwayland', { parentComm: 'xwayland-satell' })?.kind === 'x11');
check('a host GNOME Xwayland is not ours', classify(['/usr/bin/Xwayland', ':0'], 'Xwayland', { parentComm: 'gnome-shell' }) === null);
check('a dev checkout path classifies too', classify(['gjs', '-m', '/home/x/Projects/Workspace/desktop/workspace-shot/shot.js'], 'gjs')?.name === 'workspace-shot');
check('an unrelated gjs is not ours', classify(['gjs', '-m', '/usr/share/gnome-shell/foo.js'], 'gjs') === null);
check('a shell is not ours', classify(['/usr/bin/zsh', '-c', 'x'], 'zsh') === null);
check('an editor opened on a payload file is not ours', classify(['/usr/bin/vim', '/home/test-user/.local/lib/workspace/workspace-bar/bar.js'], 'vim') === null);
check('a build script mentioning the payload is not ours', classify(['/usr/bin/python3', '-c', 'open("/home/x/.local/lib/workspace/workspace-core")'], 'python3') === null);
check('a payload script run by sh is a helper', classify(['/bin/sh', '/home/test-user/.local/lib/workspace/tools/workspace-monitor/run-monitor.sh'], 'sh')?.role === 'helper');
check('a payload binary is a helper named by its directory', classify(['/home/test-user/.local/lib/workspace/tools/foo', '--x'], 'foo')?.name === 'tools');
check('workspace-resolver is Rust', classify(['/usr/lib/workspace/workspace-resolver'], 'workspace-resolver')?.kind === 'rust');

// /proc/<pid>/stat with a comm containing spaces and parens.
const stat = '4242 (my (odd) name) S 1 4242 4242 0 -1 4194560 100 0 0 0 350 120 0 0 20 0 18 0 123456 400000000 36953 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0';
const p = parseStat(stat);
check('stat: state', p?.state === 'S');
check('stat: ppid', p?.ppid === 1);
check('stat: utime/stime', p?.utime === 350 && p?.stime === 120);
check('stat: threads', p?.threads === 18);
check('stat: starttime', p?.starttime === 123456);
check('stat: garbage → null', parseStat('nonsense') === null);
check('CLK_TCK is the Linux USER_HZ', CLK_TCK === 100);

check('VmRSS parses', parseRssKb('Name:\tworkspace-core\nVmRSS:\t  147812 kB\nThreads:\t18\n') === 147812);
check('VmRSS absent → 0', parseRssKb('Name:\tx\n') === 0);
check('Pss parses', parsePssKb('Rss:   147812 kB\nPss:    67939 kB\n') === 67939);
check('Pss absent → null', parsePssKb('') === null);
check('unit from cgroup', parseUnit('0::/user.slice/user-1000.slice/user@1000.service/app.slice/workspace-bar.service\n') === 'workspace-bar.service');
check('unit: compositor in session.slice', parseUnit('0::/user.slice/user-1000.slice/user@1000.service/session.slice/workspace-compositor.service') === 'workspace-compositor.service');

// The sampler's arithmetic, without /proc.
check('cpu: the first sample is 0', cpuPercent(undefined, 500, 10.0) === 0);
check('cpu: 50 ticks over one second of one core is 50%', Math.abs(cpuPercent({ ticks: 100, at: 9.0 }, 150, 10.0) - 50) < 1e-9);
check('cpu: 100 ticks over two seconds is 50%', Math.abs(cpuPercent({ ticks: 0, at: 8.0 }, 100, 10.0) - 50) < 1e-9);
check('cpu: a tick regression clamps to 0', cpuPercent({ ticks: 200, at: 9.0 }, 150, 10.0) === 0);
check('cpu: no time elapsed is 0, not NaN', cpuPercent({ ticks: 100, at: 10.0 }, 150, 10.0) === 0);
check('same process while starttime matches', sameProcess({ starttime: 4242 }, { starttime: 4242 }) === true);
check('a recycled pid is a different process', sameProcess({ starttime: 4242 }, { starttime: 9000 }) === false);
check('no previous sample is not the same process', sameProcess(undefined, { starttime: 1 }) === false);
check('stat: too few fields → null', parseStat('1 (x) S 1') === null);

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all procs checks passed');
