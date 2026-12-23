#!/usr/bin/env -S gjs -m
//
// the-tour: Open House, a tour of the desktop with the W as an estate agent.
//
// It runs when somebody opens it (the last page of the setup, Settings or the
// search) and nothing of it stays behind when it closes. README.md describes
// the parts.
//
//   gjs -m tour.js                the front door, or the floor plan on a later visit
//   gjs -m tour.js --page PAGE    front, plan, keys or deed
//   gjs -m tour.js --room ROOM    straight into one room

import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GLibUnix from 'gi://GLibUnix';
import Gtk from 'gi://Gtk?version=4.0';
import Layer from 'gi://Gtk4LayerShell?version=1.0';
import Pango from 'gi://Pango';
import PangoCairo from 'gi://PangoCairo';
import system from 'system';

import { installUserTheme } from '../the-theme/theme.js';
import { bindings } from '../the-settings/lib/shortcuts.js';
import { Card } from './card.js';
import { ROOM, ROOMS, agentLine } from './copy.js';
import { LENGTH, Film } from './film.js';
import { Runner, SETTINGS, lesson } from './lessons.js';
import { lookControls } from './look.js';
import { GST_OWN, Music } from './music.js';
import { R, C, G, setSans } from './paint.js';
import { palette } from './palette.js';
import { House } from './plan.js';
import { glyph, logo } from './rooms.js';
import { Samples } from './samples.js';
import { aimed, barItems, keyLabel, layoutOwed, markViewed, nextRoom, noted, overviewCorner, owed, parseState, unnoted, viewed } from './state.js';
import { css } from './style.js';
import { World, readConfig, writeText } from './world.js';
import { Art, ESC, animate, announce, box, button, icon, label, onKey, say, wMark } from './widgets.js';

const DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const ROOT = GLib.getenv('THESHELL_ROOT') || GLib.build_filenamev([DIR, '..']);
const STATE = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'tour.json']);
const STATS = GLib.getenv('THESHELL_TOUR_STATS') !== null;
const T0 = GLib.get_monotonic_time();
const stat = (text) => STATS && printerr(`tour-stat ${text}`);

const read = (p) => {
    try {
        return new TextDecoder().decode(GLib.file_get_contents(p)[1]);
    } catch (e) {
        return null;
    }
};

const option = (args, name) => (args.includes(name) ? args[args.indexOf(name) + 1] : null);

class Tour {
    constructor(app) {
        this.app = app;
        this.state = parseState(read(STATE));
        const settings = Gtk.Settings.get_default();
        for (const f of ['LibreCaslonCondensed.ttf', 'LibreCaslonCondensed-Italic.ttf']) {
            try {
                PangoCairo.FontMap.get_default().add_font_file(GLib.build_filenamev([DIR, 'fonts', f]));
            } catch (e) { /* Pango before 1.56: headlines use the system serif */ }
        }
        this.ui = {
            pal: palette('#3584e4', false), u: 16, width: 1280, height: 720, order: ROOMS,
            reduced: false, focusVisible: () => this.main?.focus_visible ?? false,
        };
        // The right size comes with the first surface. Until then, the first screen's.
        const screen = Gdk.Display.get_default().get_monitors().get_item(0)?.get_geometry();
        if (screen) Object.assign(this.ui, { width: screen.width, height: screen.height });
        this.provider = new Gtk.CssProvider();
        // Above the theme: the house looks the same in every theme.
        Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), this.provider, Gtk.STYLE_PROVIDER_PRIORITY_USER + 10);
        this.world = new World((s) => this.changed(s), (f) => this.flag(f));
        this.world.note = (k, v) => this.intend(k, v);
        this.world.practice = () => this.state.place?.ws;
        this.world.noteLayout = (ws, mode) => this.room?.placed === true
            && this.save({ place: aimed(this.state.place, ws, this.world.state.layouts, mode) });
        this.samples = new Samples(app, this.ui, () => this.card?.grab());
        this.samples.onClosed = (name) => this.reopen(name);
        this.music = new Music({ muted: this.state.muted, onFail: () => this.page?.silent?.() });
        this.restyle();
        this.theme = installUserTheme({ Gtk, Gdk, Gio, GLib }, { onConfig: () => this.recolour() });
        this.world.iface?.connect('changed::color-scheme', () => this.recolour());
        // The person's own choice, or a graphics card that only exists in software.
        const calm = () => { this.ui.reduced = !settings.gtk_enable_animations || this.world.iface?.get_boolean('enable-animations') === false || this.slow === true; };
        calm();
        settings.connect('notify::gtk-enable-animations', calm);
        this.world.iface?.connect('changed::enable-animations', calm);
        this.world.slowGraphics().then((slow) => { this.slow = slow; calm(); });
        const larger = () => this.resize(this.ui.width, this.ui.height, true);
        settings.connect('notify::gtk-xft-dpi', larger);
        this.world.iface?.connect('changed::text-scaling-factor', larger);
        // GLib 2.84 and older have this function only in GLib.
        (GLibUnix.signal_add ?? GLib.unix_signal_add)(GLib.PRIORITY_DEFAULT, 15, () => {
            this.quit();
            return GLib.SOURCE_REMOVE;
        });
        // A tour that died in a lesson left a note of what to put back.
        if (this.state.undo || this.state.place) this.restored = this.putAllBack();
    }

    // --- look --------------------------------------------------------------------

    restyle() {
        const settings = Gtk.Settings.get_default();
        const { ui } = this;
        const f = Pango.FontDescription.from_string(settings.gtk_font_name || 'Sans 11');
        const points = f.get_size() > 0 ? f.get_size() / Pango.SCALE : 11;
        // GTK has no text size of its own under every compositor, so ask the setting then.
        const larger = settings.gtk_xft_dpi > 0 ? settings.gtk_xft_dpi / 1024 / 96 : this.world.iface?.get_double('text-scaling-factor') ?? 1;
        const text = Math.min(2, Math.max(0.8, (points / 11) * larger));
        const room = Math.min(2.6, Math.max(0.84, Math.min(ui.width / 1500, ui.height / 860)));
        ui.u = 16 * text * room;
        // Every picture holds on to this one object.
        Object.assign(ui.pal, palette(this.world.value('accent') ?? '#3584e4', this.world.value('scheme') === 'prefer-dark'));
        stat(`unit ${ui.u.toFixed(2)} px for ${ui.width} by ${ui.height}, ${settings.gtk_font_name} times ${larger}`);
        setSans(f.get_family());
        this.provider.load_from_string(css(ui.pal, ui.u, f.get_family(), 16 * room));
    }

    recolour() {
        const before = JSON.stringify(this.ui.pal);
        this.restyle();
        if (before === JSON.stringify(this.ui.pal)) return;
        this.page?.recolour?.();
        if (this.card) this.redraw(this.card.win);
    }

    redraw(widget) {
        widget.queue_draw();
        for (let c = widget.get_first_child(); c; c = c.get_next_sibling()) this.redraw(c);
    }

    resize(w, h, force = false) {
        const { ui } = this;
        if (!force && Math.abs(ui.width - w) < 2 && Math.abs(ui.height - h) < 2) return;
        Object.assign(ui, { width: w, height: h });
        this.restyle();
        // Pages are laid out for one size, so build the page again.
        if (this.page && !this.page.busy?.()) this.go(this.page.name, { again: true });
    }

    // --- state -------------------------------------------------------------------

    save(patch) {
        this.state = { ...this.state, ...patch };
        try {
            GLib.mkdir_with_parents(GLib.path_get_dirname(STATE), 0o700);
            return writeText(STATE, `${JSON.stringify(this.state, null, 2)}\n`, 0o600);
        } catch (e) {
            printerr(`tour: could not save ${STATE}: ${e.message}`);
            return false;
        }
    }

    // --- the full screen pages -----------------------------------------------------

    window() {
        if (this.main) return this.main;
        const win = this.main = new Gtk.Window({ application: this.app, title: 'Workspace tour', css_classes: ['tour'], decorated: false });
        Layer.init_for_window(win);
        Layer.set_namespace(win, 'theshell-tour');
        Layer.set_layer(win, Layer.Layer.OVERLAY);
        for (const e of ['TOP', 'BOTTOM', 'LEFT', 'RIGHT']) Layer.set_anchor(win, Layer.Edge[e], true);
        Layer.set_exclusive_zone(win, -1);
        Layer.set_keyboard_mode(win, Layer.KeyboardMode.EXCLUSIVE);
        win.connect('close-request', () => { this.quit(); return true; });
        win.connect('realize', () => {
            win.get_surface().connect('layout', (_s, w, h) => GLib.idle_add(GLib.PRIORITY_HIGH, () => {
                this.resize(w, h);
                return GLib.SOURCE_REMOVE;
            }));
        });
        onKey(win, (val) => {
            if (val !== ESC) return false;
            if (this.page?.escape) this.page.escape(); else this.quit();
            return true;
        });
        return win;
    }

    /** The opening's pictures and the closed rooms are large, so give the memory back soon. */
    tidy() {
        GLib.timeout_add(GLib.PRIORITY_LOW, 1500, () => {
            system.gc();
            return GLib.SOURCE_REMOVE;
        });
    }

    dropWindow() {
        const win = this.main;
        this.main = null;
        this.page?.close?.();
        this.page = null;
        win?.destroy();
    }

    /** Show a page: front, plan, keys or deed. */
    go(name, o = {}) {
        const win = this.window();
        const page = { name };
        const old = this.page;
        this.page = page;
        win.set_child(this[name](page, o));
        old?.close?.();
        if (old?.heavy) this.tidy();
        if (!win.get_visible()) win.present();
        page.focus?.grab_focus();
        if (!this.seen) {
            this.seen = true;
            win.add_tick_callback((_w, clock) => {
                clock.connect('after-paint', () => {
                    if (this.painted) return;
                    this.painted = true;
                    stat(`first-picture ${Math.round((GLib.get_monotonic_time() - T0) / 1000)} ms after main.js started`);
                });
                return GLib.SOURCE_REMOVE;
            });
        }
    }

    tools(page) {
        const { u, pal } = this.ui;
        const art = icon(this.state.muted ? 'mute' : 'sound', 'btnInk', pal, 1.3 * u);
        const sound = button(art, 'dark tool', () => this.mute());
        page.sync = () => {
            art.set(glyph(this.state.muted || this.music.broken ? 'mute' : 'sound', 'btnInk'));
            say(sound, this.music.broken ? 'No sound on this computer' : this.state.muted ? 'Turn the music on' : 'Turn the music off');
            sound.sensitive = !this.music.broken;
        };
        page.silent = page.sync;
        page.sync();
        page.leave = button('Leave', 'dark', () => (page.escape && page.busy?.() ? page.escape() : this.quit()));
        return box(false, 0.4 * u, [sound, page.leave]);
    }

    mute() {
        this.save({ muted: !this.state.muted });
        this.music.mute(this.state.muted);
        this.page?.sync?.();
        this.card?.setMuted(this.state.muted);
    }

    // The street: the sign, the door and the bell.
    front(page) {
        const { u, pal } = this.ui;
        const film = page.film = new Film(this.ui);
        page.recolour = () => film.recolour(this.ui.pal);
        page.close = () => film.clear();
        page.heavy = true;
        let playing = false;
        page.busy = () => playing;
        const choice = (head, sub, glyphName, cls, fn) => button(box(false, 0.8 * u, [
            glyphName && box(false, 0, [icon(glyphName, pal.pop, pal, 1.4 * u)], 'bell', { valign: Gtk.Align.CENTER }),
            box(true, 0, [label(head, 'head'), label(sub, 'sub')]),
        ]), `big ${cls}`, fn, { name: `${head}. ${sub}` });
        const bell = choice('Ring the bell', `A ${LENGTH} second tour, with music`, 'bell', 'main', () => ring());
        const keys = choice('Just the keys, please', 'Your shortcuts on one page', null, '', () => { this.click(); this.go('keys'); });
        page.focus = bell;
        // With large text the sign needs the whole height: no legs, less air, and it scrolls if need be.
        const tall = this.ui.height < 41 * u;
        const sign = box(true, 0, [
            label('Open House', 'h1'), label('Today, any time. Dogs welcome.', 'say big', { margin_top: 0.5 * u }),
            label('One desktop. Fifteen rooms, if you count the garden. Your agent is waiting inside.', 'lead', { margin_top: (tall ? 0.2 : 0.5) * u, max_width_chars: tall ? 50 : 44 }),
            box(false, 0.7 * u, [bell, keys], '', { margin_top: (tall ? 0.8 : 1.3) * u }),
            button('Skip the tour, show me the plan', 'link', () => { this.click(); this.go('plan', { build: true }); }, { halign: Gtk.Align.START, margin_top: (tall ? 0.2 : 0.5) * u }),
        ], tall ? 'sign tall' : 'sign');
        const leg = () => box(true, 0, [], 'leg', { margin_start: 4 * u, margin_end: 4 * u });
        const legs = box(false, 0, [leg(), box(false, 0, [], '', { hexpand: true }), leg()], '', { vexpand: true, margin_bottom: 0.06 * this.ui.height });
        const board = tall
            ? new Gtk.ScrolledWindow({ child: box(true, 0, [sign], '', { halign: Gtk.Align.START, valign: Gtk.Align.CENTER, margin_start: 0.06 * this.ui.width, margin_top: 0.8 * u, margin_bottom: 0.8 * u }), hscrollbar_policy: Gtk.PolicyType.NEVER, css_classes: ['board'] })
            : box(true, 0, [box(true, 0, [], '', { vexpand: true }), sign, legs], 'board', { halign: Gtk.Align.START, margin_start: 0.06 * this.ui.width });
        const skip = this.tools(page);
        skip.set({ halign: Gtk.Align.END, valign: Gtk.Align.START, margin_top: u, margin_end: 1.2 * u });
        const over = new Gtk.Overlay({ child: film });
        over.add_overlay(board);
        over.add_overlay(skip);
        say(film, 'A front door with a brass W on it, two plants and a doormat');
        // Draw the film's pictures while the person reads the sign.
        const prepare = () => {
            if (this.page === page && film.prepare()) return GLib.SOURCE_CONTINUE;
            stat(`film-ready ${Math.round((GLib.get_monotonic_time() - T0) / 1000)} ms`);
            page.prepared = true;
            return GLib.SOURCE_REMOVE;
        };
        film.connect('map', () => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 260, () => {
            GLib.idle_add(GLib.PRIORITY_LOW, prepare);
            return GLib.SOURCE_REMOVE;
        }));
        let rolling = false;
        const ring = async () => {
            if (playing) return;
            playing = true;
            this.save({ opened: true });
            await this.music.wake();
            // Left or skipped while the sound was starting.
            if (!playing || this.page !== page || this.leaving) {
                if (!this.leaving) this.music.loop(viewed(this.state).size);
                return;
            }
            rolling = true;
            while (film.prepare());
            board.add_css_class('away');
            board.can_target = false;
            board.sensitive = false;
            page.leave.set_label('Skip');
            page.leave.grab_focus();
            this.music.once('opening', viewed(this.state).size);
            film.play(() => {
                playing = false;
                if (film.gaps?.length) {
                    const g = film.gaps.slice(2).sort((a, b) => a - b);
                    stat(`film ${g.length} frames, median ${g[g.length >> 1]?.toFixed(1)} ms, 99% ${g[Math.floor(g.length * 0.99)]?.toFixed(1)} ms, worst ${g.at(-1)?.toFixed(1)} ms`);
                }
                if (this.page === page) this.go('plan', { build: true });
            });
        };
        const stop = () => {
            if (!playing) return this.quit();
            if (!rolling) {
                playing = false;
                return this.go('plan', { build: true });
            }
            film.stop();
            this.music.loop(viewed(this.state).size);
            return null;
        };
        page.escape = stop;
        return over;
    }

    /** The first click of the visit: from here on there may be sound. */
    click() {
        this.save({ opened: true });
        this.music.wake().then(() => {
            if (this.page || this.card) this.music.loop(viewed(this.state).size);
            this.page?.sync?.();
        });
    }

    // The floor plan.
    plan(page, { build = false, fresh = null, from = null } = {}) {
        const { u, pal, width } = this.ui;
        const seen = viewed(this.state);
        const all = seen.size >= ROOMS.length;
        const before = new Set(seen);
        if (fresh) before.delete(fresh);
        const cfg = readConfig();
        const notes = {};
        for (const id of ROOMS) if (lesson(id, this.env(cfg)).off) notes[id] = 'Switched off';
        const house = new House(this.ui, (id) => { this.click(); this.enter(id); });
        house.update(before, notes, false);
        if (build) house.build();
        if (fresh) {
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, 260, () => {
                if (this.page !== page) return GLib.SOURCE_REMOVE;
                this.music.play('stamp');
                house.update(seen, notes, true);
                return GLib.SOURCE_REMOVE;
            });
        }
        page.close = () => house.clear();
        page.focus = house.rooms[from ?? nextRoom(this.state, null) ?? ROOMS[0]];
        page.recolour = () => { this.redraw(this.main); };
        const teeth = ROOMS.map((_, i) => R(40 + i * 11, 18, 7, 9 + [4, 9, 2, 7, 11][i % 5], 1, i < seen.size ? 'f1' : 'chip', { s: null }));
        const bar = new Art(210, 44, [C(18, 18, 17, 'ink', { s: null }), G(logo('brand', 'paper'), { at: [7, 7], k: 22 / 64 }), R(33, 13, 174, 8, 3, 'ink', { s: null }), ...teeth], pal, { width: 14 * u, height: 2.9 * u });
        const count = label(`${seen.size} of ${ROOMS.length} rooms viewed`, 'small strong', { wrap: false });
        const progress = all
            ? button(box(false, 0.6 * u, [icon('key', 'popInk', pal, 1.4 * u), label(this.state.soldOn ? 'Look at the deed' : 'Get the keys', '')]), 'main', () => this.go('deed'))
            : box(false, 0.7 * u, [bar, count], '', { halign: Gtk.Align.END });
        const agent = box(false, 0.8 * u, [wMark(pal, 2.5 * u), box(true, 0.1 * u, [label('W, your agent', 'small soft strong'),
            label(agentLine(seen.size, ROOMS.length, !!this.state.soldOn), 'say', { max_width_chars: 38 })], '', { valign: Gtk.Align.CENTER })], 'agent', { halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER, hexpand: true });
        const title = box(true, 0.3 * u, [label(this.state.soldOn ? 'Home.' : seen.size ? 'The floor plan' : 'Do come in.', 'h2'),
            label('Any room, any order. Leave when you like, your check marks stay.', 'small strong', { max_width_chars: 46 })], '', { valign: Gtk.Align.CENTER });
        const right = box(true, 0.55 * u, [box(false, 0, [this.tools(page)], '', { halign: Gtk.Align.END }), progress], '', { valign: Gtk.Align.CENTER });
        const narrow = width < 72 * u;
        const head = box(false, 2 * u, [title, narrow ? box(false, 0, [], '', { hexpand: true }) : agent, right]);
        const body = house.compact
            ? new Gtk.ScrolledWindow({ child: house, vexpand: true, hscrollbar_policy: Gtk.PolicyType.NEVER })
            : house;
        const sheet = box(true, u, [head, body], 'page grid', {});
        for (const s of ['start', 'end']) head[`margin_${s}`] = 1.4 * u;
        head.margin_top = 1.1 * u;
        body.set({ margin_start: 1.4 * u, margin_end: 1.4 * u, margin_bottom: 1.4 * u });
        return sheet;
    }

    /** What the lessons need to know about this person's desktop. */
    env(cfg) {
        this.defaults ??= JSON.parse(read(GLib.build_filenamev([ROOT, 'the-settings', 'lib', 'shortcuts.json'])) ?? '[]');
        const rows = bindings(flat(this.defaults), cfg.shortcuts && typeof cfg.shortcuts === 'object' ? cfg.shortcuts : {});
        const items = barItems(cfg);
        return {
            cfg, rows,
            key: (id) => keyLabel(rows.find((r) => r.id === id)?.key),
            corner: overviewCorner(cfg, this.connector),
            hasBar: (uuid) => items.has(uuid),
        };
    }

    // The short way: a board with the person's own shortcuts.
    keys(page) {
        const { u } = this.ui;
        const cfg = readConfig();
        const sheet = this.keyRack(cfg);
        page.escape = () => this.go('plan', { build: true });
        const go = button('Go to my desktop', 'main', () => this.quit());
        page.focus = go;
        const tools = this.tools(page);
        page.leave.visible = false;
        tools.valign = Gtk.Align.START;
        return new Gtk.ScrolledWindow({
            css_classes: ['page', 'grid'], hscrollbar_policy: Gtk.PolicyType.NEVER,
            child: box(true, 1.8 * u, [
                box(false, 2 * u, [box(true, 0.4 * u, [label('Just the keys.', 'h2'), label('These are yours, as they are set right now. Settings changes them, under Keyboard shortcuts.', 'lead')], '', { hexpand: true }), tools]),
                sheet,
                box(false, 0.6 * u, [go, button('Show me around after all', '', () => this.go('plan', { build: true }))], '', { margin_top: 0.4 * u }),
            ], 'sign', { valign: Gtk.Align.CENTER, halign: Gtk.Align.CENTER, margin_top: 2 * u, margin_bottom: 2 * u, margin_start: 2 * u, margin_end: 2 * u }),
        });
    }

    caps(key) {
        const { u } = this.ui;
        const [, how, rest] = /^((?:Double-t|T)ap )?(.*)$/i.exec(key);
        return box(false, 0.35 * u, [how && label(how.trim(), 'small soft'), ...rest.split(' + ').map((k) => label(k, 'cap'))], '', { valign: Gtk.Align.CENTER });
    }

    keyRack(cfg) {
        const columns = 2;
        const { u } = this.ui;
        const env = this.env(cfg);
        const rows = env.rows.filter((r) => typeof r.id === 'string' && !['closeOverview', 'logout', 'agentWatch', 'alwaysFloat', 'switchBack', 'sameAppBack'].includes(r.id) && keyLabel(r.key))
            .filter((r) => r.id !== 'magicCursor' || cfg.agent?.magicCursor?.enabled === true)
            .map((r) => [r.name, keyLabel(r.key)]);
        if (cfg.voice?.enabled === true) rows.push(['Hold to talk', cfg.voice.key ?? 'F8']);
        const grid = new Gtk.Grid({ column_spacing: 1.6 * u, row_spacing: 0.75 * u });
        const tall = Math.ceil(rows.length / columns);
        rows.forEach(([name, key], i) => {
            const c = Math.floor(i / tall) * 2;
            grid.attach(this.caps(key), c, i % tall, 1, 1);
            grid.attach(label(name, '', { hexpand: true, width_chars: 24, max_width_chars: 24 }), c + 1, i % tall, 1, 1);
        });
        return grid;
    }

    // The last page: the deed, the stamp and the last song.
    deed(page) {
        const { ui } = this;
        const { u, pal } = ui;
        const first = !this.state.soldOn;
        const now = GLib.DateTime.new_now_local();
        const on = this.state.soldOn ?? now.format('%-d %B %Y');
        const real = GLib.get_real_name();
        const name = real && real !== 'Unknown' ? real : GLib.get_user_name();
        if (first) this.save({ soldOn: on });
        page.escape = () => this.go('plan');
        const list = new Gtk.Grid({ column_spacing: 1.8 * u, row_spacing: 0.3 * u, column_homogeneous: true, margin_top: 0.6 * u });
        ROOMS.forEach((id, i) => list.attach(box(false, 0.4 * u, [icon('check', pal.tick, pal, u), label(ROOM[id].name, 'small')]), i % 3, Math.floor(i / 3), 1, 1));
        const paper = box(true, 0.7 * u, [
            box(false, 0.8 * u, [wMark(pal, 2.6 * u, '#2a2118'), label('Deed of sale', 'h2')]),
            label(`One desktop with fifteen rooms, garden included, sold to ${name} on ${on}.`, 'lead', { max_width_chars: 52 }),
            list,
            label('Price: nothing. It was always yours. The garden shortcuts are included. The duck is not, it has other viewings.', 'small soft', { max_width_chars: 62, margin_top: 0.5 * u }),
            box(false, 0, [box(true, 0, [label('W', 'say big'), label('Your agent', 'small soft')], '', { hexpand: true }), box(true, 0, [label(name, 'say big'), label('The owner', 'small soft')])], '', { margin_top: 3.2 * u }),
        ], 'paper');
        const red = '#c22a1f';
        const stamp = new Art(230, 110, [R(6, 6, 218, 98, 12, null, { s: red, w: 8 }), R(17, 17, 196, 76, 7, null, { s: red, w: 2.5 }),
            { x: 115, y: 54, text: 'Sold', size: 72, serif: true, weight: 700, f: red }], pal, { width: 15 * u, height: 7.2 * u, halign: Gtk.Align.CENTER, valign: Gtk.Align.END, margin_bottom: 1.5 * u, margin_end: 3 * u });
        stamp.turn = -8;
        // The stamp comes down: big and faint, then in place.
        const slam = (p) => {
            stamp.zoom = 3 - 2 * p * p;
            stamp.opacity = Math.min(1, p * 1.6);
            stamp.queue_draw();
        };
        const over = new Gtk.Overlay({ child: paper });
        over.add_overlay(stamp);
        slam(first ? 0 : 1);
        if (first) {
            this.music.once('sold', ROOMS.length);
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, 900, () => {
                if (this.page !== page) return GLib.SOURCE_REMOVE;
                this.music.play('stamp');
                animate(stamp, 240, ui.reduced, slam);
                announce(this.main, 'Sold.');
                return GLib.SOURCE_REMOVE;
            });
        }
        const film = new Film(ui);
        page.recolour = () => { film.recolour(pal); this.redraw(this.main); };
        page.close = () => film.clear();
        say(film, 'The front door of the house');
        const move = button('Move in', 'main', () => this.quit());
        page.focus = move;
        // The deed hangs in the same street the tour began in.
        const street = new Gtk.Overlay({ child: film });
        street.add_overlay(new Gtk.ScrolledWindow({
            hscrollbar_policy: Gtk.PolicyType.NEVER,
            child: box(true, 1.2 * u, [over, box(false, 0.6 * u, [move, button('Back to the plan', 'dark', () => this.go('plan'))])],
                '', { halign: ui.width < 72 * u ? Gtk.Align.CENTER : Gtk.Align.START, valign: Gtk.Align.CENTER, margin_start: 0.04 * ui.width, margin_end: u, margin_top: 2 * u, margin_bottom: 2 * u }),
        }));
        return street;
    }

    // --- lessons -------------------------------------------------------------------

    async enter(id) {
        if (this.entering) return;
        this.entering = true;
        try {
            const from = this.main?.get_surface() ?? this.card?.win.get_surface();
            this.connector = (from && Gdk.Display.get_default().get_monitor_at_surface(from))?.get_connector() ?? '';
            // Also when the last room is still being cleared: that would close this one's card.
            await this.leaveRoom();
            this.music.play('door');
            this.music.hush(true);
            await this.begin(id);
        } catch (e) {
            logError(e, `tour: room ${id}`);
            await this.leaveRoom();
            this.go('plan');
        } finally {
            this.entering = false;
        }
    }

    async begin(id) {
        const cfg = readConfig();
        const def = lesson(id, this.env(cfg));
        const room = this.room = { id, def, keep: false, opened: [] };
        // F6 goes between the sample windows and the card, unless Voice listens for it.
        this.ui.cardKey = cfg.voice?.enabled === true && cfg.voice.key === 'F6' ? 'F5' : 'F6';
        // First what an earlier tour left, so the lesson starts from the person's own settings.
        await this.restored;
        // What the last room could not put back, for example because the Core was busy.
        if (this.state.place) await this.putLayoutBack().catch((e) => logError(e, 'tour: putting the layout back'));
        const up = this.room === room && await this.world.start();
        // The person can leave while the room is still being made ready.
        if (this.room !== room) return;
        if (!up) def.off ??= 'The desktop does not answer. This room needs the Workspace compositor.';
        const card = this.card = new Card(this.app, this.ui, {
            plan: () => this.toPlan(), next: (r) => this.enter(r), again: (r) => this.enter(r), deed: () => this.toPlan('deed'),
            show: (step) => this.show(step), skip: () => this.runner?.skip(), mute: () => this.mute(), seen: () => this.seenOff(),
            keep: (on) => { if (this.room) this.room.keep = on; }, sample: () => this.world.focus(this.world.state.lastSample ?? def.samples[0]), open: (page) => this.settings(page),
        });
        const faded = this.main;
        card.open(id, def, viewed(this.state), this.state.muted || this.music.broken);
        if (faded) animate(faded.get_child(), 200, this.ui.reduced, (p) => { if (this.main === faded) faded.get_child().set_opacity(1 - p); }, () => this.main === faded && this.dropWindow());
        if (def.off) return;
        if (def.changes.length) {
            this.remember(def.changes);
            room.noted = true;
        }
        if (def.controls === 'look') {
            this.look = lookControls(this.ui, (k, v) => this.change(k, v), this.world.state.theme);
            this.look.sync(this.world.state);
            card.extra.prepend(this.look.widget);
        }
        if (def.more) card.extra.append(button(def.more[1], 'link', () => this.toPlan(def.more[0]), { halign: Gtk.Align.START }));
        if (def.samples.length && !await this.furnish()) return;
        this.teach();
    }

    /** Find an empty workspace and open the sample windows there. */
    async furnish() {
        const { world, room } = this;
        const s = world.state;
        const free = world.emptyWorkspace();
        if (free === null) {
            this.card.note('This room needs one empty workspace, and all of yours are in use. Close or move a window, then try again.',
                ['Try again', async () => {
                    this.card.note(null);
                    if (await this.furnish()) this.teach();
                }]);
            return false;
        }
        room.home ??= { active: s.active, ids: s.windows.filter((w) => w.workspace === s.active).map((w) => w.id) };
        if (free !== s.active) await world.activate(free);
        if (this.room !== room) return false;
        const mode = s.layouts[free];
        const other = room.def.layout && !room.def.layout(mode);
        // An older note that is still open stays, and then this lesson changes no layout.
        const open = this.state.place;
        room.placed = typeof mode === 'string' && (!open || open.ws === free);
        const was = open && owed(open, mode, false) ? open.was : mode;
        const kept = room.placed && this.save({ place: { ws: free, was, now: mode, ...(other ? { next: 'floating' } : {}) } });
        // As with the settings: no note, no change.
        if (other && kept) await world.setLayout(free, 'floating');
        await world.noteLaunch(this.connector);
        if (this.room !== room) return false;
        this.samples.show(room.def.samples);
        const want = room.def.samples.length;
        await this.until((st) => st.windows.filter((w) => w.sample && w.geometry.width > 0).length >= want, 4000);
        if (this.room !== room) return false;
        this.makeRoom();
        return true;
    }

    /** The card moves to the side where it hides less of the windows the lesson is about. */
    makeRoom() {
        const { card, ui } = this;
        if (card.moved || !card.win) return;
        const at = Gdk.Display.get_default().get_monitor_at_surface(card.win.get_surface())?.get_geometry();
        if (!at) return;
        const w = card.win.get_width() + 2 * ui.u;
        // A snapped window has done its part, so the one that is still to move counts first.
        const all = this.world.state.windows.filter((s) => s.sample || s.app_id === SETTINGS);
        const loose = all.filter((s) => !s.states.includes('snapped'));
        const hidden = (x) => (loose.length ? loose : all).reduce((sum, { geometry: g }) =>
            sum + Math.max(0, Math.min(g.x + g.width, x + w) - Math.max(g.x, x)) * g.height, 0);
        const [left, right] = [hidden(at.x), hidden(at.x + at.width - w)];
        // Moving for a small gain would only be in the way.
        if (Math.abs(left - right) > 0.2 * Math.max(left, right)) card.side(right < left);
    }

    until(check, ms) {
        return new Promise((resolve) => {
            if (check(this.world.state)) {
                resolve(true);
                return;
            }
            const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
                this.waiter = null;
                resolve(false);
                return GLib.SOURCE_REMOVE;
            });
            this.waiter = (s) => {
                if (!check(s)) return;
                this.waiter = null;
                GLib.source_remove(id);
                resolve(true);
            };
        });
    }

    teach() {
        const { room, world, card } = this;
        if (!room || !card?.win) return;
        this.runner = new Runner(room.def.steps, this.desk(), (i, how) => {
            this.music.play(how === 'done' ? 'step' : 'keys');
            card.done(i, how);
            this.settle();
            // A window may have moved under the card. Look once it stands still.
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, 600, () => {
                if (this.card === card && how === 'done') this.makeRoom();
                return GLib.SOURCE_REMOVE;
            });
        }, () => this.finish());
        if (room.def.letter) this.post();
        if (room.id === 'capture') world.watchShots().catch((e) => logError(e, 'tour: screenshots folder'));
        this.settle();
    }

    /** What a lesson looks at: the desktop, and which workspace is for practice. */
    desk(s = this.world.state) { return { ...s, practice: this.state.place?.ws }; }

    // Wait until windows that are still moving stand still.
    settle() {
        const step = this.runner?.step;
        if (!step?.settle) return;
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 900, () => {
            if (this.runner?.step === step) this.runner.arm(this.desk());
            return GLib.SOURCE_REMOVE;
        });
    }

    post() {
        this.world.sendLetter('A letter from the neighbours', 'Welcome to the street. We are the quiet ones. Mostly.', 'Open it');
    }

    changed(s) {
        this.waiter?.(s);
        this.card?.release(s.overview > 0 || s.panels.length > 0);
        this.look?.sync(s);
        const undo = this.state.undo;
        if (undo && this.room?.def.changes.length) {
            // Note what the lesson left behind, so a crash can be undone without
            // undoing a choice the person made later.
            let moved = false;
            for (const k of this.room.def.changes) {
                const now = this.world.value(k);
                if (undo[k] && undo[k].now !== now) {
                    undo[k].now = now;
                    delete undo[k].left;
                    if (undo[k].next === now) delete undo[k].next;
                    moved = true;
                }
            }
            if (moved) {
                this.save({ undo });
                this.card.keepSwitch(this.room.keep);
            }
        }
        const { place } = this.state;
        const layout = place && this.room?.placed ? s.layouts[place.ws] : undefined;
        if (layout !== undefined && layout !== place.now && s.windows.some((w) => w.sample && w.workspace === place.ws))
            this.save({ place: { ws: place.ws, was: place.was, now: layout } });
        this.runner?.update(this.desk(s));
        const open = s.windows.some((w) => w.app_id === SETTINGS && w.geometry.width > 0);
        if (open !== this.settingsOpen && this.room?.opened.length) {
            if (open) this.makeRoom();
            // Without sample windows no key leads from another window to the card.
            else if (!this.room.def.samples.length) this.card.grab();
        }
        this.settingsOpen = open;
    }

    flag(name) {
        if (name === 'letter-lost') {
            if (this.runner?.step && !this.runner.flags.has('letter-opened'))
                this.card.note('The letter went back to the post office.', ['Send it again', () => { this.card.note(null); this.post(); }]);
            return;
        }
        // The step first: the end of the lesson writes its own line on the card.
        this.runner?.flag(name);
        if (name === 'shot-saved') {
            const f = this.world.shot;
            this.card?.note(`It is in the folder ${f.get_parent().get_basename()}. The same tool records video.`, ['Throw it away', () => {
                try {
                    f.trash(null);
                    this.card?.note('Gone. It is in the trash, if you miss it.');
                } catch (e) {
                    this.card?.note('It would not go. You can delete it in Files.');
                }
            }]);
        }
    }

    async show(step) {
        const [what, arg] = step.show;
        try {
            if (['accent', 'scheme', 'theme'].includes(what)) await this.change(what, this.look.other(this.world.state, what));
            else if (what === 'settings') {
                if (this.world.state.overview) await this.world.overview(0);
                if (this.settings(arg)) this.runner?.flag('settings');
            } else await this.world.show(step.show);
            if (step.demo && what === 'state') this.card.showDemo(step.demo);
        } catch (e) {
            logError(e, 'tour: show me');
            this.card?.note('That did not work. Try it by hand, or skip this step.');
        }
    }

    reopen(name) {
        const { room } = this;
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 700, () => {
            if (this.room === room && this.runner?.step && this.samples.keep) {
                this.samples.one(name);
                this.card?.note(`${name} came back. Show windows do that.`);
            }
            return GLib.SOURCE_REMOVE;
        });
    }

    settings(page) {
        const was = this.world.state.windows.some((w) => w.app_id === SETTINGS);
        const p = this.launch([GLib.build_filenamev([ROOT, 'the-settings', 'run-settings.sh']), page]);
        // The tour closes the window it opened, and leaves one that was there.
        if (p && !was) this.room?.opened.push(p);
        return p !== null;
    }

    launch(argv) {
        try {
            const l = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.NONE });
            for (const name of ['LD_PRELOAD', 'GSK_RENDERER', 'GDK_DISABLE', 'GLIBC_TUNABLES', 'THESHELL_DEFAULT_GLIBC_TUNABLES',
                ...(this.music.own ? GST_OWN : [])]) l.unsetenv(name);
            l.setenv('CORE_WAYLAND_DISPLAY', GLib.getenv('WAYLAND_DISPLAY') ?? '', true);
            return l.spawnv(argv);
        } catch (e) {
            logError(e, `tour: ${argv[0]}`);
            return null;
        }
    }

    view(id) {
        const next = markViewed(this.state, id);
        const fresh = next !== this.state;
        if (fresh) this.save({ done: next.done });
        return fresh;
    }

    finish() {
        const { room, card } = this;
        room.fresh = this.view(room.id);
        const n = viewed(this.state).size;
        this.music.play('done');
        this.music.loop(n);
        card.finish(room.id, n, ROOMS.length, nextRoom(this.state, room.id));
    }

    seenOff() {
        this.room.fresh = this.view(this.room.id);
        this.toPlan();
    }

    async toPlan(page = 'plan') {
        // A second click or Escape while the windows are still closing.
        if (this.clearing) return;
        const from = this.room?.id ?? null;
        const fresh = this.room?.fresh ? from : null;
        await this.leaveRoom();
        if (this.leaving) return;
        this.music.hush(false);
        this.music.loop(viewed(this.state).size);
        this.go(page, { fresh, from });
    }

    /** Put the furniture back: windows, layout, overview, settings, workspace. */
    leaveRoom() {
        this.clearing ??= this.clearRoom().finally(() => { this.clearing = null; });
        return this.clearing;
    }

    async clearRoom() {
        const { room, world } = this;
        this.runner = null;
        this.waiter = null;
        this.look = null;
        if (!room) return;
        this.room = null;
        const s = world.state;
        // Each on its own: when the Core does not answer one, the others still happen.
        const steps = [
            () => room.opened.forEach((p) => p.send_signal(15)),
            () => s.overview && world.overview(0),
            () => room.placed && this.putLayoutBack(world.state),
            () => this.samples.close(),
            async () => {
                if (!room.home) return;
                await this.until((st) => !st.windows.some((w) => w.sample), 1500);
                // Workspaces can move up when an empty one goes, so follow a window.
                const w = world.state.windows.find((x) => room.home.ids.includes(x.id));
                await world.activate(w ? w.workspace : Math.min(room.home.active, world.state.count - 1));
            },
            async () => {
                // Without its own note this lesson changed nothing, and what is open is from an earlier one.
                if (!room.keep || !room.noted) return room.def.changes.length && this.putBack(room.noted ? room.def.changes : []);
                await this.changing?.catch(() => null);
                return this.save({ undo: unnoted(this.state.undo, room.def.changes) });
            },
        ];
        for (const step of steps) {
            try {
                await step();
            } catch (e) {
                logError(e, 'tour: leaving a room');
            }
        }
        world.stop();
        this.card?.close();
        this.card = null;
        this.tidy();
    }

    /** Change a setting for the person. */
    change(key, value) {
        // One after the other, so putBack() waits for all of them.
        const before = this.changing?.catch(() => null);
        const change = async () => {
            await before;
            const done = await this.world.change(key, value);
            const { undo } = this.state;
            // From here on it is this lesson's change, and no longer what an earlier one left.
            if (done !== false && undo?.[key]?.left) {
                delete undo[key].left;
                this.save({ undo });
            }
            return done;
        };
        this.changing = change();
        return this.changing;
    }

    remember(keys) {
        this.save({ undo: noted(this.state.undo, keys, (k) => this.world.value(k)) });
    }

    /**
     * Note what a lesson is about to change, before it does. A crash right after the
     * change finds it. No note, no change.
     */
    intend(key, value) {
        const { undo } = this.state;
        if (!undo?.[key] || this.undoing) return true;
        // Another choice can be on its way since the last note.
        undo[key].now = this.world.value(key);
        undo[key].next = value;
        return this.save({ undo });
    }

    /** What a tour that died in a lesson left behind. */
    async putAllBack() {
        await this.putLayoutBack().catch((e) => logError(e, 'tour: putting the layout back'));
        if (this.state.undo) await this.putBack();
    }

    /** `desk` is the desktop while a lesson runs. Without it, a layout that changed since is somebody's choice. */
    async putLayoutBack(desk = null) {
        const { place } = this.state;
        const now = place && (desk ?? await this.world.workspaces());
        // The note stays when the Core does not answer.
        if (!now) return;
        if (layoutOwed(place, now.layouts, now.windows, desk !== null)) {
            await this.world.setLayout(place.ws, place.was);
            // The Core answers before it has done it, and a lesson that starts now reads the layout.
            for (let i = 0; ; i++) {
                const then = await this.world.workspaces();
                if (then?.layouts[place.ws] === place.was) break;
                // The note stays until the layout is back, and the next lesson or the next start tries again.
                if (!then || i === 20) return;
                await new Promise((done) => { GLib.timeout_add(GLib.PRIORITY_DEFAULT, 50, () => { done(); return GLib.SOURCE_REMOVE; }); });
            }
        }
        this.save({ place: null });
    }

    /**
     * Undo what lessons changed. `live` are the settings of the lesson that ends now.
     * The others are from an earlier one, so a value may be somebody's newer choice.
     */
    async putBack(live = []) {
        // A change that is still on its way would win from the old value.
        await this.changing?.catch(() => null);
        const left = {};
        const back = (k, was) => this.world.change(k, was).catch((e) => { logError(e, `tour: putting ${k} back`); return false; });
        this.undoing = true;
        for (const [k, v] of Object.entries(this.state.undo ?? {})) {
            if (!['accent', 'scheme', 'theme', 'nightLight'].includes(k)) continue;
            const now = this.world.value(k);
            if (!owed(v, now, live.includes(k))) continue;
            // Another program can be writing the config at this moment.
            if (await back(k, v.was) === false && await back(k, v.was) === false) left[k] = { was: v.was, now };
        }
        this.undoing = false;
        this.save({ undo: Object.keys(left).length ? left : null });
    }

    async quit() {
        if (this.leaving) return;
        this.leaving = true;
        this.music.close();
        await this.leaveRoom();
        this.dropWindow();
        this.app.quit();
    }

    /** Opened a second time. */
    again() {
        if (this.room) {
            this.toPlan();
        } else if (this.main) {
            this.main.present();
        }
    }
}

/** The shortcut rows out of shortcuts.json, whatever groups they sit in. */
function flat(v) {
    if (Array.isArray(v)) return v.length && typeof v[0] === 'string' ? [v] : v.flatMap(flat);
    return v && typeof v === 'object' ? Object.values(v).flatMap(flat) : [];
}

const app = new Gtk.Application({ application_id: 'org.theshell.Tour', flags: Gio.ApplicationFlags.HANDLES_COMMAND_LINE });
let tour = null;
app.connect('command-line', (_app, line) => {
    const args = line.get_arguments();
    if (tour) {
        tour.again();
        return 0;
    }
    app.hold();
    tour = new Tour(app);
    const room = option(args, '--room');
    const page = option(args, '--page') ?? (tour.state.opened ? 'plan' : 'front');
    if (ROOMS.includes(room)) tour.enter(room);
    else tour.go(['front', 'plan', 'keys', 'deed'].includes(page) ? page : 'plan', { build: true });
    return 0;
});
await app.runAsync([system.programInvocationName, ...ARGV]);
