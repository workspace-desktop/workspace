// Versions, installs, updates and removal for the AI tools in workspace-assistant/registry.js.
// Commands use separate arguments. Never run a command from a tool's output.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { findProgram, installedPaths, programDirs, readEntry, realPath, toolInfo } from '../../workspace-assistant/registry.js';
import { childEnv, usesAppSlice } from '../../workspace-launcher/apps.js';
import { readFile, runCmd } from './widgets.js';

const NPM_REGISTRY = 'https://registry.npmjs.org';
const CHECK_SECONDS = 8;
const MAX_REPLY = 256 * 1024;
const CACHE_US = 10 * 60 * 1_000_000;
const VERSION = /(?<!\d)\d{1,15}\.\d{1,15}\.\d{1,15}(?!\d)(?:-[0-9A-Za-z][0-9A-Za-z.-]{0,63}(?![0-9A-Za-z.-])|(?!-))/;
const textDecoder = new TextDecoder();

// Drain both pipes concurrently. Stop as soon as either exceeds the limit.
async function readPipe(pipe, limit, cancel) {
    const chunks = [];
    let length = 0;
    for (;;) {
        const bytes = await new Promise((resolve, reject) => {
            pipe.read_bytes_async(Math.min(16384, limit + 1 - length), GLib.PRIORITY_DEFAULT, cancel, (input, res) => {
                try { resolve(input.read_bytes_finish(res)); } catch (e) { reject(e); }
            });
        });
        if (!bytes.get_size()) break;
        length += bytes.get_size();
        if (length > limit) throw new Error('Too much output');
        chunks.push(bytes.get_data());
    }
    if (chunks.length < 2) return length ? textDecoder.decode(chunks[0]) : '';
    const data = new Uint8Array(length);
    let at = 0;
    for (const chunk of chunks) {
        data.set(chunk, at);
        at += chunk.length;
    }
    return textDecoder.decode(data);
}

// GNU timeout forwards SIGTERM to the whole process group, including any
// children a launcher started. Keep a deadline on the pipe reads too.
export function runProbe(argv, { limit = MAX_REPLY, timeoutMs = 8000, env = null, environ = null, cancel = null, silence = false } = {}) {
    if (cancel?.is_cancelled()) return Promise.resolve({ ok: false, stdout: '', stderr: '', cancelled: true, code: -1 });
    return new Promise((resolve) => {
        let done = false;
        let timer = 0;
        let cancelId = 0;
        const io = new Gio.Cancellable();
        const finish = (result) => {
            if (done) return;
            done = true;
            io.cancel();
            if (timer) GLib.source_remove(timer);
            timer = 0;
            if (cancelId && cancel) {
                const id = cancelId;
                cancelId = 0;
                if (cancel.is_cancelled()) GLib.idle_add(GLib.PRIORITY_DEFAULT, () => { cancel.disconnect(id); return GLib.SOURCE_REMOVE; });
                else cancel.disconnect(id);
            }
            resolve(result);
        };
        const timedOut = () => finish({ ok: false, stdout: '', stderr: 'timed out', timedOut: true, code: -1 });
        try {
            const flags = silence
                ? (Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE)
                : (Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE);
            const launcher = new Gio.SubprocessLauncher({ flags });
            launcher.set_environ(environ ?? childEnv());
            if (!environ) {
                launcher.setenv('LC_ALL', 'C', true);
                launcher.setenv('LANGUAGE', 'C', true);
                for (const [k, v] of Object.entries(env || {})) launcher.setenv(k, v, true);
            }
            const proc = launcher.spawnv(['/usr/bin/timeout', '-k', '1', String(Math.max(0, timeoutMs) / 1000), ...argv]);
            const pid = proc.get_identifier();
            const pipes = silence ? [] : [proc.get_stdout_pipe(), proc.get_stderr_pipe()];
            const stop = () => {
                // GNU timeout exits with the launcher. Its children can still run and hold the pipes.
                if (pid && (silence || pipes.some((pipe) => !pipe.is_closed()))) runCmd(['/usr/bin/kill', '-KILL', '--', `-${pid}`]);
                proc.send_signal(15);
            };
            const failed = (e) => {
                if (done) return;
                stop();
                finish({ ok: false, stdout: '', stderr: e.message, code: -1 });
            };
            if (timeoutMs > 0) {
                timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeoutMs, () => {
                    timer = 0;
                    stop();
                    timedOut();
                    return GLib.SOURCE_REMOVE;
                });
            }
            if (cancel) {
                cancelId = cancel.connect(() => {
                    stop();
                    finish({ ok: false, stdout: '', stderr: '', cancelled: true, code: -1 });
                });
            }
            const exited = new Promise((resolveExit, reject) => {
                proc.wait_async(io, (p, res) => {
                    try {
                        p.wait_finish(res);
                        resolveExit(p.get_if_exited() ? p.get_exit_status() : -1);
                    } catch (e) { reject(e); }
                });
            });
            const reads = pipes.map((pipe) => readPipe(pipe, limit, io).catch(failed).finally(() => pipe.close(null)));
            Promise.all([exited, ...reads]).then(([code, stdout = '', stderr = '']) => {
                if (code === 124) timedOut();
                else finish({ ok: code === 0, stdout, stderr, code });
            }).catch(failed);
        } catch (e) {
            finish({ ok: false, stdout: '', stderr: `${e.message}`, code: -1 });
        }
    });
}

// Tests send every version check to a server on this computer.
export const net = { origin: null };

// --- versions ----------------------------------------------------------------

/** The version number in `text`, or null. */
export const versionIn = (text) => `${text ?? ''}`.match(VERSION)?.[0] ?? null;

/** Below 0, 0 or above 0, by the rules of semver.org. */
export function compareVersions(a, b) {
    const split = (v) => {
        const at = v.indexOf('-');
        return at < 0 ? [v, ''] : [v.slice(0, at), v.slice(at + 1)];
    };
    const order = (x, y) => {
        const nx = /^\d+$/.test(x), ny = /^\d+$/.test(y);
        if (nx && ny) return Number(x) - Number(y);
        if (nx !== ny) return nx ? -1 : 1;
        return x < y ? -1 : x > y ? 1 : 0;
    };
    const [na, pa] = split(a), [nb, pb] = split(b);
    const ma = na.split('.'), mb = nb.split('.');
    for (let i = 0; i < 3; i++) {
        const d = order(ma[i] ?? '0', mb[i] ?? '0');
        if (d) return d;
    }
    if (!pa || !pb) return pa ? -1 : pb ? 1 : 0;
    const qa = pa.split('.'), qb = pb.split('.');
    for (let i = 0; i < Math.max(qa.length, qb.length); i++) {
        if (qa[i] === undefined || qb[i] === undefined) return qa[i] === undefined ? -1 : 1;
        const d = order(qa[i], qb[i]);
        if (d) return d;
    }
    return 0;
}

const writable = (path) => {
    try {
        return Gio.File.new_for_path(path).query_info('access::can-write', Gio.FileQueryInfoFlags.NONE, null)
            .get_attribute_boolean('access::can-write');
    } catch {
        return false;
    }
};

// --- how a tool was installed ------------------------------------------------

/**
 * How the copy at `path` was installed, from where its links lead:
 * { by, label, root, real }. `by` is one of bun, npm, pnpm, brew, self (the
 * vendor's own installer), system, manager (nvm-like tools, uv) or unknown.
 */
export function installSource(tool, path, { canWrite = writable } = {}) {
    const real = realPath(path) ?? path;
    const found = (by, label, root = null) => ({ by, label, root, real });
    let m;
    if ((m = /\/\.volta\/|\/mise\/|\/\.asdf\/|\/(?:mise|volta-shim)$/.exec(real))) {
        return found('manager', m[0].includes('volta') ? 'Volta' : m[0].includes('mise') ? 'mise' : 'asdf');
    }
    if (/\/uv\/tools\//.test(real)) return found('manager', 'uv');
    if (/\/pipx\/venvs\//.test(real)) return found('manager', 'pipx');
    if (real.startsWith('/nix/store/')) return found('manager', 'Nix');
    if ((m = /^(.*)\/install\/global\/node_modules\//.exec(real))) return found('bun', 'Bun', m[1]);
    if ((m = /^(.*)\/(?:Cellar|Caskroom)\/([^/]+)\//.exec(real))) return { ...found('brew', 'Homebrew', m[1]), formula: m[2] };
    // pnpm puts small start scripts next to its store instead of links.
    if ((m = /^(.*\/pnpm)\/(?:global\/|bin\/[^/]+$|[^/]+$)/.exec(real)) && !real.includes('/lib/node_modules/')) return found('pnpm', 'pnpm', m[1]);
    if ((m = /^(.*)\/lib\/node_modules\//.exec(real))) {
        return canWrite(`${m[1]}/lib/node_modules`) ? found('npm', 'npm', m[1]) : found('system', "your system's software");
    }
    if (tool.self?.at.test(real) || tool.self?.at.test(path)) {
        return canWrite(GLib.path_get_dirname(real)) ? found('self', `${tool.name}'s own installer`) : found('system', "your system's software");
    }
    if (/^\/(usr|opt|bin|snap|var|app)\//.test(real)) return found('system', "your system's software");
    return found('unknown', null);
}

function npmVersionFromPackage(npm) {
    if (!npm) return '';
    const real = realPath(npm) ?? npm;
    const pkg = /^(.*\/node_modules\/npm)\//.exec(real)?.[1];
    if (!pkg) return '';
    try {
        return versionIn(JSON.parse(readFile(`${pkg}/package.json`)).version) ?? '';
    } catch {
        return '';
    }
}

/** The package managers on this computer, and the Node.js version. Starts npm and node only when needed. */
export async function packageManagers({ dirs = programDirs(), cancel = null, probeNode = true, probeNpm = true, probePrefix = true } = {}) {
    const [bun, npm, pnpm, brew, node] = ['bun', 'npm', 'pnpm', 'brew', 'node'].map((n) => findProgram(n, dirs));
    const env = { PATH: dirs.join(':') };
    const ask = async (...argv) => (argv[0] ? (await runProbe(argv, { timeoutMs: 8000, env, cancel })).stdout.trim() : '');
    const npmPkgVersion = probeNpm ? npmVersionFromPackage(npm) : '';
    const [nodeVersion, npmVersion, prefix] = await Promise.all([
        probeNode ? ask(node, '--version') : '',
        probeNpm ? (npmPkgVersion || ask(npm, '--version')) : '',
        probePrefix ? ask(npm, 'prefix', '-g') : '',
    ]);
    // A prefix only root can write to is npm's default on most systems. ~/.local
    // works without root, and its bin folder is on the usual path.
    const own = prefix.startsWith('/') && [`${prefix}/lib/node_modules`, `${prefix}/lib`, prefix].find((d) => GLib.file_test(d, GLib.FileTest.IS_DIR));
    return {
        bun, npm, pnpm, brew,
        node: probeNode ? versionIn(nodeVersion) : undefined,
        npmMajor: Number.parseInt(npmVersion, 10) || 0,
        npmPrefix: own && writable(own) ? prefix : `${GLib.get_home_dir()}/.local`,
        probed: { node: probeNode, npm: probeNpm, prefix: probePrefix },
    };
}

// npm 12 and later skips a global package's install script unless it is named.
const npmArgv = (tool, managers, prefix) => [managers.npm, 'install', '-g', '--prefix', prefix, '--no-fund', '--no-audit',
    ...(tool.noScripts ? ['--ignore-scripts'] : tool.scripts && managers.npmMajor >= 12 ? [`--allow-scripts=${tool.npm}`] : []),
    `${tool.npm}@latest`];
const bunArgv = (tool, managers) => [managers.bun, 'add', '-g', ...(tool.scripts ? ['--trust'] : []), `${tool.npm}@latest`];

function needsNode(tool, managers) {
    if (!tool.node) return null;
    const least = tool.node.split('.').slice(0, 2).join('.').replace(/\.0$/, '');
    if (!managers.node) return `${tool.name} needs Node.js ${least} or newer. Install Node.js with your system's software app first.`;
    if (compareVersions(managers.node, tool.node) < 0) {
        return `${tool.name} needs Node.js ${least} or newer. This computer has ${managers.node}.`;
    }
    return null;
}

/** How to install `tool`: { argv, env } or { why } when Workspace can't do it. */
export function installPlan(tool, managers) {
    if (!tool.npm || tool.install === false) return { why: `${tool.name} installs from its website.`, site: true };
    const why = needsNode(tool, managers);
    if (why) return { why };
    if (managers.bun) return { argv: bunArgv(tool, managers), env: {} };
    if (managers.npm) return { argv: npmArgv(tool, managers, managers.npmPrefix), env: {} };
    return { why: 'Installing needs npm or Bun. Install Node.js with your system\'s software app, then open this page again.' };
}

// Download and run in the same scope as other jobs. Only the registry supplies
// the URL. The installer writes to a private staging folder so it cannot change
// the old binary on failure, migrate other copies on PATH or overwrite a backup.
const DOWNLOAD = "curl -q -fsS --proto =https --max-time 30 --max-filesize 262144 -w '%{http_code}' -o \"$work/install.sh\"";
// Keep the probe in the job's process group so Stop reaches it without systemd.
const CHECK_INSTALL = 'timeout --foreground -k 2 45 "$work/bin/kimi" --version';
const INSTALL = `set -eu
umask 077
cd -P "$HOME/.kimi-code/bin"
[[ "$PWD" == "$HOME/.kimi-code/bin" ]]
work=$(mktemp -d .workspace-XXXXXXXX)
trap 'find -P "$work" -xdev -depth -delete' EXIT
status=$(${DOWNLOAD} "$1")
[[ "$status" == 200 && -s "$work/install.sh" ]]
bash -n "$work/install.sh"
export HOME="$PWD/$work"
printf '%s\\n' 'proto = "=https"' 'proto-redir = "=https"' 'speed-limit = 1024' 'speed-time = 60' > "$HOME/.curlrc"
export TMPDIR="$HOME" KIMI_INSTALL_DIR="$HOME" KIMI_CODE_HOME="$HOME" KIMI_NO_MODIFY_PATH=1
bash "$work/install.sh"
[[ -x "$work/bin/kimi" && -f "$work/bin/kimi" && ! -L "$work/bin/kimi" ]]
${CHECK_INSTALL}
[[ ! -L kimi && "$(stat -c %d:%i:%h kimi)" == "$2:1" ]]
mv -T "$work/bin/kimi" kimi`;

function installerPlan(tool, source, path) {
    const home = GLib.get_home_dir();
    const url = tool.self.installer;
    const target = `${home}/${tool.self.file}`;
    const stamp = url && identity(target);
    if (!url?.startsWith('https://') || source.real !== target || realPath(path) !== target || !stamp)
        return { why: `Update this copy from ${tool.name}'s website.` };
    return {
        argv: ['/usr/bin/env', '-i', `HOME=${home}`, 'PATH=/usr/bin:/bin', '/usr/bin/bash', '-c', INSTALL, 'installer', url, stamp],
        installer: url, target, stamp,
        commands: `${DOWNLOAD} ${url}\nbash "$work/install.sh"\n${CHECK_INSTALL}\nmv -T "$work/bin/kimi" ${commandText([target])}`,
    };
}

/** Return a command or a reason, or null until we know which updater the installed version supports. */
export function updatePlan(tool, source, path, managers, version = null, latest = null) {
    const missing = (name) => ({ why: `${tool.name} was installed with ${name}, which is no longer here.` });
    // A package can only be updated under the name it was installed with.
    const other = source.real.includes('/node_modules/') && tool.npm && !source.real.includes(`/node_modules/${tool.npm}/`);
    if (['bun', 'npm'].includes(source.by) && (other || !tool.npm)) {
        return { why: `This copy came from another package. Update it with ${source.label}.` };
    }
    switch (source.by) {
    case 'bun':
        return managers.bun ? { argv: bunArgv(tool, managers), env: { BUN_INSTALL: source.root } } : missing('Bun');
    case 'npm':
        return managers.npm ? { argv: npmArgv(tool, managers, source.root), env: {} } : missing('npm');
    case 'pnpm':
        if (!tool.npm) return { why: `Update ${tool.name} with pnpm.` };
        return managers.pnpm ? {
            argv: [managers.pnpm, 'add', '-g', ...(tool.scripts ? [`--allow-build=${tool.npm}`] : []), `${tool.npm}@latest`],
            env: { PNPM_HOME: source.root },
        } : missing('pnpm');
    case 'brew':
        if (!tool.brew?.includes(source.formula)) return { why: 'Check the package name in Homebrew before updating.' };
        return managers.brew ? { argv: [managers.brew, 'upgrade', source.formula], env: {} } : missing('Homebrew');
    case 'self':
        if (tool.self.since && !version) return null;
        if (tool.self.since && compareVersions(version, tool.self.since) < 0)
            return installerPlan(tool, source, path);
        if (tool.id === 'opencode' && version?.startsWith('1.') && latest?.startsWith('2.'))
            return { why: 'To switch to OpenCode 2, run opencode upgrade --major in a terminal.' };
        if (tool.id === 'goose' && GLib.file_test('/lib/ld-linux-riscv64-lp64d.so.1', GLib.FileTest.EXISTS))
            return { why: 'Goose does not publish updates for RISC-V. Update it the way you installed it.' };
        return tool.self.args ? { argv: [path, ...tool.self.args], env: {} } : { why: `${tool.name} updates itself when you use it.`, itself: true };
    case 'system':
        return { why: "Your system's updates include it." };
    case 'manager':
        return { why: `Update it with ${source.label}, which installed it.` };
    default:
        return { why: "Workspace can't tell how this copy was installed, so update it the same way you installed it." };
    }
}

// --- removal -----------------------------------------------------------------

const inHome = (path) => path.startsWith(`${GLib.get_home_dir()}/`)
    && GLib.canonicalize_filename(path, '/') === path && !/[\x00-\x1f\x7f]/.test(path);

// Record both the launcher and its target. Replacing either after confirmation
// invalidates the plan. A symlink is safe to trash only as a leaf.
function identity(path, type = Gio.FileType.REGULAR, singleLink = true) {
    const parent = GLib.path_get_dirname(path);
    if (!inHome(path) || realPath(parent) !== parent || !writable(parent)) return null;
    try {
        const info = Gio.File.new_for_path(path).query_info('standard::type,unix::device,unix::inode,unix::nlink',
            Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() !== type || (singleLink && type !== Gio.FileType.DIRECTORY && info.get_attribute_uint32('unix::nlink') !== 1)) return null;
        return `${info.get_attribute_uint32('unix::device')}:${info.get_attribute_as_string('unix::inode')}`;
    } catch { return null; }
}

const normalizeName = (s) => s.toLowerCase().replace(/[^a-z0-9]/g, '');

function launchedSettings(tool, entry) {
    if (GLib.getenv('GIO_LAUNCHED_DESKTOP_FILE') === entry.path || (entry.flatpak && GLib.getenv('FLATPAK_ID') === entry.flatpak))
        return true;
    const name = normalizeName(tool.name);
    for (let pid = 'self', i = 0; pid && i < 64; i++) {
        const status = readFile(`/proc/${pid}/status`);
        if (!status) break;
        const comm = /^Name:\s*(.+)$/m.exec(status)?.[1] ?? '';
        if (normalizeName(comm).includes(name) || readFile(`/proc/${pid}/cgroup`)?.includes(entry.flatpak || tool.id)) return true;
        pid = /^PPid:\s*([1-9]\d*)$/m.exec(status)?.[1];
    }
    return false;
}

function appRemoval(tool, path, dirs) {
    const entry = readEntry(path);
    const file = GLib.path_get_basename(path);
    if (!entry || !tool.entry?.test(file)) return { why: 'Remove this website in the browser that installed it.' };
    if (launchedSettings(tool, entry)) return { why: 'This app opened Settings. Close both and open Settings on its own first.' };
    if (/\.appimage$/i.test(entry.executable)) return { why: `Move ${entry.executable} to the Trash to remove this AppImage.` };
    const id = entry.flatpak;
    const base = `${GLib.get_user_data_dir()}/flatpak`;
    const real = realPath(path);
    const flatpak = findProgram('flatpak', dirs);
    if (id && /^[a-zA-Z][\w-]*(?:\.[\w-]+){2,}$/.test(id) && file === `${id}.desktop`
        && inHome(path) && path === `${base}/exports/share/applications/${file}`
        && real?.startsWith(`${base}/app/${id}/`) && real.endsWith(`/export/share/applications/${file}`)
        && realPath(base) === base && writable(`${base}/app`) && flatpak) {
        const copies = installedPaths(tool);
        if (copies.includes(path)) {
            const remaining = copies.filter((p) => realPath(p) !== real);
            return { argv: [flatpak, 'uninstall', '--user', '--app', '--noninteractive', id], path, real, remaining };
        }
    }
    return { why: id || path.includes('/flatpak/') ? 'Remove this Flatpak in your software app.'
        : 'Remove this app in your software app. For an AppImage, move the downloaded file to the Trash.' };
}

/** Inspect only on demand. A name on PATH alone never authorizes removal. */
export function uninstallPlan(id, path) {
    const tool = toolInfo(id);
    const dirs = programDirs();
    if (tool.kind === 'app') return appRemoval(tool, path, dirs);
    const { by, label, root, real, formula } = installSource(tool, path);
    const manual = { why: by === 'system' ? 'Remove this system package in your software app.'
        : label && by !== 'self' ? `Use ${label} to remove this copy.`
            : `Workspace can't verify this copy. Remove ${path} the way you installed it.` };
    if (['system', 'manager', 'unknown'].includes(by) || !inHome(real)) return manual;
    const paths = installedPaths(tool);
    // Package managers can hard-link binaries from a shared cache. Only
    // insist on a single link for files we move or replace ourselves.
    const target = identity(real, Gio.FileType.REGULAR, by === 'self');
    const launcher = path === real ? target : identity(path, Gio.FileType.SYMBOLIC_LINK, by === 'self');
    if (!target || !launcher || path !== paths[0]) return manual;
    const remaining = paths.filter((p) => realPath(p) !== real);
    const plan = { path, real, target, launcher, remaining };
    if (by === 'self') {
        const { file, current, bundle, versionFile } = tool.self;
        const home = GLib.get_home_dir();
        const rel = real.slice(home.length + 1);
        const match = typeof file === 'string' ? file === rel : file.exec(rel);
        if (!match) return manual;
        const links = [`.local/bin/${tool.bin[0]}`, ...(tool.self.links ?? [])].map((p) => `${home}/${p}`)
            .filter((p) => p !== real && realPath(p) === real);
        if (path !== real && !links.includes(path)) return manual;
        const files = [];
        const folders = [];
        if (match[1]) {
            const release = `${home}/${match[1]}`;
            folders.push(release);
            if (current && realPath(`${home}/${current}`) === release) links.push(`${home}/${current}`);
        } else files.push(real);
        if (bundle) {
            const dir = `${home}/${bundle}`;
            const marker = `${dir}/managed-install.json`;
            if (!identity(marker)) return manual;
            try {
                const meta = JSON.parse(logText(marker, 4096));
                if (meta.kind !== 'pi-managed-install' || meta.layout !== 'releases-v1') return manual;
            } catch { return manual; }
            folders.push(dir);
        }
        if (versionFile && identity(`${home}/${versionFile}`)) {
            const version = logText(`${home}/${versionFile}`, 128).trim();
            const bin = `${real}-bin-${version}`;
            if (versionIn(version) === version && identity(bin)) files.push(bin);
        }
        const stamps = [...links.map((p) => identity(p, Gio.FileType.SYMBOLIC_LINK)),
            ...files.map((p) => identity(p)), ...folders.map((p) => identity(p, Gio.FileType.DIRECTORY))];
        if (stamps.includes(null)) return manual;
        return { ...plan, stamps, argv: ['/usr/bin/gio', 'trash', '--', ...links, ...files, ...folders] };
    }

    const manager = findProgram(by, dirs);
    if (!manager || !inHome(root) || realPath(root) !== root || !writable(root)) return manual;
    if (by === 'brew') {
        if (path !== `${root}/bin/${tool.bin[0]}` || !tool.brew?.includes(formula) || realPath(manager) !== realPath(`${root}/bin/brew`)) return manual;
        return { ...plan, argv: [manager, 'uninstall', formula], env: { HOMEBREW_NO_AUTOREMOVE: '1' } };
    }
    const pkg = tool.npm;
    if (!pkg) return manual;
    if (by === 'pnpm') {
        const global = `${root}/global`;
        if (realPath(global) !== global || !writable(global)) return manual;
        // pnpm's launcher names the global package. Do not guess from its basename.
        if (path !== real || !logText(path, 8192).includes(`/node_modules/${pkg}/`)) return manual;
        return { ...plan, argv: [manager, 'remove', '-g', pkg], env: { PNPM_HOME: root, npm_config_ignore_scripts: 'true' } };
    }
    const modules = `${root}/${by === 'npm' ? 'lib' : 'install/global'}/node_modules`;
    if (path !== `${root}/bin/${tool.bin[0]}` || !real.startsWith(`${modules}/${pkg}/`) || !writable(modules)) return manual;
    return by === 'npm'
        ? { ...plan, argv: [manager, 'uninstall', '-g', '--prefix', root, '--ignore-scripts', pkg] }
        : { ...plan, argv: [manager, 'remove', '-g', '--ignore-scripts', pkg], env: { BUN_INSTALL: root } };
}

// Process names only. Do not read arguments, which can include private prompts.
export async function toolRunning(tool, cancel) {
    const res = await runProbe(['/usr/bin/ps', '-u', GLib.get_user_name(), '-o', 'comm='], { cancel, timeoutMs: 2000 });
    const names = [tool.name, ...(tool.bin ?? [])].map(normalizeName);
    return res.ok && res.stdout.split('\n').some((s) => names.includes(normalizeName(s)));
}

// --- version checks ----------------------------------------------------------

/** The version readable straight from the installed files or path, or null. */
export function localVersion(source) {
    const pkg = /^.*\/node_modules\/(?:@[^/]+\/)?[^/]+/.exec(source.real)?.[0];
    if (pkg) {
        try {
            const version = versionIn(JSON.parse(readFile(`${pkg}/package.json`)).version);
            if (version) return version;
        } catch { /* Ask the program. */ }
    }
    const named = /\/(?:versions\/|grok-|agent-host-)(\d+\.\d+\.\d+)(?=[-/]|$)/.exec(source.real);
    return named ? named[1] : null;
}

/** The installed version. Reads it from the files where it can, and only then starts `--version`. */
export async function installedVersion(tool, source, path, { dirs = programDirs(), cancel = null } = {}) {
    const local = localVersion(source);
    if (local) return local;
    // Some tools start Node.js, which a desktop session's PATH may lack.
    const res = await runProbe([path, '--version'], { timeoutMs: 5000, env: { PATH: dirs.join(':') }, cancel });
    return res.ok ? versionIn(res.stdout) ?? versionIn(res.stderr) : null;
}

const checked = new Map();

async function fetchText(url, cancel = null) {
    const to = net.origin ? url.replace(/^https:\/\/[^/]+/, net.origin) : url;
    // -q comes first so a ~/.curlrc cannot change anything. No redirects.
    const res = await runProbe(['curl', '-q', '-fsS', '-g', '--proto', net.origin ? '=http' : '=https', '--max-time', `${CHECK_SECONDS}`,
        '--max-filesize', `${MAX_REPLY}`, '-H', 'User-Agent: workspace-settings', to], { timeoutMs: (CHECK_SECONDS + 2) * 1000, cancel });
    return res.ok && res.stdout.length <= MAX_REPLY ? res.stdout : null;
}

/**
 * The newest version the vendor publishes, or null when that can't be told.
 * Answers are kept for ten minutes. `refresh` asks again.
 */
export async function latestVersion(tool, source, { refresh = false, cancel = null } = {}) {
    const other = tool.latest && (!tool.latest.when || tool.latest.when.test(source.real)) ? tool.latest : null;
    const url = other?.json ?? other?.text ?? (tool.npm ? `${NPM_REGISTRY}/${tool.npm.replace('/', '%2F')}/latest` : null);
    if (!url) return null;
    const old = checked.get(url);
    if (!refresh && old && GLib.get_monotonic_time() - old.at < CACHE_US) return old.version;
    const text = await fetchText(url, cancel);
    let version = null;
    if (text !== null) {
        try { version = versionIn(other?.text ? text.slice(0, 200) : JSON.parse(text)[other?.field ?? 'version']); } catch { /* Not an answer. */ }
    }
    if (version) checked.set(url, { version, at: GLib.get_monotonic_time() });
    return version;
}

/** Whether a tool that has a documented status command is signed in: true, false or null (not known). */
export async function signedIn(tool, path, { dirs = programDirs(), cancel = null } = {}) {
    if (!tool.status || !path) return null;
    // The reply can name the account, so only the exit code is used.
    const res = await runProbe([path, ...tool.status], { timeoutMs: 8000, environ: toolEnv(dirs), cancel, silence: true });
    if (res.cancelled || res.timedOut) return null;
    return res.code === 0 ? true : res.code === 1 ? false : null;
}

// --- running a command -------------------------------------------------------

function toolEnv(dirs, extra = {}) {
    let env = childEnv();
    env = GLib.environ_setenv(env, 'PATH', dirs.join(':'), true);
    env = GLib.environ_setenv(env, 'NO_COLOR', '1', true);
    for (const [k, v] of Object.entries(extra)) env = GLib.environ_setenv(env, k, v, true);
    return env;
}

// One name for every install, so systemd refuses a second one at the same
// time, also from another Settings window.
const SCOPE = 'workspace-ai-tools.scope';
const JOB_SECONDS = 20 * 60;

/** `argv` in a scope of its own, or in a process group of its own without systemd. */
export const scopedArgv = (argv, systemd = usesAppSlice()) => (systemd
    ? ['systemd-run', '--user', '--scope', '--quiet', '--collect', `--unit=${SCOPE}`, '--slice=app.slice', '--', ...argv]
    : ['setsid', '--', ...argv]);

/** A command as one line of text to read. It is never parsed again. */
export const commandText = (argv) => argv.map((text) => (
    /^[\w@%+=:,./-]+$/.test(text) ? text : GLib.shell_quote(text)
)).join(' ');

export const logFile = (id) => `${GLib.get_user_cache_dir()}/workspace/ai-tools/${id}.log`;

/** The end of a log, without terminal codes. */
export function logText(path, most = 64 * 1024) {
    let stream, bytes;
    try {
        stream = Gio.File.new_for_path(path).read(null);
        stream.seek(0, GLib.SeekType.END, null);
        stream.seek(Math.max(0, stream.tell() - most), GLib.SeekType.SET, null);
        bytes = stream.read_bytes(most, null);
    } catch { return ''; }
    finally { stream?.close(null); }
    return textDecoder.decode(bytes.get_data())
        // eslint-disable-next-line no-control-regex
        .replace(/\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-_])/g, '')
        .replace(/\r\n/g, '\n')
        .replace(/[^\n]+/g, (line) => line.slice(line.lastIndexOf('\r') + 1))
        .replace(/[\x00-\x08\x0b-\x1f\x7f]/g, '');
}

/**
 * Run `plan` and resolve to { ok, cancelled, busy, timedOut, code }. Output goes
 * to logFile(id), so an install finishes even when Settings closes. Cancelling
 * stops every process of the command.
 */
export async function runPlan(id, plan, cancel, { dirs = programDirs(), systemd = usesAppSlice(), seconds = JOB_SECONDS } = {}) {
    // Another window's job keeps its log, and cancelling this one must not stop it.
    if (systemd && (await runCmd(['systemctl', '--user', '--quiet', 'is-active', SCOPE])).ok)
        return { ok: false, cancelled: cancel.is_cancelled(), busy: true, timedOut: false, code: -1 };
    return new Promise((resolve) => {
        const log = logFile(id);
        let proc;
        try {
            GLib.mkdir_with_parents(GLib.path_get_dirname(log), 0o700);
            if (cancel.is_cancelled()) return resolve({ ok: false, cancelled: true });
            if (plan.path && JSON.stringify(uninstallPlan(id, plan.path)) !== JSON.stringify(plan))
                throw new Error('The installation changed. Check the tool again before removing it.');
            if (plan.installer && (plan.installer !== toolInfo(id).self.installer || identity(plan.target) !== plan.stamp))
                throw new Error('The installation changed. Check for updates again.');
            GLib.file_set_contents(log, '');
            const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDERR_MERGE });
            launcher.set_environ(toolEnv(dirs, plan.env));
            launcher.set_cwd(GLib.get_home_dir());
            launcher.set_stdout_file_path(log);
            proc = launcher.spawnv(scopedArgv(plan.argv, systemd));
        } catch (e) {
            try { GLib.file_set_contents(log, `${e.message}\n`); } catch { /* The result still says it failed. */ }
            resolve({ ok: false, cancelled: false, busy: false, timedOut: false, code: -1 });
            return;
        }
        const pid = proc.get_identifier();
        let timedOut = false;
        let hard = 0;
        let gone = null; // Runs once the group is empty, or after the hard stop.
        const stop = () => {
            if (systemd) runCmd(['systemctl', '--user', 'stop', SCOPE], { timeoutMs: 120_000 });
            else runCmd(['kill', '-TERM', '--', `-${pid}`]);
            hard ||= GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 5, () => {
                hard = 0;
                if (systemd) runCmd(['systemctl', '--user', 'kill', '--signal=KILL', SCOPE]);
                else runCmd(['kill', '-KILL', '--', `-${pid}`]).then(() => gone?.());
                return GLib.SOURCE_REMOVE;
            });
        };
        let timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, seconds, () => {
            timer = 0;
            timedOut = true;
            stop();
            return GLib.SOURCE_REMOVE;
        });
        // Not a direct connect(): it would run `stop` inside the caller's cancel().
        const asked = cancel.connect(() => GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            if (proc.get_identifier()) stop();
            return GLib.SOURCE_REMOVE;
        }));
        proc.wait_async(null, (p, res) => {
            try { p.wait_finish(res); } catch { /* Read the exit state below. */ }
            if (timer) GLib.source_remove(timer);
            timer = 0;
            if (asked) GLib.idle_add(GLib.PRIORITY_DEFAULT, () => { cancel.disconnect(asked); return GLib.SOURCE_REMOVE; });
            const ok = p.get_successful();
            const finish = () => {
                gone = null;
                if (hard) GLib.source_remove(hard);
                hard = 0;
                const cancelled = cancel.is_cancelled();
                resolve({
                    ok: ok && !cancelled && !timedOut, cancelled, timedOut,
                    busy: !ok && /workspace-ai-tools\.scope (was already|already exists)/.test(logText(log)),
                    code: p.get_if_exited() ? p.get_exit_status() : -1,
                });
            };
            if (!hard || systemd) { finish(); return; }
            // The command is gone, but what it started may still run.
            gone = finish;
            const look = () => runCmd(['kill', '-0', '--', `-${pid}`]).then((left) => {
                if (!gone) return;
                if (left.ok) GLib.timeout_add(GLib.PRIORITY_DEFAULT, 200, () => { look(); return GLib.SOURCE_REMOVE; });
                else finish();
            });
            look();
        });
    });
}

// --- signing in --------------------------------------------------------------

// How each terminal takes a command as separate arguments.
const TERMINALS = [
    ['xdg-terminal-exec'], ['ptyxis', '--'], ['kgx', '--'], ['gnome-terminal', '--'], ['konsole', '-e'], ['ghostty', '-e'],
    ['foot'], ['kitty'], ['wezterm', 'start', '--'], ['alacritty', '-e'], ['xfce4-terminal', '-x'], ['xterm', '-e'],
];

/** `argv` inside the user's terminal, or null when there is none. */
export function terminalArgv(argv, has = (name) => GLib.find_program_in_path(name)) {
    const terminal = TERMINALS.find(([name]) => has(name));
    return terminal ? [has(terminal[0]), ...terminal.slice(1), ...argv] : null;
}

/** The command that signs in to `tool`. env(1) gives it the PATH its Node.js may need. */
export const loginArgv = (tool, path, dirs = programDirs()) => ['/usr/bin/env', `PATH=${dirs.join(':')}`, path, ...tool.login];
