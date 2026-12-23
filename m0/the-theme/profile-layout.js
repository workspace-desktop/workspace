import { shellForProfile } from './translucency.js';

const strip = (value) => ['auto', 'left', 'right', 'top'].includes(value) ? value : null;

// A profile can set the strip without replacing the user's tiling and
// workspace rules. A saved layout with other rules still replaces them.
function layoutForProfile(current, incoming) {
    const old = current && typeof current === 'object' && !Array.isArray(current) ? current : {};
    const next = { ...incoming };
    delete next.workspaceStripFromProfile;
    const mark = old.workspaceStripFromProfile;
    const fromProfile = Boolean(mark) && mark.value === old.workspaceStrip;
    const previous = strip(fromProfile ? mark.previous : old.workspaceStrip);
    const value = strip(next.workspaceStrip);
    const stripOnly = Object.keys(next).every(key => key === 'workspaceStrip');
    const layout = stripOnly ? { ...old } : next;
    delete layout.workspaceStripFromProfile;
    if (value) {
        layout.workspaceStrip = value;
        layout.workspaceStripFromProfile = { value, previous };
    } else if (previous && (stripOnly || fromProfile)) {
        // A saved layout with its own rules and no strip means "automatic".
        // The strip a profile replaced still comes back.
        layout.workspaceStrip = previous;
    } else {
        delete layout.workspaceStrip;
    }
    return layout;
}

// Top-level config keys a profile must NOT carry. `input` and `inputDevices` are
// pointer, touchpad and key-repeat tuning: that belongs to the person using the machine, not to
// the desktop arrangement, and it is often hardware-specific — a profile moved
// to another machine must not impose the old machine's touchpad settings.
// Same reasoning that keeps display layouts out of profiles entirely.
// `screenshots` names a folder in this person's home, which another machine
// or account does not have. `agentWorkspaces` lets AI agents open hidden
// screens on this machine, and an imported profile must not switch that on.
// `voiceMemory` decides what Voice keeps and when it deletes it. `agent` says
// what Voice may see and use, and whether answers may leave this machine.
// `voiceAnswers` can send everything that is said in the room to a model. `labs`
// is each person's own choice of unfinished features, and `usage` records people.
export const PERSONAL_KEYS = ['input', 'inputDevices', 'screenshots', 'notifications', 'agentWorkspaces', 'voiceMemory', 'voiceAnswers', 'agent', 'labs', 'usage'];

// The document applyProfile writes: the profile's arrangement over the current
// config, with personal settings carried over.
export function arrangementToApply(current, cfg, profileName) {
    const applied = { ...cfg };
    // Rule 1: what the profile does not carry is not its to take away — carry every
    // such top-level key over from the current config. `wallpaper` is NOT copied
    // wholesale here: part of it is the profile's and part the user's (rule 3), and
    // a wholesale copy would let a previous profile's picture through.
    for (const [key, value] of Object.entries(current)) {
        if (key === 'wallpaper') continue;
        if (applied[key] === undefined && value !== undefined) applied[key] = value;
    }
    // Rule 2: the personal keys are never taken from a profile.
    for (const key of PERSONAL_KEYS) {
        delete applied[key];
        if (current[key] !== undefined) applied[key] = current[key];
    }
    // Rule 3: the wallpaper. Which PICTURE shows follows ownership (below). How it
    // shows (`mode`, `theme`) is the profile's when it says so. Everything else under
    // `wallpaper` that the profile does not mention — the desktop-icon settings
    // Appearance keeps at `wallpaper.desktop`, slideshow tuning — is the user's and
    // stays, exactly like a top-level key (every preset defines `wallpaper`,
    // so the top-level carry alone still wiped the icons). This runs even when the
    // profile has no `wallpaper` at all: a user-owned picture survives that too, a
    // profile-owned one does not — the profile that put it there is being replaced
    // by one with nothing to offer, and the daemon falls back to its default.
    const isObj = (v) => !!v && typeof v === 'object' && !Array.isArray(v);
    const currentWp = isObj(current.wallpaper) ? current.wallpaper : undefined;
    const incoming = isObj(cfg.wallpaper) ? cfg.wallpaper : undefined;
    if (currentWp || incoming) {
        // Cloned: `applied` is a shallow copy, so mutating in place would edit the
        // caller's profile object too.
        const wp = { ...(incoming ?? {}) };
        // `folder` counts as an image: choosing a wallpaper FOLDER is choosing a
        // wallpaper, and it is often the only key set — a folder slideshow has no
        // `default`. Leaving it out classified that choice as profile-owned and threw
        // it away, dropping the daemon back to its default directory.
        const IMAGE_KEYS = ['default', 'outputs', 'workspaces', 'folder', 'source'];
        const hasImage = (w) =>
            !!w && IMAGE_KEYS.some((k) => k !== 'source' && w[k] !== undefined);
        if (currentWp) {
            for (const [k, v] of Object.entries(currentWp)) {
                if (IMAGE_KEYS.includes(k) || k === 'from_profile') continue;
                if (wp[k] === undefined && v !== undefined) wp[k] = v;
            }
        }
        const userOwns = !!currentWp && hasImage(currentWp) && currentWp.from_profile === undefined;
        if (userOwns) {
            for (const k of IMAGE_KEYS) {
                delete wp[k];
                if (currentWp[k] !== undefined) wp[k] = currentWp[k];
            }
            delete wp.from_profile;
        } else if (hasImage(wp)) {
            wp.from_profile = profileName ?? true;
        } else {
            delete wp.from_profile; // no picture: a stale marker must not travel
        }
        applied.wallpaper = wp;
    }
    // Rule 4: `shell` merges per key. A preset may set one look setting (Plan 9
    // sets the transparency to 0) without taking the user's accent away; a
    // saved profile carries its own `shell` keys, and those win. A
    // transparency a profile set is marked with the user's own value, which
    // the next profile without one gives back (translucency.js).
    if (isObj(cfg.shell) || isObj(current.shell)) {
        const shell = shellForProfile(current.shell, cfg.shell, profileName);
        if (Object.keys(shell).length) applied.shell = shell;
        else delete applied.shell;
    }
    if (isObj(cfg.layout) || isObj(current.layout)) {
        const layout = layoutForProfile(current.layout, isObj(cfg.layout) ? cfg.layout : {});
        if (Object.keys(layout).length) applied.layout = layout;
        else delete applied.layout;
    }
    return applied;
}
