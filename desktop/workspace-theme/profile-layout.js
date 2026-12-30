import { shellForProfile } from './translucency.js';

const isObj = (v) => !!v && typeof v === 'object' && !Array.isArray(v);
const strip = (value) => ['auto', 'left', 'right', 'top'].includes(value) ? value : null;

// A profile can set the strip without replacing the user's tiling and
// workspace rules. A saved layout with other rules still replaces them, and one
// that ships with the desktop never does.
function layoutForProfile(current, incoming, shipped) {
    const old = isObj(current) ? current : {};
    const next = { ...incoming };
    delete next.workspaceStripFromProfile;
    const mark = old.workspaceStripFromProfile;
    const fromProfile = Boolean(mark) && mark.value === old.workspaceStrip;
    const previous = strip(fromProfile ? mark.previous : old.workspaceStrip);
    const value = strip(next.workspaceStrip);
    const onTop = shipped || Object.keys(next).every(key => key === 'workspaceStrip');
    const layout = onTop ? { ...old, ...next } : next;
    delete layout.workspaceStripFromProfile;
    if (value) {
        layout.workspaceStrip = value;
        layout.workspaceStripFromProfile = { value, previous };
    } else if (previous && (onTop || fromProfile)) {
        // A saved layout with its own rules and no strip means "automatic".
        // The strip a profile replaced still comes back.
        layout.workspaceStrip = previous;
    } else {
        delete layout.workspaceStrip;
    }
    return layout;
}

// What a shipped profile sets in `layout`, `hotCorner` and `wallpaper.desktop` lasts until the
// next profile. `fromProfile` records each value it set there and what the user had. A value
// that was changed since then stays.
function withoutProfile({ fromProfile, ...config }) {
    const giveBack = (own, sets) => {
        const out = { ...own };
        for (const [key, set] of Object.entries(isObj(sets) ? sets : {})) {
            if (!isObj(set) || JSON.stringify(out[key]) !== JSON.stringify(set.value)) continue;
            if (set.previous === null || set.previous === undefined) delete out[key];
            else out[key] = set.previous;
        }
        return out;
    };
    const { layout, hotCorner, desktop } = isObj(fromProfile) ? fromProfile : {};
    const own = giveBack(config, { hotCorner });
    if (isObj(own.layout)) own.layout = giveBack(own.layout, layout);
    if (isObj(own.wallpaper) && isObj(own.wallpaper.desktop)) {
        const { desktop: icons, ...wallpaper } = own.wallpaper;
        const left = giveBack(icons, desktop);
        own.wallpaper = Object.keys(left).length ? { ...wallpaper, desktop: left } : wallpaper;
    }
    return own;
}

function setByProfile(own, cfg) {
    const record = (from, to) => Object.fromEntries(Object.entries(isObj(to) ? to : {})
        .map(([key, value]) => [key, { value, previous: from?.[key] ?? null }]));
    const { hotCorner } = cfg;
    const sets = {
        ...record(own, hotCorner === undefined ? {} : { hotCorner }),
        layout: record(own.layout, cfg.layout),
        desktop: record(own.wallpaper?.desktop, cfg.wallpaper?.desktop),
    };
    delete sets.layout.workspaceStrip; // has a record of its own, see layoutForProfile
    return Object.fromEntries(Object.entries(sets).filter(([, set]) => Object.keys(set).length));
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
// config, with personal settings carried over. `shipped` says that the profile comes with
// the desktop: the user's own keys stay beside the ones it sets, see withoutProfile.
// `keepsTheme` says that it has no theme file, see shellForProfile.
export function arrangementToApply(config, cfg, profileName, { shipped = false, keepsTheme = false } = {}) {
    const current = withoutProfile(config);
    const applied = { ...cfg };
    delete applied.fromProfile; // a saved profile's record describes another machine's past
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
        const IMAGE_KEYS = ['default', 'from_package', 'outputs', 'workspaces', 'folder', 'source'];
        // So does `source` alone: 'image' without a picture is the desktop without one.
        const hasImage = (w) => !!w && IMAGE_KEYS.some((k) => w[k] !== undefined);
        if (currentWp) {
            for (const [k, v] of Object.entries(currentWp)) {
                if (IMAGE_KEYS.includes(k) || k === 'from_profile') continue;
                if (wp[k] === undefined && v !== undefined) wp[k] = v;
                else if (shipped && k === 'desktop' && isObj(v) && isObj(wp[k])) wp[k] = { ...v, ...wp[k] };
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
    // Rule 4: `shell` merges per key. A preset may set one look setting (River
    // sets the transparency to 0) without taking the user's accent away; a
    // saved profile carries its own `shell` keys, and those win. A
    // transparency a profile set is marked with the user's own value, which
    // the next profile without one gives back (translucency.js).
    if (isObj(cfg.shell) || isObj(current.shell)) {
        const shell = shellForProfile(current.shell, cfg.shell, profileName, { keepsTheme });
        if (Object.keys(shell).length) applied.shell = shell;
        else delete applied.shell;
    }
    if (isObj(cfg.layout) || isObj(current.layout)) {
        const layout = layoutForProfile(current.layout, isObj(cfg.layout) ? cfg.layout : {}, shipped);
        if (Object.keys(layout).length) applied.layout = layout;
        else delete applied.layout;
    }
    const set = shipped ? setByProfile(current, cfg) : {};
    if (Object.keys(set).length) applied.fromProfile = set;
    return applied;
}

// The first of these that names a mode. Chill is the Core's own choice without one.
const firstMode = (...modes) => modes.find((mode) => typeof mode === 'string' && mode) ?? 'chill';

// The new mode of each open workspace after `cfg` was applied, null for one that stays as it
// is. config.json only decides the mode of later ones. A profile that names a mode means all
// of them. One that ends the mode of the profile before means those still in that mode.
// `readModes` gives the modes now. It asks the Core, so it runs only if something can change.
export function workspaceModes(readModes, cfg, before, after) {
    // The user can have picked another mode for new workspaces while the profile was on. The
    // open ones still have the profile's.
    const last = firstMode(before?.fromProfile?.layout?.newWorkspaces?.value, before?.layout?.newWorkspaces);
    const now = firstMode(after?.layout?.newWorkspaces);
    const all = !!cfg.layout?.newWorkspaces;
    if (!all && last === now) return [];
    return readModes().map((mode) => (mode !== now && (all || mode === last) ? now : null));
}
