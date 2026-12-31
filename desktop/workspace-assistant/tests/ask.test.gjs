import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { findAgent } from './registry.js';
import { ask, handOff, launch } from '../ask.js';
import { unavailable, writeAll } from '../magic-agent.js';

function check(value, detail) { if (!value) throw Error(detail); }
const root = GLib.dir_make_tmp('magic-test-XXXXXX');
const script = root + '/fake';
const cfg = root + '/config.json';
const called = root + '/calls';
const pid = root + '/pid';
const picture = root + '/picture';
const socket = root + '/socket';
const later = ms => new Promise(resolve => GLib.timeout_add(0, ms, () => { resolve(); return GLib.SOURCE_REMOVE; }));
const desktop = root + '/fake.desktop';
const scope = root + '/systemd-run';
const terminal = root + '/xdg-terminal-exec';
const percent = root + '/fake %cli';
GLib.setenv('WORKSPACE_CONFIG', cfg, true);
GLib.setenv('XDG_RUNTIME_DIR', root, true);
const exists = file => GLib.file_test(file, GLib.FileTest.EXISTS);
const set = localOnly => GLib.file_set_contents(cfg, JSON.stringify({ agent: { default: 'codex', localOnly } }));
const make = body => {
    GLib.file_set_contents(script, '#!/bin/sh\nset -eu\n' + body);
    GLib.spawn_sync(null, ['/usr/bin/chmod', '700', script], null, 0, null);
};
try {
    const agent = findAgent('codex', script);
    const prompt = 'Untrusted $(false)';
    set(true);
    make('echo started >> "' + called + '"\ncat');
    check(!(await ask({ agent, prompt })).ok, 'localOnly CLI');
    check(!(await handOff({ agent: { ...agent, kind: 'app' }, prompt })).ok, 'localOnly app');
    check(!exists(called), 'Agent contacted before permission');
    check(unavailable({ ...agent, pictures: false }, { default: agent.id }, true), 'Text only');
    set(false);
    let copied;
    const long = '中'.repeat(65536);
    const copy = text => { copied = text; throw Error('Stop before launch'); };
    await handOff({ agent, prompt, answer: long, copy });
    check(copied === prompt + '\n\n' + long, 'Continue accepts a full answer');
    copied = null;
    await handOff({ agent, prompt: 'x'.repeat(32769), copy });
    check(!copied, 'Original question limit');
    const cancel = new Gio.Cancellable();
    cancel.cancel();
    check(!(await ask({ agent, prompt, cancel })).ok && !exists(called), 'Already cancelled');
    make(`test -z "$(ls -A)"
case "$*" in *--ignore-user-config*shell_tool=false*) ;; *) exit 1;; esac
cat
printf '<a href="file:///tmp/x">run</a>'`);
    let output = '';
    const result = await ask({ agent, prompt, onText: text => { output += text; } });
    check(result.ok && output === prompt + '<a href="file:///tmp/x">run</a>', 'Literal answer ' + JSON.stringify(result));
    make(`test "$2" = --image && test "$3" = "${script}" && test "$4" = --ignore-user-config || exit 1
case "$*" in *skills.include_instructions=false*) ;; *) exit 1;; esac
cat >/dev/null
printf 'a\\000b'`);
    check((await ask({ agent, prompt, picture: script })).text === 'ab', 'Codex picture and NUL in answer');
    // An npm program of nvm: its `node` is beside it and not in the PATH.
    GLib.file_set_contents(root + '/magic-node', '#!/bin/sh\ncat\n');
    GLib.spawn_sync(null, ['/usr/bin/chmod', '700', root + '/magic-node'], null, 0, null);
    GLib.file_set_contents(script, '#!/usr/bin/env magic-node\n');
    GLib.spawn_sync(null, ['/usr/bin/chmod', '700', script], null, 0, null); // an older GLib drops the mode
    check((await ask({ agent, prompt })).text === prompt, 'a runtime beside the assistant');
    make(`case "$*" in *--restricted*--tools*--strict-mcp-config*) ;; *) exit 1;; esac
cat >/dev/null
echo '{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"Hello"}}}'
echo '{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"!"}}}'`);
    check((await ask({ agent: findAgent('claude-code', script), prompt })).text === 'Hello!', 'Claude stream');
    make(`test -z "$(ls -A)"
test "$XDG_CONFIG_HOME" = "$PWD"
test "$XDG_DATA_HOME" = "$PWD/data"
test "$OPENCODE_DISABLE_PROJECT_CONFIG" = 1
test -z "\${OPENCODE_DB:-}"
mkdir -p data/log && echo question > data/log/one && ln -s "${root}" data/link && pwd > "${called}.dir"
case "$OPENCODE_CONFIG_CONTENT" in *'"effect":"deny"'*) ;; *) exit 1;; esac
case "$*" in *--standalone*--format*json*) ;; *) exit 1;; esac
cat >/dev/null
echo '{"type":"text","part":{"text":"Hello!"}}'`);
    GLib.setenv('OPENCODE_DB', root + '/db', true);
    check((await ask({ agent: findAgent('opencode', script), prompt })).text === 'Hello!', 'OpenCode stream');
    const used = new TextDecoder().decode(GLib.file_get_contents(called + '.dir')[1]).trim();
    check(used.startsWith(root) && !exists(used) && exists(script), 'the request is gone, and nothing behind a link');
    make(`cat >/dev/null
echo '{"type":"text","part":{"text":"Partial"}}'
echo '{"type":"error"}'`);
    check(!(await ask({ agent: findAgent('opencode', script), prompt })).ok, 'OpenCode error after partial text');
    make('cat >/dev/null; head -c 1200000 /dev/zero');
    check(!(await ask({ agent, prompt })).ok, 'Output limit');
    make(`cat >/dev/null
sleep 30 &
echo $! > "${pid}"
wait`);
    const running = new Gio.Cancellable();
    GLib.timeout_add(0, 300, () => { running.cancel(); return GLib.SOURCE_REMOVE; });
    check(!(await ask({ agent, prompt, cancel: running })).ok, 'Cancelled');
    const child = Number(new TextDecoder().decode(GLib.file_get_contents(pid)[1]));
    await later(150);
    const stat = '/proc/' + child + '/stat';
    check(!exists(stat) || new TextDecoder().decode(GLib.file_get_contents(stat)[1]).includes(') Z '), 'Child still running');
    // An assistant that reads late must not stop the sheet, so Cancel still works.
    GLib.file_set_contents(picture, new Uint8Array(400000).map((_, i) => i * 7 % 251));
    make('sleep 3');
    const slow = new Gio.Cancellable(), start = GLib.get_monotonic_time();
    GLib.timeout_add(0, 200, () => { slow.cancel(); return GLib.SOURCE_REMOVE; });
    check(!(await ask({ agent: findAgent('claude-code', script), prompt, picture, cancel: slow })).ok &&
        GLib.get_monotonic_time() - start < 2e6, 'Cancel while the assistant does not read');
    // The copy to Core: more than a socket takes at once, while the sheet goes on working.
    const listener = new Gio.SocketListener();
    listener.add_address(Gio.UnixSocketAddress.new(socket), Gio.SocketType.STREAM, 0, null);
    const other = new Promise(resolve => listener.accept_async(null, (l, res) => resolve(l.accept_finish(res)[0])));
    const client = new Gio.SocketClient().connect(Gio.UnixSocketAddress.new(socket), null);
    const server = await other, sent = new Uint8Array(1500000).map((_, i) => i * 7 % 251);
    const writing = writeAll(client.get_output_stream(), sent);
    for (let i = 0; i < 20; i++) { new Uint8Array(1500000).fill(i); await later(5); }
    let at = 0;
    while (at < sent.length) {
        const part = server.get_input_stream().read_bytes(65536, null).toArray();
        check(part.length && part.every((v, i) => v === sent[at + i]), 'Copied bytes at ' + at);
        at += part.length;
        await later(0);
    }
    await writing;
    client.close(null);
    server.close(null);
    listener.close();
    make('exit 1');
    GLib.file_set_contents(desktop, '[Desktop Entry]\nType=Application\nName=Fake\nExec=' + script + '\n');
    GLib.file_set_contents(scope, '#!/bin/sh\nprintf "%s" "$*" > "' + called + '"\n');
    GLib.spawn_sync(null, ['/usr/bin/chmod', '700', scope], null, 0, null);
    GLib.setenv('PATH', root + ':/usr/bin', true);
    GLib.setenv('WORKSPACE_APP_SLICE', '1', true);
    const app = { ...agent, kind: 'app', path: desktop };
    const waiting = new Gio.Cancellable();
    const stalled = () => new Promise(() => {});
    const cancelled = ask({ agent: app, prompt, cancel: waiting, copy: stalled });
    waiting.cancel();
    const limit = new Promise(resolve => GLib.timeout_add(0, 500, () => {
        resolve({ ok: true });
        return GLib.SOURCE_REMOVE;
    }));
    check(!(await Promise.race([cancelled, limit])).ok && !exists(called), 'Cancel while waiting for the clipboard');
    const late = new Gio.Cancellable();
    check(!(await handOff({ agent: app, prompt, cancel: late, copy: () => late.cancel() })).ok &&
        !exists(called), 'Do not launch after cancellation');
    const opened = await handOff({ agent: app, prompt, picture: script,
        copy: (text, image) => { copied = text === prompt && image.length > 0; } });
    check(opened.ok && copied, 'App gets text and image after Core copies them');
    for (let i = 0; i < 100 && !exists(called); i++) GLib.usleep(10000);
    check(new TextDecoder().decode(GLib.file_get_contents(called)[1]).includes('--slice=app.slice'), 'Launch in app scope');
    GLib.unlink(called);
    Gio.File.new_for_path(terminal).make_symbolic_link(scope, null);
    Gio.File.new_for_path(percent).make_symbolic_link(script, null);
    GLib.setenv('PATH', root, true);
    Gio.File.new_for_path(root + '/gjs').make_symbolic_link('/usr/bin/gjs', null);
    await launch('cli', percent, 'Fake');
    for (let i = 0; i < 100 && !exists(called); i++) GLib.usleep(10000);
    check(new TextDecoder().decode(GLib.file_get_contents(called)[1]).includes(percent), 'Literal percent in CLI path');
    print('Assistant gate, stream, limits, app launch and process group tests passed.');
} finally {
    for (const path of [picture, socket, percent, terminal, root + '/gjs', script, cfg, called, pid, desktop, scope]) if (exists(path)) GLib.unlink(path);
    GLib.rmdir(root);
}
