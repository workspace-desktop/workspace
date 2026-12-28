// workspace-monitor/lib/config-view: live read-only inspector for Workspace's
// JSON config, state files, and theme CSS. Watches files for changes on disk,
// syntax-highlights JSON, supports search/copy, and opens the file externally
// when you want to edit it.

import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { utf16ToCharMapper } from './state-data.js';

const MAX_VIEW_BYTES = 512 * 1024;

const JSON_DARK = {
    key: '#9fc7ff',
    string: '#9fe3a8',
    number: '#ffb08a',
    bool: '#d7a8ff',
    punct: '#8f93a2',
    error: '#ff6b6b',
};

const JSON_LIGHT = {
    key: '#1a5fb4',
    string: '#1f6f36',
    number: '#a63e00',
    bool: '#6c2bd9',
    punct: '#5a6070',
    error: '#b3261e',
};

/** Curated list of Workspace config and state files. */
export function configEntries() {
    const cfg = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace']);
    const state = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace']);
    return [
        { id: 'config', name: 'config.json', group: 'Config', kind: 'json', path: GLib.build_filenamev([cfg, 'config.json']), desc: 'Shell, bars, input, appearance' },
        { id: 'displays', name: 'displays.json', group: 'Config', kind: 'json', path: GLib.build_filenamev([cfg, 'displays.json']), desc: 'Monitor layout, scale, primary' },
        { id: 'workspaces', name: 'workspaces.json', group: 'Config', kind: 'json', path: GLib.build_filenamev([cfg, 'workspaces.json']), desc: 'Workspace policy and layouts' },
        { id: 'scratch', name: 'scratch.json', group: 'Config', kind: 'json', path: GLib.build_filenamev([cfg, 'scratch.json']), desc: 'Scratch cleanup folders and timers' },
        { id: 'theme', name: 'theme.css', group: 'Config', kind: 'css', path: GLib.build_filenamev([cfg, 'theme.css']), desc: 'Active user CSS theme' },
        { id: 'bar-faults', name: 'bar/faults.json', group: 'State', kind: 'json', path: GLib.build_filenamev([state, 'bar', 'faults.json']), desc: 'Bar extension strikes and quarantines' },
        { id: 'grid-layout', name: 'grid/layout.json', group: 'State', kind: 'json', path: GLib.build_filenamev([state, 'grid', 'layout.json']), desc: 'App grid sort, order, folders' },
    ];
}

function fmtSize(bytes) {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / 1024 / 1024).toFixed(2)} MB`;
}

/**
 * Format a JSON string cleanly while returning validation status.
 */
export function formatJsonText(raw) {
    try {
        const parsed = JSON.parse(raw);
        return { ok: true, text: `${JSON.stringify(parsed, null, 2)}\n`, error: null };
    } catch (e) {
        return { ok: false, text: raw, error: e?.message ?? 'Invalid JSON' };
    }
}

export const ConfigView = GObject.registerClass(
    class ConfigView extends Gtk.Box {
        _init() {
            super._init({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 0, hexpand: true, vexpand: true });
            this.torn = false;
            this.active = false;
            this.dirty = true;
            this.entries = configEntries();
            this.activeEntry = this.entries[0];
            this.currentText = '';
            this.toCharOffset = (i) => i;
            this.searchQuery = '';
            this.lightText = null;
            this.monitors = [];

            // Sidebar list of files
            const sidebarBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, width_request: 230 });
            sidebarBox.add_css_class('monitor-config-sidebar');
            const sideHead = new Gtk.Label({
                label: 'Workspace files',
                xalign: 0,
                css_classes: ['monitor-section'],
                margin_start: 10,
                margin_end: 10,
                margin_top: 10,
            });
            sidebarBox.append(sideHead);

            this.listBox = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.SINGLE, vexpand: true });
            this.listBox.add_css_class('monitor-config-list');
            this.rowWidgets = new Map();
            for (const entry of this.entries) {
                const row = new Gtk.ListBoxRow();
                row._entry = entry;
                const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2, margin_top: 6, margin_bottom: 6, margin_start: 10, margin_end: 10 });
                const top = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6 });
                const nameLbl = new Gtk.Label({ label: entry.name, xalign: 0, hexpand: true, css_classes: ['monitor-config-name'] });
                const metaLbl = new Gtk.Label({ label: '', xalign: 1, css_classes: ['dim-label', 'monitor-config-meta'] });
                top.append(nameLbl);
                top.append(metaLbl);
                const descLbl = new Gtk.Label({ label: entry.desc, xalign: 0, ellipsize: 3, css_classes: ['dim-label', 'monitor-config-desc'] });
                box.append(top);
                box.append(descLbl);
                row.set_child(box);
                this.listBox.append(row);
                this.rowWidgets.set(entry.id, { row, metaLbl });
            }
            this.listBox.connect('row-selected', (_lb, row) => {
                if (!row || !row._entry) return;
                this.activeEntry = row._entry;
                if (this.active) this.loadActive();
                else this.dirty = true;
            });
            sidebarBox.append(new Gtk.ScrolledWindow({ vexpand: true, child: this.listBox, hscrollbar_policy: Gtk.PolicyType.NEVER }));
            this.append(sidebarBox);

            // Right viewer pane
            const pane = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 0, hexpand: true, vexpand: true });
            const bar = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6 });
            bar.add_css_class('monitor-toolbar');

            this.search = new Gtk.SearchEntry({ placeholder_text: 'Search in file', hexpand: true });
            this.search.connect('search-changed', () => {
                this.searchQuery = this.search.get_text();
                this.applySearchHighlight();
            });
            bar.append(this.search);

            this.badge = new Gtk.Label({ label: '', valign: Gtk.Align.CENTER });
            this.badge.add_css_class('monitor-pill');
            bar.append(this.badge);

            const reloadBtn = new Gtk.Button({ icon_name: 'view-refresh-symbolic', tooltip_text: 'Reload file from disk' });
            reloadBtn.add_css_class('monitor-tool-btn');
            reloadBtn.connect('clicked', () => { this.refreshSidebarMeta(); this.loadActive(); });
            bar.append(reloadBtn);

            const copyBtn = new Gtk.Button({ label: 'Copy', tooltip_text: 'Copy file contents to clipboard' });
            copyBtn.add_css_class('monitor-tool-btn');
            copyBtn.connect('clicked', () => this.copyCurrent());
            bar.append(copyBtn);

            const openBtn = new Gtk.Button({ label: 'Open in editor', tooltip_text: 'Open this file in your default editor' });
            openBtn.add_css_class('monitor-tool-btn');
            openBtn.connect('clicked', () => this.openExternal());
            bar.append(openBtn);
            pane.append(bar);

            this.view = new Gtk.TextView({
                editable: false,
                cursor_visible: false,
                monospace: true,
                wrap_mode: Gtk.WrapMode.NONE,
                left_margin: 12,
                right_margin: 12,
                top_margin: 8,
                bottom_margin: 8,
            });
            this.view.add_css_class('monitor-log');
            this.buffer = this.view.get_buffer();
            this.tags = {};
            const table = this.buffer.get_tag_table();
            for (const name of Object.keys(JSON_DARK)) {
                const tag = new Gtk.TextTag({ name });
                table.add(tag);
                this.tags[name] = tag;
            }
            const matchTag = new Gtk.TextTag({ name: 'match', background: 'rgba(245, 196, 81, 0.35)' });
            table.add(matchTag);
            this.tags.match = matchTag;

            this.scroller = new Gtk.ScrolledWindow({ vexpand: true, hexpand: true, child: this.view });
            pane.append(this.scroller);

            this.status = new Gtk.Label({ xalign: 0, css_classes: ['dim-label', 'monitor-status'], margin_start: 10, margin_end: 10, margin_top: 4, margin_bottom: 6 });
            pane.append(this.status);
            this.append(pane);

            this.listBox.select_row(this.rowWidgets.get(this.entries[0].id).row);
            this._watchDirs();
        }

        setActive(on) {
            const next = Boolean(on);
            if (next === this.active) return;
            this.active = next;
            if (next && this.dirty) {
                this.dirty = false;
                this.refreshSidebarMeta();
                this.loadActive();
            } else if (!next && this.reloadTimer) {
                GLib.source_remove(this.reloadTimer);
                this.reloadTimer = 0;
            }
        }

        _watchDirs() {
            const dirs = new Set(this.entries.map((e) => GLib.path_get_dirname(e.path)));
            for (const d of dirs) {
                try {
                    const mon = Gio.File.new_for_path(d).monitor_directory(Gio.FileMonitorFlags.NONE, null);
                    mon.connect('changed', () => this.scheduleReload());
                    this.monitors.push(mon);
                } catch (e) { /* folder may not exist yet */ }
            }
        }

        scheduleReload() {
            if (this.torn) return;
            this.dirty = true;
            if (!this.active || this.reloadTimer) return;
            this.reloadTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 250, () => {
                this.reloadTimer = 0;
                if (this.torn || !this.active) return GLib.SOURCE_REMOVE;
                this.dirty = false;
                this.refreshSidebarMeta();
                this.loadActive();
                return GLib.SOURCE_REMOVE;
            });
        }

        recolour() {
            const c = this.view.get_color();
            const light = 0.299 * c.red + 0.587 * c.green + 0.114 * c.blue > 0.5;
            if (light === this.lightText) return;
            this.lightText = light;
            const pal = light ? JSON_DARK : JSON_LIGHT;
            for (const [name, hex] of Object.entries(pal)) this.tags[name].foreground = hex;
        }

        refreshSidebarMeta() {
            for (const entry of this.entries) {
                const slot = this.rowWidgets.get(entry.id);
                if (!slot) continue;
                try {
                    const info = Gio.File.new_for_path(entry.path).query_info('standard::size', Gio.FileQueryInfoFlags.NONE, null);
                    slot.metaLbl.set_label(fmtSize(info.get_size()));
                } catch (e) {
                    slot.metaLbl.set_label('missing');
                }
            }
        }

        loadActive() {
            const entry = this.activeEntry;
            if (!entry) return;
            this.recolour();
            this.badge.remove_css_class('monitor-pill-ok');
            this.badge.remove_css_class('monitor-pill-warn');
            this.badge.remove_css_class('monitor-pill-bad');

            let info;
            try {
                info = Gio.File.new_for_path(entry.path).query_info('standard::type,standard::size,time::modified', Gio.FileQueryInfoFlags.NONE, null);
            } catch (e) {
                this.currentText = '';
                this.buffer.set_text(`File does not exist yet:\n${entry.path}\n`, -1);
                this.badge.set_label('Missing');
                this.badge.add_css_class('monitor-pill-warn');
                this.status.set_label(entry.path);
                return;
            }
            if (info.get_file_type() !== Gio.FileType.REGULAR) {
                this.currentText = '';
                this.buffer.set_text(`Not a regular file: ${entry.path}\n`, -1);
                this.badge.set_label('Unreadable');
                this.badge.add_css_class('monitor-pill-warn');
                this.status.set_label(entry.path);
                return;
            }
            if (info.get_size() > MAX_VIEW_BYTES) {
                this.currentText = '';
                this.buffer.set_text(`File is larger than ${fmtSize(MAX_VIEW_BYTES)} (${fmtSize(info.get_size())}). Open it in an editor.\n`, -1);
                this.badge.set_label('Too large');
                this.badge.add_css_class('monitor-pill-warn');
                this.status.set_label(entry.path);
                return;
            }

            let raw = '';
            try {
                const [, bytes] = GLib.file_get_contents(entry.path);
                raw = new TextDecoder('utf-8', { fatal: false }).decode(bytes);
            } catch (e) {
                this.currentText = '';
                this.buffer.set_text(`Could not read ${entry.path}: ${e.message}\n`, -1);
                this.badge.set_label('Error');
                this.badge.add_css_class('monitor-pill-bad');
                return;
            }

            const mtime = info.get_modification_date_time();
            const when = mtime ? mtime.format('%H:%M:%S') : '';

            if (entry.kind === 'json') {
                const res = formatJsonText(raw);
                this.currentText = res.text;
                this.toCharOffset = utf16ToCharMapper(res.text);
                this.buffer.set_text(res.text, -1);
                if (res.ok) {
                    this.badge.set_label('Valid JSON');
                    this.badge.add_css_class('monitor-pill-ok');
                    this._highlightJson(res.text);
                } else {
                    this.badge.set_label('Invalid JSON');
                    this.badge.add_css_class('monitor-pill-bad');
                }
                const errNote = res.ok ? '' : ` · Parse error: ${res.error}`;
                this.status.set_label(`${entry.path} · ${fmtSize(info.get_size())}${when ? ` · updated ${when}` : ''}${errNote}`);
            } else {
                this.currentText = raw;
                this.toCharOffset = utf16ToCharMapper(raw);
                this.buffer.set_text(raw, -1);
                this.badge.set_label(entry.kind.toUpperCase());
                this.badge.add_css_class('monitor-pill-ok');
                this.status.set_label(`${entry.path} · ${fmtSize(info.get_size())}${when ? ` · updated ${when}` : ''}`);
            }
            this.applySearchHighlight();
        }

        _highlightJson(text) {
            const toChar = this.toCharOffset;
            const tokRe = /("(?:\\.|[^"\\])*")\s*:|("(?:\\.|[^"\\])*")|\b(true|false|null)\b|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|([{}[\],:])/g;
            let m;
            let count = 0;
            while ((m = tokRe.exec(text)) !== null) {
                if (++count > 25000) break; // bound work on huge files
                let tag = null;
                let start = m.index;
                let end = m.index + m[0].length;
                if (m[1] !== undefined) {
                    tag = this.tags.key;
                    end = start + m[1].length;
                } else if (m[2] !== undefined) {
                    tag = this.tags.string;
                } else if (m[3] !== undefined) {
                    tag = this.tags.bool;
                } else if (m[4] !== undefined) {
                    tag = this.tags.number;
                } else if (m[5] !== undefined) {
                    tag = this.tags.punct;
                }
                if (tag) {
                    this.buffer.apply_tag(
                        tag,
                        this.buffer.get_iter_at_offset(toChar(start)),
                        this.buffer.get_iter_at_offset(toChar(end))
                    );
                }
            }
        }

        applySearchHighlight() {
            this.buffer.remove_tag(this.tags.match, this.buffer.get_start_iter(), this.buffer.get_end_iter());
            const q = this.searchQuery.trim();
            if (!q || !this.currentText) return;
            const toChar = this.toCharOffset;
            // Match directly against currentText with /gi so case-folding characters like U+0130
            // never shift UTF-16 offsets relative to the original buffer.
            const escaped = q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
            const re = new RegExp(escaped, 'gi');
            let firstCharIdx = -1;
            let hits = 0;
            let m;
            while ((m = re.exec(this.currentText)) !== null) {
                const startChar = toChar(m.index);
                const endChar = toChar(m.index + m[0].length);
                if (firstCharIdx < 0) firstCharIdx = startChar;
                hits += 1;
                if (hits <= 2000) {
                    this.buffer.apply_tag(
                        this.tags.match,
                        this.buffer.get_iter_at_offset(startChar),
                        this.buffer.get_iter_at_offset(endChar)
                    );
                }
            }
            if (firstCharIdx >= 0) {
                const it = this.buffer.get_iter_at_offset(firstCharIdx);
                this.view.scroll_to_iter(it, 0.15, false, 0, 0);
            }
            const base = `${this.activeEntry?.path ?? ''}`;
            this.status.set_label(`${hits} match${hits === 1 ? '' : 'es'} for "${q}" · ${base}`);
        }

        copyCurrent() {
            if (!this.currentText) return;
            try {
                Gdk.Display.get_default()?.get_clipboard()?.set(this.currentText);
                this.status.set_label(`Copied ${this.activeEntry?.name ?? 'file'} to clipboard`);
            } catch (e) { /* clipboard unavailable */ }
        }

        openExternal() {
            if (!this.activeEntry) return;
            try {
                const uri = Gio.File.new_for_path(this.activeEntry.path).get_uri();
                Gio.AppInfo.launch_default_for_uri(uri, null);
            } catch (e) {
                this.status.set_label(`Could not open editor: ${e.message}`);
            }
        }

        teardown() {
            this.torn = true;
            if (this.reloadTimer) {
                GLib.source_remove(this.reloadTimer);
                this.reloadTimer = 0;
            }
            for (const m of this.monitors) {
                try { m.cancel(); } catch (e) { /* already cancelled */ }
            }
            this.monitors = [];
        }
    });
