// Where /tmp is and when old files in it go, as the Storage page says it. Pure,
// no gi imports. desktop/workspace-storage/src/bin/workspace-tmp.rs reads and changes it.

const SHARES = [25, 50, 75];
export const AGES = [[1, 'After 1 day'], [3, 'After 3 days'], [10, 'After 10 days'], [30, 'After 30 days'], [0, 'Never']];

/** What to write for a place. `size` formats a number of bytes. */
export function placeText(place) {
    if (place.kind === 'memory') return 'In memory';
    if (place.kind === 'system') return 'On the system drive';
    if (place.kind === 'drive') return `In ${place.path}`;
    return 'Somewhere else';
}

/** The places somebody can choose: { id, label, args, problem }. The first entry stands for the present one when it is none of them. */
export function choices(status) {
    const list = [
        { id: 'system', label: 'On the system drive', args: ['system'] },
        { id: 'memory', label: 'In memory', args: ['memory', '50'] },
        ...status.drives.filter((d) => !d.problem).map((d) => ({ id: `drive:${d.path}`, label: `On ${d.path}`, args: ['drive', d.path] })),
    ];
    if (selected(status, list) < 0) list.unshift({ id: 'own', label: placeText(status.next), args: null });
    return list;
}

/** Which of `list` is set for the next start. */
export function selected(status, list) {
    const { kind, path } = status.next;
    const at = list.findIndex((c) => c.id === 'own');
    if (at >= 0) return at;
    if (kind === 'drive') {
        // The longest drive path that holds the folder.
        const drives = list.filter((c) => c.id.startsWith('drive:') && `${path}/`.startsWith(`${c.args[1].replace(/\/$/, '')}/`));
        return list.indexOf(drives.sort((a, b) => b.args[1].length - a.args[1].length)[0]);
    }
    return list.findIndex((c) => c.id === kind);
}

/** NixOS writes the files that decide this from its configuration, so Settings cannot. */
export const NIXOS_TEXT = 'Your NixOS configuration sets this and when old files are deleted, with boot.tmp and systemd.tmpfiles.';

const BY = { fstab: 'A line in /etc/fstab sets this.', admin: 'A file in /etc/systemd sets this.', system: '', workspace: '' };

/** The line under "Where it is". */
export function placeDetail(status, size) {
    const { now, next, space, by } = status;
    const parts = [];
    if (now.kind === 'memory') parts.push(space ? `In memory now, at most ${size(space.total)}.` : 'In memory now.', 'A restart deletes everything in it.');
    else {
        parts.push(`${placeText(now)} now${space ? `, with ${size(space.free)} free` : ''}.`);
        if (!status.restart && now.kind === next.kind && BY[by]) parts.push(BY[by]);
    }
    return parts.join(' ');
}

/** What a move means, for the question before it. */
export function moveText(choice) {
    const what = choice.id === 'memory' ? 'Memory is fast, but every file there takes memory away from apps, and each restart deletes them all.'
        : choice.id === 'system' ? 'Files there take space on the system drive and stay until they are old enough to be deleted.'
            : `Files go into ${choice.args[1].replace(/\/$/, '')}/workspace-tmp and stay until they are old enough to be deleted.`;
    return `${what} The change starts after a restart. Files that are in /tmp now are not moved.`;
}

/** The entry of AGES for a number of days, or -1. */
export const ageIndex = (days) => AGES.findIndex(([d]) => d === days);

/** The shares of memory to offer, with the one that is set. */
export function shares(percent) {
    return SHARES.includes(percent) || !percent ? SHARES : [...SHARES, percent].sort((a, b) => a - b);
}
