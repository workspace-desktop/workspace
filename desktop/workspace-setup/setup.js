#!/usr/bin/env -S gjs -m
//
// workspace-setup — the first-run wizard.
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
// The default config that the first login copies does not count as a setup of one's
// own, so a new user gets the wizard. The last page saves; everything after it keeps.
//
// It writes a marker at $XDG_STATE_HOME/workspace/first-run-done when it finishes or is
// skipped. The session script checks for that marker, so the wizard never appears twice
// unless the marker is deleted.
//
// While a preview is on the desktop, what was there before is also in setup-undo.json
// beside the marker. A logout or a crash ends the wizard without a word, and the next
// login then starts it to put that back.
//
//   gjs -m setup.js            run it
//   gjs -m setup.js --force    run even if the marker exists (for testing)
//   gjs -m setup.js --dry-run  choose everything, write nothing

import Cairo from 'cairo';
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';
import { DEFAULT_ACCENT } from '../workspace-theme/accent.js';
import { holdClicks } from '../workspace-theme/clicks.js';
import { changeLook, switchStyle } from '../workspace-theme/style-switch.js';
import { resolveConfigPath, settingsTarget, userConfigPath, writeNext } from '../workspace-theme/config-path.js';
import { installUserTheme } from '../workspace-theme/theme.js';
import { packLabels, showsPlain, themePaintsDesktop, unpickedPictures, wallpaperPacks } from '../workspace-theme/wallpapers.js';
import { labOn } from '../workspace-settings/lib/labs.js';
import { segmentedControl } from '../workspace-settings/lib/widgets.js';
import { modePick, plainDesktop, themedPair, withPick } from '../workspace-settings/lib/mode-pick.js';
import { agentConfig } from '../workspace-assistant/config.js';
import { composeAnswers, layoutPicture, runnersOn } from './answers.js';
import { workspaceModes } from '../workspace-theme/profile-layout.js';

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const ROOT = GLib.getenv('WORKSPACE_ROOT') || GLib.build_filenamev([SELF_DIR, '..']);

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
const UNDO = GLib.build_filenamev([stateDir, 'setup-undo.json']);
let configPath = userConfigPath();
const themePath = GLib.getenv('WORKSPACE_THEME') || GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'theme.css']);

/**
 * Everything the wizard collects. Seeded from the existing config so a question left
 * untouched stays untouched: writing `theme: auto` over somebody's chosen dark theme
 * because they only came here to change the wallpaper is not a default, it is a bug.
 */
const choice = {
    preset: null,      // a preset file's basename, or null to keep the default layout
    theme: null,       // light | dark, or null to leave the style alone
    accent: null,      // '#rrggbb', or null for the shell default
    wallpaper: null,   // { light, dark } as absolute paths, both null for no picture, or null to leave it alone
    onlyPrimary: false,
    magicCursor: false,
    agentWorkspaces: false,
    gamepad: false,
    runners: false,
    scratch: false,    // not a setting: the last page offers the page that makes one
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
 * so a reader sees either the old file or the new one. A link is written through, and
 * one that leads nowhere is left alone.
 */
function writeAtomic(path, contents, expect) {
    const dest = settingsTarget(path);
    if (dest === null) {
        printerr(`workspace-setup: the links at ${path} lead nowhere; not writing`);
        return false;
    }
    const tmp = `${dest}.tmp-${new Date().getTime()}`;
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(dest), 0o755);
        writeNext(tmp, dest, contents);
        // Re-checked HERE, immediately before the rename, rather than only before
        // composing. It shrinks the window in which another writer's edit can be lost
        // from "everything this wizard did" down to these two calls. It does not close
        // it: that needs a lock, and every other writer of this file is unlocked too.
        if (expect !== undefined && !sameBytes(readBytes(path), expect)) {
            GLib.unlink(tmp);
            return false;
        }
        if (GLib.rename(tmp, dest) !== 0) {
            GLib.unlink(tmp);
            return false;
        }
        return true;
    } catch (e) {
        printerr(`workspace-setup: could not write ${path}: ${e}`);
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

/** The same for theme.css, which every shipped layout brings along. */
let themeBefore = null;
let themeWritten = null;
let themeLocked = false;   // it exists and cannot be read, so it is not ours to replace

/** Where both files were behind their links. A link that points elsewhere now leads to a file that is not ours. */
let configAt = null;
let themeAt = null;
const sameConfig = (bytes) => settingsTarget(configPath) === configAt && sameBytes(readBytes(configPath), bytes);
const sameTheme = (bytes) => settingsTarget(themePath) === themeAt && sameBytes(readBytes(themePath), bytes);
let corruptKept = false;   // a copy of a config that did not parse is on disk

const to64 = (bytes) => (bytes === null ? null : GLib.base64_encode(bytes));
const from64 = (text) => (typeof text === 'string' ? GLib.base64_decode(text) : null);

/**
 * Note on disk what restore() and restoreStyle() need, before a write. `next` is what
 * that write will leave behind. False means there is no note, so nothing may be written.
 */
function keepUndo(next = {}) {
    if (NON_INTERACTIVE) return true;
    try {
        GLib.mkdir_with_parents(stateDir, 0o700);
    } catch (e) { /* the write below says so */ }
    return writeAtomic(UNDO, JSON.stringify({
        pid: new Gio.Credentials().get_unix_pid(),
        config: { at: configAt, existed: baselineExisted, before: to64(baselineBytes), ours: [to64(lastWritten), to64(next.config ?? null)] },
        theme: { at: themeAt, before: to64(themeBefore), ours: [to64(themeWritten), to64(next.theme ?? null)] },
        style: styleBefore && { ...styleBefore, ours: styleWritten },
    }));
}

function dropUndo() {
    if (!DRY_RUN) GLib.unlink(UNDO);
}

/**
 * Put back what a wizard that ended in the middle of a preview left behind. False when
 * that failed. The note stays then, and a new wizard would write over it.
 */
async function undoLeftover() {
    const undo = readJson(UNDO);
    if (!(undo?.config instanceof Object) || !undo.theme) {
        // A note that cannot be read helps nobody, and the session starts the setup as long as there is one.
        dropUndo();
        return true;
    }
    // Another wizard that is open now still needs it.
    const [, line] = (() => {
        try { return GLib.file_get_contents(`/proc/${Number(undo.pid)}/cmdline`); } catch (e) { return [false, null]; }
    })();
    // After a restart of the computer this process can have the number in the note.
    const other = Number(undo.pid) !== new Gio.Credentials().get_unix_pid();
    if (other && line && new TextDecoder().decode(line).includes('setup.js')) return true;
    // What the wizard last wrote there, or null when the file is as it was before.
    const mine = (list, path, before) => {
        const now = readBytes(path);
        if (sameBytes(now, before)) return null;
        const all = (Array.isArray(list) ? list : []).map(from64).filter((b) => b !== null);
        return all.find((b) => sameBytes(b, now)) ?? all[0] ?? null;
    };
    // A note of an older version does not say where the files were. That version always
    // wrote the user's own config.json, also with $WORKSPACE_CONFIG.
    const old = !('at' in undo.config);
    if (old) configPath = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']);
    configAt = old ? settingsTarget(configPath) : undo.config.at;
    themeAt = old ? settingsTarget(themePath) : undo.theme.at;
    baselineExisted = undo.config.existed === true;
    baselineBytes = from64(undo.config.before);
    lastWritten = mine(undo.config.ours, configPath, baselineBytes);
    themeBefore = from64(undo.theme.before);
    themeWritten = mine(undo.theme.ours, themePath, themeBefore);
    if (iface && typeof undo.style?.value === 'string') {
        styleBefore = { value: undo.style.value, own: undo.style.own === true };
        styleWritten = undo.style.ours ?? null;
    }
    printerr('workspace-setup: the last run ended before it was finished; putting the settings back');
    const files = restore();
    configPath = userConfigPath();
    if (!await restoreStyle() || !files) return false;
    dropUndo();
    baselineBytes = lastWritten = themeBefore = themeWritten = styleBefore = styleWritten = null;
    baselineExisted = false;
    return true;
}

function takeTheme() {
    themeAt = settingsTarget(themePath);
    themeBefore = readBytes(themePath);
    themeWritten = null;
    themeLocked = themeBefore === null && GLib.file_test(themePath, GLib.FileTest.EXISTS);
}

/** Is the config the copy of the default that the first login makes? */
function isDefaultConfig() {
    const bytes = readBytes(configPath);
    return bytes === null ? !GLib.file_test(configPath, GLib.FileTest.EXISTS)
        : sameBytes(bytes, readBytes(GLib.build_filenamev([ROOT, 'config', 'config.default.json'])));
}

/**
 * Which questions the user actually answered.
 *
 * A preset arrives as a complete arrangement with a theme and an accent of its own.
 * Layering the SEEDED answers back over it would mean picking a preset never really
 * applied one — it would come out wearing the colours of the config it just replaced.
 * Only what somebody actually chose goes on top.
 */
const touched = { theme: false, accent: false, wallpaper: false, onlyPrimary: false,
                  magicCursor: false, agentWorkspaces: false, gamepad: false, runners: false };

/** What the shell runs on without a config.json of the user, as Settings starts from it too. */
function configInUse() {
    const path = resolveConfigPath();
    return path === null ? null : readJson(path) ?? null;
}

function takeBaseline() {
    if (baselineTaken) return;
    baselineTaken = true;
    configAt = settingsTarget(configPath);
    baselineExisted = GLib.file_test(configPath, GLib.FileTest.EXISTS);
    baselineBytes = readBytes(configPath);
    takeTheme();
    if (baselineExisted && baselineBytes === null) {
        // It is there and we cannot read it: a permissions problem, or a directory
        // where a file should be. We have no copy, so there is nothing to put back if
        // the user skips, and no way to merge what it says. Refuse to touch it at all
        // rather than replace something we could never restore.
        baselineUnreadable = true;
        printerr(`workspace-setup: ${configPath} exists but could not be read; leaving it alone`);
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
        printerr(`workspace-setup: ${configPath} did not parse; it is kept alongside the config `
                 + 'if this wizard writes anything');
    }
    baseline = cfg === undefined ? null : cfg ?? configInUse();

    // Seed the answers from what is already configured, so the wizard opens showing the
    // truth about this machine. Seeding alone never writes anything: only a question
    // the user touches is layered on in compose().
    const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
    const shell = obj(obj(baseline).shell);
    const layout = obj(obj(baseline).layout);
    if (typeof shell.accent === 'string') choice.accent = shell.accent;
    choice.onlyPrimary = layout.workspacesOnlyOnPrimary === true;
}

/**
 * The config document the current answers describe (answers.js), or null if the
 * chosen preset has gone missing since it was listed.
 */
function compose() {
    takeBaseline();
    const preset = chosenPreset();
    if (choice.preset && !preset) {
        printerr(`workspace-setup: no preset named '${choice.preset}'`);
        return null;
    }
    return composeAnswers(baseline, preset?.data ?? null, choice, touched);
}

const presets = listPresets();
const chosenPreset = () => (choice.preset ? presets.find((p) => p.id === choice.preset) ?? null : null);

/** theme.css for the chosen layout, or the one from before the wizard. */
function applyTheme() {
    const css = chosenPreset()?.data.theme_css;
    if (typeof css !== 'string' && themeWritten === null) return true;
    if (!sameTheme(themeWritten ?? themeBefore)) {
        printerr('workspace-setup: theme.css changed while the wizard was open; building on that version');
        takeTheme();
    }
    const want = typeof css === 'string' ? new TextEncoder().encode(css) : themeBefore;
    if (themeLocked) {
        printerr(`workspace-setup: ${themePath} cannot be read; leaving it alone`);
        return true;
    }
    return keepUndo({ theme: want }) && writeTheme(want);
}

function writeTheme(want) {
    const now = readBytes(themePath);
    if (!sameBytes(now, want)) {
        if (want === null) {
            if (GLib.unlink(themeAt) !== 0) return false;
        } else if (!writeAtomic(themePath, want, now)) return false;
    }
    themeWritten = want;
    return true;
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
    configAt = settingsTarget(configPath);
    baselineBytes = readBytes(configPath);
    baselineExisted = GLib.file_test(configPath, GLib.FileTest.EXISTS);
    // Checked here as well as in takeBaseline: a config can become unreadable WHILE the
    // wizard is open (permissions changed, the file replaced by a directory), and
    // adopting it as a baseline of "no bytes" would make it look absent — replaceable
    // without a backup, by a wizard that has no copy of it.
    baselineUnreadable = baselineExisted && baselineBytes === null;
    const cfg = readJson(configPath);
    baselineCorrupt = cfg === undefined;
    corruptKept = false;
    baseline = cfg === undefined ? null : cfg ?? configInUse();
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
            printerr(`workspace-setup: could not write ${path}: ${e}`);
            try { stream.close(null); } catch (e2) { /* already closed */ }
            return false;
        }
        printerr(`workspace-setup: kept the unreadable config at ${path}`);
        return true;
    }
    printerr('workspace-setup: could not find a free name to keep the unreadable config');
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
    if (!sameConfig(expected)) {
        printerr('workspace-setup: config.json changed while the wizard was open; building on that version');
        rebaseline();
        if (baselineUnreadable) {
            printerr(`workspace-setup: ${configPath} can no longer be read; leaving it alone`);
            return false;
        }
    }

    // Nothing answered and nothing previewed: the files stay as they are.
    if (lastWritten === null && !choice.preset && !Object.values(touched).includes(true)) return true;

    const cfg = compose();
    if (!cfg) return false;

    // The original goes somewhere safe BEFORE it is replaced, and if it cannot be kept
    // then it is not replaced at all: losing an unreadable config is still losing the
    // only copy of somebody's settings.
    if (baselineCorrupt && baselineBytes !== null && !corruptKept && !(corruptKept = preserveCorrupt())) {
        printerr('workspace-setup: refusing to replace a config that could not be backed up');
        return false;
    }
    if (configAt === null) {
        printerr(`workspace-setup: the links at ${configPath} lead nowhere; not writing`);
        return false;
    }
    const themeWas = readBytes(themePath);
    if (!applyTheme()) return false;
    const bytes = new TextEncoder().encode(`${JSON.stringify(cfg, null, 2)}\n`);
    if (!keepUndo({ config: bytes }) || !writeAtomic(configPath, bytes, lastWritten === null ? baselineBytes : lastWritten)) {
        // A theme without its layout is half of an answer.
        if (sameTheme(themeWritten) && !sameBytes(themeWas, themeWritten)) writeTheme(themeWas);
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
let previewTurn = 0;
let previewFades = false;   // a new accent colour fades in (workspace-theme/style-switch.js)
function preview(fade = false) {
    if (DRY_RUN || NON_INTERACTIVE) return;
    if (previewId) GLib.source_remove(previewId);
    previewFades ||= fade;
    const mine = ++previewTurn;
    previewId = GLib.timeout_add(GLib.PRIORITY_DEFAULT_IDLE, fade ? 30 : PREVIEW_DEBOUNCE_MS, () => {
        previewId = 0;
        if (previewFades) changeLook({ Gio, GLib }, () => mine !== previewTurn || apply()).catch(logError);
        else apply();
        previewFades = false;
        return GLib.SOURCE_REMOVE;
    });
}

// Light or dark is not in config.json. It is the system setting that Settings, the
// quick settings and apps use, so the wizard changes that one.
const STYLE_KEY = 'color-scheme';
const iface = Gio.SettingsSchemaSource.get_default()?.lookup('org.gnome.desktop.interface', true)?.has_key(STYLE_KEY)
    ? Gio.Settings.new('org.gnome.desktop.interface') : null;
const isDark = (value) => value === 'prefer-dark';
let styleBefore = null;    // { value, own }: own is false when it was never set
let styleWritten = null;
let styleSwitches = 0;     // switches that have not reached the setting yet

/** Resolves to false when the setting is locked. */
async function writeStyle(value) {
    // The last switch may still run when the window closes.
    const app = Gio.Application.get_default();
    app?.hold();
    styleSwitches++;
    try {
        return await switchStyle({ Gio, GLib }, iface, value);
    } finally {
        styleSwitches--;
        Gio.Settings.sync();
        app?.release();
    }
}

async function setStyle(style) {
    if (!iface) return false;
    if (DRY_RUN) {
        print(`dry run, would switch to the ${style} style`);
        return true;
    }
    styleBefore ??= { value: iface.get_string(STYLE_KEY), own: iface.get_user_value(STYLE_KEY) !== null };
    const dark = style === 'dark';
    styleWritten = dark === isDark(styleBefore.value) ? styleBefore.value : dark ? 'prefer-dark' : 'default';
    return keepUndo() && writeStyle(styleWritten);
}

/** Put the style back, unless something else changed it after the wizard did. False when that failed. */
async function restoreStyle() {
    if (styleWritten === null || (!styleSwitches && iface.get_string(STYLE_KEY) !== styleWritten)) return true;
    styleWritten = null;
    if (!await writeStyle(styleBefore.value)) return false;
    if (!styleBefore.own) {
        iface.reset(STYLE_KEY);
        Gio.Settings.sync();
    }
    return true;
}

/**
 * config.json decides the tiling of workspaces made later. A layout can change that of
 * the open ones too, as in Settings > Shell profiles.
 */
function arrangeWorkspaces() {
    const preset = chosenPreset();
    // Settings may have changed it from the last page. That choice is newer.
    if (!preset || DRY_RUN || !sameBytes(readBytes(configPath), lastWritten)) return;
    const core = (iface, method, args, reply = null) => Gio.DBus.session.call_sync('org.workspacedesktop.Core',
        '/org/workspacedesktop/Workspaces', iface, method, args, reply, Gio.DBusCallFlags.NO_AUTO_START, 1000, null);
    const readModes = () => {
        const [value] = core('org.freedesktop.DBus.Properties', 'Get',
            new GLib.Variant('(ss)', ['org.workspacedesktop.Workspaces1', 'Layouts']), new GLib.VariantType('(v)')).deep_unpack();
        return JSON.parse(value.deep_unpack());
    };
    try {
        workspaceModes(readModes, preset.data.config, baseline, compose()).forEach((mode, i) => {
            if (mode) core('org.workspacedesktop.Workspaces1', 'SetLayout', new GLib.Variant('(us)', [i, mode]));
        });
    } catch (e) {
        printerr(`workspace-setup: could not switch the open workspaces: ${e}`);
    }
}

/** Drop a queued preview, so it cannot fire after the wizard has stopped caring. */
function cancelPreview() {
    previewTurn++;
    previewFades = false;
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
 *
 * False when something of ours is still there because it could not be put back.
 */
function restore() {
    // Cancelled FIRST and unconditionally. A preview queued inside the debounce window
    // has not written yet, so `lastWritten` is still null and the early return below
    // would leave the timer armed to write the very choices being discarded.
    cancelPreview();
    if (DRY_RUN) return true;
    if (lastWritten !== null && !sameConfig(lastWritten)) {
        printerr('workspace-setup: config.json changed since the preview; leaving it as it is');
        return true;
    }
    // After that check: the layout and its theme go back together or not at all.
    if (themeWritten !== null && sameTheme(themeWritten) && !writeTheme(themeBefore)) return false;
    if (lastWritten === null) return true;   // nothing of ours is on disk
    if (!baselineExisted) {
        // There was no config before the wizard ran, so "before" means no file. Keyed
        // on EXISTENCE, not on having bytes: an unreadable file has no bytes either,
        // and deleting one of those would be destroying what we failed to read.
        //
        // Re-read once more right before unlinking. There is no compare-and-delete on
        // a POSIX filesystem, so this narrows the window in which somebody else's new
        // config could be removed instead of ours; it does not close it. See the note
        // on writeAtomic: every writer of this file shares that limitation.
        if (!sameConfig(lastWritten)) return true;
        return GLib.unlink(configAt) === 0;
    }
    if (baselineBytes === null) return true;   // nothing to put back; leave it alone
    // Byte for byte, which also puts back a config that never parsed. When it fails
    // because somebody else wrote it just now, nothing of ours is left either.
    return writeAtomic(configPath, baselineBytes, lastWritten) || !sameBytes(readBytes(configPath), lastWritten);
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
        printerr(`workspace-setup: could not write the marker: ${e}`);
    }
}

// --- pages ------------------------------------------------------------------------

const CSS = `
.workspace-setup .setup-title { font-size: 1.7em; font-weight: 700; }
.workspace-setup .setup-label { font-weight: 600; }
.workspace-setup .setup-tag {
    background: alpha(@workspace_accent, 0.18);
    border-radius: 99px; padding: 1px 8px; font-size: 0.72em; font-weight: 700;
}
.workspace-setup .setup-card { background: alpha(currentColor, 0.06); border-radius: 12px; }
.workspace-setup .setup-card > box { padding: 11px 16px; border-top: 1px solid alpha(currentColor, 0.1); }
.workspace-setup .setup-card > box:first-child { border-top: none; }
.workspace-setup .setup-key { background: alpha(currentColor, 0.14); border-radius: 6px; padding: 3px 9px; font-weight: 600; font-size: 0.9em; }
.workspace-setup .setup-labs { background: alpha(@workspace_accent, 0.22); border-radius: 99px; padding: 1px 8px; font-weight: 600; font-size: 0.8em; }
.workspace-setup flowboxchild { background: none; padding: 5px; border-radius: 12px; }
.workspace-setup flowboxchild:hover { background: alpha(currentColor, 0.06); }
.workspace-setup flowboxchild:selected { background: none; color: inherit; }
.workspace-setup .setup-picture { border-radius: 9px; }
.workspace-setup flowboxchild:selected .setup-picture, .workspace-setup flowboxchild.current .setup-picture { outline: 3px solid @workspace_accent; outline-offset: 1px; }
.workspace-setup .setup-swatch { padding: 0; min-width: 0; min-height: 0; border-radius: 99px; }
.workspace-setup .setup-swatch:checked { background: none; box-shadow: none; }
.workspace-setup .setup-dot { min-width: 7px; min-height: 7px; border-radius: 99px; background: alpha(currentColor, 0.28); }
.workspace-setup .setup-dot.now { min-width: 20px; background: currentColor; }
`;

// Themes give every button a face of its own, which hides the one that is chosen.
// Loaded above them, so the chosen one has the accent.
const STYLE_CSS = `
.workspace-setup .settings-segmented > button.settings-segment { background: alpha(currentColor, 0.09); border: none; box-shadow: none; border-radius: 9px; min-width: 76px; min-height: 26px; padding: 4px 16px; font-weight: 600; color: inherit; }
.workspace-setup .settings-segmented > button.settings-segment:hover:not(:checked) { background: alpha(currentColor, 0.16); }
.workspace-setup .settings-segmented > button.settings-segment:checked { background: @workspace_accent; color: @workspace_accent_text; }
.workspace-setup .settings-segmented > button.settings-segment:focus-visible { outline: 2px solid currentColor; outline-offset: -4px; }
`;

const VERTICAL = Gtk.Orientation.VERTICAL;
const text = (label, css = null) => {
    const l = new Gtk.Label({ label, xalign: 0, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR });
    if (css) l.add_css_class(css);
    return l;
};

function pageBox(title, sub) {
    const b = new Gtk.Box({ orientation: VERTICAL, spacing: 18,
                            margin_top: 14, margin_bottom: 10, margin_start: 32, margin_end: 32 });
    const head = new Gtk.Box({ orientation: VERTICAL, spacing: 5 });
    head.append(text(title, 'setup-title'));
    head.append(text(sub, 'dim-label'));
    b.append(head);
    return b;
}

const card = () => {
    const c = new Gtk.Box({ orientation: VERTICAL, valign: Gtk.Align.START });
    c.add_css_class('setup-card');
    return c;
};

/** One line of a card: a title, what it means, and something at either end. */
function line(title, sub, { before = null, after = null, labs = false } = {}) {
    const r = new Gtk.Box({ spacing: 14 });
    if (before) r.append(before);
    const words = new Gtk.Box({ orientation: VERTICAL, spacing: 2, hexpand: true, valign: Gtk.Align.CENTER });
    const top = new Gtk.Box({ spacing: 8 });
    const name = text(title, 'setup-label');
    top.append(name);
    if (labs) {
        const badge = new Gtk.Label({ label: 'Labs', valign: Gtk.Align.CENTER, tooltip_text: 'Works, but it is not finished.' });
        badge.add_css_class('setup-labs');
        top.append(badge);
    }
    words.append(top);
    const about = text(sub, 'dim-label');
    words.append(about);
    r.append(words);
    if (after) {
        after.valign = Gtk.Align.CENTER;
        if (after instanceof Gtk.Switch) after.update_property([Gtk.AccessibleProperty.LABEL], [title]);
        r.append(after);
    }
    return r;
}

/**
 * Showing an answer is not giving one. GTK reports both the same way, so the
 * handlers below do nothing while a page fills itself in.
 */
let filling = false;
function fill(show) {
    filling = true;
    try { show(); } finally { filling = false; }
}

function answer(key, value) {
    if (filling) return;
    const fade = key === 'accent' && value !== choice.accent;
    choice[key] = value;
    if (key in touched) touched[key] = true;
    preview(fade);
}

const color = (cr, hex, alpha = 1) => cr.setSourceRGBA(
    ...[1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255), alpha);

function roundRect(cr, { x, y, w, h, r }) {
    cr.newSubPath();
    cr.arc(x + w - r, y + r, r, -Math.PI / 2, 0);
    cr.arc(x + w - r, y + h - r, r, 0, Math.PI / 2);
    cr.arc(x + r, y + h - r, r, Math.PI / 2, Math.PI);
    cr.arc(x + r, y + r, r, Math.PI, Math.PI * 1.5);
    cr.closePath();
}

/** A small drawing of where a layout puts its bars. */
function layoutTile(cfg) {
    const area = new Gtk.DrawingArea({ content_width: 190, content_height: 107, hexpand: true, overflow: Gtk.Overflow.HIDDEN });
    area.add_css_class('setup-picture');
    area.set_draw_func((_a, cr, w, h) => {
        const back = new Cairo.LinearGradient(0, 0, w, h);
        back.addColorStopRGB(0, 0.2, 0.25, 0.37);
        back.addColorStopRGB(1, 0.43, 0.27, 0.45);
        cr.setSource(back);
        cr.paint();
        for (const rect of layoutPicture(cfg, w, h)) {
            roundRect(cr, rect);
            if (rect.kind === 'window') color(cr, '#ffffff', 0.2);
            else if (rect.kind === 'bar') color(cr, '#f3f3f5', 0.8);
            else color(cr, '#3a4157', 0.85);
            cr.fill();
        }
        cr.$dispose();
    });
    return area;
}

const DEFAULT_PRESET = 'workspace-2';

function pageLayout(presets) {
    const b = pageBox('Choose a layout', 'It changes behind this window right away. You can switch any time.');
    const flow = new Gtk.FlowBox({ selection_mode: Gtk.SelectionMode.SINGLE, homogeneous: true,
                                   min_children_per_line: 3, max_children_per_line: 3, row_spacing: 4, column_spacing: 4,
                                   valign: Gtk.Align.START });
    holdClicks(Gtk, flow);

    // On a machine that already has a setup of its own, "the default" is not what
    // keeping it means, and calling it that would make it sound like a reset.
    const fresh = isDefaultConfig();
    const normal = presets.find((p) => p.id === DEFAULT_PRESET);
    const keep = fresh
        ? { id: null, name: 'Workspace', description: normal?.description ?? '', recommended: normal?.data.recommended === true, cfg: baseline ?? normal?.data.config }
        : { id: null, name: 'What you have now', description: 'Keeps your bars and docks as they are.', cfg: baseline };
    const offers = [keep, ...presets.filter((p) => !fresh || p !== normal)
        .sort((a, c) => (c === normal) - (a === normal))
        .map((p) => ({ ...p, recommended: p.data.recommended === true, cfg: p.data.config }))];
    for (const offer of offers) {
        const tile = new Gtk.Box({ orientation: VERTICAL, spacing: 5 });
        tile.append(layoutTile(offer.cfg));
        const name = new Gtk.Box({ spacing: 8, margin_start: 2 });
        name.append(new Gtk.Label({ label: offer.name, xalign: 0 }));
        if (offer.recommended) {
            name.append(new Gtk.Label({ label: 'Recommended', valign: Gtk.Align.CENTER, css_classes: ['setup-tag'] }));
        }
        tile.append(name);
        const child = new Gtk.FlowBoxChild({ child: tile });
        child.update_property([Gtk.AccessibleProperty.LABEL], [offer.recommended ? `${offer.name}, recommended` : offer.name]);
        child._offer = offer;
        flow.append(child);
    }
    const about = text('', 'dim-label');
    const show = () => about.set_label(flow.get_selected_children()[0]?._offer.description ?? '');
    flow.select_child(flow.get_child_at_index(0));
    show();
    flow.connect('selected-children-changed', () => {
        const [child] = flow.get_selected_children();
        if (!child) return;
        show();
        answer('preset', child._offer.id);
    });
    const scroll = new Gtk.ScrolledWindow({ vexpand: true, hscrollbar_policy: Gtk.PolicyType.NEVER, child: flow });
    b.append(scroll);
    // Room for the longest description, so the tiles do not move with each choice.
    about.set_size_request(-1, 58);
    about.yalign = 0;
    b.append(about);
    return { widget: b };
}

function pageLook() {
    const b = pageBox('Make it yours', 'Colours and a wallpaper. Apps that support it follow along.');

    const styleLabel = text('Style', 'setup-label');
    const styles = segmentedControl(
        [{ label: 'Light', value: 'light' }, { label: 'Dark', value: 'dark' }],
        {
            labelWidget: styleLabel,
            onSelect: (value) => {
                if (filling) return;
                answer('theme', value);
                setStyle(value).then((ok) => { if (!ok) showStyle(); }).catch(logError);
            },
        });
    const showStyle = () => fill(() => {
        styles.setValue(isDark(iface?.get_string(STYLE_KEY)) ? 'dark' : 'light');
        styles.setSensitive(Boolean(iface?.is_writable(STYLE_KEY)));
    });
    iface?.connect(`changed::${STYLE_KEY}`, showStyle);
    styles.widget.halign = Gtk.Align.START;

    const row = new Gtk.Box({ spacing: 2 });
    // The colour in use may not be in the palette (a hand edit, a preset). Then no
    // swatch is on, so the group needs a member nobody sees.
    const none = new Gtk.ToggleButton();
    const swatches = listAccents().map(({ hex, name }) => {
        const dot = new Gtk.DrawingArea({ content_width: 36, content_height: 36 });
        const btn = new Gtk.ToggleButton({ child: dot, group: none, tooltip_text: name, css_classes: ['flat', 'setup-swatch'] });
        dot.set_draw_func((_a, cr, w, h) => {
            color(cr, hex);
            cr.arc(w / 2, h / 2, 12, 0, 2 * Math.PI);
            cr.fill();
            if (btn.active) {
                cr.setLineWidth(2.5);
                cr.arc(w / 2, h / 2, 15.5, 0, 2 * Math.PI);
                cr.stroke();
            }
            cr.$dispose();
        });
        btn.connect('toggled', () => dot.queue_draw());
        btn.update_property([Gtk.AccessibleProperty.LABEL], [name]);
        btn.connect('toggled', () => { if (btn.active) answer('accent', hex); });
        row.append(btn);
        return [btn, hex.toLowerCase()];
    });

    const grid = new Gtk.Grid({ column_spacing: 24, row_spacing: 14 });
    grid.attach(styleLabel, 0, 0, 1, 1);
    grid.attach(styles.widget, 1, 0, 1, 1);
    grid.attach(text('Accent', 'setup-label'), 0, 1, 1, 1);
    grid.attach(row, 1, 1, 1, 1);
    b.append(grid);

    const top = new Gtk.Box({ spacing: 12 });
    const about = new Gtk.Box({ orientation: VERTICAL, spacing: 2, hexpand: true });
    about.append(text('Wallpaper', 'setup-label'));
    const hint = text('Click a picture to use it in light and dark mode. Click its sun or moon to use it in one.', 'dim-label');
    about.append(hint);
    const pick = new Gtk.Button({ label: 'Choose a picture…', valign: Gtk.Align.CENTER });
    top.append(about);
    top.append(pick);
    const walls = new Gtk.Box({ orientation: VERTICAL, spacing: 8, vexpand: true });
    walls.append(top);
    const flow = new Gtk.FlowBox({ selection_mode: Gtk.SelectionMode.NONE, homogeneous: true,
                                   min_children_per_line: 4, max_children_per_line: 4, row_spacing: 2, column_spacing: 2,
                                   valign: Gtk.Align.START });
    holdClicks(Gtk, flow);
    const packs = wallpaperPacks();
    // The file can still hold the theme of a layout that was only tried out.
    const painted = () => themePaintsDesktop(
        chosenPreset()?.data.theme_css ?? new TextDecoder().decode(themeBefore ?? new Uint8Array()));
    const shown = () => {
        const wp = compose()?.wallpaper;
        return unpickedPictures(wp, packs, painted()) ?? (wp?.source === 'folder' ? null : wp?.default);
    };
    const wallpapers = wallpaperTiles(flow, packs, {
        current: () => ({ ...themedPair(shown()), plain: showsPlain(compose()?.wallpaper, packs, painted()) }),
        choose: (path, mode) => {
            answer('wallpaper', path ? withPick(shown(), path, mode) : { light: null, dark: null });
            wallpapers.show();
        },
    });
    pick.connect('clicked', () => {
        const images = new Gtk.FileFilter({ name: 'Pictures' });
        images.add_pixbuf_formats();
        const dialog = new Gtk.FileDialog({ title: 'Choose a wallpaper', default_filter: images });
        dialog.open(b.get_root(), null, (d, res) => {
            let path = null;
            try { path = d.open_finish(res)?.get_path() ?? null; } catch (e) { /* closed */ }
            if (path) wallpapers.add(path).then((ok) => {
                if (wallpapers.closed()) return;
                if (ok) wallpapers.choose(path);
                else new Gtk.AlertDialog({ message: 'This file is not a picture Workspace can show' }).show(b.get_root());
            }).catch(logError);
        });
    });
    walls.append(new Gtk.ScrolledWindow({ vexpand: true, hscrollbar_policy: Gtk.PolicyType.NEVER, child: flow }));
    b.append(walls);

    const refresh = () => { showStyle(); fill(() => {
        const cfg = compose() ?? {};
        const accent = typeof cfg.shell?.accent === 'string' ? cfg.shell.accent.toLowerCase() : DEFAULT_ACCENT;
        none.active = true;
        for (const [btn, hex] of swatches) if (hex === accent) btn.active = true;
    }); wallpapers.show(); };
    return { widget: b, refresh, fillWallpapers: async (cancel) => {
        await wallpapers.fill(cancel);
        if (!flow.get_child_at_index(1)) hint.set_label('Pictures from Pictures/Wallpapers show up here.');
    } };
}

const WALLPAPER_TILES = 12;

/** The tiles Settings offers too: the desktop without a picture, then pictures, each with a sun and a moon. */
function wallpaperTiles(flow, packs, { current, choose }) {
    const W = 152;
    const tiles = new Map();   // path: { child, pic, modes }
    let plain = null;          // the tile without a picture
    const labels = packLabels(packs);
    let cancel = null;

    const show = () => {
        const now = current();
        const mark = (child, on) => (on ? child.add_css_class('current') : child.remove_css_class('current'));
        if (plain) mark(plain, now.plain);
        for (const [path, { child, modes }] of tiles) {
            const used = { light: path === now.light, dark: path === now.dark };
            modes.show(used);
            mark(child, used.light || used.dark);
        }
    };
    const height = () => Math.round(W / Math.min(2.4, Math.max(1, aspectUnder(flow) ?? 16 / 9)));
    // Not before the page shows: until then nobody knows the shape of the screen.
    const placePlain = () => {
        const desktop = plainDesktop();
        desktop.set({ width_request: W, height_request: height(), overflow: Gtk.Overflow.HIDDEN });
        desktop.add_css_class('setup-picture');
        plain = new Gtk.FlowBoxChild({ child: desktop, tooltip_text: 'No picture, only a color' });
        plain.update_property([Gtk.AccessibleProperty.LABEL], ['No picture']);
        flow.insert(plain, 0);
    };
    const place = (path, at = -1) => {
        const H = height();
        // A picture asks for its own size. Inside this box it gets the tile's.
        const pic = new Gtk.Picture({ content_fit: Gtk.ContentFit.COVER, can_shrink: true, width_request: W, height_request: H,
                                      overflow: Gtk.Overflow.HIDDEN });
        pic.add_css_class('setup-picture');
        const name = labels.get(path) ?? GLib.path_get_basename(path);
        const modes = modePick(name, (mode) => choose(path, mode));
        const over = new Gtk.Overlay({ child: pic });
        over.add_overlay(modes.widget);
        const child = new Gtk.FlowBoxChild({ child: over, tooltip_text: name });
        child.update_property([Gtk.AccessibleProperty.LABEL], [name]);
        child._path = path;
        flow.insert(child, at);
        tiles.set(path, { child, pic, modes });
    };
    /** Resolves to false, and takes the tile away, for a file that is no picture. */
    const draw = async (path) => {
        const { croppedTextureAsync } = await import('../workspace-settings/pages/appearance.js');
        const { child, pic } = tiles.get(path);
        try {
            pic.set_paintable(await croppedTextureAsync(path, W * 2, height() * 2, cancel));
            return true;
        } catch (e) {
            if (!cancel?.is_cancelled()) {
                tiles.delete(path);
                flow.remove(child);
            }
            return false;
        }
    };
    flow.connect('child-activated', (_f, child) => choose(child._path ?? null, null));

    return {
        show,
        closed: () => cancel?.is_cancelled() === true,
        choose: (path) => choose(path, null),
        add: async (path) => {
            if (tiles.has(path)) return true;
            place(path, plain ? 1 : 0);
            return draw(path);
        },
        fill: async (stop) => {
            cancel = stop;
            if (!plain) placePlain();
            show();
            const { offeredWallpapers } = await import('../workspace-settings/pages/appearance.js');
            const found = await offeredWallpapers(packs, cancel, WALLPAPER_TILES - 1);
            if (cancel.is_cancelled()) return;
            // The ones in use come first, wherever they are.
            const now = current();
            const paths = [...new Set([now.light, now.dark, ...found])].filter((path) => path && !tiles.has(path));
            for (const path of paths) place(path);
            show();
            for (const path of paths) {
                if (cancel.is_cancelled()) return;
                await draw(path);
            }
        },
    };
}

/** The ratio of the screen `widget` is on, or null while it is on none. */
function aspectUnder(widget) {
    const surface = widget.get_root()?.get_surface();
    const geo = surface ? Gdk.Display.get_default()?.get_monitor_at_surface(surface)?.get_geometry() : null;
    return geo && geo.width > 0 && geo.height > 0 ? geo.width / geo.height : null;
}

function keys(...parts) {
    const row = new Gtk.Box({ spacing: 6, width_request: 160, valign: Gtk.Align.CENTER });
    for (const part of parts) {
        const l = new Gtk.Label({ label: part });
        if (part === 'Super') l.add_css_class('setup-key');
        row.append(l);
    }
    return row;
}

function pageKeys() {
    const b = pageBox('Find your way around',
        'Super is the key with the logo, beside Alt. Try these now, this window waits.');
    const c = card();
    c.append(line('See everything', 'All windows and workspaces. Type to search.', { before: keys('Super') }));
    c.append(line('All apps', 'Tap twice.', { before: keys('Super', 'Super') }));
    c.append(line('Switch workspace', 'There is always an empty one at the end.', { before: keys('Super', '+ wheel') }));
    c.append(line('Move a window', 'Grab it anywhere, not only at the top.', { before: keys('Super', '+ drag') }));
    const resize = line('Resize a window', 'The corner nearest to the pointer follows your hand.',
        { before: keys('Super', '+ right drag') });
    c.append(resize);
    const dock = line('Show the dock', 'It steps aside for windows. Rest the pointer at the edge to bring it back.',
        { before: keys('Left edge') });
    c.append(dock);
    b.append(c);
    const chill = text('Windows keep the size you give them. Open, resize or close one, and the rest '
        + 'line up around the middle of the screen. This is called Chill.', 'dim-label');
    b.append(chill);

    let onlyPrimary = null;
    const screens = Gdk.Display.get_default()?.get_monitors().get_n_items() ?? 1;
    if (screens > 1) {
        onlyPrimary = new Gtk.Switch();
        onlyPrimary.connect('notify::active', () => answer('onlyPrimary', onlyPrimary.active));
        const more = card();
        more.append(line('Switch workspaces on the main screen only',
            'Your other screens then keep their windows in view.', { after: onlyPrimary }));
        b.append(more);
    }
    const refresh = () => fill(() => {
        const cfg = compose() ?? {};
        dock.visible = (cfg.bars ?? []).some((bar) => bar?.edge === 'left' && bar.reveal === 'dodge' && bar.enabled !== false);
        const mode = cfg.layout?.newWorkspaces ?? 'chill';
        chill.visible = mode === 'chill';
        // Tiled windows have no size of their own, and Rio has a menu there.
        resize.visible = mode === 'chill' || mode === 'floating';
        if (onlyPrimary) onlyPrimary.active = cfg.layout?.workspacesOnlyOnPrimary === true;
    });
    return { widget: b, refresh };
}

function pageExtras() {
    const b = pageBox('Anything extra?', 'You decide what is on. All of this is in Settings too.');
    const c = card();
    const option = (key, title, sub, labs = false) => {
        const sw = new Gtk.Switch();
        sw.connect('notify::active', () => answer(key, sw.active));
        const row = line(title, sub, { after: sw, labs });
        c.append(row);
        return [sw, row];
    };
    const [magic] = option('magicCursor', 'Magic Cursor', 'Shake the pointer to select something and ask an AI about it.');
    if (scratchReady()) {
        c.append(line('Scratch space', 'A drive or folder for temporary files that cleans itself up.', { after: new Gtk.Label({ label: 'Already set up', css_classes: ['dim-label'] }) }));
    } else option('scratch', 'Scratch space', 'A drive or folder for temporary files that cleans itself up.');
    const [agents] = option('agentWorkspaces', 'AI workspaces', 'Let AI agents open and test apps on a hidden screen.', true);
    const [pad] = option('gamepad', 'Game controller', 'Use the desktop from the sofa. Made for the Steam Controller, and others work with their sticks.');
    const [runners, runnersRow] = option('runners', 'GitHub runners', 'See and control the runners on this computer in the top bar.');
    runnersRow.visible = false;
    b.append(c);
    const refresh = () => fill(() => {
        const cfg = compose();
        magic.active = agentConfig(cfg).magicCursor.enabled;
        agents.active = cfg?.agentWorkspaces?.enabled === true;
        pad.active = cfg?.gamepad?.enabled === true;
        runners.active = runnersOn(cfg);
    });
    // Asked once, from a helper that only lists them. No runner, no question.
    import('../workspace-settings/lib/github-runners.js')
        .then(({ request }) => request({ action: 'list' }))
        .then(({ rows }) => { runnersRow.visible = rows?.length > 0; })
        .catch(() => {});
    return { widget: b, refresh };
}

/** Does somebody have a scratch space already? */
function scratchReady() {
    const doc = readJson(GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'scratch.json']));
    return !!doc && (Array.isArray(doc.spaces) ? doc.spaces.length > 0 : !!doc.folder);
}

const STAR_URL = 'https://github.com/workspace-desktop/workspace';

function pageDone(onTour) {
    const b = pageBox('You are all set', 'Everything you chose is already on your desktop.');
    const todo = card();
    const todoLabel = text('Finish setting these up', 'setup-label');
    const problem = text('', 'dim-label');
    const button = (label, click) => {
        const btn = new Gtk.Button({ label });
        btn.connect('clicked', () => {
            problem.set_label('');
            click().catch((e) => {
                printerr(`workspace-setup: ${e}`);
                problem.set_label('That could not be opened.');
            });
        });
        return btn;
    };
    const step = (title, sub, label, page) => {
        const row = line(title, sub, { after: button(label, () => openSettings(page)) });
        todo.append(row);
        return row;
    };
    const magic = step('Magic Cursor', 'Choose which AI answers.', 'Choose', 'assistants');
    const scratch = step('Scratch space', 'Choose where it goes and what it deletes.', 'Set up', 'scratch');
    const agents = step('AI workspaces', 'Copy the text that tells your agents about it.', 'Open', 'agent-workspaces');
    const pad = step('Game controller', 'See what each button does, and change it.', 'Open', 'gamepad');
    b.append(todoLabel);
    b.append(todo);

    const c = card();
    c.append(line('Do you like Workspace?', 'A star on GitHub helps other people find it.',
        { after: button('Star on GitHub', () => openLink(STAR_URL)) }));
    if (onTour) {
        c.append(line('Take the tour', 'A short look around with something to try in every room.',
            { after: button('Start', async () => onTour()), labs: true }));
    }
    c.append(line('Change something later', 'Everything from this setup is in Settings.',
        { after: button('Open Settings', () => openSettings()) }));
    b.append(c);
    b.append(problem);
    return {
        widget: b,
        refresh: () => {
            const cfg = compose();
            const agent = agentConfig(cfg);
            magic.visible = touched.magicCursor && agent.magicCursor.enabled && agent.default === null;
            scratch.visible = choice.scratch;
            agents.visible = touched.agentWorkspaces && choice.agentWorkspaces;
            pad.visible = touched.gamepad && choice.gamepad;
            todo.visible = todoLabel.visible = magic.visible || scratch.visible || agents.visible || pad.visible;
        },
    };
}

/** Start a program of the shell outside this process, so it outlives the wizard. */
async function startShellProgram(path, label) {
    if (DRY_RUN) {
        print(`workspace-setup: would open ${path.join(' ')}`);
        return;
    }
    const { spawnArgvOnCore } = await import('../workspace-launcher/apps.js');
    spawnArgvOnCore(path, label, null, [`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`]);
}

const openSettings = (page = null) => startShellProgram(
    [GLib.build_filenamev([ROOT, 'workspace-settings', 'run-settings.sh']), ...(page ? [page] : [])], 'settings');

async function openLink(url) {
    if (DRY_RUN) {
        print(`workspace-setup: would open ${url}`);
        return;
    }
    const { openUriOnCore } = await import('../workspace-launcher/apps.js');
    openUriOnCore(url);
}

/** The tour is not finished, so only somebody who turned it on in Labs gets the offer. */
const tourOn = () => labOn(baseline, 'tour');

// --- shell ------------------------------------------------------------------------

if (!DRY_RUN && !await undoLeftover()) {
    printerr('workspace-setup: not everything could be put back; the next login tries again');
} else if (NON_INTERACTIVE) {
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
    const picture = arg('--wallpaper', null);
    if (picture) choice.wallpaper = { light: picture, dark: picture };
    if (argv.includes('--only-primary')) choice.onlyPrimary = true;
    else if (argv.includes('--no-only-primary')) choice.onlyPrimary = false;
    // Passing a flag is answering that question; not passing it leaves the setting
    // alone, and leaves a chosen preset's own value in place.
    touched.theme = argv.includes('--theme');
    touched.accent = argv.includes('--accent');
    touched.wallpaper = argv.includes('--wallpaper');
    touched.onlyPrimary = argv.includes('--only-primary') || argv.includes('--no-only-primary');
    let ok = apply();
    if (ok && (choice.theme === 'light' || choice.theme === 'dark')) ok = await setStyle(choice.theme);
    if (ok) markDone();
    print(`workspace-setup: ${ok ? 'applied' : 'failed'} ${JSON.stringify(choice)}`);
} else if (!FORCE && !DRY_RUN && GLib.file_test(MARKER, GLib.FileTest.EXISTS)) {
    print('workspace-setup: already run, nothing to do');
} else if (!FORCE && !DRY_RUN && !isDefaultConfig()) {
    // A config of somebody's own means this is not a first run, whatever the marker says —
    // the marker is new, so every existing install arrives without one. (The first login
    // copies the default config before this starts, so that copy does not count.) Showing the
    // wizard to those people is not just noise: choosing a preset REPLACES the config
    // wholesale, so a desktop someone has already tuned would be thrown away by a
    // dialog they never asked for. Record that setup is done and stay out of the way.
    // `--force` still brings it up for anyone who wants to run through it.
    markDone();
    print('workspace-setup: a config already exists, treating setup as done');
} else {
    const app = new Gtk.Application({
        application_id: 'org.workspacedesktop.Setup',
        // One at a time: they would share the note of what to put back.
        flags: DRY_RUN ? Gio.ApplicationFlags.NON_UNIQUE : Gio.ApplicationFlags.DEFAULT_FLAGS,
    });

    // From the close on, until the style is back. A second window would start from the
    // preview and lose its note to the first one's end.
    let closing = false;
    app.connect('activate', () => {
        if (closing) return;
        const open = app.get_active_window();
        if (open) {
            open.present();
            return;
        }
        // A screen can wake later than the session starts. Opened before it, the window
        // would keep a size made for no screen.
        const screens = Gdk.Display.get_default().get_monitors();
        if (screens.get_n_items() === 0) {
            app.hold();
            const woke = screens.connect('items-changed', () => {
                if (screens.get_n_items() === 0) return;
                screens.disconnect(woke);
                app.activate();
                app.release();
            });
            return;
        }
        // Before any page exists: the pages show the current settings as their starting
        // state, and the baseline is what Skip has to put back.
        takeBaseline();

        const win = new Gtk.ApplicationWindow({
            application: app, title: 'Set up Workspace',
            // As wide as the widest page, or the window grows right after it opened.
            default_width: 720, default_height: 690,
        });

        win.add_css_class('workspace-setup');
        win._themeWatches = installUserTheme({ Gtk, Gdk, Gio, GLib });
        const css = new Gtk.CssProvider();
        css.load_from_string(CSS);
        Gtk.StyleContext.add_provider_for_display(win.get_display(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        const styleCss = new Gtk.CssProvider();
        styleCss.load_from_string(STYLE_CSS);
        Gtk.StyleContext.add_provider_for_display(win.get_display(), styleCss, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1);

        const stack = new Gtk.Stack({
            transition_type: Gtk.StackTransitionType.SLIDE_LEFT_RIGHT,
            transition_duration: 160, hexpand: true, vexpand: true,
        });
        const tourScript = GLib.build_filenamev([ROOT, 'workspace-tour', 'run-tour.sh']);
        const look = pageLook();
        const pages = [
            pageLayout(presets), look, pageKeys(), pageExtras(),
            pageDone(tourOn() && GLib.file_test(tourScript, GLib.FileTest.IS_EXECUTABLE)
                ? () => startShellProgram([tourScript], 'tour').then(() => win.close()) : null),
        ];
        // Scrolls only when a page is too tall for the screen.
        pages.forEach((page, i) => stack.add_named(new Gtk.ScrolledWindow({
            child: page.widget, hscrollbar_policy: Gtk.PolicyType.NEVER, propagate_natural_height: true,
        }), String(i)));

        let index = 0;
        const last = pages.length - 1;
        const back = new Gtk.Button({ label: 'Back' });
        const next = new Gtk.Button();
        next.add_css_class('suggested-action');
        const skip = new Gtk.Button({ label: 'Skip', valign: Gtk.Align.CENTER, tooltip_text: 'Close this and keep everything as it was' });
        skip.add_css_class('flat');
        const dots = new Gtk.Box({ spacing: 7, valign: Gtk.Align.CENTER, accessible_role: Gtk.AccessibleRole.IMG });
        for (const _ of pages) {
            const dot = new Gtk.Box();
            dot.add_css_class('setup-dot');
            dots.append(dot);
        }

        const show = (to) => {
            index = to;
            pages[index].refresh?.();
            stack.set_visible_child_name(String(index));
            // No way back from the last page: everything is saved there, and leaving
            // from an earlier page would undo it.
            const canGoBack = index > 0 && index < last;
            back.set_opacity(canGoBack ? 1 : 0);
            back.set_sensitive(canGoBack);
            next.set_label(index === last ? 'Finish' : 'Next');
            skip.set_visible(index < last);
            let dot = dots.get_first_child();
            for (let i = 0; dot; i++, dot = dot.get_next_sibling()) {
                if (i === index) dot.add_css_class('now');
                else dot.remove_css_class('now');
            }
            dots.update_property([Gtk.AccessibleProperty.LABEL], [`Step ${index + 1} of ${pages.length}`]);
        };
        // Every way out of the wizard lands here exactly once. On the last page
        // everything is saved already, so leaving keeps it. Anywhere else it undoes
        // the previews.
        const thumbs = new Gio.Cancellable();
        let settled = false;
        const settle = () => {
            if (settled) return;
            settled = closing = true;
            cancelPreview();
            thumbs.cancel();
            if (index === last) {
                dropUndo();
                arrangeWorkspaces();
            } else {
                // The note stays when something could not go back. The next login tries again.
                const files = restore();
                restoreStyle().then((style) => { if (files && style) dropUndo(); }).catch(logError);
            }
            // Skipping still writes the marker: a user who dismissed the wizard has
            // answered the only question that matters, and being asked again at every
            // login would be a worse answer than none.
            markDone();
        };

        back.connect('clicked', () => show(Math.max(0, index - 1)));
        next.connect('clicked', () => {
            if (index === last) { win.close(); return; }
            if (index + 1 < last) { show(index + 1); return; }
            // Saved on the way to the last page, not after it: its buttons open
            // Settings, and what is changed there must not be written over.
            cancelPreview();
            if (apply()) { dropUndo(); show(last); return; }
            new Gtk.AlertDialog({
                message: 'Could not save your choices',
                detail: `Writing ${configPath} failed. Check permissions and free space.`,
            }).show(win);
        });
        skip.connect('clicked', () => win.close());

        const bar = new Gtk.CenterBox({ margin_top: 12, margin_bottom: 18, margin_start: 32, margin_end: 32,
                                        start_widget: back, center_widget: dots, end_widget: next });
        const root = new Gtk.Box({ orientation: VERTICAL });
        root.append(stack);
        root.append(bar);
        win.set_child(root);
        const header = new Gtk.HeaderBar();
        header.pack_start(skip);
        win.set_titlebar(header);
        win.set_default_widget(next);

        const keysDown = new Gtk.EventControllerKey();
        keysDown.connect('key-pressed', (_c, keyval) => {
            if (keyval !== Gdk.KEY_Escape) return false;
            win.close();
            return true;
        });
        win.add_controller(keysDown);
        // Skip, Escape, Finish and the window's own close button all end here.
        win.connect('close-request', () => {
            settle();
            return false;
        });
        // After the window is up: reading pictures must not hold it back.
        const mapped = win.connect('map', () => {
            win.disconnect(mapped);
            GLib.idle_add(GLib.PRIORITY_LOW, () => {
                look.fillWallpapers(thumbs).catch((e) => {
                    if (!thumbs.is_cancelled()) printerr(`workspace-setup: no wallpapers to show: ${e}`);
                });
                return GLib.SOURCE_REMOVE;
            });
        });

        show(0);
        win.present();
    });

    // Not run(): that would block this module, and no later import would finish.
    await app.runAsync(null);
}
