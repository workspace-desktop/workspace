// workspace-monitor/lib/logs: live viewer for ~/.local/state/workspace/session.log.
// The compositor and every GJS component write there, and that file has been 200 MB.
// So this reads only appended bytes and keeps a bounded on-screen buffer. It has a
// substring or `re:` regex filter, level toggles, copy, and follow.

import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

const ANSI = /\x1b\[[0-9;]*[A-Za-z]/g;
const MAX_LINES = 6000; // on-screen limit, older lines fall off the top
const TAIL_BYTES = 512 * 1024; // how much of an existing file to show at first
const MAX_PENDING = 64 * 1024; // an unfinished line longer than this becomes a line
const MAX_LINE = 4096; // no shown line is longer, so the limit is in bytes and not only in lines

/** Every kind of session appends to this one file. */
export function logPath() {
    return GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'session.log']);
}

/** Classify one line for colouring and level filters. */
export function classifyLine(line) {
    if (/\bERROR\b|JS ERROR|-CRITICAL\b|panicked/.test(line)) return 'error';
    if (/\bWARN\b|-WARNING\b/.test(line)) return 'warn';
    if (/^\s*\S+Z\s+INFO\s+workspace_core|workspace_core::/.test(line)) return 'core';
    if (/Gjs-Message|JS LOG/.test(line)) return 'js';
    if (/=== workspace session start/.test(line)) return 'session';
    return 'other';
}

export const ON_DARK = { error: '#ff6b6b', warn: '#f5c451', core: '#9fc7ff', js: '#9fe3a8' };
export const ON_LIGHT = { error: '#b3261e', warn: '#8a5a00', core: '#1a5fb4', js: '#26733a' };

export const LogsView = GObject.registerClass(
    class LogsView extends Gtk.Box {
        _init() {
            super._init({ orientation: Gtk.Orientation.VERTICAL, spacing: 0 });
            this.lines = []; // [{text, level}]
            this.levels = new Set(['error', 'warn', 'core', 'js', 'session', 'other']);
            this.filter = '';
            this.filterLower = '';
            this.filterRe = null;
            this.filterBad = false;
            this.offset = 0;
            this.follow = true;

            // Toolbar
            const bar = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6 });
            bar.add_css_class('monitor-toolbar');
            this.entry = new Gtk.SearchEntry({ placeholder_text: 'Filter log (substring, or re:regex)', hexpand: true });
            this.entry.connect('search-changed', () => { this.setFilter(this.entry.get_text()); this.rerender(); });
            bar.append(this.entry);

            const pills = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 4 });
            for (const [level, label] of [['error', 'Errors'], ['warn', 'Warnings'], ['core', 'Core'], ['js', 'JS'], ['other', 'Other']]) {
                const b = new Gtk.ToggleButton({ label, active: true });
                b.add_css_class('monitor-level');
                b.add_css_class(`monitor-level-${level}`);
                b.connect('toggled', () => { if (b.get_active()) this.levels.add(level); else this.levels.delete(level); this.rerender(); });
                pills.append(b);
            }
            bar.append(pills);

            const followBtn = new Gtk.ToggleButton({ label: 'Follow', active: true });
            followBtn.add_css_class('monitor-level');
            followBtn.connect('toggled', () => { this.follow = followBtn.get_active(); if (this.follow) this.scrollToEnd(); });
            bar.append(followBtn);

            const copyBtn = new Gtk.Button({ icon_name: 'edit-copy-symbolic', tooltip_text: 'Copy filtered log lines to clipboard' });
            copyBtn.add_css_class('monitor-tool-btn');
            copyBtn.connect('clicked', () => this.copyVisible());
            bar.append(copyBtn);

            const clear = new Gtk.Button({ icon_name: 'edit-clear-symbolic', tooltip_text: 'Clear view (session.log is untouched)' });
            clear.add_css_class('monitor-tool-btn');
            clear.connect('clicked', () => { this.lines = []; this.rerender(); });
            bar.append(clear);
            this.append(bar);

            // Text
            this.view = new Gtk.TextView({
                editable: false,
                cursor_visible: false,
                monospace: true,
                wrap_mode: Gtk.WrapMode.NONE,
                left_margin: 12,
                right_margin: 12,
                top_margin: 6,
                bottom_margin: 6,
            });
            this.view.add_css_class('monitor-log');
            this.buffer = this.view.get_buffer();
            // GJS has no Gtk.TextBuffer.create_tag (C varargs), so make the tags here.
            this.tags = {};
            const table = this.buffer.get_tag_table();
            for (const name of [...Object.keys(ON_DARK), 'session', 'other']) {
                const tag = new Gtk.TextTag({ name, ...(name === 'session' ? { weight: 700 } : {}) });
                table.add(tag);
                this.tags[name] = tag;
            }
            const scroller = new Gtk.ScrolledWindow({ vexpand: true, hexpand: true, child: this.view });
            this.scroller = scroller;
            this.append(scroller);

            this.status = new Gtk.Label({ xalign: 0, css_classes: ['dim-label', 'monitor-status'], margin_start: 10, margin_end: 10, margin_top: 4, margin_bottom: 6 });
            this.append(this.status);

            this.path = logPath();
            this.file = Gio.File.new_for_path(this.path);
            this.loadTail();
            try {
                this.monitor = this.file.monitor_file(Gio.FileMonitorFlags.NONE, null);
                this.monitor.connect('changed', (_m, _f, _o, ev) => {
                    // An exception here would stop the live view for good: log it and go on.
                    // The monitor watches the name, so a removed or renamed file empties
                    // the view, and its successor arrives as CREATED.
                    try {
                        if (ev === Gio.FileMonitorEvent.DELETED || ev === Gio.FileMonitorEvent.MOVED_OUT || ev === Gio.FileMonitorEvent.RENAMED) this.resetView();
                        else if (ev === Gio.FileMonitorEvent.CHANGED || ev === Gio.FileMonitorEvent.CHANGES_DONE_HINT || ev === Gio.FileMonitorEvent.CREATED) this.readAppended();
                    } catch (e) { logError(e, 'workspace-monitor: log tail'); }
                });
            } catch (e) {
                this.status.set_label(`Cannot watch ${this.path}: ${e.message}`);
            }
        }

        copyVisible() {
            const [start, end] = [this.buffer.get_start_iter(), this.buffer.get_end_iter()];
            const text = this.buffer.get_text(start, end, false);
            if (!text) return;
            try {
                Gdk.Display.get_default()?.get_clipboard()?.set(text);
                this.status.set_label(`Copied visible log lines to clipboard · ${this.path}`);
            } catch (e) { /* clipboard unavailable */ }
        }

        loadTail() {
            let size = 0;
            try { size = this.file.query_info('standard::size', 0, null).get_size(); } catch (e) { this.status.set_label(`No log at ${this.path}`); return; }
            const start = Math.max(0, size - TAIL_BYTES);
            this.offset = start;
            this.readAppended(start > 0);
        }

        /** The file shrank or was replaced. Old lines above new ones would mislead, so all go. */
        resetView() {
            this.offset = 0;
            this.lines = [];
            this.pending = '';
            this.skipped = 0;
            this.buffer.set_text('', -1);
            this.status.set_label(`log truncated or replaced · ${this.path}`);
        }

        /** Compile the filter once per edit, not per line. An invalid regex matches nothing and says so. */
        setFilter(text) {
            this.filter = text;
            this.filterRe = null;
            this.filterBad = false;
            this.filterLower = '';
            if (text.startsWith('re:')) {
                try { this.filterRe = new RegExp(text.slice(3), 'i'); } catch (e) { this.filterBad = true; }
            } else {
                this.filterLower = text.toLowerCase();
            }
        }

        readAppended(skipPartialFirst = false) {
            if (this.torn) return;
            let size = 0;
            try { size = this.file.query_info('standard::size', 0, null).get_size(); } catch (e) { return; }
            if (size < this.offset) { this.resetView(); skipPartialFirst = false; }
            if (size === this.offset) return;
            // A flood or a long pause can leave hundreds of MB unread. Never decode more
            // than the tail at once: skip to it, and say in the status line how much.
            if (size - this.offset > TAIL_BYTES) {
                this.skipped = (this.skipped ?? 0) + (size - this.offset - TAIL_BYTES);
                this.offset = size - TAIL_BYTES;
                this.pending = ''; // the rest of this line was in the skipped part
                skipPartialFirst = true;
            }
            let text = '';
            try {
                const stream = this.file.read(null);
                stream.seek(this.offset, GLib.SeekType.SET, null);
                const bytes = stream.read_bytes(size - this.offset, null);
                stream.close(null);
                text = new TextDecoder('utf-8', { fatal: false }).decode(bytes.toArray());
                this.offset = size;
            } catch (e) {
                this.status.set_label(`Read failed: ${e.message}`);
                return;
            }
            const chunk = (this.pending ?? '') + text;
            const parts = chunk.split('\n');
            this.pending = parts.pop(); // an unfinished last line waits for its end
            if (skipPartialFirst) parts.shift();
            // Without this limit, output that never has a newline would grow `pending`
            // forever. The cut-off part becomes a line and is shortened like any other.
            if (this.pending.length > MAX_PENDING) { parts.push(this.pending); this.pending = ''; }
            const added = [];
            for (const raw of parts) {
                let line = raw.replace(ANSI, '');
                if (!line.trim()) continue;
                if (line.length > MAX_LINE) line = `${line.slice(0, MAX_LINE)} ... [+${line.length - MAX_LINE} chars]`;
                added.push({ text: line, level: classifyLine(line) });
            }
            if (!added.length) return;
            // No push(...added): 512 KB of short lines are more arguments than a call takes.
            if (added.length > MAX_LINES) added.splice(0, added.length - MAX_LINES);
            for (const l of added) this.lines.push(l);
            // Lines that leave the array must leave the view too, even when the filter
            // hides everything new.
            let dropShown = 0;
            if (this.lines.length > MAX_LINES) {
                for (const l of this.lines.splice(0, this.lines.length - MAX_LINES)) if (this.matches(l)) dropShown++;
            }
            this.appendToBuffer(added, dropShown);
        }

        /** GTK does not tell when the theme changes, so this looks. */
        recolour() {
            const c = this.view.get_color();
            const light = 0.299 * c.red + 0.587 * c.green + 0.114 * c.blue > 0.5;
            if (light === this.lightText) return;
            this.lightText = light;
            for (const [name, hex] of Object.entries(light ? ON_DARK : ON_LIGHT)) this.tags[name].foreground = hex;
        }

        matches(l) {
            if (!this.levels.has(l.level)) return false;
            if (!this.filter) return true;
            if (this.filterBad) return false;
            if (this.filterRe) return this.filterRe.test(l.text);
            return l.text.toLowerCase().includes(this.filterLower);
        }

        appendToBuffer(added, dropShown = 0) {
            this.recolour();
            if (dropShown > 0) {
                const [, it] = this.buffer.get_iter_at_line(Math.min(dropShown, Math.max(0, this.buffer.get_line_count() - 1)));
                this.buffer.delete(this.buffer.get_start_iter(), it);
            }
            const shown = added.filter((l) => this.matches(l));
            for (const l of shown) {
                const startOffset = this.buffer.get_end_iter().get_offset();
                this.buffer.insert(this.buffer.get_end_iter(), `${l.text}\n`, -1);
                this.buffer.apply_tag(this.tags[l.level], this.buffer.get_iter_at_offset(startOffset), this.buffer.get_end_iter());
            }
            // The limit is for the view as well, not only for the array.
            const excess = this.buffer.get_line_count() - MAX_LINES;
            if (excess > 0) {
                const [, it] = this.buffer.get_iter_at_line(excess);
                this.buffer.delete(this.buffer.get_start_iter(), it);
            }
            const skipped = this.skipped ? ` · skipped ${(this.skipped / 1024 / 1024).toFixed(1)} MB of flood` : '';
            this.status.set_label(`${this.lines.length} lines buffered${skipped} · ${this.path}`);
            if (shown.length && this.follow) this.scrollToEnd();
        }

        rerender() {
            this.buffer.set_text('', -1);
            this.appendToBuffer(this.lines);
            if (this.filterBad) this.status.set_label(`invalid regex (nothing shown) · ${this.path}`);
            else if (!this.lines.length) this.status.set_label(`0 lines · ${this.path}`);
        }

        scrollToEnd() {
            if (this.scrollIdle) return; // one pending scroll is enough
            this.scrollIdle = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
                this.scrollIdle = 0;
                if (this.torn) return GLib.SOURCE_REMOVE;
                const adj = this.scroller.get_vadjustment();
                adj.set_value(adj.get_upper() - adj.get_page_size());
                return GLib.SOURCE_REMOVE;
            });
        }

        /** The window closes. No source may outlive the widgets it touches. */
        teardown() {
            this.torn = true;
            if (this.scrollIdle) { GLib.source_remove(this.scrollIdle); this.scrollIdle = 0; }
            try { this.monitor?.cancel(); } catch (e) { /* already gone */ }
        }
    });
