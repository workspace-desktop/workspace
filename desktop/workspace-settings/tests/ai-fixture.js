// A made-up home folder with fake AI tools, and a fake npm registry on a free
// loopback port. Nothing here starts a real tool or leaves this computer.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

export const write = (path, text, mode = 0o644) => {
    GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
    // In one step: the fake programs wait for a file and read it at once.
    GLib.file_set_contents_full(path, text, GLib.FileSetContentsFlags.CONSISTENT, mode);
};
// The tests keep /usr/bin out of the tools' PATH, so real tools are never in reach.
export const script = (path, body) => write(path, `#!/bin/sh\nPATH=$PATH:/usr/bin:/bin\n${body}\n`, 0o755);
export const link = (path, target) => {
    GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
    GLib.unlink(path);
    Gio.File.new_for_path(path).make_symbolic_link(target, null);
};
export const read = (path) => {
    try { return new TextDecoder().decode(GLib.file_get_contents(path)[1]); } catch { return null; }
};
export const exists = (path) => GLib.file_test(path, GLib.FileTest.EXISTS);
export const sleep = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { resolve(); return GLib.SOURCE_REMOVE; }));

/** The scratch folder of runIsolated(), or null outside of it. A FIXTURE from somewhere else does not count. */
export const fixtureFolder = () => {
    const dir = GLib.getenv('FIXTURE') ?? '';
    return GLib.path_get_basename(dir).startsWith('ws-ai-') && GLib.get_user_config_dir() === `${dir}/home/.config` ? dir : null;
};

/** Run `file` again with its HOME and all XDG folders in a scratch folder. Removes the folder afterwards. */
export function runIsolated(file, { broadway = false } = {}) {
    // Broadway's socket path must be short.
    const dir = GLib.dir_make_tmp('ws-ai-XXXXXX');
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.NONE });
    const env = {
        HOME: `${dir}/home`, XDG_CONFIG_HOME: `${dir}/home/.config`, XDG_DATA_HOME: `${dir}/home/.local/share`,
        XDG_STATE_HOME: `${dir}/home/.local/state`, XDG_CACHE_HOME: `${dir}/home/.cache`, XDG_RUNTIME_DIR: dir,
        WORKSPACE_CONFIG: `${dir}/home/.config/workspace/config.json`, PATH: `${dir}/bin:/usr/local/bin:/usr/bin:/bin`,
        GTK_A11Y: 'none', GDK_BACKEND: 'broadway', BROADWAY_DISPLAY: ':73', WAYLAND_DISPLAY: 'wayland-nonexistent', GIO_USE_VFS: 'local',
        FIXTURE: dir,
    };
    for (const name of ['WORKSPACE_APP_SLICE', 'DISPLAY', 'BUN_INSTALL', 'PNPM_HOME', 'CLAUDE_CONFIG_DIR', 'CODEX_HOME', 'CORE_WAYLAND_DISPLAY', 'WORKSPACE_APP_PIDS_FILE', 'WORKSPACE_ROOT',
        'WORKSPACE_THEME', 'WORKSPACE_DISPLAYS', 'WORKSPACE_WORKSPACES']) launcher.unsetenv(name);
    for (const [k, v] of Object.entries(env)) launcher.setenv(k, v, true);
    for (const d of ['home', 'bin']) GLib.mkdir_with_parents(`${dir}/${d}`, 0o755);
    let server = null;
    try {
        if (broadway) {
            server = launcher.spawnv(['sh', '-c', 'exec "$0" "$@" >/dev/null 2>&1', GLib.find_program_in_path('gtk4-broadwayd'), '--unixsocket', `${dir}/http.sock`, ':73']);
            for (let i = 0; i < 200 && !exists(`${dir}/http.sock`); i++) GLib.usleep(10000);
        }
        const child = launcher.spawnv(['gjs', '-m', file, ...ARGV]);
        child.wait(null);
        return child.get_if_exited() && child.get_exit_status() === 0;
    } finally {
        server?.force_exit();
        server?.wait(null);
        clear(Gio.File.new_for_path(dir));
    }
}

function clear(file) {
    if (file.query_file_type(Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null) === Gio.FileType.DIRECTORY) {
        const files = file.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        for (let child = files.next_file(null); child; child = files.next_file(null)) clear(file.get_child(child.get_name()));
        files.close(null);
    }
    file.delete(null);
}

/**
 * Fake tools under `home`. Each writes its arguments to $HOME/calls. npm and
 * bun "install" the version in $HOME/newest by rewriting the package.json, and
 * read $HOME/mode: fail, slow, same or unpack.
 */
export function fakeTools(home) {
    const called = 'printf "%s\\n" "${0##*/} $*" >> "$HOME/calls"';
    const bunModules = `${home}/.bun/install/global/node_modules`;
    const install = (root) => `
mode=$(cat "$HOME/mode" 2>/dev/null)
for last; do :; done
name=\${last%@latest}
case "$1" in
remove|uninstall)
    case "$name" in
    @openai/codex) if [ "$1" = remove ]; then unlink "$HOME/.bun/bin/codex"; else unlink "$HOME/.local/bin/codex"; fi || exit 1 ;;
    *) exit 1 ;;
    esac
    exit 0 ;;
esac
echo "Resolving $name"
[ "$mode" = fail ] && { echo "error: the disk is full" >&2; exit 1; }
[ "$mode" = slow ] && { sleep 60 & echo $! > "$HOME/child"; wait; }
[ "$mode" = same ] && exit 0
mkdir -p "${root}/$name/bin"
printf '{"version":"%s"}' "$(cat "$HOME/newest")" > "${root}/$name/package.json"
printf '#!/bin/sh\\necho fake\\n' > "${root}/$name/bin/run"; chmod 755 "${root}/$name/bin/run"
case $name in
@opencode/cli) ln -sf "${root}/$name/bin/run" "$HOME/.bun/bin/opencode" ;;
esac
[ "$mode" = unpack ] && exit 1
echo "Installed $name"`;
    return {
        bun: () => script(`${home}/.bun/bin/bun`, `${called}\n${install('$HOME/.bun/install/global/node_modules')}`),
        npm: (version = '12.2.1') => script(`${home}/.local/bin/npm`,
            `case "$1" in --version) echo ${version}; exit ;; prefix) echo /usr; exit ;; esac\n${called}\n${install('$HOME/.local/lib/node_modules')}`),
        node: (version = 'v26.1.0') => script(`${home}/.local/bin/node`, `echo ${version}`),
        // A package installed with `bun add -g`.
        bunPackage(name, bin, version, status = 'exit 0') {
            write(`${bunModules}/${name}/package.json`, JSON.stringify({ version }));
            script(`${bunModules}/${name}/bin/${bin}`, `${called}\n${status}`);
            link(`${home}/.bun/bin/${bin}`, `${bunModules}/${name}/bin/${bin}`);
        },
        npmPackage(name, bin, version) {
            write(`${home}/.local/lib/node_modules/${name}/package.json`, JSON.stringify({ version }));
            script(`${home}/.local/lib/node_modules/${name}/${bin}.js`, called);
            link(`${home}/.local/bin/${bin}`, `../lib/node_modules/${name}/${bin}.js`);
        },
        // Claude Code's own installer: a link to a file named after its version.
        claude(version, signed = 0) {
            script(`${home}/.local/share/claude/versions/${version}`, `${called}\ncase "$1" in update) echo Updating ;; auth) exit ${signed} ;; esac`);
            link(`${home}/.local/bin/claude`, `${home}/.local/share/claude/versions/${version}`);
        },
        program: (path, version, body = '') => script(path, `[ "$1" = --version ] && { echo "${version}"; exit; }\n${called}\n${body}`),
        entry(file, { name, exec = '/bin/true', icon = '', mime = '', hidden = false }) {
            write(`${home}/.local/share/applications/${file}`, `[Desktop Entry]\nType=Application\nName=${name}\nExec=${exec} %U\n`
                + (icon ? `Icon=${icon}\n` : '') + (mime ? `MimeType=x-scheme-handler/${mime};\n` : '') + (hidden ? 'NoDisplay=true\n' : ''));
        },
    };
}

/** Answers GET requests from `pages`, a map of path to body. Unknown paths give 404. */
export function fakeServer(pages) {
    const service = new Gio.SocketService();
    const [, bound] = service.add_address(Gio.InetSocketAddress.new_from_string('127.0.0.1', 0), Gio.SocketType.STREAM, Gio.SocketProtocol.TCP, null);
    const requests = [];
    service.connect('incoming', (_s, connection) => {
        connection.get_input_stream().read_bytes_async(8192, GLib.PRIORITY_DEFAULT, null, (input, result) => {
            const head = new TextDecoder().decode(input.read_bytes_finish(result).get_data());
            const path = head.split(' ')[1];
            requests.push(head);
            const body = pages[path];
            const reply = body === undefined ? 'HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n'
                : `HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: ${body.length}\r\n\r\n${body}`;
            connection.get_output_stream().write_all_async(reply, GLib.PRIORITY_DEFAULT, null, (out, res) => {
                try { out.write_all_finish(res); } catch { /* The client hung up at its size limit. */ }
                connection.close_async(GLib.PRIORITY_DEFAULT, null, null);
            });
        });
        return false;
    });
    service.start();
    return { requests, url: `http://127.0.0.1:${bound.get_port()}`, stop() { service.stop(); service.close(); } };
}

export const npmPath = (name) => `/${name.replace('/', '%2F')}/latest`;
