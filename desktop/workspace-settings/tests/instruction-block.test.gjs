// gjs -m desktop/workspace-settings/tests/instruction-block.test.gjs
// Adds and removes the AI workspaces note in a scratch home.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { exists, fixtureFolder, link, read, runIsolated, write } from './ai-fixture.js';
import { toolInfo } from '../../workspace-assistant/registry.js';
import { BEGIN, END, inspect, instructionBlock, instructionsPath, withBlock, withoutBlock, writeBlock } from '../lib/instruction-block.js';

let count = 0;
const check = (value, name) => {
    if (!value) throw new Error(name);
    count++;
};
const NOTE = '## Note\n\nUse it.\n';
const mode = (path) => Gio.File.new_for_path(path).query_info('unix::mode', 0, null).get_attribute_uint32('unix::mode') & 0o777;

function run() {
    const home = GLib.get_home_dir();
    for (const doc of ['', 'rules\n', 'rules', 'rules\n\n\n', '\n', '\r\nrules\r\n', 'a\r\nrules', 'a\r\nb\n', 'a\nb\r\n', 'a\r', '﻿rules\n']) {
        const added = withBlock(doc, NOTE);
        check(added.includes(BEGIN) && withBlock(added, NOTE) === added, 'adding twice adds once');
        const back = withoutBlock(added);
        check(back === doc, `removing gives the old text back: ${JSON.stringify([doc, back])}`);
        check(withBlock(added, 'new') === withBlock(doc, 'new'), 'a newer note replaces the old one');
    }
    check(!/[^\r]\n/.test(withBlock('a\r\n', NOTE)), 'the line endings of the file');
    check(withBlock('x', `a ${END} b`) === null, 'a text that holds a marker');
    // Two blocks in one file come out in any order.
    const other = instructionBlock('<!-- other: begin -->', '<!-- other: end -->');
    for (const doc of ['a\n', 'a', '', 'a\r\n']) {
        const both = other.withBlock(withBlock(doc, NOTE), 'other');
        check(other.withoutBlock(withoutBlock(both)) === doc && withoutBlock(other.withoutBlock(both)) === doc, `two blocks: ${JSON.stringify(doc)}`);
    }
    check(withoutBlock(`a\n${BEGIN}\nx\n${END}\nb\n`) === 'a\nb\n', 'text around it stays');
    for (const doc of [`${BEGIN}\nx`, `x\n${END}`, `${END}\n${BEGIN}`, `${BEGIN}${END}${BEGIN}${END}`]) {
        check(withBlock(doc, NOTE) === null && withoutBlock(doc) === null, 'damaged markers are left alone');
    }

    const file = `${home}/.tool/AGENTS.md`;
    const look = () => inspect(file, NOTE);
    check(look().state === 'missing', 'missing');
    let done = writeBlock(file, NOTE, look());
    check(done.ok && done.backup === null && look().state === 'current', 'a new file');
    const folder = Gio.File.new_for_path(GLib.path_get_dirname(file));
    folder.set_attribute_uint32('unix::mode', 0o555, 0, null);
    try {
        if (GLib.get_user_name() !== 'root') {
            done = writeBlock(file, null, look());
            check(!done.ok && done.why === 'failed' && exists(file), 'a failed removal is not a save');
        }
    } finally {
        folder.set_attribute_uint32('unix::mode', 0o755, 0, null);
    }
    done = writeBlock(file, null, look());
    check(done.ok && !exists(file) && read(done.backup).includes(BEGIN), 'removing the only text removes the file, with a backup');

    write(file, 'my rules\n', 0o600);
    check(look().state === 'absent', 'absent');
    done = writeBlock(file, NOTE, look());
    check(done.ok && read(done.backup) === 'my rules\n' && mode(done.backup) === 0o600, 'backup only the user can read');
    check(mode(file) === 0o600 && read(file).startsWith('my rules\n\n<!--'), 'same permissions, added at the end');
    check(inspect(file, 'newer').state === 'old', 'an older note');
    check(writeBlock(file, 'newer', inspect(file, 'newer')).ok && read(file).includes('newer') && !read(file).includes('Use it.'), 'brought up to date');
    check(writeBlock(file, null, look()).ok && read(file) === 'my rules\n', 'removed again');

    write(file, '');
    check(writeBlock(file, NOTE, look()).ok && read(file).includes('Use it.'), 'an empty file');
    check(writeBlock(file, null, look()).ok && read(file) === '', 'is empty again, not gone');
    GLib.unlink(file);
    write(file, 'my rules');
    GLib.chmod(file, 0o664);
    check(writeBlock(file, NOTE, look()).ok && mode(file) === 0o664, 'the mode does not depend on the umask');
    check(writeBlock(file, null, look()).ok && read(file) === 'my rules' && mode(file) === 0o664, 'same bytes, same mode');
    GLib.unlink(file);
    write(file, 'my rules\n', 0o600);
    // Access lists and attributes of other programs stay.
    const sh = (...argv) => { const p = Gio.Subprocess.new(argv, Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE); return [p.communicate_utf8(null, null)[1], p.get_successful()]; };
    const tool = (name) => GLib.find_program_in_path(name);
    if (tool('setfacl') && tool('setfattr') && sh('setfacl', '-m', 'u:65534:r', file)[1] && sh('setfattr', '-n', 'user.note', '-v', 'é 1\\2', file)[1]) {
        const rights = () => sh('getfacl', '-cpn', file)[0] + sh('getfattr', '-d', '-e', 'hex', '--absolute-names', file)[0];
        const old = rights();
        check(old.includes('65534') && old.includes('user.note'), 'the file has both');
        check(writeBlock(file, NOTE, look()).ok && rights() === old, `the same rights: ${rights()}`);
        check(writeBlock(file, null, look()).ok && rights() === old && read(file) === 'my rules\n', 'also after removing');
        const dir = GLib.path_get_dirname(file);
        sh('setfacl', '-b', file);
        sh('setfacl', '-d', '-m', 'u:65534:rw', dir);
        check(!writeBlock(file, NOTE, look()).ok && read(file) === 'my rules\n' && !sh('getfacl', '-cpn', file)[0].includes('65534'), 'nobody else gets access');
        sh('setfacl', '-k', dir);
        sh('setfattr', '-x', 'user.note', file);
    } else print('skipped: no access lists here');
    const folder2 = Gio.File.new_for_path(GLib.path_get_dirname(file)).enumerate_children('standard::name', 0, null);
    check(folder2.next_file(null).get_name() === 'AGENTS.md' && !folder2.next_file(null), 'nothing else is left in the folder');

    // Someone else edits the file: after the page read it, and right before the write.
    let seen = look();
    write(file, 'their edit\n');
    check(writeBlock(file, NOTE, seen).why === 'changed' && read(file) === 'their edit\n', 'an edit since the page looked');
    seen = look();
    done = writeBlock(file, NOTE, seen, { beforeWrite: () => write(file, 'late edit!!\n') });
    check(done.why === 'changed' && read(file) === 'late edit!!\n', 'an edit at the last moment');
    seen = look();
    done = writeBlock(file, NOTE, seen, { beforeWrite: () => link(file, `${home}/elsewhere`) });
    check(!done.ok && !exists(`${home}/elsewhere`), 'a link put there at the last moment');
    GLib.unlink(file);
    check(writeBlock(file, NOTE, look(), { beforeWrite: () => write(file, 'new file\n') }).why === 'changed' && read(file) === 'new file\n', 'a file created at the last moment');

    // Links: the file itself, a folder above it, and a second name.
    write(`${home}/fleet/rules.md`, 'fleet\n');
    link(file, '../fleet/rules.md');
    let state = look();
    check(state.state === 'linked' && state.target === `${home}/fleet/rules.md` && !state.inside, 'a linked file names its target');
    check(writeBlock(file, NOTE, state).why === 'linked' && read(file) === 'fleet\n', 'and is never written');
    write(`${home}/fleet/rules.md`, `fleet\n${NOTE}`);
    check(look().inside, 'the text is already there');
    link(file, `${home}/gone`);
    check(look().state === 'linked' && look().target === null && !look().hardLink, 'a broken link');
    link(`${home}/.linked`, `${home}/fleet`);
    check(inspect(`${home}/.linked/rules.md`, NOTE).state === 'linked' && inspect(`${home}/.linked/new.md`, NOTE).state === 'linked', 'a linked folder');
    GLib.unlink(file);
    Gio.Subprocess.new(['ln', `${home}/fleet/rules.md`, file], Gio.SubprocessFlags.NONE).wait(null);
    check(look().state === 'linked' && look().hardLink && !writeBlock(file, NOTE, look()).ok, 'a file with two names');
    GLib.unlink(file);

    // A home folder that is itself a link is fine.
    link(`${home}/alias`, `${home}/real`);
    write(`${home}/real/.tool/AGENTS.md`, 'x\n');
    check(inspect(`${home}/alias/.tool/AGENTS.md`, NOTE, `${home}/alias`).state === 'absent', 'a linked home folder');

    write(file, 'x\n', 0o444);
    check(look().state === (GLib.get_user_name() === 'root' ? 'absent' : 'readonly'), 'write-protected');
    GLib.unlink(file);
    write(file, 'x\n', 0o000);
    check(GLib.get_user_name() === 'root' || (look().state === 'unreadable' && !writeBlock(file, NOTE, look()).ok), 'unreadable');
    GLib.unlink(file);
    GLib.file_set_contents(file, new Uint8Array([0xff, 0xfe, 0x00]));
    check(look().state === 'unusable', 'not text');
    write(file, 'text\0text');
    check(look().state === 'unusable', 'binary');
    const large = 'é'.repeat(512 * 1024 - 10);
    write(file, large);
    check(!writeBlock(file, NOTE, look()).ok && read(file) === large, 'the note would exceed the byte limit');
    write(file, 'x'.repeat(1024 * 1024 + 1));
    check(look().state === 'unusable', 'too big');
    GLib.unlink(file);
    GLib.mkdir_with_parents(file, 0o755);
    check(look().state === 'unusable', 'a folder');

    check(GLib.get_user_name() === 'root' || inspect('/etc/passwd', NOTE).state === 'foreign', 'a file of another user');

    // Which file a tool reads.
    const path = (id) => instructionsPath(toolInfo(id))?.slice(home.length + 1);
    check(path('codex') === '.codex/AGENTS.md' && path('muse') === undefined, 'the usual file');
    write(`${home}/.codex/AGENTS.override.md`, '');
    check(path('codex') === '.codex/AGENTS.md', 'an empty file replaces nothing');
    write(`${home}/.codex/AGENTS.override.md`, 'x');
    check(instructionsPath(toolInfo('codex'), home, () => '/else/where/') === '/else/where/AGENTS.md', 'a moved folder');
    check(path('codex') === '.codex/AGENTS.override.md', 'a file that replaces it');
    check(path('opencode') === '.config/opencode/AGENTS.md', 'nothing else to hide');
    write(`${home}/.claude/CLAUDE.md`, 'x');
    check(path('opencode') === '.claude/CLAUDE.md', 'a new file would hide this one');
    write(`${home}/.config/opencode/AGENTS.md`, 'x');
    check(path('opencode') === '.config/opencode/AGENTS.md', 'its own file exists');
    print(`Instruction block passed ${count} checks.`);
}

if (fixtureFolder()) run();
else if (!runIsolated(GLib.filename_from_uri(import.meta.url)[0])) System.exit(1);
