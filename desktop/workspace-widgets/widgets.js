// The desktop widgets. This process runs only while at least one widget is on the
// desktop, and ends when the last one goes. Each widget is a small surface of its
// own above the wallpaper and below every window, so a click beside it still
// reaches the desktop.
//
// It never runs a widget's code. lib/run.js does that in a closed-off process that
// ends after each run.
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import cairo from 'cairo';
import LayerShell from 'gi://Gtk4LayerShell';
import { installUserTheme } from '../workspace-theme/theme.js';
import { onAccentChange } from '../workspace-theme/accent-icons.js';
import { READING_MIN_ALPHA } from '../workspace-theme/translucency.js';
import { watchPaths } from '../workspace-theme/config-path.js';
import { openSettings, perform } from './lib/act.js';
import { Card, CELL, CELL_GAP, shortError } from './lib/card.js';
import { collectLater } from './lib/collect.js';
import { onScreensChange, onSightChange, onWake, readScreens, sight } from './lib/desk.js';
import { endKey, endsDue, needsSight } from './lib/timing.js';
import { allowedSize, cellAt, fit, freeSpot, gridFor, layOut, meets, rectOf } from './lib/grid.js';
import { asksNothing, questionText } from './lib/manifest.js';
import { runWidget } from './lib/run.js';
import { runMain } from './lib/stdio.js';
import * as store from './lib/store.js';

const EDIT_FLAG = GLib.build_filenamev([GLib.get_user_runtime_dir(), 'workspace', 'edit-mode']);
const RETRY_MINUTES = [1, 2, 5, 15, 30, 60];
const CORNER = 26;
const NOTE_SECONDS = 8;
const PRESSES = 4; // clicks that may wait while one is being done

const warn = (id, e) => printerr(`[widgets] ${id}: ${e?.message ?? e}`);
const minutes = (n) => n * 60000;
const editing = () => GLib.file_test(EDIT_FLAG, GLib.FileTest.EXISTS);

let host;

class Desk {
    constructor(id) {
        this.id = id;
        this.window = null;
        this.card = null;
        this.spot = null;      // { screen, column, row, columns, rows, away }
        this.queue = [];
        this.running = false;
        this.due = 0;          // wall clock time of the next refresh, 0 for none
        this.fails = 0;
        this.hidden = false;   // out of sight when it last had something to do
        this.fired = new Set(); // countdowns that already ran the widget, as "name@time"
        this.lastEnd = -Infinity; // when a countdown last ran the widget
        this.commandsAt = -Infinity; // when a run last could start refresh commands
        this.asking = null;
        this.watch = null;
        this.load();
    }

    /** Read the widget's files again. */
    load() {
        // Nothing runs until begin() has checked that the user allowed these files.
        this.ready = false;
        this.widget = store.findWidget(this.id) ?? { id: this.id, dir: null, manifest: null, problems: [{ line: 1, message: 'Its folder is gone' }] };
        this.watch?.cancel();
        // An agent that changes the files sees the new widget at once.
        const { dir, builtin } = this.widget;
        this.watch = dir && !builtin ? watchPaths(() => [`${dir}/widget.json`, `${dir}/widget.js`], () => { this.load(); host.arrange(); this.begin('refresh'); }, { delayMs: 400 }) : null;
    }

    get size() {
        return this.widget.manifest?.size ?? { default: [3, 2], min: [1, 1], max: [12, 12] };
    }

    get settings() {
        return store.readSettings(this.widget);
    }

    /** Put the pane on its place. The first call makes the surface. */
    place(spot, monitor) {
        const moved = JSON.stringify([spot.screen.name, spot.column, spot.row, spot.columns, spot.rows]);
        const sized = !this.spot || this.spot.columns !== spot.columns || this.spot.rows !== spot.rows;
        const grid = JSON.stringify(spot.screen.grid);
        if (this.window && this.monitor !== monitor) this.hide();
        this.spot = spot; // hide() takes it away
        const fresh = !this.window;
        if (fresh) this.#build(monitor);
        else if (moved === this.moved && grid === this.grid) return;
        this.moved = moved;
        this.grid = grid;
        const rect = rectOf(spot.screen.grid, spot);
        LayerShell.set_margin(this.window, LayerShell.Edge.LEFT, rect.x);
        LayerShell.set_margin(this.window, LayerShell.Edge.TOP, rect.y);
        this.card.setSize([spot.columns, spot.rows], host.scale);
        this.window.set_default_size(rect.width, rect.height);
        if (fresh) this.window.present();
        if (sized && !fresh && this.ready) this.run({ name: 'resize' });
    }

    #build(monitor) {
        this.monitor = monitor;
        this.card?.close();
        this.card = new Card(this.widget, { act: (a) => this.act(a), note: (t) => store.addToLog(this.id, [t]) });
        const p = this.widget.manifest?.permissions;
        const window = new Gtk.Window({ decorated: false, resizable: false, css_classes: ['workspace-widget-window'], title: this.widget.manifest?.name ?? this.id });
        LayerShell.init_for_window(window);
        LayerShell.set_namespace(window, `workspace-widget:${this.id}`);
        LayerShell.set_layer(window, LayerShell.Layer.BOTTOM);
        LayerShell.set_monitor(window, monitor);
        LayerShell.set_anchor(window, LayerShell.Edge.TOP, true);
        LayerShell.set_anchor(window, LayerShell.Edge.LEFT, true);
        // The keyboard, for a text field, and for a copy, which Wayland only allows with it.
        LayerShell.set_keyboard_mode(window, LayerShell.KeyboardMode.ON_DEMAND);
        this.frame = new Gtk.Overlay({ child: this.card.root });
        this.chrome = null;
        this.popover = null;
        window.child = this.frame;
        this.#menu();
        this.#drag();
        this.window = window;
        if (host.editing) this.editMode(true);
    }

    // What edit mode lays over the content: built lazily on first edit mode.
    #chrome() {
        const chrome = new Gtk.Overlay({ child: new Gtk.Box({ css_classes: ['workspace-widget-edit'] }), visible: false });
        const remove = new Gtk.Button({ icon_name: 'window-close-symbolic', css_classes: ['circular', 'workspace-widget-remove'], halign: Gtk.Align.END, valign: Gtk.Align.START, tooltip_text: 'Remove from the desktop' });
        remove.update_property([Gtk.AccessibleProperty.LABEL], [`Remove ${this.widget.manifest?.name ?? this.id}`]);
        remove.connect('clicked', () => store.removePlace(this.id));
        const corner = new Gtk.DrawingArea({ content_width: CORNER, content_height: CORNER, halign: Gtk.Align.END, valign: Gtk.Align.END, css_classes: ['workspace-widget-corner'], can_target: false });
        corner.set_draw_func((a, cr, w, h) => {
            const c = a.get_color();
            cr.setSourceRGBA(c.red, c.green, c.blue, c.alpha);
            cr.setLineWidth(3);
            cr.setLineCap(1);
            cr.arc(w - 17, h - 17, 8, 0, Math.PI / 2);
            cr.stroke();
            cr.$dispose();
        });
        chrome.add_overlay(corner);
        chrome.add_overlay(remove);
        return chrome;
    }

    editMode(on) {
        if (on && !this.chrome && this.frame) {
            this.chrome = this.#chrome();
            this.frame.add_overlay(this.chrome);
        }
        if (this.chrome) this.chrome.visible = on;
    }

    #ensurePopover() {
        if (this.popover) return this.popover;
        const popover = new Gtk.Popover({ has_arrow: false, css_classes: ['workspace-menu'], halign: Gtk.Align.START });
        popover.set_parent(this.frame);
        const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const item = (label, run) => {
            const b = new Gtk.Button({ label, has_frame: false, css_classes: ['flat', 'menu-item'] });
            b.get_child().xalign = 0;
            b.connect('clicked', () => { popover.popdown(); run(); });
            box.append(b);
        };
        item('Refresh', () => { this.fails = 0; this.begin('refresh'); });
        item('Settings…', () => this.#settings());
        box.append(new Gtk.Separator());
        item('Remove', () => store.removePlace(this.id));
        popover.child = box;
        this.popover = popover;
        return popover;
    }

    #menu() {
        const click = new Gtk.GestureClick({ button: 3, propagation_phase: Gtk.PropagationPhase.CAPTURE });
        click.connect('pressed', (g, _n, x, y) => {
            g.set_state(Gtk.EventSequenceState.CLAIMED);
            const popover = this.#ensurePopover();
            popover.pointing_to = new Gdk.Rectangle({ x, y, width: 1, height: 1 });
            popover.popup();
        });
        this.frame.add_controller(click);
    }

    #settings() {
        try { openSettings(this.id); } catch (e) { this.fault(e); }
    }

    // Move and resize, in edit mode or while Super is down. The pane itself stays
    // where it is until the button goes up. A picture of it follows the pointer.
    #drag() {
        const drag = new Gtk.GestureDrag({ button: 1, propagation_phase: Gtk.PropagationPhase.CAPTURE });
        let move = null;
        drag.connect('drag-begin', (g, x, y) => {
            const held = (g.get_current_event_state() & Gdk.ModifierType.SUPER_MASK) !== 0;
            if (!host.editing && !held) { g.set_state(Gtk.EventSequenceState.DENIED); return; }
            const [w, h] = [this.frame.get_width(), this.frame.get_height()];
            // The remove button keeps its click.
            if (host.editing && x > w - 40 && y < 40) { g.set_state(Gtk.EventSequenceState.DENIED); return; }
            g.set_state(Gtk.EventSequenceState.CLAIMED);
            move = { x, y, resize: x > w - CORNER && y > h - CORNER };
        });
        drag.connect('drag-update', (_g, dx, dy) => {
            if (!move || (!move.on && Math.hypot(dx, dy) < 6)) return;
            move.on = true;
            host.guide(this, move, dx, dy);
        });
        const end = (keep) => {
            if (move?.on) host.drop(this, keep);
            move = null;
        };
        drag.connect('drag-end', () => end(true));
        drag.connect('cancel', () => end(false));
        this.frame.add_controller(drag);
    }

    hide() {
        this.popover?.unparent();
        this.popover = null;
        this.chrome = null;
        this.window?.destroy();
        this.window = null;
        this.card?.close();
        this.card = null;
        this.spot = null;
    }

    gone() {
        this.asking?.cancel();
        this.watch?.cancel();
        this.hide();
        this.dead = true;
    }

    // --- content ------------------------------------------------------------------

    /** Show what there is to show, and refresh when it is time. */
    begin(name = null) {
        if (!this.card) return;
        this.card.widget = this.widget;
        this.ready = false;
        const { manifest, problems } = this.widget;
        if (!manifest) {
            const [p] = problems;
            store.addToLog(this.id, problems.map((x) => `widget.json line ${x.line}: ${x.message}`));
            this.card.message(`${this.id} has a mistake`, p.message);
            return;
        }
        if (!asksNothing(manifest) && !store.isAllowed(this.widget)) {
            if (store.wasAllowed(this.widget)) this.card.message(manifest.name, 'It changed and now asks for something else.', ['Review', () => this.ask()]);
            else {
                this.card.message(manifest.name, 'It waits for your answer.', ['Review', () => this.ask()]);
                this.ask();
            }
            return;
        }
        this.ready = true;
        const last = store.readLast(this.id);
        this.card.settings = this.settings;
        if (last?.tree) this.#show(last.tree);
        else this.card.message(manifest.name, 'It gets its content now.');
        this.at = last?.at ?? 0;
        if (last?.error) this.#showError(last.error);
        const every = manifest.refreshMinutes;
        // A file that changed, a new setting or the menu asks for a refresh now, and so
        // does a tree made for another size, for example on the screen it came from.
        const now = name !== null || !last?.tree || last.version !== this.version() || String(last.size) !== String(this.cells());
        this.due = now ? Date.now() : every ? (last.next ?? last.at + minutes(every)) : 0;
        this.next = name ?? 'refresh';
        host.schedule();
    }

    /** Its size in cells, as widget.js gets it. */
    cells() {
        return [this.spot?.columns ?? 3, this.spot?.rows ?? 2];
    }

    version() {
        const when = (f) => { try { return Gio.File.new_for_path(`${this.widget.dir}/${f}`).query_info('time::modified', 0, null).get_attribute_uint64('time::modified'); } catch (e) { return 0; } };
        return `${when('widget.js')} ${when('widget.json')}`;
    }

    #show(tree) {
        try {
            this.card.show(tree);
        } catch (e) {
            warn(this.id, e);
            this.card.message(`${this.widget.manifest.name} has a problem`, 'Its content could not be drawn.');
        }
    }

    #showError(error) {
        try {
            this.#describe(error);
        } catch (e) {
            warn(this.id, e); // an old last.json may hold anything
            this.card.message(`${this.widget.manifest.name} has a problem`, 'Its last error cannot be shown.', ['Try again', () => this.begin('refresh')]);
        }
    }

    #describe(error) {
        if (error.key) this.card.message(this.widget.manifest.name, `${shortError(error)}.`, ['Open Settings', () => this.#settings()]);
        else if (this.card.text) this.card.stale(error, this.at);
        else this.card.message(`${this.widget.manifest.name} has a problem`, `${shortError(error)}.`, ['Try again', () => this.begin('refresh')]);
    }

    /** The one question, once for each set of permissions. */
    async ask() {
        if (this.asking) return;
        const asking = new Gio.Cancellable();
        this.asking = asking;
        const { manifest } = this.widget;
        const key = JSON.stringify(manifest.permissions);
        const { AskDialog } = await import('../workspace-settings/lib/dialog.js');
        if (this.dead || asking.is_cancelled()) return;
        styleQuestions();
        const dialog = new AskDialog({
            message: `Allow the widget "${manifest.name}"?`,
            detail: questionText(manifest),
            buttons: [store.wasAllowed(this.widget) ? 'Not now' : 'Remove it', 'Allow'], cancel_button: 0,
        });
        dialog.choose(null, asking, (d, result) => {
            if (this.asking === asking) this.asking = null;
            let answer = -1;
            try { answer = d.choose_finish(result); } catch (e) { /* closed from here */ }
            if (this.dead || answer < 0) return;
            if (answer === 1) {
                // The files may have changed while the question was open.
                if (JSON.stringify(this.widget.manifest?.permissions) === key) store.allow(this.widget);
                this.begin('refresh');
            } else if (!store.wasAllowed(this.widget)) store.removePlace(this.id);
        });
    }

    /** A click or key press on a node. GTK calls this, never the widget's code. */
    act(action) {
        if (!this.ready || host.editing) return;
        if (action.refresh) { this.fails = 0; this.run({ name: 'refresh' }); return; }
        if (action.event !== undefined) { this.run({ name: action.event, value: action.value ?? null }, true); return; }
        perform(this.widget, this.settings, action, this.frame).then(() => { if (action.command) this.run({ name: 'refresh' }); }, (e) => this.fault(e));
    }

    /** Say for a few seconds why a click did nothing. */
    fault(e) {
        store.addToLog(this.id, [e.message]);
        if (!this.card) return;
        this.card.stale({ message: e.message }, null);
        GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, NOTE_SECONDS, () => {
            const last = store.readLast(this.id);
            this.card?.stale(last?.error ?? null, this.at);
            return GLib.SOURCE_REMOVE;
        });
    }

    run(event, byUser = false, end = false) {
        if (!byUser) this.queue = this.queue.filter((q) => q.byUser || q.event.name !== event.name);
        if (this.queue.length >= PRESSES) return;
        this.queue.push({ event, byUser, end });
        this.#next().catch((e) => warn(this.id, e));
    }

    async #next() {
        if (this.running) return;
        this.running = true;
        try {
            while (this.queue.length > 0 && this.ready && !this.dead) {
                const { event, byUser, end } = this.queue.shift();
                const { widget } = this;
                const { manifest } = widget;
                const settings = this.settings;
                // Only a click has this, and it ends with the run.
                const doing = byUser ? (a) => {
                    // The user allowed the files this run began with, not new ones.
                    if (this.dead || widget !== this.widget || !this.ready) throw new Error('The widget changed while it ran');
                    return perform(widget, settings, a, this.frame);
                } : null;
                // A countdown's run starts refresh commands no more often than a refresh would.
                const commandsEvery = minutes(manifest.refreshMinutes ?? 60);
                const refreshCommands = byUser || !end || Date.now() - this.commandsAt >= commandsEvery;
                if (!byUser && refreshCommands) this.commandsAt = Date.now();
                const size = this.cells();
                const r = await runWidget(widget, {
                    event, byUser, settings, state: store.readState(this.id), size, perform: doing,
                    refreshCommands,
                });
                // The files, the answer or the place changed while it ran.
                if (this.dead || widget !== this.widget || !this.ready) continue;
                store.addToLog(this.id, r.log);
                if (!r.error) store.writeState(this.id, r.state);
                this.#done(r, manifest, settings, size);
            }
        } finally {
            this.running = false;
        }
    }

    #done(r, manifest, settings, size) {
        const now = Date.now();
        const before = store.readLast(this.id);
        const every = manifest.refreshMinutes;
        if (!r.error) {
            this.fails = 0;
            this.at = now;
            if (this.fired.size > 20) this.fired = new Set([...this.fired].slice(-20));
            this.due = every ? now + minutes(every) : 0;
            store.writeLast(this.id, { tree: r.tree, size, at: now, next: this.due, version: this.version(), error: null });
            if (!this.card) return;
            this.card.settings = settings;
            this.card.stale(null);
            this.#show(r.tree);
        } else {
            // Try again soon, then ever later. A missing key waits for Settings.
            const wait = RETRY_MINUTES[Math.min(this.fails, RETRY_MINUTES.length - 1)];
            this.fails++;
            this.due = r.error.key || !every ? 0 : now + minutes(Math.min(wait, Math.max(every, 1) * 4));
            store.writeLast(this.id, { tree: before?.tree ?? null, size: before?.size, at: before?.at ?? 0, next: this.due, version: this.version(), error: r.error });
            if (this.card) this.#showError(r.error);
        }
        collectLater();
        host.schedule();
    }

    /** The rectangle in the coordinates the Core uses for windows. */
    get area() {
        const { screen } = this.spot;
        const r = rectOf(screen.grid, this.spot);
        return { name: screen.name, x: screen.x + screen.usable.x + r.x, y: screen.y + screen.usable.y + r.y, width: r.width, height: r.height };
    }
}

// The question looks like every other one in Workspace. Its styles load with the first one.
let questions = null;
function styleQuestions() {
    if (questions) return;
    questions = new Gtk.CssProvider();
    questions.load_from_path(GLib.build_filenamev([store.KIT_DIR, '..', 'workspace-settings', 'style.css']));
    Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), questions, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
}

class Host {
    constructor(end) {
        this.end = end;
        this.desks = new Map();
        this.screens = [];
        this.editing = editing();
        this.scale = 1;
        this.timer = 0;
        this.stopListening = null;
        this.keep = [];
    }

    async start() {
        const settings = Gtk.Settings.get_default();
        const scale = () => Math.min(3, Math.max(0.5, (settings.gtk_xft_dpi > 0 ? settings.gtk_xft_dpi : 98304) / 98304));
        this.scale = scale();
        settings.connect('notify::gtk-xft-dpi', () => { this.scale = scale(); this.refreshScreens(); });
        this.keep.push(installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent: true, minAlpha: READING_MIN_ALPHA }));
        const stopAccent = onAccentChange(() => {
            for (const d of this.desks.values()) d.card?.redraw();
        });
        this.keep.push({ cancel: stopAccent });
        const css = new Gtk.CssProvider();
        css.load_from_string(HOST_CSS);
        Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);

        this.#watchFolder(store.DESKTOP_DIR, () => this.sync());
        this.#watchFolder(store.SETTINGS_DIR, (id) => {
            const desk = this.desks.get(id);
            if (desk?.ready) { desk.fails = 0; desk.begin('settings'); }
        });
        GLib.mkdir_with_parents(GLib.path_get_dirname(EDIT_FLAG), 0o700);
        // Only this file: the bar writes others into that folder all the time.
        const flag = Gio.File.new_for_path(EDIT_FLAG).monitor_file(Gio.FileMonitorFlags.WATCH_MOVES, null);
        this.keep.push(flag);
        flag.connect('changed', () => {
            const on = editing();
            if (on === this.editing) return;
            this.editing = on;
            for (const d of this.desks.values()) d.editMode(on);
        });
        const monitors = Gdk.Display.get_default().get_monitors();
        this.keep.push(monitors);
        monitors.connect('items-changed', () => this.refreshScreens());
        onScreensChange(() => this.refreshScreens());
        onWake(() => this.schedule());
        await this.refreshScreens();
        this.sync();
    }

    #watchFolder(dir, changed) {
        GLib.mkdir_with_parents(dir, 0o700);
        const monitor = Gio.File.new_for_path(dir).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
        const waiting = new Map();
        monitor.connect('changed', (_m, file, other) => {
            for (const f of [file, other]) {
                const id = f?.get_basename()?.replace(/\.json$/, '');
                if (!id || waiting.has(id)) continue;
                waiting.set(id, GLib.timeout_add(GLib.PRIORITY_DEFAULT, 120, () => { waiting.delete(id); changed(id); return GLib.SOURCE_REMOVE; }));
            }
        });
        this.keep.push(monitor);
    }

    /** Make the widgets on the screen match the files in the desktop folder. */
    sync() {
        const ids = store.placedIds();
        for (const [id, d] of this.desks) {
            if (ids.includes(id)) continue;
            d.gone();
            this.desks.delete(id);
        }
        if (store.desktopEmpty()) { this.end(); return; }
        const fresh = ids.filter((id) => !this.desks.has(id));
        for (const id of fresh) this.desks.set(id, new Desk(id));
        this.arrange();
    }

    async refreshScreens() {
        const monitors = Gdk.Display.get_default().get_monitors();
        const all = [...Array(monitors.get_n_items()).keys()].map((i) => monitors.get_item(i));
        let known = [];
        try { known = await readScreens(); } catch (e) { warn('screens', e); }
        this.screens = all.map((m) => {
            const g = m.get_geometry();
            const s = known.find((k) => k.name === m.get_connector())
                ?? { name: m.get_connector() ?? '?', primary: false, monitor: null, x: g.x, y: g.y, usable: { x: 0, y: 0, width: g.width, height: g.height } };
            return { ...s, gdk: m, grid: gridFor(s.usable.width, s.usable.height, CELL * this.scale, CELL_GAP * this.scale) };
        });
        this.arrange();
    }

    arrange() {
        // One without a file was just taken off, and sync() ends it in a moment. A place
        // written for it here would bring it back.
        const widgets = [...this.desks.values()].map((d) => ({ id: d.id, place: store.readPlace(d.id), size: d.size })).filter((w) => w.place !== null);
        const spots = layOut(widgets, this.screens);
        for (const { id, place } of widgets) {
            const desk = this.desks.get(id);
            const spot = spots.get(id);
            if (!spot) { desk.hide(); continue; }
            // Only a new widget gets its place written down. Moving around because a
            // screen is gone or a bar grew is not the user's wish.
            if (!Number.isInteger(place.column)) this.#save(id, spot);
            const fresh = !desk.window || desk.monitor !== spot.screen.gdk;
            desk.place(spot, spot.screen.gdk);
            if (fresh) desk.begin();
        }
    }

    #save(id, { screen, column, row, columns, rows }) {
        store.writePlace(id, { output: screen.name, ...(screen.monitor ? { monitor: screen.monitor } : {}), column, row, columns, rows });
    }

    // --- time ------------------------------------------------------------------------

    /**
     * One timer for every refresh, clock and countdown there is. None when nothing is
     * due, and nothing for a card that is out of sight: a change on the desktop wakes it.
     * Clocks and countdowns move together on whole seconds of the wall clock, so any
     * number of them costs at most one wakeup a second.
     */
    schedule() {
        if (this.timer) GLib.source_remove(this.timer);
        this.timer = 0;
        const now = Date.now();
        let wait = Infinity;
        let moves = Infinity;
        for (const d of this.desks.values()) {
            if (d.hidden || !d.spot) continue;
            if (d.due && d.ready) wait = Math.min(wait, Math.max(0, d.due - now));
            const tick = d.card?.drawn?.tick;
            if (tick) moves = Math.min(moves, tick(now));
            if (d.ready && d.card?.drawn) wait = Math.min(wait, endsDue(d.card.drawn.ends, { at: d.at, now, fired: d.fired, lastEnd: d.lastEnd }).wake);
        }
        if (moves !== Infinity) wait = Math.min(wait, Math.ceil((now + moves) / 1000) * 1000 - now);
        this.#watchSight(moves !== Infinity);
        if (wait === Infinity) return;
        // A late clock is worse than a second wakeup, so the time is exact below an hour.
        this.timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, Math.min(wait + 5, 3600000), () => {
            this.timer = 0;
            this.tick().catch((e) => warn('time', e));
            return GLib.SOURCE_REMOVE;
        });
    }

    /** Runs what is due. Clocks moved in schedule(), and need no question to the Core. */
    async tick() {
        // What this widget wants to run for now, or null.
        const wants = (d, now) => {
            if (!d.spot || !d.ready) return null;
            const due = d.due && d.due <= now + 50;
            // A countdown that ended since its tree was made runs the widget once,
            // and a widget runs this way at most once a minute.
            const { fire, ended } = endsDue(d.card?.drawn?.ends ?? [], { at: d.at, now, fired: d.fired, lastEnd: d.lastEnd });
            return due || fire ? { due, fire, ended } : null;
        };
        const before = Date.now();
        const seen = [...this.desks.values()].some((d) => wants(d, before)) ? await sight() : null;
        // While the Core answered, a click may have run a widget or taken one away.
        // So ask each one again, and let nothing come between that and its run.
        const now = Date.now();
        for (const d of seen ? this.desks.values() : []) {
            const want = wants(d, now);
            if (!want) continue;
            const { due, fire, ended } = want;
            d.hidden = !seen(d.area);
            if (d.hidden) continue;
            if (fire) {
                for (const e of ended) d.fired.add(endKey(e));
                d.lastEnd = now;
                d.run({ name: fire.name, value: null }, false, true);
            }
            if (due) { d.due = 0; d.run({ name: d.next ?? 'refresh' }); d.next = 'refresh'; }
        }
        this.schedule();
    }

    // Listen for window/lock/blanking changes only when a card needs it:
    // - a visible card has a live ticking clock or countdown (so covering it stops the 1s timer), or
    // - a hidden card has a pending refresh, clock, or countdown waiting to catch up when uncovered.
    // Cards with only periodic refreshes check sight() when their timer fires, causing zero wakeups
    // during normal window activity between refreshes.
    #watchSight(anyLiveTick = false) {
        const states = [...this.desks.values()].map((d) => ({
            spot: !!d.spot,
            hidden: d.hidden,
            ready: d.ready,
            due: !!d.due,
            hasTicks: !!d.card?.drawn?.hasTicks,
            hasEnds: (d.card?.drawn?.ends?.length ?? 0) > 0,
        }));
        if (!needsSight(states, anyLiveTick)) {
            this.stopListening?.();
            this.stopListening = null;
            return;
        }
        if (this.stopListening) return;
        const check = async () => {
            try {
                const seen = await sight();
                let shown = false;
                for (const d of this.desks.values()) {
                    if (!d.spot) continue;
                    const hidden = !seen(d.area);
                    if (d.hidden && !hidden) shown = true;
                    d.hidden = hidden;
                }
                // A card that shows again catches up on what it missed.
                if (shown) await this.tick();
                else this.schedule();
            } catch (e) {
                warn('time', e);
            }
        };
        this.stopListening = onSightChange(check);
        GLib.idle_add(GLib.PRIORITY_LOW, () => {
            if (this.stopListening) check();
            return GLib.SOURCE_REMOVE;
        });
    }

    // --- moving ----------------------------------------------------------------------

    #taken(desk, screen) {
        return [...this.desks.values()].filter((d) => d !== desk && d.spot?.screen.name === screen.name).map((d) => d.spot);
    }

    guide(desk, move, dx, dy) {
        const { spot } = desk;
        const from = desk.area;
        const px = from.x + move.x + dx;
        const py = from.y + move.y + dy;
        let screen = spot.screen;
        const taken = () => this.#taken(desk, screen);
        let to;
        let rect;
        if (move.resize) {
            const { grid } = screen;
            const step = grid.cell + grid.gap;
            const [w, h] = [Math.max(grid.cell, from.width + dx), Math.max(grid.cell, from.height + dy)];
            const [columns, rows] = allowedSize(desk.size, [Math.round((w + grid.gap) / step), Math.round((h + grid.gap) / step)]);
            const want = { column: spot.column, row: spot.row, columns: Math.min(columns, grid.columns - spot.column), rows: Math.min(rows, grid.rows - spot.row) };
            to = taken().some((t) => meets(want, t)) ? this.target?.to ?? spot : want;
            rect = { x: from.x, y: from.y, width: w, height: h };
        } else {
            screen = this.screens.find((s) => px >= s.x && px < s.x + s.usable.x + s.usable.width + 1 && py >= s.y && py < s.y + s.usable.y + s.usable.height + 1) ?? this.target?.screen ?? screen;
            const at = cellAt(screen.grid, from.x + dx - screen.x - screen.usable.x, from.y + dy - screen.y - screen.usable.y);
            to = freeSpot(screen.grid, fit(screen.grid, { ...at, columns: spot.columns, rows: spot.rows }), taken());
            // Another screen may have no room for it. Then it stays where it was last.
            if (taken().some((t) => meets(to, t))) ({ screen, to } = this.target ?? { screen: spot.screen, to: spot });
            rect = { x: from.x + dx, y: from.y + dy, width: from.width, height: from.height };
        }
        this.target = { screen, to };
        this.sheet ??= new Sheet();
        this.sheet.show(desk, screen, to, { ...rect, x: rect.x - screen.x - screen.usable.x, y: rect.y - screen.y - screen.usable.y }, move.resize);
        desk.card.root.opacity = 0.35;
    }

    drop(desk, keep) {
        this.sheet?.hide();
        this.sheet = null;
        const { target } = this;
        this.target = null;
        if (desk.card) desk.card.root.opacity = 1;
        if (!keep || !target || this.desks.get(desk.id) !== desk) return;
        this.#save(desk.id, { screen: target.screen, ...target.to });
        this.arrange();
    }
}

/** The surface over the whole free area that shows a move: the cells, the target and the picture. */
class Sheet {
    show(desk, screen, to, rect, resize) {
        if (this.screen !== screen.name) {
            this.hide();
            this.screen = screen.name;
            this.#build(screen, desk, resize);
        }
        const r = rectOf(screen.grid, to);
        this.target.set_size_request(r.width, r.height);
        this.fixed.move(this.target, r.x, r.y);
        this.picture.set_size_request(Math.round(rect.width), Math.round(rect.height));
        this.fixed.move(this.picture, rect.x, rect.y);
        if (!this.window.visible) this.window.present();
    }

    #build(screen, desk, resize) {
        const window = new Gtk.Window({ decorated: false, css_classes: ['workspace-widget-window'] });
        LayerShell.init_for_window(window);
        LayerShell.set_namespace(window, 'workspace-widget-guide');
        LayerShell.set_layer(window, LayerShell.Layer.BOTTOM);
        LayerShell.set_monitor(window, screen.gdk);
        for (const e of ['TOP', 'BOTTOM', 'LEFT', 'RIGHT']) LayerShell.set_anchor(window, LayerShell.Edge[e], true);
        // The press belongs to the widget's own surface. This one lets everything through.
        window.connect('realize', () => {
            window.get_surface().set_input_region(new cairo.Region());
        });
        this.fixed = new Gtk.Fixed({ overflow: Gtk.Overflow.HIDDEN });
        this.target = new Gtk.Box({ css_classes: ['workspace-widget-target'] });
        // A still picture: the content may change under the pointer, and nobody needs to see it then.
        // A new size lays the content out again, so a resize shows an empty pane instead.
        const live = new Gtk.WidgetPaintable({ widget: desk.card.root });
        this.picture = resize ? new Gtk.Box({ css_classes: ['workspace-widget', 'workspace-widget-ghost'] })
            : new Gtk.Picture({ paintable: live.get_current_image(), content_fit: Gtk.ContentFit.FILL, can_shrink: true, opacity: 0.9 });
        for (const w of resize ? [this.picture, this.target] : [this.target, this.picture]) this.fixed.put(w, 0, 0);
        window.child = this.fixed;
        this.window = window;
    }

    hide() {
        this.window?.destroy();
        this.window = null;
        this.screen = null;
    }
}

const HOST_CSS = `
.workspace-menu > contents { background: @workspace_panel_bg; color: @workspace_panel_fg; border-radius: 14px; padding: 8px; border: 1px solid alpha(currentColor, 0.1); box-shadow: 0 6px 20px rgba(0,0,0,0.14); }
.workspace-menu button.menu-item { background: transparent; border: none; box-shadow: none; color: inherit; padding: 6px 12px; min-height: 22px; min-width: 150px; border-radius: 8px; font-weight: 400; }
.workspace-menu button.menu-item:hover { background: alpha(currentColor, 0.12); }
.workspace-menu separator { background: alpha(currentColor, 0.14); margin: 3px 8px; }
.workspace-widget-edit { border-radius: 18px; box-shadow: inset 0 0 0 2px alpha(@workspace_accent, 0.9); background: alpha(@workspace_accent, 0.06); }
.workspace-widget-corner { color: @workspace_accent; }
.workspace-widget-target { border-radius: 18px; background: alpha(@workspace_accent, 0.22); box-shadow: inset 0 0 0 2px @workspace_accent; }
.workspace-widget-ghost { opacity: 0.7; }
button.workspace-widget-remove { min-width: 24px; min-height: 24px; padding: 0; margin: 7px; background: @workspace_panel_tint; color: @workspace_panel_fg; border: 1px solid alpha(currentColor, 0.2); box-shadow: none; }
button.workspace-widget-remove:hover { background: mix(@workspace_panel_tint, @workspace_panel_fg, 0.2); }
`;

runMain(async () => {
    // Nothing on the desktop: end before GTK loads anything.
    if (store.desktopEmpty()) return 0;
    GLib.set_prgname('workspace-widgets');
    GLib.set_application_name('Widgets');
    if (!Gtk.init_check()) throw new Error('[widgets] there is no display');
    if (!LayerShell.is_supported()) throw new Error('[widgets] this compositor has no layer shell');
    await new Promise((resolve, reject) => {
        host = new Host(resolve);
        host.start().catch(reject);
    });
    return 0;
});
