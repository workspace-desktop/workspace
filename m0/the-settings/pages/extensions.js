// Extensions — manage the bar's extension ecosystem: everything discovered in
// both roots (built-in + user), install a third-party extension from a folder
// or .zip, scaffold a NEW one from the shipped template, open/uninstall.
// The bar hot-loads every change — nothing here needs a restart.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, row, dim, readFile, readConfig, runCmd, addRow, ROOT } from '../lib/widgets.js';

const USER_DIR = GLib.build_filenamev([GLib.get_user_data_dir(), 'theshell', 'bar', 'extensions']);
const BUILTIN_DIR = GLib.build_filenamev([ROOT, 'the-bar', 'extensions']);
const TEMPLATE_DIR = GLib.build_filenamev([ROOT, 'the-bar', 'extension-template']);

// --- fs helpers (small, throwing; callers catch and surface) ----------------------------

function copyRecursive(srcPath, destPath) {
    const src = Gio.File.new_for_path(srcPath);
    const info = src.query_info('standard::type', Gio.FileQueryInfoFlags.NONE, null);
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

function deleteRecursive(path) {
    const f = Gio.File.new_for_path(path);
    const info = f.query_info('standard::type', Gio.FileQueryInfoFlags.NONE, null);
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

function readManifest(dir) {
    try {
        const m = JSON.parse(readFile(GLib.build_filenamev([dir, 'metadata.json'])));
        return m && typeof m === 'object' && typeof m.uuid === 'string' ? m : null;
    } catch (e) {
        return null;
    }
}

function scanRoot(root, origin) {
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
                description: manifest?.description || (manifest ? '' : 'metadata.json missing or invalid — the bar skips this extension'),
                version: manifest?.version || '',
                broken: !manifest,
            });
        }
    } catch (e) { /* root absent */
    } finally {
        try { en?.close(null); } catch (e) { /* closed */ }
    }
    return out;
}

// Where each uuid is placed, from the live config (for the "where is it" note).
function placements() {
    const cfg = readConfig();
    const map = new Map(); // uuid -> [bar names]
    if (cfg === 'corrupt' || !Array.isArray(cfg.bars)) return map;
    for (const bar of cfg.bars) {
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
    for (const f of ['metadata.json', 'extension.js']) {
        const src = readFile(GLib.build_filenamev([TEMPLATE_DIR, f]));
        if (src === null) throw new Error(`Template missing (${TEMPLATE_DIR}/${f}).`);
        GLib.file_set_contents(
            GLib.build_filenamev([dest, f]),
            src.replace(/@UUID@/g, uuid).replace(/@NAME@/g, name));
    }
    return { uuid, dest };
}

async function installZip(zipPath) {
    // Extract to a staging dir, find the extension root (the dir containing
    // metadata.json — either the zip root or a single top-level folder), then
    // move it into place under its uuid.
    const staging = GLib.build_filenamev([GLib.get_tmp_dir(), `theshell-ext-install-${GLib.random_int()}`]);
    GLib.mkdir_with_parents(staging, 0o755);
    try {
        let res = await runCmd(['bsdtar', '-xf', zipPath, '-C', staging]);
        if (!res.ok) res = await runCmd(['unzip', '-o', zipPath, '-d', staging]);
        if (!res.ok) {
            throw new Error('Could not extract the archive (neither bsdtar nor unzip is available).');
        }
        let extRoot = staging;
        if (!readManifest(extRoot)) {
            const entries = scanRoot(staging, 'staging');
            const found = entries.find((e) => !e.broken);
            if (!found) throw new Error('No metadata.json found in the archive.');
            extRoot = found.path;
        }
        const manifest = readManifest(extRoot);
        const dest = GLib.build_filenamev([USER_DIR, manifest.uuid]);
        if (GLib.file_test(dest, GLib.FileTest.EXISTS)) deleteRecursive(dest);
        GLib.mkdir_with_parents(USER_DIR, 0o755);
        copyRecursive(extRoot, dest);
        return manifest;
    } finally {
        try { deleteRecursive(staging); } catch (e) { /* best effort */ }
    }
}

function installFolder(srcPath) {
    const manifest = readManifest(srcPath);
    if (!manifest) throw new Error('That folder has no valid metadata.json.');
    const dest = GLib.build_filenamev([USER_DIR, manifest.uuid]);
    if (GLib.file_test(dest, GLib.FileTest.EXISTS)) deleteRecursive(dest);
    GLib.mkdir_with_parents(USER_DIR, 0o755);
    copyRecursive(srcPath, dest);
    return manifest;
}

// --- registry client (see docs/extension-registry.md) -----------------------------------

const INDEX_URL = GLib.getenv('THESHELL_EXTENSION_INDEX') ||
    'https://raw.githubusercontent.com/SilasVogt/workspace-extensions/main/index.json';

export async function fetchIndex() {
    // curl over GVfs http: universally present, HTTPS handled by the system.
    const res = await runCmd(['curl', '-fsSL', '--max-time', '15', INDEX_URL]);
    if (!res.ok) throw new Error('The extension registry is unreachable.');
    const idx = JSON.parse(res.stdout);
    if (!idx || !Array.isArray(idx.extensions)) throw new Error('Malformed registry index.');
    return idx.extensions;
}

export async function installFromRegistry(entry) {
    if (!entry.url || !entry.sha256) throw new Error('Registry entry is missing url/sha256.');
    // https only — except loopback, so a local dev registry works.
    if (!/^https:\/\//.test(entry.url) && !/^http:\/\/127\.0\.0\.1[:/]/.test(entry.url)) {
        throw new Error('Registry downloads must be https.');
    }
    const tmp = GLib.build_filenamev([GLib.get_tmp_dir(), `theshell-registry-${GLib.random_int()}.zip`]);
    try {
        const res = await runCmd(['curl', '-fsSL', '--max-time', '60', '-o', tmp, entry.url]);
        if (!res.ok) throw new Error('Download failed.');
        const [ok, bytes] = GLib.file_get_contents(tmp);
        if (!ok) throw new Error('Could not read the download.');
        const sum = GLib.compute_checksum_for_bytes(GLib.ChecksumType.SHA256, bytes);
        if (sum !== entry.sha256.toLowerCase()) {
            throw new Error('Checksum mismatch — refusing to install (the download does not match the registry).');
        }
        return await installZip(tmp);
    } finally {
        try { Gio.File.new_for_path(tmp).delete(null); } catch (e) { /* gone */ }
    }
}

function build(ctx) {
    const { widget, box } = page('Extensions',
        'Every bar widget is a hot-reloadable extension: changes load live, no restart. Two files make one — see the-bar/EXTENSIONS.md.');

    const status = dim('');
    const listHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });

    const openFolder = (path) => {
        try {
            Gio.AppInfo.launch_default_for_uri(GLib.filename_to_uri(path, null), null);
        } catch (e) {
            ctx.oops(`Could not open ${path}: ${e.message}`);
        }
    };

    const rebuild = () => {
        let child = listHolder.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            listHolder.remove(child);
            child = next;
        }
        const user = scanRoot(USER_DIR, 'user');
        const builtin = scanRoot(BUILTIN_DIR, 'built-in');
        const userUuids = new Set(user.map((e) => e.uuid));
        const placed = placements();

        const entryRow = (e) => {
            const controls = new Gtk.Box({ spacing: 6 });
            const open = new Gtk.Button({ label: 'Open Folder' });
            open.add_css_class('flat');
            open.connect('clicked', () => openFolder(e.path));
            controls.append(open);
            if (e.origin === 'user') {
                const del = new Gtk.Button({ icon_name: 'user-trash-symbolic' });
                del.add_css_class('flat');
                del.connect('clicked', () => {
                    const dialog = new Gtk.AlertDialog({
                        message: `Uninstall “${e.name}”?`,
                        detail: `Deletes ${e.path}. The bar unloads it immediately.`,
                        buttons: ['Cancel', 'Uninstall'],
                        cancel_button: 0,
                        default_button: 0,
                    });
                    dialog.choose(ctx.getWindow(), null, (d, res) => {
                        try {
                            if (d.choose_finish(res) !== 1) return;
                            deleteRecursive(e.path);
                            rebuild();
                        } catch (err) { /* dismissed */ }
                    });
                });
                controls.append(del);
            }
            const where = placed.get(e.uuid);
            const bits = [e.version ? `v${e.version}` : null,
                where?.length ? `on ${where.join(', ')}` : null,
                e.origin === 'built-in' && userUuids.has(e.uuid) ? 'overridden by your copy' : null]
                .filter(Boolean).join(' · ');
            const subtitle = `${e.description}${bits ? `\n${bits}` : ''}`;
            const r = row(e.name, subtitle, controls);
            if (e.broken) r.add_css_class('dim-label');
            return r;
        };

        if (user.length) {
            const g = group('Your Extensions', []);
            for (const e of user.sort((a, b) => a.name.localeCompare(b.name))) addRow(g._card, entryRow(e));
            listHolder.append(g);
        }
        const g2 = group('Built-in', []);
        for (const e of builtin.sort((a, b) => a.name.localeCompare(b.name))) addRow(g2._card, entryRow(e));
        listHolder.append(g2);
    };

    // --- toolbar: install / create ---
    const bar = new Gtk.Box({ spacing: 8 });
    const install = new Gtk.Button({ label: 'Install…' });
    install.add_css_class('suggested-action');
    install.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Install extension (.zip or folder)' });
        dialog.open(ctx.getWindow(), null, async (d, res) => {
            try {
                const path = d.open_finish(res)?.get_path();
                if (!path) return;
                const manifest = path.endsWith('.zip')
                    ? await installZip(path)
                    : installFolder(path);
                status.set_label(`Installed ${manifest.name} (${manifest.uuid}) — the bar loads it live.`);
                rebuild();
            } catch (e) {
                if (!`${e}`.includes('Dismissed')) ctx.oops(`Install failed: ${e.message}`);
            }
        });
    });
    const newBtn = new Gtk.Button({ label: 'New Extension…' });
    newBtn.connect('clicked', () => {
        // Small name prompt.
        const w = new Gtk.Window({
            transient_for: ctx.getWindow(), modal: true, title: 'New Extension', default_width: 360,
        });
        const v = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL, spacing: 12,
            margin_top: 18, margin_bottom: 18, margin_start: 18, margin_end: 18,
        });
        v.append(new Gtk.Label({ label: 'Name your extension:', xalign: 0 }));
        const entry = new Gtk.Entry({ placeholder_text: 'e.g. “Coffee Timer”' });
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
                status.set_label(`Created ${uuid} — it's already on your bar; edit extension.js and save to see changes live.`);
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
    const browse = new Gtk.Button({ label: 'Browse Registry…' });
    browse.connect('clicked', () => {
        const w = new Gtk.Window({
            transient_for: ctx.getWindow(), modal: true, title: 'Extension Registry',
            default_width: 520, default_height: 480,
        });
        const v = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL, spacing: 10,
            margin_top: 14, margin_bottom: 14, margin_start: 14, margin_end: 14,
        });
        const note = dim('Fetching the registry…');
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
                    ? 'Installing runs the extension in your bar — install from authors you trust.'
                    : 'The registry is empty.');
                const installed = new Set(scanRoot(USER_DIR, 'user').map((e) => e.uuid));
                for (const entry of entries) {
                    const compatible = entry['api-version'] === undefined || entry['api-version'] === 1;
                    const btn = new Gtk.Button({
                        label: installed.has(entry.uuid) ? 'Reinstall' : 'Install',
                        sensitive: compatible,
                    });
                    btn.connect('clicked', async () => {
                        btn.set_sensitive(false);
                        btn.set_label('Installing…');
                        try {
                            const m = await installFromRegistry(entry);
                            btn.set_label('Installed ✓');
                            status.set_label(`Installed ${m.name} — it hot-loads on the bar now.`);
                            rebuild();
                        } catch (e) {
                            btn.set_sensitive(true);
                            btn.set_label('Install');
                            ctx.oops(`${e.message}`);
                        }
                    });
                    const bits = [entry.version ? `v${entry.version}` : null,
                        Number.isFinite(entry.downloads) ? `${entry.downloads.toLocaleString()} downloads` : null,
                        entry.author || null,
                        compatible ? null : 'needs a newer shell']
                        .filter(Boolean).join(' · ');
                    const r = row(entry.name || entry.uuid,
                        `${entry.description || ''}${bits ? `\n${bits}` : ''}`, btn);
                    const card = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
                    card.add_css_class('settings-card');
                    card.append(r);
                    listBox.append(card);
                }
            } catch (e) {
                note.set_label(`${e.message} (registry: ${INDEX_URL})`);
            }
        })();
    });
    const docs = new Gtk.Button({ label: 'Developer Guide' });
    docs.add_css_class('flat');
    docs.connect('clicked', () => openFolder(GLib.build_filenamev([ROOT, 'the-bar', 'EXTENSIONS.md'])));
    bar.append(install);
    bar.append(browse);
    bar.append(newBtn);
    bar.append(docs);
    box.append(bar);
    box.append(status);
    box.append(listHolder);
    box.append(dim('Sharing: zip your extension folder (named after its uuid) — anyone installs it with the button above, or by dropping it into ~/.local/share/theshell/bar/extensions/. A user extension with a built-in’s uuid overrides it.'));

    rebuild();
    return widget;
}

export default {
    id: 'extensions',
    title: 'Extensions',
    icon: 'application-x-addon-symbolic',
    group: 'Display & Shell',
    keywords: ['extension', 'widget', 'addon', 'plugin', 'install', 'develop', 'bar'],
    sections: [
        { title: 'Install an extension', keywords: ['zip', 'addon', 'third party'] },
        { title: 'Create a new extension', keywords: ['develop', 'template', 'scaffold'] },
        { title: 'Uninstall an extension', keywords: ['remove', 'delete'] },
    ],
    build,
};
