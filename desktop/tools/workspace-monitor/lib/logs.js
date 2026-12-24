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
const MAX_PENDING = 64 * 1024; // an unterminated fragment longer than this becomes a line
const MAX_LINE = 4096; // one shown line never holds more than this — the bound is BYTES, not just lines

/**
 * The systemd session appends to $XDG_STATE_HOME/workspace/session.log; a
 * checkout-based session to …/workspace/session.log. Tail whichever of the TWO
 * was written to last — never an unrelated app's session.log — and the
 * systemd one when neither exists yet.
 */
export function logPath() {
    const state = GLib.get_user_state_dir();
    const candidates = ['workspace', 'workspace'].map((d) => GLib.build_filenamev([state, d, 'session.log']));
    let best = candidates[0];
    let bestMtime = -1;
    for (const p of candidates) {
        try {
            const t = Gio.File.new_for_path(p).query_info('time::modified', 0, null).get_modification_date_time()?.to_unix() ?? 0;
            if (t > bestMtime) { bestMtime = t; best = p; }
        } catch (e) { /* absent */ }
    }
    return best;
}

/** Classify one line for colouring and level filters. */
export function classifyLine(line) {
    if (/\bERROR\b|JS ERROR|Gjs-CRITICAL|panicked/.test(line)) return 'error';
    if (/\bWARN\b|Gjs-WARNING|Gtk-WARNING/.test(line)) return 'warn';
    if (/^\s*\S+Z\s+INFO\s+workspace_core|workspace_core::/.test(line)) return 'core';
    if (/Gjs-Message|JS LOG/.test(line)) return 'js';
    if (/=== workspace session start/.test(line)) return 'session';
    return 'other';
}

// Line colours for light text on a dark background, and the other way round.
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
            const bar = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6, margin_top: 6, margin_bottom: 6, margin_start: 8, margin_end: 8 });
            this.entry = new Gtk.SearchEntry({ placeholder_text: 'Filter (substring, or re:regex)', hexpand: true });
            this.entry.connect('search-changed', () => { this.setFilter(this.entry.get_text()); this.rerender(); });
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
            // The other two have the theme's own text colour.
            for (const name of [...Object.keys(ON_DARK), 'session', 'other']) {
                const tag = new Gtk.TextTag({ name, ...(name === 'session' ? { weight: 700 } : {}) });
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
                    // An exception here would wedge the tailer for good: log it, go on.
                    // The monitor watches the NAME, so a file removed or renamed under us
                    // resets the view and its recreation arrives as CREATED.
                    try {
                        if (ev === Gio.FileMonitorEvent.DELETED || ev === Gio.FileMonitorEvent.MOVED_OUT || ev === Gio.FileMonitorEvent.RENAMED) this.resetView();
                        else if (ev === Gio.FileMonitorEvent.CHANGED || ev === Gio.FileMonitorEvent.CHANGES_DONE_HINT || ev === Gio.FileMonitorEvent.CREATED) this.readAppended();
                    } catch (e) { logError(e, 'workspace-monitor: log tail'); }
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
         *  the line array — a stale buffer under fresh lines is worse than empty. */
        resetView() {
            this.offset = 0;
            this.lines = [];
            this.pending = '';
            this.skipped = 0;
            this.buffer.set_text('', -1);
            this.status.set_label(`log truncated or replaced · ${this.path}`);
        }

        /** Compile the filter ONCE per edit, not per line per append: `re:` becomes one
         *  RegExp; an invalid one matches nothing and says so, instead of flashing
         *  every line. */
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
            if (size < this.offset) { this.resetView(); skipPartialFirst = false; } // truncated/rotated
            if (size === this.offset) return;
            // A flood (or a long pause) can leave hundreds of MB unread: never decode
            // more than the tail window at once — skip to it and drop the partial line.
            // What was skipped is noted in the status line.
            if (size - this.offset > TAIL_BYTES) {
                this.skipped = (this.skipped ?? 0) + (size - this.offset - TAIL_BYTES);
                this.offset = size - TAIL_BYTES;
                this.pending = ''; // the fragment before the gap belongs to nothing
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
            this.pending = parts.pop(); // an unterminated last line waits for its end
            if (skipPartialFirst) parts.shift();
            // A flood WITHOUT newlines must not grow the fragment forever: past the cap
            // it becomes a line of its own — and like every line it is then cut to
            // MAX_LINE, so 6000 entries can never hold gigabytes.
            if (this.pending.length > MAX_PENDING) { parts.push(this.pending); this.pending = ''; }
            const added = [];
            for (const raw of parts) {
                let line = raw.replace(ANSI, '');
                if (!line.trim()) continue;
                if (line.length > MAX_LINE) line = `${line.slice(0, MAX_LINE)} … [+${line.length - MAX_LINE} chars]`;
                added.push({ text: line, level: classifyLine(line) });
            }
            if (!added.length) return;
            // Only the last MAX_LINES can ever be shown; and no spread — a 512 KB chunk of
            // tiny lines is more arguments than a call may take.
            if (added.length > MAX_LINES) added.splice(0, added.length - MAX_LINES);
            for (const l of added) this.lines.push(l);
            // Records aging out of the tail take their rendered lines with them, even
            // when nothing in this batch is shown: count the evicted matches.
            let dropShown = 0;
            if (this.lines.length > MAX_LINES) for (const l of this.lines.splice(0, this.lines.length - MAX_LINES)) if (this.matches(l)) dropShown++;
            this.appendToBuffer(added, dropShown);
        }

        /** The theme can change while the window is open. GTK tells nobody, so this looks. */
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
            if (shown.length && this.follow) this.scrollToEnd();
        }

        rerender() {
            this.buffer.set_text('', -1);
            this.appendToBuffer(this.lines);
            if (this.filterBad) this.status.set_label(`invalid regex — nothing shown · ${this.path}`);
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

        /** The window is closing: no source may outlive the widgets it touches. */
        teardown() {
            this.torn = true;
            if (this.scrollIdle) { GLib.source_remove(this.scrollIdle); this.scrollIdle = 0; }
            try { this.monitor?.cancel(); } catch (e) { /* already gone */ }
        }
    });
