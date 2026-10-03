#!/usr/bin/env -S gjs -m
//
// the-setup — the first-run wizard.
//
// Runs once, the first time somebody logs into Workspace, and writes the choices it
// collects into config.json. Everything it asks is also changeable later in Settings,
// so the wizard exists to give a new user a desktop that already looks like something
// they chose, rather than a default they have to go and fix.
//
// Every answer is applied to the real desktop the moment it is given. The components
// all reload config.json when it changes, so picking a layout rearranges the actual
// bars behind the window rather than describing what they would look like. Choosing
// between things you cannot see is what made the first version of this guesswork.
// Skip, Escape and the window's close button put back whatever was there before.
//
// It writes a marker at $XDG_STATE_HOME/workspace/first-run-done when it finishes or is
// skipped. The session script checks for that marker, so the wizard never appears twice
// unless the marker is deleted.
//
//   gjs -m setup.js            run it
//   gjs -m setup.js --force    run even if the marker exists (for testing)
//   gjs -m setup.js --dry-run  choose everything, write nothing

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const ROOT = GLib.getenv('THESHELL_ROOT') || GLib.build_filenamev([SELF_DIR, '..']);

const argv = ARGV;
const FORCE = argv.includes('--force');
const DRY_RUN = argv.includes('--dry-run');
// Apply the choices given on the command line and exit without showing a window. Used
// to verify what the wizard writes, and usable for scripted or unattended setup.
//   --non-interactive [--preset garden] [--theme dark] [--accent '#9141ac']
//                     [--wallpaper PATH] [--only-primary | --no-only-primary]
// Anything not passed keeps whatever the config already says.
const NON_INTERACTIVE = argv.includes('--non-interactive');

const stateDir = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace']);
const MARKER = GLib.build_filenamev([stateDir, 'first-run-done']);
const configPath = GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);

/**
 * Config keys that belong to the PERSON rather than to the arrangement, and so are
 * carried across a preset. Mirrors the-settings/pages/profiles.js, which does the same
 * for the profile path — a preset applied there and the same preset applied here must
 * not differ in what they keep.
 */
const PERSONAL_KEYS = ['input'];

/**
 * Everything the wizard collects. Seeded from the existing config so a question left
 * untouched stays untouched: writing `theme: auto` over somebody's chosen dark theme
 * because they only came here to change the wallpaper is not a default, it is a bug.
 */
const choice = {
    preset: null,      // a preset file's basename, or null to keep the default layout
    theme: 'auto',     // auto | light | dark
    accent: null,      // '#rrggbb', or null for the shell default
    wallpaper: null,   // absolute path, or null to leave the wallpaper alone
    onlyPrimary: false,
};

/** Parsed JSON, `null` if the file is absent, `undefined` if it exists but is bad. */
function readJson(path) {
    if (!GLib.file_test(path, GLib.FileTest.EXISTS)) return null;
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) return undefined;
        return JSON.parse(new TextDecoder().decode(bytes));
    } catch (e) {
        return undefined;
    }
}

/**
 * Write `text` to `path` without a window where the file is half-written.
 *
 * GLib.file_set_contents writes in place, so a full disk or a crash mid-write leaves a
 * truncated config.json, and the next read treats truncation as "no config" and starts
 * over. Write a sibling temp file and rename: rename is atomic on the same filesystem,
 * so a reader sees either the old file or the new one.
 */
function writeAtomic(path, contents, expect) {
    const tmp = `${path}.tmp-${new Date().getTime()}`;
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
        if (!GLib.file_set_contents(tmp, contents)) return false;
        // Re-checked HERE, immediately before the rename, rather than only before
        // composing. It shrinks the window in which another writer's edit can be lost
        // from "everything this wizard did" down to these two calls. It does not close
        // it: that needs a lock, and every other writer of this file is unlocked too.
        if (expect !== undefined && !sameBytes(readBytes(path), expect)) {
            GLib.unlink(tmp);
            return false;
        }
        if (GLib.rename(tmp, path) !== 0) {
            GLib.unlink(tmp);
            return false;
        }
        return true;
    } catch (e) {
        printerr(`the-setup: could not write ${path}: ${e}`);
        try { GLib.unlink(tmp); } catch (e2) { /* nothing to clean up */ }
        return false;
    }
}

/** A file's exact bytes, or null when it is absent or cannot be read. */
function readBytes(path) {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? bytes : null;
    } catch (e) {
        return null;
    }
}

/** Byte-for-byte equality. Either side may be null, meaning "no file". */
function sameBytes(a, b) {
    if (a === null || b === null) return a === b;
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
        if (a[i] !== b[i]) return false;
    }
    return true;
}

/** Shipped presets, with the name and description they carry. */
function listPresets() {
    const dir = GLib.build_filenamev([ROOT, 'config', 'presets']);
    const out = [];
    try {
        const e = Gio.File.new_for_path(dir).enumerate_children(
            'standard::name', Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = e.next_file(null)) !== null) {
            const name = info.get_name();
            if (!name.endsWith('.json')) continue;
            const data = readJson(GLib.build_filenamev([dir, name]));
            if (!data || !data.config) continue;
            out.push({
                id: name.replace(/\.json$/, ''),
                name: data.name || name,
                description: data.description || '',
                data,
            });
        }
    } catch (e) {
        // No presets shipped. The wizard still works; it just does not offer layouts.
    }
    return out.sort((a, b) => a.name.localeCompare(b.name));
}

/** Wallpapers shipped with the shell, if any were installed. */
function listWallpapers() {
    const dir = GLib.build_filenamev([ROOT, 'config', 'wallpapers']);
    const out = [];
    try {
        const e = Gio.File.new_for_path(dir).enumerate_children(
            'standard::name', Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = e.next_file(null)) !== null) {
            const n = info.get_name();
            if (/\.(png|jpe?g|webp)$/i.test(n)) out.push(GLib.build_filenamev([dir, n]));
        }
    } catch (e) {
        // none installed
    }
    return out.sort();
}

/**
 * The accent palette, read from the same file Settings reads.
 *
 * Shared data rather than a list per app: what you can pick during setup and what you
 * can pick afterwards have to be the same set, and two hand-kept arrays had already
 * drifted to six colours here against nine there. config/ is where the shell already
 * keeps data both apps read, presets included.
 */
const ACCENT_FALLBACK = [
    { name: 'Blue', hex: '#3584e4' }, { name: 'Purple', hex: '#9141ac' },
    { name: 'Green', hex: '#3a944a' }, { name: 'Orange', hex: '#ed5b00' },
];
function listAccents() {
    const data = readJson(GLib.build_filenamev([ROOT, 'config', 'palette.json']));
    const raw = data && Array.isArray(data.accents) ? data.accents : [];
    const clean = raw.filter((a) => a && typeof a.hex === 'string' && /^#[0-9a-fA-F]{6}$/.test(a.hex))
        .map((a) => ({ hex: a.hex, name: typeof a.name === 'string' && a.name ? a.name : a.hex }));
    // A palette that is missing or unreadable must not leave the page with no colours
    // at all; a short built-in list is a worse offer than the real one, not a broken UI.
    return clean.length ? clean : ACCENT_FALLBACK;
}

/**
 * A texture of exactly `w` x `h`, cropped from the centre of `path`.
 *
 * Scaling alone is not enough. A Gtk.Picture reports its paintable's size as its
 * NATURAL size, so an image-shaped texture makes an image-shaped request however the
 * cell around it is configured, and a flow box sizing cells from that put one square
 * thumbnail on a row of its own. Cropping to the cell's shape makes the natural size
 * the shape we actually want — and it is the same centre crop the wallpaper daemon
 * makes when it puts the picture on the screen, so the thumbnail shows the part of the
 * image that will really be visible.
 */
function croppedTexture(path, w, h) {
    // Decode INSIDE twice the target box. Bounded work whatever the source is, and
    // still more pixels than the thumbnail needs, so nothing visible is lost.
    const src = GdkPixbuf.Pixbuf.new_from_file_at_scale(path, w * 2, h * 2, true);
    const sw = Math.max(1, src.get_width());
    const sh = Math.max(1, src.get_height());
    // Scale to COVER, compositing straight into a w x h destination so the intermediate
    // can never be bigger than what we draw. Scaling to cover FIRST and cropping after
    // is the obvious order and the wrong one: covering a 444x250 box with a 10000x10
    // panorama means a 250000px-wide pixbuf on the way to a thumbnail.
    const scale = Math.max(w / sw, h / sh);
    const dest = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, true, 8, w, h);
    dest.fill(0x00000000);
    src.composite(dest, 0, 0, w, h,
                  (w - sw * scale) / 2, (h - sh * scale) / 2,   // centre the overflow
                  scale, scale, GdkPixbuf.InterpType.BILINEAR, 255);
    return Gdk.Texture.new_for_pixbuf(dest);
}

/**
 * The shape of the screen, as a width/height ratio.
 *
 * Wallpaper thumbnails are drawn at this ratio, so each one is a small picture of the
 * desktop it is about to become. Anything else is a lie about what you are choosing:
 * the same image shown in a square and in a sliver are two different crops.
 *
 * "The screen" means the one this window is on. Before the window is on any screen
 * that cannot be known, so building falls back to the largest monitor — the desk's
 * main screen, near enough — and `reshapeCells()` re-shapes the cells once the window
 * has actually been placed. Taking monitor zero instead looked right until it met a
 * three-monitor desk with a portrait panel first in the list, and shaped every
 * thumbnail 9:16.
 */
const DEFAULT_ASPECT = 16 / 9;
function monitorList() {
    try {
        const display = Gdk.Display.get_default();
        const monitors = display ? display.get_monitors() : null;
        const n = monitors ? monitors.get_n_items() : 0;
        const out = [];
        for (let i = 0; i < n; i++) {
            const geo = monitors.get_item(i).get_geometry();
            if (geo && geo.width > 0 && geo.height > 0) out.push(geo);
        }
        return out;
    } catch (e) {
        return [];   // no display, or a backend without monitor geometry
    }
}
function screenAspect() {
    let best = null;
    for (const geo of monitorList()) {
        if (!best || geo.width * geo.height > best.width * best.height) best = geo;
    }
    return best ? best.width / best.height : DEFAULT_ASPECT;
}
/** The ratio of the monitor `widget` is displayed on, or null while it is on none. */
function aspectUnder(widget) {
    try {
        const root = widget ? widget.get_root() : null;
        const surface = root ? root.get_surface() : null;
        const display = Gdk.Display.get_default();
        if (!surface || !display) return null;
        const geo = display.get_monitor_at_surface(surface)?.get_geometry();
        return geo && geo.width > 0 && geo.height > 0 ? geo.width / geo.height : null;
    } catch (e) {
        return null;
    }
}

/**
 * Cells that must stay the shape of the screen, as [frame, width, picture, path], so
 * the ratio can be corrected once the window lands on a monitor.
 */
const aspectCells = [];
/** The ratio thumbnails are currently cropped to. Read by the decode loop. */
let cellAspect = DEFAULT_ASPECT;

function reshapeCells(widget) {
    const r = aspectUnder(widget);
    if (!r || Math.abs(r - cellAspect) < 0.001) return;
    cellAspect = r;
    for (const [cell, w, pic, path] of aspectCells) {
        cell.set_ratio(r);
        cell.set_size_request(w, Math.round(w / r));
        // Re-cropped, not just re-framed. The texture was cut to the shape we guessed
        // before the window had a screen, and letting a differently shaped frame show
        // it would be a crop of a crop.
        if (!pic.get_paintable()) continue;   // not decoded yet; the loop will use the new ratio
        try {
            pic.set_paintable(croppedTexture(path, w * 3, Math.round((w * 3) / r)));
        } catch (e) {
            printerr(`the-setup: could not re-read ${path}: ${e}`);
        }
    }
}

/**
 * The config document the wizard started from, and the answers it implies.
 *
 * Everything is composed from THIS plus the current answers, never from the file on
 * disk, because after the first live write the file on disk is our own output.
 * Composing from a fixed baseline is what makes an answer reversible: switching from
 * one preset to another must not leave the first one's keys behind, and going Back to
 * change an answer must land exactly where answering that way first would have.
 */
let baseline = null;          // parsed document, or null when there was no usable config
let baselineBytes = null;     // the file's exact bytes, or null when there was no file
let baselineExisted = false;  // a config.json was there when the wizard opened
let baselineUnreadable = false; // ...but we could not read it, so we must not touch it
let baselineCorrupt = false;  // it existed, was read, and did not parse
let baselineTaken = false;
/** The exact bytes of our last write, so restore can tell our edit from someone else's. */
let lastWritten = null;

/**
 * Which questions the user actually answered.
 *
 * A preset arrives as a complete arrangement with a theme and an accent of its own.
 * Layering the SEEDED answers back over it would mean picking a preset never really
 * applied one — it would come out wearing the colours of the config it just replaced.
 * Only what somebody actually chose goes on top.
 */
const touched = { theme: false, accent: false, wallpaper: false, onlyPrimary: false };

function takeBaseline() {
    if (baselineTaken) return;
    baselineTaken = true;
    baselineExisted = GLib.file_test(configPath, GLib.FileTest.EXISTS);
    baselineBytes = readBytes(configPath);
    if (baselineExisted && baselineBytes === null) {
        // It is there and we cannot read it: a permissions problem, or a directory
        // where a file should be. We have no copy, so there is nothing to put back if
        // the user skips, and no way to merge what it says. Refuse to touch it at all
        // rather than replace something we could never restore.
        baselineUnreadable = true;
        printerr(`the-setup: ${configPath} exists but could not be read; leaving it alone`);
        return;
    }
    const cfg = readJson(configPath);
    if (cfg === undefined) {
        // It exists and does not parse: a hand edit, or a truncated write. Left on disk
        // exactly as found. The wizard may yet be skipped, and moving somebody's only
        // copy of their settings aside before they have answered a single question is
        // not ours to do. It is preserved beside the config the first time anything is
        // actually written.
        baselineCorrupt = true;
        printerr(`the-setup: ${configPath} did not parse; it is kept alongside the config `
                 + 'if this wizard writes anything');
    }
    baseline = cfg === undefined ? null : cfg;

    // Seed the answers from what is already configured, so the wizard opens showing the
    // truth about this machine. Seeding alone never writes anything: only a question
    // the user touches is layered on in compose().
    const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
    const wp = obj(obj(baseline).wallpaper);
    const shell = obj(obj(baseline).shell);
    const layout = obj(obj(baseline).layout);
    if (wp.theme === 'light' || wp.theme === 'dark' || wp.theme === 'auto') choice.theme = wp.theme;
    if (typeof shell.accent === 'string') choice.accent = shell.accent;
    choice.onlyPrimary = layout.workspacesOnlyOnPrimary === true;
}

/**
 * The config document the current answers describe.
 *
 * A preset REPLACES the document, exactly as applying one from Settings does, so the
 * layout arrives whole rather than merged into whatever was there. Only the questions
 * the user answered are then layered on top.
 *
 * Returns null if the chosen preset has gone missing since it was listed.
 */
function compose() {
    takeBaseline();
    const preset = choice.preset ? listPresets().find((p) => p.id === choice.preset) : null;
    if (choice.preset && !preset) {
        printerr(`the-setup: no preset named '${choice.preset}'`);
        return null;
    }
    let cfg = preset
        ? JSON.parse(JSON.stringify(preset.data.config))
        : (baseline ? JSON.parse(JSON.stringify(baseline)) : null);
    if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) cfg = { version: 1 };

    // Settings that belong to the PERSON, not to the arrangement, survive a preset.
    // A preset replaces the document by design — that is what makes it a preset — but
    // pointer speed and friends were never part of the arrangement, and Settings' own
    // preset path already carries them across. Dropping them here would mean the wizard
    // silently undid a keyboard or touchpad preference that was set deliberately, which
    // is not a choice anybody made in this window.
    if (preset && baseline) {
        for (const key of PERSONAL_KEYS) {
            if (baseline[key] !== undefined) cfg[key] = baseline[key];
        }
    }

    /** The named sub-object, created empty if the document has no usable one. */
    const sub = (key) => {
        const v = cfg[key];
        cfg[key] = v && typeof v === 'object' && !Array.isArray(v) ? v : {};
        return cfg[key];
    };
    if (touched.theme) sub('wallpaper').theme = choice.theme;
    if (touched.wallpaper && choice.wallpaper) {
        const wp = sub('wallpaper');
        wp.default = choice.wallpaper;
        wp.source = 'image';
        // The user picked this image here, so it is theirs: applying a profile later
        // must not replace it (see the-settings/pages/profiles.js).
        delete wp.from_profile;
    }
    if (touched.accent && choice.accent) sub('shell').accent = choice.accent;
    if (touched.onlyPrimary) sub('layout').workspacesOnlyOnPrimary = choice.onlyPrimary;

    return cfg;
}

/**
 * Adopt what is on disk now as the document we build on.
 *
 * Called when config.json turns out to have changed underneath us. Their version
 * becomes the baseline, so answers layered on top keep their keys and Skip restores to
 * their version rather than to a state that is two writers out of date.
 *
 * This cannot save their keys when a PRESET is selected: a preset replaces the whole
 * document by definition, here exactly as in Settings. What it still gets right is
 * Skip, which now puts back what they wrote rather than what was there before them.
 */
function rebaseline() {
    baselineBytes = readBytes(configPath);
    baselineExisted = GLib.file_test(configPath, GLib.FileTest.EXISTS);
    // Checked here as well as in takeBaseline: a config can become unreadable WHILE the
    // wizard is open (permissions changed, the file replaced by a directory), and
    // adopting it as a baseline of "no bytes" would make it look absent — replaceable
    // without a backup, by a wizard that has no copy of it.
    baselineUnreadable = baselineExisted && baselineBytes === null;
    const cfg = readJson(configPath);
    baselineCorrupt = cfg === undefined;
    baseline = cfg === undefined ? null : cfg;
    lastWritten = null;   // nothing of OURS is on disk any more
}

/**
 * Keep an unreadable config next to the real one, under a name that is not already
 * taken. A fixed `.bad` would overwrite the copy kept by an earlier run — which is
 * exactly the file somebody would be reaching for.
 *
 * Returns true only if the original is now safely stored somewhere.
 */
function preserveCorrupt() {
    for (let i = 0; i < 100; i++) {
        const path = i === 0 ? `${configPath}.bad` : `${configPath}.bad.${i}`;
        let stream;
        try {
            // create(), not "test then write": it fails outright if the name is taken
            // rather than truncating, so two runs racing for the same name cannot both
            // decide they own it and one of them silently win.
            stream = Gio.File.new_for_path(path).create(Gio.FileCreateFlags.NONE, null);
        } catch (e) {
            continue;   // taken, or not creatable here; try the next name
        }
        try {
            stream.write_all(baselineBytes, null);
            stream.close(null);
        } catch (e) {
            printerr(`the-setup: could not write ${path}: ${e}`);
            try { stream.close(null); } catch (e2) { /* already closed */ }
            return false;
        }
        printerr(`the-setup: kept the unreadable config at ${path}`);
        return true;
    }
    printerr('the-setup: could not find a free name to keep the unreadable config');
    return false;
}

/** Write the collected choices. */
function apply() {
    if (DRY_RUN) {
        print(`dry run, would write: ${JSON.stringify(choice)}`);
        return true;
    }
    takeBaseline();
    if (baselineUnreadable) return false;

    // Somebody else may have written config.json while the wizard was open: Settings,
    // the bar's in-place editor, a hand edit, or a component seeding a default config
    // on a machine that had none. What we expect to find is our own last write, or —
    // before we have written anything — the file exactly as we found it.
    //
    // Adopt rather than refuse. Refusing looks safe and is not: on a first run a
    // component can create config.json a moment after the wizard reads for it, and a
    // wizard that then declines to write anything for the rest of its life fails
    // silently at the one job it has.
    const expected = lastWritten === null ? baselineBytes : lastWritten;
    if (!sameBytes(readBytes(configPath), expected)) {
        printerr('the-setup: config.json changed while the wizard was open; building on that version');
        rebaseline();
        if (baselineUnreadable) {
            printerr(`the-setup: ${configPath} can no longer be read; leaving it alone`);
            return false;
        }
    }

    const cfg = compose();
    if (!cfg) return false;

    // The original goes somewhere safe BEFORE it is replaced, and if it cannot be kept
    // then it is not replaced at all: losing an unreadable config is still losing the
    // only copy of somebody's settings.
    if (baselineCorrupt && baselineBytes !== null && !preserveCorrupt()) {
        printerr('the-setup: refusing to replace a config that could not be backed up');
        return false;
    }
    const bytes = new TextEncoder().encode(`${JSON.stringify(cfg, null, 2)}\n`);
    if (!writeAtomic(configPath, bytes, lastWritten === null ? baselineBytes : lastWritten)) {
        return false;
    }
    lastWritten = bytes;
    return true;
}

/**
 * Show the current answers on the real desktop, now.
 *
 * Every component reloads config.json when it changes, so this is not a mock-up of the
 * layout, it IS the layout: the bars behind the window rearrange, the accent moves, the
 * wallpaper changes. That is the whole point — you cannot choose between arrangements
 * you have never seen.
 *
 * Coalesced on a short timer, because arrowing down the preset list would otherwise
 * rewrite the config and restart every bar on the machine once per row.
 */
const PREVIEW_DEBOUNCE_MS = 220;
let previewId = 0;
function preview() {
    if (DRY_RUN || NON_INTERACTIVE) return;
    if (previewId) GLib.source_remove(previewId);
    previewId = GLib.timeout_add(GLib.PRIORITY_DEFAULT_IDLE, PREVIEW_DEBOUNCE_MS, () => {
        previewId = 0;
        apply();
        return GLib.SOURCE_REMOVE;
    });
}

/** The thumbnail decode loop, so closing the wizard can stop it mid-way. */
let thumbIdle = 0;
function stopThumbnails() {
    if (!thumbIdle) return;
    GLib.source_remove(thumbIdle);
    thumbIdle = 0;
}

/** Drop a queued preview, so it cannot fire after the wizard has stopped caring. */
function cancelPreview() {
    if (!previewId) return;
    GLib.source_remove(previewId);
    previewId = 0;
}

/**
 * Put back whatever was there before the wizard opened.
 *
 * Skipping has to undo the previews, or "Skip" would quietly mean "keep whichever row
 * the selection happened to be resting on" — the opposite of what the button says.
 *
 * Only ever undoes OUR OWN edit. If config.json no longer holds exactly the bytes we
 * last wrote, something else has changed it since and that newer state wins; reverting
 * it would destroy work this wizard has no claim on.
 */
function restore() {
    // Cancelled FIRST and unconditionally. A preview queued inside the debounce window
    // has not written yet, so `lastWritten` is still null and the early return below
    // would leave the timer armed to write the very choices being discarded.
    cancelPreview();
    if (DRY_RUN || lastWritten === null) return;   // nothing of ours is on disk
    if (!sameBytes(readBytes(configPath), lastWritten)) {
        printerr('the-setup: config.json changed since the preview; leaving it as it is');
        return;
    }
    if (!baselineExisted) {
        // There was no config before the wizard ran, so "before" means no file. Keyed
        // on EXISTENCE, not on having bytes: an unreadable file has no bytes either,
        // and deleting one of those would be destroying what we failed to read.
        //
        // Re-read once more right before unlinking. There is no compare-and-delete on
        // a POSIX filesystem, so this narrows the window in which somebody else's new
        // config could be removed instead of ours; it does not close it. See the note
        // on writeAtomic: every writer of this file shares that limitation.
        if (!sameBytes(readBytes(configPath), lastWritten)) return;
        try {
            Gio.File.new_for_path(configPath).delete(null);
        } catch (e) { /* already gone */ }
        return;
    }
    if (baselineBytes === null) return;   // nothing to put back; leave it alone
    // Byte for byte, which also puts back a config that never parsed.
    writeAtomic(configPath, baselineBytes, lastWritten);
}

function markDone() {
    if (DRY_RUN) return;
    try {
        // 0700: the state directory also holds the private session log.
        // mkdir_with_parents keeps the mode of a directory that already exists, so
        // an older install's 0755 is set to 0700 here. The marker itself is not
        // private, so a failed chmod does not stop it from being written.
        GLib.mkdir_with_parents(stateDir, 0o700);
        GLib.chmod(stateDir, 0o700);
        GLib.file_set_contents(MARKER, `${GLib.DateTime.new_now_local().format('%FT%T')}\n`);
    } catch (e) {
        // If the marker cannot be written the wizard reappears next login. Annoying,
        // but better than silently skipping setup on a machine where state is unwritable.
        printerr(`the-setup: could not write the marker: ${e}`);
    }
}

// --- pages ------------------------------------------------------------------------

const heading = (text, sub) => {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
    const h = new Gtk.Label({ label: text, xalign: 0 });
    h.add_css_class('title-1');
    box.append(h);
    if (sub) {
        const s = new Gtk.Label({ label: sub, xalign: 0, wrap: true });
        s.add_css_class('dim-label');
        box.append(s);
    }
    return box;
};

const pageBox = () => new Gtk.Box({
    orientation: Gtk.Orientation.VERTICAL, spacing: 18,
    margin_top: 32, margin_bottom: 24, margin_start: 32, margin_end: 32,
});

function pageWelcome() {
    const b = pageBox();
    b.append(heading('Welcome to Workspace',
        'Four questions, then you are done. Everything here can be changed later in Settings.'));
    const note = new Gtk.Label({
        label: 'This desktop is young. If something breaks, the log at\n' +
               '~/.local/state/workspace/session.log is what makes it fixable.',
        xalign: 0, wrap: true,
    });
    note.add_css_class('dim-label');
    b.append(note);
    return b;
}

function pageLayout(presets) {
    const b = pageBox();
    b.append(heading('Pick a layout',
        'Each one is a complete arrangement of bars and docks. You can switch between them at any time.'));
    const list = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.SINGLE });
    list.add_css_class('boxed-list');

    const keep = new Gtk.ListBoxRow();
    const keepBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2,
                                  margin_top: 10, margin_bottom: 10,
                                  margin_start: 12, margin_end: 12 });
    // On a machine that already has a config, "the default" is not what keeping it
    // means, and calling it that would make Keep sound like a reset.
    const hasConfig = GLib.file_test(configPath, GLib.FileTest.EXISTS);
    keepBox.append(new Gtk.Label({
        label: hasConfig ? 'Keep what I have' : 'Keep the default', xalign: 0 }));
    const keepSub = new Gtk.Label({
        label: hasConfig ? 'Leave the bars and docks exactly as they are.'
                         : 'A top bar and a dock.', xalign: 0 });
    keepSub.add_css_class('dim-label');
    keepBox.append(keepSub);
    keep.set_child(keepBox);
    keep._presetId = null;
    list.append(keep);

    for (const p of presets) {
        const row = new Gtk.ListBoxRow();
        const rb = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2,
                                 margin_top: 10, margin_bottom: 10,
                                 margin_start: 12, margin_end: 12 });
        rb.append(new Gtk.Label({ label: p.name, xalign: 0 }));
        const d = new Gtk.Label({ label: p.description, xalign: 0, wrap: true });
        d.add_css_class('dim-label');
        rb.append(d);
        row.set_child(rb);
        row._presetId = p.id;
        list.append(row);
    }
    list.select_row(keep);
    // Selected AFTER the initial select_row above, so building the page does not
    // count as an answer and rewrite the config before the user has chosen anything.
    list.connect('row-selected', (_l, row) => {
        if (!row) return;
        choice.preset = row._presetId;
        preview();
    });
    const scroll = new Gtk.ScrolledWindow({ vexpand: true });
    scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    scroll.set_child(list);
    b.append(scroll);
    return b;
}

function pageAppearance() {
    const b = pageBox();
    b.append(heading('Appearance', 'Light or dark, and a colour for the parts that highlight.'));

    const themeRow = new Gtk.Box({ spacing: 8 });
    themeRow.append(new Gtk.Label({ label: 'Theme', xalign: 0, hexpand: true }));
    const auto = new Gtk.ToggleButton({ label: 'Auto' });
    const light = new Gtk.ToggleButton({ label: 'Light', group: auto });
    const dark = new Gtk.ToggleButton({ label: 'Dark', group: auto });
    const group = new Gtk.Box({ spacing: 0 });
    group.add_css_class('linked');
    const themeButtons = [[auto, 'auto'], [light, 'light'], [dark, 'dark']];
    // State first, handlers second, throughout this page. set_active() emits `toggled`
    // like a click does, so wiring the handler first would make merely BUILDING the
    // page look like an answer and write it straight to the live desktop.
    for (const [btn, val] of themeButtons) {
        btn.set_active(choice.theme === val);
        group.append(btn);
    }
    for (const [btn, val] of themeButtons) {
        btn.connect('toggled', () => {
            if (!btn.get_active()) return;
            choice.theme = val;
            touched.theme = true;
            preview();
        });
    }
    themeRow.append(group);
    b.append(themeRow);

    const accentRow = new Gtk.Box({ spacing: 8 });
    accentRow.append(new Gtk.Label({ label: 'Accent', xalign: 0, hexpand: true }));
    const swatches = new Gtk.Box({ spacing: 6 });
    // The same palette Settings offers, from the same file. Swatches rather than a
    // colour picker: at first run the point is to get somewhere good in one click, not
    // to match a hex value, and every one of these is also in Settings afterwards.
    const accents = listAccents();
    let first = null;
    const swatchButtons = [];
    for (const { hex, name } of accents) {
        // Grouped via set_group, not the initializer: on the first pass there is no
        // group yet, and GJS rejects an `undefined` property value outright rather
        // than treating it as "unset" — which crashed the whole wizard.
        const btn = new Gtk.ToggleButton();
        if (first) btn.set_group(first);
        else first = btn;
        const sw = new Gtk.DrawingArea({ width_request: 26, height_request: 26 });
        sw.set_draw_func((_a, cr, w, h) => {
            const r = parseInt(hex.slice(1, 3), 16) / 255;
            const g = parseInt(hex.slice(3, 5), 16) / 255;
            const bl = parseInt(hex.slice(5, 7), 16) / 255;
            cr.setSourceRGB(r, g, bl);
            cr.arc(w / 2, h / 2, Math.min(w, h) / 2 - 1, 0, 2 * Math.PI);
            cr.fill();
        });
        btn.set_child(sw);
        btn.set_tooltip_text(name);
        swatches.append(btn);
        swatchButtons.push([btn, hex]);
    }
    // A configured accent that is not in the palette (hand-edited, or from a preset)
    // simply leaves every swatch unselected, which is the honest picture: none of
    // these is the colour in use.
    for (const [btn, hex] of swatchButtons) {
        if (choice.accent && hex.toLowerCase() === choice.accent.toLowerCase()) btn.set_active(true);
    }
    for (const [btn, hex] of swatchButtons) {
        btn.connect('toggled', () => {
            if (!btn.get_active()) return;
            choice.accent = hex;
            touched.accent = true;
            preview();
        });
    }
    accentRow.append(swatches);
    b.append(accentRow);
    return b;
}

function pageWallpaper(wallpapers) {
    const b = pageBox();
    b.append(heading('Wallpaper',
        wallpapers.length
            ? 'Pick one now, or keep what is there and choose your own later.'
            : 'No wallpapers are installed with the shell yet. You can set one in Settings.'));
    if (!wallpapers.length) return b;

    const flow = new Gtk.FlowBox({
        selection_mode: Gtk.SelectionMode.SINGLE,
        max_children_per_line: 4, row_spacing: 8, column_spacing: 8, homogeneous: true,
    });
    cellAspect = screenAspect();
    const CELL_W = 168;
    const pending = [];
    for (const path of wallpapers) {
        const btn = new Gtk.FlowBoxChild();
        const pic = new Gtk.Picture({ content_fit: Gtk.ContentFit.COVER });
        pic.add_css_class('wp-thumb');
        // An AspectFrame, not a size request. A size request is a MINIMUM and says
        // nothing about the NATURAL size, so the flow box sized cells from the picture's
        // natural size — the full 2560x1440 of the image — and then stretched each
        // thumbnail across the row while its height stayed at the minimum. That is the
        // sliver. obey_child:false makes the frame allocate its CHILD at this ratio and
        // centre it there, so the picture is the shape of the screen at every window
        // size. (The frame takes whatever shape the flow box hands it; the picture
        // inside is the guarantee, and the picture is what you see.)
        const cell = new Gtk.AspectFrame({ ratio: cellAspect, obey_child: false, child: pic });
        cell.set_size_request(CELL_W, Math.round(CELL_W / cellAspect));
        aspectCells.push([cell, CELL_W, pic, path]);
        btn.set_child(cell);
        btn._path = path;
        flow.append(btn);
        pending.push([pic, path]);
    }
    // Decode a few per idle tick. Ten full-size photographs decoded in one pass is most
    // of a second with the window already on screen and not yet drawing. The cells are
    // built at their final size above, so the grid does not reflow as pictures land.
    //
    // The source id is kept so closing the wizard can drop it. "The window is the
    // process, so it can never run again" was an assumption about shutdown ordering,
    // and the cost of not relying on it is one variable.
    {
        const step = () => {
            for (let i = 0; i < 3 && pending.length; i++) {
                const [pic, path] = pending.shift();
                try {
                    // 3x, not 2x: a cell is allocated the row width divided by however
                    // many fit, which is comfortably more than CELL_W, and a 2x texture
                    // was already being upscaled.
                    // cellAspect, read at decode time: a reshape may have corrected it
                    // since the cells were built.
                    pic.set_paintable(
                        croppedTexture(path, CELL_W * 3, Math.round((CELL_W * 3) / cellAspect)));
                } catch (e) {
                    // Undecodable: leave the cell empty rather than drop it, so the
                    // grid still lines up and the file is still selectable.
                    printerr(`the-setup: could not read ${path}: ${e}`);
                }
            }
            if (!pending.length) thumbIdle = 0;
            return pending.length ? GLib.SOURCE_CONTINUE : GLib.SOURCE_REMOVE;
        };
        thumbIdle = GLib.idle_add(GLib.PRIORITY_LOW, step);
    }
    flow.connect('selected-children-changed', () => {
        const sel = flow.get_selected_children();
        choice.wallpaper = sel.length ? sel[0]._path : null;
        touched.wallpaper = true;
        preview();
    });
    const scroll = new Gtk.ScrolledWindow({ vexpand: true });
    scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    scroll.set_child(flow);
    b.append(scroll);
    return b;
}

function pageBehaviour() {
    const b = pageBox();
    b.append(heading('Screens', 'Only asked because it is hard to discover later.'));
    const row = new Gtk.Box({ spacing: 12 });
    const labels = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2, hexpand: true });
    labels.append(new Gtk.Label({ label: 'Workspaces on the main screen only', xalign: 0 }));
    const sub = new Gtk.Label({
        label: 'Switching workspace changes the main screen and leaves the others alone. ' +
               'Useful when a side monitor holds something you always want in view.',
        xalign: 0, wrap: true,
    });
    sub.add_css_class('dim-label');
    labels.append(sub);
    row.append(labels);
    const sw = new Gtk.Switch({ valign: Gtk.Align.CENTER });
    // Seeded before the handler is connected, so showing the current setting is not
    // mistaken for changing it.
    sw.set_active(choice.onlyPrimary);
    sw.connect('notify::active', () => {
        choice.onlyPrimary = sw.get_active();
        touched.onlyPrimary = true;
        preview();
    });
    row.append(sw);
    b.append(row);
    return b;
}

function pageDone() {
    const b = pageBox();
    b.append(heading('Ready',
        'This is already what you are looking at. Finish keeps it; closing this window ' +
        'puts back what was there before.'));
    const summary = new Gtk.Label({ xalign: 0, wrap: true });
    summary.add_css_class('dim-label');
    b.append(summary);
    b._refresh = () => {
        const preset = choice.preset ? choice.preset : 'the default layout';
        const wp = choice.wallpaper ? GLib.path_get_basename(choice.wallpaper) : 'unchanged';
        summary.set_label(
            `Layout: ${preset}\nTheme: ${choice.theme}\nAccent: ${choice.accent || 'default'}\n` +
            `Wallpaper: ${wp}\nWorkspaces on main screen only: ${choice.onlyPrimary ? 'yes' : 'no'}`);
    };
    return b;
}

// --- shell ------------------------------------------------------------------------

if (NON_INTERACTIVE) {
    const arg = (name, dflt) => {
        const i = argv.indexOf(name);
        return i >= 0 && argv[i + 1] !== undefined ? argv[i + 1] : dflt;
    };
    // Seed from the existing config first, so a flag that is not passed leaves that
    // setting as it was instead of resetting it to a default nobody asked for.
    takeBaseline();
    choice.preset = arg('--preset', null);
    choice.theme = arg('--theme', choice.theme);
    choice.accent = arg('--accent', choice.accent);
    choice.wallpaper = arg('--wallpaper', null);
    if (argv.includes('--only-primary')) choice.onlyPrimary = true;
    else if (argv.includes('--no-only-primary')) choice.onlyPrimary = false;
    // Passing a flag is answering that question; not passing it leaves the setting
    // alone, and leaves a chosen preset's own value in place.
    touched.theme = argv.includes('--theme');
    touched.accent = argv.includes('--accent');
    touched.wallpaper = argv.includes('--wallpaper');
    touched.onlyPrimary = argv.includes('--only-primary') || argv.includes('--no-only-primary');
    const ok = apply();
    if (ok) markDone();
    print(`the-setup: ${ok ? 'applied' : 'failed'} ${JSON.stringify(choice)}`);
} else if (!FORCE && !DRY_RUN && GLib.file_test(MARKER, GLib.FileTest.EXISTS)) {
    print('the-setup: already run, nothing to do');
} else if (!FORCE && !DRY_RUN && GLib.file_test(configPath, GLib.FileTest.EXISTS)) {
    // A config already here means this is not a first run, whatever the marker says —
    // the marker is new, so every existing install arrives without one. Showing the
    // wizard to those people is not just noise: choosing a preset REPLACES the config
    // wholesale, so a desktop someone has already tuned would be thrown away by a
    // dialog they never asked for. Record that setup is done and stay out of the way.
    // `--force` still brings it up for anyone who wants to run through it.
    markDone();
    print('the-setup: a config already exists, treating setup as done');
} else {
    const app = new Gtk.Application({
        application_id: 'org.theshell.Setup',
        flags: Gio.ApplicationFlags.NON_UNIQUE,
    });

    app.connect('activate', () => {
        // Before any page exists: the pages show the current settings as their starting
        // state, and the baseline is what Skip has to put back.
        takeBaseline();

        const win = new Gtk.ApplicationWindow({
            application: app, title: 'Set up Workspace',
            default_width: 760, default_height: 560,
        });

        const stack = new Gtk.Stack({
            transition_type: Gtk.StackTransitionType.SLIDE_LEFT_RIGHT,
            transition_duration: 160, hexpand: true, vexpand: true,
        });
        const done = pageDone();
        const pages = [
            ['welcome', pageWelcome()],
            ['layout', pageLayout(listPresets())],
            ['appearance', pageAppearance()],
            ['wallpaper', pageWallpaper(listWallpapers())],
            ['screens', pageBehaviour()],
            ['done', done],
        ];
        for (const [name, w] of pages) stack.add_named(w, name);

        let index = 0;
        const back = new Gtk.Button({ label: 'Back' });
        const next = new Gtk.Button({ label: 'Next' });
        next.add_css_class('suggested-action');
        const skip = new Gtk.Button({ label: 'Skip' });
        skip.add_css_class('flat');

        const sync = () => {
            stack.set_visible_child_name(pages[index][0]);
            back.set_sensitive(index > 0);
            const last = index === pages.length - 1;
            next.set_label(last ? 'Finish' : 'Next');
            skip.set_visible(!last);
            if (last && done._refresh) done._refresh();
        };
        // Every way out of the wizard lands here exactly once. `keep` is true only for
        // Finish; everything else undoes the previews. The guard matters because
        // win.close() itself fires close-request, so without it Finish would apply the
        // choices and then immediately revert them.
        let settled = false;
        const settle = (keep) => {
            if (settled) return;
            settled = true;
            // Even on Finish: the final write has already happened by the time we get
            // here, and letting a queued timer fire after it would write again over
            // whatever the session has done since.
            cancelPreview();
            stopThumbnails();
            if (!keep) restore();
            // Skipping still writes the marker: a user who dismissed the wizard has
            // answered the only question that matters, and being asked again at every
            // login would be a worse answer than none.
            markDone();
        };

        back.connect('clicked', () => { index = Math.max(0, index - 1); sync(); });
        next.connect('clicked', () => {
            if (index < pages.length - 1) { index++; sync(); return; }
            if (!apply()) {
                // Do NOT mark it done: the choices were not saved, and silently
                // never asking again would lose them for good.
                const d = new Gtk.AlertDialog({
                    message: 'Could not save your choices',
                    detail: `Writing ${configPath} failed. Check permissions and free ` +
                            'space. Setup will run again next time you log in.',
                });
                d.show(win);
                return;
            }
            settle(true);
            win.close();
        });
        skip.connect('clicked', () => { settle(false); win.close(); });

        const bar = new Gtk.Box({ spacing: 8, margin_top: 12, margin_bottom: 16,
                                  margin_start: 32, margin_end: 32 });
        bar.append(skip);
        bar.append(new Gtk.Box({ hexpand: true }));
        bar.append(back);
        bar.append(next);

        const root = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        root.append(stack);
        root.append(bar);
        win.set_child(root);
        // Until the window is mapped there is no screen to be the shape of, so the
        // thumbnails are built against the largest monitor and corrected here.
        win.connect('map', () => reshapeCells(win));

        const keys = new Gtk.EventControllerKey();
        keys.connect('key-pressed', (_c, keyval) => {
            if (keyval === Gdk.KEY_Escape) { settle(false); win.close(); return true; }
            return false;
        });
        win.add_controller(keys);

        // The titlebar close bypasses both Skip and Escape. Treat it as a skip, or the
        // wizard reappears at every single login.
        win.connect('close-request', () => {
            settle(false);
            return false;
        });

        sync();
        win.present();
    });

    app.run([]);
}
