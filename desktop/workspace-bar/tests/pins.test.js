// pins.js: reading a pins.json another process may have written (bad JSON,
// relative paths, control characters, a FIFO, a huge file), the atomic write
// and add/remove round trip, which pin a path becomes, what a click on a file
// pin does, and whether a dock is configured.
//   dbus-run-session -- gjs -m desktop/workspace-bar/tests/pins.test.js

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';

import {
    MAX_PINS, addPins, dockConfigured, fileAction, isPinned, needsHead, parsePins, pinForPath, pinsPath,
    readHead, readPins, removePin, shebangShell, writePins,
} from '../pins.js';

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

const root = GLib.dir_make_tmp('pins-test-XXXXXX');
const file = `${root}/state/pins.json`;

check('bad JSON or a non-list is no pins', () => {
    eq(parsePins('{'), []);
    eq(parsePins('{"kind":"app"}'), []);
    eq(parsePins('null'), []);
});

check('only valid pins survive a hostile file', () => {
    const got = parsePins(JSON.stringify([
        { kind: 'app', app: 'firefox' },
        { kind: 'app', app: 'bad\nid' },
        { kind: 'app', app: '' },
        { kind: 'app', app: '../../bin/sh' },
        { kind: 'app', app: 'tool', exec: 'relative/tool' },
        { kind: 'app', app: 'img', exec: '/home/u/x.AppImage', future: 1 },
        { kind: 'file', path: 'relative.txt' },
        { kind: 'file', path: 'ls' },
        { kind: 'file', path: '/' },
        { kind: 'file', path: '/home/u/$(rm -rf ~)\n; echo.sh' },
        { kind: 'file', path: '/home/u/a' },
        { kind: 'file', path: '/home/u/a' },
        { kind: 'shell', cmd: 'rm -rf ~' },
        'string',
        [1],
    ]));
    eq(got, [
        { kind: 'app', app: 'firefox' },
        { kind: 'app', app: 'tool' },
        { kind: 'app', app: 'img', exec: '/home/u/x.AppImage', future: 1 },
        { kind: 'file', path: '/' },
        // A strange name is still a name: it only ever becomes one argv element.
        { kind: 'file', path: '/home/u/$(rm -rf ~)\n; echo.sh' },
        { kind: 'file', path: '/home/u/a' },
    ]);
});

check('the list is capped', () => {
    const many = Array.from({ length: MAX_PINS + 20 }, (_, i) => ({ kind: 'file', path: `/f${i}` }));
    eq(parsePins(JSON.stringify(many)).length, MAX_PINS);
});

check('a FIFO or an oversized file is not read', () => {
    GLib.mkdir_with_parents(`${root}/state`, 0o755);
    const fifo = `${root}/state/fifo.json`;
    const [, , , status] = GLib.spawn_sync(null, ['mkfifo', fifo], null, GLib.SpawnFlags.SEARCH_PATH, null);
    eq(status, 0, 'mkfifo');
    // Reading a FIFO would block here forever; readPins must not open it.
    eq(readPins(fifo), []);
    const big = `${root}/state/big.json`;
    GLib.file_set_contents(big, `[${' '.repeat(1100 * 1024)}]`);
    eq(readPins(big), []);
    eq(readPins(`${root}/state/missing.json`), []);
});

check('write, add, remove round trip', () => {
    eq(writePins(file, [{ kind: 'app', app: 'firefox' }]), true);
    eq(addPins(file, [
        { kind: 'file', path: '/home/u/Doc.pdf' },
        { kind: 'app', app: 'firefox' },
        { kind: 'file', path: 'relative' },
    ]), 1);
    eq(readPins(file), [{ kind: 'app', app: 'firefox' }, { kind: 'file', path: '/home/u/Doc.pdf' }]);
    eq(isPinned(file, { kind: 'file', path: '/home/u/Doc.pdf' }), true);
    eq(removePin(file, { kind: 'file', path: '/home/u/Doc.pdf' }), true);
    eq(removePin(file, { kind: 'file', path: '/home/u/Doc.pdf' }), false);
    eq(readPins(file), [{ kind: 'app', app: 'firefox' }]);
    // No temp files left behind.
    const left = [];
    const en = Gio.File.new_for_path(`${root}/state`).enumerate_children('standard::name', 0, null);
    for (let fi; (fi = en.next_file(null));) left.push(fi.get_name());
    en.close(null);
    if (left.some((n) => n.startsWith('pins.json.'))) throw new Error(`temp files left: ${left}`);
});

check('a file that is no pin list is kept when a pin is added', () => {
    const odd = `${root}/state/odd.json`;
    const pin = { kind: 'app', app: 'firefox' };
    GLib.file_set_contents(odd, '[{"kind":"app","app":"krita"},');
    eq(addPins(odd, [pin]), 1);
    eq(readPins(odd), [pin]);
    eq(new TextDecoder().decode(GLib.file_get_contents(`${odd}.old`)[1]), '[{"kind":"app","app":"krita"},');
    // A second one does not replace the first, and neither do pins of a newer version.
    GLib.file_set_contents(odd, '[{"kind":"later"}]');
    eq(addPins(odd, [pin]), 1);
    eq(new TextDecoder().decode(GLib.file_get_contents(`${odd}.old`)[1]), '[{"kind":"app","app":"krita"},');
    eq(new TextDecoder().decode(GLib.file_get_contents(`${odd}.old-2`)[1]), '[{"kind":"later"}]');
    GLib.file_set_contents(odd, '{"length":0}');
    eq(addPins(odd, [pin]), 1);
    eq(GLib.file_test(`${odd}.old-3`, GLib.FileTest.EXISTS), true);
    // An empty file and an empty list hold nothing to keep.
    for (const [name, text] of [['empty', ''], ['none', '[]']]) {
        const path = `${root}/state/${name}.json`;
        GLib.file_set_contents(path, text);
        eq(addPins(path, [pin]), 1);
        eq(GLib.file_test(`${path}.old`, GLib.FileTest.EXISTS), false);
    }
});

check('what is written can be read back', () => {
    const long = `${root}/state/long.json`;
    const pins = Array.from({ length: MAX_PINS }, (_, i) => ({ kind: 'file', path: `/${'d'.repeat(4000)}/${i}` }));
    eq(writePins(long, pins), true, 'the longest allowed list fits');
    eq(readPins(long).length, MAX_PINS);
    // An oversized list (unknown fields count too) is refused, and the file kept.
    const huge = pins.map((p) => ({ ...p, note: 'x'.repeat(2000) }));
    eq(writePins(long, huge), false);
    eq(readPins(long).length, MAX_PINS);
});

check('the pins file lives in the dock state dir', () => {
    eq(pinsPath('/s'), '/s/workspace/bar/pinned-dock@workspace/pins.json');
});

check('which pin a path becomes', () => {
    eq(pinForPath('relative'), null);
    eq(pinForPath(''), null);
    eq(pinForPath('/home/u/Downloads'), { kind: 'file', path: '/home/u/Downloads' });
    eq(pinForPath('/home/u/Krita.AppImage'), { kind: 'file', path: '/home/u/Krita.AppImage' });
    // A .desktop file that is not an installed app's own entry stays a file.
    eq(pinForPath(`${root}/not-installed-xyz.desktop`), { kind: 'file', path: `${root}/not-installed-xyz.desktop` });
    // The length limit counts UTF-8 bytes: 2100 two-byte letters are 4200 bytes.
    eq(pinForPath(`/${'é'.repeat(2100)}`), null);
    eq(pinForPath(`/${'é'.repeat(2000)}`), { kind: 'file', path: `/${'é'.repeat(2000)}` });
});

const REG = Gio.FileType.REGULAR;
// A real program for this machine, and its header.
const [, TRUE_BIN] = GLib.file_get_contents('/usr/bin/true');
const ELF = Array.from(TRUE_BIN.slice(0, 1024));
const SIZE = TRUE_BIN.length;
// The header with one 16-bit field changed, in the file's byte order.
const withU16 = (at, v) => {
    const h = [...ELF];
    if (h[5] === 1) [h[at], h[at + 1]] = [v & 0xff, v >> 8];
    else [h[at], h[at + 1]] = [v >> 8, v & 0xff];
    return h;
};
const machine = ELF[5] === 1 ? ELF[18] | (ELF[19] << 8) : (ELF[18] << 8) | ELF[19];
const bytes = (t) => Array.from(new TextEncoder().encode(t));

check('what a click on a file pin does', () => {
    eq(fileAction({ size: SIZE, fileType: Gio.FileType.DIRECTORY, canExecute: true }), 'open');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-executable', canExecute: true, head: ELF }), 'run');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-pie-executable', canExecute: true, head: ELF }), 'run');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/octet-stream', canExecute: true, head: ELF }), 'run');
    // A program named like a picture shows a picture's icon, so it opens.
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'image/jpeg', canExecute: true, head: ELF }), 'open');
    // Only the magic, then a shell line: the kernel says ENOEXEC and sh runs it.
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-executable', canExecute: true, head: bytes('\x7fELF\ntouch m\n\n\n\n\n\n\n\n\n\n') }), 'open');
    // An object file (ET_REL), a core dump (ET_CORE), another machine's program.
    for (const [h, what] of [[withU16(16, 1), 'ET_REL'], [withU16(16, 4), 'ET_CORE'], [withU16(18, machine + 1), 'machine']]) {
        eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-executable', canExecute: true, head: h }), 'open', what);
        eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/vnd.appimage', canExecute: true, head: h }),
            what === 'machine' ? 'other-machine' : 'not-a-program', what);
    }
    // A program for this machine with a type outside ELF_TYPES is not one to run.
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'text/plain', name: 'Host.AppImage', canExecute: true, head: ELF }), 'not-a-program');
    // A well-formed program for another architecture, by name alone, says so.
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/octet-stream', name: 'Arm.AppImage', canExecute: true, head: withU16(18, machine + 1) }), 'other-machine');
    // The content type alone never runs anything: GIO calls JSON an executable.
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-executable', canExecute: true, head: bytes('x') }), 'open');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-executable', canExecute: true }), 'open');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/json', canExecute: true, head: bytes('{"$(touch m)":1}') }), 'open');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'text/javascript', canExecute: true, head: bytes('#!/usr/bin/env node\n') }), 'open');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'text/x-python', canExecute: true, head: bytes('#!/usr/bin/python3\n') }), 'open');
    // Shell scripts run when their #! line names a shell.
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-shellscript', canExecute: true, head: bytes('#!/bin/sh\ntrue\n') }), 'run');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-shellscript', canExecute: true, head: bytes('#!/usr/bin/env bash\n') }), 'run');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'text/x-shellscript', canExecute: true, head: bytes('#!/bin/bash\n') }), 'run');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-shellscript', canExecute: true, head: bytes('echo no shebang\n') }), 'open');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-shellscript', canExecute: false, head: bytes('#!/bin/sh\n') }), 'open');
    // A #! line is no reason on its own: a JSON file that starts with one opens.
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/json', canExecute: true, head: bytes('#!/bin/sh\n') }), 'open');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/vnd.appimage', canExecute: true, head: ELF }), 'run');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/vnd.appimage', canExecute: true, head: bytes('touch m\n') }), 'not-a-program');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/vnd.appimage', canExecute: true }), 'not-a-program');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/vnd.appimage', canExecute: false }), 'not-executable');
    eq(fileAction({ size: SIZE, fileType: REG, canExecute: false, name: 'X.AppImage' }), 'not-executable');
    // Documents on a FAT or NTFS drive all carry the exec bit; they still open.
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/pdf', canExecute: true, head: bytes('%PDF-1.7') }), 'open');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'text/plain', canExecute: true, head: bytes('hi') }), 'open');
    // A valid-looking header with no program headers (e_phnum 0), then a shell
    // line: the kernel answers ENOEXEC. DeepSeek's case.
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-executable', canExecute: true, head: withU16(56, 0) }), 'open', 'e_phnum 0');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/vnd.appimage', canExecute: true, head: withU16(56, 0) }), 'not-a-program', 'e_phnum 0');
    eq(fileAction({ size: SIZE, fileType: REG, contentType: 'application/x-executable', canExecute: true, head: withU16(54, 32) }), 'open', 'e_phentsize');
    eq(fileAction({ size: 100, fileType: REG, contentType: 'application/x-executable', canExecute: true, head: ELF }), 'open', 'table past the end');
    eq(fileAction({ size: SIZE, fileType: Gio.FileType.SPECIAL, canExecute: true, name: 'Pipe.AppImage', head: ELF }), 'unsupported');
    eq(fileAction({}), 'unsupported');
});

check('shebang lines', () => {
    eq(shebangShell(bytes('#!/bin/bash -e\n')), 'bash');
    eq(shebangShell(bytes('#! /usr/bin/env sh\n')), 'sh');
    eq(shebangShell(bytes('#!/usr/bin/env -S bash -x\n')), null);
    // The kernel hands "bash -x" to env as one word: no such program.
    eq(shebangShell(bytes('#!/usr/bin/env bash -x\n')), null);
    eq(shebangShell(bytes('#!/usr/bin/env\tbash\t\n')), 'bash');
    eq(shebangShell(bytes('#!/tmp/bash\n')), null);
    eq(shebangShell(bytes('#!bash\n')), null);
    eq(shebangShell(bytes('#!/usr/bin/python3\n')), null);
    eq(shebangShell(bytes('#/bin/sh\n')), null);
    eq(shebangShell(null), null);
    // Windows line ends: the kernel would look for "/bin/sh\r".
    eq(shebangShell(bytes('#!/bin/sh\r\necho\r\n')), null);
    eq(shebangShell(bytes('#!/bin/sh\v\n')), null, 'vertical tab');
    eq(shebangShell(bytes('#!/bin/\fsh\n')), null, 'form feed');
    eq(shebangShell(bytes('#!/bin/sh')), null, 'no newline');
    // The kernel reads 256 bytes. 111 spaces put "shuf" past byte 128: a
    // 128-byte read saw "/usr/bin/env sh" where the kernel runs shuf.
    const shuf = bytes(`#!${' '.repeat(111)}/usr/bin/env shuf\n`);
    eq(shebangShell(shuf), null, '111 spaces then shuf');
    eq(shebangShell(shuf.slice(0, 128)), null, 'cut at 128 bytes, no newline');
    eq(shebangShell(bytes(`#!${' '.repeat(100)}/bin/sh\n`)), 'sh', 'spaces then sh');
    // No newline within the 256 bytes the dock reads.
    eq(shebangShell(bytes(`#!/bin/sh ${'x'.repeat(260)}\n`).slice(0, 256)), null, 'no newline in 256');
    // An interpreter path over 255 bytes: the kernel says ENOEXEC.
    eq(shebangShell(bytes(`#!/${'a/'.repeat(130)}bin/sh\n`).slice(0, 256)), null, 'long path');
});

// The dock's click, as launchFile does it: query the file, read its head only
// when it could run, then decide.
function clickAction(path) {
    const info = Gio.File.new_for_path(path).query_info(
        'standard::type,standard::content-type,standard::size,access::can-execute', Gio.FileQueryInfoFlags.NONE, null);
    const facts = {
        fileType: info.get_file_type(),
        contentType: info.get_content_type(),
        canExecute: info.get_attribute_boolean('access::can-execute'),
        name: GLib.path_get_basename(path),
        size: info.get_size(),
    };
    let head = null;
    if (needsHead(facts)) {
        const loop = new GLib.MainLoop(null, false);
        readHead(Gio.File.new_for_path(path), null, (h) => {
            head = h;
            loop.quit();
        });
        loop.run();
    }
    return fileAction({ ...facts, head });
}

check('real files: executable documents open, only ELF and shell scripts run', () => {
    const dir = `${root}/click`;
    GLib.mkdir_with_parents(dir, 0o755);
    const put = (name, data, mode) => {
        const p = `${dir}/${name}`;
        GLib.file_set_contents(p, data);
        GLib.chmod(p, mode);
        return p;
    };
    eq(clickAction(put('data.json', '{"a": "$(touch marker)"}\n', 0o755)), 'open', '0755 JSON');
    eq(clickAction(put('tool.js', 'console.log(1)\n', 0o755)), 'open', '0755 JavaScript');
    eq(clickAction(put('Fake.AppImage', 'touch marker\n', 0o755)), 'not-a-program', '0755 text AppImage');
    eq(clickAction(put('Real.AppImage', TRUE_BIN, 0o755)), 'run', '0755 ELF AppImage');
    eq(clickAction(put('realelf', TRUE_BIN, 0o755)), 'run', 'a copy of /usr/bin/true');
    eq(clickAction(put('realelf.jpg', TRUE_BIN, 0o755)), 'open', 'a program named .jpg');
    eq(clickAction(put('Magic.AppImage', '\x7fELF\ntouch marker\n\n\n\n\n\n\n\n\n', 0o755)), 'not-a-program', 'only the magic');
    const noPhdr = new Uint8Array([...withU16(56, 0).slice(0, 64), ...bytes('\ntouch marker\n'.repeat(40))]);
    eq(clickAction(put('NoPhdr.AppImage', noPhdr, 0o755)), 'not-a-program', 'e_phnum 0 and a payload');
    eq(clickAction(put('crlf.sh', '#!/bin/sh\r\ntrue\r\n', 0o755)), 'open', 'a CRLF shell script');
    eq(clickAction(put('shuf.sh', `#!${' '.repeat(111)}/usr/bin/env shuf\ntrue\n`, 0o755)), 'open', 'shuf after 111 spaces');
    eq(clickAction(put('spaced.sh', `#!${' '.repeat(200)}/bin/sh\ntrue\n`, 0o755)), 'run', 'a #! line of 210 bytes');
    eq(clickAction(put('Plain.AppImage', new Uint8Array(ELF), 0o644)), 'not-executable', '0644 AppImage');
    eq(clickAction(put('run.sh', '#!/bin/sh\ntrue\n', 0o755)), 'run', '0755 shell script');
    eq(clickAction(put('notes.txt', 'hello\n', 0o755)), 'open', '0755 text');
    eq(clickAction(dir), 'open', 'a folder');
    const fifo = `${dir}/Pipe.AppImage`;
    const [, , , st] = GLib.spawn_sync(null, ['mkfifo', '-m', '0755', fifo], null, GLib.SpawnFlags.SEARCH_PATH, null);
    eq(st, 0, 'mkfifo');
    eq(clickAction(fifo), 'unsupported', 'a FIFO named like an AppImage');
    eq(GLib.file_test(`${dir}/marker`, GLib.FileTest.EXISTS), false, 'nothing ran');
});

check('dock configured', () => {
    const cfg = `${root}/config.json`;
    eq(dockConfigured(null), true, 'no config at all');
    GLib.file_set_contents(cfg, JSON.stringify({ bars: [{ items: [{ uuid: 'clock@workspace' }] }] }));
    eq(dockConfigured(cfg), false);
    GLib.file_set_contents(cfg, JSON.stringify({ bars: [{ enabled: false, items: [{ uuid: 'pinned-dock@workspace' }] }] }));
    eq(dockConfigured(cfg), false, 'a disabled bar');
    GLib.file_set_contents(cfg, JSON.stringify({ bars: [{ items: [{ uuid: 'pinned-dock@workspace' }] }] }));
    eq(dockConfigured(cfg), true);
    GLib.file_set_contents(cfg, JSON.stringify({ bars: [{ items: [{ uuid: 'pinned-dock@workspace', enabled: false }] }] }));
    eq(dockConfigured(cfg), false, 'a disabled dock item');
    GLib.file_set_contents(cfg, '{');
    eq(dockConfigured(cfg), true, 'a broken config');
    // The default resolves through WORKSPACE_CONFIG first, like the bar.
    GLib.setenv('WORKSPACE_CONFIG', cfg, true);
    GLib.file_set_contents(cfg, JSON.stringify({ bars: [] }));
    eq(dockConfigured(), false, 'WORKSPACE_CONFIG is the config in use');
});

GLib.spawn_sync(null, ['rm', '-rf', root], null, GLib.SpawnFlags.SEARCH_PATH, null);

if (failures) {
    printerr(`${failures} check(s) failed`);
    system.exit(1);
}
print('pins: all checks passed');
