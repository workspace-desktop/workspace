// Extensions — manage the bar's extension ecosystem: everything discovered in
// both roots (built-in + user), install a third-party extension from a folder
// or .zip, scaffold a NEW one from the shipped template, open/uninstall.
// The bar hot-loads every change — nothing here needs a restart.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { confirmDialog } from '../lib/dialog.js';
import {
    page, group, row, dim, readFile, readConfig, activeConfig, defaultConfig, writeConfigPatch, runCmd, addRow, clearCard, ROOT,
    READ_TIMEOUT_MS, MUTATE_TIMEOUT_MS, mutateConfig, debounce, buttonRow,
} from '../lib/widgets.js';
import {
    DASH_DEFAULT, UNIT_DEFAULT, UNIT_RANGE, applyDashSize, dashItems, dashSizeNote, readDashSize,
} from '../lib/dash-size.js';
import { isSafeUuid, pickInstallDirs } from '../../workspace-bar/install-dirs.js';

const USER_DIR = GLib.build_filenamev([GLib.get_user_data_dir(), 'workspace', 'bar', 'extensions']);
const BUILTIN_DIR = GLib.build_filenamev([ROOT, 'workspace-bar', 'extensions']);
const TEMPLATE_DIR = GLib.build_filenamev([ROOT, 'workspace-bar', 'extension-template']);
// The other roots the bar loads from (workspace-bar/extensions.js is the authority on
// these until the shared-library extraction): where a DISTRIBUTION ships
// extensions, and extra per-session roots. Shown read-only here.
const SYSTEM_DIRS = [
    '/usr/local/share/workspace/extensions',
    '/usr/share/workspace/extensions',
];
const EXTRA_ROOTS = (GLib.getenv('WORKSPACE_EXTENSION_ROOTS') || '')
    .split(':')
    .map((p) => p.trim())
    .filter((p) => p && GLib.path_is_absolute(p));

// --- fs helpers (small, throwing; callers catch and surface) ----------------------------

function copyRecursive(srcPath, destPath) {
    const src = Gio.File.new_for_path(srcPath);
    const info = src.query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
    // Symlinks are never copied: an extension package must be self-contained
    // (and a link could smuggle content from — or later into — anywhere).
    if (info.get_file_type() === Gio.FileType.SYMBOLIC_LINK) return;
    if (info.get_file_type() === Gio.FileType.DIRECTORY) {
        GLib.mkdir_with_parents(destPath, 0o755);
        let en = null;
        try {
            en = src.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
            let child;
            while ((child = en.next_file(null))) {
                copyRecursive(
                    GLib.build_filenamev([srcPath, child.get_name()]),
                    GLib.build_filenamev([destPath, child.get_name()]));
            }
        } finally {
            try { en?.close(null); } catch (e) { /* closed */ }
        }
    } else {
        src.copy(Gio.File.new_for_path(destPath), Gio.FileCopyFlags.OVERWRITE, null, null);
    }
}

// What landed under `path` (itself included): whether anything is a symlink, and
// the bytes on disk. Walked NOFOLLOW so a link to a huge tree is a link, not a
// tree. The bytes are what was actually written — the listing's sizes are
// metadata the archive's author chose, so the cap is enforced against both.
function inspectTree(path, acc = { symlink: false, bytes: 0 }) {
    const f = Gio.File.new_for_path(path);
    const info = f.query_info('standard::type,standard::size', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
    const type = info.get_file_type();
    if (type === Gio.FileType.SYMBOLIC_LINK) { acc.symlink = true; return acc; }
    if (type !== Gio.FileType.DIRECTORY) { acc.bytes += info.get_size(); return acc; }
    let en = null;
    try {
        en = f.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        let child;
        while ((child = en.next_file(null))) {
            inspectTree(GLib.build_filenamev([path, child.get_name()]), acc);
            if (acc.symlink) return acc;
        }
    } finally {
        try { en?.close(null); } catch (e) { /* closed */ }
    }
    return acc;
}

function deleteRecursive(path) {
    const f = Gio.File.new_for_path(path);
    // NOFOLLOW: a symlinked directory must be deleted AS A LINK — following it
    // would recursively destroy the link's target.
    const info = f.query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
    if (info.get_file_type() === Gio.FileType.DIRECTORY) {
        let en = null;
        try {
            en = f.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
            let child;
            while ((child = en.next_file(null))) {
                deleteRecursive(GLib.build_filenamev([path, child.get_name()]));
            }
        } finally {
            try { en?.close(null); } catch (e) { /* closed */ }
        }
    }
    f.delete(null);
}

// A uuid becomes a DIRECTORY NAME under the user root — reject anything
// path-like before it can aim an install/delete at a parent directory.
// The bar pairs `.old-*` copies with the same rule (install-dirs.js).
const safeUuid = isSafeUuid;

function readManifest(dir) {
    try {
        const m = JSON.parse(readFile(GLib.build_filenamev([dir, 'metadata.json'])));
        if (!m || typeof m !== 'object' || !safeUuid(m.uuid)) return null;
        if (m.name !== undefined && typeof m.name !== 'string') m.name = String(m.name);
        return m;
    } catch (e) {
        return null;
    }
}

// `strict` makes a root that exists but cannot be read throw instead of
// looking empty. A root that does not exist is empty either way.
function scanRoot(root, origin, { strict = false, keepDotNames = false } = {}) {
    const out = [];
    let en = null;
    try {
        const dir = Gio.File.new_for_path(root);
        en = dir.enumerate_children('standard::name,standard::type', Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = en.next_file(null))) {
            if (info.get_file_type() !== Gio.FileType.DIRECTORY) continue;
            const path = GLib.build_filenamev([root, info.get_name()]);
            const manifest = readManifest(path);
            out.push({
                path,
                origin,
                uuid: manifest?.uuid || info.get_name(),
                name: manifest?.name || info.get_name(),
                description: manifest?.description || (manifest ? '' : 'metadata.json is missing or invalid, so the bar skips this extension'),
                version: manifest?.version || '',
                broken: !manifest,
                _dirName: info.get_name(),
                _manifestUuid: manifest?.uuid ?? null,
            });
        }
    } catch (e) {
        const absent = e instanceof GLib.Error && (e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND) ||
            e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_DIRECTORY));
        if (strict && !absent) throw new Error(`${root} could not be read (${e.message})`);
    } finally {
        try { en?.close(null); } catch (e) { /* closed */ }
    }
    // The same folders the bar loads (workspace-bar/install-dirs.js): a placeInUserDir
    // `.old-*` copy shows only when it is the only copy of its uuid, and every other
    // dot name, `.staging-*` included, never shows. The archive scan keeps them all.
    const keep = keepDotNames ? null : new Set(pickInstallDirs(
        out.map((e) => ({ name: e._dirName, uuid: e._manifestUuid }))));
    return out
        .filter((e) => !keep || keep.has(e._dirName))
        .map(({ _dirName, _manifestUuid, ...e }) => e);
}

// Where each uuid is placed, from the live config (for the "where is it" note).
function placements() {
    const cfg = activeConfig();
    const map = new Map(); // uuid -> [bar names]
    if (cfg === 'corrupt' || !Array.isArray(cfg.bars)) return map;
    for (const bar of cfg.bars) {
        if (!bar || typeof bar !== 'object') continue; // hand-edited [null] entry
        for (const it of bar.items || []) {
            if (!it?.uuid || it.enabled === false) continue;
            const list = map.get(it.uuid) || [];
            list.push(bar.name || bar.id || 'bar');
            map.set(it.uuid, list);
        }
    }
    return map;
}

const slug = (name) => name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'extension';

function scaffold(name) {
    const uuid = `${slug(name)}@user`;
    const dest = GLib.build_filenamev([USER_DIR, uuid]);
    if (GLib.file_test(dest, GLib.FileTest.EXISTS)) {
        throw new Error(`${uuid} already exists in your extensions folder.`);
    }
    GLib.mkdir_with_parents(dest, 0o755);
    try {
        for (const f of ['metadata.json', 'extension.js']) {
            const src = readFile(GLib.build_filenamev([TEMPLATE_DIR, f]));
            if (src === null) throw new Error(`Template missing (${TEMPLATE_DIR}/${f}).`);
            // metadata.json needs a JSON-safe name (quotes/backslashes escaped);
            // the JS file only uses the name in comments, raw is fine there.
            const safeName = f === 'metadata.json' ? JSON.stringify(name).slice(1, -1) : name;
            if (!GLib.file_set_contents(
                GLib.build_filenamev([dest, f]),
                src.replace(/@UUID@/g, () => uuid).replace(/@NAME@/g, () => safeName))) {
                throw new Error(`Could not write ${uuid}/${f}.`);
            }
        }
    } catch (e) {
        // A half-written scaffold would be discovered as a broken extension AND
        // block every retry on the exists pre-check above — clean it up.
        try { deleteRecursive(dest); } catch (e2) { /* best effort */ }
        throw e;
    }
    return { uuid, dest };
}

// An extension is a few scripts and icons. An archive that unpacks to more
// than this is not one, and is not worth filling /tmp for.
const MAX_UNPACKED_BYTES = 64 * 1024 * 1024;
// Bytes are not the only thing an archive can exhaust: thousands of empty
// members cost inodes and directory entries under /tmp while staying under the
// byte cap. No extension has more than a few dozen files.
const MAX_ARCHIVE_MEMBERS = 2048;

// The archive's members with their types, from whichever tool is installed:
// `{ tool, names, entries: [{ link, size }] }`. Names come from the plain
// listing; type and size from the long one (`bsdtar -tv`: `lrwxrwxrwx … a -> b`,
// `unzip -Z`: `lrwxrwxrwx  2.0 unx   13 …`), both of which put the type in
// column one. Throws when neither tool can read the archive.
async function listArchive(zipPath) {
    for (const [tool, plain, long] of [['bsdtar', ['-tf'], ['-tvf']], ['unzip', ['-Z1'], ['-Z']]]) {
        const names = await runCmd([tool, ...plain, zipPath], { timeoutMs: READ_TIMEOUT_MS });
        if (!names.ok) continue;
        const verbose = await runCmd([tool, ...long, zipPath], { timeoutMs: READ_TIMEOUT_MS });
        if (!verbose.ok) continue;
        const entries = [];
        for (const line of verbose.stdout.split('\n')) {
            // Mode string first, then whitespace-separated columns; unzip -Z
            // also prints a header and a totals line, which don't match.
            const m = line.match(/^([-dlbcps?])[rwxstST-]{9}\s+(.*)$/);
            if (!m) continue;
            const cols = m[2].trim().split(/\s+/);
            // bsdtar -tv: links uid gid SIZE …; unzip -Z: ver os SIZE …
            const size = parseInt(cols[tool === 'bsdtar' ? 3 : 2], 10);
            entries.push({
                link: m[1] === 'l' || / -> /.test(line),
                size: Number.isFinite(size) ? size : 0,
            });
        }
        return { tool, names: names.stdout.split('\n').map((n) => n.trim()).filter(Boolean), entries };
    }
    throw new Error('Could not read the archive (neither bsdtar nor unzip is available).');
}

// The path as the kernel sees it: every symlink component resolved, so the
// ownership walk below looks at the directories that really hold the files and
// not at the names that point there. From the first component that does not
// exist, the rest of the path is kept as given. Every symlink followed on the
// way is reported too, so its own parents can be judged. Another account can
// re-point an alias that sits in its directory, whatever the alias points at
// today. Returns `null` for a link loop.
function realPath(path, links = []) {
    // Components are resolved IN FILESYSTEM ORDER: a `..` applies to whatever the
    // components before it resolved to, links included, never to the name as
    // written. Normalising `..` away first (canonicalize_filename does) would
    // turn `pivot/../checkout` with `pivot -> /srv/shared/sub` into a different
    // directory than the kernel opens.
    const queue = path.split('/').filter(Boolean);
    let cur = '/';
    let hops = 0;
    while (queue.length) {
        const part = queue.shift();
        if (part === '.') continue;
        if (part === '..') { cur = GLib.path_get_dirname(cur); continue; }
        const next = GLib.build_filenamev([cur, part]);
        let info;
        try {
            info = Gio.File.new_for_path(next).query_info(
                'standard::is-symlink,standard::symlink-target',
                Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS,
                null
            );
        } catch (e) {
            return { path: GLib.build_filenamev([next, ...queue]), links }; // absent from here on
        }
        if (info.get_is_symlink()) {
            if (++hops > 40) return null;
            links.push(next);
            const target = info.get_symlink_target() || '';
            if (GLib.path_is_absolute(target)) cur = '/';
            queue.unshift(...target.split('/').filter(Boolean));
            continue;
        }
        cur = next;
    }
    return { path: cur, links };
}

// One path component and everything above it, NOT following links: owned by
// root or by the user, and (for a directory) not group/other-writable, except
// a sticky world-writable directory such as /tmp where others may create
// entries but cannot rename or remove ours. Absent components are skipped:
// the ancestors that exist decide. Returns the reason it fails, or null.
function chainProblem(path, { strictLeaf = false } = {}) {
    let p = path;
    let leaf = true;
    for (;;) {
        let info;
        try {
            info = Gio.File.new_for_path(p).query_info(
                'unix::mode,owner::user,standard::type,standard::is-symlink',
                Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS,
                null
            );
        } catch (e) {
            info = null;
        }
        if (info) {
            const owner = info.get_attribute_string('owner::user');
            if (owner !== 'root' && owner !== GLib.get_user_name()) return `${p} is owned by ${owner}`;
            if (!info.get_is_symlink()) {
                if (info.get_file_type() !== Gio.FileType.DIRECTORY) return `${p} is not a directory`;
                const mode = info.get_attribute_uint32('unix::mode');
                // The sticky exception is for ANCESTORS (/tmp): others may add
                // entries there but not touch ours. The leaf is where the entries
                // ARE, so a sticky writable root still lets another account add
                // an extension of its own to it. No exception there.
                if (mode & 0o022 && !(mode & 0o1000 && !(strictLeaf && leaf))) return `${p} is group/other-writable`;
            }
        }
        leaf = false;
        const parent = GLib.path_get_dirname(p);
        if (parent === p) return null;
        p = parent;
    }
}

// The bar's rule (workspace-bar/extensions.js trustedRoot), kept identical to it
// until the shared library extraction. A root is only as trustworthy as the
// directories above it. If another account can write to the root or any
// ancestor, it can swap the extension directory between the trust check and
// the import. Three chains are judged: the path as written, every symlink
// followed on the way (each with its own parents), and the resolved path.
// Returns the resolved path to use as the root, or throws with the reason.
export function trustedRoot(root) {
    const resolved = realPath(root);
    if (!resolved) throw new Error(`${root}: symlink loop`);
    for (const chain of resolved.links) {
        const problem = chainProblem(chain);
        if (problem) throw new Error(problem);
    }
    for (const chain of [root, resolved.path]) {
        const problem = chainProblem(chain, { strictLeaf: true });
        if (problem) throw new Error(problem);
    }
    return resolved.path;
}

// The extra roots the bar loads, as the directories they resolve to: the
// WORKSPACE_EXTENSION_ROOTS entries trustedRoot accepts, without duplicates and
// without the fixed roots (built-in, system, user), which keep their own rank
// (workspace-bar/extensions.js EXTRA_ROOTS). A fixed root is matched in every
// spelling that reaches the same directory: as written, canonicalised, and
// resolved through links. Listing the user dir as an extra root must not make
// the user's own installs look shipped. `onIgnored(path, error)` hears about
// each root trustedRoot refuses.
export function loadedExtraRoots({ onIgnored = () => {} } = {}) {
    const fixed = new Set();
    for (const f of [BUILTIN_DIR, ...SYSTEM_DIRS, USER_DIR]) {
        fixed.add(f);
        fixed.add(GLib.canonicalize_filename(f, null));
        const real = realPath(f);
        if (real) fixed.add(real.path);
    }
    const out = [];
    for (const p of EXTRA_ROOTS) {
        let resolved;
        try {
            resolved = trustedRoot(p);
        } catch (e) {
            onIgnored(p, e);
            continue;
        }
        if (!fixed.has(resolved) && !out.includes(resolved)) out.push(resolved);
    }
    return out;
}

// The uuids that ship with the shell, the distribution or the session: every
// extension in the built-in, system and loaded extra roots, by manifest uuid
// and by folder name, since the bar keys on the manifest and the folder name
// is the convention. A user copy outranks all of these roots in the bar.
// Throws when a root exists but cannot be read: a partial list would let a
// registry take a uuid it was never checked against.
function builtinUuids() {
    const strict = { strict: true };
    const out = new Set();
    for (const e of [
        scanRoot(BUILTIN_DIR, 'built-in', strict),
        ...SYSTEM_DIRS.map((r) => scanRoot(r, 'system', strict)),
        ...loadedExtraRoots().map((r) => scanRoot(r, 'extra', strict)),
    ].flat()) {
        out.add(e.uuid);
        out.add(GLib.path_get_basename(e.path));
    }
    return out;
}

// builtinUuids, or the Error it threw. registryRefusal refuses every uuid when
// it gets an Error, so a listing still shows the entries but offers none.
export function reservedUuids() {
    try {
        return builtinUuids();
    } catch (e) {
        return e;
    }
}

// A registry download may not take a built-in's uuid. A user copy of a built-in
// overrides it, which is fine when the user picked the file, but a registry
// entry named "Weather" must not be able to replace system-control@workspace.
// The @workspace suffix is the project's own namespace, so it is refused in any
// letter case, even when this install does not ship that uuid yet.
// Returns why a registry entry with this uuid is refused, as a phrase that
// follows "This registry entry", or null when it may install. Pass `builtins`
// (from reservedUuids) to check many entries against one scan of the roots.
export function registryRefusal(uuid, builtins = reservedUuids()) {
    if (!safeUuid(uuid)) return 'has an invalid uuid';
    if (builtins instanceof Error) return `cannot be checked, because ${builtins.message}`;
    if (builtins.has(uuid)) return `uses the uuid ${uuid}, which a built-in, system or session extension already has`;
    if (uuid.toLowerCase().endsWith('@workspace')) return `uses the uuid ${uuid}, and the @workspace namespace is reserved for the shell's own extensions`;
    return null;
}

export function registryMayInstall(uuid, builtins = reservedUuids()) {
    return registryRefusal(uuid, builtins) === null;
}

// `expectUuid`, when set, is the uuid the caller was promised (a registry
// entry's). The archive's own manifest must name the same uuid, or nothing is
// installed. Local installs leave it unset: the user chose that file.
async function installZip(zipPath, { expectUuid = null } = {}) {
    // Extract to a staging dir, find the extension root (the dir containing
    // metadata.json — either the zip root or a single top-level folder), then
    // move it into place under its uuid.
    // ZIP-SLIP guard: entry paths come from the (untrusted) archive — refuse
    // absolute paths and any '..' segment BEFORE extraction, or an entry like
    // ../../.config/autostart/evil.desktop would land outside staging.
    const listing = await listArchive(zipPath);
    for (const p of listing.names) {
        if (p.startsWith('/') || p.split('/').includes('..') || p.includes('\\')) {
            throw new Error('Archive rejected: it contains absolute or parent-directory paths.');
        }
    }
    // LINK guard: a symlink member is a path that points OUTSIDE staging once it
    // exists — `link -> ~/.config/autostart` followed by `link/evil.desktop`.
    // libarchive refuses to extract through a link it just made and unzip
    // defers links to the end, so neither takes the bait today; this makes the
    // install depend on its own rule rather than on the extractor's defaults,
    // or on which extractor happens to be installed. An extension has no use for
    // a link anyway (copyRecursive drops them). Hard links are stored as plain
    // files in zip, so the type column covers everything that can alias a path.
    if (listing.entries.length > MAX_ARCHIVE_MEMBERS) {
        throw new Error(`Archive rejected: it has ${listing.entries.length} members (limit ${MAX_ARCHIVE_MEMBERS}).`);
    }
    let total = 0;
    for (const e of listing.entries) {
        if (e.link) throw new Error('Archive rejected: it contains symbolic links.');
        total += e.size;
    }
    if (total > MAX_UNPACKED_BYTES) {
        throw new Error(`Archive rejected: it unpacks to ${Math.round(total / 1048576)} MB (limit ${MAX_UNPACKED_BYTES / 1048576} MB).`);
    }
    const freshStaging = () => {
        const dir = GLib.build_filenamev([GLib.get_tmp_dir(), `workspace-ext-install-${GLib.uuid_string_random()}`]);
        GLib.mkdir_with_parents(dir, 0o700);
        return dir;
    };
    let staging = freshStaging();
    try {
        let res = await runCmd(['bsdtar', '-xf', zipPath, '-C', staging], { timeoutMs: MUTATE_TIMEOUT_MS });
        if (!res.ok) {
            // A fresh directory for the fallback: bsdtar may have half-filled
            // this one before failing, and unzip must not build on that.
            try { deleteRecursive(staging); } catch (e) { /* best effort */ }
            staging = freshStaging();
            res = await runCmd(['unzip', '-o', zipPath, '-d', staging], { timeoutMs: MUTATE_TIMEOUT_MS });
        }
        if (!res.ok) {
            throw new Error('Could not extract the archive (neither bsdtar nor unzip is available).');
        }
        // Whatever the listing said: nothing that landed may be a link, and what
        // landed must fit the cap — the listing's sizes came from the archive.
        const landed = inspectTree(staging);
        if (landed.symlink) {
            throw new Error('Archive rejected: extracting it produced a symbolic link.');
        }
        if (landed.bytes > MAX_UNPACKED_BYTES) {
            throw new Error(`Archive rejected: it unpacked to ${Math.round(landed.bytes / 1048576)} MB (limit ${MAX_UNPACKED_BYTES / 1048576} MB).`);
        }
        let extRoot = staging;
        if (!readManifest(extRoot)) {
            // Inside the unpacked archive, not an extension root: keep any name.
            const entries = scanRoot(staging, 'staging', { keepDotNames: true });
            const found = entries.find((e) => !e.broken);
            if (!found) throw new Error('No metadata.json found in the archive.');
            extRoot = found.path;
        }
        const manifest = readManifest(extRoot);
        if (expectUuid !== null && manifest.uuid !== expectUuid) {
            throw new Error(`The registry lists this extension as ${expectUuid}, but the download contains ${manifest.uuid}. Nothing was installed.`);
        }
        await placeInUserDir(extRoot, manifest.uuid);
        return manifest;
    } finally {
        try { deleteRecursive(staging); } catch (e) { /* best effort */ }
    }
}

// Copy into a sibling staging dir, normalize permissions (the bar's trust
// gate rejects group/world-writable files, which zips readily carry), THEN
// swap: the previous working copy is only removed once the new one fully
// landed — a failed copy can't destroy an installed extension.
async function placeInUserDir(srcRoot, uuid) {
    GLib.mkdir_with_parents(USER_DIR, 0o755);
    const staging = GLib.build_filenamev([USER_DIR, `.staging-${GLib.uuid_string_random()}`]);
    // Private from the start: the copy keeps the source's file modes until the
    // chmod below, and a group- or other-writable file in a directory others can
    // enter could be rewritten after the uuid check, or held open for writing
    // past the chmod. Nobody else can enter a 0700 directory. copyRecursive
    // fills the existing directory and leaves its mode alone.
    if (GLib.mkdir(staging, 0o700) !== 0) throw new Error('Could not create a staging folder for the install.');
    try {
        copyRecursive(srcRoot, staging);
        // The staged copy DROPS symlinks (copyRecursive refuses them), so a
        // source whose metadata.json was a symlink stages without a manifest —
        // re-validate the staging dir, not just the source, before swapping.
        const staged = readManifest(staging);
        if (!staged) {
            throw new Error('Staged copy has no valid metadata.json (symlinked or unreadable in the source?).');
        }
        // The copy is what lands, so its uuid is the one that must match the
        // folder it lands in. A source folder edited between the caller's read
        // and this copy would otherwise install uuid B under the name A.
        if (staged.uuid !== uuid) {
            throw new Error(`The extension changed while it was being copied: it now says ${staged.uuid}, not ${uuid}. Nothing was installed.`);
        }
        // The bar's trust gate refuses group/world-writable files; a silently
        // failed chmod would install an extension the bar then won't load.
        const chmod = await runCmd(['chmod', '-R', 'go-w', staging], { timeoutMs: MUTATE_TIMEOUT_MS });
        if (!chmod.ok) throw new Error('Could not normalize permissions on the staged copy.');
        const dest = GLib.build_filenamev([USER_DIR, uuid]);
        if (GLib.file_test(dest, GLib.FileTest.IS_SYMLINK)) {
            throw new Error('Refusing to replace a symlinked extension directory.');
        }
        // Non-destructive swap: park the working copy aside, move the staged
        // install into place, THEN drop the old copy — a failed move must not
        // leave the user with nothing installed. On failure the old copy is
        // restored.
        const old = GLib.file_test(dest, GLib.FileTest.EXISTS)
            ? GLib.build_filenamev([USER_DIR, `.old-${GLib.uuid_string_random()}`])
            : null;
        if (old) {
            if (!Gio.File.new_for_path(dest).move(
                Gio.File.new_for_path(old), Gio.FileCopyFlags.NONE, null, null)) {
                throw new Error('Could not set aside the previous install.');
            }
        }
        try {
            if (!Gio.File.new_for_path(staging).move(
                Gio.File.new_for_path(dest), Gio.FileCopyFlags.NONE, null, null)) {
                throw new Error('Could not move the staged install into place.');
            }
        } catch (e) {
            if (old) {
                try {
                    Gio.File.new_for_path(old).move(
                        Gio.File.new_for_path(dest), Gio.FileCopyFlags.NONE, null, null);
                } catch (e2) { /* the .old- copy stays for manual recovery */ }
            }
            throw e;
        }
        if (old) {
            // A stray .old- copy is not harmless: when no real folder of its uuid
            // is left (an uninstall later), the bar and this page take it as the
            // install again (workspace-bar/install-dirs.js) and bring the old version
            // back. Say so in the log; deleting it by hand is the fix.
            try {
                deleteRecursive(old);
            } catch (e) {
                logError(e, `workspace-settings: could not delete the replaced copy ${old}; remove it by hand, or uninstalling ${uuid} later brings it back`);
            }
        }
    } catch (e) {
        try { deleteRecursive(staging); } catch (e2) { /* best effort */ }
        throw e;
    }
}

async function installFolder(srcPath) {
    const manifest = readManifest(srcPath);
    if (!manifest) throw new Error('That folder has no valid metadata.json.');
    // Installing an extension onto itself would delete the source mid-copy.
    const dest = GLib.build_filenamev([USER_DIR, manifest.uuid]);
    const canon = (p) => { try { return Gio.File.new_for_path(p).resolve_relative_path('.').get_path(); } catch (e) { return p; } };
    if (canon(srcPath) === canon(dest)) {
        throw new Error('That folder is already the installed copy.');
    }
    await placeInUserDir(srcPath, manifest.uuid);
    return manifest;
}

// --- registry client (see docs/extension-registry.md) -----------------------------------

const MAX_INDEX_BYTES = 4 * 1024 * 1024;
const MAX_INDEX_ENTRIES = 5000;

// The index URLs consulted, in order: `$WORKSPACE_EXTENSION_INDEX` first when set
// (a dev override), then `extensions.registries` from config.json, which is how a
// distro or a team points the shell at their extension set. The project has no
// registry of its own yet, so with neither set the list is empty and the Browse
// button stays hidden. First registry to offer a uuid wins, so the order is a
// priority.
export function registryUrls() {
    const urls = [];
    const env = GLib.getenv('WORKSPACE_EXTENSION_INDEX');
    if (env) urls.push(env);
    // The user's config first; a machine with none (or none saying `extensions`)
    // falls back to the EFFECTIVE document the shell itself would run on — the
    // system-wide /etc/xdg file, then the in-tree default — so a distro's
    // registries apply before the user ever writes a config of their own.
    const user = readConfig();
    let list = user && typeof user === 'object' ? user.extensions?.registries : null;
    if (!Array.isArray(list)) {
        const sys = defaultConfig();
        list = sys && typeof sys === 'object' ? sys.extensions?.registries : null;
    }
    if (Array.isArray(list)) {
        for (const u of list) if (typeof u === 'string' && u) urls.push(u);
    }
    return [...new Set(urls)];
}

// A registry URL is trusted only over https, or over plain http to THIS
// machine. Parsed, not prefix-matched: `http://127.0.0.1:80@evil/index.json`
// starts with the loopback prefix and goes to evil. Userinfo is
// refused outright; nothing legitimate here carries credentials in the URL.
const LOOPBACK_HOSTS = new Set(['127.0.0.1', '::1', 'localhost']);
export function registryUrlAllowed(url) {
    let uri;
    try {
        uri = GLib.Uri.parse(url, GLib.UriFlags.NONE);
    } catch (e) {
        return false;
    }
    if (uri.get_userinfo() !== null) return false;
    const scheme = uri.get_scheme();
    const host = (uri.get_host() || '').toLowerCase();
    if (scheme === 'https') return host.length > 0;
    if (scheme === 'http') return LOOPBACK_HOSTS.has(host);
    return false;
}

export async function fetchIndex() {
    // curl over each index: universally present, HTTPS handled by the system.
    // One unreachable registry must not hide the others; ALL unreachable is an
    // error worth showing.
    const entries = [];
    const seen = new Set();
    const errors = [];
    let reachable = 0;
    const urls = registryUrls();
    if (!urls.length) {
        throw new Error('No extension registry is configured. Add one under extensions.registries in config.json.');
    }
    for (const url of urls) {
        // The INDEX must be as trustworthy as the downloads it points at: it
        // carries the url AND the checksum, so a plain-http index hands both to
        // whoever owns the network. Same rule as installFromRegistry — https,
        // with the loopback exception for a local dev registry.
        if (!registryUrlAllowed(url)) {
            errors.push(`${url}: registry indexes must be https (or http to this machine)`);
            continue;
        }
        try {
            // -L follows redirects, and curl follows them to plain http by
            // default; that would hand the index to whoever owns the network
            // after all. Redirects may only land on https.
            // Bounded in bytes as well as in time: an index is a few KB per
            // extension, so a registry answering with more than this is not one,
            // and a list longer than this would only be a way to fill memory.
            const res = await runCmd(['curl', '-fsSL', '--proto-redir', '=https', '--max-time', '15',
                '--max-filesize', String(MAX_INDEX_BYTES), url]);
            if (!res.ok) throw new Error('unreachable');
            if (res.stdout.length > MAX_INDEX_BYTES) throw new Error('index too large');
            const idx = JSON.parse(res.stdout);
            if (!idx || !Array.isArray(idx.extensions)) throw new Error('malformed index');
            reachable += 1;
            for (const e of idx.extensions.slice(0, MAX_INDEX_ENTRIES)) {
                if (!e || typeof e !== 'object' || typeof e.uuid !== 'string') continue;
                // Only an INSTALLABLE entry may claim a uuid: one without a url
                // and checksum can never install, and letting it occupy the slot
                // would hide a later registry's complete offer of the same uuid.
                if (typeof e.url !== 'string' || typeof e.sha256 !== 'string') continue;
                if (seen.has(e.uuid)) continue; // the earlier registry wins
                seen.add(e.uuid);
                entries.push({ ...e, registry: url });
            }
        } catch (e) {
            errors.push(`${url}: ${e.message}`);
        }
    }
    // An empty-but-reachable registry is a valid answer; NO reachable registry is
    // the error (with every reason).
    if (!reachable && errors.length) {
        throw new Error(`No extension registry was reachable.\n${errors.join('\n')}`);
    }
    return entries;
}

export async function installFromRegistry(entry) {
    if (!entry.url || !entry.sha256) throw new Error('Registry entry is missing url/sha256.');
    if (!safeUuid(entry.uuid)) throw new Error('The registry entry has no valid uuid, so it was not installed.');
    // Checked before the download as well as by the uuid match after it: an
    // entry that claims a built-in's uuid is refused without fetching anything.
    const refusal = registryRefusal(entry.uuid);
    if (refusal) throw new Error(`This registry entry ${refusal}. Nothing was installed.`);
    // https only — except loopback, so a local dev registry works.
    if (!registryUrlAllowed(entry.url)) {
        throw new Error('Registry downloads must be https (or http to this machine).');
    }
    const tmp = GLib.build_filenamev([GLib.get_tmp_dir(), `workspace-registry-${GLib.uuid_string_random()}.zip`]);
    try {
        // Same cap as the unpacked size: an index that points at something
        // larger than an extension is wrong, or hostile, either way not for /tmp.
        // Same rule for the download: a redirect may only land on https.
        const res = await runCmd(['curl', '-fsSL', '--proto-redir', '=https', '--max-time', '60',
            '--max-filesize', String(MAX_UNPACKED_BYTES), '-o', tmp, entry.url]);
        if (!res.ok) throw new Error('Download failed.');
        const [ok, bytes] = GLib.file_get_contents(tmp);
        if (!ok) throw new Error('Could not read the download.');
        const sum = GLib.compute_checksum_for_bytes(GLib.ChecksumType.SHA256, bytes);
        if (sum !== entry.sha256.toLowerCase()) {
            throw new Error('Checksum mismatch. The download does not match the registry, so it was not installed.');
        }
        return await installZip(tmp, { expectUuid: entry.uuid });
    } finally {
        try { Gio.File.new_for_path(tmp).delete(null); } catch (e) { /* gone */ }
    }
}

function build(ctx) {
    const { widget, box } = page('Extensions',
        'Bar widgets are extensions that reload immediately without restarting.');

    const status = dim('');
    const listHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });

    const openFolder = (path) => {
        try {
            Gio.AppInfo.launch_default_for_uri(GLib.filename_to_uri(path, null), null);
        } catch (e) {
            ctx.oops(`Could not open ${path}: ${e.message}`);
        }
    };

    // The Dash's size, shown while a Dash is placed on a bar. Each change is
    // written to its items[].settings after the value rests, and the bar
    // reloads the Dash with it.
    const pending = new Set();
    const flushPending = () => {
        for (const d of pending) d.flush();
        pending.clear();
    };
    ctx.onTeardown(flushPending);
    // The size rows' subtitles, by axis: { label, plain }. Updated after each
    // save, so the "different sizes" note goes once the Dashes match.
    const dashNotes = new Map();
    const refreshDashNotes = () => {
        const cfg = activeConfig();
        if (cfg === 'corrupt') return;
        const size = readDashSize(cfg);
        for (const [key, { label, plain }] of dashNotes) label?.set_label(dashSizeNote(size[key], plain));
    };
    const saveDash = (key, value, unit) => {
        if (!mutateConfig((cfg) => applyDashSize(cfg, key, value, unit))) {
            ctx.oops('Could not save the Dash size. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');
            return;
        }
        refreshDashNotes();
    };
    const dashSizeGroup = () => {
        const size = readDashSize(activeConfig());
        const axisRow = (key, title, subtitle) => {
            const cur = size[key];
            const spin = Gtk.SpinButton.new_with_range(...UNIT_RANGE[key][cur.unit], 1);
            spin.set_value(cur.value);
            const unit = Gtk.DropDown.new_from_strings(['px', '% of screen']);
            unit.set_selected(cur.unit === '%' ? 1 : 0);
            const unitOf = () => (unit.get_selected() === 1 ? '%' : 'px');
            const save = debounce(() => saveDash(key, spin.get_value_as_int(), unitOf()), 400);
            pending.add(save);
            let quiet = false;
            spin.connect('value-changed', () => {
                if (!quiet) save.call();
            });
            unit.connect('notify::selected', () => {
                // A new unit starts from its usual value: 60% of the screen
                // has nothing to do with the old number of px.
                const u = unitOf();
                quiet = true;
                spin.set_range(...UNIT_RANGE[key][u]);
                spin.set_value(UNIT_DEFAULT[key][u]);
                quiet = false;
                save.call();
            });
            const box = new Gtk.Box({ spacing: 6 });
            box.append(spin);
            box.append(unit);
            const r = row(title, dashSizeNote(cur, subtitle), box);
            dashNotes.set(key, { label: r._subtitle, plain: subtitle });
            return r;
        };
        const g = group('Dash size', []);
        addRow(g._card, axisRow('width', 'Width',
            'Pixels, or a percentage of the free width beside the bar on the screen the Dash opens on'));
        addRow(g._card, axisRow('height', 'Height',
            'Pixels, or a percentage of the free height beside the bar. Never larger than that space'));
        addRow(g._card, buttonRow('Default size', `${DASH_DEFAULT.width} × ${DASH_DEFAULT.height} px, as in Unity`, 'Reset', () => {
            flushPending();
            const ok = mutateConfig((cfg) => applyDashSize(cfg, 'width', null) && applyDashSize(cfg, 'height', null));
            if (!ok) ctx.oops('Could not reset the Dash size. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');
            rebuild();
        }));
        return g;
    };

    const rebuild = () => {
        flushPending();
        clearCard(listHolder);
        const user = scanRoot(USER_DIR, 'user');
        const builtin = scanRoot(BUILTIN_DIR, 'built-in');
        const system = [
            ...SYSTEM_DIRS.flatMap((r) => scanRoot(r, 'system')),
            ...EXTRA_ROOTS.flatMap((r) => scanRoot(r, 'extra')),
        ];
        // A broken user directory overrides nothing: the bar skips it and loads
        // the copy below, so it must not be reported as "overridden by your copy".
        const userUuids = new Set(user.filter((e) => !e.broken).map((e) => e.uuid));
        const placed = placements();

        // Settings of a placed extension come first, above the long lists.
        const cfg = activeConfig();
        if (cfg !== 'corrupt' && dashItems(cfg).length) listHolder.append(dashSizeGroup());

        const entryRow = (e) => {
            const controls = new Gtk.Box({ spacing: 6 });
            // An icon next to the trash icon, so the row's actions read as one set.
            const open = new Gtk.Button({ icon_name: 'folder-open-symbolic', tooltip_text: 'Open folder' });
            open.add_css_class('flat');
            open.connect('clicked', () => openFolder(e.path));
            controls.append(open);
            if (e.origin === 'user') {
                const del = new Gtk.Button({ icon_name: 'user-trash-symbolic' });
                del.add_css_class('flat');
                del.connect('clicked', () => {
                    confirmDialog(ctx.getWindow(), {
                        message: `Uninstall "${e.name}"?`,
                        detail: `Deletes ${e.path}. The bar unloads it immediately.`,
                        action: 'Uninstall',
                    }).then((confirmed) => {
                        if (!confirmed) return;
                        try {
                            deleteRecursive(e.path);
                            rebuild();
                        } catch (err) {
                            ctx.oops(`Could not uninstall ${e.name}: ${err.message}`);
                        }
                    });
                });
                controls.append(del);
            }
            const where = placed.get(e.uuid);
            const bits = [e.version ? `v${e.version}` : null,
                where?.length ? `on ${where.join(', ')}` : null,
                e.origin !== 'user' && userUuids.has(e.uuid) ? 'overridden by your copy' : null,
                e.origin === 'system' || e.origin === 'extra' ? `${e.origin}: ${GLib.path_get_dirname(e.path)}` : null]
                .filter(Boolean).join(' · ');
            const subtitle = `${e.description}${bits ? `\n${bits}` : ''}`;
            const r = row(e.name, subtitle, controls);
            if (e.broken) r.add_css_class('dim-label');
            return r;
        };

        if (user.length) {
            const g = group('Your extensions', []);
            for (const e of user.sort((a, b) => a.name.localeCompare(b.name))) addRow(g._card, entryRow(e));
            listHolder.append(g);
        }
        if (system.length) {
            // What the distribution (or an extra root) ships: read-only here.
            const g3 = group('System-wide', []);
            for (const e of system.sort((a, b) => a.name.localeCompare(b.name))) addRow(g3._card, entryRow(e));
            listHolder.append(g3);
        }
        const g2 = group('Built-in', []);
        for (const e of builtin.sort((a, b) => a.name.localeCompare(b.name))) addRow(g2._card, entryRow(e));
        listHolder.append(g2);
    };

    // --- toolbar: install / create ---
    const bar = new Gtk.Box({ spacing: 8 });
    // One install at a time: two interleaved installs of the same uuid would
    // race the delete/copy pair.
    let installing = false;
    const guarded = (fn) => async (...a) => {
        if (installing) return;
        installing = true;
        try { await fn(...a); } finally { installing = false; }
    };
    const install = new Gtk.Button({ label: 'Install…' });
    install.add_css_class('suggested-action');
    install.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Install extension (.zip or folder)' });
        dialog.open(ctx.getWindow(), null, guarded(async (d, res) => {
            try {
                const path = d.open_finish(res)?.get_path();
                if (!path) return;
                const manifest = path.endsWith('.zip')
                    ? await installZip(path)
                    : await installFolder(path);
                status.set_label(`Installed ${manifest.name}, ID ${manifest.uuid}. Auto-mount bars show it now. Add it to other bars from the bar editor.`);
                rebuild();
            } catch (e) {
                if (!`${e}`.includes('Dismissed')) ctx.oops(`Install failed: ${e.message}`);
            }
        }));
    });
    const newBtn = new Gtk.Button({ label: 'New extension…' });
    newBtn.connect('clicked', () => {
        // Small name prompt.
        const w = new Gtk.Window({
            css_classes: ['workspace-settings', 'settings-dialog'],
            transient_for: ctx.getWindow(), modal: true, title: 'New extension', default_width: 360,
        });
        const v = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL, spacing: 12,
            margin_top: 18, margin_bottom: 18, margin_start: 18, margin_end: 18,
        });
        v.append(new Gtk.Label({ label: 'Name your extension:', xalign: 0 }));
        const entry = new Gtk.Entry({ placeholder_text: 'e.g. "Coffee Timer"' });
        v.append(entry);
        const btns = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
        const cancel = new Gtk.Button({ label: 'Cancel' });
        const create = new Gtk.Button({ label: 'Create' });
        create.add_css_class('suggested-action');
        btns.append(cancel);
        btns.append(create);
        v.append(btns);
        w.set_child(v);
        const submit = () => {
            const name = entry.get_text().trim();
            w.destroy();
            if (!name) return;
            try {
                const { uuid, dest } = scaffold(name);
                // An opt-in bar (autoMount:false — every preset ships that way)
                // only mounts EXPLICIT items: place the new extension on the
                // first enabled bar so "create" always means "visible".
                const cfg = activeConfig();
                let placedNote = 'It auto-mounts on your bar';
                if (cfg !== 'corrupt' && Array.isArray(cfg.bars)) {
                    const real = cfg.bars.filter((b) => b && typeof b === 'object');
                    const target = real.find((b) => b.enabled !== false && b.autoMount === false);
                    const anyAuto = real.some((b) => b.enabled !== false && b.autoMount !== false);
                    if (target && !anyAuto) {
                        const bars = cfg.bars.map((b) => (b === target
                            ? { ...b, items: [...(b.items || []), { uuid, slot: 'end', order: 99 }] }
                            : b));
                        placedNote = writeConfigPatch({ bars })
                            ? `Placed on "${target.name || target.id}"`
                            : 'Right-click a bar and choose Edit bar to add it';
                    }
                }
                status.set_label(`Created ${uuid}. ${placedNote}. Edit extension.js and save to see changes immediately.`);
                rebuild();
                openFolder(dest);
            } catch (e) {
                ctx.oops(`${e.message}`);
            }
        };
        create.connect('clicked', submit);
        entry.connect('activate', submit);
        cancel.connect('clicked', () => w.destroy());
        w.present();
    });
    const installDir = new Gtk.Button({ label: 'From folder…' });
    installDir.connect('clicked', () => {
        // A separate chooser: FileDialog.open() can't RETURN a directory
        // (activating one navigates into it) — select_folder can.
        const dialog = new Gtk.FileDialog({ title: 'Install extension from folder' });
        dialog.select_folder(ctx.getWindow(), null, guarded(async (d, res) => {
            try {
                const path = d.select_folder_finish(res)?.get_path();
                if (!path) return;
                const manifest = await installFolder(path);
                status.set_label(`Installed ${manifest.name}, ID ${manifest.uuid}. Auto-mount bars show it now. Add it to other bars from the bar editor.`);
                rebuild();
            } catch (e) {
                if (!`${e}`.includes('Dismissed')) ctx.oops(`Install failed: ${e.message}`);
            }
        }));
    });
    const browse = new Gtk.Button({ label: 'Browse registry…' });
    browse.connect('clicked', () => {
        const w = new Gtk.Window({
            css_classes: ['workspace-settings', 'settings-dialog'],
            transient_for: ctx.getWindow(), modal: true, title: 'Extension registry',
            default_width: 520, default_height: 480,
        });
        const v = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL, spacing: 10,
            margin_top: 14, margin_bottom: 14, margin_start: 14, margin_end: 14,
        });
        const note = dim('Fetching registry…');
        v.append(note);
        const listBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
        const scroll = new Gtk.ScrolledWindow({ vexpand: true });
        scroll.set_child(listBox);
        v.append(scroll);
        w.set_child(v);
        w.present();
        (async () => {
            try {
                const entries = await fetchIndex();
                note.set_label(entries.length
                    ? 'Installing runs the extension inside your bar. Only install from authors you trust.'
                    : 'The registry is empty.');
                const installed = new Set(scanRoot(USER_DIR, 'user').map((e) => e.uuid));
                // Say which registry an entry came from once there are several.
                const multiRegistry = new Set(entries.map((e) => e.registry)).size > 1;
                const builtins = reservedUuids();
                for (const entry of entries) {
                    // A malformed (null/primitive) entry must not abort the loop
                    // and hide every valid extension after it.
                    if (!entry || typeof entry !== 'object' || typeof entry.uuid !== 'string') continue;
                    const compatible = entry['api-version'] === undefined || entry['api-version'] === 1;
                    const refusal = registryRefusal(entry.uuid, builtins);
                    const btn = new Gtk.Button({
                        label: installed.has(entry.uuid) ? 'Reinstall' : 'Install',
                        sensitive: compatible && !refusal,
                    });
                    btn.connect('clicked', guarded(async () => {
                        btn.set_sensitive(false);
                        btn.set_label('Installing…');
                        try {
                            const m = await installFromRegistry(entry);
                            btn.set_label('Installed');
                            status.set_label(`Installed ${m.name}, ID ${m.uuid}. Auto-mount bars show it now. Add it to other bars from the bar editor.`);
                            rebuild();
                        } catch (e) {
                            btn.set_sensitive(true);
                            btn.set_label('Install');
                            ctx.oops(`${e.message}`);
                        }
                    }));
                    const bits = [entry.version ? `v${entry.version}` : null,
                        Number.isFinite(entry.downloads) ? `${entry.downloads.toLocaleString()} downloads` : null,
                        entry.author || null,
                        // Host AND path: two registries on one host (a mirror
                        // serving several indexes) must read as two.
                        multiRegistry && entry.registry
                            ? entry.registry.replace(/^https?:\/\//, '').replace(/\/[^/]*$/, '') : null,
                        compatible ? null : 'needs a newer shell',
                        refusal ? `${refusal}, so it cannot be installed` : null]
                        .filter(Boolean).join(' · ');
                    const r = row(entry.name || entry.uuid,
                        `${entry.description || ''}${bits ? `\n${bits}` : ''}`, btn);
                    const card = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
                    card.add_css_class('settings-card');
                    card.append(r);
                    listBox.append(card);
                }
            } catch (e) {
                note.set_label(e.message);
            }
        })();
    });
    const docs = new Gtk.Button({ label: 'Developer guide' });
    docs.connect('clicked', () => openFolder(GLib.build_filenamev([ROOT, 'workspace-bar', 'EXTENSIONS.md'])));
    bar.append(install);
    bar.append(installDir);
    // Nothing to browse without a registry; installing from a file or a folder
    // and managing what is installed work the same either way.
    if (registryUrls().length) bar.append(browse);
    bar.append(newBtn);
    bar.append(docs);
    box.append(bar);
    box.append(status);
    box.append(listHolder);
    box.append(dim('To share an extension, zip its folder using its uuid as the name. Install it with the button above or copy it to ~/.local/share/workspace/bar/extensions/. A user extension with the same uuid overrides a built-in one.'));

    rebuild();
    return widget;
}

export default {
    id: 'extensions',
    title: 'Extensions',
    icon: 'application-x-addon-symbolic',
    group: 'Display & shell',
    keywords: ['extension', 'widget', 'addon', 'plugin', 'install', 'develop', 'bar'],
    sections: [
        { title: 'Install an extension', label: 'Install…', keywords: ['zip', 'addon', 'third party'] },
        { title: 'Create a new extension', label: 'New extension…', keywords: ['develop', 'template', 'scaffold'] },
        { title: 'Uninstall an extension', label: 'Your extensions', keywords: ['remove', 'delete'] },
        { title: 'Dash size', keywords: ['dash', 'unity', 'united', 'width', 'height', 'size'] },
    ],
    build,
};

// For the workspace-ext CLI (tools/workspace-ext), which manages the same user
// root with the same guards, and for tests (tests/extensions-install.test.sh),
// which take the archive path with no UI around it. The shared-library home for
// all of this comes with the monorepo restructure; until then the page is the
// library.
export { listArchive, installZip, readManifest, deleteRecursive, scanRoot };
