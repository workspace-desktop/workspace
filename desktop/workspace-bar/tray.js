// The tray of parts in the bar's edit mode: a sheet next to the bar with one
// tile per part. A click on a tile sends its picture flying to the gap that is
// in use, over the edge between the two windows.
//
// The window is as long as the screen and reaches from the screen's edge over
// the bar to the end of the sheet, so a picture can fly from one to the other.
// Only the sheet takes clicks, everything else goes through to the bar.
//
// Wayland tells a window nothing about its place, so the caller says where the
// bar is (the Core's Outputs1.BarPlaces). All places here are in pixels of the
// screen, and #here() turns them into the window's.

import Cairo from 'cairo';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import Graphene from 'gi://Graphene';

import { onAccentChange } from '../workspace-theme/accent-icons.js';
import { FLY, FLY_APART, Spring, easeOut, flight } from './motion.js';
import { SPACER, partPicture } from './parts.js';
import { acrossBar, positionAway } from './popover.js';
import { Motion, ScrollFade, Stage, TrayCard, TrayStage } from './stage.js';

const COLUMNS = 4;
const TILE = [112, 92];
const TILE_GAP = 10;
const PAD = 16;
const HEAD = 62; // from the sheet's top to the first row
const ROWS = 3; // that show as a whole
const PEEK = 50; // of the next one, which fades out
const AWAY = 16; // between the bar and the sheet
const SHADOW = 40;
const SPARE = 160; // the window's room for a bar that gets thicker
const WIDTH = 2 * PAD + COLUMNS * TILE[0] + (COLUMNS - 1) * TILE_GAP;
const LARGEST = 1.5; // how far the sheet grows with the text size
const SMALLEST = 0.5; // next to a free bar in the middle of a narrow screen
const LOAD_LIMIT = 4; // seconds a picture waits on the bar for its part

export const TRAY_CSS =
    '.bar-tray-window { background: none; }'
    + 'popover.bar-tray, popover.bar-tray:backdrop { background: none; border: none; box-shadow: none; padding: 0; margin: 0; }'
    + 'popover.bar-tray > contents { padding: 0; margin: 0; min-width: 0; min-height: 0; }'
    + '.bar-tray .tray-title { font-weight: 700; font-size: 15px; }'
    + '.bar-tray button.tray-done { padding: 0 14px; min-height: 32px; font-size: 14.5px; font-weight: 700; border-radius: 10px; }'
    + '.bar-tray button.part-tile { padding: 0; margin: 0; min-width: 0; min-height: 0; border-radius: 13px; background: alpha(currentColor, 0.055); transition: background-color 120ms; }'
    + '.bar-tray button.part-tile:hover { background: alpha(currentColor, 0.12); }'
    + '.bar-tray button.part-tile:active { background: alpha(currentColor, 0.18); }'
    + '.bar-tray button.part-tile.used { background: alpha(currentColor, 0.055); }'
    + '.bar-tray button.part-tile:focus-visible { outline: 2px solid alpha(@workspace_accent, 0.8); outline-offset: -2px; }'
    + '.bar-tray .part-name { font-size: 13px; font-weight: 400; }'
    + '.part-check { min-width: 19px; min-height: 19px; border-radius: 99px; background: @workspace_accent; color: @workspace_accent_fg; }'
    + '.part-dash { min-width: 24px; min-height: 9px; border-radius: 9px; background: @workspace_accent; }'
    + '.part-dot { min-width: 9px; min-height: 9px; border-radius: 9px; background: alpha(currentColor, 0.5); }'
    + '.part-level { border-radius: 2px; background: @workspace_accent; }'
    + '.part-clock { font-size: 25px; font-weight: 500; font-feature-settings: "tnum"; }'
    + '.part-title { font-size: 19px; font-weight: 700; }'
    + '.part-cover { min-width: 46px; min-height: 46px; border-radius: 10px; color: #ffffff; background: linear-gradient(135deg, @workspace_accent, mix(@workspace_accent, #1b1030, 0.55)); }'
    + '.part-chip { border-radius: 22px; background: @workspace_panel_tint; box-shadow: 0 5px 14px rgba(0,0,0,0.14); }'
    + '.part-fly { color: @workspace_panel_fg; }';

const middle = (widget, on) => {
    const [ok, p] = widget.compute_point(on, new Graphene.Point({ x: widget.get_width() / 2, y: widget.get_height() / 2 }));
    return ok ? { x: p.x, y: p.y } : null;
};

export class Tray {
    #o;
    #win;
    #stage;
    #card;
    #grid;
    #scroll;
    #tiles = new Map();
    #flights = new Set();
    #size; // of the window
    #large; // the text size, 1 is normal
    #high; // the sheet's height at that size
    #sheet; // [width, height] on the screen
    #from; // the window's top left on the screen
    #x = new Spring(0, { hz: 3.6, damping: 0.85 });
    #far = new Spring(0, { hz: 4, damping: 0.85 }); // from the screen's edge over the bar
    #pop = new Spring(0, { hz: 3.8, damping: 0.8 });
    #shown = 0;
    #closing = false;
    #gone = false;
    #stopAccent = null;
    #menu = null; // of the bar, open in front of the sheet

    /**
     * `edge`: of the screen, behind the bar; `screen`: { width, height, monitor }; `bar()`: { x, y,
     * width, height } on it; `at`: where along the bar the sheet opens;
     * `onPick(id)`, `onDone()`, `onEscape()`.
     */
    constructor(options) {
        this.#o = options;
        const { LayerShell, edge, screen, at, still } = options;
        this.#far.jump(this.#reach());
        // The sheet has fixed sizes and grows as a whole for larger text, as far
        // as the screen is wide. In quarters, because GTK cuts off the tops of
        // letters at sizes in between.
        const wide = screen.width - 8 - (this.horizontal ? 8 : this.#far.value + AWAY);
        const text = (Gtk.Settings.get_default()?.gtk_xft_dpi ?? 0) / 1024 / 96;
        this.#large = Math.max(SMALLEST, Math.min(LARGEST, Math.floor(wide / WIDTH * 4) / 4, Math.max(1, Math.round(text * 4) / 4)));
        this.#high = this.#fit(screen.height - (this.horizontal ? this.#far.value + AWAY : 8) - 8);
        this.#sheet = [WIDTH * this.#large, this.#high * this.#large];
        const across = this.#sheet[this.horizontal ? 1 : 0];
        const depth = this.#far.value + SPARE + AWAY + across + SHADOW;
        this.#size = this.horizontal ? [screen.width, Math.min(screen.height, depth)]
            : [Math.min(screen.width, depth), screen.height];
        this.#from = { x: edge === 'right' ? screen.width - this.#size[0] : 0,
            y: edge === 'bottom' ? screen.height - this.#size[1] : 0 };

        this.#stage = new TrayStage(...this.#size);
        this.#stage.add_css_class('workspace-menu');
        this.#stage.add_css_class('bar-tray');
        this.motion = new Motion(this.#stage, still);

        const win = this.#win = new Gtk.Window({ application: options.app, decorated: false, resizable: false, child: this.#stage });
        win.add_css_class('bar-tray-window');
        LayerShell.init_for_window(win);
        LayerShell.set_namespace(win, 'workspace-bar-tray');
        LayerShell.set_layer(win, LayerShell.Layer.OVERLAY);
        if (screen.monitor) LayerShell.set_monitor(win, screen.monitor);
        for (const side of ['top', 'bottom', 'left', 'right'])
            if (side === edge || (side === 'top' || side === 'bottom') !== this.horizontal)
                LayerShell.set_anchor(win, LayerShell.Edge[side.toUpperCase()], true);
        LayerShell.set_exclusive_zone(win, -1); // from the screen's edge, over the bar
        LayerShell.set_keyboard_mode(win, LayerShell.KeyboardMode.ON_DEMAND);
        win.connect('realize', () => win.get_surface().connect('layout', () => this.#clicks()));
        const keys = new Gtk.EventControllerKey();
        keys.connect('key-pressed', (_c, key) => {
            if (key !== Gdk.KEY_Escape) return false;
            options.onEscape();
            return true;
        });
        win.add_controller(keys);

        this.#build();
        this.#x.jump(this.#along(at));
        this.#pop.jump(0).go(1);
        this.#place();
        win.present();
        this.motion.spring(this.#pop, () => this.#place());
        this.motion.timed(0.07, (t) => {
            this.#shown = t / 0.07;
            this.#place();
        });
        this.#rise();
    }

    get horizontal() {
        return this.#o.edge === 'top' || this.#o.edge === 'bottom';
    }

    get closing() {
        return this.#closing;
    }

    // --- the sheet ------------------------------------------------------------

    /**
     * The height for whole rows, and a bit of the next one if there are more.
     * Where the "Edit layout" panel is at the other end of the screen, a sheet
     * with fewer rows, but at least two, keeps clear of it.
     */
    #fit(room) {
        const all = Math.ceil(this.#o.parts.length / COLUMNS);
        const line = TILE[1] + TILE_GAP;
        const rows = (space) => Math.floor((space / this.#large - HEAD - PEEK) / line);
        const free = this.horizontal ? Math.max(2, rows(room - 96 - 125 * this.#large)) : ROWS;
        const n = Math.max(1, Math.min(ROWS, free, rows(room)));
        return n < all ? HEAD + n * line + PEEK : HEAD + all * line - TILE_GAP + PAD;
    }

    #build() {
        const card = this.#card = new TrayCard({ orientation: Gtk.Orientation.VERTICAL, overflow: Gtk.Overflow.HIDDEN });
        card.set_size_request(WIDTH, this.#high);
        const title = new Gtk.Label({ label: 'Add to bar', xalign: 0, hexpand: true });
        title.add_css_class('tray-title');
        const done = new Gtk.Button({ label: 'Done', valign: Gtk.Align.CENTER });
        done.add_css_class('suggested-action');
        done.add_css_class('tray-done');
        done.connect('clicked', () => this.#o.onDone());
        const head = new Gtk.Box({ margin_start: PAD + 4, margin_end: PAD, height_request: HEAD });
        head.append(title);
        head.append(done);
        card.append(head);

        const rows = Math.ceil(this.#o.parts.length / COLUMNS);
        this.#grid = new Stage(WIDTH, rows * (TILE[1] + TILE_GAP) - TILE_GAP + PAD);
        const scroll = new Gtk.ScrolledWindow({ hscrollbar_policy: Gtk.PolicyType.NEVER, child: this.#grid });
        this.#scroll = new ScrollFade(scroll);
        card.append(this.#scroll);
        this.#o.parts.forEach((part, i) => this.#addTile(part, i));
        this.#stage.put(card, { x: 0, y: 0, width: WIDTH, height: this.#high });
        this.#stopAccent = onAccentChange(() => {
            if (this.#gone) return;
            for (const tile of this.#tiles.values()) tile.picture.refreshAccent?.();
        });
    }

    #addTile(part, i) {
        const [column, line] = [i % COLUMNS, Math.floor(i / COLUMNS)];
        const picture = partPicture(part.id);
        // Made now, because a paintable is empty until its widget was drawn once.
        const images = picture.pieces.map((widget) => new Gtk.WidgetPaintable({ widget }));
        const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        picture.widget.vexpand = true;
        box.append(picture.widget);
        const name = new Gtk.Label({ label: part.label, margin_bottom: 9, ellipsize: 3, max_width_chars: 14 });
        name.add_css_class('part-name');
        box.append(name);
        const button = new Gtk.Button({ child: box });
        button.add_css_class('part-tile');
        button.set_size_request(...TILE);
        button.connect('clicked', () => {
            const t = this.#tiles.get(part.id);
            if (!t.used && !t.away) this.#o.onPick(part.id);
        });
        const check = new Gtk.CenterBox({ center_widget: new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 11 }), can_target: false });
        check.add_css_class('part-check');
        const x = PAD + column * (TILE[0] + TILE_GAP) + TILE[0] / 2;
        const y = line * (TILE[1] + TILE_GAP) + TILE[1] / 2;
        this.#grid.put(button, { x, y });
        this.#grid.put(check, { x: x + TILE[0] / 2 - 15, y: y - TILE[1] / 2 + 15, scale: 0 });
        const tile = { ...part, picture, images, button, check, name, x, y, column, line, away: false,
            tick: new Spring(part.used ? 1 : 0, { hz: 4, damping: 0.65 }) };
        this.#tiles.set(part.id, tile);
        this.#look(tile);
        this.#grid.put(check, { scale: part.used ? 1 : 0 });
        check.set_visible(part.used);
        button.set_opacity(0);
        check.set_opacity(0);
    }

    // The tiles come up from the middle outwards.
    #rise() {
        for (const t of this.#tiles.values()) {
            const wait = 0.012 * (Math.abs(t.column - 1.5) + Math.min(3, t.line));
            const pop = new Spring(0, { hz: 4, damping: 0.75 }).go(1, wait);
            this.motion.spring(pop, (v) => {
                this.#grid.put(t.button, { scale: 0.7 + 0.3 * v });
                const seen = Math.min(1, v * 1.6);
                t.button.set_opacity(seen);
                t.check.set_opacity(seen);
            });
        }
    }

    #look(t) {
        const here = t.used ? 0.3 : 1;
        for (const p of t.picture.pieces) p.set_opacity(t.away ? 0 : here);
        t.name.set_opacity(t.used && !t.away ? 0.55 : 1);
        if (t.used) t.button.add_css_class('used');
        else t.button.remove_css_class('used');
        t.button.set_tooltip_text(t.held && !t.used ? 'Turned off after it failed several times. Adding it starts it again.' : null);
    }

    /** The parts again, after something changed on the bar. */
    refresh(parts) {
        for (const part of parts) {
            const t = this.#tiles.get(part.id);
            if (!t || t.away || t.used === part.used) continue;
            t.used = part.used;
            this.#tick(t);
        }
    }

    #tick(t) {
        this.#look(t);
        t.check.set_visible(true);
        this.motion.spring(t.tick.go(t.used ? 1 : 0), (v) => {
            this.#grid.put(t.check, { scale: Math.max(0, v) });
            if (!t.used && v <= 0) t.check.set_visible(false);
        });
    }

    // --- its place ------------------------------------------------------------

    /** The sheet's middle along the bar, kept on the screen. */
    #along(at) {
        const { screen } = this.#o;
        const [length, half] = this.horizontal ? [screen.width, this.#sheet[0] / 2] : [screen.height, this.#sheet[1] / 2];
        return Math.min(length - half - 8, Math.max(half + 8, at));
    }

    /** Moves the sheet next to another plus sign, if that is not next to it already. */
    aim(at) {
        const half = this.#sheet[this.horizontal ? 0 : 1] / 2;
        if (Math.abs(at - this.#x.to) < half - 30) return;
        this.motion.spring(this.#x.go(this.#along(at)), () => this.#place());
    }

    #reach() {
        const { edge, screen } = this.#o;
        const bar = this.#o.bar();
        return { top: bar.y + bar.height, bottom: screen.height - bar.y,
            left: bar.x + bar.width, right: screen.width - bar.x }[edge];
    }

    /** Moves off the bar after that got thicker. */
    keepAway() {
        const far = Math.min(this.#far.value + SPARE, this.#reach());
        if (far !== this.#far.to) this.motion.spring(this.#far.go(far), () => this.#place());
    }

    #rest() {
        const { edge, screen } = this.#o;
        const along = this.#x.value;
        const out = this.#far.value + AWAY + this.#sheet[this.horizontal ? 1 : 0] / 2;
        return {
            top: { x: along, y: out },
            bottom: { x: along, y: screen.height - out },
            left: { x: out, y: along },
            right: { x: screen.width - out, y: along },
        }[edge];
    }

    #here(p) {
        return { x: p.x - this.#from.x, y: p.y - this.#from.y };
    }

    #place() {
        if (this.#gone) return;
        const p = this.#here(this.#rest());
        const s = 0.62 + 0.38 * this.#pop.value;
        // It grows out of its edge next to the bar.
        const [w, h] = this.#sheet.map((v) => v * (1 - s) / 2);
        const { edge } = this.#o;
        if (edge === 'top') p.y -= h;
        else if (edge === 'bottom') p.y += h;
        else if (edge === 'left') p.x -= w;
        else p.x += w;
        this.#stage.put(this.#card, { ...p, scale: s * this.#large });
        this.#card.set_opacity(this.#shown);
        this.#clicks();
    }

    #clicks() {
        const region = new Cairo.Region();
        if (!this.#closing) {
            const p = this.#here(this.#rest());
            const [width, height] = this.#sheet.map(Math.round);
            region.unionRectangle({ x: Math.round(p.x - width / 2), y: Math.round(p.y - height / 2), width, height });
        }
        this.#win.get_surface()?.set_input_region(region);
    }

    // --- the bar's menus ------------------------------------------------------

    /**
     * Opens `pop` for the point `at` of the bar, which is on the screen. This
     * window lies over the bar, so a menu that belonged to the bar would open
     * behind the sheet.
     */
    openMenu(pop, at) {
        const bar = this.#o.bar();
        const rect = acrossBar({ ...bar, ...this.#here(bar) }, this.#here(at), this.horizontal);
        this.#menu?.popdown();
        this.#menu = pop;
        pop.set_parent(this.#stage);
        pop.set_position(positionAway(Gtk, this.#o.edge));
        pop.set_pointing_to(new Gdk.Rectangle(rect));
        pop.connect('closed', () => {
            if (this.#menu === pop) this.#menu = null;
        });
    }

    // --- flying ---------------------------------------------------------------

    /**
     * Sends the picture of part `id` to the bar. `target()` gives the middle of
     * its room on the screen, in every frame, because the bar still moves.
     * `size` is the bar's thickness. `landed()` runs when it is there, and the
     * picture stays until `ready()` says that the part itself shows.
     */
    fly(id, { target, size, landed, ready }) {
        const t = this.#tiles.get(id);
        if (!t) return landed();
        const pieces = t.picture.pieces.map((piece, i) => {
            const from = middle(piece, this.#stage);
            const image = t.images[i].get_current_image();
            return from && { from, image, w: piece.get_width() * this.#large, h: piece.get_height() * this.#large };
        }).filter(Boolean);
        if (!pieces.length || this.motion.still) {
            landed();
            return;
        }
        const several = pieces.length > 1;
        // Dark parts go up on a chip that melts into the bar.
        const chip = several || id === 'media@workspace' ? null : new Gtk.Box({ can_target: false });
        if (chip) {
            chip.add_css_class('part-chip');
            this.#stage.put(chip, { ...pieces[0].from, width: pieces[0].w + 24, height: Math.max(pieces[0].h + 12, 40) });
        }
        const most = Math.max(...pieces.map((p) => (this.horizontal ? p.h : p.w)));
        const fits = Math.min(1.15, (size - 8) / most);
        for (const p of pieces) {
            p.picture = new Gtk.Picture({ paintable: p.image, can_shrink: true, content_fit: Gtk.ContentFit.FILL, can_target: false });
            p.picture.add_css_class('part-fly');
            this.#stage.put(p.picture, { ...p.from, width: p.w, height: p.h });
        }
        t.away = id !== SPACER;
        this.#look(t);

        const length = FLY + (pieces.length - 1) * FLY_APART;
        let time = 0;
        let arrived = false;
        let fade = 0;
        const all = [chip, ...pieces.map((p) => p.picture)].filter(Boolean);
        const arrive = () => {
            if (arrived) return;
            arrived = true;
            landed();
            if (t.away) {
                t.away = false;
                t.used = true;
                this.#tick(t);
            }
        };
        const end = () => {
            arrive(); // also when the tray goes before the picture is there
            all.forEach((w) => this.#stage.take(w));
            this.#flights.delete(end);
        };
        this.#flights.add(end);
        this.motion.run((dt) => {
            if (!this.#flights.has(end)) return false;
            time += dt;
            const to = target();
            if (to) {
                const goal = this.#here(to);
                pieces.forEach((p, i) => {
                    const f = flight(time - i * FLY_APART);
                    const off = (i - (pieces.length - 1) / 2) * size * 0.8;
                    const x = this.horizontal ? f.along : f.across;
                    const y = this.horizontal ? f.across : f.along;
                    const place = {
                        x: p.from.x + (goal.x + (this.horizontal ? off : 0) - p.from.x) * x,
                        y: p.from.y + (goal.y + (this.horizontal ? 0 : off) - p.from.y) * y,
                        scale: (1 + (fits - 1) * f.along) * f.grow,
                    };
                    this.#stage.put(p.picture, place);
                    if (chip) {
                        const v = Math.min(1, time / FLY);
                        this.#stage.put(chip, place);
                        chip.set_opacity(Math.min(1, v * 9) * (1 - Math.min(1, Math.max(0, v * 5 - 4))));
                    }
                });
            }
            if (time < length) return true;
            arrive();
            if (!ready() && time < length + LOAD_LIMIT) return true;
            fade += dt / 0.08;
            for (const p of pieces) p.picture.set_opacity(Math.max(0, 1 - easeOut(fade)));
            if (fade < 1) return true;
            end();
            return false;
        });
    }

    // --- the end --------------------------------------------------------------

    /** Fades towards the bar and goes. */
    close() {
        if (this.#closing) return;
        this.#closing = true;
        this.#menu?.popdown();
        this.#clicks();
        this.motion.timed(0.12, (t) => {
            const v = t / 0.12;
            this.#shown = 1 - v;
            this.#pop.jump(1 - 0.16 * v);
            this.#place();
        }, () => GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            this.destroy();
            return GLib.SOURCE_REMOVE;
        }));
    }

    destroy() {
        if (this.#gone) return;
        this.#gone = this.#closing = true;
        this.#stopAccent?.();
        this.#stopAccent = null;
        this.#menu?.popdown();
        for (const end of [...this.#flights]) end();
        this.motion.stop();
        this.#grid.clear();
        this.#scroll.clear();
        this.#stage.clear();
        this.#win.destroy();
        this.#o.onGone?.();
    }
}
