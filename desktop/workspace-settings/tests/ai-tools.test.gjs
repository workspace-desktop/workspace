// gjs -m desktop/workspace-settings/tests/ai-tools.test.gjs
// Versions, installs and updates with fake tools in a scratch home and a fake
// registry on this computer. The last part runs the Settings page itself.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { exists, fakeServer, fakeTools, link, npmPath, read, runIsolated, script, sleep, write } from './ai-fixture.js';
import { installedPaths, places, programDirs, toolInfo } from '../../workspace-assistant/registry.js';
import {
    commandText, compareVersions, installPlan, installSource, installedVersion, latestVersion, logFile, logText, loginArgv, net,
    packageManagers, runPlan, runProbe, scopedArgv, signedIn, terminalArgv, uninstallPlan, updatePlan, versionIn,
} from '../lib/ai-tools.js';

let count = 0;
const check = (value, name) => {
    if (!value) throw new Error(name);
    count++;
};
const same = (a, b, name) => check(JSON.stringify(a) === JSON.stringify(b), `${name}: ${JSON.stringify(a)}`);

async function withPreload(run) {
    const preload = GLib.getenv('LD_PRELOAD');
    GLib.setenv('LD_PRELOAD', 'libgtk4-layer-shell.so.0', true);
    try {
        await run();
    } finally {
        if (preload) GLib.setenv('LD_PRELOAD', preload, true);
        else GLib.unsetenv('LD_PRELOAD');
    }
}

function versions() {
    check(versionIn(`1.2.3-${'x'.repeat(5000)}`) === null, 'reject long prerelease names');
    const order = ['0.9.9', '1.0.0-alpha', '1.0.0-alpha.1', '1.0.0-alpha.beta', '1.0.0-beta.2', '1.0.0-beta.11', '1.0.0-rc.1', '1.0.0', '1.2.0', '1.10.0', '2.0.0'];
    for (let i = 1; i < order.length; i++) {
        check(compareVersions(order[i - 1], order[i]) < 0 && compareVersions(order[i], order[i - 1]) > 0, `${order[i - 1]} before ${order[i]}`);
        check(compareVersions(order[i], order[i]) === 0, order[i]);
    }
    same(['codex-cli 0.177.4', '2.1.347 (Claude Code)', 'v1.63.0\n', 'no version', null, '1.0.0-beta.2'].map(versionIn),
        ['0.177.4', '2.1.347', '1.63.0', null, null, '1.0.0-beta.2'], 'versions in text');
}

function sources(home) {
    const from = (id, path, canWrite = () => true) => {
        const s = installSource(toolInfo(id), path, { canWrite });
        return [s.by, s.root];
    };
    same(from('codex', '/h/.bun/install/global/node_modules/@openai/codex/bin/codex.js'), ['bun', '/h/.bun'], 'bun');
    same(from('codex', '/h/.nvm/versions/node/v24/lib/node_modules/@openai/codex/bin/codex.js'), ['npm', '/h/.nvm/versions/node/v24'], 'npm');
    same(from('codex', '/usr/lib/node_modules/@openai/codex/bin/codex.js', () => false), ['system', null], 'npm as root');
    same(from('codex', '/h/.local/share/pnpm/codex'), ['pnpm', '/h/.local/share/pnpm'], 'pnpm');
    same(from('codex', '/h/.local/share/pnpm/bin/codex'), ['pnpm', '/h/.local/share/pnpm'], 'pnpm 11');
    same(from('claude-code', '/home/linuxbrew/.linuxbrew/Caskroom/claude-code/2.1.0/claude'), ['brew', '/home/linuxbrew/.linuxbrew'], 'Homebrew');
    same(from('claude-code', '/h/.local/share/claude/versions/2.1.0'), ['self', null], "the vendor's installer");
    same(from('claude-code', '/usr/bin/claude'), ['system', null], 'a system package');
    same(from('claude-code', '/opt/claude-code/bin/claude'), ['system', null], 'an AUR package in /opt');
    same(from('grok', '/h/.volta/bin/grok'), ['manager', null], 'Volta');
    same(from('grok', '/nix/store/x-grok/bin/grok'), ['manager', null], 'Nix');
    for (const [path, label] of [['/usr/bin/mise', 'mise'], ['/usr/bin/volta-shim', 'Volta']]) {
        const { by, label: got } = installSource(toolInfo('pi'), path, { canWrite: () => false });
        same([by, got], ['manager', label], `${label} from the distribution`);
    }
    same(from('codex', '/h/code/codex/target/release/codex'), ['unknown', null], 'built by hand');
    link(`${home}/x/codex`, `${home}/.bun/install/global/node_modules/@openai/codex/bin/codex`);
    check(installSource(toolInfo('codex'), `${home}/x/codex`).by === 'bun', 'links are followed');
}

function plans() {
    const all = { bun: '/b/bun', npm: '/n/npm', pnpm: '/p/pnpm', brew: '/w/brew', node: '26.1.0', npmMajor: 12, npmPrefix: '/h/.local' };
    const update = (id, path, managers = all) => {
        const tool = toolInfo(id);
        return updatePlan(tool, installSource(tool, path, { canWrite: () => true }), path, managers);
    };
    const bunCodex = '/h/.bun/install/global/node_modules/@openai/codex/bin/codex.js';
    same(update('codex', bunCodex), { argv: ['/b/bun', 'add', '-g', '@openai/codex@latest'], env: { BUN_INSTALL: '/h/.bun' } }, 'bun update');
    same(update('codex', '/h/x/lib/node_modules/@openai/codex/bin/codex.js').argv,
        ['/n/npm', 'install', '-g', '--prefix', '/h/x', '--no-fund', '--no-audit', '@openai/codex@latest'], 'npm update stays in its folder');
    same(update('codex', '/h/.local/share/pnpm/codex'), { argv: ['/p/pnpm', 'add', '-g', '@openai/codex@latest'], env: { PNPM_HOME: '/h/.local/share/pnpm' } }, 'pnpm update');
    same(update('claude-code', '/w/Caskroom/claude-code@latest/2.1.0/claude').argv, ['/w/brew', 'upgrade', 'claude-code@latest'], 'Homebrew update');
    same(update('claude-code', '/h/.local/share/claude/versions/2.1.0').argv, ['/h/.local/share/claude/versions/2.1.0', 'update'], 'own updater');
    check(update('muse', '/h/.local/bin/muse').itself, 'a tool that updates itself');
    for (const [id, path] of [['claude-code', '/usr/bin/claude'], ['grok', '/h/.volta/bin/grok'], ['codex', '/h/code/codex']]) {
        const plan = update(id, path);
        check(!plan.argv && plan.why, `no command for ${path}`);
    }
    check(!update('opencode', '/h/.bun/install/global/node_modules/opencode-ai/bin/opencode').argv, 'another package is not replaced');
    check(!update('codex', bunCodex, { ...all, bun: null }).argv, 'no command without bun');
    const own = (id, version, newest) => updatePlan(toolInfo(id), { by: 'self', real: '/x' }, '/x', all, version, newest);
    check(!own('copilot', '0.0.395').argv && own('copilot', '0.0.396').argv[1] === 'update', 'Copilot introduced update in 0.0.396');
    check(!own('opencode', '1.2.3', '2.0.0').argv && own('opencode', '2.0.0', '2.0.1').argv[1] === 'upgrade', 'OpenCode 2 migration is explicit');

    const install = (id, managers) => installPlan(toolInfo(id), managers);
    same(install('opencode', all).argv, ['/b/bun', 'add', '-g', '--trust', '@opencode/cli@latest'], 'install with bun');
    const noBun = { ...all, bun: null };
    same(install('opencode', noBun).argv.slice(-2), ['--allow-scripts=@opencode/cli', '@opencode/cli@latest'], 'npm 12 allows one script');
    same(install('opencode', { ...noBun, npmMajor: 11 }).argv.slice(-2), ['--no-audit', '@opencode/cli@latest'], 'npm 11');
    check(install('pi', noBun).argv.includes('--ignore-scripts'), 'a package that asks for no scripts');
    check(install('pi', { ...all, node: '18.0.0' }).why.includes('22.19 or newer') && install('pi', { ...all, node: null }).why.includes('needs Node.js'), 'Node.js too old or missing');
    check(install('opencode', { ...noBun, npm: null }).why, 'no package manager');
    check(install('goose', all).site && install('grok', all).site, 'not on npm');
    for (const id of ['opencode', 'codex', 'pi', 'qwen-code']) {
        check(!install(id, noBun).argv.some((a) => /sudo|pkexec|curl|^(sh|bash)$/.test(a)), `${id} needs no root or shell`);
    }
}

function words() {
    same(scopedArgv(['/b/bun', 'add'], false), ['setsid', '--', '/b/bun', 'add'], 'without systemd');
    const scoped = scopedArgv(['/b/bun', 'add'], true);
    check(scoped.includes('--scope') && scoped.includes('--unit=workspace-ai-tools.scope') && scoped.slice(-3).join(' ') === '-- /b/bun add', 'own scope');
    check(commandText(['/h/.bun/bin/bun', 'add', '-g', "it's"]) === `/h/.bun/bin/bun add -g 'it'\\''s'`, 'command as text');
    const has = (...names) => (n) => (names.includes(n) ? `/usr/bin/${n}` : null);
    same(terminalArgv(['codex', 'login'], has('kgx', 'ghostty')), ['/usr/bin/kgx', '--', 'codex', 'login'], 'terminal');
    same(terminalArgv(['x'], has('foot')), ['/usr/bin/foot', 'x'], 'terminal without a separator');
    check(terminalArgv(['x'], has()) === null, 'no terminal');
    same(loginArgv(toolInfo('codex'), '/h/codex', ['/a', '/b']), ['/usr/bin/env', 'PATH=/a:/b', '/h/codex', 'login'], 'sign in command');
    const log = logFile('test');
    write(log, '');
    check(logText(log) === '', 'empty log');
    write(log, '\x1b[32mgreen\x1b[0m\n10%\r20%\rdone\x07\n\x1b]0;title\x07end');
    check(logText(log) === 'green\ndone\nend', `log text: ${JSON.stringify(logText(log))}`);
    write(log, 'x'.repeat(200_000));
    const start = GLib.get_monotonic_time();
    check(logText(log).length === 64 * 1024 && logText('/nothing') === '', 'long and missing logs');
    check(GLib.get_monotonic_time() - start < 200_000, 'a long line does not stall the page');
    const separators = '\u2028\u2029'.repeat(10000);
    write(log, `${separators}\nfirst\u2028second\rlast`);
    const before = GLib.get_monotonic_time();
    check(logText(log) === `${separators}\nlast`, 'only a newline ends a progress line');
    check(GLib.get_monotonic_time() - before < 200_000, 'Unicode separators do not stall the page');
    write(log, 'old\rnext\r\nlast\rline');
    check(logText(log) === 'next\nline' && logText(log, 4) === 'line', 'progress, Windows line ends and a short tail');
}

async function checks(home, tools) {
    const dirs = places.dirs;
    const source = (id, path) => installSource(toolInfo(id), path);
    const codex = `${home}/.bun/bin/codex`;
    check(await installedVersion(toolInfo('codex'), source('codex', codex), codex) === '0.1.0' && !(read(`${home}/calls`) ?? '').includes('codex'), 'version from package.json, not started');
    tools.claude('2.1.0');
    const claude = `${home}/.local/bin/claude`;
    check(await installedVersion(toolInfo('claude-code'), source('claude-code', claude), claude) === '2.1.0', 'version from the path');
    tools.program(`${home}/.local/bin/agy`, 'agy 1.5.30');
    check(await installedVersion(toolInfo('antigravity'), source('antigravity', `${home}/.local/bin/agy`), `${home}/.local/bin/agy`) === '1.5.30', 'version from --version');
    tools.program(`${home}/bad/agy`, '');
    check(await installedVersion(toolInfo('antigravity'), source('antigravity', `${home}/bad/agy`), `${home}/bad/agy`) === null, 'no version');

    const probe = `${home}/probe`;
    for (const fd of [1, 2]) {
        script(probe, `echo 1.2.3; head -c 300000 /dev/zero | tr '\\0' x >&${fd}`);
        check(await installedVersion(toolInfo('antigravity'), { real: probe }, probe) === null, `reject oversized output on fd ${fd}`);
    }
    script(probe, 'test -z "$LD_PRELOAD" && echo 1.2.3');
    await withPreload(async () => {
        check(await installedVersion(toolInfo('antigravity'), { real: probe }, probe) === '1.2.3', 'probes omit the GTK preload');
    });

    const big = `{"version":"9.9.9","x":"${'x'.repeat(300_000)}"}`;
    const pages = { [npmPath('@openai/codex')]: '{"version":"0.2.0"}', [npmPath('@google/gemini-cli')]: 'not json', [npmPath('@qwen-code/qwen-code')]: big,
        '/cli/unified/latest': '2.0.21\n', '/repos/aaif-goose/goose/releases/latest': '{"tag_name":"v1.63.0"}' };
    const server = fakeServer(pages);
    net.origin = server.url;
    const latest = (id, real = '/x', options) => latestVersion(toolInfo(id), { real }, options);
    check(await latest('codex') === '0.2.0', 'newest version');
    pages[npmPath('@openai/codex')] = '{"version":"0.3.0"}';
    check(await latest('codex') === '0.2.0' && server.requests.length === 1, 'kept for a while');
    check(await latest('codex', '/x', { refresh: true }) === '0.3.0', 'asked again');
    check(await latest('gemini-cli') === null && await latest('qwen-code') === null && await latest('pi') === null, 'broken, too long and missing answers');
    check(await latest('grok', '/h/agent-host-2.0.1-x') === '2.0.21' && await latest('goose') === '1.63.0', 'other sources');
    const asked = server.requests.length;
    check(await latest('muse') === null && server.requests.length === asked, 'nothing to ask');
    check(server.requests.every((r) => /user-agent: workspace-settings\r/i.test(r) && !/cookie|authorization|silas/i.test(r)), 'requests say nothing about the user');
    server.stop();
    check(await latest('codex', '/x', { refresh: true }) === null, 'offline');
    net.origin = null;

    check(await signedIn(toolInfo('claude-code'), claude) === true, 'signed in');
    tools.claude('2.1.1', 1);
    check(await signedIn(toolInfo('claude-code'), `${home}/.local/share/claude/versions/2.1.1`) === false, 'signed out');
    tools.claude('2.1.2', 2);
    check(await signedIn(toolInfo('claude-code'), `${home}/.local/share/claude/versions/2.1.2`) === null, 'not known');
    check(await signedIn(toolInfo('opencode'), claude) === null, 'no status command');

    const managers = await packageManagers({ dirs });
    check(managers.bun.startsWith(home) && managers.npmMajor === 12 && managers.node === '26.1.0', 'package managers');
    check(managers.npmPrefix === `${home}/.local`, 'a prefix only root can write is not used');

    // Reading npm's own package.json avoids starting npm --version.
    write(`${home}/pkg-npm/lib/node_modules/npm/package.json`, '{"version":"11.4.2"}');
    script(`${home}/pkg-npm/lib/node_modules/npm/bin/npm-cli.js`, 'echo ran >> "$HOME/npm-ran"; echo 9.0.0');
    link(`${home}/pkg-npm/bin/npm`, '../lib/node_modules/npm/bin/npm-cli.js');
    const pkgManagers = await packageManagers({ dirs: [`${home}/pkg-npm/bin`], probeNode: false, probePrefix: false });
    check(pkgManagers.npmMajor === 11 && !exists(`${home}/npm-ran`), 'npm major read from package.json without spawning npm');

    const fdCount = () => {
        const dir = GLib.Dir.open('/proc/self/fd', 0);
        let count = 0;
        while (dir.read_name() !== null) count++;
        dir.close();
        return count;
    };
    const before = fdCount();
    for (let i = 0; i < 12; i++) await runProbe(['/usr/bin/true']);
    check(fdCount() <= before + 2, 'probes close their pipes without waiting for garbage collection');

    for (const end of ['wait', 'exit']) for (const reason of ['cancel', 'timeout', 'output']) {
        const file = `${home}/child-${end}-${reason}`;
        script(probe, `(sleep 0.1; ${reason === 'output' ? 'echo too-much;' : ''} exec sleep 4) &
echo $! > "${file}"
${end}`);
        const cancel = new Gio.Cancellable();
        const result = runProbe([probe], { cancel, limit: 4, timeoutMs: reason === 'timeout' ? 1000 : 3000 });
        for (let i = 0; i < 100 && !read(file); i++) await sleep(10);
        check(read(file), `launcher started a child before ${reason}`);
        const pid = read(file).trim();
        if (reason === 'cancel') {
            await sleep(50);
            cancel.cancel();
        }
        const res = await result;
        check(reason === 'cancel' ? res.cancelled : reason === 'timeout' ? res.timedOut : res.stderr === 'Too much output', reason);
        for (let i = 0; i < 50 && read(`/proc/${pid}/cmdline`); i++) await sleep(10);
        check(!read(`/proc/${pid}/cmdline`), `${reason} stops the launcher's child after ${end}`);
    }

    // Cancelling installedVersion and signedIn stops the child right away.
    script(`${home}/slow-probe`, 'echo $$ > "$HOME/probe-pid"; exec sleep 30');
    const c1 = new Gio.Cancellable();
    const p1 = installedVersion(toolInfo('antigravity'), { real: `${home}/slow-probe` }, `${home}/slow-probe`, { dirs, cancel: c1 });
    await started(() => read(`${home}/probe-pid`), p1);
    const pid1 = read(`${home}/probe-pid`).trim();
    c1.cancel();
    check(await p1 === null, 'cancelled installedVersion returns null');
    for (let i = 0; i < 50 && exists(`/proc/${pid1}/cmdline`) && read(`/proc/${pid1}/cmdline`); i++) await sleep(10);
    check(!read(`/proc/${pid1}/cmdline`), 'cancelled installedVersion child is killed');

    GLib.unlink(`${home}/probe-pid`);
    const c2 = new Gio.Cancellable();
    const p2 = signedIn(toolInfo('claude-code'), `${home}/slow-probe`, { dirs, cancel: c2 });
    await started(() => read(`${home}/probe-pid`), p2);
    const pid2 = read(`${home}/probe-pid`).trim();
    c2.cancel();
    check(await p2 === null, 'cancelled signedIn returns null');
    for (let i = 0; i < 50 && exists(`/proc/${pid2}/cmdline`) && read(`/proc/${pid2}/cmdline`); i++) await sleep(10);
    check(!read(`/proc/${pid2}/cmdline`), 'cancelled signedIn child is killed');
}

/** Wait for the sign that a program runs. Fails when its command ends first, or after 30 s. */
async function started(sign, command) {
    let ended = null;
    command.then((r) => { ended = JSON.stringify(r); }, (e) => { ended = `${e}`; });
    for (let i = 0; i < 3000; i++) {
        if (sign()) return;
        if (ended !== null) throw new Error(`the program ended before it wrote its sign: ${ended}`);
        await sleep(10);
    }
    throw new Error('the program did not write its sign');
}

async function jobs(home, tools) {
    const calls = () => read(`${home}/calls`) ?? '';
    const managers = await packageManagers();
    const plan = installPlan(toolInfo('opencode'), managers);
    write(`${home}/newest`, '2.5.1');
    let result = await runPlan('opencode', plan, new Gio.Cancellable());
    check(result.ok && calls().includes('bun add -g --trust @opencode/cli@latest'), 'install');
    check(logText(logFile('opencode')).includes('Installed @opencode/cli'), `output kept: ${logText(logFile('opencode'))}`);
    check(exists(`${home}/.bun/bin/opencode`), 'the program is there');

    write(`${home}/mode`, 'fail');
    result = await runPlan('opencode', plan, new Gio.Cancellable());
    check(!result.ok && result.code === 1 && !result.cancelled && logText(logFile('opencode')).includes('the disk is full'), 'failure with its output');

    write(`${home}/mode`, 'slow');
    const cancel = new Gio.Cancellable();
    const running = runPlan('opencode', plan, cancel);
    await started(() => read(`${home}/child`), running);
    const child = read(`${home}/child`).trim();
    check(exists(`/proc/${child}`), 'a child is running');
    cancel.cancel();
    result = await running;
    check(result.cancelled && !result.ok, 'cancelled');
    for (let i = 0; i < 100 && exists(`/proc/${child}/cmdline`) && read(`/proc/${child}/cmdline`); i++) await sleep(20);
    check(!read(`/proc/${child}/cmdline`), 'its children are gone too');

    GLib.unlink(`${home}/child`);
    result = await runPlan('opencode', plan, new Gio.Cancellable(), { seconds: 1 });
    check(result.timedOut && !result.ok, 'time limit');
    GLib.unlink(`${home}/mode`);
    result = await runPlan('opencode', { argv: ['/nothing/here'], env: {} }, new Gio.Cancellable());
    check(!result.ok && !result.cancelled, 'missing program');
    // With systemd, stand-ins for systemd-run and systemctl: a scope of its own, one at a time.
    const bin = `${GLib.getenv('FIXTURE')}/bin`;
    script(`${bin}/systemd-run`, `[ -e "$HOME/scope" ] && { echo "Failed to start transient scope unit: Unit workspace-ai-tools.scope was already loaded or has a fragment file." >&2; exit 1; }
while [ "$1" != -- ]; do shift; done; shift
echo $$ > "$HOME/scope"; exec "$@"`);
    script(`${bin}/systemctl`, `case "$*" in *is-active*) [ -e "$HOME/scope" ]; exit;; esac; echo "$*" >> "$HOME/systemctl"; pid=$(cat "$HOME/scope"); unlink "$HOME/scope"; kill -TERM "$pid"`);
    script(`${home}/nap`, 'exec sleep 60');
    const nap = { argv: [`${home}/nap`], env: {} };
    const stopNap = new Gio.Cancellable();
    const napping = runPlan('nap', nap, stopNap, { systemd: true });
    await started(() => exists(`${home}/scope`), napping);
    GLib.file_set_contents(logFile('nap'), 'what the first one wrote');
    result = await runPlan('nap', nap, new Gio.Cancellable(), { systemd: true });
    check(result.busy && !result.ok, 'a second one is refused');
    check(read(logFile('nap')) === 'what the first one wrote' && !exists(`${home}/systemctl`), 'and leaves the first one and its log alone');
    stopNap.cancel();
    result = await napping;
    check(result.cancelled && !result.busy && read(`${home}/systemctl`).startsWith('--user stop workspace-ai-tools.scope'), 'stopping stops the scope');
    // Without systemd, a child that ignores the first signal must not outlive the command.
    script(`${home}/deaf`, `sh -c 'trap "" TERM; echo $$ > "$HOME/deaf-pid"; while :; do sleep 0.1; done' & wait`);
    const stopDeaf = new Gio.Cancellable();
    const deaf = runPlan('deaf', { argv: [`${home}/deaf`], env: {} }, stopDeaf, { systemd: false });
    await started(() => exists(`${home}/deaf-pid`) && read(`${home}/deaf-pid`), deaf);
    stopDeaf.cancel();
    result = await deaf;
    const state = `/proc/${read(`${home}/deaf-pid`).trim()}/stat`; // A container may leave a zombie.
    check(result.cancelled && (!exists(state) || /\) Z /.test(read(state))), 'cancelling waits until every process is gone');
    // Arguments stay arguments.
    script(`${home}/show`, 'printf "%s\\n" "$#" "$1"');
    result = await runPlan('show', { argv: [`${home}/show`, '$(touch "$HOME/hacked"); a b'], env: {} }, new Gio.Cancellable());
    check(result.ok && read(logFile('show')) === '1\n$(touch "$HOME/hacked"); a b\n' && !exists(`${home}/hacked`), 'no shell');
}

async function removals(home, tools) {
    const original = places.dirs;
    const bin = `${home}/.local/bin`;
    const kimi = `${home}/.kimi-code/bin/kimi`;
    const run = (id, plan) => runPlan(id, plan, new Gio.Cancellable(), { systemd: false });
    const hardLink = (path, copy) => Gio.Subprocess.new(['/usr/bin/ln', '-L', path, copy], Gio.SubprocessFlags.NONE).wait_check(null);
    tools.npmPackage('@openai/codex', 'codex', '1.0.0');
    const npm = uninstallPlan('codex', `${bin}/codex`);
    same(npm.argv, [`${bin}/npm`, 'uninstall', '-g', '--prefix', `${home}/.local`, '--ignore-scripts', '@openai/codex'], 'remove with the original npm prefix');
    same(npm.remaining, [`${home}/.bun/bin/codex`], 'the Bun copy stays');
    check((await run('codex', npm)).ok && !exists(npm.path) && exists(npm.remaining[0]), 'only the active copy went');
    hardLink(npm.remaining[0], `${home}/.bun/cache-copy`);
    const bun = uninstallPlan('codex', npm.remaining[0]);
    check(bun.env.BUN_INSTALL === `${home}/.bun` && bun.argv.includes('remove'), 'Bun can remove a package linked to its cache');
    tools.npmPackage('@other/codex', 'codex', '1.0.0');
    check(!uninstallPlan('codex', npm.path).argv, 'unrelated package refused');
    check(!(await run('codex', bun)).ok && exists(bun.path), 'the active copy changed after approval');
    GLib.unlink(npm.path);

    const standalone = `${home}/.codex/packages/standalone`;
    const release = `${standalone}/releases/0.178.0-x86_64-unknown-linux-musl`;
    tools.program(`${release}/bin/codex`, '0.178.0');
    link(`${standalone}/current`, release);
    link(`${bin}/codex`, `${standalone}/current/bin/codex`);
    write(`${home}/.codex/settings`, 'keep');
    const native = uninstallPlan('codex', `${bin}/codex`);
    same(native.argv.slice(3), [`${bin}/codex`, `${standalone}/current`, release], 'only the active standalone release and launchers');
    check((await run('codex', native)).ok && !exists(release) && read(`${home}/.codex/settings`) === 'keep', 'a release goes to Trash with its bundled files');
    for (const [folder, manager] of [['.volta/bin', 'Volta'], ['.local/share/mise/shims', 'mise'], ['.asdf/shims', 'asdf'],
        ['.local/share/uv/tools/code/bin', 'uv'], ['.local/share/pipx/venvs/code/bin', 'pipx']]) {
        const path = `${home}/${folder}/codex`;
        tools.program(path, '1.0.0');
        const manual = uninstallPlan('codex', path);
        check(!manual.argv && manual.why.includes(manager), `remove with ${manager}`);
    }
    const kiro = `${bin}/kiro-cli`;
    tools.program(kiro, '3.0.0');
    same(uninstallPlan('kiro', kiro).argv, ['/usr/bin/gio', 'trash', '--', kiro], 'the Kiro command would sign out');

    const brew = `${home}/.linuxbrew`;
    const pnpm = `${home}/.local/share/pnpm`;
    places.dirs = [bin, pnpm, `${brew}/bin`];
    script(`${brew}/bin/brew`, 'exit 1');
    script(`${brew}/Caskroom/codex/1.0.0/codex`, '');
    link(`${brew}/bin/codex`, '../Caskroom/codex/1.0.0/codex');
    same(uninstallPlan('codex', `${brew}/bin/codex`).argv, [`${brew}/bin/brew`, 'uninstall', 'codex'], 'Homebrew cask');
    for (const id of ['amp', 'grok', 'goose']) {
        const path = `${brew}/bin/${id}`;
        const tool = toolInfo(id);
        script(`${brew}/Cellar/${id}/1/bin/${id}`, '');
        link(path, `../Cellar/${id}/1/bin/${id}`);
        check(!installedPaths(tool).includes(path) && !uninstallPlan(id, path).argv
            && !updatePlan(tool, installSource(tool, path), path, { brew: `${brew}/bin/brew` }).argv, `unrelated Homebrew ${id}`);
    }
    script(`${brew}/Cellar/block-goose-cli/1/bin/goose`, '');
    link(`${brew}/bin/goose`, '../Cellar/block-goose-cli/1/bin/goose');
    same(uninstallPlan('goose', `${brew}/bin/goose`).argv, [`${brew}/bin/brew`, 'uninstall', 'block-goose-cli'], 'the Goose assistant');
    GLib.mkdir_with_parents(`${pnpm}/global`, 0o755);
    script(`${pnpm}/pnpm`, 'exit 1');
    script(`${pnpm}/codex`, 'echo global/5/node_modules/@openai/codex/bin/codex.js');
    const p = uninstallPlan('codex', `${pnpm}/codex`);
    same(p.argv, [`${pnpm}/pnpm`, 'remove', '-g', '@openai/codex'], 'pnpm remove takes no ignore-scripts flag');
    check(p.env.PNPM_HOME === pnpm && p.env.npm_config_ignore_scripts === 'true', 'pnpm destination and script policy');
    script(`${pnpm}/codex`, 'echo x');
    check(!uninstallPlan('codex', `${pnpm}/codex`).argv, 'unverified shim');

    const app = 'com.jeffser.Alpaca';
    const base = `${home}/.local/share/flatpak`;
    const entry = `${base}/exports/share/applications/${app}.desktop`;
    const inner = `${base}/app/${app}/current/active/export/share/applications/${app}.desktop`;
    script(`${bin}/flatpak`, 'exit 1');
    write(inner, `[Desktop Entry]\nType=Application\nName=Alpaca\nExec=${bin}/flatpak run ${app}\nX-Flatpak=${app}\n`);
    link(entry, inner);
    const apps = places.apps;
    places.apps = [GLib.path_get_dirname(entry)];
    same(uninstallPlan('alpaca', entry).argv, [`${bin}/flatpak`, 'uninstall', '--user', '--app', '--noninteractive', app], 'one user Flatpak without its data');
    GLib.setenv('GIO_LAUNCHED_DESKTOP_FILE', entry, true);
    check(!uninstallPlan('alpaca', entry).argv, 'never remove the calling app');
    GLib.unsetenv('GIO_LAUNCHED_DESKTOP_FILE');
    places.apps = apps;
    const desktop = `${home}/.local/share/applications/${app}.desktop`;
    write(desktop, read(inner));
    check(!uninstallPlan('alpaca', desktop).argv, 'a copied entry does not prove a user install');

    const claude = `${bin}/claude`;
    tools.claude('8.0.0');
    const plan = uninstallPlan('claude-code', claude);
    check(plan.argv.includes(claude) && plan.argv.includes(plan.real), 'trash the launcher and its target');
    tools.claude('8.1.0');
    check(!(await run('claude-code', plan)).ok && exists(plan.real) && exists(claude), 'the link changed');
    link(claude, '/usr/bin/true');
    check(!uninstallPlan('claude-code', claude).argv, 'no path outside home');
    const hidden = `${home}/somewhere`;
    tools.program(`${hidden}/kimi`, '0.27.0');
    link(`${home}/.kimi-code/bin`, hidden);
    places.dirs = [GLib.path_get_dirname(kimi)];
    check(!uninstallPlan('kimi', kimi).argv, 'a linked folder is refused');
    GLib.unlink(GLib.path_get_dirname(kimi));
    tools.program(kimi, '0.27.0');
    const tool = toolInfo('kimi');
    const update = (v) => updatePlan(tool, installSource(tool, kimi), kimi, {}, v);
    check(update(undefined) === null && update(null) === null, 'wait for the Kimi version');
    same(update('0.43.0').argv, [kimi, 'upgrade', '-y'], 'a new Kimi can upgrade itself');
    hardLink(kimi, `${home}/other-kimi`);
    check(!update('0.27.0').argv && !uninstallPlan('kimi', kimi).argv, 'do not replace or trash a hard-linked native program');
    GLib.unlink(`${home}/other-kimi`);
    const old = update('0.27.0');
    check(old.installer === 'https://cdn.kimi.ai/kimi-code/install.sh' && !old.argv.includes('-y'), 'an old Kimi uses the direct global installer');
    check(old.commands.includes('timeout --foreground -k 2 45 "$work/bin/kimi" --version'), 'show the check before replacing Kimi');
    // Substitute curl only in the test child. Nothing contacts the vendor.
    const fake = `${home}/download`;
    old.argv = old.argv.map((v) => v.replace('curl -q', `${fake} -q`));
    check(old.argv.some((v) => v.includes(`${fake} -q`)) && !old.argv.some((v) => v.includes('curl -q')), 'only the fake downloader can run');
    const download = (body) => script(fake, `while [ "$1" != -o ]; do shift; done; shift
test "$2" = "${old.installer}" || exit 1
${body}`);
    download('echo "touch $HOME/not-run" > "$1"; echo 200; exit 18');
    check(!(await run('kimi', old)).ok && !exists(`${home}/not-run`), 'partial download never runs');
    download('echo "touch $HOME/not-run" > "$1"; echo 302');
    check(!(await run('kimi', old)).ok && !exists(`${home}/not-run`), 'redirect body never runs');
    download('touch "$HOME/downloading"; exec sleep 60');
    const cancel = new Gio.Cancellable();
    const pending = runPlan('kimi', old, cancel, { systemd: false });
    for (let i = 0; i < 100 && !exists(`${home}/downloading`); i++) await sleep(20);
    cancel.cancel();
    check((await pending).cancelled && exists(`${home}/downloading`) && exists(kimi), 'Stop also covers the download');
    download(`cat > "$1" <<'SCRIPT'
mkdir "$KIMI_INSTALL_DIR/bin"
cat > "$KIMI_INSTALL_DIR/bin/kimi" <<'BINARY'
#!/bin/sh
mkdir -p "$HOME/.cache/kimi"
echo "Failed to start $1"
exit 1
BINARY
chmod 755 "$KIMI_INSTALL_DIR/bin/kimi"
SCRIPT
echo 200`);
    check(!(await run('kimi', old)).ok && logText(logFile('kimi')).includes('Failed to start --version')
        && await installedVersion(tool, installSource(tool, kimi), kimi) === '0.27.0', 'a broken replacement leaves the old Kimi in place');
    const folder = Gio.File.new_for_path(GLib.path_get_dirname(kimi)).enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
    check(folder.next_file(null).get_name() === 'kimi' && !folder.next_file(null), 'no staged files or probe cache left behind');
    folder.close(null);
    download(`cat > "$1" <<'SCRIPT'
test "$(stat -c %a "$0")" = 600 || exit 1
grep -qx 'speed-limit = 1024' "$HOME/.curlrc" && grep -qx 'speed-time = 60' "$HOME/.curlrc" || exit 1
mkdir "$KIMI_INSTALL_DIR/bin"
printf '#!/bin/sh\\necho 2.10.1\\n' > "$KIMI_INSTALL_DIR/bin/kimi"
chmod 755 "$KIMI_INSTALL_DIR/bin/kimi"
echo "Installer finished"
SCRIPT
echo 200`);
    check((await run('kimi', old)).ok && logText(logFile('kimi')).includes('Installer finished'), 'complete installer and log');
    check(await installedVersion(tool, installSource(tool, kimi), kimi) === '2.10.1', 'verify the replacement');
    write(`${home}/.kimi-code/AGENTS.md`, 'keep');
    check(!(await run('kimi', old)).ok, 'a successful install invalidated the prior approval');
    const trash = uninstallPlan('kimi', kimi);
    check((await run('kimi', trash)).ok && !exists(kimi) && read(`${home}/.kimi-code/AGENTS.md`) === 'keep', 'trash only the program');
    check(exists(`${home}/.local/share/Trash/files/kimi`), 'recoverable in the scratch Trash');
    places.dirs = original;
}

// The page, with the same fake tools. Clicks what a user would click.
async function pageTest(home, tools) {
    const { default: Gtk } = await import('gi://Gtk?version=4.0');
    check(Gtk.init_check(), 'private display');
    const { default: page } = await import('../pages/assistants.js');
    const configPath = GLib.getenv('WORKSPACE_CONFIG');
    const saved = () => JSON.parse(read(configPath)).agent;
    write(configPath, '{"bars":[],"agent":{"keep":1}}');

    let closers = [];
    const errors = [];
    const opened = [];
    let holds = 0;
    const app = { hold() { holds++; }, release() { holds--; } };
    const getWindow = () => ({ get_application: () => app });
    let widget;
    let window;
    const open = () => {
        closers = [];
        widget = page.build({ onTeardown: (fn) => closers.push(fn), oops: (m) => errors.push(m), getWindow, openPage: (...args) => opened.push(args) });
        window = new Gtk.Window({ child: widget, default_width: 700, default_height: 900 });
        window.present();
    };
    const close = () => {
        for (const fn of closers) fn();
        window.destroy();
    };
    const all = function* (w = widget) {
        yield w;
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) yield* all(c);
    };
    const shown = (w) => {
        for (let at = w; at && at !== widget; at = at.get_parent()) if (!at.get_visible()) return false;
        return true;
    };
    const row = (title) => [...all()].find((w) => w._title?.get_label() === title);
    const near = (title) => row(title).get_parent(); // the row and what opens under it
    const text = (w) => [...all(w)].filter((l) => l instanceof Gtk.Label && shown(l)).map((l) => l.get_label()).join('\n');
    const button = (title, label) => [...all(near(title))].find((b) => b instanceof Gtk.Button && b.get_label() === label && shown(b));
    const click = (b) => {
        check(b?.is_sensitive() && shown(b), `can click ${b?.get_label() ?? b?.get_tooltip_text()}`);
        b.emit('clicked');
    };
    const until = async (done, name) => {
        for (let i = 0; i < 500 && !done(); i++) await sleep(10);
        if (!done()) printerr(text(widget));
        check(done(), name);
    };
    const pick = (title, name) => {
        const dropdown = row(title)._dropdown;
        const model = dropdown.get_model();
        for (let i = 0; i < model.get_n_items(); i++) if (model.get_string(i) === name) return dropdown.set_selected(i);
        throw new Error(`${name} is not offered`);
    };
    const offered = () => {
        const model = row('Default assistant')._dropdown.get_model();
        return Array.from({ length: model.get_n_items() }, (_, i) => model.get_string(i)).join();
    };

    // Nothing installed: one free way to start.
    const pages = { [npmPath('@opencode/cli')]: '{"version":"2.5.1"}' };
    const server = fakeServer(pages);
    net.origin = server.url;
    write(`${home}/newest`, '2.5.1');
    open();
    await until(() => text(widget).includes("You can choose a website above"), 'a place to start');
    await until(() => button('OpenCode', 'Install'), 'one tool to start with');
    const sites = ',Gemini (website),ChatGPT (website),Claude (website),Grok (website)';
    check(row('Default assistant')._dropdown.get_sensitive() && offered() === 'None' + sites, 'websites work without an app');
    pick('Default assistant', 'Gemini (website)');
    check(saved().default === 'web-gemini' && row('Default assistant')._subtitle.label.includes('gemini.google.com'), 'names the website');
    const custom = [...all()].find(w => w instanceof Gtk.Expander && w.label === 'Add a website');
    custom.expanded = true;
    const field = title => [...all(row(title))].find(w => w instanceof Gtk.Entry);
    field('Name').text = 'Studio';
    field('HTTPS address').text = 'https://studio.example/ask';
    click(button('Website', 'Save'));
    pick('Default assistant', 'Studio (website)');
    check(saved().default === 'web-custom' && row('Default assistant')._subtitle.label.includes('studio.example'), 'custom website');
    custom.expanded = true;
    field('Name').text = field('HTTPS address').text = '';
    click(button('Website', 'Save'));
    check(!saved().default && !saved().website && offered() === 'None' + sites, 'remove a custom default');
    check(server.requests.length === 0, 'nothing is asked for tools that are not here');
    click(button('OpenCode', 'Install'));
    check(text(near('OpenCode')).includes('bun add -g --trust @opencode/cli@latest') && !(read(`${home}/calls`) ?? '').includes('add'), 'the command is shown first');
    write(`${home}/mode`, 'unpack');
    click(button('OpenCode', 'Install'));
    await until(() => button('OpenCode', 'Try again') && offered().includes('OpenCode'), 'the install failed after creating the executable');
    GLib.unlink(`${home}/mode`);
    click(button('OpenCode', 'Try again'));
    check(button('OpenCode', 'Cancel') && text(near('OpenCode')).includes(`BUN_INSTALL=${home}/.bun`), 'the partial install changed the Bun plan');
    click(button('OpenCode', 'Update'));
    await until(() => text(near('OpenCode')).includes('OpenCode is now version 2.5.1.'), 'retry runs the approved update after a partial install');
    check(row('Let OpenCode use AI workspaces'), 'the new tool has an instructions row right away');
    check(server.requests.length === 0, 'only the installed version is checked after an install');
    widget.set_visible(false);
    widget.set_visible(true);
    await until(() => row('OpenCode') && text(near('OpenCode')).includes('Version 2.5.1. Up to date.'), 'up to date');
    check(offered() === 'None,OpenCode' + sites && !saved().default, 'offered, but not chosen for the user');
    pick('Default assistant', 'OpenCode');
    check(saved().default === 'opencode' && saved().keep === 1 && row('Default assistant')._subtitle.get_label() === 'Sends your question to the AI service set up in OpenCode.', 'chosen');
    row('Only use assistants on this computer')._switch.set_active(true);
    check(saved().localOnly === true && saved().default === 'opencode' && offered() === 'None', 'only local ones');
    check(row('Default assistant')._subtitle.get_label().includes('OpenCode is paused'), 'the paused choice is named');
    row('Only use assistants on this computer')._switch.set_active(false);
    check(saved().localOnly === false && offered() === 'None,OpenCode' + sites && row('Default assistant')._dropdown.get_selected() === 1, 'back again');
    write(configPath, '{');
    row('Only use assistants on this computer')._switch.set_active(true);
    check(errors.length === 1 && read(configPath) === '{' && !row('Only use assistants on this computer')._switch.get_active(), 'a failed save puts the switch back');
    write(configPath, '{"agent":{"default":"opencode"},"agentWorkspaces":{"enabled":true}}');
    close();

    // More tools: updates, failure, stop.
    tools.bunPackage('@openai/codex', 'codex', '0.1.0', 'exit 1');
    tools.npmPackage('@google/gemini-cli', 'gemini', '0.1.0');
    tools.entry('com.t3tools.T3Code.desktop', { name: 'T3 Code' });
    pages[npmPath('@openai/codex')] = '{"version":"0.2.0"}';
    pages[npmPath('@google/gemini-cli')] = '{"version":"0.2.0"}';
    open();
    await until(() => row('2 updates available'), 'updates counted');
    await until(() => button('Codex', 'Sign in') && text(near('Codex')).includes('Update available: 0.2.0. Not signed in.'), 'version, update and sign in');
    check(offered() === 'None,Codex,OpenCode,T3 Code' + sites && text(widget).includes("Gemini CLI can't answer inside Workspace yet"), 'only ones Workspace can ask');
    check(text(row('T3 Code')).includes('App.'), 'apps are listed');
    // Uninstalled tools stay unbuilt until the expander opens, then show Install/Website.
    const more = [...all()].find((w) => w instanceof Gtk.Expander && w.label === 'More tools you can install');
    check(more && !row('Claude Code'), 'more tools stay unbuilt while collapsed');
    more.set_expanded(true);
    await until(() => button('Claude Code', 'Install') && button('LM Studio', 'Website'), 'expanding builds the offer rows');
    const browser = `${home}/browser`;
    script(browser, 'printf "%s" "$LD_PRELOAD|$1" > "$HOME/website"');
    tools.entry('test-browser.desktop', { name: 'Test', exec: browser, mime: 'https' });
    write(`${home}/.config/mimeapps.list`, '[Default Applications]\nx-scheme-handler/https=test-browser.desktop;\n');
    check(Gio.AppInfo.get_default_for_uri_scheme('https')?.get_executable() === browser, 'only a fake browser may open');
    await withPreload(async () => {
        click(button('LM Studio', 'Website'));
        await until(() => read(`${home}/website`), 'the website opened');
        check(read(`${home}/website`) === `|${toolInfo('lm-studio').site}`, 'the browser gets the URL without the GTK preload');
    });
    more.set_expanded(false);
    check(!row('Claude Code'), 'collapsing releases the offer rows');

    write(`${home}/mode`, 'fail');
    click(button('Codex', 'Update'));
    click(button('Codex', 'Update'));
    await until(() => text(near('Codex')).includes('The update failed.'), 'failure shown');
    check(text(near('Codex')).includes('error: the disk is full') && button('Codex', 'Try again'), 'with its output');
    write(`${home}/mode`, 'same');
    click(button('Codex', 'Try again'));
    await until(() => text(near('Codex')).includes('still version 0.1.0'), 'an update that changed nothing');
    write(`${home}/mode`, 'slow');
    click(button('Codex', 'Try again'));
    await until(() => read(`${home}/child`), 'running');
    await until(() => text(near('Codex')).includes('Resolving @openai/codex'), 'live output');
    click(button('Codex', 'Stop'));
    await until(() => text(near('Codex')).includes('You stopped the update.'), 'stopped');
    click(button('Codex', 'Close'));
    GLib.unlink(`${home}/mode`);
    write(`${home}/newest`, '0.2.0');
    await until(() => button('2 updates available', 'Update all'), 'update all offered');
    click(button('2 updates available', 'Update all'));
    check(text(near('2 updates available')).includes(`${home}/.bun/bin/bun add -g @openai/codex@latest\n${home}/.local/bin/npm install -g --prefix ${home}/.local`), 'all commands shown');
    click(button('2 updates available', 'Update all'));
    await until(() => row('Everything Workspace can check is up to date'), 'all updated');
    check((read(`${home}/calls`).match(/ add -g @openai\/codex@latest| install -g .*@google\/gemini-cli@latest/g) ?? []).length === 5, 'each ran once');

    // Sign in waits for approval of the exact terminal command.
    script(`${GLib.getenv('FIXTURE')}/bin/xdg-terminal-exec`, 'printf "%s\\n" "$@" > "$HOME/terminal"');
    click(button('Codex', 'Sign in'));
    const login = loginArgv(toolInfo('codex'), `${home}/.bun/bin/codex`);
    check(text(near('Codex')).includes(login.slice(2).join(' ')) && !text(near('Codex')).includes('PATH=') && !exists(`${home}/terminal`), 'the sign in command appears before launch, without the PATH');
    click(button('Codex', 'Cancel'));
    check(!exists(`${home}/terminal`), 'cancel leaves the terminal closed');
    click(button('Codex', 'Sign in'));
    click(button('Codex', 'Open terminal'));
    await until(() => read(`${home}/terminal`) === `${login.join('\n')}\n`, 'terminal received the shown command and its PATH');
    check(text(near('Codex')).includes('Workspace never sees your password.'), 'says what happens');

    // Removing the default never sends the next question to another service.
    const options = (title) => [...all(near(title))].find((w) => w instanceof Gtk.MenuButton);
    const remove = async (title) => {
        options(title).popup();
        await until(() => button(title, 'Uninstall'), 'the removal menu opens');
        click(button(title, 'Uninstall'));
        await until(() => button(title, 'Cancel') && button(title, 'Uninstall')?.is_sensitive(), 'confirm once');
    };
    pick('Default assistant', 'Codex');
    await remove('Codex');
    check(text(near('Codex')).includes('switch to None') && text(near('Codex')).includes('settings, chats and sign-ins stay')
        && text(near('Codex')).includes('bun remove -g --ignore-scripts @openai/codex'), 'what will change and what stays');
    click(button('Codex', 'Cancel'));
    check(exists(`${home}/.bun/bin/codex`) && saved().default === 'codex', 'cancel leaves both in place');
    await remove('Codex');
    click(button('Codex', 'Uninstall'));
    await until(() => text(near('Codex')).includes('Uninstalled Codex.'), 'uninstall finished');
    check(!button('Codex', 'Close') && !saved().default && !offered().includes('Codex'), 'no default after removing its last copy');
    tools.bunPackage('@openai/codex', 'codex', '0.2.0', 'exit 1');
    widget.set_visible(false);
    widget.set_visible(true);
    await until(() => row('Codex') && button('Codex', 'Sign in'), 'a fresh copy appeared');

    // The note about AI workspaces.
    const title = 'Let Codex use AI workspaces';
    const file = `${home}/.codex/AGENTS.md`;
    check(!exists(file) && text(near(title)).includes('Creates ~/.codex/AGENTS.md'), 'nothing written by looking');
    click(button(title, 'Show'));
    check(text(near(title)).includes('workspace-agent start'), 'the exact text is shown');
    click(button(title, 'Add'));
    check(read(file).includes('workspace-agent start') && text(near(title)).includes('Added to ~/.codex/AGENTS.md.'), 'added');
    click(button(title, 'Show'));
    write(file, `My own rules\n${read(file)}`);
    click(button(title, 'Remove'));
    check(read(file).includes('My own rules') && text(near(title)).includes('Nothing was saved'), 'an edit in between is kept');
    close();
    open();
    await until(() => row(title), 'page opened again');
    click(button(title, 'Show'));
    click(button(title, 'Remove'));
    check(read(file) === 'My own rules\n', `removed: ${JSON.stringify(read(file))}`);
    close();
    const before = read(configPath);
    row('Only use assistants on this computer')._switch.set_active(true);
    check(read(configPath) === before, 'nothing is written after closing');

    // A file that is a link is shown, never changed.
    write(`${home}/rules/AGENTS.md`, 'fleet rules\n');
    GLib.unlink(file);
    link(file, `${home}/rules/AGENTS.md`);
    write(configPath, '{"agent":{"default":"gone"},"labs":{"agentWorkspaces":true}}');
    open();
    await until(() => row(title), 'linked file');
    check(text(near(title)).includes('link to ~/rules/AGENTS.md') && text(widget).includes('AI workspaces are off'), 'the link is named');
    click(button(title, 'Show'));
    check(!button(title, 'Add') && button(title, 'Copy') && read(file) === 'fleet rules\n', 'only copying is possible');
    click(button('AI workspaces are off', 'Open AI workspaces'));
    same(opened.pop(), ['agent-workspaces', 'allow-ai-workspaces'], 'opens the switch by row id');
    check(saved().default === 'gone', 'an unknown choice is not changed');
    close();

    link(file, `${home}/gone`);
    open();
    await until(() => row(title), 'broken link');
    check(text(near(title)).includes('or its folder is a link') && !text(near(title)).includes('second name'), 'a broken link has no second name');
    close();

    // Closing the page stops in-flight version checks right away.
    script(`${home}/.local/bin/agy`, 'echo $$ > "$HOME/agy-pid"; exec sleep 30');
    open();
    await until(() => read(`${home}/agy-pid`), 'slow version probe started');
    const agyPid = read(`${home}/agy-pid`).trim();
    close();
    for (let i = 0; i < 50 && exists(`/proc/${agyPid}/cmdline`) && read(`/proc/${agyPid}/cmdline`); i++) await sleep(10);
    check(!read(`/proc/${agyPid}/cmdline`), 'closing page kills in-flight version check');
    // The same Settings window must see managers installed while the page was away.
    const dirs = places.dirs;
    const bin = `${home}/fresh/bin`;
    places.dirs = [bin];
    tools.program(`${bin}/kiro-cli`, '1.0.0');
    open();
    const refresh = () => [...all()].find((b) => b.get_tooltip_text?.() === 'Check for new versions again');
    await until(() => row('Kiro') && refresh()?.is_sensitive(), 'checked Kiro');
    check(!text(widget).includes('Is the internet on?'), 'no internet warning without a version source');
    [...all()].find((w) => w instanceof Gtk.Expander && w.label === 'More tools you can install').set_expanded(true);
    await until(() => text(near('Codex')).includes('needs Node.js'), 'no Node.js yet');
    widget.set_visible(false);
    script(`${bin}/node`, 'echo 26.0.0');
    script(`${bin}/npm`, 'echo 12.0.0');
    widget.set_visible(true);
    await until(() => row('Codex') && button('Codex', 'Install'), 'reopening finds newly installed Node.js and npm');
    script(`${bin}/node`, 'echo 10.0.0');
    click(refresh());
    await until(() => text(near('Codex')).includes('This computer has 10.0.0'), 'manual refresh checks Node.js again');
    close();

    // Hold the local version read after an update. A second job must wait for it.
    places.dirs = dirs;
    tools.bunPackage('@openai/codex', 'codex', '0.1.0', 'exit 1');
    const manifest = '/manifests/linux_amd64.json';
    pages[manifest] = '{"version":"1.0.1"}';
    script(`${home}/.local/bin/agy`, `case "$1" in
update) touch "$HOME/updated" ;;
--version)
    if test -f "$HOME/updated"; then
        touch "$HOME/reading"
        for i in $(seq 250); do test -f "$HOME/release" && break; sleep 0.02; done
    fi
    echo 1.0.0 ;;
esac`);
    open();
    await until(() => row('2 updates available') && text(near('Codex')).includes('Not signed in.'), 'two pending jobs');
    const update = name => { click(button(name, 'Update')); click(button(name, 'Update')); };
    update('Antigravity');
    await until(() => exists(`${home}/reading`), 'reading the updated version');
    const calls = read(`${home}/calls`);
    const asked = server.requests.length;
    update('Codex');
    check(row('Updating Antigravity...') && !refresh().is_sensitive(), 'the summary includes the version check in the running job');
    check(text(near('Codex')).includes('Waiting for the one before it.'), 'one queue while the previous version is checked');
    widget.set_visible(false);
    write(`${home}/release`, 'go');
    await until(() => read(`${home}/calls`) !== calls, 'queued update ran while away');
    await sleep(100);
    check(!read(`${home}/calls`).slice(calls.length).includes('login status') && server.requests.length === asked && !row(title),
        'no sign-in, network or instruction checks after leaving');
    widget.set_visible(true);
    await until(() => text(near('Antigravity')).includes('still version 1.0.0'), 'leaving during verification preserves the unchanged version');
    await until(() => text(near('Codex')).includes('is now version 0.2.0'), 'queued update has its local result');
    close();

    // A third update becomes available after the user has read the first two.
    tools.bunPackage('@openai/codex', 'codex', '0.1.0', 'exit 1');
    tools.npmPackage('@google/gemini-cli', 'gemini', '0.1.0');
    script(`${home}/.local/bin/agy`, `case "$1" in
--version) for i in $(seq 250); do test -f "$HOME/show-third" && break; sleep 0.02; done; echo 1.0.0 ;;
update) touch "$HOME/unseen" ;;
esac`);
    open();
    const checking = 'Checking for new versions...';
    await until(() => row(checking) && button(checking, 'Update all'), 'two updates before the last check finishes');
    click(button(checking, 'Update all'));
    check(!text(near(checking)).includes('agy update'), 'the third command was not shown');
    write(`${home}/show-third`, 'go');
    await until(() => row('3 updates available'), 'third check finished');
    click(button('3 updates available', 'Update all'));
    await until(() => text(near('Gemini CLI')).includes('is now version') && row('1 update available'), 'the two confirmed jobs finished');
    check(!exists(`${home}/unseen`), 'only confirmed updates ran');
    close();

    // Changing the manager invalidates a single command, even for the same tool.
    places.dirs = [bin];
    open();
    await until(() => row('Kiro') && refresh()?.is_sensitive(), 'new visit');
    [...all()].find((w) => w instanceof Gtk.Expander && w.label === 'More tools you can install').set_expanded(true);
    await until(() => button('OpenCode', 'Install'), 'npm can install OpenCode');
    click(button('OpenCode', 'Install'));
    check(text(near('OpenCode')).includes('npm install'), 'first plan uses npm');
    script(`${bin}/bun`, 'touch "$HOME/unconfirmed"');
    script(`${bin}/node`, 'echo 26.0.0');
    click(refresh());
    await until(() => button('Codex', 'Install'), 'refresh found Bun and the new Node version');
    widget.set_visible(false);
    widget.set_visible(true);
    click(button('OpenCode', 'Install'));
    await until(() => text(near('OpenCode')).includes('bun add'), 'confirming on return waits for package managers');
    check(button('OpenCode', 'Cancel') && !exists(`${home}/unconfirmed`),
        'a replacement command needs fresh approval');
    close();

    // The launcher moved but still points to the same version.
    const first = `${home}/first`;
    const claude = `${home}/.local/share/claude/versions/1.0.0`;
    places.dirs = [first, bin];
    pages[npmPath('@anthropic-ai/claude-code')] = '{"version":"1.0.1"}';
    script(claude, 'echo "$0 $*" >> "$HOME/claude-calls"');
    link(`${bin}/claude`, claude);
    open();
    await until(() => row('Claude Code') && button('Claude Code', 'Update'), 'Claude update offered');
    click(button('Claude Code', 'Update'));
    widget.set_visible(false);
    link(`${first}/claude`, claude);
    link(`${bin}/claude`, `${bin}/bun`);
    widget.set_visible(true);
    await until(() => read(`${home}/claude-calls`)?.includes(`${first}/claude auth status`) && row('1 update available'), 'Claude checked again');
    click(button('Claude Code', 'Update'));
    await until(() => text(near('Claude Code')).includes(`${first}/claude update`) && button('Claude Code', 'Cancel'), 'the new launcher needs approval');
    check(!exists(`${home}/unconfirmed`), 'the old launcher never ran');

    const curl = `${GLib.getenv('FIXTURE')}/bin/curl`;
    script(curl, `touch "$HOME/looking"
for i in $(seq 250); do test -f "$HOME/answer" && break; sleep 0.02; done
echo '{"version":"1.0.1"}'`);
    click(refresh());
    await until(() => exists(`${home}/looking`) && row(checking), 'waiting for the newest version');
    click(button('Claude Code', 'Update'));
    await sleep(50);
    check(button('Claude Code', 'Cancel') && !read(`${home}/claude-calls`).includes(' update'), 'keep the command open during the check');
    write(`${home}/answer`, 'go');
    await until(() => row('1 update available'), 'version known');
    GLib.unlink(curl);
    click(button('Claude Code', 'Update'));
    await until(() => button('Claude Code', 'Try again'), 'Claude failed to update');

    // Another job discovers that Claude moved. The old path now runs a different program.
    const one = `${home}/one/pnpm`, two = `${home}/two/pnpm`;
    for (const root of [one, two]) tools.program(`${root}/codex`, '0.1.0', 'exit 1');
    link(`${bin}/codex`, `${one}/codex`);
    script(`${bin}/pnpm`, 'echo "$PNPM_HOME" >> "$HOME/destinations"; exit 1');
    click(refresh());
    await until(() => row('Codex') && button('Codex', 'Update'), 'pnpm update available');
    link(`${home}/earlier/claude`, claude);
    places.dirs.unshift(`${home}/earlier`);
    link(`${first}/claude`, `${bin}/bun`);
    update('Codex');
    await until(() => button('Codex', 'Try again'), 'pnpm update failed');
    click(button('Claude Code', 'Try again'));
    await until(() => button('Claude Code', 'Cancel') || exists(`${home}/unconfirmed`), 'retried Claude after the rescan');
    check(!exists(`${home}/unconfirmed`) && text(near('Claude Code')).includes(`${home}/earlier/claude update`), 'approve the new path after another job');

    // The pnpm arguments are identical. Only its destination changes.
    link(`${bin}/codex`, `${two}/codex`);
    click(refresh());
    await until(() => refresh().is_sensitive(), 'checked the other pnpm install');
    click(button('Codex', 'Try again'));
    await until(() => button('Codex', 'Cancel') || read(`${home}/destinations`) !== `${one}\n`, 'retried pnpm');
    check(button('Codex', 'Cancel') && text(near('Codex')).includes(two) && read(`${home}/destinations`) === `${one}\n`, 'approve a new pnpm destination');
    click(button('Codex', 'Update'));
    await until(() => read(`${home}/destinations`) === `${one}\n${two}\n`, 'pnpm received the approved destination');

    // The first update changes the target of the second command in the queue.
    await until(() => row('2 updates available') && button('2 updates available', 'Update all'), 'both updates are available');
    click(button('2 updates available', 'Update all'));
    check(text(near('2 updates available')).includes(`PNPM_HOME=${two}`), 'the batch shows the destination');
    script(claude, `[ "$1" = update ] && ln -sf "${one}/codex" "${bin}/codex"`);
    click(button('2 updates available', 'Update all'));
    await until(() => button('Claude Code', 'Try again'), 'the first update finished');
    check(button('Codex', 'Cancel') && text(near('Codex')).includes(`PNPM_HOME=${one}`), 'ask again if the queued command changed');
    check(read(`${home}/destinations`) === `${one}\n${two}\n`, 'the queued command did not run');
    close();

    // Claude's own updater moves its link to a file named after the new version.
    const self = `${home}/self`;
    const release = (version) => `${home}/.local/share/claude/versions/${version}`;
    places.dirs = [self];
    pages[npmPath('@anthropic-ai/claude-code')] = '{"version":"1.1.0"}';
    script(release('1.1.0'), '');
    script(release('1.0.0'), `[ "$1" = update ] && ln -sf "${release('1.1.0')}" "${self}/claude"; exit 0`);
    link(`${self}/claude`, release('1.0.0'));
    open();
    await until(() => row('1 update available') && text(near('Claude Code')).includes('Signed in.'), 'signed in to Claude');
    update('Claude Code');
    await until(() => text(near('Claude Code')).includes('is now version 1.1.0'), 'Claude updated itself');
    check(!button('Claude Code', 'Sign in'), 'still signed in after the update');
    check(!button('Claude Code', 'Close'), 'no close button after a successful update');

    // It also updates itself while its confirmed update waits for another job.
    link(`${self}/claude`, release('1.0.0'));
    tools.program(`${self}/pnpm/codex`, '0.1.0');
    link(`${self}/codex`, `${self}/pnpm/codex`);
    places.dirs = [self, `${self}/pnpm`];
    script(`${self}/pnpm/pnpm`, 'for i in $(seq 250); do test -f "$HOME/go-on" && break; sleep 0.02; done; exit 1');
    click(refresh());
    await until(() => row('2 updates available'), 'both can be updated');
    update('Codex');
    await until(() => button('Codex', 'Stop'), 'Codex is updating');
    update('Claude Code');
    widget.set_visible(false);
    link(`${self}/claude`, release('1.1.0'));
    widget.set_visible(true);
    await until(() => text(near('Claude Code')).includes('Version 1.1.0.'), 'Claude moved while its update waited');
    check(!/internet|can't read/.test(text(widget)), 'no guess about a check that did not happen');
    write(`${home}/go-on`, '');
    await until(() => button('Codex', 'Try again') && refresh().is_sensitive(), 'the other job ended');
    check(button('Claude Code', 'Cancel'), 'the waiting update asks again instead of closing');
    click(button('Claude Code', 'Cancel'));

    // Leaving the page cancels a lookup. Returning during a job does not repeat it.
    GLib.unlink(`${home}/go-on`);
    script(curl, 'touch "$HOME/asked"; sleep 3');
    click(refresh());
    await until(() => exists(`${home}/asked`), 'looking for new versions');
    click(button('Codex', 'Try again'));
    await until(() => button('Codex', 'Stop'), 'retry during the lookup');
    widget.set_visible(false);
    GLib.unlink(curl);
    widget.set_visible(true);
    await sleep(100);
    write(`${home}/go-on`, '');
    await until(() => button('Codex', 'Try again') && refresh().is_sensitive() && !row(checking), 'the lookup ran again after the job');

    // The same when the tool's own job was waiting and the user cancelled it.
    link(`${self}/claude`, release('1.0.0'));
    script(release('1.0.0'), '[ "$1" = update ] && exit 1; exit 0');
    click(refresh());
    await until(() => button('Claude Code', 'Update'), 'another update to fail');
    update('Claude Code');
    await until(() => button('Claude Code', 'Try again') && refresh().is_sensitive(), 'Claude can be tried again and the lookup finished');
    GLib.unlink(`${home}/go-on`);
    GLib.unlink(`${home}/asked`);
    script(curl, `case "$*" in *claude*) touch "$HOME/asked"; sleep 3 ;; *) echo '{"version":"0.2.0"}' ;; esac`);
    click(refresh());
    await until(() => exists(`${home}/asked`) && text(near('Codex')).includes('Update available'), 'only the answer for Claude is missing');
    click(button('Codex', 'Try again'));
    click(button('Claude Code', 'Try again'));
    await until(() => button('Codex', 'Stop') && button('Claude Code', 'Cancel'), 'one job runs and one waits');
    widget.set_visible(false);
    GLib.unlink(curl);
    widget.set_visible(true);
    await sleep(100);
    click(button('Claude Code', 'Cancel'));
    write(`${home}/go-on`, '');
    await until(() => button('Codex', 'Try again') && refresh().is_sensitive() && !row(checking), 'the lookup of the cancelled job ran again');
    close();

    // Reopen during an npm update, while the link is missing.
    const prefix = `${home}/retry`;
    const amp = `${prefix}/bin/amp`;
    const pkg = `${prefix}/lib/node_modules/@ampcode/cli`;
    places.dirs = [`${prefix}/bin`];
    pages[npmPath('@ampcode/cli')] = '{"version":"2.0.0"}';
    script(`${pkg}/amp`, 'exit 1');
    link(amp, `${pkg}/amp`);
    write(`${pkg}/package.json`, '{"version":"1.0.0"}');
    script(`${prefix}/bin/npm`, `case "$1" in
--version) echo probe >> "$HOME/probes"; echo 12.0.0; exit ;;
install) echo "$*" >> "$HOME/attempts"
    for i in $(seq 250); do test -f "$HOME/unpack" && break; sleep 0.02; done
    cat "$HOME/unpack" > "${pkg}/package.json"
    exit 1 ;;
esac`);
    open();
    await until(() => row('Amp') && button('Amp', 'Update'), 'npm update offered');
    update('Amp');
    await until(() => read(`${home}/attempts`), 'npm started');
    widget.set_visible(false);
    GLib.unlink(amp);
    widget.set_visible(true);
    await until(() => read(`${home}/probes`) === 'probe\nprobe\n', 'npm checked while its tool is missing');
    link(amp, `${pkg}/amp`);
    write(`${home}/unpack`, '{"version":"2.0.0"}');
    await until(() => row('Amp') && button('Amp', 'Try again'), 'the update failed after unpacking');
    check(text(near('Amp')).includes('Version 2.0.0.'), 'the failed update wrote the new version');
    write(`${home}/unpack`, '{}');
    click(button('Amp', 'Try again'));
    await until(() => button('Amp', 'Try again') && text(near('Amp')).includes("can't read its version"), 'retry ran despite the new version');
    const attempt = read(`${home}/attempts`).split('\n')[0] + '\n';
    check(read(`${home}/attempts`) === attempt.repeat(2) && attempt.includes('--allow-scripts=@ampcode/cli'), 'same npm arguments');
    delete pages[npmPath('@ampcode/cli')];
    click(refresh());
    await until(() => refresh().is_sensitive() && row('Could not check for new versions. Is the internet on?'), 'the version server is unavailable');
    click(button('Amp', 'Try again'));
    await until(() => button('Amp', 'Try again') && read(`${home}/attempts`) === attempt.repeat(3), 'retry without a readable version or network');
    widget.set_visible(false);
    GLib.unlink(`${prefix}/bin/npm`);
    widget.set_visible(true);
    await until(() => text(near('Amp')).includes('npm, which is no longer here.'), 'a missing manager explains why retry is unavailable');
    check(button('Amp', 'Close') && !button('Amp', 'Try again') && text(near('Amp')).includes('The update failed. Amp was installed with npm'),
        'keep the error without referring to missing output or offering a broken retry');
    widget.set_visible(false);
    tools.program(`${home}/.amp/bin/amp`, '2.0.0', 'touch "$HOME/approved"');
    link(amp, `${home}/.amp/bin/amp`);
    widget.set_visible(true);
    await until(() => button('Amp', 'Try again'), 'retry available with the new installer');
    click(button('Amp', 'Try again'));
    await until(() => text(near('Amp')).includes(`${amp} update`) && button('Amp', 'Cancel'), 'retry waits for checks and asks about a changed command');
    check(!exists(`${home}/approved`), 'the new command has not run yet');
    click(button('Amp', 'Update'));
    await until(() => exists(`${home}/approved`) && text(near('Amp')).includes('is now version'), 'the approved replacement ran');
    close();

    // A refresh must not replace the approved upgrader with a vendor download.
    const kimiDir = `${home}/.kimi-code/bin`;
    places.dirs = [kimiDir];
    pages[npmPath('@moonshot-ai/kimi-code')] = '{"version":"2.10.1"}';
    tools.program(`${kimiDir}/kimi`, '0.43.0');
    open();
    await until(() => row('Kimi Code') && button('Kimi Code', 'Update') && refresh()?.is_sensitive(), 'Kimi can update itself');
    click(button('Kimi Code', 'Update'));
    script(`${kimiDir}/kimi`, `test "$1" = --version || exit 1
touch "$HOME/kimi-probe"
for i in $(seq 250); do test -f "$HOME/kimi-ready" && break; sleep 0.02; done
echo 0.43.0`);
    click(refresh());
    await until(() => exists(`${home}/kimi-probe`), 'Kimi version pending');
    click(button('Kimi Code', 'Update'));
    await sleep(100);
    check(button('Kimi Code', 'Cancel') && text(near('Kimi Code')).includes('kimi upgrade -y')
        && !text(near('Kimi Code')).includes('cannot update itself'), 'keep the original command open');
    write(`${home}/kimi-ready`, '');
    await until(() => row('1 update available'), 'Kimi version read');
    click(button('Kimi Code', 'Cancel'));
    close();

    // Closing the window during removal still saves the promised default.
    places.dirs = [`${home}/.bun/bin`];
    script(`${home}/.bun/bin/bun`, `test "$1" = remove || exit 1
touch "$HOME/removing"
for i in $(seq 250); do test -f "$HOME/finish-removal" && break; sleep 0.02; done
unlink "$HOME/.bun/bin/codex"`);
    for (const changed of [false, true]) {
        tools.bunPackage('@openai/codex', 'codex', '0.2.0');
        write(configPath, '{"agent":{"default":"codex","keep":1}}');
        open();
        await until(() => row('Codex') && refresh()?.is_sensitive(), 'default installed');
        await remove('Codex');
        click(button('Codex', 'Uninstall'));
        await until(() => exists(`${home}/removing`), 'removal started');
        close();
        check(holds === 1, 'keep Settings alive while removing the default');
        if (changed) write(configPath, '{"agent":{"default":"opencode","keep":1}}');
        write(`${home}/finish-removal`, '');
        await until(() => holds === 0 && !exists(`${home}/.bun/bin/codex`), 'release the application after removal');
        check(saved().default === (changed ? 'opencode' : null) && saved().keep === 1, 'clear only the removed choice after closing');
        GLib.unlink(`${home}/removing`);
        GLib.unlink(`${home}/finish-removal`);
    }

    // Keep both model endpoints away from the real server.
    places.dirs = [bin];
    tools.program(`${bin}/ollama`, '1.0.0');
    write(configPath, '{"agent":{"default":"local"}}');
    script(`${GLib.getenv('FIXTURE')}/bin/curl`, 'echo $$ >> "$HOME/models"; exec sleep 1');
    open();
    await until(() => read(`${home}/models`), 'model lookup started');
    const modelPid = read(`${home}/models`).trim();
    widget.set_visible(false);
    await sleep(150);
    check(!read(`/proc/${modelPid}/cmdline`) && read(`${home}/models`) === `${modelPid}\n`, 'leaving cancels the model lookup without a fallback');
    close();
    server.stop();
}

async function run() {
    const home = GLib.get_home_dir();
    const tools = fakeTools(home);
    places.apps = [`${home}/.local/share/applications`];
    places.dirs = [`${home}/.local/bin`, `${home}/.bun/bin`];
    tools.bun();
    tools.npm();
    tools.node();
    if (GLib.getenv('GSK_RENDERER')) {
        await pageTest(home, tools);
    } else {
        tools.bunPackage('@openai/codex', 'codex', '0.1.0');
        versions();
        sources(home);
        plans();
        words();
        await checks(home, tools);
        await jobs(home, tools);
        await removals(home, tools);
        check(programDirs() === places.dirs, 'only fake tools were in reach');
    }
    print(`AI tools ${GLib.getenv('GSK_RENDERER') ? 'page' : 'library'} passed ${count} checks.`);
}

if (GLib.getenv('FIXTURE')) {
    let code = 0;
    const loop = new GLib.MainLoop(null, false);
    run().catch((e) => { logError(e); code = 1; }).finally(() => loop.quit());
    loop.run();
    System.exit(code);
} else {
    const file = GLib.filename_from_uri(import.meta.url)[0];
    // It chooses the page's tests, so only the second run may have it.
    GLib.unsetenv('GSK_RENDERER');
    if (!runIsolated(file)) System.exit(1);
    if (GLib.find_program_in_path('gtk4-broadwayd')) {
        GLib.setenv('GSK_RENDERER', 'cairo', true);
        if (!runIsolated(file, { broadway: true })) System.exit(1);
    }
}
