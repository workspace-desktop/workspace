// Dragging parts in the bar's edit mode: along the bar, to another bar, or off
// it to remove them. It is an ordinary drag and drop, so the Core draws the
// picture right at the pointer on every screen, and the bars only make room.
//
// While a part is up, its place in the bar is a room of the same length. The
// room closes and another one opens as the pointer passes the other parts.

import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Graphene from 'gi://Graphene';
import Gtk from 'gi://Gtk?version=4.0';

import { extHide, moveTo } from './items.js';
import { Spring } from './motion.js';
import { Room, Stage } from './stage.js';

const TYPE = 'application/x-workspace-bar-part';
const PAD = 12; // of the chip around the picture
const SHADOW = 14;
const HOLD = 0.05; // s until a dropped part goes to its place, see painted()
const LEAVE = 60; // ms after which a room closes behind the pointer
const STAY = 6; // px another place has to be nearer than the open room

export const CARRY_CSS =
    '.bar-parts:drop(active) { box-shadow: none; }'
    + '.bar-carry { border-radius: 22px; background: @workspace_panel_tint; box-shadow: 0 3px 10px rgba(0,0,0,0.18); }'
    + '.bar-carry-part { transition: opacity 140ms; }'
    + '.bar-carry-part.off { opacity: 0.6; }'
    + '.bar-carry-hint { border-radius: 99px; padding: 3px 11px; font-size: 12px; font-weight: 700; color: @workspace_panel_fg; background: @workspace_panel_tint; opacity: 0; transition: opacity 140ms; }'
    + '.bar-carry-hint.off { opacity: 1; }';

let held = null; // the part at the pointer, for all bars of this process

/** Whether the part `uuid` of the bar `from` is at the pointer right now. */
export const isHeld = (from, uuid) => held?.from === from && held.uuid === uuid;

const pictureOf = (paintable) => new Gtk.Picture({ paintable, content_fit: Gtk.ContentFit.FILL, can_shrink: true, can_target: false });

// The chip is a little longer than the part and almost as thick as the bar.
function chipSize({ size: [w, h], thick, horizontal }) {
    return horizontal ? [w + 2 * PAD, thick - 6] : [thick - 6, h + 2 * PAD];
}

function chip() {
    const box = new Gtk.Box({ can_target: false });
    box.add_css_class('bar-carry');
    return box;
}

/**
 * `bar`: what insert.js lets this work with. Returns `{ holds(gap), destroy() }`.
 */
export function attachCarry(bar) {
    const { overlay, fx, motion, host, slots } = bar;
    const side = () => (bar.horizontal() ? 'x' : 'y');
    const along = (w) => (bar.horizontal() ? w.get_width() : w.get_height());
    const spaces = new Map(); // gap -> the room behind it
    let spot = null; // the gap whose room is open
    let leaving = 0;

    // --- the rooms ------------------------------------------------------------

    function open(gap, at_once = false) {
        if (gap === spot) return;
        shut();
        spot = gap;
        if (!gap) return;
        let room = spaces.get(gap);
        if (!room) {
            room = new Room(bar.horizontal());
            room.spring = new Spring(0, { hz: 2.6, damping: 0.92 });
            room._carry = true;
            gap.get_parent().insert_child_after(room, gap);
            spaces.set(gap, room);
        }
        if (at_once) room.length = room.spring.jump(held.length).value;
        else motion.spring(room.spring.go(held.length), (v) => { room.length = v; });
    }

    function shut() {
        const gap = spot;
        const room = spaces.get(gap);
        spot = null;
        if (!room) return;
        motion.spring(room.spring.go(0), (v) => {
            room.length = v;
            if (room.spring.to === 0 && room.spring.resting && spaces.get(gap) === room) take(gap);
        });
    }

    function take(gap) {
        const room = spaces.get(gap);
        spaces.delete(gap);
        room?.get_parent()?.remove(room);
        room?.clear();
    }

    const middleOf = (w) => bar.middleOf(w)?.[side()] ?? 0;

    // Which side the bar or the slot grows to when a room opens in it.
    function growth(slot) {
        const cfg = bar.getBarCfg();
        const where = bar.packed ? (cfg.mode === 'free' ? 'start' : cfg.align) : slot;
        return { start: 0.5, end: -0.5 }[where] ?? 0;
    }

    // The gap whose room would have its middle closest to `at`.
    function nearest(at) {
        const gaps = bar.gaps();
        const now = gaps.indexOf(spot);
        let best = null;
        let open_ = Infinity;
        gaps.forEach((gap, i) => {
            if (holds(gap)) return;
            let middle;
            if (i === now) {
                middle = middleOf(spaces.get(gap));
            } else {
                // Everything between the open room and this gap moves over.
                const share = now >= 0 && (bar.packed || gap._slot === spot._slot) ? (i < now ? 0.5 : -0.5) : growth(gap._slot);
                middle = middleOf(gap) + along(gap) / 2 + held.length * share;
            }
            const far = Math.abs(middle - at);
            if (i === now) open_ = far;
            if (!best || far < best.far) best = { gap, far };
        });
        return best && best.far < open_ - STAY ? best.gap : spot ?? best?.gap ?? null;
    }

    const holds = (gap) => held?.from === api && gap._at === `${gap._slot}/ext:${held.uuid}`;

    // --- picking up -----------------------------------------------------------

    let next = null;
    let tidy = null; // empties the picture at the pointer
    const source = new Gtk.DragSource({ actions: Gdk.DragAction.MOVE, propagation_phase: Gtk.PropagationPhase.CAPTURE });
    source.connect('prepare', (_s, x, y) => {
        next = !held && bar.showing() ? bar.partAt(x, y) : null;
        if (next?.kind !== 'extension' || bar.arriving(next.uuid)) return null;
        const [ok, p] = overlay.compute_point(next.widget, new Graphene.Point({ x, y }));
        if (!ok) return null;
        next.at = [p.x, p.y];
        return Gdk.ContentProvider.new_for_bytes(TYPE, new GLib.Bytes(new TextEncoder().encode(next.uuid)));
    });
    source.connect('drag-begin', (_s, drag) => {
        const { uuid, widget, at } = next;
        next = null;
        const gap = bar.gaps().find((g) => g._at.endsWith(`/ext:${uuid}`));
        const home = bar.gaps()[bar.gaps().indexOf(gap) - 1];
        if (!home) return;
        const [, box] = widget.compute_bounds(widget); // with its padding
        const size = [box.get_width(), box.get_height()].map(Math.round);
        const part = host.extensionWidget(uuid);
        const length = middleOf(gap) + along(gap) / 2 - middleOf(home) - along(home) / 2;
        held = {
            uuid, from: api, home, size,
            thick: bar.thickness(),
            horizontal: bar.horizontal(),
            length, // from plus sign to plus sign, with the one behind it
            alone: length - along(gap),
            picture: new Gtk.WidgetPaintable({ widget }).get_current_image(),
            grab: { x: at[0] - box.get_x() - size[0] / 2, y: at[1] - box.get_y() - size[1] / 2 },
            shown: part.get_visible(),
            over: null, // the bar under the pointer, once that says so
            seen: false, // by any bar
            began: GLib.get_monotonic_time(),
            blocked: false,
            done: false,
        };
        const [w, h] = chipSize(held);
        const hint = new Gtk.Label({ label: 'Remove' });
        hint.add_css_class('bar-carry-hint');
        const [wide, tall] = [Math.max(w, size[0], 90) + 2 * SHADOW, Math.max(h, size[1]) + 2 * SHADOW];
        const face = new Stage(wide, tall + 26);
        const middle = { x: wide / 2, y: tall / 2 };
        const [under, part_] = [chip(), pictureOf(held.picture)];
        face.put(under, { ...middle, width: w, height: h });
        face.put(part_, { ...middle, width: size[0], height: size[1] });
        face.put(hint, { x: middle.x, y: middle.y + h / 2 + 18 });
        for (const part of [under, part_]) part.add_css_class('bar-carry-part');
        held.look = (off) => {
            for (const part of [under, part_, hint]) off ? part.add_css_class('off') : part.remove_css_class('off');
        };
        const icon = Gtk.DragIcon.get_for_drag(drag);
        icon.set_child(face);
        tidy = () => {
            icon.set_child(null);
            face.clear();
        };
        drag.set_hotspot(Math.round(middle.x + held.grab.x), Math.round(middle.y + held.grab.y));
        part.set_visible(false);
        bar.lifted(uuid);
        open(home, true);
        // Pulled off so fast that the bar never sees it.
        leave();
    });
    source.connect('drag-cancel', (_s, _drag, reason) => {
        if (held?.from === api && !held.done) {
            if (reason === Gdk.DragCancelReason.USER_CANCELLED) back();
            else letGo();
        }
        return true; // no picture that flies back
    });
    source.connect('drag-end', () => {
        tidy?.();
        tidy = null;
        if (held?.from === api && !held.done) back();
    });
    overlay.add_controller(source);
    // The Core refuses a drag when the button is up again before it hears of it,
    // and does not say so. The pointer moves over the bar as usual then, and no
    // bar has seen the drag. (GTK also reports a drag as motion.)
    const pointer = new Gtk.EventControllerMotion();
    pointer.connect('motion', () => {
        if (held?.from === api && !held.seen && !held.done && GLib.get_monotonic_time() - held.began > 500000) back();
    });
    overlay.add_controller(pointer);
    overlay.add_css_class('bar-parts');

    // Dropped where no bar is: the part goes.
    function letGo() {
        const entry = host.listExtensions().find((e) => e.uuid === held.uuid);
        // Edit mode can end during a drag. That removes nothing.
        if (held.over || held.blocked || !entry || !bar.showing()) return back();
        const { uuid } = held;
        held.done = true;
        if (!bar.apply(extHide(bar.getItems(), entry))) return back();
        stop();
        if (host.extensionWidget(uuid)) host.extensionWidget(uuid).set_visible(true); // still here after all
        bar.sync();
    }

    /** The part is where it was. */
    function back() {
        const { uuid, home, shown } = held;
        open(bar.gaps().includes(home) ? home : bar.gaps()[0], true);
        settle(uuid, shown);
    }

    function stop() {
        held = null;
        if (leaving) GLib.source_remove(leaving);
        leaving = 0;
        shut();
    }

    // The part shows again, in the place of the open room.
    function settle(uuid, shown) {
        const widget = host.extensionWidget(uuid);
        const { length } = held;
        const room = spot;
        held = null;
        spot = null;
        if (room) take(room);
        widget?.set_visible(shown);
        bar.sync();
        const gap = bar.gaps().find((g) => g._at.endsWith(`/ext:${uuid}`));
        if (!gap || !widget || !shown) return;
        // Together as long as the room was, so nothing moves.
        gap.length = gap.spring.jump(Math.max(0, length - widget.measure(bar.horizontal() ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL, -1)[1])).value;
        bar.measure();
    }

    // --- over a bar -----------------------------------------------------------

    const target = new Gtk.DropTargetAsync({ actions: Gdk.DragAction.MOVE, formats: Gdk.ContentFormats.new([TYPE]) });
    const cancelLeave = () => {
        if (leaving) GLib.source_remove(leaving);
        leaving = 0;
    };
    function leave() {
        cancelLeave();
        leaving = GLib.timeout_add(GLib.PRIORITY_DEFAULT, LEAVE, () => {
            leaving = 0;
            if (!held) {
                shut(); // the drag has ended meanwhile, somewhere else
            } else if (!held.done && held.over !== api) {
                shut();
                if (!held.over && !held.blocked) held.look(true);
            }
            return GLib.SOURCE_REMOVE;
        });
    }
    // `at` is where along the bar the pointer is, or null when nobody knows.
    const over = (at) => {
        if (!held || held.done) return 0;
        if (!bar.showing()) {
            held.blocked = true;
            held.look(false);
            return 0;
        }
        cancelLeave();
        held.seen = true;
        if (held.from !== api && host.listExtensions().find((e) => e.uuid === held.uuid)?.enabled) {
            held.blocked = true; // a bar has every part once
            held.look(false);
            return 0;
        }
        held.over = api;
        held.look(false);
        if (at !== null) open(nearest(at - held.grab[side()]));
        return Gdk.DragAction.MOVE;
    };
    // GTK says 0,0 here. The first motion follows at once.
    target.connect('drag-enter', () => over(null));
    target.connect('drag-motion', (_t, _drop, x, y) => over(bar.horizontal() ? x : y));
    target.connect('drag-leave', () => {
        if (!held || held.done) return;
        held.blocked = false;
        if (held.over === api) held.over = null;
        held.look(true);
        leave(); // which a drop starts with too
    });
    target.connect('drop', (_t, drop, x, y) => {
        cancelLeave();
        const fits = held && !held.done && bar.showing() && (held.from === api || !host.listExtensions().find((e) => e.uuid === held.uuid)?.enabled);
        if (fits) open(nearest((bar.horizontal() ? x : y) - held.grab[side()]));
        if (!fits || !spot) {
            // Back first, so its own bar cannot take this for a drop beside all bars.
            if (held && !held.done) held.from.back();
            shut();
            drop.finish(0);
            return false;
        }
        held.done = true;
        if (held.from === api) land(x, y);
        else bar.receive(held, spot, { x: x - held.grab.x, y: y - held.grab.y });
        painted(() => drop.finish(Gdk.DragAction.MOVE));
        return true;
    });
    overlay.add_controller(target);

    // The picture at the pointer goes when the drop is finished, so that waits
    // until the bar has drawn its own.
    function painted(done) {
        let frames = 0;
        overlay.add_tick_callback(() => {
            if (++frames < 3) return GLib.SOURCE_CONTINUE;
            done();
            return GLib.SOURCE_REMOVE;
        });
    }

    // Dropped on its own bar.
    function land(x, y) {
        const part = held;
        const { uuid, home, shown, grab } = part;
        const moved = spot !== home;
        if (moved) {
            const slot = spot._slot;
            const at = bar.positionOf(spot, uuid);
            if (!bar.apply(moveTo(bar.getItems(), bar.sequence(slot), slot, at, uuid))) return back();
        }
        const room = spaces.get(spot);
        glide(part, { x: x - grab.x, y: y - grab.y }, () => {
            const p = bar.middleOf(room);
            if (p) p[side()] += (part.alone - part.length) / 2; // the room has the gap in it too
            return p;
        }, () => {
            settle(uuid, shown);
            if (moved && shown) bar.ring(host.extensionWidget(uuid));
        });
    }

    /** The picture goes from where it was dropped to `goal()`, then `done()`. */
    function glide(part, from, goal, done) {
        const under = chip();
        const [w, h] = chipSize(part);
        const bare = pictureOf(part.picture);
        const way = new Spring(0, { hz: 3, damping: 0.95 }).go(1, HOLD);
        const show = (v) => {
            const to = goal() ?? from;
            const place = { x: from.x + (to.x - from.x) * v, y: from.y + (to.y - from.y) * v };
            fx.put(under, { ...place, width: w, height: h });
            fx.put(bare, { ...place, width: part.size[0], height: part.size[1] });
            under.set_opacity(1 - Math.min(1, Math.max(0, v)));
        };
        motion.spring(way, show);
        motion.run(() => {
            if (!way.resting) return true;
            fx.take(under);
            fx.take(bare);
            done();
            return false;
        });
    }

    const api = {
        holds,
        glide,
        space: () => spaces.get(spot),
        /** The open room belongs to somebody else now. */
        giveSpace() {
            const room = spaces.get(spot);
            spaces.delete(spot);
            spot = null;
            return room;
        },
        bar,
        done: stop,
        back,
        destroy() {
            cancelLeave();
            if (held?.from === api || (held?.over === api && held.done)) held = null;
            // This bar went while a part of another one was over it. Let go now, that stays.
            else if (held?.over === api) Object.assign(held, { over: null, blocked: true });
            for (const gap of [...spaces.keys()]) take(gap);
            spot = null;
        },
    };
    return api;
}
