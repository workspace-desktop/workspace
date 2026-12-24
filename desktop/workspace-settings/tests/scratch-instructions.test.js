// gjs -m desktop/workspace-settings/tests/scratch-instructions.test.js [--write]
// --write saves the current texts. Read the diff before you commit it.
import GLib from 'gi://GLib';
import { allInstructions, duration, quote, spaceInstructions } from '../lib/scratch-instructions.js';

const check = (v, name) => { if (!v) throw new Error(name); };
const here = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const space = (settings, areas = null) => ({ areas, settings: {
    id: 'a', name: 'Builds', kind: 'builds', level: 'marked', tmp: false, enabled: false,
    folder: '/home/alex/Scratch/builds', interval: 15, untouched: 60, marker: 'delete-me--', ...settings,
} });
const temporary = { name: 'Agent temporary files', kind: 'temporary', tmp: true,
    folder: '/home/alex/Scratch/agent-tmp', interval: 360, untouched: 10080 };
const areas = [
    { name: 'work', enabled: true, shared: false },
    { name: 'tmp', enabled: true, shared: true },
    { name: 'old', enabled: false, shared: false },
];
const drive = { folder: '/mnt/big drive', name: 'Big drive', kind: 'custom', drive: {}, skip: { 'work/builds': '1', old: '2' }, enabled: true, interval: 60 };

// One file for each kind of text. 'all' also holds a space that replaces /tmp.
const texts = {
    'builds': spaceInstructions(space()),
    'drive': spaceInstructions(space(drive, areas)),
    'never': spaceInstructions(space({ level: 'never', kind: 'custom', name: 'Tests' })),
    'untouched': spaceInstructions({ ...space({ level: 'untouched', kind: 'custom', name: 'Tests' }), reads: true }),
    'all': allInstructions([space(), space(temporary), space({ ...temporary, tmp: false, level: 'untouched', name: 'Tests', folder: '/home/alex/Scratch/tests', enabled: true })]),
};
for (const [name, text] of Object.entries(texts)) {
    const path = GLib.build_filenamev([here, 'scratch-instructions', `${name}.md`]);
    if (ARGV.includes('--write')) GLib.file_set_contents(path, text);
    const saved = new TextDecoder().decode(GLib.file_get_contents(path)[1]);
    check(saved === text, `${name}.md differs. Run this test with --write and read the diff.`);
    check(!/[—–“”]/.test(text), `${name} uses plain punctuation`);
}

// The drive is not mounted: the same folders and rules as before.
const away = { drive: { old: '', tmp: 'shared:1:2:3', work: 'private:1:2:3', extra: 'private:4:5:6' }, skip: { ...drive.skip, extra: '3' } };
check(spaceInstructions(space({ ...drive, ...away })) === spaceInstructions(space({ ...drive, ...away },
    [areas[1], areas[0]])), 'the rules stay while the drive is away');
check(spaceInstructions(space({ ...drive, kind: 'builds' }, areas)).includes('build in a folder that is not shared')
    && spaceInstructions(space({ ...drive, kind: 'builds' }, [areas[1]])).includes('so do not build there'), 'where to build');

// No folder is on, or only one space has one.
check(spaceInstructions(space(drive, [])) === '' && allInstructions([space(drive, [])]) === '', 'no folder, no rules');
check(allInstructions([space(drive, []), space()]) === texts.builds, 'one usable space needs no combined text');
check([10, 60, 360, 1440, 10080].map(duration).join() === '10 minutes,1 hour,6 hours,1 day,7 days', 'durations');

// Bash reads every quoted path back as it was.
for (const path of ['/plain/path-1', '/a b', "/it's", '/"x"', '/$HOME/`id`/$(id)', '/back\\slash', "/line\nbreak's \\n", '/tab\there', '/ä/🦀 x', '/!x', '/~/*?[a]']) {
    const [, out] = GLib.spawn_sync(null, ['bash', '--norc', '-c', `LC_ALL=C.UTF-8; printf %s ${quote(path)}`], null, GLib.SpawnFlags.SEARCH_PATH, null);
    check(new TextDecoder().decode(out) === path, `quoting ${JSON.stringify(path)}`);
    check(!quote(path).includes('\n'), 'one line');
}

// Run the commands for the odd path: build variables, mark and undo.
const dir = GLib.dir_make_tmp('scratch-text-XXXXXX');
const folder = `${dir}/it's "my" $HOME`;
const blocks = [...spaceInstructions(space({ folder })).matchAll(/```sh\n([^]*?)\n```/g)].map(m => m[1]);
check(blocks.length === 3, 'three commands');
const script = `set -eu; ${blocks[0]}\n[[ $CARGO_TARGET_DIR == "$SCRATCH/target" ]]; touch "$SCRATCH/x"
${blocks[1]}\n[[ ! -e $SCRATCH && -e \${SCRATCH%/*}/delete-me--my-build/x ]]\n${blocks[2]}\n[[ -e $SCRATCH/x ]]`;
const [, , err, status] = GLib.spawn_sync(null, ['bash', '--norc', '-c', script], null, GLib.SpawnFlags.SEARCH_PATH, null);
check(status === 0, `the commands work: ${new TextDecoder().decode(err)}`);
print('Scratch instruction tests passed');
