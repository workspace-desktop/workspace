// Exec parsing tests: the same cases as workspace-core's appsearch tests, plus one
// launch through spawnOnCore with hostile file names.
//   dbus-run-session -- gjs -m desktop/workspace-launcher/tests/exec-line.test.js

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';

import { ExecError, execArgv, parseExec, unescapeStringValue } from '../exec-line.js';
import {
    appSliceArgv, openUriOnCore, pipedProcess, procStartTime, recordLaunchedApp,
    sanitizeChildEnv, spawnArgvOnCore, spawnOnCore,
} from '../apps.js';

// Launches below must not land in a record file from the environment.
GLib.unsetenv('WORKSPACE_APP_PIDS_FILE');

let failures = 0;
function check(name, fn) {
    try {
        fn();
    } catch (e) {
        failures++;
        printerr(`FAIL ${name}: ${e.message}`);
    }
}
function eq(actual, expected, what = '') {
    const a = JSON.stringify(actual);
    const b = JSON.stringify(expected);
    if (a !== b) throw new Error(`${what} expected ${b}, got ${a}`);
}
function throwsKind(fn, kind) {
    try {
        fn();
    } catch (e) {
        if (!(e instanceof ExecError)) throw new Error(`expected ExecError ${kind}, got ${e}`);
        if (e.kind !== kind) throw new Error(`expected ${kind}, got ${e.kind}`);
        return;
    }
    throw new Error(`expected ExecError ${kind}, got no error`);
}

// A raw value from the file, expanded with no files or URLs, the way workspace-core's
// launch does. The JS callers get GKeyFile-unescaped values, so the string
// escape step is explicit here.
const BARE = { icon: 'app-icon', name: 'My App', location: '/usr/share/applications/my.desktop' };
const bare = (raw) => execArgv(unescapeStringValue(raw), BARE);

check('splits plain words', () => {
    eq(bare('run  --flag\tx'), ['run', '--flag', 'x']);
    eq(bare('  run  '), ['run']);
});

check('bare launch drops file and url codes', () => {
    eq(bare('run %U --flag %f 100%%'), ['run', '--flag', '100%']);
    eq(bare('run %u %F'), ['run']);
});

check('expands name, icon, location', () => {
    eq(bare('app -qwindowtitle %c %i --from=%k'),
        ['app', '-qwindowtitle', 'My App', '--icon', 'app-icon',
            '--from=/usr/share/applications/my.desktop']);
    eq(execArgv('app %i x', { name: 'N' }), ['app', 'x']);
    eq(execArgv('app %i', { name: 'N', icon: '' }), ['app']);
    eq(bare('app --x=%i'), ['app', '--x=']);
});

check('expands files and urls', () => {
    const fv = {
        files: ['/tmp/a b.txt', '/tmp/c.txt'],
        urls: ['https://example.com/?q=1&r=2'],
        name: 'N',
    };
    eq(execArgv('ed %F', fv), ['ed', '/tmp/a b.txt', '/tmp/c.txt']);
    eq(execArgv('ed %f', fv), ['ed', '/tmp/a b.txt']);
    eq(execArgv('web %U', fv), ['web', 'https://example.com/?q=1&r=2']);
    eq(execArgv('web %u', fv), ['web', 'https://example.com/?q=1&r=2']);
    eq(execArgv('web --open=%u', fv), ['web', '--open=https://example.com/?q=1&r=2']);
    const onlyFiles = { ...fv, urls: [] };
    eq(execArgv('web %u', onlyFiles), ['web', '/tmp/a b.txt']);
    eq(execArgv('web %U', onlyFiles), ['web', '/tmp/a b.txt', '/tmp/c.txt']);
});

check('reports file and url codes', () => {
    eq(parseExec('gedit', {}).targets, false);
    eq(parseExec('gedit %U', {}).targets, true);
    eq(parseExec('gedit --x=%f', {}).targets, true);
    // A code inside a longer quoted word expands to nothing, so the files
    // still get appended.
    eq(parseExec('sh -c "x %f"', {}).targets, false);
    eq(parseExec('app "--input=%u"', {}).targets, false);
    eq(parseExec('viewer "%f"', {}).targets, true);
    eq(parseExec('gedit 100%%f', {}).targets, false);
    // %f and %u take one item; %F and %U take them all.
    eq(parseExec('viewer %f', {}).perTarget, true);
    eq(parseExec('viewer --x=%u', {}).perTarget, true);
    eq(parseExec('viewer %F', {}).perTarget, false);
    eq(parseExec('viewer %f %U', {}).perTarget, false);
    eq(parseExec('gedit', {}).perTarget, false);
});

check('flatpak forwarding survives', () => {
    eq(bare('/usr/bin/flatpak run --branch=stable --file-forwarding org.x.Y @@u %U @@'),
        ['/usr/bin/flatpak', 'run', '--branch=stable', '--file-forwarding', 'org.x.Y', '@@u', '@@']);
});

check('double quotes and escapes', () => {
    eq(bare('app "two words" "a\\"b" "c\\`d" "e\\$f" "g\\\\h"'),
        ['app', 'two words', 'a"b', 'c`d', 'e$f', 'g\\h']);
    eq(bare('app "x\\qy"'), ['app', 'x\\qy']);
    eq(bare('app "" z'), ['app', '', 'z']);
    eq(bare('app --t="a b"c'), ['app', '--t=a bc']);
    eq(bare('app \'x "y" $z\''), ['app', 'x "y" $z']);
    eq(bare('app a\\ b'), ['app', 'a b']);
});

check('undoes string escapes first', () => {
    eq(bare('app\\sx'), ['app', 'x']);
    eq(bare('app "a\\\\\\\\b"'), ['app', 'a\\b']);
    eq(bare('app\\nx'), ['app', 'x']);
});

check('parseExec does not unescape twice', () => {
    // GKeyFile turned `\\s` in the file into `\s`; that must stay a literal
    // `s` escaped by a backslash, not become a space.
    eq(execArgv('app\\sx', {}), ['appsx']);
});

check('percent in quotes', () => {
    eq(bare('app "100%%"'), ['app', '100%']);
    eq(bare('sh -c "echo %c %k %f"'), ['sh', '-c', 'echo   ']);
    // A quoted word that is one code expands as the bare code does.
    eq(bare('app "%c" z'), ['app', 'My App', 'z']);
    eq(bare('app \'%k\''), ['app', '/usr/share/applications/my.desktop']);
    // With nothing to expand to, it drops the argument, as unquoted.
    eq(bare('app "%f" z'), ['app', 'z']);
    eq(bare('app \\%c'), ['app', '%c']);
});

check('quoted lone file code gets the file', () => {
    const fv = { files: ['/tmp/a b.txt', '/tmp/$(id).txt'], name: 'N' };
    eq(execArgv('viewer "%f"', fv), ['viewer', '/tmp/a b.txt']);
    eq(execArgv('viewer \'%F\'', fv), ['viewer', '/tmp/a b.txt', '/tmp/$(id).txt']);
    eq(execArgv('viewer "%u"', fv), ['viewer', '/tmp/a b.txt']);
    // Inside a longer quoted word the code still expands to nothing.
    eq(execArgv('viewer "--input=%f"', fv), ['viewer', '--input=']);
    // A quoted word left empty stays an argument.
    eq(execArgv('viewer "%f%u" z', fv), ['viewer', '', 'z']);
});

check('quoted lone code after -c is quoted text', () => {
    const fv = { files: ['/tmp/$(id).txt'], urls: ['file:///tmp/$(id).txt'], name: '$(id)' };
    for (const code of ['%f', '%F', '%u', '%U', '%c', '%k', '%i']) {
        eq(execArgv(`sh -c "${code}"`, fv), ['sh', '-c', ''], `"${code}"`);
        eq(execArgv(`sh -c '${code}'`, fv), ['sh', '-c', ''], `'${code}'`);
        eq(parseExec(`sh -c "${code}"`, fv).targets, false, `targets of "${code}"`);
    }
    eq(execArgv('bash -lc "%f"', fv), ['bash', '-lc', '']);
    eq(execArgv('python3 -c "%f"', fv), ['python3', '-c', '']);
    // `%%` is still a percent sign there.
    eq(execArgv('sh -c "%%"', fv), ['sh', '-c', '%']);
    // Not an option cluster with c: the lone code expands.
    eq(execArgv('app --c "%f"', fv), ['app', '--c', '/tmp/$(id).txt']);
    eq(execArgv('app -x "%f"', fv), ['app', '-x', '/tmp/$(id).txt']);
    eq(execArgv('app -c1 "%f"', fv), ['app', '-c1', '/tmp/$(id).txt']);
});

check('unknown codes drop like GIO', () => {
    eq(bare('firefox "https://example.com/a%20b"'), ['firefox', 'https://example.com/a0b']);
    eq(bare('app %x y'), ['app', 'y']);
    eq(bare('app a%xb'), ['app', 'ab']);
    eq(bare('app "%Y"'), ['app']);
    // A `%` that ends a word stays as written.
    eq(bare('app 100%'), ['app', '100%']);
    eq(bare('app --title="100%"'), ['app', '--title=100%']);
    eq(bare('app % x'), ['app', '%', 'x']);
});

check('metacharacters stay text', () => {
    eq(bare('app ; rm -rf ~ | cat & $(id) `id` > /tmp/x'),
        ['app', ';', 'rm', '-rf', '~', '|', 'cat', '&', '$(id)', '`id`', '>', '/tmp/x']);
});

check('hostile values stay one argument', () => {
    const fv = {
        files: ['$(touch /tmp/pwned)', 'a\'b"c;d'],
        urls: ['https://x/`id`;rm -rf ~'],
        icon: '\'; rm -rf ~; \'',
        name: '"; reboot; "$(id)',
        location: '/tmp/$(id) x.desktop',
    };
    eq(execArgv('app %c %i %k %F %u', fv), [
        'app', '"; reboot; "$(id)', '--icon', '\'; rm -rf ~; \'',
        '/tmp/$(id) x.desktop', '$(touch /tmp/pwned)', 'a\'b"c;d', 'https://x/`id`;rm -rf ~',
    ]);
    eq(execArgv('sh -c "x %c %f %u"', fv), ['sh', '-c', 'x   ']);
    eq(execArgv('app %c', { ...fv, name: '%k' }), ['app', '%k']);
});

check('deprecated codes drop', () => {
    eq(bare('app %d %D %n %N %v %m x'), ['app', 'x']);
});

check('malformed fails cleanly', () => {
    throwsKind(() => bare(''), 'empty');
    throwsKind(() => bare('   '), 'empty');
    throwsKind(() => bare('%f'), 'empty');
    throwsKind(() => bare('"" x'), 'empty');
    throwsKind(() => bare('app "open'), 'unterminated-quote');
    throwsKind(() => bare('app "open\\"'), 'unterminated-quote');
    throwsKind(() => bare('app \'open'), 'unterminated-quote');
    throwsKind(() => bare('app x\\'), 'trailing-backslash');
    throwsKind(() => bare('FOO=bar app'), 'equals-in-program');
    eq(bare('env FOO=bar app'), ['env', 'FOO=bar', 'app']);
});

check('never throws anything but ExecError on odd input', () => {
    for (const s of ['\\', '"', '\'', '%', '%%', '\\\\', '"\\', 'a\0b', '%�', 'é %c ü',
        '"%', '\'%\'', '\\s\\s', 'a\\\nb', '😀 %c', null, undefined, 42]) {
        try {
            bare(s);
        } catch (e) {
            if (!(e instanceof ExecError)) throw new Error(`${JSON.stringify(s)} threw ${e}`);
        }
    }
});

// End to end: spawnOnCore with hostile file names runs no shell on them. The
// entry's own `sh -c` script prints its arguments, one per line.
check('spawnOnCore passes hostile names as plain arguments', () => {
    GLib.unsetenv('WORKSPACE_APP_SLICE'); // no systemd-run from a test
    const dir = GLib.dir_make_tmp('exec-line-XXXXXX');
    const out = GLib.build_filenamev([dir, 'out']);
    const pwned = GLib.build_filenamev([dir, 'pwned']);
    const hostile = [`$(touch ${pwned})`, `x'; touch ${pwned}; '`, `\`touch ${pwned}\``];
    const kf = new GLib.KeyFile();
    const data = [
        '[Desktop Entry]',
        'Type=Application',
        `Name=Exec test $(touch ${pwned})`,
        `Exec=/bin/sh -c 'printf "%%s\\\\n" "$@" > ${out}' sh %c %F`,
        '',
    ].join('\n');
    kf.load_from_data(data, data.length, GLib.KeyFileFlags.NONE);
    const info = Gio.DesktopAppInfo.new_from_keyfile(kf);
    if (!info) throw new Error('could not build the test entry');
    spawnOnCore(info, hostile);
    // The child writes `out` and exits; wait for every line to land.
    const want = [`Exec test $(touch ${pwned})`, ...hostile];
    const read = () => {
        if (!GLib.file_test(out, GLib.FileTest.EXISTS)) return [];
        const [, bytes] = GLib.file_get_contents(out);
        return new TextDecoder().decode(bytes).split('\n').filter((l) => l !== '');
    };
    const deadline = GLib.get_monotonic_time() + 5_000_000;
    while (read().length < want.length && GLib.get_monotonic_time() < deadline) {
        GLib.MainContext.default().iteration(false);
        GLib.usleep(20_000);
    }
    eq(read(), want, 'arguments');
    if (GLib.file_test(pwned, GLib.FileTest.EXISTS)) throw new Error('a hostile name ran a command');
    GLib.unlink(out);
    GLib.rmdir(dir);
});

// A quoted `"%f"` gets the file as its own argument; a code inside a longer
// quoted word expands to nothing, and the file is appended instead.
check('spawnOnCore: quoted file codes still deliver the file', () => {
    GLib.unsetenv('WORKSPACE_APP_SLICE');
    const dir = GLib.dir_make_tmp('exec-line-XXXXXX');
    const out = GLib.build_filenamev([dir, 'out']);
    const file = GLib.build_filenamev([dir, 'a b.txt']);
    const run = (args) => {
        const kf = new GLib.KeyFile();
        const data = [
            '[Desktop Entry]',
            'Type=Application',
            'Name=Quoted',
            `Exec=/bin/sh -c 'printf "%%s\\n" "$@" > ${out}.tmp && mv ${out}.tmp ${out}' sh ${args}`,
            '',
        ].join('\n');
        kf.load_from_data(data, data.length, GLib.KeyFileFlags.NONE);
        spawnOnCore(Gio.DesktopAppInfo.new_from_keyfile(kf), [file]);
        const deadline = GLib.get_monotonic_time() + 5_000_000;
        while (!GLib.file_test(out, GLib.FileTest.EXISTS) && GLib.get_monotonic_time() < deadline) {
            GLib.MainContext.default().iteration(false);
            GLib.usleep(20_000);
        }
        const [, bytes] = GLib.file_get_contents(out);
        GLib.unlink(out);
        return new TextDecoder().decode(bytes).split('\n').filter((l) => l !== '');
    };
    try {
        eq(run('"%f"'), [file], 'lone quoted code');
        eq(run('"--input=%f"'), ['--input=', file], 'code inside a quoted word');
    } finally {
        GLib.rmdir(dir);
    }
});

// `sh -c "%f"` with a hostile file name: the shell gets an empty script and the
// file only as $0, so nothing in the name runs.
check('spawnOnCore: sh -c "%f" does not run the file name', () => {
    GLib.unsetenv('WORKSPACE_APP_SLICE');
    const dir = GLib.dir_make_tmp('exec-line-XXXXXX');
    const pwned = GLib.build_filenamev([dir, 'pwned']);
    const ran = [];
    // `-c"%f"` is one word: the code sits inside it and expands to nothing, and
    // a bare `-c` has no script at all. Either way the appended file must not
    // land in the script slot.
    for (const exec of ['/bin/sh -c "%f"', '/bin/sh -c"%f"', '/bin/sh -c']) {
        const kf = new GLib.KeyFile();
        const data = ['[Desktop Entry]', 'Type=Application', 'Name=Shell', `Exec=${exec}`, ''].join('\n');
        kf.load_from_data(data, data.length, GLib.KeyFileFlags.NONE);
        const pid = spawnOnCore(Gio.DesktopAppInfo.new_from_keyfile(kf), [`$(touch ${pwned})`]);
        // The shell exits at once; give it time to run anything it would run.
        const deadline = GLib.get_monotonic_time() + 1_000_000;
        while (GLib.get_monotonic_time() < deadline &&
            (pid <= 0 || GLib.file_test(`/proc/${pid}`, GLib.FileTest.EXISTS))) {
            GLib.MainContext.default().iteration(false);
            GLib.usleep(20_000);
        }
        if (GLib.file_test(pwned, GLib.FileTest.EXISTS)) {
            GLib.unlink(pwned);
            ran.push(exec);
        }
    }
    GLib.rmdir(dir);
    if (ran.length) throw new Error(`a hostile file name ran as a shell script: ${ran.join(', ')}`);
});

// %f takes one file, so two files start the app twice, one file each.
check('spawnOnCore: %f with several files starts one app per file', () => {
    GLib.unsetenv('WORKSPACE_APP_SLICE');
    const dir = GLib.dir_make_tmp('exec-line-XXXXXX');
    const files = [GLib.build_filenamev([dir, 'a b.txt']), GLib.build_filenamev([dir, 'c.txt'])];
    const kf = new GLib.KeyFile();
    const data = [
        '[Desktop Entry]',
        'Type=Application',
        'Name=PerFile',
        `Exec=/bin/sh -c 'printf "%%s\\n" "$#:$1" > "$1.out"' sh %f`,
        '',
    ].join('\n');
    kf.load_from_data(data, data.length, GLib.KeyFileFlags.NONE);
    spawnOnCore(Gio.DesktopAppInfo.new_from_keyfile(kf), files);
    const outs = files.map((f) => `${f}.out`);
    const deadline = GLib.get_monotonic_time() + 5_000_000;
    while (!outs.every((o) => GLib.file_test(o, GLib.FileTest.EXISTS)) &&
        GLib.get_monotonic_time() < deadline) {
        GLib.MainContext.default().iteration(false);
        GLib.usleep(20_000);
    }
    GLib.usleep(100_000);
    try {
        files.forEach((f, i) => {
            if (!GLib.file_test(outs[i], GLib.FileTest.EXISTS)) throw new Error(`no launch for ${f}`);
            const [, bytes] = GLib.file_get_contents(outs[i]);
            eq(new TextDecoder().decode(bytes).trim(), `1:${f}`, `launch for ${f}`);
        });
    } finally {
        for (const o of outs) if (GLib.file_test(o, GLib.FileTest.EXISTS)) GLib.unlink(o);
        GLib.rmdir(dir);
    }
});

check('appSliceArgv: setsid without app.slice, systemd path unchanged', () => {
    const hasSetsid = GLib.find_program_in_path('setsid') !== null;
    GLib.unsetenv('WORKSPACE_APP_SLICE');
    eq(appSliceArgv(['a', '-x']), hasSetsid ? ['setsid', '--', 'a', '-x'] : ['a', '-x'], 'unset');
    GLib.setenv('WORKSPACE_APP_SLICE', '0', true);
    eq(appSliceArgv(['a']), hasSetsid ? ['setsid', '--', 'a'] : ['a'], 'disabled');
    if (GLib.find_program_in_path('systemd-run')) {
        GLib.setenv('WORKSPACE_APP_SLICE', '1', true);
        const argv = appSliceArgv(['a', '-x']);
        eq(argv[0], 'systemd-run', 'systemd program');
        eq(argv.includes('setsid'), false, 'no setsid under systemd');
        eq(argv.slice(-3), ['--', 'a', '-x'], 'systemd tail');
    }
    GLib.unsetenv('WORKSPACE_APP_SLICE'); // nothing below may reach systemd-run
});

// Without app.slice the app gets a session of its own, so a dev supervisor
// group kill of the bar leaves it alone, and the pid handed back is the app's.
check('spawnArgvOnCore fallback: own session, same pid', () => {
    if (!GLib.find_program_in_path('setsid')) return;
    GLib.unsetenv('WORKSPACE_APP_SLICE');
    const dir = GLib.dir_make_tmp('exec-line-XXXXXX');
    const out = GLib.build_filenamev([dir, 'out']);
    const pid = spawnArgvOnCore(
        ['/bin/sh', '-c', 'echo "$$ $(cut -d" " -f6 /proc/$$/stat)" > "$1"', 'sh', out], 'test');
    const deadline = GLib.get_monotonic_time() + 5_000_000;
    let text = '';
    while (GLib.get_monotonic_time() < deadline) {
        if (GLib.file_test(out, GLib.FileTest.EXISTS)) {
            text = new TextDecoder().decode(GLib.file_get_contents(out)[1]).trim();
            if (text.includes(' ')) break;
        }
        GLib.MainContext.default().iteration(false);
        GLib.usleep(20_000);
    }
    const [shPid, sid] = text.split(' ').map(Number);
    eq(shPid, pid, 'pid');
    eq(sid, shPid, 'session id');
    GLib.unlink(out);
    GLib.rmdir(dir);
});

// The dev supervisor's record of launched apps: spawnArgvOnCore writes
// "<pid> <starttime>" when app.slice is off, and the supervisor's shell helper
// (desktop/session/lib/dev-app-pids.sh) agrees the entry is alive and stops it.
check('fallback launches are recorded for the dev supervisor', () => {
    if (!GLib.find_program_in_path('setsid')) return;
    GLib.unsetenv('WORKSPACE_APP_SLICE');
    const dir = GLib.dir_make_tmp('exec-line-XXXXXX');
    const file = GLib.build_filenamev([dir, 'dev-apps']);
    eq(recordLaunchedApp(1, null), false, 'no file, no record');
    eq(recordLaunchedApp(1, 'relative/path'), false, 'relative file refused');
    eq(procStartTime(0), null, 'pid 0');
    eq(procStartTime(2 ** 30), null, 'missing pid');
    GLib.setenv('WORKSPACE_APP_PIDS_FILE', file, true);
    let pid = 0;
    try {
        pid = spawnArgvOnCore(['sleep', '60'], 'test');
    } finally {
        GLib.unsetenv('WORKSPACE_APP_PIDS_FILE');
    }
    if (!pid) throw new Error('spawn failed');
    const ourStart = procStartTime(pid);
    try {
        checkRecord(pid, file);
    } finally {
        // Our own sleep, by the pid we got back, only while it is still ours.
        if (ourStart !== null && procStartTime(pid) === ourStart) GLib.spawn_command_line_sync(`kill ${pid}`);
        if (GLib.file_test(file, GLib.FileTest.EXISTS)) GLib.unlink(file);
        GLib.rmdir(dir);
    }
});

function checkRecord(pid, file) {
    const text = new TextDecoder().decode(GLib.file_get_contents(file)[1]);
    const start = procStartTime(pid);
    eq(text, `${pid} ${start}\n`, 'record line');
    const mode = Gio.File.new_for_path(file)
        .query_info('unix::mode', Gio.FileQueryInfoFlags.NONE, null)
        .get_attribute_uint32('unix::mode') & 0o777;
    eq(mode.toString(8), '600', 'record file mode');
    const lib = GLib.build_filenamev([GLib.path_get_dirname(import.meta.url.replace('file://', '')),
        '..', '..', 'session', 'lib', 'dev-app-pids.sh']);
    const sh = (script) => {
        const [, , , status] = GLib.spawn_sync(null,
            ['bash', '-c', `. "$1" && ${script}`, 'bash', lib, String(pid), start, file],
            null, GLib.SpawnFlags.SEARCH_PATH, null);
        return GLib.spawn_check_wait_status(status) ? 0 : 1;
    };
    const shOk = (script) => {
        try {
            return sh(script) === 0;
        } catch (e) {
            return false;
        }
    };
    eq(shOk('dev_app_alive "$2" "$3"'), true, 'shell agrees the entry is alive');
    eq(shOk('dev_app_alive "$2" "$(( $3 + 1 ))"'), false, 'shell rejects a wrong start time');
    shOk('dev_app_pids_term "$4" && dev_app_pids_kill && dev_app_pids_clear "$4"');
    const deadline = GLib.get_monotonic_time() + 3_000_000;
    while (procStartTime(pid) === start && GLib.get_monotonic_time() < deadline) {
        GLib.MainContext.default().iteration(false);
        GLib.usleep(20_000);
    }
    eq(procStartTime(pid) === start, false, 'stopped by the supervisor helper');
}

check('sanitizeChildEnv strips only the defaults the shell marked', () => {
    const tunables = 'glibc.malloc.mmap_threshold=1048576:glibc.malloc.arena_max=2';
    eq(
        sanitizeChildEnv([
            'WAYLAND_DISPLAY=wayland-0',
            'LD_PRELOAD=/usr/lib/libgtk4-layer-shell.so.0:/usr/lib/libother.so',
            'GSK_RENDERER=cairo',
            'WORKSPACE_DEFAULT_GSK_RENDERER=cairo',
            `GLIBC_TUNABLES=${tunables}`,
            'WORKSPACE_DEFAULT_GLIBC_TUNABLES=1',
        ]),
        [
            'WAYLAND_DISPLAY=wayland-0',
            'LD_PRELOAD=/usr/lib/libother.so',
        ],
        'strip layer-shell, the marked renderer and tunables, and the markers'
    );
    eq(
        sanitizeChildEnv([
            'LD_PRELOAD=libgtk4-layer-shell.so.0',
            'GSK_RENDERER=cairo',
            `GLIBC_TUNABLES=${tunables}`,
        ]),
        [
            'GSK_RENDERER=cairo',
            `GLIBC_TUNABLES=${tunables}`,
        ],
        'a user setting equal to the shell default stays without a marker'
    );
    eq(
        sanitizeChildEnv([
            'GSK_RENDERER=gl',
            'WORKSPACE_DEFAULT_GSK_RENDERER=cairo',
            'GLIBC_TUNABLES=glibc.malloc.tcache_count=0',
        ]),
        ['GSK_RENDERER=gl', 'GLIBC_TUNABLES=glibc.malloc.tcache_count=0'],
        'a renderer that differs from the marked default stays'
    );
    eq(
        sanitizeChildEnv(['GSK_RENDERER=gl', 'WORKSPACE_DEFAULT_GSK_RENDERER=gl']),
        [],
        'the marked GL default is stripped too'
    );
});

const SHELL_ENV = {
    LD_PRELOAD: 'libgtk4-layer-shell.so.0',
    GSK_RENDERER: 'gl',
    WORKSPACE_DEFAULT_GSK_RENDERER: 'gl',
    GLIBC_TUNABLES: 'glibc.malloc.arena_max=2',
    WORKSPACE_DEFAULT_GLIBC_TUNABLES: '1',
};
function asWorkspace(run) {
    const before = Object.keys(SHELL_ENV).map((name) => [name, GLib.getenv(name)]);
    try {
        for (const [name, value] of Object.entries(SHELL_ENV)) GLib.setenv(name, value, true);
        run();
    } finally {
        for (const [name, value] of before) {
            if (value === null) GLib.unsetenv(name);
            else GLib.setenv(name, value, true);
        }
    }
}
const ofWorkspace = (env) => env.filter((e) => Object.hasOwn(SHELL_ENV, e.slice(0, e.indexOf('='))));

check('an app that GIO starts gets none of the settings of the shell', () => {
    const open = Gio.AppInfo.launch_default_for_uri;
    let env = null;
    Gio.AppInfo.launch_default_for_uri = (_uri, ctx) => {
        env = ctx?.get_environment() ?? null;
        return true;
    };
    try {
        asWorkspace(() => openUriOnCore('workspace-no-handler://x'));
    } finally {
        Gio.AppInfo.launch_default_for_uri = open;
    }
    if (env === null) throw new Error('no launch context');
    eq(ofWorkspace(env), []);
});

check('a script of the user gets none of the settings of the shell', () => {
    let out = null;
    asWorkspace(() => {
        const proc = pipedProcess(['/usr/bin/env'], Gio.SubprocessFlags.STDOUT_PIPE);
        [, out] = proc.communicate_utf8(null, null);
    });
    const env = out.trim().split('\n');
    if (!env.some((e) => e.startsWith('PATH='))) throw new Error('no environment');
    eq(ofWorkspace(env), []);
});

if (failures) {
    printerr(`${failures} exec-line check(s) failed`);
    system.exit(1);
}
print('all exec-line checks passed');
