// Rules for AI agents, written from the saved scratch spaces. Agents follow
// this text word for word, so every sentence has to match what
// workspace-scratch does.

const days = n => `${n} ${n === 1 ? 'day' : 'days'}`;
const hours = n => `${n} ${n === 1 ? 'hour' : 'hours'}`;

export const duration = minutes => minutes % 1440 === 0 ? days(minutes / 1440)
    : minutes % 60 === 0 ? hours(minutes / 60) : `${minutes} minutes`;

const CONTROL = /[\p{Cc}\p{Zl}\p{Zp}]/u;

/** One shell word. A folder name can hold spaces, quotes and even line breaks. */
export function quote(path) {
    if (/^[\w@%+=:,./-]+$/.test(path)) return path;
    if (!CONTROL.test(path)) return `'${path.replaceAll("'", "'\\''")}'`;
    const escape = c => c === "'" || c === '\\' ? `\\${c}`
        : CONTROL.test(c) ? `\\u${c.charCodeAt(0).toString(16).padStart(4, '0')}` : c;
    return `$'${[...path].map(escape).join('')}'`;
}

const code = (...lines) => ['```sh', ...lines, '```'].join('\n');
/** What keeps an unmarked item. Some file systems never record that a file was
 *  read, and without its drive nobody knows. */
export const touched = reads => reads ? 'read or changed' : 'changed';
/** Cleanup reads a worktree itself to check it, so reads say nothing there. */
export const WORKTREES = 'For a Git worktree only changes count.';
export const OFF = 'Time when the computer is off does not count. Sleep counts.';
const PURPOSE = {
    builds: 'Use it for build output, compiler caches and package caches.',
    temporary: 'Use it for logs, downloads, test data and other short-lived files.',
    custom: 'Use it for temporary files that you can make again.',
};
const UNSAVED = 'Never put anything here that is not saved somewhere else, such as source code, uncommitted changes, notes, results or keys.';
const OWN = 'Mark only what you made. Never mark the scratch folder itself. Do not use rm.';
const KEPT = ['Workspace keeps a marked item while a program uses it, so stop your programs before you mark their files.',
    'It can remove read-only folders you own. It keeps named pipes and folders other users can write to. Leave unreadable folders and deletion warnings for the user to review.',
    'It also keeps a Git clone or worktree with changed or untracked files. It checks the branches, tags, stashes and the current commit, and keeps the item when one of them is saved nowhere else.',
    'Dropped commits go with the item, for example after git reset --hard, git commit --amend, a rebase or git branch -D. Give those you still need a branch and push it.',
    'A marked clone goes when everything in it is on its remote, so push your commits first.',
    'Files that Git ignores go with the item, except that names such as .env, *.key, *.sqlite and notes.md keep it outside build folders and caches. Before you mark it, look for ignored files and copy the ones you still need.',
    'What Cargo and uv fetched into their tagged cache goes without a check.'].join(' ');

/** The folders of this space that agents may use. While its drive is not mounted,
 *  these are the folders that were on. Agents must not lose the rules then. */
export function folders({ settings, areas }) {
    const { folder, drive, skip = {} } = settings;
    if (!drive) return [{ path: folder, shared: false }];
    const on = areas?.filter(a => a.enabled)
        ?? Object.entries(drive).filter(([name, key]) => key && !Object.hasOwn(skip, name)).map(([name, key]) => ({ name, shared: key.startsWith('shared:') }));
    return on.map(a => ({ path: `${folder}/${a.name}`, shared: a.shared }));
}

function parts(space, alone) {
    const { settings } = space;
    const { level, marker, kind, tmp } = settings;
    const deletes = level !== 'never';
    const all = folders(space);
    const shared = all.filter(f => f.shared);
    const main = all.find(f => !f.shared) ?? all[0];
    const build = kind === 'builds' && !main.shared;
    const example = build ? 'my-build' : 'my-task';
    const at = name => quote(`${main.path}/${name}`);
    const out = [];

    if (tmp) {
        out.push(`Do not use /tmp. Use this folder instead: ${quote(main.path)}`,
            'Set this in every shell you start:', code(`export TMPDIR=${quote(main.path)}`));
    } else if (settings.drive) {
        out.push(`Drive: ${quote(settings.folder)}`,
            ['Use only these folders on it:', ...all.map(f => `- ${quote(f.path)}${f.shared ? ' (shared with other users)' : ''}`)].join('\n'));
        const nested = Object.keys(settings.skip ?? {}).filter(p => all.some(f => `${settings.folder}/${p}`.startsWith(`${f.path}/`)));
        out.push(['Leave everything else on the drive alone.',
            ...nested.map(p => `${quote(`${settings.folder}/${p}`)} has its own rules.`)].join(' '));
    } else {
        out.push(`Folder: ${quote(main.path)}`);
    }
    const purpose = PURPOSE[kind === 'builds' && !build ? 'custom' : kind];
    out.push(alone ? `${purpose} ${UNSAVED}` : purpose);
    if (shared.length) {
        out.push(`In a shared folder Workspace never removes links, sockets, lock files or session files. A marked folder that contains one of them stays whole. Most build folders do, so ${build ? 'build in a folder that is not shared' : 'do not build there'}.`);
    }
    if (build) {
        out.push('Make one folder for each task. Run this before you build, with your own name instead of my-build:',
            code(`SCRATCH=${at(example)}`, 'mkdir -p -- "$SCRATCH"',
                'export CARGO_TARGET_DIR="$SCRATCH/target"',
                'export GOCACHE="$SCRATCH/go-cache"',
                'export npm_config_cache="$SCRATCH/npm-cache"',
                'export PIP_CACHE_DIR="$SCRATCH/pip-cache"',
                'export CCACHE_DIR="$SCRATCH/ccache"'),
            'For CMake, run `cmake -B "$SCRATCH/cmake"`.');
    }

    const when = settings.enabled ? `Workspace checks every ${duration(settings.interval).replace(/^1 /, '')}.`
        : 'Automatic cleanup is off. The user starts each cleanup in Settings.';
    const wait = duration(settings.untouched);
    if (level === 'untouched') {
        out.push(`${when} A cleanup deletes everything in this folder that nothing has ${touched(space.reads)} for ${wait}. ${space.reads ? WORKTREES : 'Reading a file does not count.'} ${OFF} You do not need to mark anything.`,
            'You cannot undo a deletion. To keep something, move it out of this folder in time.');
        return out;
    }
    out.push(`When you no longer need an item, mark it. Add ${marker} to the start of its name and leave it where it is. Never overwrite an existing name. For example:`,
        code(`mv -nT -- ${at(example)} ${at(marker + example)}`),
        deletes ? 'To undo, rename it back before the cleanup:' : 'To undo, rename it back:',
        code(`mv -nT -- ${at(marker + example)} ${at(example)}`),
        deletes
            ? `${when} A cleanup deletes marked items that nothing has changed for ${wait}. The rename starts the wait again. Unmarked items stay.`
            : 'Workspace never deletes anything here. Settings lists the marked items so the user can remove them.');
    if (alone) out.push(OWN);
    if (alone && deletes) out.push(KEPT);
    return out;
}

/** Rules for one space. `space` is `{ settings, areas, reads }`. Empty when no folder is on. */
export function spaceInstructions(space) {
    if (!folders(space).length) return '';
    return `${[`## Scratch space: ${space.settings.name}`, ...parts(space, true)].join('\n\n')}\n`;
}

/** Rules for all spaces in one text. Spaces without a folder are left out. */
export function allInstructions(spaces) {
    const usable = spaces.filter(space => folders(space).length);
    if (usable.length < 2) return usable.map(spaceInstructions).join('');
    usable.sort((a, b) => Number(b.settings.tmp) - Number(a.settings.tmp));
    const levels = usable.map(s => s.settings.level);
    const rules = [UNSAVED.replace('here', 'in these folders')];
    if (levels.some(l => l !== 'untouched')) rules.push(OWN.replace('the scratch folder', 'a scratch folder'));
    if (levels.includes('marked')) rules.push(KEPT);
    return `${['## Scratch spaces',
        'These folders are for temporary files on this computer. Each one has its own rules.',
        rules.map(r => `- ${r}`).join('\n'),
        ...usable.flatMap(space => [`### ${space.settings.name}`, ...parts(space, false)]),
    ].join('\n\n')}\n`;
}
