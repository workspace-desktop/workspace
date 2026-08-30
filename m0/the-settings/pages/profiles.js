// Shell Profiles — save the ENTIRE workspace arrangement as a named snapshot
// and bring it back in one click: every bar (position, mode, every placed
// widget with its settings), the wallpaper configuration, and the active
// theme. Snapshots are plain JSON in ~/.config/theshell/profiles/; applying
// one writes config.json + theme.css, which every component hot-reloads —
// the whole desktop reshapes live, no restart.
//
// (Display layouts are NOT in here: those are per-monitor-set, EDID-keyed,
// and owned by the compositor in displays.json — a profile applied on a
// laptop shouldn't drag a desk's monitor arrangement along.)

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, row, dim, readFile, readConfig, replaceConfig, addRow, ROOT } from '../lib/widgets.js';

const PROFILES_DIR = GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'profiles']);
const CONFIG_DIR = GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell']);
/**
 * Where each snapshotted file actually LIVES.
 *
 * $THESHELL_CONFIG and $THESHELL_THEME redirect the config and the theme, and every
 * other component honours them. Reading and writing the XDG paths regardless would
 * snapshot a file the session is not using and "restore" without touching the broken
 * one — reporting success either way. Mirrors snap_target in session/lib/snapshot.sh.
 */
const SNAP_ENV = {
    'config.json': 'THESHELL_CONFIG',
    'theme.css': 'THESHELL_THEME',
    'displays.json': 'THESHELL_DISPLAYS',
    'workspaces.json': 'THESHELL_WORKSPACES',
};
const snapTarget = (f) => {
    const env = SNAP_ENV[f];
    const override = env ? GLib.getenv(env) : null;
    return override || GLib.build_filenamev([CONFIG_DIR, f]);
};
const SNAP_ROOT = GLib.build_filenamev([
    GLib.get_user_state_dir(), 'workspace', 'snapshots',
]);
/** The four files that ARE the arrangement — the same set session/lib/snapshot.sh keeps. */
const SNAP_FILES = ['config.json', 'displays.json', 'theme.css', 'workspaces.json'];

/** Restore points on disk, newest first. */
function listSnapshots() {
    const out = [];
    try {
        const e = Gio.File.new_for_path(SNAP_ROOT).enumerate_children(
            'standard::name,standard::type', Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = e.next_file(null)) !== null) {
            if (info.get_file_type() !== Gio.FileType.DIRECTORY) continue;
            const name = info.get_name();
            const dir = GLib.build_filenamev([SNAP_ROOT, name]);
            const reason = (readFile(GLib.build_filenamev([dir, '.reason'])) || '').trim();
            out.push({ name, dir, reason });
        }
    } catch (err) {
        // No snapshots directory yet: the first is taken once a session has stayed up.
    }
    return out.sort((a, b) => b.name.localeCompare(a.name));
}

/**
 * How a snapshot's name reads to a person. The directory is `YYYYMMDD-HHMMSS-reason`,
 * in UTC, because that sorts — but nobody thinks in UTC stamps.
 */
function snapshotLabel(snap) {
    const m = /^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})/.exec(snap.name);
    let when = snap.name;
    if (m) {
        const utc = GLib.DateTime.new_utc(
            Number(m[1]), Number(m[2]), Number(m[3]),
            Number(m[4]), Number(m[5]), Number(m[6]));
        const local = utc && utc.to_local();
        if (local) when = local.format('%e %b, %H:%M').trim();
    }
    const why = {
        good: 'after a session that stayed up',
        manual: 'saved by hand',
        'pre-restore': 'replaced by a restore',
    }[snap.reason] || snap.reason || '';
    return why ? `${when} — ${why}` : when;
}

/** Copy a snapshot's files back over the live config. Returns an error string or null. */
function applySnapshot(snap) {
    // Keep what is about to be replaced. Restoring the wrong point should not be the
    // step there is no way back from — the shell script does the same before it writes.
    takeSnapshot('pre-restore');
    let restored = 0;
    for (const f of SNAP_FILES) {
        const src = GLib.build_filenamev([snap.dir, f]);
        if (!GLib.file_test(src, GLib.FileTest.EXISTS)) continue;
        const body = readFile(src);
        if (body === null) continue;
        try {
            const dest = snapTarget(f);
            GLib.mkdir_with_parents(GLib.path_get_dirname(dest), 0o755);
            const tmp = `${dest}.restore-tmp`;
            if (!GLib.file_set_contents(tmp, body)) continue;
            if (GLib.rename(tmp, dest) === 0) restored += 1;
            else GLib.unlink(tmp);
        } catch (err) {
            logError(err, `the-settings: could not restore ${f}`);
        }
    }
    return restored ? null : 'Nothing could be restored — check permissions on ~/.config/theshell.';
}

/** Take a restore point now. Mirrors session/lib/snapshot.sh, minus the pruning. */
function takeSnapshot(reason) {
    const now = GLib.DateTime.new_now_utc();
    const dir = GLib.build_filenamev([SNAP_ROOT, `${now.format('%Y%m%d-%H%M%S')}-${reason}`]);
    let copied = 0;
    try {
        GLib.mkdir_with_parents(dir, 0o755);
        for (const f of SNAP_FILES) {
            const body = readFile(snapTarget(f));
            if (body === null) continue;
            if (GLib.file_set_contents(GLib.build_filenamev([dir, f]), body)) copied += 1;
        }
        // A restore point holding nothing is not a restore point; it is something that
        // would wipe the config it claims to protect.
        if (!copied) return null;
        GLib.file_set_contents(GLib.build_filenamev([dir, '.reason']), `${reason}\n`);
        return dir;
    } catch (err) {
        logError(err, 'the-settings: could not save a restore point');
        return null;
    }
}
const THEME_TARGET =
    GLib.getenv('THESHELL_THEME') ||
    GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'theme.css']);

const slugify = (name) => name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'profile';

// Shipped presets: read-only profiles from the tree (config/presets/*.json).
// Same file shape as a saved profile, so Apply is the same code path.
function listPresets() {
    const out = [];
    const dirPath = GLib.build_filenamev([ROOT, 'config', 'presets']);
    let en = null;
    try {
        const dir = Gio.File.new_for_path(dirPath);
        en = dir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = en.next_file(null))) {
            const fname = info.get_name();
            if (!fname.endsWith('.json')) continue;
            const path = GLib.build_filenamev([dirPath, fname]);
            try {
                const p = JSON.parse(readFile(path));
                if (p && typeof p === 'object' && p.config) {
                    out.push({ path, name: p.name || fname, description: p.description || '', data: p });
                }
            } catch (e) { /* skip unparseable preset */ }
        }
    } catch (e) { /* no presets shipped */
    } finally {
        try { en?.close(null); } catch (e) { /* already closed */ }
    }
    out.sort((a, b) => a.name.localeCompare(b.name));
    return out;
}

function listProfiles() {
    const out = [];
    let en = null;
    try {
        const dir = Gio.File.new_for_path(PROFILES_DIR);
        en = dir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = en.next_file(null))) {
            const fname = info.get_name();
            if (!fname.endsWith('.json')) continue;
            const path = GLib.build_filenamev([PROFILES_DIR, fname]);
            try {
                const p = JSON.parse(readFile(path));
                if (p && typeof p === 'object' && p.config) {
                    out.push({ path, name: p.name || fname, saved_at: p.saved_at || '', data: p });
                }
            } catch (e) { /* skip unparseable */ }
        }
    } catch (e) { /* no dir yet */
    } finally {
        try { en?.close(null); } catch (e) { /* already closed */ }
    }
    out.sort((a, b) => a.name.localeCompare(b.name));
    return out;
}

// Top-level config keys a profile must NOT carry. `input` is pointer, touchpad
// and key-repeat tuning: that belongs to the person using the machine, not to
// the desktop arrangement, and it is often hardware-specific — a profile moved
// to another machine must not impose the old machine's touchpad settings.
// Same reasoning that keeps display layouts out of profiles entirely.
const PERSONAL_KEYS = ['input'];

function saveProfile(name) {
    const config = readConfig();
    if (config === 'corrupt') return 'config.json is not valid JSON. Fix it before saving a profile.';
    try {
        GLib.mkdir_with_parents(PROFILES_DIR, 0o755);
        const path = GLib.build_filenamev([PROFILES_DIR, `${slugify(name)}.json`]);
        if (GLib.file_test(path, GLib.FileTest.EXISTS)) {
            return `A profile named "${name}" already exists. Delete it first or pick another name.`;
        }
        const arrangement = { ...config };
        for (const key of PERSONAL_KEYS) delete arrangement[key];
        const snapshot = {
            version: 1,
            name,
            saved_at: GLib.DateTime.new_now_local().format_iso8601(),
            config: arrangement,
            theme_css: readFile(THEME_TARGET) ?? '',
        };
        GLib.file_set_contents(path, `${JSON.stringify(snapshot, null, 2)}\n`);
        return null;
    } catch (e) {
        return `Could not save the profile: ${e.message}`;
    }
}

// The document applyProfile writes: the profile's arrangement over the current
// config, with what belongs to the USER carried over — the three rules are spelled
// out in applyProfile. Pure, so tests/profile-apply.test.js can exercise it.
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
    // stays, exactly like a top-level key (review: every preset defines `wallpaper`,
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
    return applied;
}

function applyProfile(profile) {
    // Validate BEFORE touching any file: a hand-edited profile must not be
    // able to corrupt config.json or wipe the theme.
    const cfg = profile.data?.config;
    if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) {
        return 'This profile file is missing a valid config object; not applying it.';
    }
    const hasTheme = typeof profile.data.theme_css === 'string';

    // Theme first (with rollback): if the LAST write failed after the config
    // was already replaced, the desktop would be left half-applied. Order +
    // rollback keeps apply all-or-nothing.
    const previousTheme = readFile(THEME_TARGET);
    if (hasTheme) {
        try {
            GLib.mkdir_with_parents(GLib.path_get_dirname(THEME_TARGET), 0o755);
            GLib.file_set_contents(THEME_TARGET, profile.data.theme_css);
        } catch (e) {
            return `Could not write the theme: ${e.message}`;
        }
    }
    // The document written is the profile's arrangement over the current config
    // (arrangementToApply), under three rules.
    //
    // A top-level key the profile does NOT carry is not part of its arrangement: it
    // is a setting the user made — the accent colour under `shell`, `layout`'s
    // workspace rules, desktop icons — and it stays. The shipped presets carry `bars`
    // and `wallpaper` only, and the wholesale replace this used to be threw everything
    // else away on every switch (report: "it doesn't remember the accent colour or
    // workspaces-only-on-the-main-screen between logins"). A key the profile DOES
    // carry is its own, whole: no deep merge — a profile's `layout` is the layout it
    // was saved with.
    //
    // The personal keys (pointer speed and friends) travel with the person, so switching
    // arrangement does not reset them — even against a profile that carries them.
    //
    // And a wallpaper the user chose is theirs. The image lives in `default` / `outputs`
    // / `workspaces` (Settings writes those and deliberately leaves `source` unset — see
    // the-wallpaper's resolveSource). The shipped presets carry `wallpaper: {mode, theme}`
    // and nothing else, because a preset is a LAYOUT with no picture to offer, so a
    // wholesale replace simply deleted the user's wallpaper and resolveSource fell back to
    // the folder slideshow. Reported as "changing shell profiles resets my wallpaper".
    //
    // Presets are expected to ship their own wallpapers later, so "keep it when the profile
    // has none" would only postpone the problem: the day a preset carries an image it would
    // start overwriting deliberate choices again. The rule is OWNERSHIP, not absence.
    // `from_profile` marks a wallpaper this code installed; Settings clears it on any user
    // edit (appearance.js patchWp). So:
    //   - user-owned image (present, unmarked) -> ALWAYS kept, even against a profile that
    //     ships one;
    //   - profile-owned or absent             -> the profile's wallpaper applies, and is
    //     stamped so the next profile may replace it in turn.
    // `source` travels with the image keys: alone it selects between images that would no
    // longer exist. `mode` and `theme` still come from the profile — those are how the
    // picture is shown, not which picture it is.
    // Everything else under `wallpaper` the profile does not mention (the desktop-icon
    // settings at `wallpaper.desktop`, slideshow tuning) stays, like a top-level key.
    //
    // Both reads happen INSIDE replaceConfig's race guard. Reading them out here would mean
    // a `setInputOption` from the Mouse page — in this same window — could land in between
    // and be discarded by the very code trying to preserve it.
    if (!replaceConfig((current) => arrangementToApply(current, cfg, profile.name))) {
        if (hasTheme && previousTheme !== null) {
            try { GLib.file_set_contents(THEME_TARGET, previousTheme); } catch (e) { /* best effort */ }
        }
        return 'Writing config.json failed — it is unwritable, unparseable, or changed under us.';
    }
    return null;
}

function build(ctx) {
    const { widget, box } = page('Shell Profiles',
        'A profile is your whole arrangement: every bar, its widgets and their settings, the wallpaper, and the theme. Applying one reshapes the desktop live \u2014 except a wallpaper you chose yourself, which is always kept, and settings a profile does not carry (accent colour, workspace rules, pointer tuning), which stay yours.');

    const saveBox = new Gtk.Box({ spacing: 8 });
    const nameEntry = new Gtk.Entry({ placeholder_text: 'Profile name (e.g. "Work", "Streaming")', hexpand: true });
    const saveBtn = new Gtk.Button({ label: 'Save Current Setup' });
    saveBtn.add_css_class('suggested-action');
    saveBox.append(nameEntry);
    saveBox.append(saveBtn);
    box.append(saveBox);

    // --- Built-in presets: whole pre-made workspaces, shipped with the shell.
    const presets = listPresets();
    if (presets.length) {
        const pg = group('Pre-made Workspaces', []);
        for (const p of presets) {
            const apply = new Gtk.Button({ label: 'Apply' });
            apply.connect('clicked', () => {
                const dialog = new Gtk.AlertDialog({
                    message: `Switch to the "${p.name}" workspace?`,
                    detail: 'This replaces your current bars and theme. A wallpaper you chose yourself is kept. Save your current setup as a profile first if you want it back.',
                    buttons: ['Cancel', 'Apply'],
                    cancel_button: 0,
                    default_button: 1,
                });
                dialog.choose(ctx.getWindow(), null, (d, res) => {
                    try {
                        if (d.choose_finish(res) !== 1) return;
                        const err = applyProfile(p);
                        if (err) ctx.oops(err);
                    } catch (e) { /* dismissed */ }
                });
            });
            addRow(pg._card, row(p.name, p.description, apply));
        }
        box.append(pg);
    }

    const listHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    box.append(listHolder);

    const rebuild = () => {
        let child = listHolder.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            listHolder.remove(child);
            child = next;
        }
        const profiles = listProfiles();
        if (!profiles.length) {
            listHolder.append(dim('No saved profiles yet. Set the shell up how you like it, then save it under a name.'));
            return;
        }
        const g = group('Saved Profiles', []);
        for (const p of profiles) {
            const bars = Array.isArray(p.data.config?.bars) ? p.data.config.bars.filter((b) => b.enabled !== false).length : 0;
            const when = p.saved_at ? p.saved_at.slice(0, 10) : '';
            const controls = new Gtk.Box({ spacing: 8 });
            const apply = new Gtk.Button({ label: 'Apply' });
            apply.add_css_class('suggested-action');
            apply.connect('clicked', () => {
                const dialog = new Gtk.AlertDialog({
                    message: `Apply "${p.name}"?`,
                    detail: 'Your current bars and theme are replaced; a wallpaper you chose yourself is kept (save your current setup as a profile first if you want it back).',
                    buttons: ['Cancel', 'Apply'],
                    cancel_button: 0,
                    default_button: 1,
                });
                dialog.choose(ctx.getWindow(), null, (d, res) => {
                    try {
                        if (d.choose_finish(res) !== 1) return;
                        const err = applyProfile(p);
                        if (err) ctx.oops(err);
                    } catch (e) { /* dismissed */ }
                });
            });
            const del = new Gtk.Button({ icon_name: 'user-trash-symbolic' });
            del.add_css_class('flat');
            del.connect('clicked', () => {
                try {
                    Gio.File.new_for_path(p.path).delete(null);
                    rebuild();
                } catch (e) {
                    ctx.oops(`Could not delete ${p.path}: ${e.message}`);
                }
            });
            controls.append(apply);
            controls.append(del);
            addRow(g._card, row(p.name, `${bars} bar${bars === 1 ? '' : 's'}${when ? ` · saved ${when}` : ''}`, controls));
        }
        listHolder.append(g);
    };
    rebuild();

    saveBtn.connect('clicked', () => {
        const name = nameEntry.get_text().trim();
        if (!name) {
            ctx.oops('Give the profile a name first.');
            return;
        }
        const err = saveProfile(name);
        if (err) ctx.oops(err);
        else {
            nameEntry.set_text('');
            rebuild();
        }
    });

    // --- Restore points ----------------------------------------------------------
    //
    // Distinct from profiles on purpose. A profile is an arrangement you CHOSE and
    // named; a restore point is a copy taken automatically of one that WORKED. The
    // session takes one once it has stayed up for two minutes, and rolls back to the
    // newest one by itself after three crashes in a row — because a desktop that will
    // not start cannot be repaired from the settings app that is on it.
    //
    // This is the same set of files and the same directory the session script uses, so
    // a point saved here can be restored from a TTY with `workspace-restore` and the
    // other way round.
    const restoreBox = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL, spacing: 4,
        margin_start: 10, margin_end: 10, margin_top: 4, margin_bottom: 10,
    });
    const refreshRestore = () => {
        for (let c = restoreBox.get_first_child(); c; c = restoreBox.get_first_child()) {
            restoreBox.remove(c);
        }
        const snaps = listSnapshots();
        if (!snaps.length) {
            restoreBox.append(dim(
                'No restore points yet. One is saved automatically once a session has been '
                + 'up for two minutes.'));
            return;
        }
        for (const snap of snaps.slice(0, 10)) {
            const line = new Gtk.Box({ spacing: 8 });
            const lbl = new Gtk.Label({
                label: snapshotLabel(snap), xalign: 0, hexpand: true, ellipsize: 3,
            });
            const btn = new Gtk.Button({ label: 'Restore' });
            btn.connect('clicked', () => {
                const d = new Gtk.AlertDialog({
                    message: 'Restore this point?',
                    detail: 'Your bars, theme, workspaces and display arrangement go back to '
                        + `how they were ${snapshotLabel(snap)}. What you have now is saved as `
                        + 'a restore point first, so this can be undone.',
                    buttons: ['Cancel', 'Restore'],
                    cancel_button: 0,
                    default_button: 1,
                });
                d.choose(ctx.getWindow ? ctx.getWindow() : null, null, (dlg, res) => {
                    let pick = 0;
                    try { pick = dlg.choose_finish(res); } catch (e) { return; }
                    if (pick !== 1) return;
                    const err = applySnapshot(snap);
                    if (err) ctx.oops(err);
                    else {
                        ctx.oops('Restored. The bars and wallpaper follow immediately; '
                            + 'the display arrangement needs a log out and back in.');
                    }
                    refreshRestore();
                });
            });
            line.append(lbl);
            line.append(btn);
            restoreBox.append(line);
        }
    };
    const savePointBtn = new Gtk.Button({ label: 'Save a restore point now' });
    savePointBtn.connect('clicked', () => {
        if (takeSnapshot('manual')) refreshRestore();
        else ctx.oops('Could not save a restore point. Check ~/.local/state/workspace.');
    });
    const rg = group('Restore points', [row(
        'Go back to a configuration that worked',
        'Saved automatically after a session has been up for two minutes, and after three '
        + 'crashes in a row the session restores the newest one by itself.',
        savePointBtn)]);
    rg._card.append(restoreBox);
    box.append(rg);
    refreshRestore();

    box.append(dim('Profiles are plain JSON in ~/.config/theshell/profiles/ and move between machines. Display layouts stay separate, per monitor set, on the Displays page; pointer, touchpad and keyboard tuning stays with the machine too.'));
    return widget;
}

export default {
    id: 'profiles',
    title: 'Shell Profiles',
    icon: 'document-save-symbolic',
    group: 'Display & Shell',
    keywords: ['profile', 'preset', 'snapshot', 'backup', 'workspace configuration', 'save setup'],
    sections: [
        { title: 'Save current setup', keywords: ['snapshot', 'backup'] },
        { title: 'Apply a saved profile', keywords: ['restore', 'switch setup'] },
        { title: 'Pre-made workspaces', keywords: ['preset', 'garden', 'asthma', 'united', 'headcanon', 'gnome', 'plasma', 'unity', 'ubuntu', 'layout'] },
        { title: 'Restore points', keywords: ['restore', 'recover', 'undo', 'rollback', 'broken', 'stuck', 'snapshot', 'backup'] },
    ],
    build,
};
