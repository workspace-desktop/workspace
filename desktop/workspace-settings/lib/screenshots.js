// The Screenshots rows' rules (config.json `screenshots`), kept apart from the
// widgets so tests can run them without a window. workspace-shot reads the same keys
// through workspace-shot/save.js shotOptions.

/**
 * The `screenshots` section after `change` ({ copyToClipboard, saveToFolder,
 * folder }, any subset), or null when the change would turn both switches off.
 * `folder` null, empty or equal to `defaultDir` removes the key, so the default
 * follows the XDG pictures folder. Keys still at their default are left out,
 * and an empty section is undefined (the caller deletes it).
 */
export function nextScreenshots(current, change, defaultDir) {
    const plain = (v) => v && typeof v === 'object' && !Array.isArray(v);
    const sec = plain(current) ? { ...current } : {};
    for (const key of ['copyToClipboard', 'saveToFolder']) {
        if (typeof change[key] === 'boolean') sec[key] = change[key];
    }
    if (sec.copyToClipboard === false && sec.saveToFolder === false) return null;
    if ('folder' in change) {
        if (!change.folder || change.folder === defaultDir) delete sec.folder;
        else sec.folder = change.folder;
    }
    for (const key of ['copyToClipboard', 'saveToFolder']) {
        if (sec[key] !== false) delete sec[key];
    }
    return Object.keys(sec).length ? sec : undefined;
}

/**
 * Which switch is locked on: the one that is the only one on. GNOME greys out a
 * control that cannot change rather than flipping another setting behind the
 * user's back.
 */
export function lockedSwitches({ clipboard, save }) {
    return { clipboard: clipboard && !save, save: save && !clipboard };
}
