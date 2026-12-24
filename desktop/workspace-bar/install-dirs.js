// Which folders in an extension root count as installed extensions. Shared by the
// bar (startup discovery, the restore scan) and the settings app (its extension
// list), so both treat a root the same way. Plain JS with no gi imports.
//
// The settings installer replaces an extension in two renames: the live folder is
// parked as `.old-<random>`, then `.staging-<random>` is renamed onto the uuid.
// The rules:
//  - A folder without a leading dot always counts.
//  - A `.old-*` folder counts only when no folder without a leading dot in the
//    same root has a readable uuid equal to its own. That is the copy left when
//    the installer died between its two renames, or could not move the old copy
//    back after a failed install. It was the live install, so it keeps the
//    extension. A real folder whose metadata.json does not parse, or has no
//    uuid, has no uuid to match, so a `.old-*` copy of the same extension next
//    to it still counts: both are listed, and the real one fails to load.
//    Several `.old-*` copies of one uuid with no real folder: the first by name.
//  - Every other dot name never counts. `.staging-*` may be half-copied.
//  - A uuid that is not path-safe (isSafeUuid) counts as no uuid at all, so
//    the bar and the settings app agree on which copies pair up.

/// Whether `uuid` is usable as a folder name: one path segment of letters,
/// digits and `._@-`, starting with a letter or digit, and no `..`.
export function isSafeUuid(uuid) {
    return typeof uuid === 'string' &&
        /^[A-Za-z0-9][A-Za-z0-9._@-]*$/.test(uuid) &&
        !uuid.includes('..');
}

/// Whether `name` starts with a dot.
export const isDotName = (name) => typeof name === 'string' && name.startsWith('.');

/// Whether `name` is the installer's parked copy of a replaced extension.
export const isParkedCopy = (name) => typeof name === 'string' && name.startsWith('.old-');

/// `entries` is one `{ name, uuid }` per subfolder of a root that has a manifest,
/// with `uuid` null when the manifest has none or could not be read. A uuid that
/// fails isSafeUuid is treated as null. Returns the names that count as installs,
/// in the order given.
export function pickInstallDirs(entries) {
    entries = entries.map((e) => (isSafeUuid(e.uuid) ? e : { ...e, uuid: null }));
    const realUuids = new Set();
    for (const e of entries)
        if (!isDotName(e.name) && e.uuid) realUuids.add(e.uuid);
    // The parked copy chosen for each uuid that has no real folder.
    const parked = new Map();
    for (const e of entries) {
        if (!isParkedCopy(e.name) || !e.uuid || realUuids.has(e.uuid)) continue;
        const prev = parked.get(e.uuid);
        if (prev === undefined || e.name < prev) parked.set(e.uuid, e.name);
    }
    const chosen = new Set(parked.values());
    return entries
        .filter((e) => !isDotName(e.name) || chosen.has(e.name))
        .map((e) => e.name);
}
