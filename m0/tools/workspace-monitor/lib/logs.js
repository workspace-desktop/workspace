// workspace-monitor/lib/logs — the session log, live. Tails
// ~/.local/state/workspace/session.log (the compositor's tracing output and every
// GJS component's stderr land there), reading only what was APPENDED since the
// last look — that file has been 200 MB — with a bounded on-screen buffer, a
// filter box (plain substring, or `re:` for a regex), level toggles and follow.

import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

const ANSI = /\x1b\[[0-9;]*[A-Za-z]/g;
const MAX_LINES = 6000; // on-screen bound; older lines fall off the top
const TAIL_BYTES = 512 * 1024; // how much of an existing file to show at first

export function logPath() {
    return GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'session.log']);
}

/** Classify one line for colouring and level filters. */
export function classifyLine(line) {
    if (/\bERROR\b|JS ERROR|Gjs-CRITICAL|panicked/.test(line)) return 'error';
    if (/\bWARN\b|Gjs-WARNING|Gtk-WARNING/.test(line)) return 'warn';
    if (/^\s*\S+Z\s+INFO\s+the_core|the_core::/.test(line)) return 'core';
    if (/Gjs-Message|JS LOG/.test(line)) return 'js';
    if (/=== workspace session start/.test(line)) return 'session';
    return 'other';
}

export const LogsView = GObject.registerClass(
    class LogsView extends Gtk.Box {
        _init() {
            super._init({ orientation: Gtk.Orientation.VERTICAL, spacing: 0 });
            this.lines = []; // [{text, level}]
            this.levels = new Set(['error', 'warn', 'core', 'js', 'session', 'other']);
            this.filter = '';
            this.offset = 0;
            this.follow = true;

            // Toolbar
            const bar = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6, margin_top: 6, margin_bottom: 6, margin_start: 8, margin_end: 8 });
            this.entry = new Gtk.SearchEntry({ placeholder_text: 'Filter (substring, or re:regex)', hexpand: true });
            this.entry.connect('search-changed', () => { this.filter = this.entry.get_text(); this.rerender(); });
            bar.append(this.entry);
            for (const [level, label] of [['error', 'Errors'], ['warn', 'Warnings'], ['core', 'Core'], ['js', 'JS'], ['other', 'Other']]) {
                const b = new Gtk.ToggleButton({ label, active: true });
                b.add_css_class('monitor-level');
                b.add_css_class(`monitor-level-${level}`);
                b.connect('toggled', () => { if (b.get_active()) this.levels.add(level); else this.levels.delete(level); this.rerender(); });
                bar.append(b);
            }
            const followBtn = new Gtk.ToggleButton({ label: 'Follow', active: true });
            followBtn.connect('toggled', () => { this.follow = followBtn.get_active(); if (this.follow) this.scrollToEnd(); });
            bar.append(followBtn);
            const clear = new Gtk.Button({ icon_name: 'edit-clear-symbolic', tooltip_text: 'Clear the view (the file is untouched)' });
            clear.connect('clicked', () => { this.lines = []; this.rerender(); });
            bar.append(clear);
            this.append(bar);

            // Text
            this.view = new Gtk.TextView({ editable: false, cursor_visible: false, monospace: true, wrap_mode: Gtk.WrapMode.NONE, left_margin: 8, right_margin: 8, top_margin: 4 });
            this.view.add_css_class('monitor-log');
            this.buffer = this.view.get_buffer();
            // Gtk.TextBuffer.create_tag is a C varargs convenience with no GJS
            // binding: construct the tags and add them to the table ourselves.
            this.tags = {};
            const table = this.buffer.get_tag_table();
            for (const [name, props] of [
                ['error', { foreground: '#ff6b6b' }],
                ['warn', { foreground: '#f5c451' }],
                ['core', { foreground: '#9fc7ff' }],
                ['js', { foreground: '#9fe3a8' }],
                ['session', { foreground: '#ffffff', weight: 700 }],
                ['other', { foreground: '#c9c7d0' }],
            ]) {
                const tag = new Gtk.TextTag({ name, ...props });
                table.add(tag);
                this.tags[name] = tag;
            }
            const scroller = new Gtk.ScrolledWindow({ vexpand: true, hexpand: true, child: this.view });
            this.scroller = scroller;
            this.append(scroller);

            this.status = new Gtk.Label({ xalign: 0, css_classes: ['dim-label', 'monitor-status'], margin_start: 8, margin_top: 2, margin_bottom: 4 });
            this.append(this.status);

            this.path = logPath();
            this.file = Gio.File.new_for_path(this.path);
            this.loadTail();
            try {
                this.monitor = this.file.monitor_file(Gio.FileMonitorFlags.NONE, null);
                this.monitor.connect('changed', (_m, _f, _o, ev) => {
                    if (ev === Gio.FileMonitorEvent.CHANGED || ev === Gio.FileMonitorEvent.CHANGES_DONE_HINT || ev === Gio.FileMonitorEvent.CREATED) this.readAppended();
                });
            } catch (e) {
                this.status.set_label(`Cannot watch ${this.path}: ${e.message}`);
            }
        }

        loadTail() {
            let size = 0;
            try { size = this.file.query_info('standard::size', 0, null).get_size(); } catch (e) { this.status.set_label(`No log at ${this.path}`); return; }
            const start = Math.max(0, size - TAIL_BYTES);
            this.offset = start;
            this.readAppended(start > 0);
        }

        /** The file shrank (truncated or replaced): forget everything shown, not just
         *  the line array — a stale buffer under fresh lines is worse than empty (review). */
        resetView() {
            this.offset = 0;
            this.lines = [];
            this.pending = '';
            this.skipped = 0;
            this.buffer.set_text('', -1);
            this.status.set_label(`log truncated · ${this.path}`);
        }

        readAppended(skipPartialFirst = false) {
            let size = 0;
            try { size = this.file.query_info('standard::size', 0, null).get_size(); } catch (e) { return; }
            if (size < this.offset) { this.resetView(); skipPartialFirst = false; } // truncated/rotated
            if (size === this.offset) return;
            // A flood (or a long pause) can leave hundreds of MB unread: never decode
            // more than the tail window at once — skip to it and drop the partial line
            // (review). What was skipped is noted in the status line.
            if (size - this.offset > TAIL_BYTES) {
                this.skipped = (this.skipped ?? 0) + (size - this.offset - TAIL_BYTES);
                this.offset = size - TAIL_BYTES;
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
            let chunk = (this.pending ?? '') + text;
            const parts = chunk.split('\n');
            this.pending = parts.pop(); // an unterminated last line waits for its end
            if (skipPartialFirst) parts.shift();
            const added = [];
            for (const raw of parts) {
                const line = raw.replace(ANSI, '');
                if (!line.trim()) continue;
                added.push({ text: line, level: classifyLine(line) });
            }
            if (!added.length) return;
            this.lines.push(...added);
            if (this.lines.length > MAX_LINES) this.lines.splice(0, this.lines.length - MAX_LINES);
            this.appendToBuffer(added);
        }

        matches(l) {
            if (!this.levels.has(l.level)) return false;
            if (!this.filter) return true;
            if (this.filter.startsWith('re:')) {
                try { return new RegExp(this.filter.slice(3), 'i').test(l.text); } catch (e) { return true; }
            }
            return l.text.toLowerCase().includes(this.filter.toLowerCase());
        }

        appendToBuffer(added) {
            const shown = added.filter((l) => this.matches(l));
            if (!shown.length) return;
            // insert_with_tags is C-varargs too: insert, then tag the inserted span.
            for (const l of shown) {
                const startOffset = this.buffer.get_end_iter().get_offset();
                this.buffer.insert(this.buffer.get_end_iter(), `${l.text}\n`, -1);
                this.buffer.apply_tag(this.tags[l.level], this.buffer.get_iter_at_offset(startOffset), this.buffer.get_end_iter());
            }
            // Bound the buffer, not just the array.
            const excess = this.buffer.get_line_count() - MAX_LINES;
            if (excess > 0) {
                const [, it] = this.buffer.get_iter_at_line(excess);
                this.buffer.delete(this.buffer.get_start_iter(), it);
            }
            const skipped = this.skipped ? ` · skipped ${(this.skipped / 1024 / 1024).toFixed(1)} MB of flood` : '';
            this.status.set_label(`${this.lines.length} lines buffered${skipped} · ${this.path}`);
            if (this.follow) this.scrollToEnd();
        }

        rerender() {
            this.buffer.set_text('', -1);
            this.appendToBuffer(this.lines);
            if (!this.lines.length) this.status.set_label(`0 lines · ${this.path}`);
        }

        scrollToEnd() {
            GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
                const adj = this.scroller.get_vadjustment();
                adj.set_value(adj.get_upper() - adj.get_page_size());
                return GLib.SOURCE_REMOVE;
            });
        }

        teardown() {
            try { this.monitor?.cancel(); } catch (e) { /* already gone */ }
        }
    });
